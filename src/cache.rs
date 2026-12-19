use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use crate::github::Client;
use crate::store::cache_dir;

fn safe_component(text: &str) -> String {
    text.replace(['/', '\\', ':'], "_")
}

/// The directory for one kind of cached data about the `owner/repo` in `slug`.
pub fn repo_dir(kind: &str, slug: &str) -> PathBuf {
    let (owner, repo) = slug.split_once('/').unwrap_or((slug, ""));
    cache_dir()
        .join(kind)
        .join(safe_component(owner))
        .join(safe_component(repo))
}

pub fn file_cache_path(slug: &str, sha: &str, path: &str) -> PathBuf {
    repo_dir("files", slug).join(sha).join(path)
}

/// Where the absence of a file is recorded, next to where it would be cached.
fn missing_marker(target: &Path) -> PathBuf {
    with_suffix(target, "missing")
}

/// `target` with `.{suffix}` appended to its extension, so that it sorts and
/// cleans up alongside the file itself.
fn with_suffix(target: &Path, suffix: &str) -> PathBuf {
    target.with_extension(format!(
        "{}.{suffix}",
        target.extension().and_then(|e| e.to_str()).unwrap_or("")
    ))
}

pub fn cached_file(slug: &str, sha: &str, path: &str) -> Option<Option<String>> {
    let target = file_cache_path(slug, sha, path);
    if missing_marker(&target).exists() {
        return Some(None);
    }
    fs::read_to_string(&target).ok().map(Some)
}

pub fn fetch_file(client: &Client, slug: &str, sha: &str, path: &str) -> Result<Option<String>> {
    if let Some(cached) = cached_file(slug, sha, path) {
        return Ok(cached);
    }
    let target = file_cache_path(slug, sha, path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let content = client.file_at(slug, sha, path)?;
    match &content {
        Some(text) => write_atomically(&target, text.as_bytes())?,
        None => write_atomically(&missing_marker(&target), b"")?,
    }
    Ok(content)
}

fn write_atomically(target: &Path, bytes: &[u8]) -> Result<()> {
    let temp = with_suffix(target, &format!("tmp{}", std::process::id()));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, target)?;
    Ok(())
}

pub fn checkout_dir(slug: &str, sha: &str) -> PathBuf {
    repo_dir("checkouts", slug).join(sha)
}

pub fn ensure_checkout(client: &Client, slug: &str, sha: &str) -> Result<PathBuf> {
    let dir = checkout_dir(slug, sha);
    if dir.join(".ogre-complete").exists() {
        return Ok(dir);
    }
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    let staging = dir.with_extension(format!("partial{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let bytes = client
        .tarball(slug, sha)
        .with_context(|| format!("downloading tarball for {slug}@{sha}"))?;
    extract_tarball(&bytes, &staging)?;
    fs::write(staging.join(".ogre-complete"), b"")?;
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&staging, &dir)?;
    Ok(dir)
}

fn extract_tarball(bytes: &[u8], into: &Path) -> Result<()> {
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let mut components = path.components();
        components.next();
        let relative: PathBuf = components.collect();
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = into.join(&relative);
        match entry.header().entry_type() {
            tar::EntryType::Directory => fs::create_dir_all(&target)?,
            tar::EntryType::Symlink => {
                if let Some(link) = entry.link_name()? {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    let _ = fs::remove_file(&target);
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(link, &target)?;
                }
            }
            _ => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut contents = Vec::new();
                entry.read_to_end(&mut contents)?;
                fs::write(&target, contents)?;
                #[cfg(unix)]
                if let Ok(mode) = entry.header().mode() {
                    use std::os::unix::fs::PermissionsExt as _;
                    fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ogre-cache-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn components_cannot_escape_their_directory() {
        assert_eq!(safe_component("a/b\\c:d"), "a_b_c_d");
        let path = file_cache_path("o/r", "sha", "src/lib.rs");
        assert!(path.ends_with("files/o/r/sha/src/lib.rs"));
        assert!(checkout_dir("o/r", "sha").ends_with("checkouts/o/r/sha"));
        assert!(repo_dir("target", "o/r").ends_with("target/o/r"));
        assert!(repo_dir("target", "odd").ends_with("target/odd"));
    }

    #[test]
    fn missing_files_are_marked_beside_where_they_would_be() {
        assert_eq!(
            missing_marker(Path::new("/cache/src/lib.rs")),
            Path::new("/cache/src/lib.rs.missing")
        );
        assert_eq!(
            missing_marker(Path::new("/cache/Makefile")),
            Path::new("/cache/Makefile..missing")
        );
    }

    #[test]
    fn atomic_writes_leave_no_temporary_file() -> Result<()> {
        let dir = scratch("atomic");
        let target = dir.join("file.txt");
        write_atomically(&target, b"one")?;
        write_atomically(&target, b"two")?;
        assert_eq!(fs::read_to_string(&target)?, "two");
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn tarballs_are_extracted_without_their_top_directory() -> Result<()> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut add = |path: &str, contents: &[u8], mode: u32| -> Result<()> {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(mode);
            header.set_cksum();
            builder.append_data(&mut header, path, contents)?;
            Ok(())
        };
        add("repo-abc123/Cargo.toml", b"[package]\n", 0o644)?;
        add("repo-abc123/src/main.rs", b"fn main() {}\n", 0o644)?;
        add("repo-abc123/run.sh", b"#!/bin/sh\n", 0o755)?;
        let bytes = builder.into_inner()?.finish()?;

        let dir = scratch("tarball");
        extract_tarball(&bytes, &dir)?;
        assert_eq!(fs::read_to_string(dir.join("Cargo.toml"))?, "[package]\n");
        assert_eq!(
            fs::read_to_string(dir.join("src/main.rs"))?,
            "fn main() {}\n"
        );
        assert!(!dir.join("repo-abc123").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.join("run.sh"))?.permissions().mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
