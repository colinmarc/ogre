use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::config::DiffLayout;
use crate::model::{DraftComment, PullRef, ReviewVerdict, Side};

const VISIT_ROTATION: SignedDuration = SignedDuration::from_mins(20);

#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<Connection>>,
}

#[derive(Clone, Debug, Default)]
pub struct Visit {
    pub previous_opened_at: Option<Timestamp>,
    pub previous_head_sha: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ViewedFile {
    pub path: String,
    pub blob_sha: String,
}

#[derive(Clone, Debug, Default)]
pub struct DraftReview {
    pub body: String,
    pub verdict: ReviewVerdict,
}

pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OGRE_DATA_DIR") {
        return PathBuf::from(dir);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ogre")
}

pub fn cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OGRE_CACHE_DIR") {
        return PathBuf::from(dir);
    }
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ogre")
}

impl Store {
    pub fn open_default() -> Result<Self> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir)?;
        Self::open(&dir.join("ogre.sqlite"))
    }

    pub fn open(path: &std::path::Path) -> Result<Self> {
        let connection = Connection::open(path).with_context(|| format!("opening {path:?}"))?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let connection = self.connection.lock().expect("store lock poisoned");
        f(&connection)
    }

    pub fn last_visit(&self, pull: &PullRef) -> Result<Option<(Timestamp, Option<String>)>> {
        let key = pull.to_string();
        self.with(|c| {
            Ok(c.query_row(
                "SELECT opened_at, head_sha FROM visits WHERE pull = ?1",
                params![key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?
            .map(|(at, sha)| at.parse().map(|at| (at, sha)))
            .transpose()?)
        })
    }

    pub fn record_visit(&self, pull: &PullRef, head_sha: &str) -> Result<Visit> {
        let key = pull.to_string();
        let now = Timestamp::now();
        self.with(|c| {
            let existing = c
                .query_row(
                    "SELECT previous_opened_at, opened_at, previous_head_sha, head_sha FROM visits WHERE pull = ?1",
                    params![key],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?;
            let visit = match existing {
                None => {
                    c.execute(
                        "INSERT INTO visits (pull, previous_opened_at, opened_at, previous_head_sha, head_sha) VALUES (?1, NULL, ?2, NULL, ?3)",
                        params![key, now.to_string(), head_sha],
                    )?;
                    Visit::default()
                }
                Some((previous_at, opened_at, previous_sha, current_sha)) => {
                    let opened_at: Timestamp = opened_at.parse()?;
                    if now.duration_since(opened_at) > VISIT_ROTATION {
                        c.execute(
                            "UPDATE visits SET previous_opened_at = ?2, opened_at = ?3, previous_head_sha = ?4, head_sha = ?5 WHERE pull = ?1",
                            params![key, opened_at.to_string(), now.to_string(), current_sha, head_sha],
                        )?;
                        Visit {
                            previous_opened_at: Some(opened_at),
                            previous_head_sha: current_sha,
                        }
                    } else {
                        c.execute(
                            "UPDATE visits SET opened_at = ?2, head_sha = ?3 WHERE pull = ?1",
                            params![key, now.to_string(), head_sha],
                        )?;
                        Visit {
                            previous_opened_at: previous_at.map(|at| at.parse()).transpose()?,
                            previous_head_sha: previous_sha,
                        }
                    }
                }
            };
            c.execute(
                "INSERT OR IGNORE INTO head_history (pull, head_sha, first_seen_at) VALUES (?1, ?2, ?3)",
                params![key, head_sha, now.to_string()],
            )?;
            Ok(visit)
        })
    }

    pub fn ignored(&self) -> Result<HashSet<String>> {
        self.with(|c| {
            let mut statement = c.prepare("SELECT pull FROM ignored")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<std::result::Result<HashSet<_>, _>>()?)
        })
    }

    pub fn set_ignored(&self, pull: &PullRef, ignored: bool) -> Result<()> {
        let key = pull.to_string();
        self.with(|c| {
            if ignored {
                c.execute(
                    "INSERT OR REPLACE INTO ignored (pull, ignored_at) VALUES (?1, ?2)",
                    params![key, Timestamp::now().to_string()],
                )?;
            } else {
                c.execute("DELETE FROM ignored WHERE pull = ?1", params![key])?;
            }
            Ok(())
        })
    }

    pub fn mark_visited(&self, pull: &PullRef) -> Result<()> {
        let key = pull.to_string();
        let now = Timestamp::now().to_string();
        self.with(|c| {
            let updated = c.execute(
                "UPDATE visits SET opened_at = ?2 WHERE pull = ?1",
                params![key, now],
            )?;
            if updated == 0 {
                c.execute(
                    "INSERT INTO visits (pull, previous_opened_at, opened_at, previous_head_sha, head_sha) VALUES (?1, NULL, ?2, NULL, NULL)",
                    params![key, now],
                )?;
            }
            Ok(())
        })
    }

    pub fn touch_visit(&self, pull: &PullRef, head_sha: &str) -> Result<()> {
        let key = pull.to_string();
        self.with(|c| {
            c.execute(
                "UPDATE visits SET opened_at = ?2, head_sha = ?3 WHERE pull = ?1",
                params![key, Timestamp::now().to_string(), head_sha],
            )?;
            c.execute(
                "INSERT OR IGNORE INTO head_history (pull, head_sha, first_seen_at) VALUES (?1, ?2, ?3)",
                params![key, head_sha, Timestamp::now().to_string()],
            )?;
            Ok(())
        })
    }

    pub fn mark_all_seen(&self, pull: &PullRef, head_sha: &str) -> Result<()> {
        let key = pull.to_string();
        let now = Timestamp::now().to_string();
        self.with(|c| {
            c.execute(
                "UPDATE visits SET previous_opened_at = ?2, opened_at = ?2, previous_head_sha = ?3, head_sha = ?3 WHERE pull = ?1",
                params![key, now, head_sha],
            )?;
            Ok(())
        })
    }

    pub fn viewed_files(&self, pull: &PullRef) -> Result<Vec<ViewedFile>> {
        let key = pull.to_string();
        self.with(|c| {
            let mut statement =
                c.prepare("SELECT path, blob_sha FROM viewed_files WHERE pull = ?1")?;
            let rows = statement.query_map(params![key], |row| {
                Ok(ViewedFile {
                    path: row.get(0)?,
                    blob_sha: row.get(1)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    pub fn set_file_viewed(
        &self,
        pull: &PullRef,
        path: &str,
        blob_sha: &str,
        viewed: bool,
    ) -> Result<()> {
        let key = pull.to_string();
        self.with(|c| {
            if viewed {
                c.execute(
                    "INSERT OR REPLACE INTO viewed_files (pull, path, blob_sha, viewed_at) VALUES (?1, ?2, ?3, ?4)",
                    params![key, path, blob_sha, Timestamp::now().to_string()],
                )?;
            } else {
                c.execute(
                    "DELETE FROM viewed_files WHERE pull = ?1 AND path = ?2",
                    params![key, path],
                )?;
            }
            Ok(())
        })
    }

    pub fn drafts(&self, pull: &PullRef) -> Result<Vec<DraftComment>> {
        let key = pull.to_string();
        self.with(|c| {
            let mut statement = c.prepare(
                "SELECT id, path, side, start_line, line, body, reply_to, created_at FROM drafts WHERE pull = ?1 ORDER BY id",
            )?;
            let rows = statement.query_map(params![key], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?;
            let mut drafts = Vec::new();
            for row in rows {
                let (id, path, side, start_line, line, body, reply_to, created_at) = row?;
                drafts.push(DraftComment {
                    id,
                    path,
                    side: if side == "LEFT" { Side::Left } else { Side::Right },
                    start_line: start_line.map(|l| l as u64),
                    line: line as u64,
                    body,
                    reply_to,
                    created_at: created_at.parse()?,
                });
            }
            Ok(drafts)
        })
    }

    pub fn insert_draft(&self, pull: &PullRef, draft: &DraftComment) -> Result<i64> {
        let key = pull.to_string();
        self.with(|c| {
            c.execute(
                "INSERT INTO drafts (pull, path, side, start_line, line, body, reply_to, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    key,
                    draft.path,
                    draft.side.api_name(),
                    draft.start_line.map(|l| l as i64),
                    draft.line as i64,
                    draft.body,
                    draft.reply_to,
                    draft.created_at.to_string(),
                ],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn update_draft_body(&self, id: i64, body: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE drafts SET body = ?2 WHERE id = ?1",
                params![id, body],
            )?;
            Ok(())
        })
    }

    pub fn delete_draft(&self, id: i64) -> Result<()> {
        self.with(|c| {
            c.execute("DELETE FROM drafts WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    pub fn clear_drafts(&self, pull: &PullRef) -> Result<()> {
        let key = pull.to_string();
        self.with(|c| {
            c.execute("DELETE FROM drafts WHERE pull = ?1", params![key])?;
            c.execute("DELETE FROM draft_reviews WHERE pull = ?1", params![key])?;
            Ok(())
        })
    }

    pub fn draft_review(&self, pull: &PullRef) -> Result<DraftReview> {
        let key = pull.to_string();
        self.with(|c| {
            let row = c
                .query_row(
                    "SELECT body, verdict FROM draft_reviews WHERE pull = ?1",
                    params![key],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            Ok(match row {
                Some((body, verdict)) => DraftReview {
                    body,
                    verdict: match verdict.as_str() {
                        "APPROVE" => ReviewVerdict::Approve,
                        "REQUEST_CHANGES" => ReviewVerdict::RequestChanges,
                        _ => ReviewVerdict::Comment,
                    },
                },
                None => DraftReview::default(),
            })
        })
    }

    /// The diff layout last chosen in the app, if any. Overrides the
    /// `diff` default from the config file.
    pub fn diff_layout(&self) -> Result<Option<DiffLayout>> {
        Ok(self
            .preference("diff_layout")?
            .and_then(|value| match value.as_str() {
                "split" => Some(DiffLayout::Split),
                "unified" => Some(DiffLayout::Unified),
                _ => None,
            }))
    }

    pub fn set_diff_layout(&self, layout: DiffLayout) -> Result<()> {
        let value = match layout {
            DiffLayout::Split => "split",
            DiffLayout::Unified => "unified",
        };
        self.set_preference("diff_layout", value)
    }

    fn preference(&self, key: &str) -> Result<Option<String>> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT value FROM preferences WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
        })
    }

    fn set_preference(&self, key: &str, value: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO preferences (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
            Ok(())
        })
    }

    pub fn save_draft_review(&self, pull: &PullRef, review: &DraftReview) -> Result<()> {
        let key = pull.to_string();
        self.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO draft_reviews (pull, body, verdict) VALUES (?1, ?2, ?3)",
                params![key, review.body, review.verdict.api_event()],
            )?;
            Ok(())
        })
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS visits (
    pull TEXT PRIMARY KEY,
    previous_opened_at TEXT,
    opened_at TEXT NOT NULL,
    previous_head_sha TEXT,
    head_sha TEXT
);
CREATE TABLE IF NOT EXISTS head_history (
    pull TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    first_seen_at TEXT NOT NULL,
    PRIMARY KEY (pull, head_sha)
);
CREATE TABLE IF NOT EXISTS viewed_files (
    pull TEXT NOT NULL,
    path TEXT NOT NULL,
    blob_sha TEXT NOT NULL,
    viewed_at TEXT NOT NULL,
    PRIMARY KEY (pull, path)
);
CREATE TABLE IF NOT EXISTS drafts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pull TEXT NOT NULL,
    path TEXT NOT NULL,
    side TEXT NOT NULL,
    start_line INTEGER,
    line INTEGER NOT NULL,
    body TEXT NOT NULL,
    reply_to TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS drafts_pull ON drafts (pull);
CREATE TABLE IF NOT EXISTS draft_reviews (
    pull TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    verdict TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS ignored (
    pull TEXT PRIMARY KEY,
    ignored_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS preferences (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn pull() -> PullRef {
        PullRef {
            owner: "o".into(),
            repo: "r".into(),
            number: 1,
        }
    }

    #[test]
    fn first_visit_has_no_previous() -> Result<()> {
        let store = Store::open_in_memory()?;
        let visit = store.record_visit(&pull(), "abc")?;
        assert!(visit.previous_opened_at.is_none());
        let again = store.record_visit(&pull(), "abc")?;
        assert!(again.previous_opened_at.is_none());
        Ok(())
    }

    #[test]
    fn diff_layout_round_trip() -> Result<()> {
        let store = Store::open_in_memory()?;
        assert_eq!(store.diff_layout()?, None);
        store.set_diff_layout(DiffLayout::Unified)?;
        assert_eq!(store.diff_layout()?, Some(DiffLayout::Unified));
        store.set_diff_layout(DiffLayout::Split)?;
        assert_eq!(store.diff_layout()?, Some(DiffLayout::Split));
        Ok(())
    }

    #[test]
    fn drafts_round_trip() -> Result<()> {
        let store = Store::open_in_memory()?;
        let draft = DraftComment {
            id: 0,
            path: "src/main.rs".into(),
            side: Side::Right,
            start_line: Some(3),
            line: 5,
            body: "nit".into(),
            reply_to: None,
            created_at: Timestamp::now(),
        };
        let id = store.insert_draft(&pull(), &draft)?;
        store.update_draft_body(id, "nit: rename")?;
        let drafts = store.drafts(&pull())?;
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].body, "nit: rename");
        assert_eq!(drafts[0].start_line, Some(3));
        store.delete_draft(id)?;
        assert!(store.drafts(&pull())?.is_empty());
        Ok(())
    }
}
