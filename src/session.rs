use std::sync::Mutex;

use anyhow::Result;
use jiff::Timestamp;

use crate::cache;
use crate::diffgen;
use crate::github::Client;
use crate::model::{
    ChangedFile, Comment, Commit, DraftComment, FileStatus, ForcePush, PullRef, PullRequest,
    Review, Thread,
};
use crate::store::{Store, ViewedFile, Visit};

#[derive(Clone, Debug)]
pub struct Loaded {
    pub pull: PullRequest,
    pub files: Vec<ChangedFile>,
    pub merge_base: String,
    pub visit: Visit,
    pub drafts: Vec<DraftComment>,
    pub viewed: Vec<ViewedFile>,
}

impl Loaded {
    pub fn whats_new(&self) -> WhatsNew {
        let Some(since) = self.visit.previous_opened_at else {
            return WhatsNew::default();
        };
        let mut new = WhatsNew {
            since: Some(since),
            ..WhatsNew::default()
        };
        new.commits = self.pull.commits.iter().filter(|c| c.date > since).count();
        new.comments = self
            .pull
            .threads
            .iter()
            .flat_map(|t| t.comments.iter())
            .chain(self.pull.comments.iter())
            .filter(|c| c.created_at > since && c.author != self.pull.viewer)
            .count();
        new.reviews = self
            .pull
            .reviews
            .iter()
            .filter(|r| r.submitted_at.is_some_and(|at| at > since) && r.author != self.pull.viewer)
            .count();
        new.force_pushes = self
            .pull
            .force_pushes
            .iter()
            .filter(|f| f.at > since)
            .count();
        new.head_changed = self
            .visit
            .previous_head_sha
            .as_ref()
            .is_some_and(|sha| sha != &self.pull.head_sha);
        new
    }

    pub fn is_new(&self, at: Timestamp) -> bool {
        self.visit
            .previous_opened_at
            .is_some_and(|since| at > since)
    }

    pub fn file_viewed(&self, file: &ChangedFile) -> FileViewState {
        match self.viewed.iter().find(|v| v.path == file.path) {
            None => FileViewState::Unviewed,
            Some(v) if v.blob_sha == file.blob_sha => FileViewState::Viewed,
            Some(_) => FileViewState::ChangedSinceViewed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileViewState {
    Unviewed,
    Viewed,
    ChangedSinceViewed,
}

#[derive(Clone, Debug, Default)]
pub struct WhatsNew {
    pub since: Option<Timestamp>,
    pub commits: usize,
    pub comments: usize,
    pub reviews: usize,
    pub force_pushes: usize,
    pub head_changed: bool,
}

impl WhatsNew {
    pub fn is_empty(&self) -> bool {
        self.commits == 0 && self.comments == 0 && self.reviews == 0 && self.force_pushes == 0
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.commits > 0 {
            parts.push(format!(
                "{} new commit{}",
                self.commits,
                plural(self.commits)
            ));
        }
        if self.force_pushes > 0 {
            parts.push(format!(
                "{} force-push{}",
                self.force_pushes,
                if self.force_pushes == 1 { "" } else { "es" }
            ));
        }
        if self.reviews > 0 {
            parts.push(format!(
                "{} new review{}",
                self.reviews,
                plural(self.reviews)
            ));
        }
        if self.comments > 0 {
            parts.push(format!(
                "{} new comment{}",
                self.comments,
                plural(self.comments)
            ));
        }
        parts.join(", ")
    }
}

impl WhatsNew {
    pub fn compact(&self) -> String {
        let mut parts = Vec::new();
        if self.commits > 0 {
            parts.push(format!("{} commit{}", self.commits, plural(self.commits)));
        }
        if self.force_pushes > 0 {
            parts.push(format!(
                "{} force-push{}",
                self.force_pushes,
                if self.force_pushes == 1 { "" } else { "es" }
            ));
        }
        if self.reviews > 0 {
            parts.push(format!("{} review{}", self.reviews, plural(self.reviews)));
        }
        if self.comments > 0 {
            parts.push(format!(
                "{} comment{}",
                self.comments,
                plural(self.comments)
            ));
        }
        format!("new: {}", parts.join(", "))
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

pub fn load(
    client: &Client,
    store: &Store,
    reference: &PullRef,
    current_visit: Option<Visit>,
) -> Result<Loaded> {
    let pull = client.pull_request(reference)?;
    let mut files = client.changed_files(reference)?;
    files.sort_by(|a, b| {
        let (da, na) = a.path.rsplit_once('/').unwrap_or(("", &a.path));
        let (db, nb) = b.path.rsplit_once('/').unwrap_or(("", &b.path));
        da.cmp(db).then(na.cmp(nb))
    });
    let merge_base = client.merge_base(reference, &pull.base_sha, &pull.head_sha)?;
    let visit = match current_visit {
        Some(visit) => {
            store.touch_visit(reference, &pull.head_sha)?;
            visit
        }
        None => store.record_visit(reference, &pull.head_sha)?,
    };
    let drafts = store.drafts(reference)?;
    let viewed = store.viewed_files(reference)?;
    Ok(Loaded {
        pull,
        files,
        merge_base,
        visit,
        drafts,
        viewed,
    })
}

#[derive(Clone, Debug)]
pub struct FileSources {
    pub path: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

pub fn fetch_sources(
    client: &Client,
    slug: &str,
    merge_base: &str,
    head_sha: &str,
    files: &[ChangedFile],
    mut on_file: impl FnMut(FileSources) + Send,
) -> Result<()> {
    let queue = Mutex::new(files.iter().collect::<Vec<_>>());
    let errors = Mutex::new(Vec::new());
    let on_file = Mutex::new(&mut on_file);
    let workers = 8.min(files.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let file = {
                        let mut queue = queue.lock().unwrap();
                        queue.pop()
                    };
                    let Some(file) = file else { break };
                    match fetch_file_sources(client, slug, merge_base, head_sha, file) {
                        Ok(sources) => (on_file.lock().unwrap())(sources),
                        Err(error) => errors.lock().unwrap().push(error),
                    }
                }
            });
        }
    });
    let errors = errors.into_inner().unwrap();
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    Ok(())
}

fn fetch_file_sources(
    client: &Client,
    slug: &str,
    merge_base: &str,
    head_sha: &str,
    file: &ChangedFile,
) -> Result<FileSources> {
    if file.is_binary() {
        return Ok(FileSources {
            path: file.path.clone(),
            old: None,
            new: None,
        });
    }
    let old_path = file.previous_path.as_deref().unwrap_or(&file.path);
    let old = if file.status == FileStatus::Added {
        None
    } else {
        cache::fetch_file(client, slug, merge_base, old_path)?
    };
    let new = if file.status == FileStatus::Removed {
        None
    } else {
        cache::fetch_file(client, slug, head_sha, &file.path)?
    };
    Ok(FileSources {
        path: file.path.clone(),
        old,
        new,
    })
}

pub fn full_patch(files: &[ChangedFile], sources: &[FileSources]) -> String {
    let mut patch = String::new();
    for file in files {
        let sources = sources.iter().find(|s| s.path == file.path);
        match sources {
            Some(s) if !file.is_binary() => {
                patch.push_str(&diffgen::patch_from_contents(
                    file,
                    s.old.as_deref(),
                    s.new.as_deref(),
                ));
            }
            _ => patch.push_str(&diffgen::patch_from_github(std::slice::from_ref(file))),
        }
    }
    patch
}

#[derive(Clone, Debug)]
pub enum Revision {
    SinceLastVisit {
        from: String,
    },
    Commit {
        index: usize,
        commit: Commit,
    },
    Push {
        from: String,
        to: String,
        author: String,
        count: usize,
    },
    ForcePush(ForcePush),
}

impl Revision {
    pub fn range(&self, head: &str) -> Option<(String, String)> {
        match self {
            Revision::SinceLastVisit { from } => Some((from.clone(), head.to_string())),
            Revision::Commit { commit, .. } => Some((commit.parent.clone()?, commit.sha.clone())),
            Revision::Push { from, to, .. } => Some((from.clone(), to.clone())),
            Revision::ForcePush(push) => Some((push.before.clone(), push.after.clone())),
        }
    }

    pub fn is_linear(&self) -> bool {
        matches!(self, Revision::Commit { .. } | Revision::Push { .. })
    }

    pub fn title(&self) -> String {
        match self {
            Revision::SinceLastVisit { .. } => "Since your last visit".to_string(),
            Revision::Commit { commit, .. } => commit.headline.clone(),
            Revision::Push { author, count, .. } => {
                format!("{count} commit{} pushed by {author}", plural(*count))
            }
            Revision::ForcePush(push) => format!("Force-push by {}", push.actor),
        }
    }
}

impl PartialEq for Revision {
    fn eq(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
            && self.range("") == other.range("")
    }
}

#[derive(Clone, Debug, Default)]
pub struct RevisionDiff {
    pub files: Vec<ChangedFile>,
    pub patch: String,
    pub rebased: Vec<RebasedRange>,
    pub rebased_lines: usize,
    pub without_rebased: Option<(Vec<ChangedFile>, String)>,
}

#[derive(Clone, Debug)]
pub struct RebasedRange {
    pub path: String,
    pub side: crate::model::Side,
    pub start: usize,
    pub end: usize,
}

pub struct RevisionListing {
    pub files: Vec<ChangedFile>,
    pub upstream: Option<(String, String)>,
}

pub fn revision_files(
    client: &Client,
    slug: &str,
    loaded: &Loaded,
    revision: &Revision,
    from: &str,
    to: &str,
) -> Result<RevisionListing> {
    let base_sha = &loaded.pull.base_sha;
    if revision.is_linear() {
        return Ok(RevisionListing {
            files: client.compare(slug, from, to)?.files,
            upstream: None,
        });
    }
    let mut paths: Vec<String> = loaded.files.iter().map(|f| f.path.clone()).collect();
    let mut upstream = None;
    match client.compare(slug, base_sha, from) {
        Ok(earlier) => {
            paths.extend(earlier.files.into_iter().map(|f| f.path));
            let merge_base_to = if to == loaded.pull.head_sha {
                Some(loaded.merge_base.clone())
            } else {
                client
                    .compare(slug, base_sha, to)
                    .map(|c| c.merge_base)
                    .inspect_err(|error| log::warn!("merge base of {to}: {error:#}"))
                    .ok()
            };
            if let Some(merge_base_to) = merge_base_to
                && merge_base_to != earlier.merge_base
            {
                upstream = Some((earlier.merge_base, merge_base_to));
            }
        }
        Err(error) => log::warn!("listing files at {from}: {error:#}"),
    }
    paths.sort();
    paths.dedup();
    let files = paths
        .into_iter()
        .map(|path| ChangedFile {
            path,
            previous_path: None,
            status: FileStatus::Modified,
            additions: 0,
            deletions: 0,
            blob_sha: String::new(),
            patch: Some(String::new()),
        })
        .collect();
    Ok(RevisionListing { files, upstream })
}

#[derive(Default)]
struct Versions {
    path: String,
    old: Option<String>,
    new: Option<String>,
    upstream_old: Option<String>,
    upstream_new: Option<String>,
}

pub fn revision_diff(
    client: &Client,
    slug: &str,
    from: &str,
    to: &str,
    files: &[ChangedFile],
    upstream: Option<(String, String)>,
) -> Result<RevisionDiff> {
    let mut jobs = Vec::new();
    for file in files {
        if file.is_binary() {
            continue;
        }
        if file.status != FileStatus::Added {
            let old_path = file.previous_path.as_deref().unwrap_or(&file.path);
            jobs.push((from, old_path, &file.path, Slot::Old));
        }
        if file.status != FileStatus::Removed {
            jobs.push((to, file.path.as_str(), &file.path, Slot::New));
        }
        if let Some((upstream_from, upstream_to)) = &upstream {
            jobs.push((
                upstream_from.as_str(),
                file.path.as_str(),
                &file.path,
                Slot::UpstreamOld,
            ));
            jobs.push((
                upstream_to.as_str(),
                file.path.as_str(),
                &file.path,
                Slot::UpstreamNew,
            ));
        }
    }
    let mut versions: Vec<Versions> = files
        .iter()
        .map(|file| Versions {
            path: file.path.clone(),
            ..Versions::default()
        })
        .collect();
    fetch_many(client, slug, &jobs, |path, slot, text| {
        if let Some(entry) = versions.iter_mut().find(|v| v.path == *path) {
            match slot {
                Slot::Old => entry.old = text,
                Slot::New => entry.new = text,
                Slot::UpstreamOld => entry.upstream_old = text,
                Slot::UpstreamNew => entry.upstream_new = text,
            }
        }
    })?;
    let mut diff = RevisionDiff::default();
    let mut filtered_files = Vec::new();
    let mut filtered_patch = String::new();
    for file in files {
        let Some(v) = versions.iter().find(|v| v.path == file.path) else {
            continue;
        };
        if file.is_binary() {
            let header = diffgen::patch_from_github(std::slice::from_ref(file));
            diff.patch.push_str(&header);
            filtered_patch.push_str(&header);
            diff.files.push(file.clone());
            filtered_files.push(file.clone());
            continue;
        }
        let old = v.old.as_deref().unwrap_or("");
        let new = v.new.as_deref().unwrap_or("");
        if old == new {
            continue;
        }
        let groups = diffgen::change_groups(old, new);
        let noise = match (&v.upstream_old, &v.upstream_new) {
            (Some(a), Some(b)) if a != b => {
                let upstream = diffgen::change_groups(a, b);
                let noise = diffgen::classify_noise(&groups, &upstream);
                noise.iter().any(diffgen::GroupNoise::any).then_some(noise)
            }
            _ => None,
        };
        let mut file = file.clone();
        file.status = if old.is_empty() {
            FileStatus::Added
        } else if new.is_empty() {
            FileStatus::Removed
        } else {
            file.status
        };
        let all = diffgen::render_patch(&file, old, new, &groups, noise.as_deref(), false);
        for range in &all.noise_old {
            diff.rebased.push(RebasedRange {
                path: file.path.clone(),
                side: crate::model::Side::Left,
                start: range.start,
                end: range.end - 1,
            });
        }
        for range in &all.noise_new {
            diff.rebased.push(RebasedRange {
                path: file.path.clone(),
                side: crate::model::Side::Right,
                start: range.start,
                end: range.end - 1,
            });
        }
        let mut full_file = file.clone();
        full_file.additions = all.additions;
        full_file.deletions = all.deletions;
        diff.patch.push_str(&all.patch);
        diff.files.push(full_file);
        let kept = match &noise {
            Some(noise) => {
                diff.rebased_lines += noise.iter().map(diffgen::GroupNoise::count).sum::<usize>();
                diffgen::render_patch(&file, old, new, &groups, Some(noise), true)
            }
            None => all,
        };
        if kept.additions > 0 || kept.deletions > 0 {
            let mut kept_file = file.clone();
            kept_file.additions = kept.additions;
            kept_file.deletions = kept.deletions;
            filtered_patch.push_str(&kept.patch);
            filtered_files.push(kept_file);
        }
    }
    if diff.rebased_lines > 0 {
        diff.without_rebased = Some((filtered_files, filtered_patch));
    }
    Ok(diff)
}

#[derive(Clone, Copy)]
enum Slot {
    Old,
    New,
    UpstreamOld,
    UpstreamNew,
}

fn fetch_many(
    client: &Client,
    slug: &str,
    jobs: &[(&str, &str, &String, Slot)],
    mut on_file: impl FnMut(&String, Slot, Option<String>) + Send,
) -> Result<()> {
    let queue = Mutex::new(jobs.iter().collect::<Vec<_>>());
    let errors = Mutex::new(Vec::new());
    let on_file = Mutex::new(&mut on_file);
    let workers = 16.min(jobs.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let job = {
                        let mut queue = queue.lock().unwrap();
                        queue.pop()
                    };
                    let Some((sha, fetch_path, path, side)) = job else {
                        break;
                    };
                    match cache::fetch_file(client, slug, sha, fetch_path) {
                        Ok(text) => (on_file.lock().unwrap())(path, *side, text),
                        Err(error) => errors.lock().unwrap().push(error),
                    }
                }
            });
        }
    });
    let errors = errors.into_inner().unwrap();
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub enum TimelineItem {
    Commit(Commit),
    ForcePush(ForcePush),
    Review(Review),
    Comment(Comment),
    ThreadComment { thread: Thread, comment: Comment },
}

impl TimelineItem {
    pub fn at(&self) -> Timestamp {
        match self {
            TimelineItem::Commit(c) => c.date,
            TimelineItem::ForcePush(f) => f.at,
            TimelineItem::Review(r) => r.submitted_at.unwrap_or(Timestamp::UNIX_EPOCH),
            TimelineItem::Comment(c) => c.created_at,
            TimelineItem::ThreadComment { comment, .. } => comment.created_at,
        }
    }
}

pub fn timeline(pull: &PullRequest) -> Vec<TimelineItem> {
    let mut items = Vec::new();
    for commit in &pull.commits {
        items.push(TimelineItem::Commit(commit.clone()));
    }
    for push in &pull.force_pushes {
        items.push(TimelineItem::ForcePush(push.clone()));
    }
    for review in &pull.reviews {
        let empty_comment_review =
            review.state == crate::model::ReviewState::Commented && review.body.trim().is_empty();
        if review.submitted_at.is_some() && !empty_comment_review {
            items.push(TimelineItem::Review(review.clone()));
        }
    }
    for comment in &pull.comments {
        items.push(TimelineItem::Comment(comment.clone()));
    }
    for thread in &pull.threads {
        for comment in &thread.comments {
            items.push(TimelineItem::ThreadComment {
                thread: thread.clone(),
                comment: comment.clone(),
            });
        }
    }
    items.sort_by_key(TimelineItem::at);
    items
}
