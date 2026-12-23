//! SQLite store: sessions, the event log (secrets redacted) and pre-edit file snapshots for undo.

use crate::Event;
use anyhow::{Context, Result};
use regex::Regex;
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        conn.execute_batch(
            "pragma journal_mode = wal;
             create table if not exists sessions(id integer primary key, root text not null, task text not null, started integer not null);
             create table if not exists events(id integer primary key, session integer not null references sessions(id), ts integer not null, kind text not null, data text not null);
             create table if not exists snapshots(session integer not null references sessions(id), path text not null, before text, primary key(session, path));",
        )?;
        Ok(Self { conn })
    }

    /// One DB per user, outside every repo, so logs never get committed.
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("agent").join("agent.db")
    }

    pub fn new_session(&self, root: &Path, task: &str) -> Result<i64> {
        self.conn.execute("insert into sessions(root, task, started) values (?1, ?2, ?3)", params![root.to_string_lossy(), redact(task), now_ms()])?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn log(&self, session: i64, e: &Event) -> Result<()> {
        let v = serde_json::to_value(e)?;
        let kind = v["kind"].as_str().unwrap_or("unknown").to_string();
        self.conn.execute("insert into events(session, ts, kind, data) values (?1, ?2, ?3, ?4)", params![session, now_ms(), kind, redact(&v.to_string())])?;
        Ok(())
    }

    /// Keep only the first snapshot per file per session: that is the state before the agent touched it.
    pub fn snapshot(&self, session: i64, path: &Path, before: Option<&str>) -> Result<()> {
        self.conn.execute("insert or ignore into snapshots(session, path, before) values (?1, ?2, ?3)", params![session, path.to_string_lossy(), before])?;
        Ok(())
    }

    /// Latest session in `root` that changed at least one file.
    pub fn last_changing_session(&self, root: &Path) -> Result<Option<(i64, String)>> {
        Ok(self.changing_sessions(root, 1)?.into_iter().next())
    }

    /// Sessions in `root` that changed at least one file, newest first.
    pub fn changing_sessions(&self, root: &Path, limit: usize) -> Result<Vec<(i64, String)>> {
        let mut st = self
            .conn
            .prepare("select id, task from sessions s where root = ?1 and exists (select 1 from snapshots where session = s.id) order by id desc limit ?2")?;
        let rows = st.query_map(params![root.to_string_lossy(), limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn snapshots(&self, session: i64) -> Result<Vec<(PathBuf, Option<String>)>> {
        let mut st = self.conn.prepare("select path, before from snapshots where session = ?1 order by path")?;
        let rows = st.query_map(params![session], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

static SECRETS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----", "[REDACTED PRIVATE KEY]"),
        (r#"(?i)\b((?:api[_-]?key|secret|token|passw(?:or)?d|authorization)\b\\?"?\s*[:=]\s*\\?"?)[^\s"'\\,;]{6,}"#, "${1}[REDACTED]"),
        (r"\bsk-[A-Za-z0-9_-]{20,}", "[REDACTED]"),
        (r"\bgh[pousr]_[A-Za-z0-9]{30,}", "[REDACTED]"),
        (r"\bgithub_pat_[A-Za-z0-9_]{30,}", "[REDACTED]"),
        (r"\bAKIA[0-9A-Z]{16}\b", "[REDACTED]"),
        (r"\bxox[abprs]-[A-Za-z0-9-]{10,}", "[REDACTED]"),
        (r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}", "[REDACTED JWT]"),
        (r"\bAIza[0-9A-Za-z_-]{35}\b", "[REDACTED]"),
        (r"(?i)\b(AccountKey|SharedAccessSignature|SharedAccessKey)=[^;\s]+", "${1}=[REDACTED]"),
        (r"\b([a-zA-Z][a-zA-Z0-9+.-]*://)[^/\s:@]+:[^/\s@]+@", "${1}[REDACTED]@"),
    ]
    .into_iter()
    .map(|(p, r)| (Regex::new(p).expect("valid secret regex"), r))
    .collect()
});

/// Mask things that look like credentials before they reach the log.
pub fn redact(s: &str) -> String {
    SECRETS.iter().fold(s.to_string(), |acc, (re, rep)| re.replace_all(&acc, *rep).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secrets() {
        let s = redact("API_KEY=abcd1234efgh token: \"xyz987654\" sk-abcdefghijklmnopqrstuvwx ghp_abcdefghijklmnopqrstuvwxyz0123456789 AKIAABCDEFGHIJKLMNOP");
        assert!(!s.contains("abcd1234efgh") && !s.contains("xyz987654") && !s.contains("sk-abc") && !s.contains("ghp_") && !s.contains("AKIA"), "{s}");
        assert!(s.starts_with("API_KEY=[REDACTED]"), "{s}");
        // JSON-escaped form, as stored in event data
        let j = serde_json::json!({"text": "password = \"hunter2hunter2\""}).to_string();
        assert!(!redact(&j).contains("hunter2"), "{}", redact(&j));
        let k = redact("x\n-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----\ny");
        assert_eq!(k, "x\n[REDACTED PRIVATE KEY]\ny");
        assert_eq!(redact("let token_count = 5;"), "let token_count = 5;");
    }

    #[test]
    fn snapshots_keep_first_version() {
        let db = std::env::temp_dir().join(format!("agent-store-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let s = Store::open(&db).unwrap();
        let id = s.new_session(Path::new("C:/p"), "task").unwrap();
        s.snapshot(id, Path::new("C:/p/a.rs"), Some("v1")).unwrap();
        s.snapshot(id, Path::new("C:/p/a.rs"), Some("v2")).unwrap();
        s.snapshot(id, Path::new("C:/p/new.rs"), None).unwrap();
        let snaps = s.snapshots(id).unwrap();
        assert_eq!(snaps, vec![(PathBuf::from("C:/p/a.rs"), Some("v1".into())), (PathBuf::from("C:/p/new.rs"), None)]);
        // a later session that changed nothing (a question, /ask, /review) is skipped
        s.new_session(Path::new("C:/p"), "/review").unwrap();
        assert_eq!(s.last_changing_session(Path::new("C:/p")).unwrap().unwrap(), (id, "task".to_string()));
        assert!(s.last_changing_session(Path::new("C:/other")).unwrap().is_none());
        s.log(id, &Event::Done { summary: "ok".into() }).unwrap();
    }
}
