use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::config::DiffLayout;
use crate::model::{
    CommitRange, DraftComment, Note, NoteLocation, Priority, PullRef, ReviewVerdict, Seen, Side,
};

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
        prepare(&connection)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        let connection = Connection::open_in_memory()?;
        prepare(&connection)?;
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

    /// Makes now, at `head_sha`, what later activity is compared against,
    /// whether or not the pull request has been visited before. Returns the
    /// visit as it now stands.
    pub fn mark_all_seen(&self, pull: &PullRef, head_sha: &str) -> Result<Visit> {
        let key = pull.to_string();
        let now = Timestamp::now();
        self.with(|c| {
            c.execute(
                "INSERT INTO visits (pull, previous_opened_at, opened_at, previous_head_sha, head_sha) VALUES (?1, ?2, ?2, ?3, ?3)
                 ON CONFLICT (pull) DO UPDATE SET previous_opened_at = ?2, opened_at = ?2, previous_head_sha = ?3, head_sha = ?3",
                params![key, now.to_string(), head_sha],
            )?;
            Ok(Visit {
                previous_opened_at: Some(now),
                previous_head_sha: Some(head_sha.to_string()),
            })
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

    /// What is new on the pull request that the reviewer has been to, each
    /// by its [`Seen::key`].
    pub fn seen(&self, pull: &PullRef) -> Result<HashSet<String>> {
        let key = pull.to_string();
        self.with(|c| {
            let mut statement = c.prepare("SELECT item FROM seen WHERE pull = ?1")?;
            let rows = statement.query_map(params![key], |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<std::result::Result<HashSet<_>, _>>()?)
        })
    }

    pub fn mark_seen(&self, pull: &PullRef, items: &[Seen]) -> Result<()> {
        let key = pull.to_string();
        let now = Timestamp::now().to_string();
        self.with(|c| {
            let mut statement =
                c.prepare("INSERT OR IGNORE INTO seen (pull, item, seen_at) VALUES (?1, ?2, ?3)")?;
            for item in items {
                statement.execute(params![key, item.key(), now])?;
            }
            Ok(())
        })
    }

    pub fn drafts(&self, pull: &PullRef) -> Result<Vec<DraftComment>> {
        let key = pull.to_string();
        self.with(|c| {
            let mut statement = c.prepare(
                "SELECT id, path, side, start_line, line, body, reply_to, created_at, from_sha, to_sha FROM drafts WHERE pull = ?1 ORDER BY id",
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
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            })?;
            let mut drafts = Vec::new();
            for row in rows {
                let (id, path, side, start_line, line, body, reply_to, created_at, from, to) = row?;
                drafts.push(DraftComment {
                    id,
                    path,
                    side: if side == "LEFT" { Side::Left } else { Side::Right },
                    start_line: start_line.map(|l| l as u64),
                    line: line as u64,
                    body,
                    reply_to,
                    created_at: created_at.parse()?,
                    on: from.zip(to).map(|(from, to)| CommitRange { from, to }),
                });
            }
            Ok(drafts)
        })
    }

    pub fn insert_draft(&self, pull: &PullRef, draft: &DraftComment) -> Result<i64> {
        let key = pull.to_string();
        self.with(|c| {
            c.execute(
                "INSERT INTO drafts (pull, path, side, start_line, line, body, reply_to, created_at, from_sha, to_sha) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    key,
                    draft.path,
                    draft.side.api_name(),
                    draft.start_line.map(|l| l as i64),
                    draft.line as i64,
                    draft.body,
                    draft.reply_to,
                    draft.created_at.to_string(),
                    draft.on.as_ref().map(|on| on.from.as_str()),
                    draft.on.as_ref().map(|on| on.to.as_str()),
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

    pub fn notes(&self, pull: &PullRef) -> Result<Vec<Note>> {
        let key = pull.to_string();
        self.with(|c| {
            let mut statement = c.prepare(
                "SELECT id, path, side, start_line, line, body, by_agent, created_at, from_sha, to_sha, priority FROM notes WHERE pull = ?1 AND path IS NOT NULL AND line IS NOT NULL ORDER BY id",
            )?;
            let rows = statement.query_map(params![key], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, bool>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            })?;
            let mut notes = Vec::new();
            for row in rows {
                let (id, path, side, start_line, line, body, by_agent, created_at, from, to, priority) =
                    row?;
                notes.push(Note {
                    id,
                    at: NoteLocation {
                        path,
                        side: if side.as_deref() == Some("LEFT") {
                            Side::Left
                        } else {
                            Side::Right
                        },
                        start_line: start_line.map(|l| l as u64),
                        line: line as u64,
                        on: from.zip(to).map(|(from, to)| CommitRange { from, to }),
                    },
                    body,
                    by_agent,
                    priority: priority.and_then(|p| p.parse::<Priority>().ok()),
                    created_at: created_at.parse()?,
                });
            }
            Ok(notes)
        })
    }

    pub fn insert_note(&self, pull: &PullRef, note: &Note) -> Result<i64> {
        let key = pull.to_string();
        let at = &note.at;
        let on = at.on.as_ref();
        self.with(|c| {
            c.execute(
                "INSERT INTO notes (pull, path, side, start_line, line, body, by_agent, created_at, from_sha, to_sha, priority) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    key,
                    at.path,
                    at.side.api_name(),
                    at.start_line.map(|l| l as i64),
                    at.line as i64,
                    note.body,
                    note.by_agent,
                    note.created_at.to_string(),
                    on.map(|on| on.from.as_str()),
                    on.map(|on| on.to.as_str()),
                    note.priority.map(Priority::name),
                ],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn update_note_body(&self, id: i64, body: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE notes SET body = ?2 WHERE id = ?1",
                params![id, body],
            )?;
            Ok(())
        })
    }

    /// Deletes one of a pull request's notes. Returns whether it had a note
    /// with that id.
    pub fn delete_note(&self, pull: &PullRef, id: i64) -> Result<bool> {
        let key = pull.to_string();
        self.with(|c| {
            let deleted = c.execute(
                "DELETE FROM notes WHERE pull = ?1 AND id = ?2",
                params![key, id],
            )?;
            Ok(deleted > 0)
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

/// Creates whatever tables are missing, and adds the columns that tables
/// made by earlier versions lack.
fn prepare(connection: &Connection) -> Result<()> {
    connection.execute_batch(SCHEMA)?;
    for (table, column) in [
        ("drafts", "from_sha"),
        ("drafts", "to_sha"),
        ("notes", "priority"),
    ] {
        let exists = connection
            .prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?
            .exists(params![table, column])?;
        if !exists {
            connection.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
        }
    }
    Ok(())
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
CREATE TABLE IF NOT EXISTS seen (
    pull TEXT NOT NULL,
    item TEXT NOT NULL,
    seen_at TEXT NOT NULL,
    PRIMARY KEY (pull, item)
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
    created_at TEXT NOT NULL,
    from_sha TEXT,
    to_sha TEXT
);
CREATE INDEX IF NOT EXISTS drafts_pull ON drafts (pull);
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pull TEXT NOT NULL,
    path TEXT,
    side TEXT,
    start_line INTEGER,
    line INTEGER,
    body TEXT NOT NULL,
    by_agent INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    from_sha TEXT,
    to_sha TEXT,
    priority TEXT
);
CREATE INDEX IF NOT EXISTS notes_pull ON notes (pull);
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
    fn older_stores_gain_the_columns_they_lack() -> Result<()> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE drafts (id INTEGER PRIMARY KEY AUTOINCREMENT, pull TEXT NOT NULL, path TEXT NOT NULL, side TEXT NOT NULL, start_line INTEGER, line INTEGER NOT NULL, body TEXT NOT NULL, reply_to TEXT, created_at TEXT NOT NULL);
             INSERT INTO drafts (pull, path, side, line, body, created_at) VALUES ('o/r#1', 'a.rs', 'RIGHT', 2, 'old', '2024-05-01T00:00:00Z');",
        )?;
        prepare(&connection)?;
        prepare(&connection)?;
        let store = Store {
            connection: Arc::new(Mutex::new(connection)),
        };
        let drafts = store.drafts(&pull())?;
        assert_eq!((drafts[0].body.as_str(), &drafts[0].on), ("old", &None));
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
            on: Some(CommitRange {
                from: "parent".into(),
                to: "commit".into(),
            }),
        };
        let id = store.insert_draft(&pull(), &draft)?;
        store.update_draft_body(id, "nit: rename")?;
        let drafts = store.drafts(&pull())?;
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].body, "nit: rename");
        assert_eq!(drafts[0].start_line, Some(3));
        assert_eq!(drafts[0].on, draft.on);
        store.delete_draft(id)?;
        assert!(store.drafts(&pull())?.is_empty());
        Ok(())
    }

    /// Pretend the current visit started `minutes` ago.
    fn age_visit(store: &Store, minutes: i64) -> Result<Timestamp> {
        let opened = Timestamp::now() - SignedDuration::from_mins(minutes);
        store.with(|c| {
            c.execute(
                "UPDATE visits SET opened_at = ?1",
                params![opened.to_string()],
            )?;
            Ok(())
        })?;
        Ok(opened)
    }

    #[test]
    fn a_visit_after_a_break_rotates_the_previous_one() -> Result<()> {
        let store = Store::open_in_memory()?;
        store.record_visit(&pull(), "one")?;
        let opened = age_visit(&store, 60)?;
        let visit = store.record_visit(&pull(), "two")?;
        assert_eq!(visit.previous_opened_at, Some(opened));
        assert_eq!(visit.previous_head_sha.as_deref(), Some("one"));
        let (_, head) = store.last_visit(&pull())?.unwrap();
        assert_eq!(head.as_deref(), Some("two"));
        Ok(())
    }

    #[test]
    fn a_quick_return_keeps_the_previous_visit() -> Result<()> {
        let store = Store::open_in_memory()?;
        store.record_visit(&pull(), "one")?;
        let first = age_visit(&store, 60)?;
        store.record_visit(&pull(), "two")?;
        age_visit(&store, 5)?;
        let visit = store.record_visit(&pull(), "three")?;
        assert_eq!(visit.previous_opened_at, Some(first));
        assert_eq!(visit.previous_head_sha.as_deref(), Some("one"));
        let (_, head) = store.last_visit(&pull())?.unwrap();
        assert_eq!(head.as_deref(), Some("three"));
        Ok(())
    }

    #[test]
    fn touching_a_visit_moves_the_head_but_not_the_baseline() -> Result<()> {
        let store = Store::open_in_memory()?;
        store.record_visit(&pull(), "one")?;
        let first = age_visit(&store, 60)?;
        store.record_visit(&pull(), "two")?;
        store.touch_visit(&pull(), "three")?;
        age_visit(&store, 1)?;
        let visit = store.record_visit(&pull(), "three")?;
        assert_eq!(visit.previous_opened_at, Some(first));
        assert_eq!(visit.previous_head_sha.as_deref(), Some("one"));
        Ok(())
    }

    #[test]
    fn marking_all_seen_resets_the_baseline_to_now() -> Result<()> {
        let store = Store::open_in_memory()?;
        store.record_visit(&pull(), "one")?;
        age_visit(&store, 60)?;
        store.record_visit(&pull(), "two")?;
        let before = Timestamp::now();
        let seen = store.mark_all_seen(&pull(), "two")?;
        let visit = store.record_visit(&pull(), "two")?;
        assert!(visit.previous_opened_at.is_some_and(|at| at >= before));
        assert_eq!(visit.previous_opened_at, seen.previous_opened_at);
        assert_eq!(visit.previous_head_sha.as_deref(), Some("two"));
        assert_eq!(seen.previous_head_sha.as_deref(), Some("two"));

        let unvisited = PullRef {
            number: 2,
            ..pull()
        };
        store.mark_all_seen(&unvisited, "head")?;
        let (_, head) = store.last_visit(&unvisited)?.unwrap();
        assert_eq!(head.as_deref(), Some("head"));
        Ok(())
    }

    #[test]
    fn mark_visited_creates_or_updates_a_visit() -> Result<()> {
        let store = Store::open_in_memory()?;
        assert!(store.last_visit(&pull())?.is_none());
        store.mark_visited(&pull())?;
        let (_, head) = store.last_visit(&pull())?.unwrap();
        assert_eq!(head, None);
        store.record_visit(&pull(), "one")?;
        let old = age_visit(&store, 60)?;
        store.mark_visited(&pull())?;
        let (opened, head) = store.last_visit(&pull())?.unwrap();
        assert!(opened > old);
        assert_eq!(head.as_deref(), Some("one"));
        Ok(())
    }

    #[test]
    fn what_was_seen_is_kept_for_its_pull_request() -> Result<()> {
        let store = Store::open_in_memory()?;
        let comment = Seen::Comment("node".into());
        store.mark_seen(&pull(), &[comment.clone(), Seen::Review(7)])?;
        store.mark_seen(&pull(), std::slice::from_ref(&comment))?;
        let seen = store.seen(&pull())?;
        assert_eq!(seen.len(), 2);
        assert!(seen.contains(&comment.key()) && seen.contains(&Seen::Review(7).key()));
        // A commit and a force-push that ends on it are told apart.
        assert_ne!(
            Seen::Commit("abc".into()).key(),
            Seen::ForcePush("abc".into()).key()
        );
        let other = PullRef {
            number: 2,
            ..pull()
        };
        assert!(store.seen(&other)?.is_empty());
        Ok(())
    }

    #[test]
    fn viewed_files_round_trip() -> Result<()> {
        let store = Store::open_in_memory()?;
        store.set_file_viewed(&pull(), "a.rs", "blob1", true)?;
        store.set_file_viewed(&pull(), "b.rs", "blob2", true)?;
        store.set_file_viewed(&pull(), "a.rs", "blob3", true)?;
        let mut viewed: Vec<(String, String)> = store
            .viewed_files(&pull())?
            .into_iter()
            .map(|v| (v.path, v.blob_sha))
            .collect();
        viewed.sort();
        assert_eq!(
            viewed,
            vec![
                ("a.rs".into(), "blob3".into()),
                ("b.rs".into(), "blob2".into())
            ]
        );
        store.set_file_viewed(&pull(), "a.rs", "blob3", false)?;
        assert_eq!(store.viewed_files(&pull())?.len(), 1);
        let other = PullRef {
            number: 2,
            ..pull()
        };
        assert!(store.viewed_files(&other)?.is_empty());
        Ok(())
    }

    #[test]
    fn ignored_pulls_round_trip() -> Result<()> {
        let store = Store::open_in_memory()?;
        assert!(store.ignored()?.is_empty());
        store.set_ignored(&pull(), true)?;
        store.set_ignored(&pull(), true)?;
        assert_eq!(store.ignored()?, HashSet::from(["o/r#1".to_string()]));
        store.set_ignored(&pull(), false)?;
        assert!(store.ignored()?.is_empty());
        Ok(())
    }

    #[test]
    fn draft_review_round_trip_and_clear() -> Result<()> {
        let store = Store::open_in_memory()?;
        let empty = store.draft_review(&pull())?;
        assert_eq!(
            (empty.body.as_str(), empty.verdict),
            ("", ReviewVerdict::Comment)
        );
        for verdict in [
            ReviewVerdict::Approve,
            ReviewVerdict::RequestChanges,
            ReviewVerdict::Comment,
        ] {
            store.save_draft_review(
                &pull(),
                &DraftReview {
                    body: "summary".into(),
                    verdict,
                },
            )?;
            let saved = store.draft_review(&pull())?;
            assert_eq!((saved.body.as_str(), saved.verdict), ("summary", verdict));
        }
        let draft = DraftComment {
            id: 0,
            path: "a.rs".into(),
            side: Side::Left,
            start_line: None,
            line: 9,
            body: "left side".into(),
            reply_to: Some("thread-1".into()),
            created_at: Timestamp::now(),
            on: None,
        };
        store.insert_draft(&pull(), &draft)?;
        let other = PullRef {
            number: 2,
            ..pull()
        };
        store.insert_draft(&other, &draft)?;
        let saved = store.drafts(&pull())?;
        assert_eq!(saved[0].side, Side::Left);
        assert_eq!(saved[0].reply_to.as_deref(), Some("thread-1"));
        assert_eq!(saved[0].start_line, None);
        store.clear_drafts(&pull())?;
        assert!(store.drafts(&pull())?.is_empty());
        assert_eq!(store.draft_review(&pull())?.body, "");
        assert_eq!(store.drafts(&other)?.len(), 1);
        Ok(())
    }

    #[test]
    fn notes_round_trip_and_outlive_the_pending_review() -> Result<()> {
        let store = Store::open_in_memory()?;
        let on_lines = Note {
            id: 0,
            at: NoteLocation {
                path: "src/main.rs".into(),
                side: Side::Left,
                start_line: Some(3),
                line: 5,
                on: Some(CommitRange {
                    from: "parent".into(),
                    to: "commit".into(),
                }),
            },
            body: "check this".into(),
            by_agent: true,
            priority: Some(Priority::P2),
            created_at: Timestamp::now(),
        };
        let mine = Note {
            at: NoteLocation {
                path: "src/lib.rs".into(),
                side: Side::Right,
                start_line: None,
                line: 9,
                on: None,
            },
            body: "overall".into(),
            by_agent: false,
            priority: None,
            ..on_lines.clone()
        };
        let first = store.insert_note(&pull(), &on_lines)?;
        let second = store.insert_note(&pull(), &mine)?;
        store.update_note_body(second, "overall: fine")?;
        store.clear_drafts(&pull())?;

        let notes = store.notes(&pull())?;
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].at, on_lines.at);
        assert_eq!((notes[0].by_agent, notes[0].author()), (true, "agent"));
        assert_eq!(
            (notes[0].priority, notes[1].priority),
            (Some(Priority::P2), None)
        );
        assert_eq!(notes[1].at, mine.at);
        assert_eq!(notes[1].body, "overall: fine");
        assert_eq!((notes[1].by_agent, notes[1].author()), (false, "you"));

        let other = PullRef {
            number: 2,
            ..pull()
        };
        assert!(store.notes(&other)?.is_empty());
        assert!(!store.delete_note(&other, first)?);
        assert!(store.delete_note(&pull(), first)?);
        assert!(!store.delete_note(&pull(), first)?);
        assert_eq!(store.notes(&pull())?.len(), 1);
        Ok(())
    }

    #[test]
    fn reopening_a_store_keeps_its_data() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("ogre-store-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("ogre.sqlite");
        {
            let store = Store::open(&path)?;
            store.set_diff_layout(DiffLayout::Unified)?;
        }
        let store = Store::open(&path)?;
        assert_eq!(store.diff_layout()?, Some(DiffLayout::Unified));
        drop(store);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
