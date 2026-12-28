//! Builders shared by unit tests.

use jiff::Timestamp;

use crate::model::{
    ChangedFile, Comment, Commit, FileStatus, ForcePush, PullRef, PullRequest, PullState, Review,
    ReviewDecision, ReviewState, Side, Thread,
};
use crate::session::Loaded;
use crate::store::{ViewedFile, Visit};

pub fn at(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).expect("valid timestamp")
}

pub fn pull_ref() -> PullRef {
    PullRef {
        owner: "o".into(),
        repo: "r".into(),
        number: 1,
    }
}

pub fn file(path: &str, status: FileStatus) -> ChangedFile {
    ChangedFile {
        path: path.into(),
        previous_path: None,
        status,
        additions: 0,
        deletions: 0,
        blob_sha: format!("blob-{path}"),
        patch: Some(String::new()),
    }
}

pub fn commit(sha: &str, parent: Option<&str>, seconds: i64) -> Commit {
    Commit {
        sha: sha.into(),
        parent: parent.map(str::to_string),
        headline: format!("commit {sha}"),
        message: format!("commit {sha}"),
        author: "author".into(),
        author_avatar: None,
        date: at(seconds),
    }
}

pub fn comment(author: &str, seconds: i64) -> Comment {
    Comment {
        id: seconds as u64,
        node_id: format!("comment-{seconds}"),
        author: author.into(),
        author_avatar: None,
        body: format!("comment by {author}"),
        created_at: at(seconds),
        url: String::new(),
        diff_hunk: None,
        review_id: None,
        reactions: Vec::new(),
    }
}

pub fn thread(path: &str, line: Option<u64>, comments: Vec<Comment>) -> Thread {
    Thread {
        node_id: format!("thread-{path}-{line:?}"),
        path: path.into(),
        line,
        original_line: line,
        start_line: None,
        side: Side::Right,
        resolved: false,
        outdated: false,
        original_commit: None,
        comments,
    }
}

pub fn review(author: &str, state: ReviewState, body: &str, seconds: Option<i64>) -> Review {
    Review {
        id: 1,
        author: author.into(),
        author_avatar: None,
        state,
        body: body.into(),
        submitted_at: seconds.map(at),
        commit_sha: None,
    }
}

pub fn force_push(before: &str, after: &str, seconds: i64) -> ForcePush {
    ForcePush {
        actor: "author".into(),
        at: at(seconds),
        before: before.into(),
        after: after.into(),
    }
}

/// An open pull request by `author`, viewed by `me`, with nothing on it.
pub fn pull_request() -> PullRequest {
    PullRequest {
        reference: pull_ref(),
        node_id: "PR_1".into(),
        title: "A pull request".into(),
        body: String::new(),
        author: "author".into(),
        author_avatar: None,
        state: PullState::Open,
        draft: false,
        created_at: at(0),
        updated_at: at(0),
        url: "https://github.com/o/r/pull/1".into(),
        base_ref: "main".into(),
        base_sha: "base".into(),
        head_ref: "feature".into(),
        head_sha: "head".into(),
        head_repo: None,
        additions: 0,
        deletions: 0,
        review_decision: ReviewDecision::None,
        labels: Vec::new(),
        commits: Vec::new(),
        reviews: Vec::new(),
        threads: Vec::new(),
        comments: Vec::new(),
        force_pushes: Vec::new(),
        viewer: "me".into(),
        viewer_avatar: None,
    }
}

pub fn loaded(pull: PullRequest, visit: Visit) -> Loaded {
    Loaded {
        pull,
        files: Vec::new(),
        merge_base: "merge-base".into(),
        visit,
        drafts: Vec::new(),
        notes: Vec::new(),
        viewed: Vec::<ViewedFile>::new(),
    }
}

pub fn visit(previous_opened_at: Option<i64>, previous_head_sha: Option<&str>) -> Visit {
    Visit {
        previous_opened_at: previous_opened_at.map(at),
        previous_head_sha: previous_head_sha.map(str::to_string),
    }
}
