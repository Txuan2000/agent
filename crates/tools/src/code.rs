//! Code mode: one `code` tool call carries a block of reads and edits, so a small model spends one
//! turn (one prompt re-read) instead of one per call. The block is parsed, never executed: only
//! `repo.read/search` and `edit.*` calls count, and each runs through the normal tools (same path
//! checks, secret blocking and undo data). The first failing call stops the block.

use crate::{Ctx, Edited, ToolOutput, edit, search};
use anyhow::{Result, bail};
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Arg {
    Str(String),
    Int(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Call {
    pub module: String,
    pub name: String,
    pub args: Vec<Arg>,
    pub line: usize,
}

/// Most calls one block may make: more is a sign of a confused model, and output must stay small.
const MAX_CALLS: usize = 12;

pub fn run(ctx: &Ctx, script: &str) -> ToolOutput {
    let calls = match parse_calls(strip_fence(script)) {
        Ok(c) if c.is_empty() => return ToolOutput::err("no repo.* or edit.* calls found in the script"),
        Ok(c) => c,
        Err(e) => return ToolOutput::err(format!("cannot parse the script: {e:#}")),
    };
    if calls.len() > MAX_CALLS {
        return ToolOutput::err(format!("{} calls in one block; use at most {MAX_CALLS}", calls.len()));
    }
    let mut text = String::new();
    let mut edited: Vec<Edited> = Vec::new();
    for (i, c) in calls.iter().enumerate() {
        let _ = writeln!(text, "[{}] {}.{} (line {}):", i + 1, c.module, c.name, c.line);
        match one(ctx, c) {
            Ok(out) if !out.is_error => {
                text.push_str(out.text.trim_end());
                text.push('\n');
                edited.extend(out.edited);
            }
            Ok(out) => return stopped(text, &out.text, i, calls.len(), edited),
            Err(e) => return stopped(text, &format!("{e:#}"), i, calls.len(), edited),
        }
    }
    ToolOutput { text, is_error: false, edited }
}

fn stopped(mut text: String, err: &str, i: usize, n: usize, edited: Vec<Edited>) -> ToolOutput {
    let _ = writeln!(text, "ERROR: {}", err.trim_end());
    if i + 1 < n {
        let _ = writeln!(text, "Calls {}..{n} did not run. Calls before {} were applied; fix the failed call and send only the remaining ones.", i + 2, i + 1);
    }
    ToolOutput { text, is_error: true, edited }
}

fn one(ctx: &Ctx, c: &Call) -> Result<ToolOutput> {
    let s = |n: usize, what: &str| -> Result<String> {
        match c.args.get(n) {
            Some(Arg::Str(v)) => Ok(v.clone()),
            Some(Arg::Int(v)) => Ok(v.to_string()),
            None => bail!("{}.{} needs `{what}` (argument {})", c.module, c.name, n + 1),
        }
    };
    let int = |n: usize| match c.args.get(n) {
        Some(Arg::Int(v)) => usize::try_from(*v).ok(),
        Some(Arg::Str(v)) => v.trim().parse().ok(),
        None => None,
    };
    match (c.module.as_str(), c.name.as_str()) {
        ("repo", "read") => Ok(ToolOutput::ok(crate::read_file(ctx, &s(0, "path")?, int(1), int(2))?)),
        ("repo", "search") => {
            let glob = c.args.get(1).and_then(|a| if let Arg::Str(g) = a { Some(g.clone()) } else { None });
            Ok(ToolOutput::ok(search::search(ctx, &s(0, "pattern")?, glob.as_deref(), false)?))
        }
        ("edit", "replace") => edit::edit(ctx, &s(0, "path")?, &s(1, "old_text")?, &s(2, "new_text")?),
        ("edit", "delete") => edit::edit(ctx, &s(0, "path")?, &s(1, "old_text")?, ""),
        ("edit", "create") => edit::edit(ctx, &s(0, "path")?, "", &s(1, "text")?),
        ("edit", "insert_after") => {
            let (anchor, text) = (s(1, "anchor")?, s(2, "text")?);
            edit::edit(ctx, &s(0, "path")?, &anchor, &format!("{}\n{}", anchor.trim_end_matches('\n'), text.trim_end_matches('\n')))
        }
        ("edit", "insert_before") => {
            let (anchor, text) = (s(1, "anchor")?, s(2, "text")?);
            edit::edit(ctx, &s(0, "path")?, &anchor, &format!("{}\n{}", text.trim_end_matches('\n'), anchor))
        }
        (m, n) => {
            bail!("unknown call {m}.{n}; use repo.read(path, start, end), repo.search(pattern, glob), edit.replace/insert_after/insert_before/create/delete")
        }
    }
}

/// The body of a ```fenced block if the script has one (models often wrap it).
fn strip_fence(script: &str) -> &str {
    let Some(start) = script.find("```") else { return script };
    let body = script[start..].find('\n').map_or("", |n| &script[start + n + 1..]);
    body.rfind("```").map_or(body, |end| &body[..end])
}

/// Every `repo.x(...)` / `edit.x(...)` call; everything else (comments, `import`, `fn main():`) is ignored.
pub(crate) fn parse_calls(src: &str) -> Result<Vec<Call>> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut calls = Vec::new();
    while i < b.len() {
        match b[i] {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' | b'\'' => i = parse_string(src, i)?.1,
            b'r' if matches!(b.get(i + 1), Some(b'"' | b'#')) && !ident_before(b, i) => i = parse_string(src, i)?.1,
            _ if !ident_before(b, i) && (src[i..].starts_with("repo.") || src[i..].starts_with("edit.")) => {
                let module = &src[i..i + 4];
                let mut j = i + 5;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                let name = &src[i + 5..j];
                let mut k = j;
                while k < b.len() && b[k] == b' ' {
                    k += 1;
                }
                if name.is_empty() || b.get(k) != Some(&b'(') {
                    i = j.max(i + 1);
                    continue;
                }
                let line = src[..i].matches('\n').count() + 1;
                let (args, next) = parse_args(src, k + 1).map_err(|e| anyhow::anyhow!("line {line}: {module}.{name}: {e}"))?;
                calls.push(Call { module: module.into(), name: name.into(), args, line });
                i = next;
            }
            _ => i += 1,
        }
    }
    Ok(calls)
}

fn ident_before(b: &[u8], i: usize) -> bool {
    i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'.')
}

fn parse_args(src: &str, mut i: usize) -> Result<(Vec<Arg>, usize)> {
    let b = src.as_bytes();
    let mut args = Vec::new();
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        // `path='a.rs'`: keyword names are dropped and values taken in order (models write them
        // in the documented order).
        let mut j = i;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
            j += 1;
        }
        if j > i && !b[i].is_ascii_digit() {
            let mut k = j;
            while k < b.len() && b[k] == b' ' {
                k += 1;
            }
            if b.get(k) == Some(&b'=') && b.get(k + 1) != Some(&b'=') {
                i = k + 1;
                while i < b.len() && b[i] == b' ' {
                    i += 1;
                }
            }
        }
        let Some(&c) = b.get(i) else { bail!("missing `)`") };
        match c {
            b')' => return Ok((args, i + 1)),
            b'"' | b'\'' | b'r' | b'f' => {
                let start = if c == b'f' && matches!(b.get(i + 1), Some(b'"' | b'\'')) { i + 1 } else { i };
                if b[start] == b'r' && !matches!(b.get(start + 1), Some(b'"' | b'#')) {
                    bail!("arguments must be strings or integers");
                }
                let (s, next) = parse_string(src, start)?;
                args.push(Arg::Str(s));
                i = next;
            }
            c if c == b'-' || c.is_ascii_digit() => {
                let start = i;
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                args.push(Arg::Int(src[start..i].parse()?));
            }
            _ => bail!("arguments must be strings or integers, found `{}`", src[i..].chars().take(20).collect::<String>()),
        }
    }
}

/// `r"""..."""`, `"""..."""`, `r#"..."#`, `r"..."` (may contain quotes), `"..."`, `'...'`.
/// Raw and triple-quoted strings drop one newline right after the opening quotes.
fn parse_string(src: &str, i: usize) -> Result<(String, usize)> {
    let raw = src.as_bytes()[i] == b'r';
    let q = if raw { i + 1 } else { i };
    let rest = &src[q..];
    let drop_nl = |s: &str| s.strip_prefix("\r\n").or_else(|| s.strip_prefix('\n')).unwrap_or(s).to_string();
    for delim in ["\"\"\"", "'''"] {
        if let Some(body) = rest.strip_prefix(delim) {
            let Some(end) = body.find(delim) else { bail!("unterminated {delim} string") };
            return Ok((drop_nl(&body[..end]), q + delim.len() * 2 + end));
        }
    }
    if raw && rest.starts_with('#') {
        let hashes = rest.bytes().take_while(|&b| b == b'#').count();
        let Some(body) = rest[hashes..].strip_prefix('"') else { bail!("bad raw string") };
        let close = format!("\"{}", "#".repeat(hashes));
        let Some(end) = body.find(&close) else { bail!("unterminated raw string") };
        return Ok((drop_nl(&body[..end]), q + hashes + 1 + end + close.len()));
    }
    if raw {
        // r"...": the code may contain quotes; the string ends at a quote followed by `,` and
        // another argument, or by `)` and the end of the line.
        let body = &rest[1..];
        for (n, _) in body.match_indices('"') {
            let after = body[n + 1..].trim_start_matches([' ', '\t']);
            let next_arg = after
                .strip_prefix(',')
                .map(str::trim_start)
                .is_some_and(|a| a.starts_with(['"', '\'', 'r', '-']) || a.starts_with(|c: char| c.is_ascii_digit()));
            let end_call = after.strip_prefix(')').is_some_and(|a| {
                let a = a.trim_start_matches([' ', '\t']);
                a.is_empty() || a.starts_with('\n') || a.starts_with("\r\n") || a.starts_with('#')
            });
            if next_arg || end_call {
                return Ok((drop_nl(&body[..n]), q + 1 + n + 1));
            }
        }
        bail!("unterminated r\"...\" string; use r\"\"\"...\"\"\"");
    }
    let quote = rest.chars().next().unwrap_or('"');
    let mut out = String::new();
    let mut chars = rest[1..].char_indices();
    while let Some((n, c)) = chars.next() {
        if c == quote {
            return Ok((out, q + 1 + n + 1));
        }
        if c == '\\' {
            match chars.next().map(|(_, e)| e) {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(o) => out.push(o),
                None => bail!("unterminated string"),
            }
        } else {
            out.push(c);
        }
    }
    bail!("unterminated string")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strings_and_ignores_the_rest() {
        let src = "import edit\n# edit.replace(\"no\")\nedit.replace(\"p\", r\"\"\"\nold \"q\"\n\"\"\", 'new\\n')\nrepo.read(\"p\", 3, 9)\nx = \"edit.create(1)\"\nedit.create(\"a.rs\", r\"//! \"Go\" to.\n\")\nedit.replace(\"b\", r#\"let s = \"x\";\"#, r#\"y\"#)\n";
        let c = parse_calls(src).unwrap();
        assert_eq!(c.len(), 4, "{c:?}");
        assert_eq!(c[0].args, vec![Arg::Str("p".into()), Arg::Str("old \"q\"\n".into()), Arg::Str("new\n".into())]);
        assert_eq!(c[1].args[2], Arg::Int(9));
        assert_eq!(c[2].args[1], Arg::Str("//! \"Go\" to.\n".into()));
        assert_eq!(c[3].args[1], Arg::Str("let s = \"x\";".into()));
        let kw = parse_calls("edit.replace(path='a.rs', search='x', replace = \"y\")").unwrap();
        assert_eq!(kw[0].args, vec![Arg::Str("a.rs".into()), Arg::Str("x".into()), Arg::Str("y".into())]);
        assert_eq!(strip_fence("```dng\nrepo.read(\"a\")\n```"), "repo.read(\"a\")\n");
    }

    #[test]
    fn runs_reads_and_edits_through_the_tools_and_stops_at_the_first_error() {
        let dir = crate::testutil::tmp();
        std::fs::write(dir.join("a.rs"), "fn a() {\n    1\n}\n").unwrap();
        let ctx = crate::testutil::ctx(&dir);
        let ok = run(
            &ctx,
            "repo.read(\"a.rs\")\nedit.replace(\"a.rs\", \"    1\", \"    2\")\nedit.insert_after(\"a.rs\", \"}\", \"fn b() {}\")\nedit.create(\"b.rs\", \"x\")",
        );
        assert!(!ok.is_error, "{}", ok.text);
        assert_eq!(ok.edited.len(), 3);
        assert_eq!(std::fs::read_to_string(dir.join("a.rs")).unwrap(), "fn a() {\n    2\n}\nfn b() {}\n");
        let bad = run(&ctx, "edit.replace(\"a.rs\", \"    2\", \"    3\")\nedit.replace(\"a.rs\", \"nope\", \"x\")\nedit.create(\"c.rs\", \"y\")");
        assert!(bad.is_error && bad.text.contains("Calls 3..3 did not run"), "{}", bad.text);
        assert_eq!(bad.edited.len(), 1, "the applied edit is still reported for undo");
        assert!(!dir.join("c.rs").exists());
        assert!(run(&ctx, "edit.replace(\"../x\", \"a\", \"b\")").is_error, "paths stay inside the project");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn code_tool_is_only_in_the_schema_when_enabled() {
        assert!(!crate::schema().to_string().contains("\"code\""));
        assert!(crate::schema_for(true).to_string().contains("\"code\""));
    }
}
