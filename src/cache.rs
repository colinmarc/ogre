use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use crate::github::Client;
use crate::store::cache_dir;

fn safe_component(text: &str) -> String {
    text.replace(['/', '\\', ':'], "_")
}

pub fn file_cache_path(slug: &str, sha: &str, path: &str) -> PathBuf {
    let (owner, repo) = slug.split_once('/').unwrap_or((slug, ""));
    cache_dir()
        .join("files")
        .join(safe_component(owner))
        .join(safe_component(repo))
        .join(sha)
        .join(path)
}

pub fn cached_file(slug: &str, sha: &str, path: &str) -> Option<Option<String>> {
    let target = file_cache_path(slug, sha, path);
    if target
        .with_extension(format!(
            "{}.missing",
            target.extension().and_then(|e| e.to_str()).unwrap_or("")
        ))
        .exists()
    {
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
        None => {
            let marker = target.with_extension(format!(
                "{}.missing",
                target.extension().and_then(|e| e.to_str()).unwrap_or("")
            ));
            write_atomically(&marker, b"")?;
        }
    }
    Ok(content)
}

fn write_atomically(target: &Path, bytes: &[u8]) -> Result<()> {
    let temp = target.with_extension(format!(
        "{}.tmp{}",
        target.extension().and_then(|e| e.to_str()).unwrap_or(""),
        std::process::id()
    ));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, target)?;
    Ok(())
}

pub fn checkout_dir(slug: &str, sha: &str) -> PathBuf {
    let (owner, repo) = slug.split_once('/').unwrap_or((slug, ""));
    cache_dir()
        .join("checkouts")
        .join(safe_component(owner))
        .join(safe_component(repo))
        .join(sha)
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
