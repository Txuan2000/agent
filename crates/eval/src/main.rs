//! Eval harness. Each task is `eval/tasks/<name>/` with `task.toml` (prompt + hidden check command)
//! and a `repo/` fixture. A fresh copy of the fixture is solved by the agent, then graded by `check`.

use agent_core::{Event, Outcome, Store, ToolCall, Ui};
use agent_project::Project;
use agent_tools::{Ctx, execute};
use anyhow::{Context, Result};
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(about = "Run the agent on eval tasks and grade the results")]
struct Args {
    #[arg(long, default_value = "eval/tasks")]
    tasks: PathBuf,
    /// Only tasks whose name contains this
    #[arg(long)]
    only: Option<String>,
    /// Planning turn on
    #[arg(long)]
    plan: bool,
    /// Never plan automatically (on by default, as in the product)
    #[arg(long)]
    no_auto_plan: bool,
    /// Make each fixture copy a Git repo, so the agent must review its diff before finishing
    #[arg(long)]
    git: bool,
    /// Leave the repository map out of the system prompt
    #[arg(long)]
    no_repo_map: bool,
    /// Without the `code` tool (code mode is on by default)
    #[arg(long)]
    no_code_mode: bool,
    /// Keyword retrieval before acting: off, on, or auto (only when the repo map leaves files out)
    #[arg(long, value_parser = ["off", "on", "auto"], default_value = "off")]
    retrieval: String,
    /// Override max_turns
    #[arg(long)]
    max_turns: Option<u32>,
    /// Runs per task (sampling is not deterministic)
    #[arg(long, default_value_t = 1)]
    repeat: u32,
    /// Label stored with the results, e.g. what changed
    #[arg(long, default_value = "")]
    label: String,
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    server: String,
    #[arg(long, default_value = "eval/results.jsonl")]
    out: PathBuf,
    /// Only check that every grader fails on the unsolved fixture (no model needed)
    #[arg(long)]
    sanity: bool,
    /// Lessons file copied to each run as .agent/lessons.md (does learning from reviews help?)
    #[arg(long)]
    lessons: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    prompt: String,
    /// Hidden grader, run in the solved copy; exit 0 = pass.
    check: String,
    /// Copy this directory (relative to the task dir) instead of `repo/`, e.g. a real codebase.
    source: Option<String>,
    /// Files the task is about. A failed run that never read or edited any of them counts as
    /// "code not found", which tells whether better retrieval would help.
    #[serde(default)]
    target: Vec<String>,
}

fn norm(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_lowercase()
}

impl Task {
    fn fixture(&self, dir: &Path) -> PathBuf {
        self.source.as_ref().map_or_else(|| dir.join("repo"), |s| dir.join(s))
    }
}

#[derive(Serialize)]
struct Row {
    ts: u64,
    label: String,
    plan: bool,
    code_mode: bool,
    task: String,
    pass: bool,
    outcome: String,
    turns: u32,
    prompt_tokens: u32,
    cached_tokens: u32,
    gen_tokens: u32,
    secs: f64,
    /// Read or edited a target file (`None` when the task names no target).
    found: Option<bool>,
    /// Leading metrics: they move before the pass rate does.
    searches: u32,
    empty_searches: u32,
    /// Turn of the first read or edit of a target file.
    turns_to_found: Option<u32>,
}

/// Records events; denies every command not on the allow list (runs are unattended).
#[derive(Default)]
struct Rec {
    turns: u32,
    prompt: u32,
    cached: u32,
    generated: u32,
    touched: std::collections::HashSet<String>,
    targets: std::collections::HashSet<String>,
    searches: u32,
    empty_searches: u32,
    turns_to_found: Option<u32>,
}

impl Ui for Rec {
    fn event(&mut self, e: &Event) {
        if let Event::ToolCall { call: ToolCall::ReadFile { path, .. } | ToolCall::Edit { path, .. } } = e {
            let path = norm(path);
            if self.turns_to_found.is_none() && self.targets.contains(&path) {
                self.turns_to_found = Some(self.turns);
            }
            self.touched.insert(path);
        }
        if let Event::ToolResult { tool: "search", text, .. } = e {
            self.searches += 1;
            self.empty_searches += (text.starts_with("no matches") || text.starts_with("glob ")) as u32;
        }
        if let Event::Llm { timings: t, .. } = e {
            self.turns += 1;
            self.prompt += t.prompt_n;
            self.cached += t.cache_n;
            self.generated += t.predicted_n;
        }
    }
    fn approve(&mut self, _: &ToolCall) -> bool {
        false
    }
}

/// Build output, VCS data and the eval tasks themselves are never part of a fixture.
const SKIP: &[&str] = &["target", ".git", "node_modules", "eval"];

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if SKIP.iter().any(|s| e.file_name() == *s) {
            continue;
        }
        let dst = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &dst)?
        } else {
            std::fs::copy(e.path(), &dst)?;
            // copies keep the source mtime, older than the shared target's artifacts, so Cargo reused a
            // build of an earlier run's edited file (rgx-stats broke grep-cli, then binmsg failed to check)
            std::fs::File::options().write(true).open(&dst)?.set_modified(SystemTime::now())?;
        }
    }
    Ok(())
}

fn git_init(root: &Path) -> Result<()> {
    for args in [&["init", "-q"][..], &["add", "-A"], &["-c", "user.name=eval", "-c", "user.email=eval@example.invalid", "commit", "-qm", "base"]] {
        let out = std::process::Command::new("git").args(["-c", "core.safecrlf=false"]).args(args).current_dir(root).output()?;
        anyhow::ensure!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(())
}

fn main() -> Result<()> {
    let work = std::env::temp_dir().join("agent-eval");
    // one shared Cargo target dir: fixtures are fresh copies, so without it every `cargo check` builds from scratch
    // SAFETY: no other thread exists yet
    unsafe { std::env::set_var("CARGO_TARGET_DIR", work.join("cargo-target")) };
    // one rustc per CPU thread next to llama-server ran a 16 GB machine out of memory
    if std::env::var_os("CARGO_BUILD_JOBS").is_none() {
        // SAFETY: still single-threaded, as above
        unsafe { std::env::set_var("CARGO_BUILD_JOBS", "4") };
    }
    tokio::runtime::Runtime::new()?.block_on(eval(work))
}

async fn eval(work: PathBuf) -> Result<()> {
    let a = Args::parse();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();

    let mut names: Vec<String> = std::fs::read_dir(&a.tasks)
        .with_context(|| format!("no tasks dir {}", a.tasks.display()))?
        .filter_map(|e| e.ok())
        // only task folders: helper scripts may sit next to them
        .filter(|e| e.path().join("task.toml").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| a.only.as_ref().is_none_or(|o| n.contains(o.as_str())))
        .collect();
    names.sort();

    if a.sanity {
        let mut bad = 0;
        for name in &names {
            let dir = a.tasks.join(name);
            let task: Task = toml::from_str(&std::fs::read_to_string(dir.join("task.toml"))?).with_context(|| format!("{name}/task.toml"))?;
            let root = work.join(format!("{name}-sanity-{ts}"));
            copy_dir(&task.fixture(&dir), &root)?;
            let p = Project::open(&root)?;
            let ctx = Ctx::new(&root, p.bash(), Duration::from_secs(300), 2000)?;
            let r = execute(&ToolCall::Run { command: task.check.clone() }, &ctx, &CancellationToken::new()).await;
            let fails_unsolved = r.is_error && !r.text.contains("command not found");
            // `solution/` holds reference files copied over the fixture; the grader must accept them
            let solved = if dir.join("solution").is_dir() {
                copy_dir(&dir.join("solution"), &root)?;
                let s = execute(&ToolCall::Run { command: task.check.clone() }, &ctx, &CancellationToken::new()).await;
                if s.is_error {
                    println!("{}", s.text);
                }
                Some(!s.is_error)
            } else {
                None
            };
            let ok = fails_unsolved && solved != Some(false);
            bad += !ok as u32;
            let sol = match solved {
                Some(true) => "passes on solution",
                Some(false) => "FAILS on solution",
                None => "no solution/",
            };
            println!("{:<24} {} | {sol}", name, if fails_unsolved { "fails on unsolved repo" } else { "BAD: passes on unsolved repo" });
            if !fails_unsolved {
                println!("{}", r.text);
            }
        }
        anyhow::ensure!(bad == 0, "{bad} task(s) have a broken grader");
        return Ok(());
    }

    let client = agent_llm::Client::new(&a.server);
    client.wait_ready(Duration::from_secs(10)).await?;
    let store = Store::open(&work.join("eval.db"))?;
    let mut out = std::fs::OpenOptions::new().create(true).append(true).open(&a.out)?;
    let (mut passed, mut total, mut not_found) = (0, 0, 0);
    let (mut searches, mut empty_searches, mut found_turns) = (0u32, 0u32, Vec::new());
    println!("{:<24} {:>4} {:>5} {:>5} {:>7} {:>7} {:>6} {:>7}  outcome", "task", "pass", "found", "turns", "prompt", "cached", "gen", "secs");
    for name in &names {
        let dir = a.tasks.join(name);
        let task: Task = toml::from_str(&std::fs::read_to_string(dir.join("task.toml"))?).with_context(|| format!("{name}/task.toml"))?;
        for i in 0..a.repeat {
            let root = work.join(format!("{name}-{ts}-{i}"));
            let _ = std::fs::remove_dir_all(&root);
            copy_dir(&task.fixture(&dir), &root)?;
            std::fs::create_dir_all(root.join(".agent"))?; // pins the project root to the copy
            if let Some(l) = &a.lessons {
                std::fs::copy(l, agent_core::lessons::path(&root))?;
            }
            if a.git {
                git_init(&root)?;
            }
            let mut project = Project::open(&root)?;
            project.config.plan = a.plan;
            project.config.auto_plan = !a.no_auto_plan;
            (project.config.context_limit, project.config.compact_at) = (None, None);
            project.config.repo_map = !a.no_repo_map;
            project.config.code_mode = !a.no_code_mode;
            project.config.retrieval = match a.retrieval.as_str() {
                "on" => agent_project::Retrieval::On,
                "auto" => agent_project::Retrieval::Auto,
                _ => agent_project::Retrieval::Off,
            };
            if let Some(t) = a.max_turns {
                project.config.max_turns = t;
            }
            project.config.server = a.server.clone();

            let mut rec = Rec { targets: task.target.iter().map(|t| norm(t)).collect(), ..Rec::default() };
            let t = Instant::now();
            let (_, outcome) = agent_core::run(&client, &project, &store, &mut rec, &task.prompt, &CancellationToken::new()).await?;
            let secs = t.elapsed().as_secs_f64();

            let ctx = Ctx::new(&root, project.bash(), Duration::from_secs(300), 2000)?;
            let graded = execute(&ToolCall::Run { command: task.check.clone() }, &ctx, &CancellationToken::new()).await;
            let pass = !graded.is_error;
            let found = (!task.target.is_empty()).then(|| task.target.iter().any(|t| rec.touched.contains(&norm(t))));
            not_found += (!pass && found == Some(false)) as u32;
            let outcome = match outcome {
                Outcome::Done(_) => "done".to_string(),
                Outcome::Failed(r) => format!("failed: {}", r.chars().take(60).collect::<String>()),
                Outcome::Cancelled => "cancelled".to_string(),
            };
            println!(
                "{:<24} {:>4} {:>5} {:>5} {:>7} {:>7} {:>6} {:>7.1}  {outcome}",
                name,
                if pass { "yes" } else { "no" },
                match found {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "-",
                },
                rec.turns,
                rec.prompt,
                rec.cached,
                rec.generated,
                secs
            );
            let row = Row {
                ts,
                label: a.label.clone(),
                plan: a.plan,
                code_mode: !a.no_code_mode,
                task: name.clone(),
                pass,
                outcome,
                turns: rec.turns,
                prompt_tokens: rec.prompt,
                cached_tokens: rec.cached,
                gen_tokens: rec.generated,
                secs,
                found,
                searches: rec.searches,
                empty_searches: rec.empty_searches,
                turns_to_found: rec.turns_to_found,
            };
            searches += rec.searches;
            empty_searches += rec.empty_searches;
            found_turns.extend(rec.turns_to_found);
            writeln!(out, "{}", serde_json::to_string(&row)?)?;
            passed += pass as u32;
            total += 1;
        }
    }
    println!("\npassed {passed}/{total} ({:.0}%)", 100.0 * passed as f64 / total.max(1) as f64);
    let failed = total - passed;
    if failed > 0 {
        println!("failures where the target file was never read or edited (code not found): {not_found}/{failed}");
    }
    found_turns.sort_unstable();
    println!(
        "empty searches {empty_searches}/{searches} ({:.0}%); median turns to a target file {} ({} of {total} runs reached one)",
        100.0 * empty_searches as f64 / searches.max(1) as f64,
        found_turns.get(found_turns.len() / 2).map_or("-".to_string(), |t| t.to_string()),
        found_turns.len()
    );
    Ok(())
}
