use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use jiff::Timestamp;

use crate::cache;
use crate::diffgen;
use crate::format::{plural, split_path};
use crate::github::{Client, CommitComment};
use crate::model::{
    ChangedFile, Comment, Commit, CommitRange, DraftComment, FileStatus, ForcePush, Note,
    NoteLocation, PullRef, PullRequest, Review, ReviewVerdict, Side, Thread,
};
use crate::store::{Store, ViewedFile, Visit};

#[derive(Clone, Debug)]
pub struct Loaded {
    pub pull: PullRequest,
    pub files: Vec<ChangedFile>,
    pub merge_base: String,
    pub visit: Visit,
    pub drafts: Vec<DraftComment>,
    pub notes: Vec<Note>,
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
        ViewedFiles::new(&self.viewed).state(file)
    }
}

/// The files marked as viewed, each with the blob it had at the time.
#[derive(Clone, Debug, Default)]
pub struct ViewedFiles(HashMap<String, String>);

impl ViewedFiles {
    pub fn new(viewed: &[ViewedFile]) -> Self {
        Self(
            viewed
                .iter()
                .map(|v| (v.path.clone(), v.blob_sha.clone()))
                .collect(),
        )
    }

    pub fn state(&self, file: &ChangedFile) -> FileViewState {
        match self.0.get(&file.path) {
            None => FileViewState::Unviewed,
            Some(blob) if *blob == file.blob_sha => FileViewState::Viewed,
            Some(_) => FileViewState::ChangedSinceViewed,
        }
    }

    /// Whether `file` was marked viewed and has not changed since.
    pub fn contains(&self, file: &ChangedFile) -> bool {
        self.state(file) == FileViewState::Viewed
    }

    pub fn set(&mut self, file: &ChangedFile, viewed: bool) {
        if viewed {
            self.0.insert(file.path.clone(), file.blob_sha.clone());
        } else {
            self.0.remove(&file.path);
        }
    }

    pub fn count(&self, files: &[ChangedFile]) -> usize {
        files.iter().filter(|file| self.contains(file)).count()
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

    /// "1 new commit, 2 new comments"
    pub fn summary(&self) -> String {
        self.describe("new ")
    }

    /// "new: 1 commit, 2 comments"
    pub fn compact(&self) -> String {
        format!("new: {}", self.describe(""))
    }

    fn describe(&self, new: &str) -> String {
        let mut parts = Vec::new();
        if self.commits > 0 {
            parts.push(format!(
                "{} {new}commit{}",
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
                "{} {new}review{}",
                self.reviews,
                plural(self.reviews)
            ));
        }
        if self.comments > 0 {
            parts.push(format!(
                "{} {new}comment{}",
                self.comments,
                plural(self.comments)
            ));
        }
        parts.join(", ")
    }
}

/// Orders files so that each directory's files are together, as the file
/// list shows them.
fn sort_by_directory(files: &mut [ChangedFile]) {
    files.sort_by(|a, b| split_path(&a.path).cmp(&split_path(&b.path)));
}

/// How loading a pull request relates to the user's visits to it.
#[derive(Clone, Debug)]
pub enum Visiting {
    /// The pull request is being opened: a visit is recorded.
    Start,
    /// It is being refreshed during the visit that began with this state.
    Continue(Visit),
    /// It is being kept current during that visit, without the user asking.
    /// The visit moves on only while the head is still `head_sha`, the one
    /// on screen: a new head has not been seen until it is shown.
    Watch { visit: Visit, head_sha: String },
    /// It is only being read, as by the command line: nothing is recorded,
    /// and what is new is measured from the last time it was opened.
    Peek,
}

pub fn load(
    client: &Client,
    store: &Store,
    reference: &PullRef,
    visiting: Visiting,
) -> Result<Loaded> {
    let pull = client.pull_request(reference)?;
    let mut files = client.changed_files(reference)?;
    sort_by_directory(&mut files);
    let merge_base = client.merge_base(reference, &pull.base_sha, &pull.head_sha)?;
    let visit = resolve_visit(store, reference, &pull.head_sha, visiting)?;
    let drafts = store.drafts(reference)?;
    let notes = store.notes(reference)?;
    let viewed = store.viewed_files(reference)?;
    Ok(Loaded {
        pull,
        files,
        merge_base,
        visit,
        drafts,
        notes,
        viewed,
    })
}

fn resolve_visit(
    store: &Store,
    reference: &PullRef,
    head_sha: &str,
    visiting: Visiting,
) -> Result<Visit> {
    match visiting {
        Visiting::Start => store.record_visit(reference, head_sha),
        Visiting::Continue(visit) => {
            store.touch_visit(reference, head_sha)?;
            Ok(visit)
        }
        Visiting::Watch {
            visit,
            head_sha: shown,
        } => {
            if shown == head_sha {
                store.touch_visit(reference, head_sha)?;
            }
            Ok(visit)
        }
        Visiting::Peek => Ok(match store.last_visit(reference)? {
            Some((opened_at, head_sha)) => Visit {
                previous_opened_at: Some(opened_at),
                previous_head_sha: head_sha,
            },
            None => Visit::default(),
        }),
    }
}

#[derive(Clone, Debug)]
pub struct FileSources {
    pub path: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Runs `work` over every job on up to `workers` threads and returns the
/// results in job order. Every job runs even if an earlier one fails; the
/// first failure, in job order, is returned.
fn in_parallel<J: Sync, T: Send>(
    jobs: &[J],
    workers: usize,
    work: impl Fn(&J) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<T>>>> = Mutex::new(jobs.iter().map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..workers.max(1).min(jobs.len()) {
            scope.spawn(|| {
                loop {
                    let ix = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(ix) else { break };
                    let result = work(job);
                    results.lock().unwrap()[ix] = Some(result);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|result| result.expect("every job ran"))
        .collect()
}

/// Fetches both sides of every changed file, in the order of `files`.
pub fn fetch_sources(
    client: &Client,
    slug: &str,
    merge_base: &str,
    head_sha: &str,
    files: &[ChangedFile],
) -> Result<Vec<FileSources>> {
    in_parallel(files, 8, |file| {
        fetch_file_sources(client, slug, merge_base, head_sha, file)
    })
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
    let sources: HashMap<&str, &FileSources> =
        sources.iter().map(|s| (s.path.as_str(), s)).collect();
    let mut patch = String::new();
    for file in files {
        match sources.get(file.path.as_str()) {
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

/// The diff on screen, and the whole pull request's for comparison.
#[derive(Clone, Debug)]
pub struct Shown {
    pub range: CommitRange,
    pub whole: CommitRange,
    /// Whether `range` is a commit or some other part of the pull request.
    pub partial: bool,
}

impl Shown {
    /// The line a thread sits on in this diff, if it has one here. GitHub
    /// keeps a thread's line in the whole diff up to date, which serves for
    /// a side that shows the same commit as the whole diff does. Otherwise
    /// the thread is on the line it was started on, in the commit it was
    /// started on.
    pub fn thread_line(&self, thread: &Thread) -> Option<u64> {
        let commit = self.range.commit(thread.side);
        if commit == self.whole.commit(thread.side)
            && let Some(line) = thread.line
        {
            return Some(line);
        }
        let started_here =
            thread.side == Side::Right && thread.original_commit.as_deref() == Some(commit);
        thread
            .original_line
            .filter(|_| self.partial && started_here)
    }

    /// Whether a pending comment's line is one this diff shows: its side
    /// shows the same commit as the diff the comment was written on.
    pub fn has_draft(&self, draft: &DraftComment) -> bool {
        self.has_line(draft.side, draft.on.as_ref())
    }

    /// The same for a private note.
    pub fn has_note(&self, at: &NoteLocation) -> bool {
        self.has_line(at.side, at.on.as_ref())
    }

    pub fn has_line(&self, side: Side, on: Option<&CommitRange>) -> bool {
        let on = on.unwrap_or(&self.whole);
        on.commit(side) == self.range.commit(side)
    }

    /// Whether GitHub can take a comment on `side`: only on commits that
    /// are part of the pull request, or its merge base on the left.
    pub fn takes_comments(&self, side: Side, pull: &PullRequest) -> bool {
        let commit = self.range.commit(side);
        commit == self.whole.commit(side) || pull.commits.iter().any(|c| c.sha == commit)
    }
}

/// Rewrites a pending comment written on part of the pull request into the
/// terms GitHub takes: a commit, and a line of the pull request's diff as
/// it stood at that commit. Returns that commit with the comment.
///
/// GitHub numbers the right of that diff in the commit's files and the left
/// in the merge base's. So a line on the right of the diff the comment was
/// written on goes to the commit it leads to. A line on the left goes to the
/// same commit when the merge base already had it, and otherwise to the right
/// of the commit before, where it last stood.
pub fn place_draft(
    draft: &DraftComment,
    head: &str,
    merge_base: &str,
    file_at: impl Fn(&str) -> Result<Option<String>>,
) -> Result<(String, DraftComment)> {
    let Some(on) = &draft.on else {
        return Ok((head.to_string(), draft.clone()));
    };
    if draft.side == Side::Right || on.from == merge_base {
        return Ok((on.to.clone(), draft.clone()));
    }
    let base = file_at(merge_base)?.unwrap_or_default();
    let before = file_at(&on.from)?.unwrap_or_default();
    let in_base = |line: u64| diffgen::unchanged_line(&base, &before, line as usize);
    let start = draft.start_line.map(in_base);
    Ok(match (start, in_base(draft.line)) {
        (None, Some(line)) => (
            on.to.clone(),
            DraftComment {
                line: line as u64,
                ..draft.clone()
            },
        ),
        (Some(Some(start)), Some(line)) => (
            on.to.clone(),
            DraftComment {
                start_line: Some(start as u64),
                line: line as u64,
                ..draft.clone()
            },
        ),
        _ => (
            on.from.clone(),
            DraftComment {
                side: Side::Right,
                ..draft.clone()
            },
        ),
    })
}

/// Posts the pending comments and the verdict as one review. Comments written
/// on a commit or some other part of the pull request are attached to the
/// commit they belong to, by their position in GitHub's diff of the pull
/// request up to that commit. Nothing is posted unless every one has a place.
pub fn submit_review(
    client: &Client,
    store: &Store,
    loaded: &Loaded,
    verdict: ReviewVerdict,
    body: &str,
    drafts: &[DraftComment],
) -> Result<u64> {
    let id = post_review(client, loaded, verdict, body, drafts)?;
    store.clear_drafts(&loaded.pull.reference)?;
    Ok(id)
}

/// Posts one pending comment right away, as a review of its own with nothing
/// else in it. The rest of the pending review stays as it is.
pub fn submit_comment(
    client: &Client,
    store: &Store,
    loaded: &Loaded,
    draft: &DraftComment,
) -> Result<u64> {
    let id = post_review(
        client,
        loaded,
        ReviewVerdict::Comment,
        "",
        std::slice::from_ref(draft),
    )?;
    store.delete_draft(draft.id)?;
    Ok(id)
}

fn post_review(
    client: &Client,
    loaded: &Loaded,
    verdict: ReviewVerdict,
    body: &str,
    drafts: &[DraftComment],
) -> Result<u64> {
    let pull = &loaded.pull;
    let slug = pull.reference.repo_slug();
    let (on_commits, on_whole): (Vec<_>, Vec<_>) = drafts
        .iter()
        .cloned()
        .partition(|draft| draft.on.is_some() && draft.reply_to.is_none());
    let mut patches: HashMap<String, Vec<ChangedFile>> = HashMap::new();
    let mut comments = Vec::new();
    for draft in &on_commits {
        let (commit, placed) = place_draft(draft, &pull.head_sha, &loaded.merge_base, |sha| {
            cache::fetch_file(client, &slug, sha, &draft.path)
        })?;
        if !patches.contains_key(&commit) {
            let files = client.compare(&slug, &loaded.merge_base, &commit)?.files;
            patches.insert(commit.clone(), files);
        }
        comments.push(commit_comment(commit, &placed, &patches)?);
    }
    client.submit_review(
        &pull.reference,
        &pull.head_sha,
        verdict,
        body,
        &on_whole,
        &comments,
    )
}

/// Finds a placed comment's line in GitHub's diff up to its commit.
fn commit_comment(
    commit: String,
    placed: &DraftComment,
    patches: &HashMap<String, Vec<ChangedFile>>,
) -> Result<CommitComment> {
    let position = patches
        .get(&commit)
        .and_then(|files| files.iter().find(|file| file.path == placed.path))
        .and_then(|file| file.patch.as_deref())
        .and_then(|patch| diffgen::patch_position(patch, placed.side, placed.line));
    let Some(position) = position else {
        anyhow::bail!(
            "{}:{} isn't part of the pull request's diff at {}, so GitHub can't take a comment there",
            placed.path,
            placed.line,
            crate::format::short_sha(&commit)
        );
    };
    Ok(CommitComment {
        commit,
        path: placed.path.clone(),
        position,
        body: placed.body.clone(),
    })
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
    pub side: Side,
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
        let mut files = client.compare(slug, from, to)?.files;
        sort_by_directory(&mut files);
        return Ok(RevisionListing {
            files,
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
    Ok(RevisionListing {
        files: unlisted_files(paths),
        upstream,
    })
}

/// Stand-ins for files GitHub has not listed for a comparison: every path
/// that might differ, to be narrowed down by comparing contents. The empty
/// patch marks them as text, so that both sides get fetched.
fn unlisted_files(mut paths: Vec<String>) -> Vec<ChangedFile> {
    paths.sort();
    paths.dedup();
    let mut files: Vec<ChangedFile> = paths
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
    sort_by_directory(&mut files);
    files
}

/// The contents of one file at each end of a revision, and at each end of
/// what happened upstream in the meantime, where that is known.
#[derive(Default)]
struct Versions {
    old: Option<String>,
    new: Option<String>,
    upstream_old: Option<String>,
    upstream_new: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Old,
    New,
    UpstreamOld,
    UpstreamNew,
}

/// One file to fetch: `path` at `sha`, for the `slot` of `files[file]`.
#[derive(Debug, PartialEq, Eq)]
struct Fetch<'a> {
    sha: &'a str,
    path: &'a str,
    file: usize,
    slot: Slot,
}

fn plan_fetches<'a>(
    files: &'a [ChangedFile],
    from: &'a str,
    to: &'a str,
    upstream: Option<&'a (String, String)>,
) -> Vec<Fetch<'a>> {
    let mut fetches = Vec::new();
    for (ix, file) in files.iter().enumerate() {
        if file.is_binary() {
            continue;
        }
        let mut fetch = |sha: &'a str, path: &'a str, slot| {
            fetches.push(Fetch {
                sha,
                path,
                file: ix,
                slot,
            })
        };
        if file.status != FileStatus::Added {
            let old_path = file.previous_path.as_deref().unwrap_or(&file.path);
            fetch(from, old_path, Slot::Old);
        }
        if file.status != FileStatus::Removed {
            fetch(to, &file.path, Slot::New);
        }
        if let Some((upstream_from, upstream_to)) = upstream {
            fetch(upstream_from, &file.path, Slot::UpstreamOld);
            fetch(upstream_to, &file.path, Slot::UpstreamNew);
        }
    }
    fetches
}

pub fn revision_diff(
    client: &Client,
    slug: &str,
    from: &str,
    to: &str,
    files: &[ChangedFile],
    upstream: Option<(String, String)>,
) -> Result<RevisionDiff> {
    let fetches = plan_fetches(files, from, to, upstream.as_ref());
    let texts = in_parallel(&fetches, 16, |fetch| {
        cache::fetch_file(client, slug, fetch.sha, fetch.path)
    })?;
    let mut versions: Vec<Versions> = files.iter().map(|_| Versions::default()).collect();
    for (fetch, text) in fetches.iter().zip(texts) {
        let entry = &mut versions[fetch.file];
        match fetch.slot {
            Slot::Old => entry.old = text,
            Slot::New => entry.new = text,
            Slot::UpstreamOld => entry.upstream_old = text,
            Slot::UpstreamNew => entry.upstream_new = text,
        }
    }
    Ok(diff_versions(files, &versions))
}

/// Diffs each file's two versions. Files whose contents turn out to be
/// identical are dropped. Lines that changed the same way upstream are
/// classified as rebased, and a second patch without them is kept alongside.
fn diff_versions(files: &[ChangedFile], versions: &[Versions]) -> RevisionDiff {
    let mut diff = RevisionDiff::default();
    let mut kept_files = Vec::new();
    let mut kept_patch = String::new();
    for (file, v) in files.iter().zip(versions) {
        if file.is_binary() {
            let header = diffgen::patch_from_github(std::slice::from_ref(file));
            diff.patch.push_str(&header);
            kept_patch.push_str(&header);
            diff.files.push(file.clone());
            kept_files.push(file.clone());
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
        if old.is_empty() {
            file.status = FileStatus::Added;
        } else if new.is_empty() {
            file.status = FileStatus::Removed;
        }
        let with_counts = |rendered: &diffgen::Rendered| ChangedFile {
            additions: rendered.additions,
            deletions: rendered.deletions,
            ..file.clone()
        };
        let all = diffgen::render_patch(&file, old, new, &groups, noise.as_deref(), false);
        for (side, ranges) in [(Side::Left, &all.noise_old), (Side::Right, &all.noise_new)] {
            diff.rebased.extend(ranges.iter().map(|range| RebasedRange {
                path: file.path.clone(),
                side,
                start: range.start,
                end: range.end - 1,
            }));
        }
        diff.patch.push_str(&all.patch);
        diff.files.push(with_counts(&all));
        let kept = match &noise {
            Some(noise) => {
                diff.rebased_lines += noise.iter().map(diffgen::GroupNoise::count).sum::<usize>();
                diffgen::render_patch(&file, old, new, &groups, Some(noise), true)
            }
            None => all,
        };
        if kept.additions > 0 || kept.deletions > 0 {
            kept_patch.push_str(&kept.patch);
            kept_files.push(with_counts(&kept));
        }
    }
    if diff.rebased_lines > 0 {
        diff.without_rebased = Some((kept_files, kept_patch));
    }
    diff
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReviewState;
    use crate::store::ViewedFile;
    use crate::testing::{
        at, comment, commit, file, force_push, loaded, pull_request, review, thread, visit,
    };

    #[test]
    fn first_visit_has_nothing_new() {
        let mut pull = pull_request();
        pull.commits.push(commit("a", None, 10));
        let loaded = loaded(pull, visit(None, None));
        let new = loaded.whats_new();
        assert!(new.is_empty());
        assert_eq!(new.since, None);
        assert!(!loaded.is_new(at(10)));
    }

    #[test]
    fn whats_new_counts_activity_after_the_last_visit() {
        let mut pull = pull_request();
        pull.commits = vec![commit("a", None, 50), commit("b", Some("a"), 150)];
        pull.comments = vec![comment("author", 50), comment("author", 150)];
        pull.threads = vec![thread(
            "src/lib.rs",
            Some(3),
            vec![comment("author", 160), comment("author", 170)],
        )];
        pull.reviews = vec![
            review("other", ReviewState::Approved, "", Some(50)),
            review("other", ReviewState::Approved, "", Some(150)),
            review("other", ReviewState::Pending, "", None),
        ];
        pull.force_pushes = vec![force_push("x", "y", 150), force_push("y", "z", 180)];
        let loaded = loaded(pull, visit(Some(100), Some("old-head")));
        let new = loaded.whats_new();
        assert_eq!(new.since, Some(at(100)));
        assert_eq!(new.commits, 1);
        assert_eq!(new.comments, 3);
        assert_eq!(new.reviews, 1);
        assert_eq!(new.force_pushes, 2);
        assert!(new.head_changed);
        assert!(!new.is_empty());
        assert!(loaded.is_new(at(101)));
        assert!(!loaded.is_new(at(100)));
    }

    #[test]
    fn whats_new_ignores_the_viewers_own_activity() {
        let mut pull = pull_request();
        pull.comments = vec![comment("me", 150)];
        pull.threads = vec![thread("a.rs", Some(1), vec![comment("me", 150)])];
        pull.reviews = vec![review("me", ReviewState::Commented, "hi", Some(150))];
        let loaded = loaded(pull, visit(Some(100), Some("head")));
        let new = loaded.whats_new();
        assert!(new.is_empty());
        assert!(!new.head_changed);
    }

    #[test]
    fn whats_new_is_summarised_with_plurals() {
        let new = WhatsNew {
            since: Some(at(0)),
            commits: 1,
            comments: 2,
            reviews: 1,
            force_pushes: 2,
            head_changed: true,
        };
        assert_eq!(
            new.summary(),
            "1 new commit, 2 force-pushes, 1 new review, 2 new comments"
        );
        assert_eq!(
            new.compact(),
            "new: 1 commit, 2 force-pushes, 1 review, 2 comments"
        );
        let one = WhatsNew {
            force_pushes: 1,
            ..WhatsNew::default()
        };
        assert_eq!(one.summary(), "1 force-push");
        assert_eq!(WhatsNew::default().summary(), "");
    }

    #[test]
    fn file_view_state_follows_the_blob() {
        let mut loaded = loaded(pull_request(), visit(None, None));
        let seen = file("seen.rs", FileStatus::Modified);
        let stale = file("stale.rs", FileStatus::Modified);
        let fresh = file("fresh.rs", FileStatus::Modified);
        loaded.viewed = vec![
            ViewedFile {
                path: seen.path.clone(),
                blob_sha: seen.blob_sha.clone(),
            },
            ViewedFile {
                path: stale.path.clone(),
                blob_sha: "an older blob".into(),
            },
        ];
        assert_eq!(loaded.file_viewed(&seen), FileViewState::Viewed);
        assert_eq!(
            loaded.file_viewed(&stale),
            FileViewState::ChangedSinceViewed
        );
        assert_eq!(loaded.file_viewed(&fresh), FileViewState::Unviewed);
    }

    #[test]
    fn viewed_files_can_be_marked_and_counted() {
        let a = file("a.rs", FileStatus::Modified);
        let b = file("b.rs", FileStatus::Modified);
        let mut viewed = ViewedFiles::default();
        assert!(!viewed.contains(&a));
        viewed.set(&a, true);
        viewed.set(&b, true);
        assert_eq!(viewed.count(&[a.clone(), b.clone()]), 2);

        let mut changed = a.clone();
        changed.blob_sha = "a newer blob".into();
        assert!(!viewed.contains(&changed));
        assert_eq!(viewed.state(&changed), FileViewState::ChangedSinceViewed);
        assert_eq!(viewed.count(&[changed.clone(), b.clone()]), 1);

        viewed.set(&changed, false);
        assert_eq!(viewed.state(&changed), FileViewState::Unviewed);
        viewed.set(&b, false);
        assert_eq!(viewed.count(&[a, b]), 0);
    }

    #[test]
    fn full_patch_prefers_fetched_sources() {
        let mut with_sources = file("a.txt", FileStatus::Modified);
        with_sources.patch = Some("@@ -1 +1 @@\n-github\n+patch\n".into());
        let mut without = file("b.txt", FileStatus::Modified);
        without.patch = Some("@@ -1 +1 @@\n-only\n+github\n".into());
        let mut binary = file("c.png", FileStatus::Modified);
        binary.patch = None;
        binary.additions = 1;
        let sources = vec![
            FileSources {
                path: "a.txt".into(),
                old: Some("one\ntwo\n".into()),
                new: Some("one\nTWO\n".into()),
            },
            FileSources {
                path: "c.png".into(),
                old: None,
                new: None,
            },
        ];
        let patch = full_patch(&[with_sources, without, binary], &sources);
        assert!(patch.contains("@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n"));
        assert!(!patch.contains("-github"));
        assert!(patch.contains("-only\n+github\n"));
        assert!(patch.contains("Binary files a/c.png and b/c.png differ"));
        let order: Vec<usize> = ["a.txt", "b.txt", "c.png"]
            .iter()
            .map(|path| patch.find(&format!("diff --git a/{path}")).unwrap())
            .collect();
        assert!(order.is_sorted());
    }

    #[test]
    fn revision_ranges() {
        let root = Revision::Commit {
            index: 0,
            commit: commit("a", None, 1),
        };
        let child = Revision::Commit {
            index: 1,
            commit: commit("b", Some("a"), 2),
        };
        let since = Revision::SinceLastVisit { from: "old".into() };
        let push = Revision::Push {
            from: "p".into(),
            to: "q".into(),
            author: "author".into(),
            count: 2,
        };
        let forced = Revision::ForcePush(force_push("x", "y", 3));
        assert_eq!(root.range("head"), None);
        assert_eq!(child.range("head"), Some(("a".into(), "b".into())));
        assert_eq!(since.range("head"), Some(("old".into(), "head".into())));
        assert_eq!(push.range("head"), Some(("p".into(), "q".into())));
        assert_eq!(forced.range("head"), Some(("x".into(), "y".into())));
        assert!(child.is_linear() && push.is_linear());
        assert!(!since.is_linear() && !forced.is_linear());
        assert_eq!(since.title(), "Since your last visit");
        assert_eq!(child.title(), "commit b");
        assert_eq!(push.title(), "2 commits pushed by author");
        assert_eq!(forced.title(), "Force-push by author");
    }

    #[test]
    fn revisions_compare_by_kind_and_range() {
        let a = Revision::Commit {
            index: 1,
            commit: commit("b", Some("a"), 2),
        };
        let same_range_other_index = Revision::Commit {
            index: 7,
            commit: commit("b", Some("a"), 99),
        };
        let push_over_same_range = Revision::Push {
            from: "a".into(),
            to: "b".into(),
            author: "author".into(),
            count: 1,
        };
        assert!(a == same_range_other_index);
        assert!(a != push_over_same_range);
        assert!(
            Revision::SinceLastVisit { from: "x".into() }
                != Revision::SinceLastVisit { from: "y".into() }
        );
    }

    #[test]
    fn timeline_is_chronological_and_skips_empty_reviews() {
        let mut pull = pull_request();
        pull.commits = vec![commit("a", None, 30)];
        pull.force_pushes = vec![force_push("x", "y", 10)];
        pull.comments = vec![comment("other", 20)];
        pull.threads = vec![thread(
            "a.rs",
            Some(1),
            vec![comment("other", 50), comment("me", 40)],
        )];
        pull.reviews = vec![
            review("other", ReviewState::Commented, "  ", Some(5)),
            review("other", ReviewState::Commented, "see below", Some(45)),
            review("other", ReviewState::Approved, "", Some(60)),
            review("me", ReviewState::Pending, "draft", None),
        ];
        let kinds: Vec<(&str, i64)> = timeline(&pull)
            .iter()
            .map(|item| {
                let kind = match item {
                    TimelineItem::Commit(_) => "commit",
                    TimelineItem::ForcePush(_) => "force-push",
                    TimelineItem::Review(_) => "review",
                    TimelineItem::Comment(_) => "comment",
                    TimelineItem::ThreadComment { .. } => "thread",
                };
                (kind, item.at().as_second())
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("force-push", 10),
                ("comment", 20),
                ("commit", 30),
                ("thread", 40),
                ("review", 45),
                ("thread", 50),
                ("review", 60),
            ]
        );
    }

    #[test]
    fn parallel_work_keeps_job_order() -> Result<()> {
        let jobs: Vec<usize> = (0..100).collect();
        let doubled = in_parallel(&jobs, 8, |n| Ok(n * 2))?;
        assert_eq!(doubled, jobs.iter().map(|n| n * 2).collect::<Vec<_>>());
        assert!(in_parallel(&[] as &[usize], 8, |n| Ok(*n))?.is_empty());
        assert_eq!(in_parallel(&[7], 1, |n| Ok(*n))?, [7]);
        Ok(())
    }

    #[test]
    fn parallel_work_reports_the_first_failure_after_running_everything() {
        let ran = AtomicUsize::new(0);
        let jobs: Vec<usize> = (0..20).collect();
        let result = in_parallel(&jobs, 4, |n| {
            ran.fetch_add(1, Ordering::Relaxed);
            if *n == 5 || *n == 15 {
                anyhow::bail!("job {n} failed")
            }
            Ok(*n)
        });
        assert_eq!(result.unwrap_err().to_string(), "job 5 failed");
        assert_eq!(ran.load(Ordering::Relaxed), 20);
    }

    #[test]
    fn files_sort_by_directory_then_name() {
        let mut files: Vec<ChangedFile> =
            ["src/b.rs", "z.txt", "src/app/a.rs", "src/a.rs", "a.txt"]
                .iter()
                .map(|path| file(path, FileStatus::Modified))
                .collect();
        sort_by_directory(&mut files);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            ["a.txt", "z.txt", "src/a.rs", "src/b.rs", "src/app/a.rs"]
        );
    }

    #[test]
    fn unlisted_files_are_unique_text_files() {
        let files = unlisted_files(vec![
            "src/b.rs".into(),
            "src/app/a.rs".into(),
            "a.rs".into(),
            "src/b.rs".into(),
        ]);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.rs", "src/b.rs", "src/app/a.rs"]);
        assert!(files.iter().all(|f| !f.is_binary()));
    }

    fn slots(fetches: &[Fetch<'_>], file: usize) -> Vec<(Slot, String)> {
        fetches
            .iter()
            .filter(|f| f.file == file)
            .map(|f| (f.slot, format!("{}@{}", f.path, f.sha)))
            .collect()
    }

    #[test]
    fn fetches_cover_the_sides_that_exist() {
        let mut renamed = file("new.rs", FileStatus::Renamed);
        renamed.previous_path = Some("old.rs".into());
        let mut binary = file("logo.png", FileStatus::Modified);
        binary.patch = None;
        let files = [
            file("mod.rs", FileStatus::Modified),
            file("added.rs", FileStatus::Added),
            file("removed.rs", FileStatus::Removed),
            renamed,
            binary,
        ];
        let fetches = plan_fetches(&files, "from", "to", None);
        assert_eq!(
            slots(&fetches, 0),
            [
                (Slot::Old, "mod.rs@from".into()),
                (Slot::New, "mod.rs@to".into())
            ]
        );
        assert_eq!(slots(&fetches, 1), [(Slot::New, "added.rs@to".into())]);
        assert_eq!(slots(&fetches, 2), [(Slot::Old, "removed.rs@from".into())]);
        assert_eq!(
            slots(&fetches, 3),
            [
                (Slot::Old, "old.rs@from".into()),
                (Slot::New, "new.rs@to".into())
            ]
        );
        assert!(slots(&fetches, 4).is_empty());
    }

    #[test]
    fn fetches_include_upstream_when_the_base_moved() {
        let files = [file("mod.rs", FileStatus::Modified)];
        let upstream = ("base1".to_string(), "base2".to_string());
        let fetches = plan_fetches(&files, "from", "to", Some(&upstream));
        assert_eq!(
            slots(&fetches, 0),
            [
                (Slot::Old, "mod.rs@from".into()),
                (Slot::New, "mod.rs@to".into()),
                (Slot::UpstreamOld, "mod.rs@base1".into()),
                (Slot::UpstreamNew, "mod.rs@base2".into()),
            ]
        );
    }

    fn versions(old: Option<&str>, new: Option<&str>) -> Versions {
        Versions {
            old: old.map(str::to_string),
            new: new.map(str::to_string),
            ..Versions::default()
        }
    }

    #[test]
    fn unchanged_files_drop_out_of_a_revision() {
        let files = [
            file("same.rs", FileStatus::Modified),
            file("changed.rs", FileStatus::Modified),
            file("missing.rs", FileStatus::Modified),
        ];
        let diff = diff_versions(
            &files,
            &[
                versions(Some("a\n"), Some("a\n")),
                versions(Some("a\nb\n"), Some("a\nB\nc\n")),
                versions(None, None),
            ],
        );
        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path, "changed.rs");
        assert_eq!((diff.files[0].additions, diff.files[0].deletions), (2, 1));
        assert!(
            diff.patch
                .starts_with("diff --git a/changed.rs b/changed.rs\n")
        );
        assert!(diff.patch.ends_with("@@ -1,2 +1,3 @@\n a\n-b\n+B\n+c\n"));
        assert!(diff.rebased.is_empty());
        assert_eq!(diff.rebased_lines, 0);
        assert!(diff.without_rebased.is_none());
    }

    #[test]
    fn files_that_appear_or_vanish_change_status() {
        let files = [
            file("appears.rs", FileStatus::Modified),
            file("vanishes.rs", FileStatus::Modified),
        ];
        let diff = diff_versions(
            &files,
            &[versions(None, Some("a\n")), versions(Some("a\n"), None)],
        );
        assert_eq!(diff.files[0].status, FileStatus::Added);
        assert_eq!(diff.files[1].status, FileStatus::Removed);
        assert!(diff.patch.contains(
            "new file mode 100644\n--- /dev/null\n+++ b/appears.rs\n@@ -0,0 +1,1 @@\n+a\n"
        ));
        assert!(diff.patch.contains(
            "deleted file mode 100644\n--- a/vanishes.rs\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-a\n"
        ));
    }

    #[test]
    fn binary_files_are_listed_without_contents() {
        let mut binary = file("logo.png", FileStatus::Modified);
        binary.patch = None;
        binary.additions = 1;
        let diff = diff_versions(&[binary], &[Versions::default()]);
        assert_eq!(diff.files.len(), 1);
        assert!(
            diff.patch
                .contains("Binary files a/logo.png and b/logo.png differ")
        );
    }

    #[test]
    fn rebased_lines_are_marked_and_a_patch_without_them_is_kept() {
        let files = [
            file("mixed.rs", FileStatus::Modified),
            file("only_rebased.rs", FileStatus::Modified),
            file("own.rs", FileStatus::Modified),
        ];
        let mixed = Versions {
            old: Some("a\nb\nc\nd\n".into()),
            new: Some("a\nB\nc\nD\n".into()),
            upstream_old: Some("b\n".into()),
            upstream_new: Some("B\n".into()),
        };
        let only_rebased = Versions {
            old: Some("x\n".into()),
            new: Some("y\n".into()),
            upstream_old: Some("x\n".into()),
            upstream_new: Some("y\n".into()),
        };
        let own = Versions {
            old: Some("1\n".into()),
            new: Some("2\n".into()),
            upstream_old: Some("same\n".into()),
            upstream_new: Some("same\n".into()),
        };
        let diff = diff_versions(&files, &[mixed, only_rebased, own]);

        assert_eq!(diff.files.len(), 3);
        assert_eq!(diff.rebased_lines, 4);
        let ranges: Vec<(&str, Side, usize, usize)> = diff
            .rebased
            .iter()
            .map(|r| (r.path.as_str(), r.side, r.start, r.end))
            .collect();
        assert_eq!(
            ranges,
            [
                ("mixed.rs", Side::Left, 2, 2),
                ("mixed.rs", Side::Right, 2, 2),
                ("only_rebased.rs", Side::Left, 1, 1),
                ("only_rebased.rs", Side::Right, 1, 1),
            ]
        );

        let (kept_files, kept_patch) = diff.without_rebased.as_ref().unwrap();
        let kept: Vec<(&str, u64, u64)> = kept_files
            .iter()
            .map(|f| (f.path.as_str(), f.additions, f.deletions))
            .collect();
        assert_eq!(kept, [("mixed.rs", 1, 1), ("own.rs", 1, 1)]);
        assert!(kept_patch.contains("@@ -1,4 +1,4 @@\n a\n B\n c\n-d\n+D\n"));
        assert!(!kept_patch.contains("only_rebased.rs"));
        assert!(diff.patch.contains("only_rebased.rs"));
        assert_eq!((diff.files[0].additions, diff.files[0].deletions), (2, 2));
    }

    #[test]
    fn upstream_changes_elsewhere_are_not_noise() {
        let files = [file("a.rs", FileStatus::Modified)];
        let v = Versions {
            old: Some("a\n".into()),
            new: Some("b\n".into()),
            upstream_old: Some("p\n".into()),
            upstream_new: Some("q\n".into()),
        };
        let diff = diff_versions(&files, &[v]);
        assert_eq!(diff.rebased_lines, 0);
        assert!(diff.without_rebased.is_none());
        assert_eq!(diff.files.len(), 1);
    }

    #[test]
    fn peeking_leaves_no_trace_of_a_visit() -> Result<()> {
        let store = Store::open_in_memory()?;
        let pull = crate::testing::pull_ref();
        let peeked = resolve_visit(&store, &pull, "head", Visiting::Peek)?;
        assert!(peeked.previous_opened_at.is_none() && peeked.previous_head_sha.is_none());
        assert!(store.last_visit(&pull)?.is_none());

        resolve_visit(&store, &pull, "one", Visiting::Start)?;
        let (opened_at, _) = store.last_visit(&pull)?.unwrap();
        let peeked = resolve_visit(&store, &pull, "two", Visiting::Peek)?;
        assert_eq!(peeked.previous_opened_at, Some(opened_at));
        assert_eq!(peeked.previous_head_sha.as_deref(), Some("one"));
        let (still_opened_at, head) = store.last_visit(&pull)?.unwrap();
        assert_eq!(still_opened_at, opened_at);
        assert_eq!(head.as_deref(), Some("one"));
        Ok(())
    }

    #[test]
    fn continuing_a_visit_keeps_its_baseline_and_notes_the_head() -> Result<()> {
        let store = Store::open_in_memory()?;
        let pull = crate::testing::pull_ref();
        let started = resolve_visit(&store, &pull, "one", Visiting::Start)?;
        assert!(started.previous_opened_at.is_none());
        let baseline = crate::testing::visit(Some(100), Some("zero"));
        // Watching records nothing once the head has moved.
        let watching = Visiting::Watch {
            visit: baseline.clone(),
            head_sha: "one".into(),
        };
        resolve_visit(&store, &pull, "two", watching)?;
        let (_, head) = store.last_visit(&pull)?.unwrap();
        assert_eq!(head.as_deref(), Some("one"));
        let continued = resolve_visit(&store, &pull, "two", Visiting::Continue(baseline))?;
        assert_eq!(continued.previous_opened_at, Some(at(100)));
        assert_eq!(continued.previous_head_sha.as_deref(), Some("zero"));
        let (_, head) = store.last_visit(&pull)?.unwrap();
        assert_eq!(head.as_deref(), Some("two"));
        Ok(())
    }

    fn range(from: &str, to: &str) -> CommitRange {
        CommitRange {
            from: from.into(),
            to: to.into(),
        }
    }

    fn draft(
        side: Side,
        start_line: Option<u64>,
        line: u64,
        on: Option<CommitRange>,
    ) -> DraftComment {
        DraftComment {
            id: line as i64,
            path: "a.rs".into(),
            side,
            start_line,
            line,
            body: String::new(),
            reply_to: None,
            created_at: at(0),
            on,
        }
    }

    /// The whole pull request, or the commit `p` to `c` in the middle of it.
    fn shown(partial: Option<(&str, &str)>) -> Shown {
        let whole = range("merge-base", "head");
        Shown {
            range: partial.map_or(whole.clone(), |(from, to)| range(from, to)),
            whole,
            partial: partial.is_some(),
        }
    }

    #[test]
    fn pending_comments_show_where_their_commit_does() {
        let whole = draft(Side::Right, None, 1, None);
        let whole_left = draft(Side::Left, None, 1, None);
        let on_commit = draft(Side::Right, None, 1, Some(range("p", "c")));
        let on_removed = draft(Side::Left, None, 1, Some(range("p", "c")));
        let has = |shown: &Shown| {
            [&whole, &whole_left, &on_commit, &on_removed].map(|draft| shown.has_draft(draft))
        };
        assert_eq!(has(&shown(None)), [true, true, false, false]);
        assert_eq!(has(&shown(Some(("p", "c")))), [false, false, true, true]);
        // The commit after shows what `c` left on its left, the last commit
        // shows the head on its right, and the first the merge base.
        assert_eq!(has(&shown(Some(("c", "d")))), [false, false, false, false]);
        assert_eq!(has(&shown(Some(("x", "c")))), [false, false, true, false]);
        assert_eq!(
            has(&shown(Some(("d", "head")))),
            [true, false, false, false]
        );
        assert_eq!(
            has(&shown(Some(("merge-base", "p")))),
            [false, true, false, false]
        );
    }

    #[test]
    fn threads_show_on_the_commit_they_were_started_on() {
        let mut current = thread("a.rs", Some(9), Vec::new());
        current.original_line = Some(4);
        current.original_commit = Some("c".into());
        let mut outdated = current.clone();
        outdated.line = None;
        let mut left = current.clone();
        left.side = Side::Left;
        let lines =
            |shown: &Shown| [&current, &outdated, &left].map(|thread| shown.thread_line(thread));
        assert_eq!(lines(&shown(None)), [Some(9), None, Some(9)]);
        assert_eq!(lines(&shown(Some(("p", "c")))), [Some(4), Some(4), None]);
        assert_eq!(lines(&shown(Some(("d", "head")))), [Some(9), None, None]);
        assert_eq!(
            lines(&shown(Some(("merge-base", "p")))),
            [None, None, Some(9)]
        );
    }

    #[test]
    fn comments_are_only_taken_on_commits_in_the_pull_request() {
        let mut pull = pull_request();
        pull.commits = vec![
            commit("p", Some("merge-base"), 1),
            commit("head", Some("p"), 2),
        ];
        let takes =
            |shown: Shown| [Side::Left, Side::Right].map(|side| shown.takes_comments(side, &pull));
        assert_eq!(takes(shown(None)), [true, true]);
        assert_eq!(takes(shown(Some(("p", "head")))), [true, true]);
        assert_eq!(takes(shown(Some(("merge-base", "p")))), [true, true]);
        // A force-push away from a commit that is gone.
        assert_eq!(takes(shown(Some(("gone", "head")))), [false, true]);
        assert_eq!(takes(shown(Some(("p", "gone")))), [true, false]);
    }

    #[test]
    fn pending_comments_are_placed_in_githubs_terms() -> Result<()> {
        // The merge base, then the file before the commit commented on,
        // which has already gained a line at the top.
        let file_at = |sha: &str| {
            Ok(Some(
                match sha {
                    "merge-base" => "one\ntwo\nthree\n",
                    "p" => "zero\none\ntwo\nthree\n",
                    other => panic!("unexpected fetch of {other}"),
                }
                .to_string(),
            ))
        };
        let place = |draft: &DraftComment| -> Result<_> {
            let (commit, placed) = place_draft(draft, "head", "merge-base", file_at)?;
            Ok((commit, placed.side, placed.start_line, placed.line))
        };
        let on = || Some(range("p", "c"));
        // The whole diff goes to the head as it is.
        assert_eq!(
            place(&draft(Side::Left, Some(2), 3, None))?,
            ("head".into(), Side::Left, Some(2), 3)
        );
        // A line of the commit goes to the commit.
        assert_eq!(
            place(&draft(Side::Right, Some(2), 3, on()))?,
            ("c".into(), Side::Right, Some(2), 3)
        );
        // A line the commit removed that the merge base had is counted there.
        assert_eq!(
            place(&draft(Side::Left, Some(3), 4, on()))?,
            ("c".into(), Side::Left, Some(2), 3)
        );
        // One that an earlier commit added only exists in that commit.
        assert_eq!(
            place(&draft(Side::Left, None, 1, on()))?,
            ("p".into(), Side::Right, None, 1)
        );
        assert_eq!(
            place(&draft(Side::Left, Some(1), 2, on()))?,
            ("p".into(), Side::Right, Some(1), 2)
        );
        // The first commit's left is the merge base itself: nothing to fetch.
        assert_eq!(
            place(&draft(Side::Left, None, 2, Some(range("merge-base", "p"))))?,
            ("p".into(), Side::Left, None, 2)
        );
        Ok(())
    }

    #[test]
    fn a_placed_comment_is_found_in_the_diff_up_to_its_commit() -> Result<()> {
        let mut changed = file("a.rs", FileStatus::Modified);
        changed.patch = Some("@@ -1,2 +1,3 @@\n one\n+new\n two".into());
        let patches = HashMap::from([("c".to_string(), vec![changed])]);
        let mut placed = draft(Side::Right, None, 2, None);
        placed.body = "why".into();
        assert_eq!(
            commit_comment("c".into(), &placed, &patches)?,
            CommitComment {
                commit: "c".into(),
                path: "a.rs".into(),
                position: 2,
                body: "why".into(),
            }
        );
        // A line outside the diff, a file outside it, and an unknown commit.
        assert!(commit_comment("c".into(), &draft(Side::Right, None, 9, None), &patches).is_err());
        placed.path = "b.rs".into();
        assert!(commit_comment("c".into(), &placed, &patches).is_err());
        assert!(commit_comment("d".into(), &placed, &patches).is_err());
        Ok(())
    }
}
