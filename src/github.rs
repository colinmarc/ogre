use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::model::{
    ChangedFile, Comment, Commit, DraftComment, FileStatus, ForcePush, Label, PullRef, PullRequest,
    PullState, PullSummary, Reaction, ReactionCount, Review, ReviewDecision, ReviewState,
    ReviewVerdict, Side, Thread,
};

const API: &str = "https://api.github.com";
const USER_AGENT: &str = "ogre (https://github.com/colinmarc/ogre)";

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    token: Arc<str>,
}

pub fn discover_token() -> Result<String> {
    for var in ["OGRE_GITHUB_TOKEN", "GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(token) = std::env::var(var)
            && !token.trim().is_empty()
        {
            return Ok(token.trim().to_string());
        }
    }
    let output = Command::new("gh")
        .args(["auth", "token"])
        .output()
        .context("running `gh auth token`; set GITHUB_TOKEN or install gh")?;
    if !output.status.success() {
        bail!(
            "`gh auth token` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let token = String::from_utf8(output.stdout)?.trim().to_string();
    if token.is_empty() {
        bail!("`gh auth token` returned nothing; run `gh auth login`");
    }
    Ok(token)
}

impl Client {
    pub fn new(token: String) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(120)))
            .user_agent(USER_AGENT)
            .build();
        Self {
            agent: config.into(),
            token: token.into(),
        }
    }

    pub fn from_environment() -> Result<Self> {
        Ok(Self::new(discover_token()?))
    }

    fn get(&self, url: &str, accept: &str) -> Result<ureq::http::Response<ureq::Body>> {
        let url = if url.starts_with("http") {
            url.to_string()
        } else {
            format!("{API}{url}")
        };
        let response = self
            .agent
            .get(&url)
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("Accept", accept)
            .header("X-GitHub-Api-Version", "2022-11-28")
            .call()
            .with_context(|| format!("GET {url}"))?;
        check_status(url, response)
    }

    pub fn get_json(&self, url: &str) -> Result<Value> {
        let mut response = self.get(url, "application/vnd.github+json")?;
        Ok(response.body_mut().read_json()?)
    }

    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let mut response = self.get(url, "*/*")?;
        Ok(response
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024 * 1024)
            .read_to_vec()?)
    }

    pub fn post_json(&self, url: &str, body: Value) -> Result<Value> {
        let url = format!("{API}{url}");
        let response = self
            .agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send_json(body)
            .with_context(|| format!("POST {url}"))?;
        let mut response = check_status(url, response)?;
        Ok(response.body_mut().read_json()?)
    }

    pub fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let response = self
            .agent
            .post(&format!("{API}/graphql"))
            .header("Authorization", &format!("Bearer {}", self.token))
            .send_json(json!({ "query": query, "variables": variables }))
            .context("POST /graphql")?;
        let mut response = check_status(format!("{API}/graphql"), response)?;
        let body: Value = response.body_mut().read_json()?;
        if let Some(errors) = body.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            let messages: Vec<&str> = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect();
            if body.get("data").is_none_or(Value::is_null) {
                bail!("GraphQL: {}", messages.join("; "));
            }
            log::warn!("GraphQL partial errors: {}", messages.join("; "));
        }
        body.get("data")
            .cloned()
            .ok_or_else(|| anyhow!("GraphQL response without data"))
    }

    pub fn search_pulls(&self, query: &str) -> Result<Vec<PullSummary>> {
        let data = self.graphql(SEARCH_QUERY, json!({ "query": query }))?;
        let viewer = str_at(&data, "/viewer/login");
        let mut pulls = Vec::new();
        for node in array_at(&data, "/search/nodes") {
            if node.get("number").is_none() {
                continue;
            }
            let slug = str_at(node, "/repository/nameWithOwner");
            let (owner, repo) = slug.split_once('/').unwrap_or((slug, ""));
            let updated_at = timestamp_at(node, "/updatedAt")?;
            let (others_active_at, latest_is_own) = recent_activity(node, viewer, updated_at);
            pulls.push(PullSummary {
                reference: PullRef {
                    owner: owner.to_string(),
                    repo: repo.to_string(),
                    number: node["number"].as_u64().unwrap_or_default(),
                },
                title: str_at(node, "/title").to_string(),
                author: str_at(node, "/author/login").to_string(),
                author_avatar: avatar_at(node, "/author/avatarUrl"),
                state: parse_state(str_at(node, "/state")),
                draft: node["isDraft"].as_bool().unwrap_or(false),
                updated_at,
                created_at: timestamp_at(node, "/createdAt")?,
                url: str_at(node, "/url").to_string(),
                comment_count: node["totalCommentsCount"].as_u64().unwrap_or(0),
                others_active_at,
                latest_is_own,
                untouched_own: untouched_own(node, viewer, others_active_at),
            });
        }
        Ok(pulls)
    }

    pub fn pull_request(&self, reference: &PullRef) -> Result<PullRequest> {
        let variables = json!({
            "owner": reference.owner,
            "name": reference.repo,
            "number": reference.number,
        });
        let data = self.graphql(&expand(PULL_QUERY), variables)?;
        let pr = data
            .pointer("/repository/pullRequest")
            .filter(|v| !v.is_null())
            .ok_or_else(|| anyhow!("{reference} not found"))?;
        let commits = self.paginate(pr, "commits", reference, COMMITS_PAGE)?;
        let threads = self.paginate(pr, "reviewThreads", reference, THREADS_PAGE)?;
        parse_pull_request(reference, &data, pr, &commits, &threads)
    }

    fn paginate(
        &self,
        pr: &Value,
        connection: &str,
        reference: &PullRef,
        page_query: &str,
    ) -> Result<Vec<Value>> {
        let mut nodes: Vec<Value> = array_at(pr, &format!("/{connection}/nodes")).to_vec();
        let mut page_info = pr.pointer(&format!("/{connection}/pageInfo")).cloned();
        while let Some(info) = &page_info
            && info["hasNextPage"].as_bool().unwrap_or(false)
        {
            let cursor = info["endCursor"].clone();
            let variables = json!({
                "owner": reference.owner,
                "name": reference.repo,
                "number": reference.number,
                "cursor": cursor,
            });
            let data = self.graphql(&expand(page_query), variables)?;
            let path = format!("/repository/pullRequest/{connection}");
            let page = data
                .pointer(&path)
                .ok_or_else(|| anyhow!("missing {connection} page"))?;
            nodes.extend(array_at(page, "/nodes").iter().cloned());
            page_info = page.get("pageInfo").cloned();
        }
        Ok(nodes)
    }

    pub fn changed_files(&self, reference: &PullRef) -> Result<Vec<ChangedFile>> {
        let mut files = Vec::new();
        for page in 1.. {
            let url = format!(
                "/repos/{}/{}/pulls/{}/files?per_page=100&page={page}",
                reference.owner, reference.repo, reference.number
            );
            let batch = self.get_json(&url)?;
            let batch = batch.as_array().cloned().unwrap_or_default();
            let done = batch.len() < 100;
            for file in batch {
                files.push(parse_changed_file(&file));
            }
            if done {
                break;
            }
        }
        Ok(files)
    }

    pub fn merge_base(&self, reference: &PullRef, base: &str, head: &str) -> Result<String> {
        let url = format!(
            "/repos/{}/{}/compare/{base}...{head}?per_page=1",
            reference.owner, reference.repo
        );
        let data = self.get_json(&url)?;
        Ok(str_at(&data, "/merge_base_commit/sha").to_string())
    }

    pub fn compare(&self, slug: &str, base: &str, head: &str) -> Result<Comparison> {
        let data = self.get_json(&format!("/repos/{slug}/compare/{base}...{head}?per_page=1"))?;
        Ok(Comparison {
            merge_base: str_at(&data, "/merge_base_commit/sha").to_string(),
            files: array_at(&data, "/files")
                .iter()
                .map(parse_changed_file)
                .collect(),
        })
    }

    pub fn file_at(&self, slug: &str, sha: &str, path: &str) -> Result<Option<String>> {
        let encoded: Vec<String> = path.split('/').map(percent_encode).collect();
        let url = format!("/repos/{slug}/contents/{}?ref={sha}", encoded.join("/"));
        let mut response = match self.get(&url, "application/vnd.github.raw+json") {
            Ok(response) => response,
            Err(error) if error.to_string().contains("HTTP 404") => return Ok(None),
            Err(error) => return Err(error),
        };
        let bytes = response
            .body_mut()
            .with_config()
            .limit(128 * 1024 * 1024)
            .read_to_vec()?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    pub fn tarball(&self, slug: &str, sha: &str) -> Result<Vec<u8>> {
        self.get_bytes(&format!("/repos/{slug}/tarball/{sha}"))
    }

    pub fn submit_review(
        &self,
        reference: &PullRef,
        head_sha: &str,
        verdict: ReviewVerdict,
        body: &str,
        drafts: &[DraftComment],
        on_commits: &[CommitComment],
    ) -> Result<u64> {
        let (comments, replies) = review_comments(drafts);
        let url = format!(
            "/repos/{}/{}/pulls/{}/reviews",
            reference.owner, reference.repo, reference.number
        );
        let pending =
            self.post_json(&url, json!({ "commit_id": head_sha, "comments": comments }))?;
        let review_id = pending["id"].as_u64().unwrap_or_default();
        let review_node_id = str_at(&pending, "/node_id").to_string();
        for comment in on_commits {
            // The only call that takes a commit for each comment. GitHub
            // has it down as deprecated, in favour of ones that take none.
            self.graphql(
                r#"mutation($review: ID!, $commit: GitObjectID!, $path: String!, $position: Int!, $body: String!) {
                    addPullRequestReviewComment(input: {pullRequestReviewId: $review, commitOID: $commit, path: $path, position: $position, body: $body}) {
                        comment { id }
                    }
                }"#,
                json!({
                    "review": review_node_id,
                    "commit": comment.commit,
                    "path": comment.path,
                    "position": comment.position,
                    "body": comment.body,
                }),
            )?;
        }
        for reply in replies {
            self.graphql(
                r#"mutation($review: ID!, $thread: ID!, $body: String!) {
                    addPullRequestReviewThreadReply(input: {pullRequestReviewId: $review, pullRequestReviewThreadId: $thread, body: $body}) {
                        comment { id }
                    }
                }"#,
                json!({
                    "review": review_node_id,
                    "thread": reply.reply_to.as_deref().unwrap_or_default(),
                    "body": reply.body,
                }),
            )?;
        }
        self.post_json(
            &format!("{url}/{review_id}/events"),
            json!({ "event": verdict.api_event(), "body": body }),
        )?;
        Ok(review_id)
    }

    pub fn set_thread_resolved(&self, thread_node_id: &str, resolved: bool) -> Result<()> {
        let mutation = if resolved {
            r#"mutation($thread: ID!) { resolveReviewThread(input: {threadId: $thread}) { thread { id } } }"#
        } else {
            r#"mutation($thread: ID!) { unresolveReviewThread(input: {threadId: $thread}) { thread { id } } }"#
        };
        self.graphql(mutation, json!({ "thread": thread_node_id }))?;
        Ok(())
    }

    /// Leaves the viewer's reaction on a comment, or takes it back.
    pub fn set_reaction(&self, subject_node_id: &str, reaction: Reaction, on: bool) -> Result<()> {
        let mutation = if on {
            r#"mutation($subject: ID!, $content: ReactionContent!) { addReaction(input: {subjectId: $subject, content: $content}) { subject { id } } }"#
        } else {
            r#"mutation($subject: ID!, $content: ReactionContent!) { removeReaction(input: {subjectId: $subject, content: $content}) { subject { id } } }"#
        };
        self.graphql(
            mutation,
            json!({ "subject": subject_node_id, "content": reaction.api_name() }),
        )?;
        Ok(())
    }
}

fn expand(query: &str) -> String {
    query
        .replace(
            "REVIEW_COMMENT_FIELDS",
            &format!("{COMMENT_FIELDS} diffHunk originalCommit {{ oid }} pullRequestReview {{ databaseId }}"),
        )
        .replace("COMMENT_FIELDS", COMMENT_FIELDS)
}

fn check_status(
    url: impl Into<String>,
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<ureq::http::Response<ureq::Body>> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response
        .body_mut()
        .read_to_string()
        .unwrap_or_else(|_| String::from("<unreadable body>"));
    let detail: String = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| body.chars().take(300).collect());
    bail!("HTTP {} for {}: {detail}", status.as_u16(), url.into())
}

fn percent_encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A review comment on the pull request as it stood at one of its commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitComment {
    pub commit: String,
    pub path: String,
    /// The line's position in the file's patch, in the diff from the merge
    /// base to `commit`.
    pub position: u64,
    pub body: String,
}

pub struct Comparison {
    pub merge_base: String,
    pub files: Vec<ChangedFile>,
}

/// Reads a pull request out of the response to `PULL_QUERY`. Commits and
/// review threads are passed separately, as they may span several pages.
fn parse_pull_request(
    reference: &PullRef,
    data: &Value,
    pr: &Value,
    commits: &[Value],
    threads: &[Value],
) -> Result<PullRequest> {
    Ok(PullRequest {
        reference: reference.clone(),
        node_id: str_at(pr, "/id").to_string(),
        title: str_at(pr, "/title").to_string(),
        body: str_at(pr, "/body").to_string(),
        author: str_at(pr, "/author/login").to_string(),
        author_avatar: avatar_at(pr, "/author/avatarUrl"),
        state: parse_state(str_at(pr, "/state")),
        draft: pr["isDraft"].as_bool().unwrap_or(false),
        created_at: timestamp_at(pr, "/createdAt")?,
        updated_at: timestamp_at(pr, "/updatedAt")?,
        url: str_at(pr, "/url").to_string(),
        base_ref: str_at(pr, "/baseRefName").to_string(),
        base_sha: str_at(pr, "/baseRefOid").to_string(),
        head_ref: str_at(pr, "/headRefName").to_string(),
        head_sha: str_at(pr, "/headRefOid").to_string(),
        head_repo: optional_str_at(pr, "/headRepository/nameWithOwner"),
        additions: pr["additions"].as_u64().unwrap_or(0),
        deletions: pr["deletions"].as_u64().unwrap_or(0),
        review_decision: parse_review_decision(str_at(pr, "/reviewDecision")),
        labels: array_at(pr, "/labels/nodes")
            .iter()
            .map(|node| Label {
                name: str_at(node, "/name").to_string(),
                color: str_at(node, "/color").to_string(),
            })
            .collect(),
        commits: commits
            .iter()
            .map(|node| parse_commit(&node["commit"]))
            .collect::<Result<_>>()?,
        reviews: array_at(pr, "/reviews/nodes")
            .iter()
            .map(parse_review)
            .collect::<Result<_>>()?,
        threads: threads.iter().map(parse_thread).collect::<Result<_>>()?,
        comments: array_at(pr, "/comments/nodes")
            .iter()
            .map(parse_comment)
            .collect::<Result<_>>()?,
        force_pushes: array_at(pr, "/timelineItems/nodes")
            .iter()
            .filter(|node| str_at(node, "/__typename") == "HeadRefForcePushedEvent")
            .map(parse_force_push)
            .collect::<Result<_>>()?,
        viewer: str_at(data, "/viewer/login").to_string(),
        viewer_avatar: avatar_at(data, "/viewer/avatarUrl"),
    })
}

fn parse_commit(commit: &Value) -> Result<Commit> {
    Ok(Commit {
        sha: str_at(commit, "/oid").to_string(),
        parent: optional_str_at(commit, "/parents/nodes/0/oid"),
        headline: str_at(commit, "/messageHeadline").to_string(),
        message: str_at(commit, "/message").to_string(),
        author: optional_str_at(commit, "/author/user/login")
            .or_else(|| optional_str_at(commit, "/author/name"))
            .unwrap_or_else(|| "unknown".to_string()),
        author_avatar: avatar_at(commit, "/author/user/avatarUrl"),
        date: timestamp_at(commit, "/committedDate")?,
    })
}

fn parse_review(node: &Value) -> Result<Review> {
    Ok(Review {
        id: node["databaseId"].as_u64().unwrap_or_default(),
        author: str_at(node, "/author/login").to_string(),
        author_avatar: avatar_at(node, "/author/avatarUrl"),
        state: parse_review_state(str_at(node, "/state")),
        body: str_at(node, "/body").to_string(),
        submitted_at: optional_timestamp_at(node, "/submittedAt")?,
        commit_sha: optional_str_at(node, "/commit/oid"),
    })
}

fn parse_thread(node: &Value) -> Result<Thread> {
    Ok(Thread {
        node_id: str_at(node, "/id").to_string(),
        path: str_at(node, "/path").to_string(),
        line: node["line"].as_u64(),
        original_line: node["originalLine"].as_u64(),
        start_line: node["startLine"].as_u64(),
        side: parse_side(str_at(node, "/diffSide")),
        resolved: node["isResolved"].as_bool().unwrap_or(false),
        outdated: node["isOutdated"].as_bool().unwrap_or(false),
        original_commit: optional_str_at(node, "/comments/nodes/0/originalCommit/oid"),
        comments: array_at(node, "/comments/nodes")
            .iter()
            .map(parse_comment)
            .collect::<Result<_>>()?,
    })
}

fn parse_force_push(node: &Value) -> Result<ForcePush> {
    Ok(ForcePush {
        actor: str_at(node, "/actor/login").to_string(),
        at: timestamp_at(node, "/createdAt")?,
        before: str_at(node, "/beforeCommit/oid").to_string(),
        after: str_at(node, "/afterCommit/oid").to_string(),
    })
}

fn parse_review_decision(decision: &str) -> ReviewDecision {
    match decision {
        "APPROVED" => ReviewDecision::Approved,
        "CHANGES_REQUESTED" => ReviewDecision::ChangesRequested,
        "REVIEW_REQUIRED" => ReviewDecision::ReviewRequired,
        _ => ReviewDecision::None,
    }
}

/// Splits pending comments into the payload for new review threads and the
/// drafts that reply to existing ones, which are sent separately.
fn review_comments(drafts: &[DraftComment]) -> (Vec<Value>, Vec<&DraftComment>) {
    let mut comments = Vec::new();
    let mut replies = Vec::new();
    for draft in drafts {
        if draft.reply_to.is_some() {
            replies.push(draft);
            continue;
        }
        let mut comment = json!({
            "path": draft.path,
            "body": draft.body,
            "line": draft.line,
            "side": draft.side.api_name(),
        });
        if let Some(start) = draft.start_line
            && start < draft.line
        {
            comment["start_line"] = json!(start);
            comment["start_side"] = json!(draft.side.api_name());
        }
        comments.push(comment);
    }
    (comments, replies)
}

fn parse_changed_file(file: &Value) -> ChangedFile {
    ChangedFile {
        path: str_at(file, "/filename").to_string(),
        previous_path: file["previous_filename"].as_str().map(str::to_string),
        status: match str_at(file, "/status") {
            "added" => FileStatus::Added,
            "removed" => FileStatus::Removed,
            "renamed" => FileStatus::Renamed,
            "copied" => FileStatus::Copied,
            "changed" => FileStatus::Changed,
            "unchanged" => FileStatus::Unchanged,
            _ => FileStatus::Modified,
        },
        additions: file["additions"].as_u64().unwrap_or(0),
        deletions: file["deletions"].as_u64().unwrap_or(0),
        blob_sha: str_at(file, "/sha").to_string(),
        patch: file["patch"].as_str().map(str::to_string),
    }
}

fn avatar_at(value: &Value, pointer: &str) -> Option<String> {
    let url = value.pointer(pointer).and_then(Value::as_str)?;
    let separator = if url.contains('?') { "&" } else { "?" };
    Some(format!("{url}{separator}s=64"))
}

fn str_at<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn optional_str_at(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn array_at<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn timestamp_at(value: &Value, pointer: &str) -> Result<Timestamp> {
    let text = str_at(value, pointer);
    text.parse()
        .with_context(|| format!("parsing timestamp {text:?} at {pointer}"))
}

fn optional_timestamp_at(value: &Value, pointer: &str) -> Result<Option<Timestamp>> {
    match value.pointer(pointer).and_then(Value::as_str) {
        Some(text) => Ok(Some(text.parse()?)),
        None => Ok(None),
    }
}

fn parse_comment(node: &Value) -> Result<Comment> {
    Ok(Comment {
        id: node["databaseId"].as_u64().unwrap_or_default(),
        node_id: str_at(node, "/id").to_string(),
        author: str_at(node, "/author/login").to_string(),
        author_avatar: avatar_at(node, "/author/avatarUrl"),
        body: str_at(node, "/body").to_string(),
        created_at: timestamp_at(node, "/createdAt")?,
        url: str_at(node, "/url").to_string(),
        diff_hunk: node["diffHunk"].as_str().map(str::to_string),
        review_id: node
            .pointer("/pullRequestReview/databaseId")
            .and_then(Value::as_u64),
        reactions: parse_reactions(node),
    })
}

/// Reads the reactions someone has left. GitHub lists every kind, used or
/// not; kinds this doesn't know are skipped.
fn parse_reactions(node: &Value) -> Vec<ReactionCount> {
    let mut reactions: Vec<ReactionCount> = array_at(node, "/reactionGroups")
        .iter()
        .filter_map(|group| {
            Some(ReactionCount {
                reaction: Reaction::from_api_name(str_at(group, "/content"))?,
                count: group
                    .pointer("/reactors/totalCount")
                    .and_then(Value::as_u64)
                    .filter(|&count| count > 0)?,
                mine: group["viewerHasReacted"].as_bool().unwrap_or(false),
            })
        })
        .collect();
    reactions.sort_by_key(|r| r.reaction);
    reactions
}

/// Reads the tail of a pull request's timeline: when someone other than
/// `viewer` last did something, and whether the newest item is the viewer's.
/// An item that can't be read counts as someone else's, at `updated_at`.
fn recent_activity(pull: &Value, viewer: &str, updated_at: Timestamp) -> (Option<Timestamp>, bool) {
    let mut others_active_at = None;
    let mut latest_is_own = false;
    for item in array_at(pull, "/timelineItems/nodes") {
        let (at, own) = if let Some(commit) = item.get("commit") {
            // Nothing records who pushed a commit or when, so a commit the
            // viewer wrote or committed (in a rebase, say) is taken as theirs.
            let own = ["/author/user/login", "/committer/user/login"]
                .iter()
                .any(|path| !viewer.is_empty() && str_at(commit, path) == viewer);
            (optional_str_at(commit, "/committedDate"), own)
        } else {
            let at = optional_str_at(item, "/submittedAt")
                .or_else(|| optional_str_at(item, "/createdAt"));
            let who = item.get("author").or_else(|| item.get("actor"));
            let own = !viewer.is_empty() && who.is_some_and(|who| str_at(who, "/login") == viewer);
            (at, own)
        };
        let at = at.and_then(|at| at.parse::<Timestamp>().ok());
        latest_is_own = own && at.is_some();
        if !latest_is_own {
            others_active_at = others_active_at.max(Some(at.unwrap_or(updated_at)));
        }
    }
    (others_active_at, latest_is_own)
}

/// Whether `pull` is the viewer's own and has seen nobody else. Only a
/// timeline read back to its start can say so.
fn untouched_own(pull: &Value, viewer: &str, others_active_at: Option<Timestamp>) -> bool {
    let whole =
        pull.pointer("/timelineItems/pageInfo/hasPreviousPage") == Some(&Value::Bool(false));
    !viewer.is_empty()
        && str_at(pull, "/author/login") == viewer
        && others_active_at.is_none()
        && whole
}

fn parse_state(state: &str) -> PullState {
    match state {
        "MERGED" => PullState::Merged,
        "CLOSED" => PullState::Closed,
        _ => PullState::Open,
    }
}

fn parse_review_state(state: &str) -> ReviewState {
    match state {
        "APPROVED" => ReviewState::Approved,
        "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
        "DISMISSED" => ReviewState::Dismissed,
        "PENDING" => ReviewState::Pending,
        _ => ReviewState::Commented,
    }
}

fn parse_side(side: &str) -> Side {
    if side == "LEFT" {
        Side::Left
    } else {
        Side::Right
    }
}

const SEARCH_QUERY: &str = r#"
query($query: String!) {
  viewer { login }
  search(query: $query, type: ISSUE, first: 50) {
    nodes {
      ... on PullRequest {
        number title url state isDraft createdAt updatedAt totalCommentsCount
        author { login avatarUrl }
        repository { nameWithOwner }
        timelineItems(last: 20, itemTypes: [
          PULL_REQUEST_COMMIT HEAD_REF_FORCE_PUSHED_EVENT BASE_REF_FORCE_PUSHED_EVENT
          BASE_REF_CHANGED_EVENT ISSUE_COMMENT PULL_REQUEST_REVIEW REVIEW_REQUESTED_EVENT
          REVIEW_DISMISSED_EVENT READY_FOR_REVIEW_EVENT CONVERT_TO_DRAFT_EVENT
          RENAMED_TITLE_EVENT ASSIGNED_EVENT LABELED_EVENT CLOSED_EVENT REOPENED_EVENT
          MERGED_EVENT
        ]) {
          pageInfo { hasPreviousPage }
          nodes {
            ... on PullRequestCommit { commit { committedDate author { user { login } } committer { user { login } } } }
            ... on IssueComment { createdAt author { login } }
            ... on PullRequestReview { createdAt submittedAt author { login } }
            ... on HeadRefForcePushedEvent { createdAt actor { login } }
            ... on BaseRefForcePushedEvent { createdAt actor { login } }
            ... on BaseRefChangedEvent { createdAt actor { login } }
            ... on ReviewRequestedEvent { createdAt actor { login } }
            ... on ReviewDismissedEvent { createdAt actor { login } }
            ... on ReadyForReviewEvent { createdAt actor { login } }
            ... on ConvertToDraftEvent { createdAt actor { login } }
            ... on RenamedTitleEvent { createdAt actor { login } }
            ... on AssignedEvent { createdAt actor { login } }
            ... on LabeledEvent { createdAt actor { login } }
            ... on ClosedEvent { createdAt actor { login } }
            ... on ReopenedEvent { createdAt actor { login } }
            ... on MergedEvent { createdAt actor { login } }
          }
        }
      }
    }
  }
}"#;

const COMMENT_FIELDS: &str = r#"
  id databaseId body createdAt url
  author { login avatarUrl }
  reactionGroups { content viewerHasReacted reactors { totalCount } }
"#;

const PULL_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  viewer { login avatarUrl }
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      id number title body url state isDraft createdAt updatedAt
      author { login avatarUrl }
      baseRefName baseRefOid headRefName headRefOid
      headRepository { nameWithOwner }
      additions deletions reviewDecision
      labels(first: 30) { nodes { name color } }
      commits(first: 100) {
        pageInfo { hasNextPage endCursor }
        nodes { commit { oid messageHeadline message committedDate author { name user { login avatarUrl } } parents(first: 1) { nodes { oid } } } }
      }
      reviews(first: 100) {
        nodes { databaseId state body submittedAt author { login avatarUrl } commit { oid } }
      }
      reviewThreads(first: 100) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id path line originalLine startLine diffSide isResolved isOutdated
          comments(first: 100) { nodes { REVIEW_COMMENT_FIELDS } }
        }
      }
      comments(first: 100) { nodes { COMMENT_FIELDS } }
      timelineItems(first: 250, itemTypes: [HEAD_REF_FORCE_PUSHED_EVENT]) {
        nodes {
          __typename
          ... on HeadRefForcePushedEvent {
            createdAt actor { login } beforeCommit { oid } afterCommit { oid }
          }
        }
      }
    }
  }
}"#;

const COMMITS_PAGE: &str = r#"
query($owner: String!, $name: String!, $number: Int!, $cursor: String!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      commits(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes { commit { oid messageHeadline message committedDate author { name user { login avatarUrl } } parents(first: 1) { nodes { oid } } } }
      }
    }
  }
}"#;

const THREADS_PAGE: &str = r#"
query($owner: String!, $name: String!, $number: Int!, $cursor: String!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id path line originalLine startLine diffSide isResolved isOutdated
          comments(first: 100) { nodes { REVIEW_COMMENT_FIELDS } }
        }
      }
    }
  }
}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_segments_are_percent_encoded() {
        assert_eq!(percent_encode("plain-file_1.rs~"), "plain-file_1.rs~");
        assert_eq!(percent_encode("a b#c?d"), "a%20b%23c%3Fd");
        assert_eq!(percent_encode("naïve"), "na%C3%AFve");
    }

    #[test]
    fn queries_expand_their_field_placeholders() {
        let query = expand(PULL_QUERY);
        assert!(!query.contains("COMMENT_FIELDS"));
        assert!(query.contains("diffHunk"));
        assert_eq!(query.matches("databaseId body createdAt url").count(), 2);
        assert_eq!(query.matches("diffHunk").count(), 1);
        for page in [COMMITS_PAGE, THREADS_PAGE] {
            assert!(!expand(page).contains("COMMENT_FIELDS"));
        }
    }

    #[test]
    fn avatars_are_requested_small() {
        let value = json!({ "plain": "https://a/u/1", "sized": "https://a/u/1?v=4", "none": null });
        assert_eq!(
            avatar_at(&value, "/plain").as_deref(),
            Some("https://a/u/1?s=64")
        );
        assert_eq!(
            avatar_at(&value, "/sized").as_deref(),
            Some("https://a/u/1?v=4&s=64")
        );
        assert_eq!(avatar_at(&value, "/none"), None);
        assert_eq!(avatar_at(&value, "/missing"), None);
    }

    #[test]
    fn missing_json_reads_as_empty() {
        let value = json!({ "a": { "b": "text", "list": [1, 2] }, "n": null });
        assert_eq!(str_at(&value, "/a/b"), "text");
        assert_eq!(str_at(&value, "/a/missing"), "");
        assert_eq!(str_at(&value, "/n"), "");
        assert_eq!(array_at(&value, "/a/list").len(), 2);
        assert!(array_at(&value, "/a/b").is_empty());
        assert!(array_at(&value, "/nope").is_empty());
    }

    #[test]
    fn timestamps_are_required_or_optional() -> Result<()> {
        let value = json!({ "at": "2024-05-01T10:00:00Z", "bad": "yesterday", "none": null });
        assert_eq!(timestamp_at(&value, "/at")?.as_second(), 1_714_557_600);
        assert!(timestamp_at(&value, "/missing").is_err());
        assert!(timestamp_at(&value, "/bad").is_err());
        assert!(optional_timestamp_at(&value, "/at")?.is_some());
        assert!(optional_timestamp_at(&value, "/none")?.is_none());
        assert!(optional_timestamp_at(&value, "/missing")?.is_none());
        assert!(optional_timestamp_at(&value, "/bad").is_err());
        Ok(())
    }

    fn activity(items: Value) -> (Option<Timestamp>, bool) {
        let pull = json!({ "timelineItems": { "nodes": items } });
        recent_activity(&pull, "me", "2024-06-01T00:00:00Z".parse().unwrap())
    }

    #[test]
    fn a_push_of_my_own_is_not_someone_elses_activity() {
        let (others, own) = activity(json!([
            { "createdAt": "2024-05-01T10:00:00Z", "author": { "login": "bob" } },
            { "commit": { "committedDate": "2024-05-02T10:00:00Z", "author": { "user": { "login": "me" } }, "committer": { "user": null } } },
            { "createdAt": "2024-05-02T10:01:00Z", "actor": { "login": "me" } },
        ]));
        assert_eq!(others, Some("2024-05-01T10:00:00Z".parse().unwrap()));
        assert!(own);
    }

    #[test]
    fn a_commit_i_rebased_counts_as_mine_but_anothers_does_not() {
        let rebased = json!({ "commit": { "committedDate": "2024-05-02T10:00:00Z", "author": { "user": { "login": "bob" } }, "committer": { "user": { "login": "me" } } } });
        assert_eq!(activity(json!([rebased])), (None, true));

        let theirs = json!({ "commit": { "committedDate": "2024-05-02T10:00:00Z", "author": { "user": null }, "committer": { "user": { "login": "bob" } } } });
        let (others, own) = activity(json!([theirs]));
        assert_eq!(others, Some("2024-05-02T10:00:00Z".parse().unwrap()));
        assert!(!own);
    }

    #[test]
    fn a_review_is_dated_by_its_submission_and_the_unreadable_by_the_update() {
        let (others, own) = activity(json!([
            { "createdAt": "2024-05-01T10:00:00Z", "submittedAt": "2024-05-03T10:00:00Z", "author": { "login": "bob" } },
            { "createdAt": "2024-05-04T10:00:00Z", "actor": { "login": "me" } },
        ]));
        assert_eq!(others, Some("2024-05-03T10:00:00Z".parse().unwrap()));
        assert!(own);

        let (others, own) = activity(json!([{}]));
        assert_eq!(others, Some("2024-06-01T00:00:00Z".parse().unwrap()));
        assert!(!own);
        assert_eq!(activity(json!([])), (None, false));
    }

    #[test]
    fn my_pull_request_is_untouched_until_someone_else_shows_up() {
        let pull = |author: &str, more: bool| {
            json!({
                "author": { "login": author },
                "timelineItems": { "pageInfo": { "hasPreviousPage": more }, "nodes": [] },
            })
        };
        let other: Option<Timestamp> = Some("2024-05-01T10:00:00Z".parse().unwrap());

        assert!(untouched_own(&pull("me", false), "me", None));
        assert!(!untouched_own(&pull("me", false), "me", other));
        assert!(!untouched_own(&pull("bob", false), "me", None));
        // Older items weren't read, and one of them may be someone else's.
        assert!(!untouched_own(&pull("me", true), "me", None));
        assert!(!untouched_own(
            &json!({ "author": { "login": "me" } }),
            "me",
            None
        ));
        assert!(!untouched_own(&pull("", false), "", None));
    }

    #[test]
    fn enums_fall_back_to_a_default() {
        assert_eq!(parse_state("MERGED"), PullState::Merged);
        assert_eq!(parse_state("CLOSED"), PullState::Closed);
        assert_eq!(parse_state("OPEN"), PullState::Open);
        assert_eq!(parse_state(""), PullState::Open);
        assert_eq!(parse_review_state("APPROVED"), ReviewState::Approved);
        assert_eq!(
            parse_review_state("CHANGES_REQUESTED"),
            ReviewState::ChangesRequested
        );
        assert_eq!(parse_review_state("DISMISSED"), ReviewState::Dismissed);
        assert_eq!(parse_review_state("PENDING"), ReviewState::Pending);
        assert_eq!(parse_review_state("COMMENTED"), ReviewState::Commented);
        assert_eq!(parse_side("LEFT"), Side::Left);
        assert_eq!(parse_side("RIGHT"), Side::Right);
        assert_eq!(parse_side(""), Side::Right);
    }

    #[test]
    fn changed_files_are_read_from_the_rest_api() {
        let renamed = parse_changed_file(&json!({
            "filename": "src/new.rs",
            "previous_filename": "src/old.rs",
            "status": "renamed",
            "additions": 3,
            "deletions": 1,
            "sha": "abc",
            "patch": "@@ -1 +1 @@\n-a\n+b",
        }));
        assert_eq!(renamed.path, "src/new.rs");
        assert_eq!(renamed.previous_path.as_deref(), Some("src/old.rs"));
        assert_eq!(renamed.status, FileStatus::Renamed);
        assert_eq!((renamed.additions, renamed.deletions), (3, 1));
        assert_eq!(renamed.blob_sha, "abc");
        assert!(!renamed.is_binary());

        let binary =
            parse_changed_file(&json!({ "filename": "a.png", "status": "modified", "sha": "def" }));
        assert_eq!(binary.status, FileStatus::Modified);
        assert_eq!(binary.previous_path, None);
        assert!(binary.is_binary());

        for (name, status) in [
            ("added", FileStatus::Added),
            ("removed", FileStatus::Removed),
            ("copied", FileStatus::Copied),
            ("changed", FileStatus::Changed),
            ("unchanged", FileStatus::Unchanged),
            ("something new", FileStatus::Modified),
        ] {
            assert_eq!(
                parse_changed_file(&json!({ "status": name })).status,
                status
            );
        }
    }

    #[test]
    fn comments_are_parsed() -> Result<()> {
        let comment = parse_comment(&json!({
            "id": "C_1",
            "databaseId": 42,
            "body": "looks good",
            "createdAt": "2024-05-01T10:00:00Z",
            "url": "https://github.com/o/r/pull/1#discussion_r42",
            "author": { "login": "alice", "avatarUrl": "https://a/u/1" },
            "diffHunk": "@@ -1 +1 @@",
        }))?;
        assert_eq!(comment.id, 42);
        assert_eq!(comment.node_id, "C_1");
        assert_eq!(comment.author, "alice");
        assert_eq!(comment.diff_hunk.as_deref(), Some("@@ -1 +1 @@"));
        assert!(comment.reactions.is_empty());

        let deleted_author = parse_comment(&json!({
            "createdAt": "2024-05-01T10:00:00Z",
            "author": null,
        }))?;
        assert_eq!(deleted_author.author, "");
        assert_eq!(deleted_author.author_avatar, None);
        assert_eq!(deleted_author.diff_hunk, None);
        assert!(parse_comment(&json!({ "body": "no date" })).is_err());
        Ok(())
    }

    #[test]
    fn reactions_are_read_without_the_unused_and_the_unknown() -> Result<()> {
        let group = |content: &str, count: u64, mine: bool| json!({ "content": content, "viewerHasReacted": mine, "reactors": { "totalCount": count } });
        let comment = parse_comment(&json!({
            "createdAt": "2024-05-01T10:00:00Z",
            "reactionGroups": [
                group("EYES", 1, true),
                group("THUMBS_UP", 3, false),
                group("HEART", 0, false),
                group("SHRUG", 2, false),
            ],
        }))?;
        assert_eq!(
            comment.reactions,
            [
                ReactionCount {
                    reaction: Reaction::ThumbsUp,
                    count: 3,
                    mine: false
                },
                ReactionCount {
                    reaction: Reaction::Eyes,
                    count: 1,
                    mine: true
                },
            ]
        );
        Ok(())
    }

    fn fixture() -> Value {
        json!({
            "viewer": { "login": "me", "avatarUrl": "https://a/u/me" },
            "repository": { "pullRequest": {
                "id": "PR_node",
                "number": 12,
                "title": "Add a thing",
                "body": "Description.",
                "url": "https://github.com/o/r/pull/12",
                "state": "OPEN",
                "isDraft": true,
                "createdAt": "2024-05-01T10:00:00Z",
                "updatedAt": "2024-05-02T10:00:00Z",
                "author": { "login": "alice", "avatarUrl": "https://a/u/alice?v=4" },
                "baseRefName": "main",
                "baseRefOid": "base-sha",
                "headRefName": "feature",
                "headRefOid": "head-sha",
                "headRepository": { "nameWithOwner": "alice/r" },
                "additions": 10,
                "deletions": 2,
                "reviewDecision": "CHANGES_REQUESTED",
                "labels": { "nodes": [{ "name": "bug", "color": "d73a4a" }] },
                "reviews": { "nodes": [
                    {
                        "databaseId": 900,
                        "state": "CHANGES_REQUESTED",
                        "body": "Please fix.",
                        "submittedAt": "2024-05-01T12:00:00Z",
                        "author": { "login": "bob", "avatarUrl": null },
                        "commit": { "oid": "head-sha" },
                    },
                    { "databaseId": 901, "state": "PENDING", "body": "", "submittedAt": null, "author": { "login": "me" }, "commit": null },
                ] },
                "comments": { "nodes": [{
                    "id": "IC_1", "databaseId": 1, "body": "Thanks!", "createdAt": "2024-05-01T11:00:00Z",
                    "url": "https://github.com/o/r/pull/12#issuecomment-1",
                    "author": { "login": "bob", "avatarUrl": "https://a/u/bob" },
                }] },
                "timelineItems": { "nodes": [
                    {
                        "__typename": "HeadRefForcePushedEvent",
                        "createdAt": "2024-05-01T13:00:00Z",
                        "actor": { "login": "alice" },
                        "beforeCommit": { "oid": "old-head" },
                        "afterCommit": { "oid": "head-sha" },
                    },
                    { "__typename": "SomethingElse" },
                ] },
            } },
        })
    }

    fn commit_nodes() -> Vec<Value> {
        vec![
            json!({ "commit": {
                "oid": "c1", "messageHeadline": "First", "message": "First\n\nBody.",
                "committedDate": "2024-05-01T09:00:00Z",
                "author": { "name": "Alice A", "user": { "login": "alice", "avatarUrl": "https://a/u/alice" } },
                "parents": { "nodes": [{ "oid": "base-sha" }] },
            } }),
            json!({ "commit": {
                "oid": "c2", "messageHeadline": "Second", "message": "Second",
                "committedDate": "2024-05-01T09:30:00Z",
                "author": { "name": "No Account", "user": null },
                "parents": { "nodes": [] },
            } }),
            json!({ "commit": {
                "oid": "c3", "messageHeadline": "Third", "message": "Third",
                "committedDate": "2024-05-01T09:40:00Z",
                "author": null,
            } }),
        ]
    }

    fn thread_nodes() -> Vec<Value> {
        vec![
            json!({
                "id": "T_1", "path": "src/lib.rs", "line": 14, "originalLine": 12, "startLine": 10,
                "diffSide": "LEFT", "isResolved": true, "isOutdated": false,
                "comments": { "nodes": [
                    { "id": "RC_1", "databaseId": 5, "body": "Why?", "createdAt": "2024-05-01T12:00:00Z", "url": "u", "author": { "login": "bob" }, "diffHunk": "@@ -1 +1 @@\n-a\n+b", "originalCommit": { "oid": "first-sha" } },
                    { "id": "RC_2", "databaseId": 6, "body": "Because.", "createdAt": "2024-05-01T12:30:00Z", "url": "u", "author": { "login": "alice" }, "diffHunk": "@@ -1 +1 @@\n-a\n+b" },
                ] },
            }),
            json!({
                "id": "T_2", "path": "src/old.rs", "line": null, "originalLine": 3, "startLine": null,
                "diffSide": "RIGHT", "isResolved": false, "isOutdated": true,
                "comments": { "nodes": [] },
            }),
        ]
    }

    fn parsed() -> PullRequest {
        let data = fixture();
        let reference: PullRef = "o/r#12".parse().unwrap();
        parse_pull_request(
            &reference,
            &data,
            &data["repository"]["pullRequest"],
            &commit_nodes(),
            &thread_nodes(),
        )
        .unwrap()
    }

    #[test]
    fn a_pull_request_is_read_from_graphql() {
        let pull = parsed();
        assert_eq!(pull.reference.to_string(), "o/r#12");
        assert_eq!(pull.node_id, "PR_node");
        assert_eq!(
            (pull.title.as_str(), pull.body.as_str()),
            ("Add a thing", "Description.")
        );
        assert_eq!(pull.author, "alice");
        assert_eq!(
            pull.author_avatar.as_deref(),
            Some("https://a/u/alice?v=4&s=64")
        );
        assert_eq!(pull.state, PullState::Open);
        assert!(pull.draft);
        assert!(pull.updated_at > pull.created_at);
        assert_eq!(
            (pull.base_ref.as_str(), pull.base_sha.as_str()),
            ("main", "base-sha")
        );
        assert_eq!(
            (pull.head_ref.as_str(), pull.head_sha.as_str()),
            ("feature", "head-sha")
        );
        assert_eq!(pull.head_repo.as_deref(), Some("alice/r"));
        assert_eq!((pull.additions, pull.deletions), (10, 2));
        assert_eq!(pull.review_decision, ReviewDecision::ChangesRequested);
        assert_eq!(pull.labels.len(), 1);
        assert_eq!(
            (pull.labels[0].name.as_str(), pull.labels[0].color.as_str()),
            ("bug", "d73a4a")
        );
        assert_eq!(pull.viewer, "me");
        assert_eq!(pull.viewer_avatar.as_deref(), Some("https://a/u/me?s=64"));
        assert_eq!(pull.comments.len(), 1);
        assert_eq!(pull.comments[0].body, "Thanks!");
    }

    #[test]
    fn commit_authors_fall_back_from_login_to_name() {
        let pull = parsed();
        let commits: Vec<(&str, Option<&str>, &str)> = pull
            .commits
            .iter()
            .map(|c| (c.sha.as_str(), c.parent.as_deref(), c.author.as_str()))
            .collect();
        assert_eq!(
            commits,
            [
                ("c1", Some("base-sha"), "alice"),
                ("c2", None, "No Account"),
                ("c3", None, "unknown"),
            ]
        );
        assert_eq!(pull.commits[0].headline, "First");
        assert_eq!(pull.commits[0].message, "First\n\nBody.");
        assert!(pull.commits[0].author_avatar.is_some());
        assert!(pull.commits[1].author_avatar.is_none());
    }

    #[test]
    fn reviews_threads_and_force_pushes_are_read() {
        let pull = parsed();
        assert_eq!(pull.reviews.len(), 2);
        assert_eq!(pull.reviews[0].id, 900);
        assert_eq!(pull.reviews[0].state, ReviewState::ChangesRequested);
        assert_eq!(pull.reviews[0].commit_sha.as_deref(), Some("head-sha"));
        assert!(pull.reviews[0].submitted_at.is_some());
        assert_eq!(pull.reviews[1].state, ReviewState::Pending);
        assert_eq!(pull.reviews[1].submitted_at, None);
        assert_eq!(pull.reviews[1].commit_sha, None);

        assert_eq!(pull.threads.len(), 2);
        let thread = &pull.threads[0];
        assert_eq!(
            (thread.node_id.as_str(), thread.path.as_str()),
            ("T_1", "src/lib.rs")
        );
        assert_eq!(
            (thread.line, thread.original_line, thread.start_line),
            (Some(14), Some(12), Some(10))
        );
        assert_eq!(thread.side, Side::Left);
        assert_eq!(thread.original_commit.as_deref(), Some("first-sha"));
        assert_eq!(pull.threads[1].original_commit, None);
        assert!(thread.resolved && !thread.outdated);
        assert_eq!(thread.comments.len(), 2);
        assert!(thread.comments[0].diff_hunk.is_some());
        let outdated = &pull.threads[1];
        assert_eq!((outdated.line, outdated.start_line), (None, None));
        assert!(outdated.outdated && !outdated.resolved);
        assert_eq!(outdated.side, Side::Right);

        assert_eq!(pull.force_pushes.len(), 1);
        let push = &pull.force_pushes[0];
        assert_eq!(
            (
                push.actor.as_str(),
                push.before.as_str(),
                push.after.as_str()
            ),
            ("alice", "old-head", "head-sha")
        );
    }

    #[test]
    fn a_pull_request_without_dates_is_an_error() {
        let mut data = fixture();
        data["repository"]["pullRequest"]["createdAt"] = Value::Null;
        let reference: PullRef = "o/r#12".parse().unwrap();
        let result = parse_pull_request(
            &reference,
            &data,
            &data["repository"]["pullRequest"],
            &[],
            &[],
        );
        assert!(result.unwrap_err().to_string().contains("/createdAt"));
    }

    #[test]
    fn review_decisions_are_parsed() {
        assert_eq!(parse_review_decision("APPROVED"), ReviewDecision::Approved);
        assert_eq!(
            parse_review_decision("CHANGES_REQUESTED"),
            ReviewDecision::ChangesRequested
        );
        assert_eq!(
            parse_review_decision("REVIEW_REQUIRED"),
            ReviewDecision::ReviewRequired
        );
        assert_eq!(parse_review_decision(""), ReviewDecision::None);
    }

    #[test]
    fn drafts_split_into_new_comments_and_replies() {
        let draft = |line, start_line, reply_to: Option<&str>| DraftComment {
            id: 0,
            path: "src/lib.rs".into(),
            side: Side::Left,
            start_line,
            line,
            body: format!("on {line}"),
            reply_to: reply_to.map(str::to_string),
            created_at: Timestamp::UNIX_EPOCH,
            on: None,
        };
        let drafts = [
            draft(5, None, None),
            draft(9, Some(7), None),
            draft(4, Some(4), None),
            draft(1, None, Some("T_1")),
        ];
        let (comments, replies) = review_comments(&drafts);
        assert_eq!(
            comments,
            [
                json!({ "path": "src/lib.rs", "body": "on 5", "line": 5, "side": "LEFT" }),
                json!({ "path": "src/lib.rs", "body": "on 9", "line": 9, "side": "LEFT", "start_line": 7, "start_side": "LEFT" }),
                json!({ "path": "src/lib.rs", "body": "on 4", "line": 4, "side": "LEFT" }),
            ]
        );
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].reply_to.as_deref(), Some("T_1"));
    }
}
