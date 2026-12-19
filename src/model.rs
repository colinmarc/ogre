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
        let s = s
            .strip_prefix("https://github.com/")
            .or_else(|| s.strip_prefix("http://github.com/"))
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
    pub comments: Vec<Comment>,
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
}
