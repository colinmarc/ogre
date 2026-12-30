use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PullRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// The scheme of the links the app registers itself for: a pull request's
/// GitHub URL with this in place of `https://`.
pub const LINK_SCHEME: &str = "ogre://";

impl PullRef {
    pub fn repo_slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

impl fmt::Display for PullRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}#{}", self.owner, self.repo, self.number)
    }
}

impl FromStr for PullRef {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let s = ["https://", "http://", LINK_SCHEME]
            .iter()
            .find_map(|scheme| s.strip_prefix(scheme))
            .and_then(|rest| rest.strip_prefix("github.com/"))
            .or_else(|| s.strip_prefix("github.com/"))
            .unwrap_or(s);
        let (slug, number) = if let Some((slug, rest)) = s.split_once("/pull/") {
            let number = rest.split(['/', '#', '?']).next().unwrap_or(rest);
            (slug, number)
        } else if let Some((slug, number)) = s.rsplit_once('#') {
            (slug, number)
        } else {
            anyhow::bail!("expected owner/repo#123 or a pull request URL, got {s:?}");
        };
        let (owner, repo) = slug
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("expected owner/repo in {s:?}"))?;
        let number = number
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid pull request number in {s:?}"))?;
        Ok(PullRef {
            owner: owner.to_string(),
            repo: repo.trim_end_matches(".git").to_string(),
            number,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PullSummary {
    pub reference: PullRef,
    pub title: String,
    pub author: String,
    pub author_avatar: Option<String>,
    pub state: PullState,
    pub draft: bool,
    pub updated_at: Timestamp,
    pub created_at: Timestamp,
    pub url: String,
    pub comment_count: u64,
    /// When someone other than the viewer last did something here, as far
    /// back as the recent timeline goes.
    pub others_active_at: Option<Timestamp>,
    /// Whether the most recent thing to happen was the viewer's own doing,
    /// such as a push or a comment.
    pub latest_is_own: bool,
    /// Whether this is the viewer's own pull request and nobody else has done
    /// anything on it yet. False when the timeline goes back further than was
    /// read, since someone may have.
    pub untouched_own: bool,
}

impl PullSummary {
    /// Whether there is something to look at since a visit at `opened_at`.
    /// The viewer's own activity moves `updated_at` too, so an update that
    /// ends with it only counts if someone else got in before.
    pub fn changed_since(&self, opened_at: Timestamp) -> bool {
        if self.updated_at <= opened_at {
            return false;
        }
        !self.latest_is_own || self.others_active_at.is_some_and(|at| at > opened_at)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    pub color: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PullRequest {
    pub reference: PullRef,
    pub node_id: String,
    pub title: String,
    pub body: String,
    pub author: String,
    pub author_avatar: Option<String>,
    pub state: PullState,
    pub draft: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub url: String,
    pub base_ref: String,
    pub base_sha: String,
    pub head_ref: String,
    pub head_sha: String,
    pub head_repo: Option<String>,
    pub additions: u64,
    pub deletions: u64,
    pub review_decision: ReviewDecision,
    pub labels: Vec<Label>,
    pub commits: Vec<Commit>,
    pub reviews: Vec<Review>,
    pub threads: Vec<Thread>,
    pub comments: Vec<Comment>,
    pub force_pushes: Vec<ForcePush>,
    pub viewer: String,
    pub viewer_avatar: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub parent: Option<String>,
    pub headline: String,
    pub message: String,
    pub author: String,
    pub author_avatar: Option<String>,
    pub date: Timestamp,
}

impl Commit {
    pub fn short_sha(&self) -> &str {
        &self.sha[..self.sha.len().min(8)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Review {
    pub id: u64,
    pub author: String,
    pub author_avatar: Option<String>,
    pub state: ReviewState,
    pub body: String,
    pub submitted_at: Option<Timestamp>,
    pub commit_sha: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn api_name(self) -> &'static str {
        match self {
            Side::Left => "LEFT",
            Side::Right => "RIGHT",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub node_id: String,
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub start_line: Option<u64>,
    pub side: Side,
    pub resolved: bool,
    pub outdated: bool,
    /// The commit the thread was started on, which `original_line` counts in.
    #[serde(default)]
    pub original_commit: Option<String>,
    pub comments: Vec<Comment>,
}

/// Something on a pull request that the reviewer has been to, which stops
/// it counting as new.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Seen {
    /// A comment, by its node id.
    Comment(String),
    Review(u64),
    Commit(String),
    /// A force-push, by the commit it left the branch on.
    ForcePush(String),
}

impl Seen {
    /// What it is kept under.
    pub fn key(&self) -> String {
        match self {
            Seen::Comment(node_id) => format!("comment:{node_id}"),
            Seen::Review(id) => format!("review:{id}"),
            Seen::Commit(sha) => format!("commit:{sha}"),
            Seen::ForcePush(sha) => format!("force-push:{sha}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    pub node_id: String,
    pub author: String,
    pub author_avatar: Option<String>,
    pub body: String,
    pub created_at: Timestamp,
    pub url: String,
    pub diff_hunk: Option<String>,
    /// The review a comment on the diff was sent with.
    #[serde(default)]
    pub review_id: Option<u64>,
    /// The reactions people have left, in GitHub's order. None has a count
    /// of zero.
    #[serde(default)]
    pub reactions: Vec<ReactionCount>,
}

impl Comment {
    /// Whether the viewer has left `reaction` here.
    pub fn reacted(&self, reaction: Reaction) -> bool {
        self.reactions
            .iter()
            .any(|r| r.reaction == reaction && r.mine)
    }

    /// Records that the viewer left `reaction`, or took it back. Doing
    /// either twice changes nothing the second time.
    pub fn set_reaction(&mut self, reaction: Reaction, on: bool) {
        match self.reactions.iter_mut().find(|r| r.reaction == reaction) {
            Some(existing) if existing.mine == on => {}
            Some(existing) if on => {
                existing.mine = true;
                existing.count += 1;
            }
            Some(existing) => {
                existing.mine = false;
                existing.count = existing.count.saturating_sub(1);
            }
            None if on => {
                self.reactions.push(ReactionCount {
                    reaction,
                    count: 1,
                    mine: true,
                });
                self.reactions.sort_by_key(|r| r.reaction);
            }
            None => {}
        }
        self.reactions.retain(|r| r.count > 0);
    }
}

/// The reactions GitHub has, in the order it shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Reaction {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

impl Reaction {
    pub const ALL: [Reaction; 8] = [
        Reaction::ThumbsUp,
        Reaction::ThumbsDown,
        Reaction::Laugh,
        Reaction::Hooray,
        Reaction::Confused,
        Reaction::Heart,
        Reaction::Rocket,
        Reaction::Eyes,
    ];

    /// What to call it in the interface.
    pub fn name(self) -> &'static str {
        match self {
            Reaction::ThumbsUp => "Thumbs up",
            Reaction::ThumbsDown => "Thumbs down",
            Reaction::Laugh => "Laugh",
            Reaction::Hooray => "Hooray",
            Reaction::Confused => "Confused",
            Reaction::Heart => "Heart",
            Reaction::Rocket => "Rocket",
            Reaction::Eyes => "Eyes",
        }
    }

    pub fn api_name(self) -> &'static str {
        match self {
            Reaction::ThumbsUp => "THUMBS_UP",
            Reaction::ThumbsDown => "THUMBS_DOWN",
            Reaction::Laugh => "LAUGH",
            Reaction::Hooray => "HOORAY",
            Reaction::Confused => "CONFUSED",
            Reaction::Heart => "HEART",
            Reaction::Rocket => "ROCKET",
            Reaction::Eyes => "EYES",
        }
    }

    pub fn from_api_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.api_name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionCount {
    pub reaction: Reaction,
    pub count: u64,
    /// Whether the viewer is one of those who left it.
    pub mine: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForcePush {
    pub actor: String,
    pub at: Timestamp,
    pub before: String,
    pub after: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileStatus {
    Added,
    Removed,
    Modified,
    Renamed,
    Copied,
    Changed,
    Unchanged,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub status: FileStatus,
    pub additions: u64,
    pub deletions: u64,
    pub blob_sha: String,
    pub patch: Option<String>,
}

impl ChangedFile {
    pub fn is_binary(&self) -> bool {
        self.patch.is_none() && self.status != FileStatus::Renamed
    }
}

/// The commits a diff runs between: its left side shows files as of `from`,
/// its right side as of `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRange {
    pub from: String,
    pub to: String,
}

impl CommitRange {
    /// The commit whose files the lines on `side` are numbered in.
    pub fn commit(&self, side: Side) -> &str {
        match side {
            Side::Left => &self.from,
            Side::Right => &self.to,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftComment {
    pub id: i64,
    pub path: String,
    pub side: Side,
    pub start_line: Option<u64>,
    pub line: u64,
    pub body: String,
    pub reply_to: Option<String>,
    pub created_at: Timestamp,
    /// The diff the comment was written on, when that was a commit or some
    /// other part of the pull request rather than all of it.
    #[serde(default)]
    pub on: Option<CommitRange>,
}

/// A note on a pull request that stays on this machine. Unlike a pending
/// comment it is never part of a review, and never sent to GitHub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: i64,
    /// The lines it is about.
    pub at: NoteLocation,
    pub body: String,
    /// Whether an agent wrote it, rather than the person reviewing.
    pub by_agent: bool,
    /// How much it matters, when whoever wrote it said.
    pub priority: Option<Priority>,
    pub created_at: Timestamp,
}

/// How much a note matters, P1 the most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Priority {
    P1,
    P2,
    P3,
}

impl Priority {
    pub fn name(self) -> &'static str {
        match self {
            Priority::P1 => "P1",
            Priority::P2 => "P2",
            Priority::P3 => "P3",
        }
    }
}

impl std::str::FromStr for Priority {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_uppercase().as_str() {
            "P1" => Ok(Priority::P1),
            "P2" => Ok(Priority::P2),
            "P3" => Ok(Priority::P3),
            _ => Err("expected P1, P2 or P3".to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteLocation {
    pub path: String,
    pub side: Side,
    pub start_line: Option<u64>,
    pub line: u64,
    /// The diff the note was written on, as for a [`DraftComment`].
    pub on: Option<CommitRange>,
}

impl Note {
    /// Who wrote it, as shown next to it.
    pub fn author(&self) -> &'static str {
        if self.by_agent { "agent" } else { "you" }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewVerdict {
    Approve,
    #[default]
    Comment,
    RequestChanges,
}

impl ReviewVerdict {
    pub fn api_event(self) -> &'static str {
        match self {
            ReviewVerdict::Approve => "APPROVE",
            ReviewVerdict::Comment => "COMMENT",
            ReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pull_references() -> anyhow::Result<()> {
        let expected = PullRef {
            owner: "zed-industries".into(),
            repo: "zed".into(),
            number: 42,
        };
        assert_eq!("zed-industries/zed#42".parse::<PullRef>()?, expected);
        assert_eq!(
            "https://github.com/zed-industries/zed/pull/42".parse::<PullRef>()?,
            expected
        );
        assert_eq!(
            "https://github.com/zed-industries/zed/pull/42/files#diff-abc".parse::<PullRef>()?,
            expected
        );
        assert!("zed".parse::<PullRef>().is_err());
        Ok(())
    }

    #[test]
    fn pull_references_tolerate_other_spellings() -> anyhow::Result<()> {
        let expected = PullRef {
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        };
        for text in [
            "  o/r#7  ",
            "github.com/o/r/pull/7",
            "http://github.com/o/r/pull/7?diff=split",
            "ogre://github.com/o/r/pull/7",
            "ogre://github.com/o/r/pull/7/files#diff-abc",
            "o/r.git#7",
        ] {
            assert_eq!(text.parse::<PullRef>()?, expected, "{text}");
        }
        for text in [
            "o/r",
            "r#7",
            "o/r#seven",
            "o/r/pull/",
            "ogre://github.com/o/r",
            "",
        ] {
            assert!(text.parse::<PullRef>().is_err(), "{text}");
        }
        Ok(())
    }

    #[test]
    fn pull_references_display_and_round_trip() -> anyhow::Result<()> {
        let reference = PullRef {
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        };
        assert_eq!(reference.to_string(), "o/r#7");
        assert_eq!(reference.repo_slug(), "o/r");
        assert_eq!(reference.to_string().parse::<PullRef>()?, reference);
        Ok(())
    }

    #[test]
    fn files_without_a_patch_are_binary_unless_renamed() {
        let mut file = ChangedFile {
            path: "a.png".into(),
            previous_path: None,
            status: FileStatus::Modified,
            additions: 0,
            deletions: 0,
            blob_sha: String::new(),
            patch: None,
        };
        assert!(file.is_binary());
        file.status = FileStatus::Renamed;
        assert!(!file.is_binary());
        file.status = FileStatus::Modified;
        file.patch = Some(String::new());
        assert!(!file.is_binary());
    }

    #[test]
    fn api_names() {
        assert_eq!(Side::Left.api_name(), "LEFT");
        assert_eq!(Side::Right.api_name(), "RIGHT");
        assert_eq!(ReviewVerdict::Approve.api_event(), "APPROVE");
        assert_eq!(ReviewVerdict::Comment.api_event(), "COMMENT");
        assert_eq!(ReviewVerdict::RequestChanges.api_event(), "REQUEST_CHANGES");
        assert_eq!(ReviewVerdict::default(), ReviewVerdict::Comment);
    }

    #[test]
    fn reactions_are_set_and_taken_back() {
        let mut comment = crate::testing::comment("bob", 1);
        comment.reactions = vec![ReactionCount {
            reaction: Reaction::Heart,
            count: 2,
            mine: false,
        }];
        let counts = |comment: &Comment| -> Vec<(Reaction, u64, bool)> {
            comment
                .reactions
                .iter()
                .map(|r| (r.reaction, r.count, r.mine))
                .collect()
        };

        comment.set_reaction(Reaction::Heart, true);
        comment.set_reaction(Reaction::Heart, true);
        comment.set_reaction(Reaction::ThumbsUp, true);
        assert!(comment.reacted(Reaction::Heart));
        assert_eq!(
            counts(&comment),
            [(Reaction::ThumbsUp, 1, true), (Reaction::Heart, 3, true)]
        );

        comment.set_reaction(Reaction::ThumbsUp, false);
        comment.set_reaction(Reaction::Heart, false);
        comment.set_reaction(Reaction::Eyes, false);
        assert!(!comment.reacted(Reaction::Heart));
        assert_eq!(counts(&comment), [(Reaction::Heart, 2, false)]);
    }

    #[test]
    fn reactions_round_trip_their_api_names() {
        for reaction in Reaction::ALL {
            assert_eq!(Reaction::from_api_name(reaction.api_name()), Some(reaction));
        }
        assert_eq!(Reaction::from_api_name("SHRUG"), None);
    }

    #[test]
    fn short_shas_never_overrun() {
        let mut commit = Commit {
            sha: "0123456789abcdef".into(),
            parent: None,
            headline: String::new(),
            message: String::new(),
            author: String::new(),
            author_avatar: None,
            date: Timestamp::UNIX_EPOCH,
        };
        assert_eq!(commit.short_sha(), "01234567");
        commit.sha = "abc".into();
        assert_eq!(commit.short_sha(), "abc");
    }
}
