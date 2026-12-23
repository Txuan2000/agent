//! Console rendering of agent events (Claude Code-like): `● tool(args)` then `⎿ result`.

use agent_core::{AdvisorRequest, Delta, Event, ToolCall, Ui};
use std::io::{BufRead, IsTerminal, Write};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static COLOR: OnceLock<bool> = OnceLock::new();

/// Decide on colors once; enables ANSI escapes on the Windows console.
pub fn init() {
    // mintty (Git Bash) is not a Windows console but understands ANSI natively
    let on = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none() && (enable_vt() || std::env::var_os("MSYSTEM").is_some());
    let _ = COLOR.set(on);
}

#[cfg(windows)]
fn enable_vt() -> bool {
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
    };
    // SAFETY: console mode calls on the process's own std handles; failures just mean no colors.
    unsafe {
        [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].iter().all(|&h| {
            let handle = GetStdHandle(h);
            let mut mode = 0;
            GetConsoleMode(handle, &mut mode) != 0 && SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
        })
    }
}

#[cfg(not(windows))]
fn enable_vt() -> bool {
    true
}

/// stdin is a real console (line editing possible). False for pipes and for mintty's pty,
/// which a native Windows program sees as a pipe.
#[cfg(windows)]
pub fn stdin_is_console() -> bool {
    use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE};
    let mut mode = 0;
    // SAFETY: querying the mode of our own stdin handle
    unsafe { GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &mut mode) != 0 }
}

#[cfg(not(windows))]
pub fn stdin_is_console() -> bool {
    std::io::stdin().is_terminal()
}

/// True on an interactive terminal (colors, spinner); false when piped.
pub fn interactive() -> bool {
    *COLOR.get().unwrap_or(&false)
}

/// `⠋ Thinking… 3s` on one line, redrawn by a thread until stopped; the line is erased on stop.
struct Spinner {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Spinner {
    fn start(label: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let t = Instant::now();
            let mut i = 0;
            while !flag.load(Ordering::Relaxed) {
                eprint!("\r{} {}", cyan(FRAMES[i % FRAMES.len()]), dim(&format!("{label}… {}s  (Ctrl+C to cancel)", t.elapsed().as_secs())));
                let _ = std::io::stderr().flush();
                i += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
        });
        Self { stop, thread }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.join();
    }
}

fn paint(code: &str, s: &str) -> String {
    if *COLOR.get().unwrap_or(&false) { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
}
pub fn dim(s: &str) -> String {
    paint("2", s)
}
pub fn bold(s: &str) -> String {
    paint("1", s)
}
pub fn red(s: &str) -> String {
    paint("31", s)
}
pub fn green(s: &str) -> String {
    paint("32", s)
}
pub fn yellow(s: &str) -> String {
    paint("33", s)
}
pub fn cyan(s: &str) -> String {
    paint("36", s)
}

/// First `n` lines, indented under a `⎿`, with a "+N lines" note.
pub fn result_block(s: &str, n: usize, color: fn(&str) -> String) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let mut out = String::new();
    for (i, l) in lines.iter().take(n).enumerate() {
        let lead = if i == 0 { "  ⎿  " } else { "     " };
        out.push_str(&format!("{lead}{}\n", color(l)));
    }
    if lines.len() > n {
        out.push_str(&format!("     {}\n", dim(&format!("… +{} lines", lines.len() - n))));
    }
    out
}

pub fn diff_block(diff: &str, n: usize) -> String {
    let lines: Vec<&str> = diff.lines().filter(|l| !l.starts_with("---") && !l.starts_with("+++")).collect();
    let mut out = String::new();
    for l in lines.iter().take(n) {
        let colored = match l.chars().next() {
            Some('+') => green(l),
            Some('-') => red(l),
            Some('@') => cyan(l),
            _ => dim(l),
        };
        out.push_str(&format!("     {colored}\n"));
    }
    if lines.len() > n {
        out.push_str(&format!("     {}\n", dim(&format!("… +{} lines", lines.len() - n))));
    }
    out
}

/// Short, human form of a tool call: `search("fn main")`, `read_file(src/a.rs:10-40)`.
pub fn call_label(call: &ToolCall) -> String {
    let arg = match call {
        ToolCall::Search { pattern, glob, .. } => match glob {
            Some(g) => format!("{pattern:?} in {g}"),
            None => format!("{pattern:?}"),
        },
        ToolCall::ReadFile { path, start, end } => match (start, end) {
            (None, None) => path.clone(),
            (s, e) => format!("{path}:{}-{}", s.unwrap_or(1), e.map_or(String::new(), |e| e.to_string())),
        },
        ToolCall::Edit { path, search, .. } => {
            if search.is_empty() {
                format!("{path} (new file)")
            } else {
                path.clone()
            }
        }
        ToolCall::Run { command } => command.clone(),
        ToolCall::Read { command } => command.clone(),
        ToolCall::Done { .. } => String::new(),
        ToolCall::Code { script } => format!("{} calls", script.lines().filter(|l| l.contains("repo.") || l.contains("edit.")).count()),
        ToolCall::GitStatus { .. } => String::new(),
        ToolCall::GitDiff { path } => path.clone().unwrap_or_default(),
    };
    let arg: String = arg.chars().take(120).collect();
    format!("{}({arg})", call.name())
}

pub struct Term {
    pub yes: bool,
    /// Command that answers advisor questions; the prompt is appended as the last argument.
    /// Advisors to try in order: (label, command).
    pub advisors: Vec<(String, Vec<String>)>,
    reasoning: bool,
    /// Tokens in the context after the last model turn.
    pub ctx: u32,
    spinner: Option<Spinner>,
    /// Files changed and the last verification result in the current task, for the closing status.
    edited: Vec<String>,
    verified: Option<bool>,
    input: Option<ApprovalInput>,
}

#[derive(Clone)]
pub struct ApprovalInput {
    pub mode: Arc<AtomicBool>,
    pub approvals: Arc<Mutex<std::sync::mpsc::Receiver<String>>>,
    pub prompts: tokio::sync::mpsc::UnboundedSender<Option<String>>,
}

/// Closing status of a task, so the user knows whether to step in: eval showed the 4B model often
/// calls done without changing anything, or gets stuck after leaving files half-edited.
fn footer(edited: &[String], verified: Option<bool>, failed: Option<&str>) -> String {
    let files = edited.join(", ");
    let undo = "/undo (or `agent undo`) reverts";
    match failed {
        None if edited.is_empty() => {
            yellow("⚠ No file was changed. If you expected a change, name the file or function in the request, or /ask for a second opinion.")
        }
        None if verified == Some(true) => format!("{} {}", green("✓"), dim(&format!("changed {files} · verify passed · {undo}"))),
        None => yellow(&format!("⚠ changed {files} without automatic verification (no verify command): review the diff above · {undo}")),
        Some(reason) => {
            let mut s = red(&format!("✗ {reason}"));
            if !edited.is_empty() {
                s.push_str(&format!("\n{}", yellow(&format!("⚠ {files} stay changed: review them, or {undo}"))));
            }
            if reason.starts_with("stuck") || reason.starts_with("turn limit") {
                s.push_str(&format!("\n{}", dim("The model went in circles. Try naming the file or function, splitting the task, or /ask.")));
            }
            s
        }
    }
}

impl Term {
    pub fn new(yes: bool) -> Self {
        Self {
            yes,
            advisors: agent_project::Config::default().advisors(),
            reasoning: false,
            ctx: 0,
            spinner: None,
            edited: Vec::new(),
            verified: None,
            input: None,
        }
    }

    pub fn set_input(&mut self, input: ApprovalInput) {
        self.input = Some(input);
    }

    pub fn confirm(&mut self, question: &str, default_yes: bool) -> bool {
        self.quiet();
        let options = if default_yes { "[Y/n]" } else { "[y/N]" };
        eprint!("{} {} {} ", yellow("?"), bold(question), dim(options));
        let _ = std::io::stderr().flush();
        if let Some(input) = self.input.clone() {
            input.mode.store(true, Ordering::SeqCst);
            let answer = loop {
                let Ok(line) = input.approvals.lock().unwrap().recv() else { break default_yes };
                match line.trim().to_lowercase().as_str() {
                    "y" | "yes" => break true,
                    "n" | "no" | "" => break default_yes,
                    _ => {
                        if line.split_whitespace().next() == Some("/config") {
                            eprintln!("  {}", dim("/config cannot be queued while a task is running; try again after it finishes"));
                        } else {
                            let _ = input.prompts.send(Some(line));
                            eprintln!("  {}", dim("prompt queued; answer this question with y or n"));
                        }
                        eprint!("{} {} {} ", yellow("?"), bold(question), dim(options));
                        let _ = std::io::stderr().flush();
                    }
                }
            };
            input.mode.store(false, Ordering::SeqCst);
            answer
        } else {
            let mut line = String::new();
            if std::io::stdin().lock().read_line(&mut line).is_err() {
                return false;
            }
            match line.trim().to_lowercase().as_str() {
                "y" | "yes" => true,
                "n" | "no" | "" => default_yes,
                _ => false,
            }
        }
    }

    /// Must run before anything is printed, or the spinner thread and the output interleave.
    fn quiet(&mut self) {
        if let Some(s) = self.spinner.take() {
            s.stop();
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        self.quiet();
    }
}

impl Ui for Term {
    fn event(&mut self, e: &Event) {
        self.quiet();
        if self.reasoning {
            eprintln!();
            self.reasoning = false;
        }
        match e {
            Event::Start { .. } => {
                self.edited.clear();
                self.verified = None;
            }
            Event::Llm { phase, timings: t } => {
                self.ctx = t.context_tokens();
                eprintln!(
                    "{}",
                    dim(&format!(
                        "  · {phase} {:.1}s · {} new + {} cached tok · {} out · ctx {}",
                        (t.prompt_ms + t.predicted_ms) / 1000.0,
                        t.prompt_n,
                        t.cache_n,
                        t.predicted_n,
                        t.context_tokens()
                    ))
                )
            }
            Event::Advice { text: Some(t), .. } => {
                eprint!("{} {}\n{}", cyan("✦"), bold("Advice from the cloud advisor"), result_block(t, 30, |s| s.to_string()))
            }
            Event::Advice { note: Some(n), .. } => eprintln!("{}", dim(&format!("  advisor: {n}"))),
            Event::Advice { .. } => {}
            Event::Lessons { lessons } => eprintln!("{}", dim(&format!("  · {} lesson(s) from .agent/lessons.md apply to this request", lessons.len()))),
            Event::Retrieved { keywords, files } => {
                eprintln!("{}", dim(&format!("  · search terms: {} → {}", keywords.join(", "), files.join(", "))))
            }
            Event::Compacted { tokens_before, .. } => {
                eprintln!("{}", dim(&format!("  ✻ Compacted the conversation (~{tokens_before} tokens) into a summary to free the context")))
            }
            Event::Plan { text } => eprint!("{}\n{}", bold("● Plan"), result_block(text, 20, dim)),
            Event::Progress { steps } => {
                eprintln!("{}\n{}", bold("  Task progress"), dim(&steps.iter().map(|s| format!("    {s}")).collect::<Vec<_>>().join("\n")))
            }
            Event::ToolCall { call: ToolCall::Done { .. } } => {}
            Event::ToolCall { call } => eprintln!("{} {}", cyan("●"), bold(&call_label(call))),
            Event::Denied { .. } => eprint!("{}", result_block("denied", 1, yellow)),
            Event::ToolResult { tool: "edit", is_error: false, .. } => {} // the diff is shown by Edited
            Event::ToolResult { text, is_error: true, .. } => eprint!("{}", result_block(text, 8, red)),
            Event::ToolResult { text, .. } => eprint!("{}", result_block(text, 6, dim)),
            Event::Edited { path, diff, .. } => {
                if !self.edited.contains(path) {
                    self.edited.push(path.clone());
                }
                eprint!("{}{}", result_block(&format!("edited {path}"), 1, dim), diff_block(diff, 30))
            }
            Event::Verify { command, ok, output } => {
                self.verified = Some(*ok);
                if *ok {
                    eprintln!("{} {}", green("✓"), dim(&format!("verify `{command}`")))
                } else {
                    eprint!("{} verify `{command}`\n{}", red("✗"), result_block(output, 12, red))
                }
            }
            Event::Done { summary } => eprintln!("\n{summary}\n\n{}\n", footer(&self.edited, self.verified, None)),
            Event::Failed { reason } => eprintln!("\n{}\n", footer(&self.edited, self.verified, Some(reason))),
        }
    }

    fn busy(&mut self, what: Option<&str>) {
        self.quiet();
        if let (Some(label), true) = (what, interactive()) {
            self.spinner = Some(Spinner::start(label.chars().take(60).collect()));
        }
    }

    fn delta(&mut self, d: Delta<'_>) {
        if let Delta::Reasoning(s) = d {
            self.quiet();
            if !self.reasoning {
                eprint!("{}", dim("  ✻ "));
                self.reasoning = true;
            }
            eprint!("{}", dim(s));
        }
    }

    /// Shows exactly what would be sent and sends only on an explicit "y". `yes` (auto-approve
    /// for commands) deliberately does not apply here.
    fn advise(&mut self, req: &AdvisorRequest) -> Option<String> {
        self.quiet();
        let o = &req.outbound;
        let reason = req.reason.lines().next().unwrap_or("");
        let Some((first, _)) = self.advisors.first() else {
            eprintln!("{}", red("  no advisor CLI found (claude, codex, agy or copilot on PATH), or set advisor_cmd"));
            return None;
        };
        let who = first.clone();
        let fallback: Vec<&str> = self.advisors.iter().skip(1).map(|(l, _)| l.as_str()).collect();
        eprintln!("\n{} {}", yellow("●"), bold(&format!("The agent wants to ask {who}: {reason}")));
        if !fallback.is_empty() {
            eprintln!("  {}", dim(&format!("if {who} fails: {}", fallback.join(", then "))));
        }
        eprintln!("  {}", dim(&format!("{} secret(s) removed, {} term(s) masked. Exactly this text would be sent:", o.redactions, o.masked.len())));
        for l in o.text.lines() {
            eprintln!("  {} {l}", dim("│"));
        }
        if !self.confirm(&format!("Send it to {who}?"), false) {
            return None;
        }
        self.send_advice(&o.text)
    }

    fn approve(&mut self, call: &ToolCall) -> bool {
        self.quiet();
        if self.yes {
            return true;
        }
        let ToolCall::Run { command } = call else { return true };
        self.confirm(&format!("Allow `{command}`?"), false)
    }
}

/// Run `cmd args.. prompt` and return stdout; killed after `limit`.
fn run_with_timeout(cmd: &str, args: &[String], prompt: &str, limit: Duration) -> Result<String, String> {
    // The advisor (e.g. Copilot CLI) is an agent with file and shell tools of its own. Run it in an
    // empty folder and without secret-named variables, so the cleaned prompt is all it can see.
    let sandbox = agent_core::Store::default_path().with_file_name("advisor-sandbox");
    let _ = std::fs::remove_dir_all(&sandbox);
    std::fs::create_dir_all(&sandbox).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(cmd);
    command.current_dir(&sandbox);
    for (k, _) in std::env::vars() {
        // each CLI's own login key is what it authenticates with, not data for the model
        let login = matches!(
            k.as_str(),
            "GH_TOKEN"
                | "GITHUB_TOKEN"
                | "COPILOT_GITHUB_TOKEN"
                | "ANTHROPIC_API_KEY"
                | "CLAUDE_CODE_OAUTH_TOKEN"
                | "OPENAI_API_KEY"
                | "CODEX_API_KEY"
                | "GEMINI_API_KEY"
                | "GOOGLE_API_KEY"
        );
        if agent_core::outbound::is_secret_name(&k) && !login {
            command.env_remove(&k);
        }
    }
    let mut child = command
        .args(args)
        .arg(prompt)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{cmd}: {e} (install and log in with `{cmd}`, or set advisor_cmd)"))?;
    let t = Instant::now();
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            let out = child.wait_with_output().map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!("{cmd} exited with {}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
            }
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        if t.elapsed() > limit {
            let _ = child.kill();
            return Err(format!("no answer after {}s", limit.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_blocks() {
        assert_eq!(call_label(&ToolCall::Search { pattern: "fn main".into(), glob: Some("*.rs".into()), files_only: false }), r#"search("fn main" in *.rs)"#);
        assert_eq!(call_label(&ToolCall::ReadFile { path: "a.rs".into(), start: Some(10), end: Some(40) }), "read_file(a.rs:10-40)");
        assert_eq!(call_label(&ToolCall::Edit { path: "n.rs".into(), search: String::new(), replace: "x".into() }), "edit(n.rs (new file))");
        // colors are off in tests (not initialised)
        assert_eq!(result_block("a\nb\nc", 2, dim), "  ⎿  a\n     b\n     … +1 lines\n");
        assert_eq!(diff_block("--- f\n+++ f\n@@ -1 +1 @@\n-x\n+y\n", 10), "     @@ -1 +1 @@\n     -x\n     +y\n");
    }

    #[test]
    fn closing_status_tells_when_to_step_in() {
        let ab = ["a.rs".to_string(), "b.rs".to_string()];
        assert!(footer(&[], None, None).starts_with("⚠ No file was changed."));
        assert_eq!(footer(&ab, Some(true), None), "✓ changed a.rs, b.rs · verify passed · /undo (or `agent undo`) reverts");
        assert!(footer(&ab[..1], None, None).starts_with("⚠ changed a.rs without automatic verification"));
        let f = footer(&ab[..1], Some(false), Some("stuck: made the same edit call 4 times"));
        let lines: Vec<&str> = f.lines().collect();
        assert_eq!(lines[0], "✗ stuck: made the same edit call 4 times");
        assert!(lines[1].starts_with("⚠ a.rs stay changed"), "{f}");
        assert!(lines[2].starts_with("The model went in circles."), "{f}");
        assert_eq!(footer(&[], None, Some("cancelled by user")), "✗ cancelled by user");
    }
}

impl Term {
    /// Sends an already-approved, cleaned question to the advisors in priority order (the next
    /// one only if the previous could not answer).
    pub fn send_advice(&mut self, text: &str) -> Option<String> {
        for (label, command) in self.advisors.clone() {
            let Some((cmd, args)) = command.split_first() else { continue };
            self.busy(Some(&format!("Asking {label}")));
            let answer = run_with_timeout(cmd, args, text, Duration::from_secs(300));
            self.quiet();
            match answer {
                Ok(a) if !a.trim().is_empty() => {
                    eprintln!("  {}", dim(&format!("answered by {label}")));
                    return Some(a.trim().to_string());
                }
                Ok(_) => eprintln!("{}", red(&format!("  {label} returned nothing"))),
                Err(e) => eprintln!("{}", red(&format!("  cannot ask {label}: {e}"))),
            }
        }
        None
    }
}
