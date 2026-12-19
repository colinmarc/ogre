use anyhow::Result;

use crate::github::Client;
use crate::model::PullSummary;
use crate::store::Store;

#[derive(Clone, Debug)]
pub struct InboxEntry {
    pub pull: PullSummary,
    pub unread: bool,
    pub ignored: bool,
}

#[derive(Clone, Debug)]
pub struct InboxSection {
    pub title: String,
    pub pulls: Vec<InboxEntry>,
}

pub fn queries(repo: Option<&str>) -> Vec<(String, String)> {
    let scope = match repo {
        Some(repo) => format!("repo:{repo}"),
        None => "archived:false".to_string(),
    };
    let mut sections = vec![
        (
            "Review requested".to_string(),
            format!("is:open is:pr review-requested:@me {scope}"),
        ),
        (
            "Your pull requests".to_string(),
            format!("is:open is:pr author:@me {scope}"),
        ),
        (
            "Involved".to_string(),
            format!("is:open is:pr involves:@me -author:@me -review-requested:@me {scope}"),
        ),
    ];
    if let Some(repo) = repo {
        sections.push((
            format!("Open in {repo}"),
            format!("is:open is:pr repo:{repo} -involves:@me"),
        ));
    }
    sections
}

pub fn fetch(client: &Client, store: &Store, repo: Option<&str>) -> Result<Vec<InboxSection>> {
    let ignored = store.ignored()?;
    let mut sections = Vec::new();
    for (title, query) in queries(repo) {
        let pulls = client.search_pulls(&query)?;
        let mut entries = Vec::new();
        for pull in pulls {
            let visit = store.last_visit(&pull.reference)?;
            let unread = match &visit {
                Some((opened_at, _)) => pull.updated_at > *opened_at,
                None => true,
            };
            let ignored = ignored.contains(&pull.reference.to_string());
            entries.push(InboxEntry {
                pull,
                unread,
                ignored,
            });
        }
        sections.push(InboxSection {
            title,
            pulls: entries,
        });
    }
    Ok(sections)
}
