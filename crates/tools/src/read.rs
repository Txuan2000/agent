use crate::{Ctx, run};
use anyhow::{Result, bail};
use tokio_util::sync::CancellationToken;

pub async fn run(ctx: &Ctx, command: &str, cancel: &CancellationToken) -> Result<crate::ToolOutput> {
    let command = prepare(ctx, command)?;
    run::run(ctx, &command, cancel).await
}

pub fn read_alias(command: &str) -> Option<crate::ToolCall> {
    let words = words(command).ok()?;
    let program = words.first()?.as_str();
    matches!(program, "cat" | "ls" | "rg" | "ripgrep" | "grep" | "head" | "tail" | "wc").then(|| crate::ToolCall::Read { command: command.to_string() })
}

fn prepare(ctx: &Ctx, command: &str) -> Result<String> {
    let words = words(command)?;
    let (program, args) = words.split_first().ok_or_else(|| anyhow::anyhow!("empty read command"))?;
    if !matches!(program.as_str(), "cat" | "ls" | "rg" | "ripgrep" | "grep" | "head" | "tail" | "wc") {
        bail!("read accepts cat, ls, rg, grep, head, tail, or wc; use run for other commands");
    }
    if args.iter().any(|a| {
        matches!(
            a.as_str(),
            "-" | "--pre" | "--pre-glob" | "--config" | "--ignore-file" | "--exclude-from" | "--include-from" | "--files-from" | "--files0-from"
        ) || ["--pre=", "--pre-glob=", "--config=", "--ignore-file=", "--exclude-from=", "--include-from=", "--files-from=", "--files0-from="]
            .iter()
            .any(|prefix| a.starts_with(prefix))
    }) {
        bail!("stdin and options that load commands or files are not allowed in read commands");
    }
    if args.iter().any(|a| {
        matches!(a.as_str(), "-R" | "--dereference-recursive" | "--follow" | "-L" | "--dereference")
            || (a.starts_with('-') && !a.starts_with("--") && a.chars().skip(1).any(|c| matches!(c, 'R' | 'L')))
    }) {
        bail!("following symlinks is not allowed in read commands");
    }

    let mut out = vec![program.clone()];
    if program == "grep" {
        for pattern in [".env", ".env.*", "*.pem", "*.key", "*.p12", "*.pfx", "id_rsa*", "id_ed25519*"] {
            out.push(format!("--exclude={pattern}"));
        }
        out.push("--exclude-dir=.git".into());
    }
    let paths = path_positions(program, args)?;
    for (i, arg) in args.iter().enumerate() {
        if paths.contains(&i) {
            let resolved = ctx.resolve_read(arg)?;
            out.push(resolved.to_string_lossy().into_owned());
        } else {
            out.push(arg.clone());
        }
    }
    if matches!(program.as_str(), "rg" | "ripgrep" | "grep") && paths.is_empty() {
        out.extend(ctx.read_roots().iter().map(|p| p.to_string_lossy().into_owned()));
    }
    if matches!(program.as_str(), "rg" | "ripgrep") {
        for glob in ["!**/.env", "!**/.env.*", "!**/*.pem", "!**/*.key", "!**/*.p12", "!**/*.pfx", "!**/id_rsa*", "!**/id_ed25519*", "!**/.git", "!**/.git/**"]
        {
            out.push("--glob".into());
            out.push(glob.into());
        }
        for suffix in ["example", "sample", "template"] {
            out.push("--glob".into());
            out.push(format!("**/.env.{suffix}"));
        }
        out.extend(["--glob".into(), "!**/.env.local.*".into()]);
    }
    // Rebuild a single shell command from individually quoted arguments; no shell syntax from
    // the model's input reaches bash.
    Ok(out.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "))
}

fn path_positions(program: &str, args: &[String]) -> Result<Vec<usize>> {
    let mut paths = Vec::new();
    let mut positional = Vec::new();
    let mut i = 0;
    let mut end_options = false;
    let mut explicit_pattern = false;
    while i < args.len() {
        let arg = &args[i];
        if !end_options && arg == "--" {
            end_options = true;
            i += 1;
            continue;
        }
        if !end_options && arg.starts_with('-') {
            let (name, inline) = arg.split_once('=').map_or((arg.as_str(), false), |(n, _)| (n, true));
            let takes_value = matches!(
                name,
                "-e" | "--regexp"
                    | "-g"
                    | "--glob"
                    | "-t"
                    | "--type"
                    | "-T"
                    | "--type-not"
                    | "-A"
                    | "-B"
                    | "-C"
                    | "-m"
                    | "--max-count"
                    | "--max-depth"
                    | "--max-filesize"
                    | "--context"
                    | "--after-context"
                    | "--before-context"
                    | "--color"
                    | "--sort"
                    | "--threads"
                    | "--encoding"
                    | "--engine"
                    | "--type-add"
                    | "--type-clear"
                    | "--path-separator"
                    | "--max-columns"
                    | "--field-match-separator"
            );
            if matches!(name, "-e" | "--regexp") {
                explicit_pattern = true;
            }
            if matches!(name, "-f" | "--file" | "--files-from") {
                bail!("pattern files are not supported in read commands; use a literal pattern");
            }
            if takes_value && !inline {
                if i + 1 >= args.len() {
                    bail!("missing value after {arg}");
                }
                i += 2;
                continue;
            }
            if matches!(program, "head" | "tail") && matches!(name, "-n" | "-c") && !inline {
                if i + 1 >= args.len() {
                    bail!("missing value after {arg}");
                }
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(i);
        i += 1;
    }

    if matches!(program, "rg" | "ripgrep" | "grep") {
        // The first positional argument is the pattern; all following arguments are paths.
        let files_mode = args.iter().any(|a| a == "--files");
        let has_pattern = explicit_pattern || positional.first().is_some();
        if files_mode {
            paths.extend(positional);
        } else if explicit_pattern {
            paths.extend(positional);
        } else if has_pattern {
            paths.extend(positional.into_iter().skip(1));
        }
        if !has_pattern && !files_mode {
            bail!("read search needs a pattern; for example: read: rg 'needle' src");
        }
    } else {
        paths.extend(positional);
    }

    if paths.is_empty() && matches!(program, "cat" | "head" | "tail" | "wc") {
        bail!("read command needs a file path (stdin is unavailable)");
    }
    // Don't permit path operands hidden behind an absolute or drive-relative prefix interpreted
    // as an option after `--`; resolve_read enforces project/read_only_dirs boundaries.
    Ok(paths)
}

fn words(s: &str) -> Result<Vec<String>> {
    let (mut out, mut cur, mut quote, mut any) = (Vec::new(), String::new(), None, false);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('"') | None, '\\') => {
                cur.push(chars.next().ok_or_else(|| anyhow::anyhow!("trailing escape"))?);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, c) if matches!(c, ';' | '&' | '|' | '<' | '>' | '`') => bail!("shell operators are not allowed in read; issue one read command at a time"),
            (_, c) => {
                cur.push(c);
                any = true;
            }
        }
    }
    if quote.is_some() {
        bail!("unbalanced quotes in read command");
    }
    if any {
        out.push(cur);
    }
    Ok(out)
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
