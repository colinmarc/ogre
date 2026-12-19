use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::model::{
    ChangedFile, Comment, Commit, DraftComment, FileStatus, ForcePush, Label, PullRef, PullRequest,
    PullState, PullSummary, Review, ReviewDecision, ReviewState, ReviewVerdict, Side, Thread,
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
        let mut pulls = Vec::new();
        for node in array_at(&data, "/search/nodes") {
            if node.get("number").is_none() {
                continue;
            }
            let slug = str_at(node, "/repository/nameWithOwner");
            let (owner, repo) = slug.split_once('/').unwrap_or((slug, ""));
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
                updated_at: timestamp_at(node, "/updatedAt")?,
                created_at: timestamp_at(node, "/createdAt")?,
                url: str_at(node, "/url").to_string(),
                comment_count: node["totalCommentsCount"].as_u64().unwrap_or(0),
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
        let viewer = str_at(&data, "/viewer/login").to_string();
        let viewer_avatar = avatar_at(&data, "/viewer/avatarUrl");
        let pr = data
            .pointer("/repository/pullRequest")
            .filter(|v| !v.is_null())
            .ok_or_else(|| anyhow!("{reference} not found"))?;

        let mut commits = Vec::new();
        for node in self.paginate(pr, "commits", reference, COMMITS_PAGE)? {
            let commit = &node["commit"];
            commits.push(Commit {
                sha: str_at(commit, "/oid").to_string(),
                parent: commit
                    .pointer("/parents/nodes/0/oid")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                headline: str_at(commit, "/messageHeadline").to_string(),
                message: str_at(commit, "/message").to_string(),
                author: commit
                    .pointer("/author/user/login")
                    .and_then(Value::as_str)
                    .or_else(|| commit.pointer("/author/name").and_then(Value::as_str))
                    .unwrap_or("unknown")
                    .to_string(),
                author_avatar: avatar_at(commit, "/author/user/avatarUrl"),
                date: timestamp_at(commit, "/committedDate")?,
            });
        }

        let mut reviews = Vec::new();
        for node in array_at(pr, "/reviews/nodes") {
            reviews.push(Review {
                id: node["databaseId"].as_u64().unwrap_or_default(),
                author: str_at(node, "/author/login").to_string(),
                author_avatar: avatar_at(node, "/author/avatarUrl"),
                state: parse_review_state(str_at(node, "/state")),
                body: str_at(node, "/body").to_string(),
                submitted_at: optional_timestamp_at(node, "/submittedAt")?,
                commit_sha: node
                    .pointer("/commit/oid")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }

        let mut threads = Vec::new();
        for node in self.paginate(pr, "reviewThreads", reference, THREADS_PAGE)? {
            let mut comments = Vec::new();
            for comment in array_at(&node, "/comments/nodes") {
                comments.push(parse_comment(comment)?);
            }
            threads.push(Thread {
                node_id: str_at(&node, "/id").to_string(),
                path: str_at(&node, "/path").to_string(),
                line: node["line"].as_u64(),
                original_line: node["originalLine"].as_u64(),
                start_line: node["startLine"].as_u64(),
                side: parse_side(str_at(&node, "/diffSide")),
                resolved: node["isResolved"].as_bool().unwrap_or(false),
                outdated: node["isOutdated"].as_bool().unwrap_or(false),
                comments,
            });
        }

        let mut comments = Vec::new();
        for node in array_at(pr, "/comments/nodes") {
            comments.push(parse_comment(node)?);
        }

        let mut force_pushes = Vec::new();
        for node in array_at(pr, "/timelineItems/nodes") {
            if str_at(node, "/__typename") != "HeadRefForcePushedEvent" {
                continue;
            }
            force_pushes.push(ForcePush {
                actor: str_at(node, "/actor/login").to_string(),
                at: timestamp_at(node, "/createdAt")?,
                before: str_at(node, "/beforeCommit/oid").to_string(),
                after: str_at(node, "/afterCommit/oid").to_string(),
            });
        }

        let labels = array_at(pr, "/labels/nodes")
            .iter()
            .map(|node| Label {
                name: str_at(node, "/name").to_string(),
                color: str_at(node, "/color").to_string(),
            })
            .collect();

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
            head_repo: pr
                .pointer("/headRepository/nameWithOwner")
                .and_then(Value::as_str)
                .map(str::to_string),
            additions: pr["additions"].as_u64().unwrap_or(0),
            deletions: pr["deletions"].as_u64().unwrap_or(0),
            review_decision: match str_at(pr, "/reviewDecision") {
                "APPROVED" => ReviewDecision::Approved,
                "CHANGES_REQUESTED" => ReviewDecision::ChangesRequested,
                "REVIEW_REQUIRED" => ReviewDecision::ReviewRequired,
                _ => ReviewDecision::None,
            },
            labels,
            commits,
            reviews,
            threads,
            comments,
            force_pushes,
            viewer,
            viewer_avatar,
        })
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
    ) -> Result<u64> {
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
        let url = format!(
            "/repos/{}/{}/pulls/{}/reviews",
            reference.owner, reference.repo, reference.number
        );
        let pending =
            self.post_json(&url, json!({ "commit_id": head_sha, "comments": comments }))?;
        let review_id = pending["id"].as_u64().unwrap_or_default();
        let review_node_id = str_at(&pending, "/node_id").to_string();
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
}

fn expand(query: &str) -> String {
    query
        .replace(
            "REVIEW_COMMENT_FIELDS",
            &format!("{COMMENT_FIELDS} diffHunk"),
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

pub struct Comparison {
    pub merge_base: String,
    pub files: Vec<ChangedFile>,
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
    })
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
  search(query: $query, type: ISSUE, first: 50) {
    nodes {
      ... on PullRequest {
        number title url state isDraft createdAt updatedAt totalCommentsCount
        author { login avatarUrl }
        repository { nameWithOwner }
      }
    }
  }
}"#;

const COMMENT_FIELDS: &str = r#"
  id databaseId body createdAt url
  author { login avatarUrl }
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
