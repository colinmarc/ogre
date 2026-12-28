use anyhow::Result;

use crate::github::Client;
use crate::model::{PullRef, PullSummary};
use crate::store::Store;

#[derive(Clone, Debug)]
pub struct InboxEntry {
    pub pull: PullSummary,
    pub unread: bool,
    pub ignored: bool,
}

impl InboxEntry {
    /// Whether every word of `query` appears in the title, the author or the
    /// reference (`owner/repo#123`), ignoring case.
    pub fn matches(&self, query: &str) -> bool {
        let pull = &self.pull;
        let haystack =
            format!("{}\n{}\n{}", pull.title, pull.author, pull.reference).to_lowercase();
        query
            .split_whitespace()
            .all(|word| haystack.contains(&word.to_lowercase()))
    }
}

/// The most repositories a bare number is offered in.
const MAX_DESTINATIONS: usize = 5;

/// The pull requests `query` names outright, whether or not the inbox lists
/// them: a link or `owner/repo#123` names one, and a bare number (`123` or
/// `#123`) names that number in each of `repos`, which are `owner/repo`
/// slugs, likeliest first.
pub fn destinations<'a>(query: &str, repos: impl IntoIterator<Item = &'a str>) -> Vec<PullRef> {
    let query = query.trim();
    if query.is_empty() || query.contains(char::is_whitespace) {
        return Vec::new();
    }
    let digits = query.strip_prefix('#').unwrap_or(query);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        let Ok(number) = digits.parse::<u64>() else {
            return Vec::new();
        };
        let mut found: Vec<PullRef> = Vec::new();
        for slug in repos {
            let Some((owner, repo)) = slug.split_once('/') else {
                continue;
            };
            let reference = PullRef {
                owner: owner.to_string(),
                repo: repo.to_string(),
                number,
            };
            if !found.contains(&reference) {
                found.push(reference);
            }
            if found.len() == MAX_DESTINATIONS {
                break;
            }
        }
        return found;
    }
    query.parse().into_iter().collect()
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
            // My own pull request has nothing for me until someone responds.
            if pull.untouched_own {
                continue;
            }
            let visit = store.last_visit(&pull.reference)?;
            let unread = match &visit {
                Some((opened_at, _)) => pull.changed_since(*opened_at),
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

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::model::{PullRef, PullState};

    fn summary(updated: &str, others: Option<&str>, latest_is_own: bool) -> PullSummary {
        let at = |text: &str| text.parse::<Timestamp>().unwrap();
        PullSummary {
            reference: PullRef {
                owner: "o".into(),
                repo: "r".into(),
                number: 1,
            },
            title: String::new(),
            author: "me".into(),
            author_avatar: None,
            state: PullState::Open,
            draft: false,
            updated_at: at(updated),
            created_at: at("2024-01-01T00:00:00Z"),
            url: String::new(),
            comment_count: 0,
            others_active_at: others.map(at),
            latest_is_own,
            untouched_own: false,
        }
    }

    #[test]
    fn my_own_pushes_do_not_make_a_pull_request_unread() {
        let visit: Timestamp = "2024-05-02T00:00:00Z".parse().unwrap();
        let pushed = "2024-05-03T00:00:00Z";

        // Nothing has happened since the visit.
        assert!(!summary("2024-05-01T00:00:00Z", None, false).changed_since(visit));
        // I pushed, and the last anyone else did was before the visit.
        assert!(!summary(pushed, Some("2024-05-01T00:00:00Z"), true).changed_since(visit));
        assert!(!summary(pushed, None, true).changed_since(visit));
        // Someone commented after the visit, and then I pushed.
        assert!(summary(pushed, Some("2024-05-02T12:00:00Z"), true).changed_since(visit));
        // An update that doesn't end with me is unread, whatever caused it.
        assert!(summary(pushed, Some("2024-05-01T00:00:00Z"), false).changed_since(visit));
        assert!(summary(pushed, None, false).changed_since(visit));
    }

    #[test]
    fn a_filter_matches_title_author_and_reference() {
        let mut pull = summary("2024-05-01T00:00:00Z", None, false);
        pull.title = "Fix the Frobnicator".into();
        pull.author = "alice".into();
        pull.reference.number = 123;
        let entry = InboxEntry {
            pull,
            unread: false,
            ignored: false,
        };
        for query in [
            "",
            "  ",
            "frob",
            "ALICE",
            "123",
            "#123",
            "o/r",
            "r#12",
            "fix alice #123",
        ] {
            assert!(entry.matches(query), "{query:?}");
        }
        for query in ["bob", "#124", "fix bob", "alice fix the frobnicator today"] {
            assert!(!entry.matches(query), "{query:?}");
        }
    }

    #[test]
    fn a_link_or_reference_is_a_destination() {
        let expected = PullRef {
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        };
        for query in [
            "o/r#7",
            " https://github.com/o/r/pull/7/files ",
            "ogre://github.com/o/r/pull/7",
        ] {
            assert_eq!(destinations(query, ["a/b"]), [expected.clone()], "{query}");
        }
        for query in ["", "fix", "o/r", "fix o/r#7", "#", "#x7"] {
            assert!(destinations(query, ["a/b"]).is_empty(), "{query}");
        }
    }

    #[test]
    fn a_bare_number_is_a_destination_in_each_known_repo() {
        let names = |query: &str, repos: &[&str]| -> Vec<String> {
            destinations(query, repos.iter().copied())
                .iter()
                .map(PullRef::to_string)
                .collect()
        };
        assert_eq!(names("12", &["o/r", "a/b", "o/r"]), ["o/r#12", "a/b#12"]);
        assert_eq!(names(" #12 ", &["o/r"]), ["o/r#12"]);
        assert!(names("12", &[]).is_empty());
        let many = ["a/1", "a/2", "a/3", "a/4", "a/5", "a/6", "a/7"];
        assert_eq!(names("3", &many).len(), MAX_DESTINATIONS);
    }

    #[test]
    fn the_default_inbox_has_three_sections_across_all_repos() {
        let queries = queries(None);
        let titles: Vec<&str> = queries.iter().map(|(title, _)| title.as_str()).collect();
        assert_eq!(
            titles,
            ["Review requested", "Your pull requests", "Involved"]
        );
        for (_, query) in &queries {
            assert!(query.starts_with("is:open is:pr "), "{query}");
            assert!(query.ends_with(" archived:false"), "{query}");
        }
        assert!(queries[2].1.contains("-author:@me -review-requested:@me"));
    }

    #[test]
    fn a_repo_inbox_is_scoped_and_lists_everything_else() {
        let queries = queries(Some("o/r"));
        assert_eq!(queries.len(), 4);
        for (_, query) in &queries {
            assert!(query.contains("repo:o/r"), "{query}");
            assert!(!query.contains("archived:false"), "{query}");
        }
        assert_eq!(queries[3].0, "Open in o/r");
        assert!(queries[3].1.ends_with("-involves:@me"));
    }
}
