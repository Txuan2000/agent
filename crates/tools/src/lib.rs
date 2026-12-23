//! The agent's tools. A tool call is a JSON object the model emits under a grammar
//! generated from [`ToolCall`], so it always parses.

mod code;
mod edit;
mod git;
mod map;
mod read;
mod run;
mod search;

pub fn has_git_repo(ctx: &Ctx) -> bool {
    git::available(ctx)
}

pub use edit::unified;
pub use map::repo_map;
pub use read::read_alias;
pub use search::search_alias;

use anyhow::{Context, Result, bail};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "tool", content = "args", rename_all = "snake_case")]
pub enum ToolCall {
    /// Regex search over project files (ripgrep engine, respects .gitignore).
    Search {
        pattern: String,
        glob: Option<String>,
        #[serde(default)]
        files_only: bool,
    },
    /// Show a file with line numbers, a window of lines at a time.
    ReadFile { path: String, start: Option<usize>, end: Option<usize> },
    /// Replace a unique snippet copied from the file. Empty `search` creates a new file.
    Edit { path: String, search: String, replace: String },
    /// Run a bash command in the project root.
    Run { command: String },
    /// Run a restricted, read-only shell command such as cat, ls, rg, grep, head, or tail.
    Read { command: String },
    /// Code mode: a block of `repo.read/search` and `edit.*` calls run in one turn.
    Code { script: String },
    /// Inspect project working tree without changing it.
    GitStatus {},
    /// Inspect tracked changes without changing them.
    GitDiff { path: Option<String> },
    /// Finish the task.
    Done { summary: String },
}

impl ToolCall {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Search { .. } => "search",
            Self::ReadFile { .. } => "read_file",
            Self::Edit { .. } => "edit",
            Self::Run { .. } => "run",
            Self::Read { .. } => "read",
            Self::Code { .. } => "code",
            Self::GitStatus { .. } => "git_status",
            Self::GitDiff { .. } => "git_diff",
            Self::Done { .. } => "done",
        }
    }
}

/// JSON schema of [`ToolCall`], fed to llama-server as `response_format`. Without code mode the
/// `code` tool is left out, so the grammar and prompt are what they were before it existed.
pub fn schema_for(code_mode: bool) -> Value {
    let mut v = serde_json::to_value(schemars::schema_for!(ToolCall)).expect("schema serializes");
    if !code_mode {
        for key in ["oneOf", "anyOf"] {
            if let Some(list) = v.get_mut(key).and_then(Value::as_array_mut) {
                list.retain(|t| {
                    let tool = &t["properties"]["tool"];
                    tool["const"] != "code" && tool["enum"] != serde_json::json!(["code"])
                });
            }
        }
    }
    v
}

/// The schema without code mode.
pub fn schema() -> Value {
    schema_for(false)
}

/// A file the edit tool changed. `before` is `None` when the file was created.
#[derive(Debug, Clone)]
pub struct Edited {
    pub path: PathBuf,
    pub before: Option<String>,
    pub diff: String,
}

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
    /// Files changed (several for a code-mode block).
    pub edited: Vec<Edited>,
}

impl ToolOutput {
    fn ok(text: String) -> Self {
        Self { text, is_error: false, edited: Vec::new() }
    }
    pub fn err(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: true, edited: Vec::new() }
    }
}

const READ_WINDOW: usize = 200;

/// Files the agent may never read, search or write (secrets, VCS internals).
const DENY: &[&str] = &["**/.env", "**/.env.*", "**/*.pem", "**/*.key", "**/*.p12", "**/*.pfx", "**/id_rsa*", "**/id_ed25519*", "**/.git/**", "**/.git"];
/// Exceptions to the `.env.*` rule: templates without real values.
const ALLOW_ENV_SUFFIX: &[&str] = &[".example", ".sample", ".template"];

#[derive(Debug, Clone)]
pub struct Ctx {
    pub root: PathBuf,
    read_roots: Vec<PathBuf>,
    read_all: bool,
    pub bash: PathBuf,
    pub run_timeout: Duration,
    pub max_output: usize,
    deny: GlobSet,
}

fn canonical(p: &Path) -> std::io::Result<PathBuf> {
    let p = std::fs::canonicalize(p)?;
    let Some(s) = p.to_str() else { return Ok(p) };
    Ok(match (s.strip_prefix(r"\\?\UNC\"), s.strip_prefix(r"\\?\")) {
        (Some(share), _) => PathBuf::from(format!(r"\\{share}")),
        (_, Some(rest)) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    })
}

impl Ctx {
    pub fn new(root: &Path, bash: PathBuf, run_timeout: Duration, max_output: usize) -> Result<Self> {
        Self::new_with_read_roots(root, &[], false, bash, run_timeout, max_output)
    }

    pub fn new_with_read_roots(
        root: &Path,
        extra_read_roots: &[PathBuf],
        read_all: bool,
        bash: PathBuf,
        run_timeout: Duration,
        max_output: usize,
    ) -> Result<Self> {
        let mut b = GlobSetBuilder::new();
        for p in DENY {
            b.add(GlobBuilder::new(p).case_insensitive(true).build()?);
        }
        let root = canonical(root).context("cannot resolve project root")?;
        let mut read_roots = vec![root.clone()];
        for path in extra_read_roots {
            let path = if path.is_absolute() { path.clone() } else { root.join(path) };
            let path = canonical(&path).with_context(|| format!("cannot resolve read_only_dirs entry {}", path.display()))?;
            anyhow::ensure!(path.is_dir(), "read_only_dirs entry {} is not a directory", path.display());
            if !read_roots.contains(&path) {
                read_roots.push(path);
            }
        }
        Ok(Self { root, read_roots, read_all, bash, run_timeout, max_output, deny: b.build()? })
    }

    pub fn is_denied(&self, rel: &Path) -> bool {
        let name = rel.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if name == ".env" || name.starts_with(".env.local.") {
            return true;
        }
        if name.starts_with(".env.") && ALLOW_ENV_SUFFIX.iter().any(|s| name.ends_with(s)) {
            return false;
        }
        self.deny.is_match(rel)
    }

    /// Resolve a model-supplied path; reject anything outside the root or on the deny list.
    pub fn resolve(&self, rel: &str) -> Result<PathBuf> {
        let p = Path::new(rel);
        let joined = if p.is_absolute() { p.to_path_buf() } else { self.root.join(p) };
        let mut out = PathBuf::new();
        for c in joined.components() {
            match c {
                Component::ParentDir => {
                    if !out.pop() {
                        bail!("path {rel} is outside the project");
                    }
                }
                Component::CurDir => {}
                c => out.push(c),
            }
        }
        let existing = out.ancestors().find(|a| a.symlink_metadata().is_ok()).with_context(|| format!("cannot resolve {rel}"))?;
        let mut checked = canonical(existing).with_context(|| format!("cannot resolve {rel}"))?;
        checked.extend(out.strip_prefix(existing)?.components());
        let Ok(inside) = checked.strip_prefix(&self.root) else { bail!("path {rel} is outside the project") };
        if self.is_denied(inside) {
            bail!("access to {rel} is blocked (secrets or VCS internals)");
        }
        Ok(checked)
    }

    /// Resolve a path for reading. Extra roots are read-only and must be named by absolute path.
    pub fn resolve_read(&self, path: &str) -> Result<PathBuf> {
        if let Ok(p) = self.resolve(path) {
            return Ok(p);
        }
        let requested = Path::new(path);
        anyhow::ensure!(requested.is_absolute(), "path {path} is outside the project; use an absolute path under a configured read_only_dirs entry");
        let canonical = canonical(requested).with_context(|| format!("cannot resolve {path}"))?;
        for root in self.read_roots.iter().skip(1) {
            if let Ok(rel) = canonical.strip_prefix(root) {
                anyhow::ensure!(!self.is_denied(rel), "access to {path} is blocked (secrets or VCS internals)");
                return Ok(canonical);
            }
        }
        if self.read_all {
            let same_drive = canonical.components().next() == self.root.components().next();
            anyhow::ensure!(same_drive, "read_all permits paths only on the project drive");
            let mut rel = PathBuf::new();
            for component in canonical.components() {
                if !matches!(component, Component::Prefix(_) | Component::RootDir) {
                    rel.push(component.as_os_str());
                }
            }
            anyhow::ensure!(!self.is_denied(&rel), "access to {path} is blocked (secrets or VCS internals)");
            return Ok(canonical);
        }
        anyhow::bail!("path {path} is outside the project and configured read-only directories")
    }

    pub fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().replace('\\', "/")
    }

    pub fn read_roots(&self) -> &[PathBuf] {
        &self.read_roots
    }
}

pub async fn execute(call: &ToolCall, ctx: &Ctx, cancel: &CancellationToken) -> ToolOutput {
    let r = match call {
        ToolCall::Search { pattern, glob, files_only } => search::search(ctx, pattern, glob.as_deref(), *files_only).map(ToolOutput::ok),
        ToolCall::ReadFile { path, start, end } => read_file(ctx, path, *start, *end).map(ToolOutput::ok),
        ToolCall::Edit { path, search, replace } => edit::edit(ctx, path, search, replace),
        ToolCall::Run { command } => run::run(ctx, command, cancel).await,
        ToolCall::Read { command } => read::run(ctx, command, cancel).await,
        ToolCall::Done { summary } => Ok(ToolOutput::ok(summary.clone())),
        ToolCall::Code { script } => Ok(code::run(ctx, script)),
        ToolCall::GitStatus { .. } => git::status(ctx).map(ToolOutput::ok),
        ToolCall::GitDiff { path } => git::diff(ctx, path.as_deref()).map(ToolOutput::ok),
    };
    r.unwrap_or_else(|e| ToolOutput::err(format!("{e:#}")))
}

fn read_file(ctx: &Ctx, path: &str, start: Option<usize>, end: Option<usize>) -> Result<String> {
    let p = ctx.resolve_read(path)?;
    let bytes = std::fs::read(&p).with_context(|| format!("cannot read {path}"))?;
    if bytes.contains(&0) {
        bail!("{path} looks like a binary file");
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    if n == 0 {
        return Ok(format!("{path} is empty"));
    }
    let s = start.unwrap_or(1).max(1);
    let e = end.unwrap_or(s + READ_WINDOW - 1).min(n).min(s + READ_WINDOW - 1);
    if s > n || e < s {
        bail!("invalid range {s}-{e}: {path} has {n} lines");
    }
    let mut out = String::new();
    for (i, l) in lines[s - 1..e].iter().enumerate() {
        let _ = writeln!(out, "{:>5}| {l}", s + i);
    }
    if e < n {
        let _ = writeln!(out, "[lines {s}-{e} of {n}; continue with start={}]", e + 1);
    }
    Ok(truncate(&out, ctx.max_output))
}

/// Keep the head and tail of long text; models need both (errors are often at the end).
pub fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut head = max * 2 / 3;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - max / 3;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n[... {} chars omitted ...]\n{}", &s[..head], tail - head, &s[tail..])
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub fn tmp() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("agent-tools-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    pub fn ctx(root: &Path) -> Ctx {
        Ctx::new(root, PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"), Duration::from_secs(5), 4000).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    #[test]
    fn schema_covers_every_tool_and_parses_model_output() {
        let s = schema().to_string();
        for name in ["search", "read_file", "edit", "run", "done"] {
            assert!(s.contains(&format!("\"{name}\"")), "{name} missing from schema");
        }
        // the grammar follows key order: the model must pick the tool before writing its args
        assert!(s.find("\"tool\"").unwrap() < s.find("\"args\"").unwrap(), "needs serde_json preserve_order");
        let c: ToolCall = serde_json::from_str(r#"{"tool":"search","args":{"pattern":"fn main"}}"#).unwrap();
        assert_eq!(c, ToolCall::Search { pattern: "fn main".into(), glob: None, files_only: false });
        let c: ToolCall = serde_json::from_str(r#"{"tool":"read_file","args":{"path":"a.rs","start":null,"end":null}}"#).unwrap();
        assert_eq!(c.name(), "read_file");
    }

    #[test]
    fn resolve_blocks_escape_and_secrets() {
        let d = tmp();
        let c = ctx(&d);
        assert!(c.resolve("src/main.rs").is_ok());
        assert!(c.resolve("./a/../b.rs").is_ok());
        assert!(c.resolve("../outside.rs").is_err());
        assert!(c.resolve("a/../../outside.rs").is_err());
        assert!(c.resolve(r"C:\Windows\win.ini").is_err());
        assert!(c.resolve(".env").is_err());
        assert!(c.resolve("config/.env.production").is_err());
        assert!(c.resolve(".ENV").is_err());
        assert!(c.resolve("certs/server.pem").is_err());
        assert!(c.resolve(".git/config").is_err());
        assert!(c.resolve(".env.example").is_ok());
        assert_eq!(c.resolve("x/y/z.rs").unwrap(), c.root.join("x/y/z.rs"));
        assert!(!c.root.to_string_lossy().starts_with(r"\\?\"), "{}", c.root.display());
        assert!(c.resolve("x/y/.env").is_err());
    }

    #[test]
    fn truncate_keeps_head_and_tail_on_char_boundaries() {
        let s = "é".repeat(1000);
        let t = truncate(&s, 100);
        assert!(t.contains("chars omitted") && t.starts_with('é') && t.ends_with('é'));
        assert_eq!(truncate("short", 100), "short");
    }

    #[test]
    fn read_file_windows_and_errors() {
        let d = tmp();
        let body: String = (1..=250).map(|i| format!("line {i}\n")).collect();
        std::fs::write(d.join("a.txt"), body).unwrap();
        let c = ctx(&d);
        let out = read_file(&c, "a.txt", None, None).unwrap();
        assert!(out.contains("    1| line 1") && out.contains("  200| line 200") && out.contains("continue with start=201"));
        let out = read_file(&c, "a.txt", Some(249), Some(999)).unwrap();
        assert!(out.contains("  250| line 250") && !out.contains("continue"));
        assert!(read_file(&c, "a.txt", Some(300), None).is_err());
        assert!(read_file(&c, "missing.txt", None, None).is_err());
    }
}
