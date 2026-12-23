//! Task-specific file ranking without an embedding model: the local model turns the request
//! (often Vietnamese) into English code keywords, then an in-memory SQLite FTS5 index of the
//! project ranks files with BM25 (paths weigh more than contents).

use agent_tools::Ctx;
use anyhow::Result;
use ignore::WalkBuilder;
use rusqlite::{Connection, params};

const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_FILES: usize = 20_000;

/// Index every text file the agent may read (respects .gitignore and the secret deny list).
pub fn index(ctx: &Ctx) -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("create virtual table docs using fts5(path, body, tokenize = 'unicode61');")?;
    let tx = conn.unchecked_transaction()?;
    {
        let mut ins = tx.prepare("insert into docs(path, body) values (?1, ?2)")?;
        let mut walk = WalkBuilder::new(&ctx.root);
        walk.require_git(false);
        for e in walk.build().filter_map(Result::ok).take(MAX_FILES * 4) {
            let p = e.path();
            let rel = p.strip_prefix(&ctx.root).unwrap_or(p);
            if !e.file_type().is_some_and(|t| t.is_file()) || ctx.is_denied(rel) || e.metadata().map_or(true, |m| m.len() > MAX_FILE_BYTES) {
                continue;
            }
            let Ok(body) = std::fs::read_to_string(p) else { continue }; // binary or not UTF-8
            // paths go in as words so "line_buffer.rs" matches "line buffer"
            let path = ctx.rel(p);
            ins.execute(params![path.replace(['/', '_', '.', '-'], " ") + " " + &path, body])?;
        }
    }
    tx.commit()?;
    Ok(conn)
}

/// Split identifiers into lowercase words: "addCustomIgnoreFilename" / "add_custom" -> words.
pub fn words(keywords: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for k in keywords {
        let mut cur = String::new();
        let mut prev_lower = false;
        for c in k.chars() {
            if c.is_ascii_alphanumeric() {
                if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
                cur.push(c.to_ascii_lowercase());
            } else {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                prev_lower = false;
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out.retain(|w| w.len() >= 3 && !STOP.contains(&w.as_str()));
    out.sort();
    out.dedup();
    out
}

const STOP: &[&str] = &["the", "and", "for", "with", "from", "that", "this", "file", "files", "code", "function", "value", "default", "change"];

/// Best files for the words, with the lines that match most of them.
pub fn rank(conn: &Connection, ctx: &Ctx, words: &[String], limit: usize) -> Result<Vec<(String, Vec<String>)>> {
    if words.is_empty() {
        return Ok(vec![]);
    }
    let phrase = |joiner: &str| words.iter().map(|w| format!("\"{w}\"")).collect::<Vec<_>>().join(joiner);
    let mut candidates = Vec::new();
    for query in [phrase(" AND "), phrase(" OR ")] {
        let mut st = conn.prepare("select path, body from docs where docs match ?1 order by bm25(docs, 8.0, 1.0) limit ?2")?;
        let rows = st.query_map(params![query, (limit * 6).max(limit) as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            candidates.push(row?);
        }
        if candidates.len() >= limit * 6 {
            break;
        }
    }
    let mut scored = Vec::new();
    for (path_words, body) in candidates {
        let path = path_words.rsplit(' ').next().unwrap_or(&path_words).to_string();
        if scored.iter().any(|(p, _, _): &(String, usize, Vec<String>)| p == &path) {
            continue;
        }
        let path_lower = path.to_lowercase().replace(['_', '.', '-', '/'], " ");
        let path_hits = words.iter().filter(|w| path_lower.contains(w.as_str())).count();
        let mut lines: Vec<(usize, usize, &str)> = body
            .lines()
            .enumerate()
            .map(|(i, l)| (words.iter().filter(|w| l.to_lowercase().contains(w.as_str())).count(), i, l))
            .filter(|(n, _, _)| *n > 0)
            .collect();
        lines.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let best = lines.iter().take(1).map(|(_, i, l)| format!("{}: {}", i + 1, l.trim().chars().take(120).collect::<String>())).collect();
        let body_hits = lines.first().map_or(0, |line| line.0);
        scored.push((path, path_hits * 3 + body_hits, best));
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let _ = ctx;
    Ok(scored.into_iter().take(limit).map(|(path, _, lines)| (path, lines)).collect())
}

/// Text appended to the conversation for the model.
pub fn render(keywords: &[String], files: &[(String, Vec<String>)]) -> String {
    let mut s = format!("Files most likely related to this request (keyword search for: {}; may be wrong, check before editing):", keywords.join(", "));
    for (p, lines) in files {
        s.push_str(&format!("\n- {p}"));
        for l in lines {
            s.push_str(&format!("\n    {l}"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn splits_identifiers() {
        let w = words(&["addCustomIgnoreFilename".into(), "line_buffer capacity".into(), "the".into(), "HTTPServer2".into()]);
        assert_eq!(w, ["add", "buffer", "capacity", "custom", "filename", "httpserver2", "ignore", "line"]);
    }

    #[test]
    fn ranks_by_content_and_path() {
        let d = std::env::temp_dir().join(format!("agent-retrieve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/line_buffer.rs"), "pub const DEFAULT_BUFFER_CAPACITY: usize = 64 * 1024;\n").unwrap();
        std::fs::write(d.join("src/buffer_helper.rs"), "// buffer support\nfn helper() {}\n").unwrap();
        std::fs::write(d.join("src/main.rs"), "fn main() { println!(\"no files were searched\"); }\n").unwrap();
        std::fs::write(d.join("src/other.rs"), "fn unrelated() {}\n").unwrap();
        std::fs::write(d.join(".env"), "BUFFER=secret\n").unwrap();
        let ctx = Ctx::new(&d, PathBuf::from("bash"), Duration::from_secs(1), 1000).unwrap();
        let conn = index(&ctx).unwrap();

        let r = rank(&conn, &ctx, &words(&["buffer capacity".into()]), 5).unwrap();
        assert_eq!(r[0].0, "src/line_buffer.rs");
        assert!(r[0].1[0].starts_with("1: pub const DEFAULT_BUFFER_CAPACITY"), "{:?}", r[0].1);
        assert!(r.iter().all(|(p, _)| p != ".env"), "secrets are never indexed");

        let r = rank(&conn, &ctx, &words(&["searched".into()]), 5).unwrap();
        assert_eq!(r[0].0, "src/main.rs");
        assert!(render(&["searched".into()], &r).contains("- src/main.rs\n    1: fn main()"));
    }
}
