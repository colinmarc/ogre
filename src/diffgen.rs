use std::collections::HashMap;
use std::fmt::Write as _;
use std::ops::Range;

use similar::{DiffTag, TextDiff};

use crate::model::{ChangedFile, FileStatus};

pub fn patch_from_github(files: &[ChangedFile]) -> String {
    let mut patch = String::new();
    for file in files {
        write_header(&mut patch, file);
        match &file.patch {
            Some(hunks) => {
                patch.push_str(hunks);
                if !hunks.ends_with('\n') {
                    patch.push('\n');
                }
            }
            None if file.status == FileStatus::Renamed || file.status == FileStatus::Copied => {}
            None if file.additions == 0 && file.deletions == 0 => {}
            None => {
                let _ = writeln!(
                    patch,
                    "Binary files a/{} and b/{} differ",
                    file.previous_path.as_deref().unwrap_or(&file.path),
                    file.path
                );
            }
        }
    }
    patch
}

pub fn patch_from_contents(file: &ChangedFile, old: Option<&str>, new: Option<&str>) -> String {
    let old = old.unwrap_or("");
    let new = new.unwrap_or("");
    let groups = change_groups(old, new);
    render_patch(file, old, new, &groups, None, false).patch
}

#[derive(Debug)]
pub struct ChangeGroup<'a> {
    pub old: Vec<&'a str>,
    pub new: Vec<&'a str>,
}

enum Segment {
    Equal {
        old: Range<usize>,
        new: Range<usize>,
    },
    Group(usize),
}

struct Segmented<'a> {
    new_lines: Vec<&'a str>,
    segments: Vec<Segment>,
    groups: Vec<ChangeGroup<'a>>,
}

fn segment<'a>(old: &'a str, new: &'a str) -> Segmented<'a> {
    let diff = TextDiff::from_lines(old, new);
    let old_lines: Vec<&'a str> = diff.old_slices().to_vec();
    let new_lines: Vec<&'a str> = diff.new_slices().to_vec();
    let mut segments = Vec::new();
    let mut groups: Vec<ChangeGroup<'a>> = Vec::new();
    let mut open: Option<ChangeGroup<'a>> = None;
    for op in diff.ops() {
        match op.tag() {
            DiffTag::Equal => {
                if let Some(group) = open.take() {
                    segments.push(Segment::Group(groups.len()));
                    groups.push(group);
                }
                segments.push(Segment::Equal {
                    old: op.old_range(),
                    new: op.new_range(),
                });
            }
            _ => {
                let group = open.get_or_insert_with(|| ChangeGroup {
                    old: Vec::new(),
                    new: Vec::new(),
                });
                group.old.extend_from_slice(&old_lines[op.old_range()]);
                group.new.extend_from_slice(&new_lines[op.new_range()]);
            }
        }
    }
    if let Some(group) = open {
        segments.push(Segment::Group(groups.len()));
        groups.push(group);
    }
    Segmented {
        new_lines,
        segments,
        groups,
    }
}

pub fn change_groups<'a>(old: &'a str, new: &'a str) -> Vec<ChangeGroup<'a>> {
    segment(old, new).groups
}

#[derive(Clone, Debug, Default)]
pub struct GroupNoise {
    pub old: Vec<bool>,
    pub new: Vec<bool>,
}

impl GroupNoise {
    pub fn any(&self) -> bool {
        self.old.iter().chain(&self.new).any(|noise| *noise)
    }

    pub fn count(&self) -> usize {
        self.old.iter().chain(&self.new).filter(|n| **n).count()
    }
}

#[derive(Debug, Default)]
pub struct Rendered {
    pub patch: String,
    pub additions: u64,
    pub deletions: u64,
    pub noise_old: Vec<Range<usize>>,
    pub noise_new: Vec<Range<usize>>,
}

fn push_line(body: &mut String, prefix: char, line: &str) {
    body.push(prefix);
    body.push_str(line);
    if !line.ends_with('\n') {
        body.push_str("\n\\ No newline at end of file\n");
    }
}

fn push_range(ranges: &mut Vec<Range<usize>>, line: usize) {
    match ranges.last_mut() {
        Some(last) if last.end == line => last.end += 1,
        _ => ranges.push(line..line + 1),
    }
}

pub fn render_patch(
    file: &ChangedFile,
    old: &str,
    new: &str,
    groups: &[ChangeGroup<'_>],
    noise: Option<&[GroupNoise]>,
    hide_noise: bool,
) -> Rendered {
    let mut rendered = Rendered::default();
    write_header(&mut rendered.patch, file);
    if old == new {
        return rendered;
    }
    let segmented = segment(old, new);
    debug_assert_eq!(segmented.groups.len(), groups.len());
    let mut body = String::new();
    let mut old_count = 0usize;
    let mut new_count = 0usize;
    for segment in &segmented.segments {
        match segment {
            Segment::Equal { old, new } => {
                for line in &segmented.new_lines[new.clone()] {
                    push_line(&mut body, ' ', line);
                }
                old_count += old.len();
                new_count += new.len();
            }
            Segment::Group(ix) => {
                let group = &groups[*ix];
                let noise = noise.map(|noise| &noise[*ix]);
                for (line_ix, line) in group.old.iter().enumerate() {
                    let noisy = noise.is_some_and(|n| n.old[line_ix]);
                    if noisy && hide_noise {
                        continue;
                    }
                    old_count += 1;
                    if noisy {
                        push_range(&mut rendered.noise_old, old_count);
                    }
                    push_line(&mut body, '-', line);
                    rendered.deletions += 1;
                }
                for (line_ix, line) in group.new.iter().enumerate() {
                    let noisy = noise.is_some_and(|n| n.new[line_ix]);
                    new_count += 1;
                    if noisy && hide_noise {
                        old_count += 1;
                        push_line(&mut body, ' ', line);
                        continue;
                    }
                    if noisy {
                        push_range(&mut rendered.noise_new, new_count);
                    }
                    push_line(&mut body, '+', line);
                    rendered.additions += 1;
                }
            }
        }
    }
    if rendered.additions == 0 && rendered.deletions == 0 {
        return rendered;
    }
    let old_start = if old_count == 0 { 0 } else { 1 };
    let new_start = if new_count == 0 { 0 } else { 1 };
    let _ = writeln!(
        rendered.patch,
        "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
    );
    rendered.patch.push_str(&body);
    rendered
}

pub fn classify_noise(groups: &[ChangeGroup<'_>], upstream: &[ChangeGroup<'_>]) -> Vec<GroupNoise> {
    let mut removed: HashMap<&str, usize> = HashMap::new();
    let mut added: HashMap<&str, usize> = HashMap::new();
    for group in upstream {
        for line in &group.old {
            *removed.entry(line).or_default() += 1;
        }
        for line in &group.new {
            *added.entry(line).or_default() += 1;
        }
    }
    let take = |pool: &mut HashMap<&str, usize>, line: &str| match pool.get_mut(line) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    };
    groups
        .iter()
        .map(|group| GroupNoise {
            old: group
                .old
                .iter()
                .map(|line| take(&mut removed, line))
                .collect(),
            new: group
                .new
                .iter()
                .map(|line| take(&mut added, line))
                .collect(),
        })
        .collect()
}

fn write_header(patch: &mut String, file: &ChangedFile) {
    let old_path = file.previous_path.as_deref().unwrap_or(&file.path);
    let _ = writeln!(patch, "diff --git a/{old_path} b/{}", file.path);
    match file.status {
        FileStatus::Added => {
            patch.push_str("new file mode 100644\n");
            let _ = writeln!(patch, "--- /dev/null\n+++ b/{}", file.path);
        }
        FileStatus::Removed => {
            patch.push_str("deleted file mode 100644\n");
            let _ = writeln!(patch, "--- a/{old_path}\n+++ /dev/null");
        }
        FileStatus::Renamed => {
            let _ = writeln!(patch, "rename from {old_path}\nrename to {}", file.path);
            let _ = writeln!(patch, "--- a/{old_path}\n+++ b/{}", file.path);
        }
        FileStatus::Copied => {
            let _ = writeln!(patch, "copy from {old_path}\ncopy to {}", file.path);
            let _ = writeln!(patch, "--- a/{old_path}\n+++ b/{}", file.path);
        }
        _ => {
            let _ = writeln!(patch, "--- a/{old_path}\n+++ b/{}", file.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modified(path: &str) -> ChangedFile {
        ChangedFile {
            path: path.into(),
            previous_path: None,
            status: FileStatus::Modified,
            additions: 1,
            deletions: 1,
            blob_sha: String::new(),
            patch: Some("@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n".into()),
        }
    }

    #[test]
    fn github_patch_gets_git_headers() {
        let patch = patch_from_github(&[modified("src/lib.rs")]);
        assert_eq!(
            patch,
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n"
        );
    }

    #[test]
    fn full_context_patch_covers_the_whole_file() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
        let new = "a\nb\nc\nd\ne\nF\ng\nh\ni\nj\n";
        let patch = patch_from_contents(&modified("x.txt"), Some(old), Some(new));
        assert!(patch.contains("@@ -1,10 +1,10 @@"));
        assert!(patch.contains("-f\n+F\n"));
    }

    #[test]
    fn rebased_lines_are_classified_and_hidden() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nB\nc\nD\n";
        let groups = change_groups(old, new);
        let upstream = change_groups("b\n", "B\n");
        let noise = classify_noise(&groups, &upstream);
        assert_eq!(noise.iter().map(GroupNoise::count).sum::<usize>(), 2);

        let shown = render_patch(&modified("x.txt"), old, new, &groups, Some(&noise), false);
        assert_eq!(shown.noise_old, vec![2..3]);
        assert_eq!(shown.noise_new, vec![2..3]);

        let hidden = render_patch(&modified("x.txt"), old, new, &groups, Some(&noise), true);
        assert_eq!((hidden.additions, hidden.deletions), (1, 1));
        assert!(
            hidden
                .patch
                .contains("@@ -1,4 +1,4 @@\n a\n B\n c\n-d\n+D\n")
        );
    }

    #[test]
    fn missing_trailing_newline_is_marked() {
        let patch = patch_from_contents(&modified("x.txt"), Some("a\nb"), Some("a\nc"));
        assert!(patch.contains("\\ No newline at end of file"));
    }
}
