//! Interactive console (`agent` with no arguments): a conversation with the agent plus
//! slash commands, including starting and stopping llama-server.

use crate::server::{self, Server};
use crate::ui::{self, Term, bold, cyan, dim, green, red, yellow};
use agent_core::{Message, Outcome, Store, Ui};
use agent_llm::Client;
use agent_project::Project;
use anyhow::Result;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const HELP: &str = "\
  /serve [force]   start llama-server with the [serve] settings (stops when you exit)
  /stop            stop the server started by this session
  /model [n|name]  list the GGUF models next to the configured one, or switch (restarts a server started here)
  /status          server, model, context use, settings
  /config [user]   edit the repo config (or the per-user one) in $EDITOR, then reload it
  /undo            restore the files changed by the last task
  /plan on|off     planning turn before acting
  /accept-all [on|off]  run every command without asking (this session; accept_all in the user config keeps it)
  /read-all            grant read-only access to any path on this drive for this session
  /bash <command>      run a bash command now (normal command approval applies)
  Prompts typed while a task runs are queued and handled next.
  /ask <question>  ask the cloud advisor (needs cloud = true; you see and approve exactly what is sent)
  /review          ask the cloud advisor whether the last task's change does what it asked (same approval);
                   when it approves, it offers a lesson to save for similar requests
  /lessons         list the saved lessons (.agent/lessons.md)
  /rc [relay-url]  remote control from a phone: opens a QR code page (new token each time); /rc stop ends it
  /skills          list skills (Claude Code layout: .claude/skills/<name>/SKILL.md, .claude/commands/<name>.md,
                   in the repo or ~/.claude); run one with /<name> [arguments]
  /clear           start a new conversation (frees the context)
  /help            this list
  /exit            quit (Ctrl+D also works)
  Ctrl+C cancels the running task. End a line with \\ to continue it on the next line.
  Type / then Tab to list commands and skills; → accepts the grey suggestion.
  ↑/↓ history, Ctrl+R search, ←/→ Home End to edit (in a console; Git Bash runs the agent via winpty).";

/// Built-in commands, for completion (skills are added at each prompt).
const COMMANDS: &[&str] = &[
    "/accept-all",
    "/ask",
    "/bash",
    "/clear",
    "/config",
    "/exit",
    "/help",
    "/lessons",
    "/model",
    "/plan",
    "/quit",
    "/rc",
    "/review",
    "/serve",
    "/skills",
    "/status",
    "/stop",
    "/undo",
];

/// Slash-command completion (Tab) and an inline grey suggestion of the first match (→ accepts it).
struct Hints {
    commands: Vec<String>,
}

impl Hints {
    /// Commands starting with the word being typed, while the line is just `/word`.
    fn matches(&self, line: &str, pos: usize) -> Vec<String> {
        let typed = &line[..pos];
        if !typed.starts_with('/') || typed.contains(' ') {
            return Vec::new();
        }
        self.commands.iter().filter(|c| c.starts_with(typed)).cloned().collect()
    }
}

impl rustyline::completion::Completer for Hints {
    type Candidate = String;
    fn complete(&self, line: &str, pos: usize, _: &rustyline::Context<'_>) -> rustyline::Result<(usize, Vec<String>)> {
        Ok((0, self.matches(line, pos)))
    }
}

impl rustyline::hint::Hinter for Hints {
    type Hint = String;
    fn hint(&self, line: &str, pos: usize, _: &rustyline::Context<'_>) -> Option<String> {
        if pos < line.len() || line.len() < 2 {
            return None;
        }
        self.matches(line, pos).into_iter().next().map(|c| c[pos..].to_string()).filter(|s| !s.is_empty())
    }
}

impl rustyline::highlight::Highlighter for Hints {
    fn highlight_hint<'h>(&self, hint: &'h str) -> std::borrow::Cow<'h, str> {
        dim(hint).into()
    }
}

impl rustyline::validate::Validator for Hints {}
impl rustyline::Helper for Hints {}

/// GGUF chat models in `dir`, sorted; embedding models and vision projectors can't chat.
fn chat_models(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut v: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")))
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            !n.contains("embed") && !n.contains("mmproj")
        })
        .collect();
    v.sort();
    v
}

/// Prompt reader: line editing and saved history on a console, plain lines from a pipe.
struct Input {
    editor: Option<rustyline::Editor<Hints, rustyline::history::DefaultHistory>>,
    history: std::path::PathBuf,
}

enum Line {
    Text(String),
    Interrupted,
    Eof,
}

impl Input {
    fn new() -> Self {
        let history = Store::default_path().with_file_name("history.txt");
        let config = rustyline::Config::builder().completion_type(rustyline::CompletionType::List).build();
        let editor = ui::stdin_is_console().then(|| rustyline::Editor::with_config(config)).and_then(Result::ok).map(|mut e| {
            let _ = e.load_history(&history);
            e
        });
        Self { editor, history }
    }

    /// Commands offered by completion: built-ins plus the skills found now.
    fn set_commands(&mut self, skills: &[crate::skills::Skill]) {
        if let Some(ed) = &mut self.editor {
            let mut commands: Vec<String> = COMMANDS.iter().map(|c| c.to_string()).collect();
            commands.extend(skills.iter().map(|s| format!("/{}", s.name)));
            commands.sort();
            commands.dedup();
            ed.set_helper(Some(Hints { commands }));
        }
    }

    fn line(&mut self, prompt: &str) -> Line {
        match &mut self.editor {
            Some(ed) => match ed.readline(prompt) {
                Ok(l) => Line::Text(l),
                Err(rustyline::error::ReadlineError::Interrupted) => Line::Interrupted,
                Err(_) => Line::Eof,
            },
            None => {
                eprint!("{}", if prompt == "> " { bold(prompt) } else { dim(prompt) });
                let _ = std::io::stderr().flush();
                let mut l = String::new();
                match std::io::stdin().lock().read_line(&mut l) {
                    Ok(0) | Err(_) => Line::Eof,
                    Ok(_) => Line::Text(l.trim_end_matches(['\r', '\n']).to_string()),
                }
            }
        }
    }

    fn remember(&mut self, text: &str) {
        if let Some(ed) = &mut self.editor {
            let _ = ed.add_history_entry(text);
            let _ = ed.save_history(&self.history);
        }
    }

    /// One prompt, joining lines that end with `\`; `None` on end of input.
    fn read(&mut self) -> Option<String> {
        let mut text = String::new();
        let mut prompt = "> ";
        loop {
            let line = match self.line(prompt) {
                Line::Text(l) => l,
                Line::Interrupted => {
                    eprintln!("{}", dim("  (Ctrl+C cancels a running task; /exit quits)"));
                    return Some(String::new());
                }
                Line::Eof => return (!text.is_empty()).then_some(text),
            };
            match line.strip_suffix('\\') {
                Some(part) => {
                    text.push_str(part);
                    text.push('\n');
                    prompt = ". ";
                }
                None => {
                    text.push_str(&line);
                    self.remember(&text);
                    return Some(text);
                }
            }
        }
    }
}

fn confirm(question: &str) -> bool {
    eprint!("{} {} {} ", yellow("?"), question, dim("[Y/n]"));
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).is_ok() && !line.trim().eq_ignore_ascii_case("n")
}

struct Repl {
    project: Project,
    client: Client,
    store: Store,
    server: Option<Server>,
    history: Vec<Message>,
    term: Term,
    /// Advice or review given before any conversation exists, put in front of the next request.
    carry: Option<String>,
    /// Cancels the running task (Ctrl+C, or Stop on the phone).
    current: Arc<Mutex<Option<CancellationToken>>>,
    /// Remote control session (`/rc`).
    rc: Option<Arc<agent_rc::Rc>>,
    /// Tasks typed on the phone, read by the main loop.
    remote_tx: tokio::sync::mpsc::UnboundedSender<agent_rc::Command>,
    running: Arc<AtomicBool>,
}

impl Repl {
    fn model_name(&self) -> String {
        if self.project.config.is_openai() {
            return self.project.config.model.clone().unwrap_or_else(|| "(no model configured)".into());
        }
        self.project.config.serve.model.as_ref().and_then(|m| m.file_stem()).map_or("(no model configured)".into(), |s| s.to_string_lossy().into_owned())
    }

    async fn banner(&self, up: bool) {
        let server = if up { green("● running") } else { red("● stopped") };
        let verify = self.project.verify_command().unwrap_or_else(|| "(none)".into());
        eprintln!("{} {}", cyan("✻"), bold("Local Agent"));
        eprintln!("  {} · {} · {server}", self.model_name(), self.project.config.server);
        eprintln!("  {} · verify: {verify}", self.project.root.display());
        if self.term.yes {
            eprintln!("  {}", yellow("accept-all on: commands run without asking (/accept-all off)"));
        }
        eprintln!("  {}\n", dim("/help for commands · Ctrl+C cancels a task · /exit to quit"));
    }

    async fn serve(&mut self, force: bool) {
        if self.client.is_openai() {
            eprintln!("{}", dim("  the configured server is OpenAI-compatible (not llama-server): nothing to start here"));
            return;
        }
        if self.client.health().await {
            eprintln!("{}", dim("  server already running"));
            return;
        }
        eprintln!("{}", dim("  starting llama-server…"));
        match server::start(&self.project, force, &mut |n| eprintln!("{}", dim(&format!("  {n}")))).await {
            Ok(s) => {
                eprintln!("  {} ready in {:.1}s {}", green("●"), s.ready_secs, dim(&format!("(log: {})", s.log.display())));
                self.server = Some(s);
            }
            Err(e) => eprintln!("  {}", red(&format!("{e:#}"))),
        }
    }

    /// Local GGUF chat models next to `[serve] model`.
    fn local_models(&self) -> Vec<std::path::PathBuf> {
        self.project.config.serve.model.as_ref().and_then(|m| m.parent()).map(chat_models).unwrap_or_default()
    }

    /// Everything `/model` and the phone can pick: providers.json models (`provider/id`, like
    /// Copilot CLI) first, then local GGUF models.
    fn model_choices(&self) -> (Vec<String>, Vec<std::path::PathBuf>) {
        (agent_project::Providers::load().names(), self.local_models())
    }

    /// `/model`: list the models; `/model <n|name>` switches for this session. A provider model
    /// switches the server at once; a local GGUF uses llama-server (restarted if started here).
    async fn model(&mut self, arg: Option<&str>) {
        let (remote, local) = self.model_choices();
        let current = self.model_name();
        let stem = |m: &std::path::PathBuf| m.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let names: Vec<String> = remote.iter().cloned().chain(local.iter().map(stem)).collect();
        let Some(arg) = arg else {
            if names.is_empty() {
                return eprintln!("{}", dim("  no models: add providers.json next to the user config, or set [serve] model (/config user)"));
            }
            for (i, n) in names.iter().enumerate() {
                let mark = if *n == current { green("●") } else { " ".into() };
                let note = match local.get(i.wrapping_sub(remote.len())) {
                    Some(m) if i >= remote.len() => dim(&format!("local {:.1} GB", std::fs::metadata(m).map_or(0.0, |md| md.len() as f64 / 1e9))),
                    _ => dim("provider"),
                };
                eprintln!("  {mark} {} {n} {note}", i + 1);
            }
            return eprintln!("{}", dim("  /model <number or name> switches (providers.json models, then local GGUF)"));
        };
        let picked: Vec<usize> = match arg.parse::<usize>() {
            Ok(n) if (1..=names.len()).contains(&n) => vec![n - 1],
            Ok(_) => vec![],
            Err(_) => match names.iter().position(|n| n.eq_ignore_ascii_case(arg)) {
                Some(i) => vec![i],
                None => (0..names.len()).filter(|&i| names[i].to_lowercase().contains(&arg.to_lowercase())).collect(),
            },
        };
        let [i] = picked.as_slice() else {
            return eprintln!("  {}", red(&format!("{} models match {arg:?}; /model lists them", picked.len())));
        };
        if names[*i] == current {
            return eprintln!("{}", dim("  already the current model"));
        }
        if *i < remote.len() {
            let name = names[*i].clone();
            if !self.project.config.use_provider_model(&agent_project::Providers::load(), &name) {
                return eprintln!("  {}", red(&format!("{name} is not in providers.json")));
            }
            match crate::client(&self.project.config) {
                Ok(c) => self.client = c,
                Err(e) => return eprintln!("  {}", red(&format!("{e:#}"))),
            }
            let up = if self.client.health().await { green("●") } else { red("● unreachable") };
            return eprintln!("  model → {} {up} {}", bold(&name), dim(&format!("(this session; to keep it: model = \"{name}\" with /config user)")));
        }
        // a local GGUF: back to llama-server if a provider was in use
        let new = local[*i - remote.len()].clone();
        if self.project.config.is_openai() {
            let c = &mut self.project.config;
            c.server = "http://127.0.0.1:8080".into();
            c.provider = None;
            c.model = None;
            c.provider_model = None;
            c.api_key_literal = None;
            c.api_key_env = None;
            self.client = Client::new(&c.server);
        }
        self.project.config.serve.model = Some(new);
        eprintln!("  model → {} {}", bold(&self.model_name()), dim("(this session; to keep it, set [serve] model with /config user)"));
        if self.server.is_some() {
            self.stop().await;
            self.serve(false).await;
        } else if self.client.health().await {
            eprintln!("{}", yellow("  the running server was started elsewhere (agent serve): stop it there, then /serve here to load this model"));
        } else {
            eprintln!("{}", dim("  /serve starts it"));
        }
    }

    async fn stop(&mut self) {
        match self.server.take() {
            Some(mut s) => {
                let _ = s.child.kill().await;
                eprintln!("  {} server stopped", dim("●"));
            }
            None => eprintln!("{}", dim("  no server was started by this session (stop it where it was started)")),
        }
    }

    async fn status(&mut self) {
        let up = self.client.health().await;
        let owner = if self.server.is_some() { " (started here)" } else { "" };
        eprintln!("  server   {} {}{owner}", self.project.config.server, if up { green("running") } else { red("stopped") });
        eprintln!("  model    {}", self.model_name());
        let n_ctx = agent_core::Llm::n_ctx(&self.client).await;
        let (limit, compact) = agent_core::limits(&self.project.config, n_ctx);
        eprintln!("  context  {} / {limit} tokens (compacts at {compact}) · {} messages", self.term.ctx, self.history.len());
        eprintln!("  plan     {} · repo map {} · accept-all {}", self.project.config.plan, self.project.config.repo_map, self.term.yes);
        match &self.rc {
            Some(rc) => eprintln!("  rc       {}", rc.status()),
            None => eprintln!("  rc       off (/rc to control this session from a phone)"),
        }
        eprintln!("  verify   {}", self.project.verify_command().unwrap_or_else(|| "(none)".into()));
    }

    fn ask(&mut self, question: &str) {
        if question.is_empty() {
            eprintln!("  usage: /ask <question>");
            return;
        }
        if !self.project.config.cloud {
            eprintln!("{}", dim("  cloud advice is off for this repo: set cloud = true with /config (secrets are removed and you approve every request)"));
            return;
        }
        let req = match agent_core::advisor_request(&self.project, &self.history, question, "the user asks for a second opinion") {
            Ok(r) => r,
            Err(e) => return eprintln!("  {}", red(&e)),
        };
        let Some(answer) = self.consult(&format!("/ask {question}"), &req) else { return };
        eprintln!("{} {}\n{answer}\n", cyan("✦"), bold("Advice from the cloud advisor"));
        // keep it in the conversation so the next task can use it (a conversation needs its system prompt first)
        self.keep(format!("Advice from the cloud advisor on \"{question}\" (it can be wrong):\n{}", agent_core::compact_advice(&answer)));
    }

    /// Keep advice for the next request: in the conversation, or (none yet: it needs its system
    /// prompt first) in front of the next request. Trial: "fix per review" after a fresh start lost it.
    fn keep(&mut self, note: String) {
        if self.history.is_empty() {
            self.carry = Some(match self.carry.take() {
                Some(c) => format!("{c}\n\n{note}"),
                None => note,
            });
        } else {
            self.history.push(Message::user(note));
        }
    }

    /// Show, ask approval, send, and log the exchange like in-task advice (every cloud request is
    /// recorded). The log gets its own session, which /undo and /review skip (it changes no files).
    fn consult(&mut self, label: &str, req: &agent_core::AdvisorRequest) -> Option<String> {
        // the Copilot CLI sometimes wraps its answer in empty <final_answer> tags
        let answer = self.term.advise(req).map(|a| req.outbound.unmask(&a)).map(|a| {
            let kept: Vec<&str> = a.lines().filter(|l| !matches!(l.trim(), "<final_answer>" | "</final_answer>")).collect();
            kept.join("\n").trim().to_string()
        });
        let note = answer.is_none().then(|| "not sent".to_string());
        let logged = self
            .store
            .new_session(&self.project.root, label)
            .and_then(|s| self.store.log(s, &agent_core::Event::Advice { reason: req.reason.clone(), text: answer.clone(), note }));
        if let Err(e) = logged {
            eprintln!("  {}", red(&format!("could not log the exchange: {e:#}")));
        }
        if answer.is_none() {
            eprintln!("{}", dim("  not sent"));
        }
        answer
    }

    async fn review(&mut self) {
        if !self.project.config.cloud {
            eprintln!("{}", dim("  cloud advice is off for this repo: set cloud = true with /config (secrets are removed and you approve every request)"));
            return;
        }
        let (req, task) = match agent_core::review_request(&self.project, &self.store) {
            Ok(r) => r,
            Err(e) => return eprintln!("  {}", dim(&e)),
        };
        let Some(answer) = self.consult("/review", &req) else { return };
        eprintln!("{} {}\n{answer}\n", cyan("✦"), bold("Review from the cloud advisor"));
        // approved: offer the lesson for later tasks (the user decides what the agent keeps)
        if let Some(lesson) = agent_core::review_lesson(&answer) {
            if self.term.confirm(&format!("Save this lesson to .agent/lessons.md?\n  {lesson}\n"), true) {
                match agent_core::lessons::append(&self.project.root, &lesson, &task) {
                    Ok(()) => eprintln!("{}", dim("  saved; similar requests will get it")),
                    Err(e) => eprintln!("  {}", red(&format!("cannot save the lesson: {e}"))),
                }
            }
            return;
        }
        // the reviewer's own fix: shown as diffs, applied only when the user agrees
        let edits = agent_core::review_edits(&answer);
        if !edits.is_empty() {
            match agent_core::plan_edits(&self.project, &edits) {
                Err(e) => eprintln!("  {}", yellow(&format!("the reviewer's edits cannot be applied as written: {e}"))),
                Ok(plans) => {
                    for pl in &plans {
                        eprint!("{}{}", ui::result_block(&pl.rel, 1, dim), ui::diff_block(&pl.diff(), 40));
                    }
                    if self.term.confirm(&format!("Apply the reviewer's {} edit(s)? (/undo reverts them)", edits.len()), true) {
                        match agent_core::apply_planned(&self.project, &self.store, &plans) {
                            Ok(files) => {
                                eprintln!("{} {}", green("✓"), dim(&format!("applied to {}", files.join(", "))));
                                self.verify().await;
                                eprintln!("{}", dim("  /review again to check it (an approval offers a lesson)"));
                                return;
                            }
                            Err(e) => eprintln!("  {}", red(&format!("stopped: {e}"))),
                        }
                    }
                }
            }
        }
        // like /ask: the next request ("fix what the review found") can use it
        self.keep(format!("Review of the last change by the cloud advisor (it can be wrong):\n{answer}"));
    }

    /// Run the project's verify command and show the result.
    async fn verify(&mut self) {
        let Some(cmd) = self.project.verify_command() else { return eprintln!("{}", dim("  no verify command configured: check the change yourself")) };
        let Ok(ctx) =
            agent_tools::Ctx::new(&self.project.root, self.project.bash(), std::time::Duration::from_secs(self.project.config.run_timeout_secs), 4000)
        else {
            return;
        };
        let out = agent_tools::execute(&agent_core::ToolCall::Run { command: cmd.clone() }, &ctx, &CancellationToken::new()).await;
        if out.is_error {
            eprint!("{} verify `{cmd}`\n{}", red("✗"), ui::result_block(&out.text, 12, red));
        } else {
            eprintln!("{} {}", green("✓"), dim(&format!("verify `{cmd}`")));
        }
    }

    fn reload(&mut self) {
        match Project::open(&self.project.root) {
            Ok(mut p) => {
                let old = &self.project.config;
                p.config.read_all |= old.read_all;
                let changed_server =
                    (&p.config.server, &p.config.model, &p.config.api_key_env, p.config.provider) != (&old.server, &old.model, &old.api_key_env, old.provider);
                if p.config.accept_all != old.accept_all {
                    self.term.yes = p.config.accept_all;
                }
                self.project = p;
                self.term.advisors = self.project.config.advisors();
                if changed_server {
                    match crate::client(&self.project.config) {
                        Ok(c) => self.client = c,
                        Err(e) => eprintln!("  {}", red(&format!("{e:#}"))),
                    }
                }
                // the system prompt is built once per conversation; settings apply fully after /clear
                eprintln!("{}", dim("  config reloaded (use /clear to rebuild the prompt)"));
            }
            Err(e) => eprintln!("  {}", red(&format!("{e:#}"))),
        }
    }

    async fn command(&mut self, line: &str) -> bool {
        let mut parts = line.split_whitespace();
        let cmd = parts.next().unwrap_or("");
        let arg = parts.next();
        match cmd {
            "/exit" | "/quit" => return false,
            "/help" => eprintln!("{HELP}"),
            "/serve" => self.serve(arg == Some("force")).await,
            "/stop" => self.stop().await,
            "/model" => self.model(arg).await,
            "/status" => self.status().await,
            "/rc" => self.rc_command(arg).await,
            "/clear" => {
                self.history.clear();
                self.carry = None;
                self.term.ctx = 0;
                eprintln!("{}", dim("  new conversation"));
            }
            "/accept-all" => {
                match arg {
                    Some("on") | Some("true") => self.term.yes = true,
                    Some("off") | Some("false") => self.term.yes = false,
                    _ => {}
                }
                if arg.is_some_and(|a| !matches!(a, "on" | "true" | "off" | "false")) {
                    eprintln!("  usage: /accept-all [on|off]");
                } else {
                    let state = if self.term.yes { yellow("on: commands run without asking") } else { "off: commands need your approval".into() };
                    eprintln!("  accept-all {state}");
                }
            }
            "/plan" => {
                self.project.config.plan = matches!(arg, Some("on") | Some("true"));
                if matches!(arg, Some("off") | Some("false")) {
                    self.project.config.auto_plan = false;
                }
                if matches!(arg, Some("auto")) {
                    self.project.config.auto_plan = true;
                }
                if arg.is_some_and(|a| !matches!(a, "on" | "true" | "off" | "false" | "auto")) {
                    eprintln!("  usage: /plan [on|off|auto]");
                } else {
                    let state = if self.project.config.plan {
                        "on"
                    } else if self.project.config.auto_plan {
                        "auto"
                    } else {
                        "off"
                    };
                    eprintln!("{}", dim(&format!("  plan {state}")));
                }
            }
            "/config" => {
                if let Err(e) = crate::config(&self.project.root, arg == Some("user"), false, false) {
                    eprintln!("  {}", red(&format!("{e:#}")));
                }
                self.reload();
            }
            "/ask" => self.ask(line.trim_start_matches("/ask").trim()),
            "/bash" => self.bash(line.trim_start_matches("/bash").trim()).await,
            "/review" => self.review().await,
            "/lessons" => {
                let all = agent_core::lessons::load(&self.project.root);
                if all.is_empty() {
                    eprintln!("{}", dim("  no lessons yet: an approving /review (LGTM) offers one to save"));
                }
                for l in &all {
                    eprintln!("  - {l}");
                }
                eprintln!(
                    "{}",
                    dim(&format!(
                        "  {} (edit freely; each request gets up to {} that share words with it)",
                        agent_core::lessons::path(&self.project.root).display(),
                        agent_core::lessons::MAX_PER_TASK
                    ))
                );
            }
            "/skills" => {
                let skills = crate::skills::discover(&self.project.root);
                if skills.is_empty() {
                    eprintln!("{}", dim("  no skills: add .claude/skills/<name>/SKILL.md or .claude/commands/<name>.md (here or in ~/.claude)"));
                }
                for s in skills {
                    // Claude descriptions are written for a model and can run to a paragraph
                    let d: String = s.description.chars().take(100).collect();
                    let more = if s.description.chars().count() > 100 { "…" } else { "" };
                    eprintln!("  {} {}", cyan(&format!("/{}", s.name)), dim(&format!("{d}{more}")));
                }
            }
            "/undo" => {
                if self.term.confirm("Undo the last task's file changes?", false) {
                    if let Err(e) = crate::undo(&self.project, true) {
                        eprintln!("  {}", red(&format!("{e:#}")));
                    }
                }
            }
            _ => eprintln!("  unknown command {cmd}; /help lists them"),
        }
        true
    }

    async fn task(&mut self, text: &str, remote: bool) {
        if !self.client.health().await {
            let hint = if self.client.is_openai() { "check server, model and api_key_env (/config)" } else { "start it with /serve" };
            eprintln!("  {} model server is not reachable; {hint}", red("●"));
            return;
        }
        let token = CancellationToken::new();
        self.running.store(true, Ordering::SeqCst);
        *self.current.lock().unwrap() = Some(token.clone());
        let text = match self.carry.take() {
            Some(c) => format!("{c}\n\n{text}"),
            None => text.to_string(),
        };
        let r = match self.rc.clone() {
            Some(rc) => {
                let mut ui = crate::remote::RemoteUi { term: &mut self.term, rc, remote_task: remote };
                agent_core::run_in(&self.client, &self.project, &self.store, &mut ui, &mut self.history, &text, &token).await
            }
            None => agent_core::run_in(&self.client, &self.project, &self.store, &mut self.term, &mut self.history, &text, &token).await,
        };
        self.running.store(false, Ordering::SeqCst);
        *self.current.lock().unwrap() = None;
        // the phone's single Send/Stop button needs to know the task ended, however it ended
        if let Some(rc) = &self.rc {
            let outcome = match &r {
                Ok((_, Outcome::Done(_))) => "done",
                Ok((_, Outcome::Failed(_))) => "failed",
                Ok((_, Outcome::Cancelled)) => "cancelled",
                Err(_) => "error",
            };
            rc.publish(&serde_json::json!({ "kind": "idle", "outcome": outcome }));
        }
        match r {
            Ok((_, Outcome::Cancelled)) => eprintln!("\n  {}\n", yellow("cancelled")),
            Ok((_, Outcome::Failed(reason))) if reason.contains("context budget") => {
                eprintln!("  {}", dim("the conversation is full: /clear starts a new one"))
            }
            Ok(_) => {}
            Err(e) => eprintln!("  {}", red(&format!("{e:#}"))),
        }
    }

    async fn bash(&mut self, command: &str) {
        if command.is_empty() {
            eprintln!("  usage: /bash <command>");
            return;
        }
        let call = agent_core::ToolCall::Run { command: command.to_string() };
        let mut allow = self.project.config.allow.clone();
        allow.extend(self.project.verify_command());
        if !agent_core::is_allowed(command, &allow) && !self.term.approve(&call) {
            eprintln!("  {}", yellow("command denied"));
            return;
        }
        let cfg = &self.project.config;
        let ctx = match agent_tools::Ctx::new_with_read_roots(
            &self.project.root,
            &cfg.read_only_dirs,
            cfg.read_all,
            self.project.bash(),
            std::time::Duration::from_secs(cfg.run_timeout_secs),
            4000,
        ) {
            Ok(ctx) => ctx,
            Err(e) => return eprintln!("  {}", red(&format!("{e:#}"))),
        };
        let token = CancellationToken::new();
        self.running.store(true, Ordering::SeqCst);
        *self.current.lock().unwrap() = Some(token.clone());
        self.term.busy(Some(&format!("Running {command}")));
        let out = agent_tools::execute(&call, &ctx, &token).await;
        self.running.store(false, Ordering::SeqCst);
        self.term.busy(None);
        *self.current.lock().unwrap() = None;
        let output = out.text.trim_end();
        eprintln!("{}", if out.is_error { red(output) } else { dim(output) });
        self.keep(format!("Direct bash command: {command}\nOutput:\n{}", agent_tools::truncate(output, 1600)));
    }
}

pub async fn run(project: Project) -> Result<()> {
    ui::init();
    let client = crate::client(&project.config)?;
    let current: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));
    let running = Arc::new(AtomicBool::new(false));
    let (remote_tx, mut remote_rx) = tokio::sync::mpsc::unbounded_channel::<agent_rc::Command>();
    let mut repl = Repl {
        store: Store::open(&Store::default_path())?,
        client,
        project,
        server: None,
        history: Vec::new(),
        term: Term::new(false),
        carry: None,
        current: current.clone(),
        rc: None,
        remote_tx,
        running: running.clone(),
    };
    repl.term.advisors = repl.project.config.advisors();
    repl.term.yes = repl.project.config.accept_all;
    let up = repl.client.health().await;
    repl.banner(up).await;
    if !up && repl.client.is_openai() {
        eprintln!("  {}\n", yellow(&format!("cannot reach {}: check server, model and api_key_env", repl.project.config.server)));
    } else if !up {
        match server::command(&repl.project) {
            Ok(_) if confirm("Model server is not running. Start it now?") => repl.serve(false).await,
            Ok(_) => {}
            Err(e) => eprintln!("  {}\n  {}\n", yellow(&format!("{e:#}")), dim("then /serve")),
        }
    }

    // Ctrl+C cancels the running task instead of killing the program (the server has its own process group)
    let c = current.clone();
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            match c.lock().unwrap().as_ref() {
                Some(t) => t.cancel(),
                None => eprint!("\n{}\n{}", dim("  (type /exit to quit)"), bold("> ")),
            }
        }
    });

    // A single reader owns stdin. Lines typed while the agent runs queue for the next task;
    // approval answers are routed separately so the reader and approval prompt never race.
    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
    let (approval_tx, approval_rx) = std::sync::mpsc::channel::<String>();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
    let approval_mode = Arc::new(std::sync::atomic::AtomicBool::new(false));
    repl.term.set_input(ui::ApprovalInput { mode: approval_mode.clone(), approvals: Arc::new(Mutex::new(approval_rx)), prompts: line_tx.clone() });
    let root = repl.project.root.clone();
    let running_input = running.clone();
    std::thread::spawn(move || {
        let mut input_reader = Input::new();
        loop {
            let skills = crate::skills::discover(&root);
            input_reader.set_commands(&skills);
            let Some(line) = input_reader.read() else {
                let _ = line_tx.send(None);
                break;
            };
            if approval_mode.load(std::sync::atomic::Ordering::SeqCst) {
                if approval_tx.send(line).is_err() {
                    break;
                }
            } else {
                let task_running = running_input.load(Ordering::SeqCst);
                let pause_after = !task_running && line.split_whitespace().next() == Some("/config");
                if task_running {
                    if line.split_whitespace().next() == Some("/config") {
                        eprintln!("{}", dim("  /config cannot be queued while a task is running; enter it again after the task"));
                        continue;
                    }
                    eprintln!("{}", dim("  prompt queued for after the current task"));
                }
                if line_tx.send(Some(line)).is_err() {
                    break;
                }
                // These commands use stdin themselves or open an editor, so let them own the console.
                if pause_after && resume_rx.recv().is_err() {
                    break;
                }
            }
        }
    });
    loop {
        let rc_now = repl.rc.clone();
        let input = tokio::select! {
            // biased: a branch that returned Ready is always the one taken, so a task popped from
            // the phone's queue is never dropped
            biased;
            line = line_rx.recv() => {
                match line {
                    Some(Some(l)) => l,
                    _ => break,
                }
            }
            Some(cmd) = remote_rx.recv() => {
                let name = match cmd {
                    agent_rc::Command::Model(name) => name,
                    agent_rc::Command::Paired => {
                        // the QR code is used up: remove the page that shows it
                        let _ = std::fs::remove_file(crate::remote::qr_path());
                        eprintln!("\n  {} {}", green("●"), dim("phone paired: the QR code no longer works (/rc stop, then /rc, for another phone)"));
                        eprint!("{}", bold("> "));
                        let _ = std::io::stderr().flush();
                        continue;
                    }
                };
                eprintln!("\n  {} {}", cyan("◆"), bold(&format!("phone: switch model to {name}")));
                repl.model(Some(&name)).await;
                repl.publish_models();
                eprint!("{}", bold("> "));
                let _ = std::io::stderr().flush();
                continue;
            }
            task = async { match &rc_now { Some(rc) => rc.next_task().await, None => std::future::pending().await } } => {
                eprintln!("\n  {} {}", cyan("◆"), bold(&format!("from the phone: {task}")));
                repl.task(&task, true).await;
                eprint!("{}", bold("> "));
                let _ = std::io::stderr().flush();
                continue;
            }
        };
        let input = input.trim();
        if input.is_empty() {
            continue;
        }
        let skills = crate::skills::discover(&repl.project.root);
        let (word, args) = input.split_once(char::is_whitespace).map_or((input, ""), |(w, a)| (w, a.trim()));
        let pause_input = matches!(word, "/config" | "/undo");
        // built-in commands win over skills with the same name
        let skill = (!COMMANDS.contains(&word)).then(|| skills.iter().find(|s| word.strip_prefix('/') == Some(s.name.as_str()))).flatten();
        if let Some(s) = skill {
            if s.name == "read-all" {
                repl.project.config.read_all = true;
                repl.keep("read_all is enabled for this session. Read commands may open any path on the project drive; writes remain project-only, and blocked secrets stay inaccessible.".into());
                eprintln!("{}", dim("  read-all enabled for this session (same drive; secret files remain blocked)"));
            } else {
                match crate::skills::task(s, args) {
                    Ok(text) => {
                        eprintln!("{}", dim(&format!("  · skill {} ({})", s.name, s.dir.display())));
                        repl.task(&text, false).await;
                    }
                    Err(e) => eprintln!("  {}", red(&e)),
                }
            }
        } else if input.starts_with('/') {
            if !repl.command(input).await {
                break;
            }
        } else {
            repl.task(input, false).await;
        }
        if pause_input {
            let _ = resume_tx.send(());
        }
    }
    repl.stop_quietly().await;
    Ok(())
}

impl Repl {
    /// `/rc`: start remote control (or show it), `/rc stop` to end it. A new token every start.
    async fn rc_command(&mut self, arg: Option<&str>) {
        if arg == Some("stop") {
            match self.rc.take() {
                Some(rc) => {
                    rc.publish_transient(&serde_json::json!({ "kind": "rc_stopped" }));
                    rc.stop();
                    let _ = std::fs::remove_file(crate::remote::qr_path());
                    eprintln!("  {} remote control stopped: the link no longer works", dim("●"));
                }
                None => eprintln!("{}", dim("  remote control is not running")),
            }
            return;
        }
        if let Some(rc) = &self.rc {
            eprintln!("  {} remote control: {}", green("●"), rc.status());
            if rc.paired() {
                eprintln!("  {}", dim("the QR code was used by the paired phone; /rc stop, then /rc, for a new one"));
            } else {
                eprintln!("  {}", dim(&format!("link: {}", rc.link)));
                let _ = crate::remote::open_in_browser(&crate::remote::qr_path());
            }
            return;
        }
        let Some(relay) = arg.map(str::to_string).or_else(|| self.project.config.rc_relay.clone()) else {
            return eprintln!("  {}", yellow("no relay: run /rc https://<your relay> or set rc_relay with /config user (see README: Remote control)"));
        };
        let cur = self.current.clone();
        let on_cancel = move || {
            if let Some(t) = cur.lock().unwrap().as_ref() {
                t.cancel();
            }
        };
        let (rc, mut rx) = match agent_rc::Rc::start(&relay, &self.project.config.rc_stun, on_cancel).await {
            Ok(r) => r,
            Err(e) => return eprintln!("  {}", red(&format!("{e:#}"))),
        };
        let tx = self.remote_tx.clone();
        tokio::spawn(async move {
            while let Some(c) = rx.recv().await {
                if tx.send(c).is_err() {
                    break;
                }
            }
        });
        let qr = crate::remote::qr_path();
        match agent_rc::qr_page(&rc.link).map(|page| std::fs::write(&qr, page)) {
            Ok(Ok(())) => {
                if let Err(e) = crate::remote::open_in_browser(&qr) {
                    eprintln!("  {}", yellow(&format!("cannot open the browser ({e}); open {} yourself", qr.display())));
                }
            }
            Ok(Err(e)) => eprintln!("  {}", red(&format!("cannot write {}: {e}", qr.display()))),
            Err(e) => eprintln!("  {}", red(&format!("{e:#}"))),
        }
        eprintln!("  {} remote control on: scan the QR code in your browser with the phone", green("●"));
        eprintln!("  {}", dim(&format!("link (one phone, once; /rc stop ends it): {}", rc.link)));
        self.rc = Some(Arc::new(rc));
        self.publish_models();
    }

    /// The models the phone may pick from (the `/model` list) and the current one.
    fn publish_models(&self) {
        let Some(rc) = &self.rc else { return };
        let (remote, local) = self.model_choices();
        let items: Vec<String> = remote.into_iter().chain(local.iter().filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))).collect();
        rc.set_models(&items, &self.model_name());
    }

    async fn stop_quietly(&mut self) {
        if let Some(rc) = self.rc.take() {
            rc.stop();
            let _ = std::fs::remove_file(crate::remote::qr_path());
        }
        if let Some(mut s) = self.server.take() {
            let _ = s.child.kill().await;
            eprintln!("{}", dim("  llama-server stopped"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_chat_models() {
        let d = std::env::temp_dir().join(format!("agent-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["Qwen3.5-4B-Q4.gguf", "Qwen3-Embedding-0.6B-Q8_0.gguf", "mmproj-x.gguf", "a-3B-Q8_0.GGUF", "notes.txt"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let names: Vec<String> = chat_models(&d).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["Qwen3.5-4B-Q4.gguf", "a-3B-Q8_0.GGUF"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn completes_slash_commands_only_in_the_first_word() {
        let h = Hints { commands: ["/review", "/serve", "/skills", "/fix-issue"].map(String::from).to_vec() };
        assert_eq!(h.matches("/s", 2), ["/serve", "/skills"]);
        assert_eq!(h.matches("/fi", 3), ["/fix-issue"]);
        assert!(h.matches("/serve force", 12).is_empty(), "arguments are not completed");
        assert!(h.matches("fix the bug", 3).is_empty(), "plain requests are not completed");
        assert_eq!(h.matches("/", 1).len(), 4, "a lone / lists everything");
    }
}
