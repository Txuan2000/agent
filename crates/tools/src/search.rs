use crate::{Ctx, ToolCall};
use std::path::{Path, PathBuf};
use anyhow::{Context, Result};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::{WalkBuilder, overrides::OverrideBuilder};

const MAX_LINES: usize = 50;
const MAX_LINE_CHARS: usize = 200;

pub fn search(ctx: &Ctx, pattern: &str, glob: Option<&str>, files_only: bool) -> Result<String> {
    let matcher = RegexMatcherBuilder::new().case_smart(true).build(pattern).with_context(|| format!("invalid regex {pattern:?}"))?;
    // eval: 15% of searches came with glob "true", which matches no file and made every search empty
    let glob = glob.filter(|g| !matches!(g.trim(), "" | "true" | "false" | "null" | "*" | "**"));
    let paths = files(ctx, glob)?;
    if let (Some(g), true) = (glob, paths.is_empty()) {
        return Ok(format!("glob {g:?} matches no project file; omit glob or use one like \"*.rs\" or \"src/**\""));
    }
    let mut searcher = SearcherBuilder::new().line_number(true).binary_detection(BinaryDetection::quit(0)).build();
    let (mut out, mut total, mut nfiles) = (Vec::new(), 0usize, 0usize);
    for (path, shown) in paths {
        let mut hit = false;
        // unreadable files are skipped, like ripgrep does
        let _ = searcher.search_path(
            &matcher,
            &path,
            UTF8(|line_no, line| {
                hit = true;
                total += 1;
                if !files_only && out.len() < MAX_LINES {
                    let line: String = line.trim_end().chars().take(MAX_LINE_CHARS).collect();
                    out.push(format!("{shown}:{line_no}: {line}"));
                }
                Ok(!files_only) // files_only: stop at the first match
            }),
        );
        if hit {
            nfiles += 1;
            if files_only && out.len() < MAX_LINES {
                out.push(shown);
            }
        }
    }
    if out.is_empty() {
        return Ok(format!("no matches for {pattern:?}"));
    }
    let shown = out.len();
    let mut s = out.join("\n");
    let (n, unit) = if files_only { (nfiles, "files") } else { (total, "matches") };
    if n > shown {
        s.push_str(&format!("\n[{n} {unit}, showing {shown}; narrow the pattern or use glob]"));
    }
    Ok(s)
}

/// Project files under `glob`, minus .gitignore'd and denied ones, as (path, display path).
fn files(ctx: &Ctx, glob: Option<&str>) -> Result<Vec<(PathBuf, String)>> {
    let mut walk = WalkBuilder::new(&ctx.root);
    walk.require_git(false); // honour .gitignore in non-git projects too
    if let Some(g) = glob {
        let mut ob = OverrideBuilder::new(&ctx.root);
        ob.add(g).with_context(|| format!("invalid glob {g:?}"))?;
        walk.overrides(ob.build()?);
    }
    Ok(walk
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter(|e| !ctx.is_denied(e.path().strip_prefix(&ctx.root).unwrap_or(e.path())))
        .map(|e| (e.path().to_path_buf(), ctx.rel(e.path())))
        .collect())
}

/// A model that types `rg PATTERN [PATH]` or `grep -rn PATTERN` into `run` gets the read-only
/// search tool instead of an approval prompt. Anything with side effects (`;`, `&&` after the
/// command, redirection, substitution) stays a `run` call.
pub fn search_alias(command: &str, root: &Path) -> Option<ToolCall> {
    let words = shell_words(command)?;
    let mut w: &[String] = &words;
    if w.len() > 3 && w[0] == "cd" && w[2] == "&&" {
        w = &w[3..]; // models often prefix a made-up `cd /testbed &&`
    }
    // a pipe into head/tail only trims output, which search already caps
    if let Some(i) = w.iter().position(|t| t == "|") {
        if !matches!(w.get(i + 1).map(String::as_str), Some("head" | "tail")) || w[i + 2..].iter().any(|t| t == "|") {
            return None;
        }
        w = &w[..i];
    }
    let (cmd, args) = w.split_first()?;
    if cmd != "rg" && cmd != "grep" {
        return None;
    }
    let (mut pattern, mut glob, mut files_only, mut paths) = (None, None, false, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "2>&1" | "2>/dev/null" => {}
            "-e" | "--regexp" => pattern = it.next().cloned(),
            "-g" | "--glob" | "--include" => glob = it.next().cloned(),
            "-t" | "--type" | "-A" | "-B" | "-C" | "-m" | "--max-count" => {
                it.next();
            }
            "-l" | "--files-with-matches" => files_only = true,
            s if s.starts_with("--include=") => glob = Some(s["--include=".len()..].to_string()),
            s if s.starts_with('-') => {
                if s.len() > 1 && !s.starts_with("--") && s.contains('l') && cmd == "grep" {
                    files_only = true; // grep -rl
                }
            }
            s if s.contains(['>', '<', '`', ';', '&']) || s.contains("$(") => return None,
            _ if pattern.is_none() => pattern = Some(a.clone()),
            _ => paths.push(a.clone()),
        }
    }
    let pattern = pattern?;
    if glob.is_none() && paths.len() == 1 && paths[0] != "." {
        let p = paths[0].trim_end_matches('/');
        glob = Some(if root.join(p).is_dir() { format!("{p}/**") } else { p.to_string() });
    } else if paths.len() > 1 {
        return None;
    }
    Some(ToolCall::Search { pattern, glob, files_only })
}

/// Split like bash for the simple cases (quotes, backslash escapes); None for unbalanced quotes.
fn shell_words(s: &str) -> Option<Vec<String>> {
    let (mut out, mut cur, mut quote, mut any) = (Vec::new(), String::new(), None, false);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => (quote, any) = (Some(c), true),
            (Some(q), c) if c == q => quote = None,
            (Some('"') | None, '\\') => cur.push(chars.next()?),
            (None, c) if c.is_whitespace() => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (_, c) => {
                cur.push(c);
                any = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if any {
        out.push(cur);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    #[test]
    fn finds_lines_respects_gitignore_glob_and_deny() {
        let d = tmp();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::create_dir_all(d.join("target")).unwrap();
        std::fs::write(d.join("src/a.rs"), "fn add() {}\nfn sub() {}\n").unwrap();
        std::fs::write(d.join("src/b.ts"), "function add() {}\n").unwrap();
        std::fs::write(d.join("target/gen.rs"), "fn add() {}\n").unwrap();
        std::fs::write(d.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(d.join("secret.pem"), "add\n").unwrap();
        let c = ctx(&d);

        let out = search(&c, "fn add", None, false).unwrap();
        assert_eq!(out, "src/a.rs:1: fn add() {}");

        let out = search(&c, "add", Some("*.ts"), false).unwrap();
        assert_eq!(out, "src/b.ts:1: function add() {}");

        let out = search(&c, "ADD", None, true).unwrap(); // smart case: upper case means exact case
        assert!(out.starts_with("no matches"));

        let mut files: Vec<_> = search(&c, "add", None, true).unwrap().lines().map(String::from).collect();
        files.sort();
        assert_eq!(files, ["src/a.rs", "src/b.ts"]);

        assert!(search(&c, "(", None, false).is_err());
        assert_eq!(search(&c, "fn add", Some("true"), false).unwrap(), "src/a.rs:1: fn add() {}");
        assert!(search(&c, "add", Some("*.go"), false).unwrap().starts_with("glob \"*.go\" matches no project file"));
    }

    #[test]
    fn search_commands_typed_into_run_become_search() {
        let d = tmp();
        std::fs::create_dir_all(d.join("crates/core")).unwrap();
        let s = |p: &str, g: Option<&str>, f: bool| Some(ToolCall::Search { pattern: p.into(), glob: g.map(String::from), files_only: f });
        assert_eq!(search_alias(r#"rg "No files matching" 2>&1 | head -5"#, &d), s("No files matching", None, false));
        assert_eq!(search_alias(r#"cd /testbed && rg 'a b' crates/core"#, &d), s("a b", Some("crates/core/**"), false));
        assert_eq!(search_alias(r#"grep -rln "fn \"x\"" --include=*.rs ."#, &d), s("fn \"x\"", Some("*.rs"), true));
        assert_eq!(search_alias("rg -t rust -e foo src/a.rs", &d), s("foo", Some("src/a.rs"), false));
        for cmd in ["rg foo > out.txt", "rg foo; rm -rf x", "rg foo | xargs rm", "cargo test", "rg 'unbalanced", "rg $(cat x)", "rg foo a b"] {
            assert_eq!(search_alias(cmd, &d), None, "{cmd}");
        }
    }

}
