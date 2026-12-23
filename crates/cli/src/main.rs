mod remote;
mod repl;
mod server;
mod skills;
mod ui;

use agent_core::{AdvisorRequest, Event, Outcome, Sampling, Store, ToolCall, Ui};
use agent_llm::{Client, Message};
use agent_project::Project;
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "agent", version, about = "Local coding agent on llama-server")]
struct Cli {
    /// Project directory (default: current directory; the root is found upwards via .agent/ or .git/)
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    /// No command: interactive console
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a task
    Run {
        task: String,
        /// Plan first (thinking on), overriding the config
        #[arg(long)]
        plan: bool,
        /// Approve every command without asking (also `accept_all = true` in the user config)
        #[arg(long, visible_alias = "accept-all")]
        yes: bool,
        /// Machine mode for editors: events as JSON lines on stdout; approvals answered on stdin
        /// as `{"approve": true|false}` lines
        #[arg(long)]
        json: bool,
    },
    /// Check llama-server, prompt size, constrained tool calls and prompt-cache reuse
    Check,
    /// Restore files changed by the last session in this project
    Undo {
        #[arg(long)]
        yes: bool,
    },
    /// Start llama-server with the tuned settings from [serve] in the config; Ctrl+C stops it
    Serve {
        /// Print the command instead of running it
        #[arg(long)]
        dry_run: bool,
        /// Start even if another llama-server is already running
        #[arg(long)]
        force: bool,
    },
    /// Is the model server up? Exit code 0 = running, 1 = not
    Status {
        /// One JSON object, for editors
        #[arg(long)]
        json: bool,
    },
    /// Edit the config in $EDITOR (default nano): the repo's .agent/config.toml, or --user for the shared one
    Config {
        /// Per-user config shared by all repos (model, GPU, server)
        #[arg(long)]
        user: bool,
        /// Only print the file path (created from a template if missing); used by editors
        #[arg(long)]
        path: bool,
        /// Only check that the user and repo configs are valid
        #[arg(long)]
        validate: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    #[cfg(windows)]
    enable_ctrl_c();
    let start = cli.root.unwrap_or(std::env::current_dir()?);
    // `config` must work while the config is broken, so it must not parse it first
    if let Some(Cmd::Config { user, path, validate }) = cli.cmd {
        return config(&Project::find_root(&start)?, user, path, validate);
    }
    let mut project = Project::open(&start)?;
    let Some(cmd) = cli.cmd else {
        #[cfg(windows)]
        if let Some(code) = rerun_in_winpty(&project) {
            std::process::exit(code);
        }
        return repl::run(project).await;
    };
    match cmd {
        Cmd::Run { task, plan, yes, json } => {
            project.config.plan |= plan;
            let client = client(&project.config)?;
            let hint = if client.is_openai() { "check `server`, `model` and `api_key_env` in the config" } else { "start the model with `agent serve`" };
            client.wait_ready(Duration::from_secs(5)).await.context(hint)?;
            let store = Store::open(&Store::default_path())?;
            let cancel = CancellationToken::new();
            let c = cancel.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    eprintln!("\n^C cancelling...");
                    c.cancel();
                }
            });
            ui::init();
            let yes = yes || project.config.accept_all;
            let (mut term, mut jsonl) = (ui::Term::new(yes), Json { yes });
            term.advisors = project.config.advisors();
            let ui: &mut dyn Ui = if json { &mut jsonl } else { &mut term };
            let (session, outcome) = agent_core::run(&client, &project, &store, ui, &task, &cancel).await?;
            if json {
                let o = match &outcome {
                    Outcome::Done(_) => "done",
                    Outcome::Failed(_) => "failed",
                    Outcome::Cancelled => "cancelled",
                };
                println!("{}", serde_json::json!({ "kind": "exit", "session": session, "outcome": o }));
            } else {
                eprintln!("session {session}");
            }
            match outcome {
                Outcome::Done(_) => Ok(()),
                Outcome::Failed(_) => std::process::exit(1),
                Outcome::Cancelled => std::process::exit(130),
            }
        }
        Cmd::Check => check(&project).await,
        Cmd::Undo { yes } => undo(&project, yes),
        Cmd::Serve { dry_run, force } => serve(&project, dry_run, force).await,
        Cmd::Status { json } => {
            let server = &project.config.server;
            let running = client(&project.config)?.health().await;
            let model =
                if project.config.is_openai() { project.config.model.clone() } else { project.config.serve.model.as_ref().map(|m| m.display().to_string()) };
            if json {
                println!("{}", serde_json::json!({ "server": server, "running": running, "model": model }));
            } else {
                println!("{server} {}  model: {}", if running { "running" } else { "stopped" }, model.as_deref().unwrap_or("(not configured)"));
            }
            if !running {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Config { .. } => unreachable!("handled before the config is parsed"),
    }
}

/// A parent that started us in a new process group (some IDEs, terminal hosts) leaves Ctrl+C
/// disabled, so it would neither cancel a task nor stop `agent serve`. Turn it back on.
#[cfg(windows)]
/// The model client the config describes: llama-server, or an OpenAI-compatible server
/// (gateway, cloud API) with `model` and the key from `api_key_env`.
pub(crate) fn client(cfg: &agent_project::Config) -> Result<Client> {
    if !cfg.is_openai() {
        return Ok(Client::new(&cfg.server));
    }
    let model = cfg.request_model().context("an OpenAI-compatible server needs `model` in the config (or a providers.json model)")?;
    Ok(Client::openai(&cfg.server, model, cfg.api_key()?))
}

fn enable_ctrl_c() {
    // SAFETY: resets this process's own Ctrl+C handling flag
    unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0) };
}

/// Git Bash's mintty is not a Windows console, so line editing cannot work in it. Git for Windows
/// ships winpty, which gives a native program a real console inside mintty: rerun ourselves under it.
/// `AGENT_NO_WINPTY=1` turns this off.
#[cfg(windows)]
fn rerun_in_winpty(project: &Project) -> Option<i32> {
    use std::io::IsTerminal;
    if std::env::var_os("AGENT_NO_WINPTY").is_some() || std::env::var_os("AGENT_IN_WINPTY").is_some() {
        return None;
    }
    // std counts mintty's pty as a terminal, but it is not a console; real consoles and pipes stay as they are
    if !std::io::stdin().is_terminal() || ui::stdin_is_console() {
        return None;
    }
    let winpty = project.bash().parent()?.parent()?.join("usr").join("bin").join("winpty.exe");
    if !winpty.exists() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let status = std::process::Command::new(winpty).arg(exe).args(std::env::args_os().skip(1)).env("AGENT_IN_WINPTY", "1").status().ok()?;
    Some(status.code().unwrap_or(1))
}

/// JSON-lines front end for editor integrations.
struct Json {
    yes: bool,
}

impl Json {
    fn read_reply() -> Option<serde_json::Value> {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }
}

impl Ui for Json {
    /// The editor shows the text, asks the user and calls the model; it answers
    /// `{"advice": "..."}` or `{"advice": null}`. `yes` does not apply.
    fn advise(&mut self, req: &AdvisorRequest) -> Option<String> {
        let o = &req.outbound;
        println!(
            "{}",
            serde_json::json!({ "kind": "advisor_request", "reason": req.reason, "prompt": o.text, "redactions": o.redactions, "masked": o.masked.len() })
        );
        Self::read_reply()?.get("advice")?.as_str().map(String::from)
    }

    fn event(&mut self, e: &Event) {
        if let Ok(s) = serde_json::to_string(e) {
            println!("{s}");
        }
    }

    fn approve(&mut self, call: &ToolCall) -> bool {
        if self.yes {
            return true;
        }
        println!("{}", serde_json::json!({ "kind": "approve_request", "call": call }));
        let mut line = String::new();
        // EOF or garbage = deny
        std::io::stdin().lock().read_line(&mut line).is_ok()
            && serde_json::from_str::<serde_json::Value>(&line).is_ok_and(|v| v["approve"] == serde_json::Value::Bool(true))
    }
}

/// Live checks against the running server; the step-1 integration test.
async fn check(project: &Project) -> Result<()> {
    let c = client(&project.config)?;
    c.wait_ready(Duration::from_secs(5)).await?;
    // An OpenAI-compatible server has no /props: n_ctx stays 0 and the config's context_limit applies.
    let props = if c.is_openai() {
        serde_json::json!({ "build_info": format!("openai-compatible, model {}", project.config.model.as_deref().unwrap_or("?")) })
    } else {
        c.props().await?
    };
    let n_ctx = props.pointer("/default_generation_settings/n_ctx").and_then(|v| v.as_u64()).unwrap_or(0);
    println!("server   {} n_ctx={n_ctx} build={}", project.config.server, props["build_info"].as_str().unwrap_or("?"));
    println!("root     {}", project.root.display());
    println!("config   {:?}", project.config);
    let md = if project.agents_md().is_some() { "yes" } else { "no" };
    println!("stack    {:?} | verify {:?} | AGENTS.md {md}", project.stacks(), project.verify_command());
    let (limit, compact) = agent_core::limits(&project.config, (n_ctx > 0).then_some(n_ctx as u32));
    println!("context  limit {limit}, compact at {compact} tokens (n_ctx {n_ctx})");
    if n_ctx > 0 && limit as u64 + Sampling::ACT.max_tokens as u64 > n_ctx {
        println!("WARN     context_limit + max_tokens exceeds n_ctx");
    }

    let system = agent_core::system_prompt(project);
    let schema = agent_tools::schema_for(project.config.code_mode);
    let sys_tokens = c.count_tokens(&system).await?;
    let schema_tokens = c.count_tokens(&schema.to_string()).await?;
    println!("prompt   system {sys_tokens} tok, tool schema {schema_tokens} tok (budget 2000) {}", if sys_tokens < 2000 { "OK" } else { "TOO BIG" });

    let cancel = CancellationToken::new();
    let msgs = [Message::system(system), Message::user("Nothing to do. Call done with summary \"ok\".")];
    let mut results = Vec::new();
    for _ in 0..2 {
        let r = c.chat(&msgs, Sampling::ACT, Some(&schema), &cancel, &mut |_| {}).await?;
        let call: ToolCall = serde_json::from_str(&r.content).with_context(|| format!("tool call did not parse: {}", r.content))?;
        results.push((call, r.timings));
    }
    let (call, t1) = &results[0];
    let t2 = results[1].1;
    println!("toolcall {call:?} OK ({:.1}s prompt, {:.1}s gen)", t1.prompt_ms / 1000.0, t1.predicted_ms / 1000.0);
    if c.is_openai() {
        println!("tokens   {} prompt / {} reply (usage reported by the server)", t1.prompt_n, t1.predicted_n);
        return Ok(());
    }
    println!("cache    2nd call reused {}/{} prompt tokens {}", t2.cache_n, t2.cache_n + t2.prompt_n, if t2.cache_n > 0 { "OK" } else { "NOT REUSED" });
    if t2.cache_n == 0 {
        bail!("prompt cache not reused");
    }
    Ok(())
}

async fn serve(project: &Project, dry_run: bool, force: bool) -> Result<()> {
    let (bin, args) = server::command(project)?;
    println!("{bin} {}", args.join(" "));
    if dry_run {
        return Ok(());
    }
    let mut s = server::start(project, force, &mut |n| eprintln!("{n}")).await?;
    eprintln!("ready in {:.1}s at {} (log: {}). Ctrl+C to stop.", s.ready_secs, project.config.server, s.log.display());
    tokio::select! {
        status = s.child.wait() => bail!("llama-server stopped ({}). Last log lines:
    {}", status?, server::tail(&s.log, 15)),
        _ = tokio::signal::ctrl_c() => {
            let _ = s.child.kill().await;
            eprintln!("stopped");
            Ok(())
        }
    }
}

const REPO_TEMPLATE: &str = r#"# Agent settings for this repo. They override the user config (`agent config --user`).
# Uncomment to change a value. Unknown keys are rejected.

# verify = "npx tsc --noEmit"   # must pass before the agent may finish; default: detected; "" disables
# allow = ["git status", "git diff", "git log", "pwd"]   # commands run without asking; use read for cat/ls/rg
# plan = false                  # force planning on every task
# auto_plan = true              # plan automatically for complex, multi-step tasks
# repo_map = true               # file/definition map in the prompt
# code_mode = true              # `code` tool: several reads/edits per turn (default on)
# max_turns = 25
# max_verify_attempts = 3
# run_timeout_secs = 120
# context_limit = 12000         # default: server n_ctx - 4036 (room for a reply and a tool result)
# compact_at = 9000             # default: 3/4 of context_limit
# cloud = false                 # allow asking a cloud advisor (Claude Code, Codex, Antigravity, Copilot); you approve every request
# cloud_mask = ["mycompany"]    # terms replaced by placeholders before sending (restored in the answer)
# rc_relay = "https://rc.example.com"  # /rc remote control through your agent-relay (see README)
# advisor = "auto"              # cloud advisor CLI: auto = first installed of claude, codex, antigravity (agy), copilot
# advisor_cmd = ["my-cli", "-p"]  # custom advisor command instead (prompt appended)
"#;

const USER_TEMPLATE: &str = r#"# Agent settings shared by every repo. A repo's .agent/config.toml overrides them.
# Unknown keys are rejected.

# server = "http://127.0.0.1:8080"
# code_mode = true               # `code` tool: several reads/edits per turn; false turns it off everywhere
# accept_all = false             # run every command without asking (only here, never from a repo's config); /accept-all toggles
# OpenAI-compatible server instead of llama-server (gateway, cloud API):
# server = "http://192.168.0.101:8083"
# model = "coding"               # model name the server expects
# api_key_env = "DNG_GATEWAY_KEY" # environment variable holding the key (never the key itself)
# provider = "openai"            # default: "llama" for a 127.0.0.1/localhost server, "openai" otherwise
# read_only_dirs = ["D:/reference"] # extra directories the agent may read/search; writes stay in the project
# read_all = false               # permit read commands anywhere on the project drive (still blocks secrets)
# context_limit = 100000         # set it: an OpenAI-compatible server does not report n_ctx

[serve]                         # used by `agent serve`
# model = "D:/models/model.gguf"
# device = "Vulkan1"            # see `llama-server --list-devices`; pick the discrete GPU
# gpu_layers = 99
# ctx = 16384
# parallel = 1
# flash_attn = true
# kv_cache = "q8_0"
# cache_ram_mb = 512            # prompt cache in host RAM (llama.cpp default: 8 GB)
# mmap = false                  # off: the server keeps ~1 GB RAM instead of the whole model file
# ctx_checkpoints = 4           # recurrent-state checkpoints (~50 MB each; llama.cpp default 32)
# extra = []                    # raw llama-server arguments
"#;

fn config(root: &std::path::Path, user: bool, path_only: bool, validate: bool) -> Result<()> {
    if validate {
        // Project::open parses both files with unknown-key checks
        Project::open(root)?;
        println!("config OK");
        return Ok(());
    }
    let file = if user { agent_project::user_config_path() } else { root.join(".agent").join("config.toml") };
    // a broken config must not stop us from finding bash
    let bash = Project::open(root).map(|p| p.bash()).unwrap_or_else(|_| Project { root: root.to_path_buf(), config: Default::default() }.bash());
    if !file.exists() {
        std::fs::create_dir_all(file.parent().context("config path has no parent")?)?;
        std::fs::write(&file, if user { USER_TEMPLATE } else { REPO_TEMPLATE })?;
    }
    if path_only {
        println!("{}", file.display());
        return Ok(());
    }
    loop {
        // through bash so Git Bash's nano (and any $EDITOR command line) works from a native Windows binary
        let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "nano".into());
        let status = std::process::Command::new(&bash)
            .args(["-c", &format!("{editor} \"$1\""), "editor", &file.to_string_lossy().replace('\\', "/")])
            .status()
            .with_context(|| format!("cannot start {editor} via {}", bash.display()))?;
        anyhow::ensure!(status.success(), "{editor} exited with {status}");
        match Project::open(root) {
            Ok(_) => {
                println!("saved {}", file.display());
                return Ok(());
            }
            Err(e) => {
                eprint!("{e:#}\nEdit again? [Y/n] ");
                std::io::stderr().flush()?;
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line)?;
                if line.trim().eq_ignore_ascii_case("n") {
                    bail!("config left invalid: {}", file.display());
                }
            }
        }
    }
}

fn undo(project: &Project, yes: bool) -> Result<()> {
    let store = Store::open(&Store::default_path())?;
    // the last task that changed files: later questions, /ask and /review change none
    let Some((session, task)) = store.last_changing_session(&project.root)? else { bail!("no task has changed files in {}", project.root.display()) };
    let snaps = store.snapshots(session)?;
    if snaps.is_empty() {
        println!("session {session} ({task}) changed no files");
        return Ok(());
    }
    println!("session {session}: {task}");
    for (path, before) in &snaps {
        println!("  {} {}", if before.is_some() { "restore" } else { "delete " }, path.display());
    }
    if !yes {
        print!("This overwrites any later changes to these files. Continue? [y/N] ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        if !line.trim().eq_ignore_ascii_case("y") {
            return Ok(());
        }
    }
    for (path, before) in snaps {
        match before {
            Some(content) => std::fs::write(&path, content).with_context(|| format!("cannot restore {}", path.display()))?,
            None if path.exists() => std::fs::remove_file(&path).with_context(|| format!("cannot delete {}", path.display()))?,
            None => {}
        }
    }
    println!("restored");
    Ok(())
}
