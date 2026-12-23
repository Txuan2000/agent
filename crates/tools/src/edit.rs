use crate::{Ctx, Edited, ToolOutput, truncate};
use anyhow::{Context, Result, anyhow, bail};
use similar::TextDiff;
use std::fmt::Write as _;

/// Search/replace edit. Exact unique match first; then a whitespace-insensitive line match;
/// otherwise fail and show the closest region so the model can retry with correct text.
pub fn edit(ctx: &Ctx, path: &str, search: &str, replace: &str) -> Result<ToolOutput> {
    let p = ctx.resolve(path)?;
    if search.is_empty() {
        if p.exists() {
            bail!("{path} already exists; to change it, give `search` text copied from the file");
        }
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&p, replace).with_context(|| format!("cannot write {path}"))?;
        let diff = unified("", replace, path);
        return Ok(ToolOutput {
            text: format!("created {path} ({} lines)", replace.lines().count()),
            is_error: false,
            edited: vec![Edited { path: p, before: None, diff }],
        });
    }
    let before = std::fs::read_to_string(&p).with_context(|| format!("cannot read {path}"))?;
    // the model writes \n; keep the file's own line endings
    let (search, replace) = if before.contains("\r\n") { (crlf(search), crlf(replace)) } else { (search.to_string(), replace.to_string()) };
    let after = match before.matches(&search).count() {
        1 => {
            // Small models corrupt code by treating a line fragment as the whole line and rewriting it:
            // "const X" -> "const X: T = 1;" leaves "const X: T = 1;: T = 2;". Partial-line edits are fine otherwise.
            let at = before.find(&search).unwrap_or(0);
            let end = at + search.len();
            let rest = before[end..].split('\n').next().unwrap_or("").trim();
            if !search.contains('\n') && !rest.is_empty() && replace.starts_with(&search) && replace.len() > search.len() {
                let n = before[..at].matches('\n').count();
                let line = before.lines().nth(n).unwrap_or_default();
                bail!("`search` matches only part of line {}, which continues after it:\n{line}\nUse the complete line as `search`.", n + 1);
            }
            before.replacen(&search, &replace, 1)
        }
        0 => fuzzy_replace(&before, &search, &replace).map_err(|hint| anyhow!("`search` text not found in {path}. {hint}"))?,
        n => bail!("`search` text matches {n} places in {path}; include more surrounding lines so it is unique"),
    };
    std::fs::write(&p, &after).with_context(|| format!("cannot write {path}"))?;
    let diff = unified(&before, &after, path);
    Ok(ToolOutput { text: format!("edited {path}\n{}", truncate(&diff, 1500)), is_error: false, edited: vec![Edited { path: p, before: Some(before), diff }] })
}

fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Unified diff with 2 lines of context, `path` in both headers.
pub fn unified(a: &str, b: &str, path: &str) -> String {
    TextDiff::from_lines(a, b).unified_diff().context_radius(2).header(path, path).to_string()
}

/// A whitespace-insensitive match means the model's indentation was off; when `replace` is
/// indented like `search`, move it to the file's indentation instead of writing it verbatim
/// (trial: search " /// The default..." matched "/// The default..." and wrote the stray space).
fn reindent(search: &str, replace: &str, matched: &[&str]) -> String {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let s_lines: Vec<&str> = search.trim_matches(['\r', '\n']).lines().collect();
    let Some(k) = s_lines.iter().position(|l| !l.trim().is_empty()) else { return replace.to_string() };
    let (s_ind, f_line) = (&s_lines[k][..indent(s_lines[k])], matched.get(k).copied().unwrap_or(""));
    let f_ind = &f_line[..indent(f_line)];
    let r_first = replace.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    if s_ind == f_ind || &r_first[..indent(r_first)] != s_ind {
        return replace.to_string(); // indentation already right, or replace was written for the file
    }
    let mut out: Vec<String> = replace
        .lines()
        .map(|l| match l.strip_prefix(s_ind) {
            Some(rest) if !l.trim().is_empty() => format!("{f_ind}{rest}"),
            _ => l.to_string(),
        })
        .collect();
    if replace.ends_with('\n') {
        out.push(String::new());
    }
    out.join("\n")
}

fn fuzzy_replace(before: &str, search: &str, replace: &str) -> Result<String, String> {
    let lines: Vec<&str> = before.split_inclusive('\n').collect();
    let want: Vec<&str> = search.trim_matches(['\r', '\n']).lines().map(str::trim).collect();
    let k = want.len();
    if k == 0 || want.iter().all(|l| l.is_empty()) {
        return Err("`search` is blank".into());
    }
    if k > lines.len() {
        return Err("`search` is longer than the file; re-read the file".into());
    }
    let hits: Vec<usize> = (0..=lines.len() - k).filter(|&i| lines[i..i + k].iter().map(|l| l.trim()).eq(want.iter().copied())).collect();
    match hits[..] {
        [i] => {
            let replace = reindent(search, replace, &lines[i..i + k]);
            let replace = replace.as_str();
            let mut out: String = lines[..i].concat();
            out.push_str(replace);
            let eol = if before.contains("\r\n") { "\r\n" } else { "\n" };
            if lines[i + k - 1].ends_with('\n') && !replace.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(&lines[i + k..].concat());
            Ok(out)
        }
        [] => {
            let (i, ratio) = (0..=lines.len() - k)
                .map(|i| (i, TextDiff::from_lines(lines[i..i + k].concat().as_str(), search).ratio()))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap_or((0, 0.0));
            if ratio < 0.5 {
                return Err("Nothing similar found; re-read the file and copy the text exactly.".into());
            }
            let mut s = format!("Closest region is lines {}-{} ({:.0}% similar):\n", i + 1, i + k, ratio * 100.0);
            for (j, l) in lines[i..i + k].iter().enumerate() {
                let _ = writeln!(s, "{:>5}| {}", i + j + 1, l.trim_end());
            }
            Err(s)
        }
        _ => Err(format!("ignoring whitespace it matches {} places; include more surrounding lines", hits.len())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    #[test]
    fn exact_ambiguous_create() {
        let d = tmp();
        let c = ctx(&d);
        let f = d.join("a.rs");
        std::fs::write(&f, "fn a() {}\nfn b() {}\nfn b() {}\n").unwrap();

        let o = edit(&c, "a.rs", "fn a() {}", "fn a() { 1 }").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "fn a() { 1 }\nfn b() {}\nfn b() {}\n");
        assert_eq!(o.edited[0].before.clone().unwrap(), "fn a() {}\nfn b() {}\nfn b() {}\n");

        let e = edit(&c, "a.rs", "fn b() {}", "x").unwrap_err().to_string();
        assert!(e.contains("matches 2 places"), "{e}");

        // fragment extended into a "whole line" -> rejected, file untouched
        let e = edit(&c, "a.rs", "fn a()", "fn a() -> i32 { 1 }").unwrap_err().to_string();
        assert!(e.contains("part of line 1, which continues after it:\nfn a() { 1 }"), "{e}");
        assert!(std::fs::read_to_string(&f).unwrap().starts_with("fn a() { 1 }\n"), "file untouched");
        // ordinary token edit inside a line, without indentation -> allowed
        edit(&c, "a.rs", "a() { 1 }", "a() { 2 }").unwrap();
        assert!(std::fs::read_to_string(&f).unwrap().starts_with("fn a() { 2 }\n"));

        let o = edit(&c, "new/x.rs", "", "hello\n").unwrap();
        assert_eq!(std::fs::read_to_string(d.join("new/x.rs")).unwrap(), "hello\n");
        assert!(o.edited[0].before.clone().is_none());
        assert!(edit(&c, "new/x.rs", "", "again").is_err());
        assert!(edit(&c, ".env", "", "K=V").is_err());
    }

    #[test]
    fn whitespace_insensitive_and_hint() {
        let d = tmp();
        let c = ctx(&d);
        let f = d.join("a.py");
        std::fs::write(&f, "def f():\n    x = 1\n    return x\n\ndef g():\n    pass\n").unwrap();

        // model lost the indentation
        edit(&c, "a.py", "x = 1\nreturn x", "    x = 2\n    return x").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "def f():\n    x = 2\n    return x\n\ndef g():\n    pass\n");

        let e = edit(&c, "a.py", "def g():\n    pass_", "x").unwrap_err().to_string();
        assert!(e.contains("Closest region is lines 5-6"), "{e}");

        // trial: a stray leading space in search and replace must not reach the file
        let r = d.join("l.rs");
        std::fs::write(&r, "///\n/// The default is `--`.\n#[derive(Clone)]\n").unwrap();
        edit(&c, "l.rs", " /// The default is `--`.", " /// The default is `==`.").unwrap();
        assert_eq!(std::fs::read_to_string(&r).unwrap(), "///\n/// The default is `==`.\n#[derive(Clone)]\n");
        // model dropped the indentation in both: replace moves to the file's indentation
        edit(&c, "a.py", "x = 2\nreturn x", "x = 3\nreturn x").unwrap();
        assert!(std::fs::read_to_string(&f).unwrap().starts_with("def f():\n    x = 3\n    return x\n"));
    }

    #[test]
    fn keeps_crlf() {
        let d = tmp();
        let c = ctx(&d);
        let f = d.join("w.txt");
        std::fs::write(&f, "a\r\nb\r\nc\r\n").unwrap();
        edit(&c, "w.txt", "a\nb", "a\nB").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "a\r\nB\r\nc\r\n");
    }
}
