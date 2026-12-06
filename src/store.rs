//! Normal-mode persistence: search history and saved answers (SQLite).
//!
//! INCOGNITO NEVER REACHES THIS MODULE. The only write paths are
//! [`Store::record_search`] (called only when `Plan::record` is true, which
//! policy guarantees is false in incognito) and [`Store::save_answer`]
//! (the "Save" button, which the UI hides in incognito and the API refuses
//! for incognito requests).
//!
//! `PRAGMA secure_delete = ON` makes SQLite overwrite deleted rows with
//! zeros, so "Clear history" really removes the text from disk. We keep the
//! default rollback journal (not WAL) so deleted data does not linger in a
//! `-wal` file.
//!
//! Calls are synchronous and fast (single-user, tiny tables); a mutex
//! serialises access.

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::policy::Mode;

pub struct Store {
    conn: Mutex<Connection>,
    max_history: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryEntry {
    pub id: i64,
    pub query: String,
    pub mode: Mode,
    /// Unix seconds.
    pub created_at: i64,
}

/// A numbered source attached to a saved answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceRef {
    pub index: usize,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SaveRequest {
    pub query: String,
    pub mode: Mode,
    pub answer: String,
    #[serde(default)]
    pub sources: Vec<SourceRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedAnswer {
    pub id: i64,
    pub query: String,
    pub mode: Mode,
    pub answer: String,
    pub sources: Vec<SourceRef>,
    pub created_at: i64,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    query TEXT NOT NULL,
    mode TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS saved (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    query TEXT NOT NULL,
    mode TEXT NOT NULL,
    answer TEXT NOT NULL,
    sources TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
";

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn mode_str(m: Mode) -> &'static str {
    match m {
        Mode::Results => "results",
        Mode::Quick => "quick",
        Mode::Deep => "deep",
        Mode::Agent => "agent",
        Mode::Research => "research",
    }
}

fn parse_mode(s: &str) -> Mode {
    match s {
        "quick" => Mode::Quick,
        "deep" => Mode::Deep,
        "agent" => Mode::Agent,
        "research" => Mode::Research,
        _ => Mode::Results,
    }
}

impl Store {
    pub fn open(path: &Path, max_history: u32) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?, max_history)
    }

    pub fn open_in_memory(max_history: u32) -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?, max_history)
    }

    fn init(conn: Connection, max_history: u32) -> anyhow::Result<Self> {
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn), max_history })
    }

    /// Append to history and prune the oldest entries beyond the cap.
    pub fn record_search(&self, query: &str, mode: Mode) -> anyhow::Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO history (query, mode, created_at) VALUES (?1, ?2, ?3)",
            params![query, mode_str(mode), now()],
        )?;
        let id = conn.last_insert_rowid();
        conn.execute(
            "DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY id DESC LIMIT ?1)",
            params![self.max_history.max(1)],
        )?;
        Ok(id)
    }

    /// Most recent first. `filter` is an optional substring match.
    pub fn history(&self, limit: u32, filter: Option<&str>) -> anyhow::Result<Vec<HistoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let pattern = format!("%{}%", filter.unwrap_or("").replace('%', "\\%").replace('_', "\\_"));
        let mut stmt = conn.prepare(
            "SELECT id, query, mode, created_at FROM history WHERE query LIKE ?1 ESCAPE '\\' ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pattern, limit], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                query: r.get(1)?,
                mode: parse_mode(&r.get::<_, String>(2)?),
                created_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn delete_history(&self, id: i64) -> anyhow::Result<bool> {
        Ok(self.conn.lock().unwrap().execute("DELETE FROM history WHERE id = ?1", params![id])? > 0)
    }

    /// Delete all history, then VACUUM so the file shrinks and old pages go.
    pub fn clear_history(&self) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM history", [])?;
        conn.execute_batch("VACUUM")?;
        Ok(())
    }

    pub fn save_answer(&self, req: &SaveRequest) -> anyhow::Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO saved (query, mode, answer, sources, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![req.query, mode_str(req.mode), req.answer, serde_json::to_string(&req.sources)?, now()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Saved answers without their bodies (for the list view).
    pub fn saved(&self, limit: u32) -> anyhow::Result<Vec<HistoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, query, mode, created_at FROM saved ORDER BY id DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                query: r.get(1)?,
                mode: parse_mode(&r.get::<_, String>(2)?),
                created_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn get_saved(&self, id: i64) -> anyhow::Result<Option<SavedAnswer>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, query, mode, answer, sources, created_at FROM saved WHERE id = ?1",
            params![id],
            |r| {
                let sources: String = r.get(4)?;
                Ok(SavedAnswer {
                    id: r.get(0)?,
                    query: r.get(1)?,
                    mode: parse_mode(&r.get::<_, String>(2)?),
                    answer: r.get(3)?,
                    sources: serde_json::from_str(&sources).unwrap_or_default(),
                    created_at: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn delete_saved(&self, id: i64) -> anyhow::Result<bool> {
        Ok(self.conn.lock().unwrap().execute("DELETE FROM saved WHERE id = ?1", params![id])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_prunes_and_filters() {
        let s = Store::open_in_memory(3).unwrap();
        for q in ["alpha", "beta", "gamma", "delta"] {
            s.record_search(q, Mode::Quick).unwrap();
        }
        let h = s.history(10, None).unwrap();
        assert_eq!(h.iter().map(|e| e.query.as_str()).collect::<Vec<_>>(), ["delta", "gamma", "beta"]);
        assert_eq!(s.history(10, Some("amm")).unwrap()[0].query, "gamma");
        // LIKE wildcards in the filter are literal.
        assert!(s.history(10, Some("%")).unwrap().is_empty());
        assert!(s.delete_history(h[0].id).unwrap());
        s.clear_history().unwrap();
        assert!(s.history(10, None).unwrap().is_empty());
    }

    #[test]
    fn saved_round_trip() {
        let s = Store::open_in_memory(10).unwrap();
        let req = SaveRequest {
            query: "q".into(),
            mode: Mode::Deep,
            answer: "**A** [1]".into(),
            sources: vec![SourceRef { index: 1, title: "T".into(), url: "https://t".into() }],
        };
        let id = s.save_answer(&req).unwrap();
        let got = s.get_saved(id).unwrap().unwrap();
        assert_eq!((got.query, got.mode, got.answer, got.sources), (req.query, req.mode, req.answer, req.sources));
        assert_eq!(s.saved(10).unwrap().len(), 1);
        assert!(s.delete_saved(id).unwrap());
        assert!(s.get_saved(id).unwrap().is_none());
    }

    #[test]
    fn deleted_history_is_scrubbed_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let s = Store::open(&path, 100).unwrap();
        s.record_search("very-secret-query-text", Mode::Results).unwrap();
        s.clear_history().unwrap();
        drop(s);
        let bytes = std::fs::read(&path).unwrap();
        let needle = b"very-secret-query-text";
        assert!(!bytes.windows(needle.len()).any(|w| w == needle), "deleted text still on disk");
    }
}
