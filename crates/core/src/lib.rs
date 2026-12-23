//! Agent loop: optional Plan, then Act (one constrained tool call per turn), then Verify on `done`.

pub mod lessons;
pub mod outbound;
mod prompt;
mod retrieve;
mod store;

pub use agent_llm::{Delta, Message, Reply, Sampling, Timings};
pub use agent_tools::ToolCall;
pub use store::{Store, redact};

use agent_project::{Project, Retrieval};
use agent_tools::{Ctx, ToolOutput};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Max chars of one tool result fed back to the model (~1.5K tokens).
const MAX_OUTPUT: usize = 5000;
/// Allow one recovery turn after the duplicate-call warning before ending a stuck task.
const MAX_REPEATS: usize = 3;
/// Repo map budget in the system prompt (~1.5K tokens of the 16K context).
const REPO_MAP_CHARS: usize = 5000;
/// Messages kept verbatim after a compaction summary: the last tool call and its result. Dropping
/// them made the model re-read the file it had just read, overflow again and loop.
const KEEP_TAIL: usize = 2;
/// Keyword extraction for retrieval: a short JSON answer.
const KEYWORDS: Sampling = Sampling { thinking: false, temperature: 0.2, top_p: 0.8, top_k: 20, max_tokens: 120 };
/// Summarising the conversation: plain text, short, little randomness.
const SUMMARY: Sampling = Sampling { thinking: false, temperature: 0.3, top_p: 0.8, top_k: 20, max_tokens: 600 };

/// Rough token count for text not yet seen by the server (~3 chars per token, on the safe side).
fn approx_tokens(msgs: &[Message]) -> u32 {
    (msgs.iter().map(|m| m.content.len()).sum::<usize>() / 3) as u32
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    Start {
        task: String,
        root: String,
        verify: Option<String>,
    },
    Llm {
        phase: &'static str,
        timings: Timings,
    },
    Plan {
        text: String,
    },
    Progress {
        steps: Vec<String>,
    },
    /// A cloud model was (or would have been) asked. `text` is its answer when the user agreed;
    /// `note` says why nothing was sent.
    Advice {
        reason: String,
        text: Option<String>,
        note: Option<String>,
    },
    /// Lessons from earlier reviewed fixes given to this task.
    Lessons {
        lessons: Vec<String>,
    },
    /// Files ranked for the request from the model's keywords.
    Retrieved {
        keywords: Vec<String>,
        files: Vec<String>,
    },
    /// Older messages were replaced by `summary` to free the context.
    Compacted {
        tokens_before: u32,
        summary: String,
    },
    ToolCall {
        call: ToolCall,
    },
    Denied {
        call: ToolCall,
    },
    ToolResult {
        tool: &'static str,
        text: String,
        is_error: bool,
    },
    /// `before` is the file before this edit (`None` = created), so a UI can show a real diff.
    Edited {
        path: String,
        diff: String,
        before: Option<String>,
    },
    Verify {
        command: String,
        ok: bool,
        output: String,
    },
    Done {
        summary: String,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done(String),
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TaskProgress {
    inspected: bool,
    implemented: bool,
    verified: bool,
    git_status: bool,
    git_diff: bool,
}

impl TaskProgress {
    fn steps(&self, has_edits: bool, has_verify: bool, has_git_repo: bool) -> Vec<String> {
        let row = |done: bool, label: &str| format!("[{}] {label}", if done { 'x' } else { ' ' });
        vec![
            row(self.inspected, "Inspect relevant files"),
            if has_edits { row(self.implemented, "Implement requested changes") } else { "[-] Implement requested changes (no edits yet)".into() },
            if !has_edits || !has_verify {
                "[-] Run configured verification (not needed/configured)".into()
            } else {
                row(self.verified, "Run configured verification")
            },
            if !has_git_repo || !has_edits { "[-] Inspect Git status (not needed)".into() } else { row(self.git_status, "Inspect Git status") },
            if !has_git_repo || !has_edits { "[-] Review Git diff (not needed)".into() } else { row(self.git_diff, "Review Git diff") },
        ]
    }

    fn message(&self, has_edits: bool, has_verify: bool, has_git_repo: bool) -> String {
        format!("Task progress (tracked from completed tool results):\n{}", self.steps(has_edits, has_verify, has_git_repo).join("\n"))
    }
}

/// The model backend; [`agent_llm::Client`] in production, a scripted fake in tests.
#[allow(async_fn_in_trait)]
pub trait Llm {
    async fn chat(
        &self,
        msgs: &[Message],
        s: Sampling,
        schema: Option<&Value>,
        cancel: &CancellationToken,
        on_delta: &mut dyn FnMut(Delta<'_>),
    ) -> Result<Reply>;
    /// The server's context size, if it can tell.
    async fn n_ctx(&self) -> Option<u32> {
        None
    }
}

/// Room kept free for one model reply plus the next tool result.
const CONTEXT_RESERVE: u32 = 2_500;

/// (context_limit, compact_at): config values if set, otherwise derived from the server's n_ctx
/// (16K -> 12348 / 9261, 32K -> 28732 / 21549), or 12000 / 9000 when the server cannot tell.
pub fn limits(cfg: &agent_project::Config, n_ctx: Option<u32>) -> (u32, u32) {
    let limit = cfg.context_limit.unwrap_or_else(|| n_ctx.map_or(12_000, |n| n.saturating_sub(Sampling::ACT.max_tokens + CONTEXT_RESERVE)));
    let compact = cfg.compact_at.unwrap_or(limit * 3 / 4).min(limit);
    (limit, compact)
}

impl Llm for agent_llm::Client {
    async fn n_ctx(&self) -> Option<u32> {
        let p = self.props().await.ok()?;
        p.pointer("/default_generation_settings/n_ctx")?.as_u64().map(|n| n as u32)
    }

    async fn chat(
        &self,
        msgs: &[Message],
        s: Sampling,
        schema: Option<&Value>,
        cancel: &CancellationToken,
        on_delta: &mut dyn FnMut(Delta<'_>),
    ) -> Result<Reply> {
        agent_llm::Client::chat(self, msgs, s, schema, cancel, on_delta).await
    }
}

/// Front end: shows events and answers permission questions.
pub trait Ui {
    fn event(&mut self, e: &Event);
    fn delta(&mut self, _d: Delta<'_>) {}
    /// Something slow started (`Some("Thinking")`, `Some("Running cargo check")`) or ended (`None`);
    /// lets a console show a spinner.
    fn busy(&mut self, _what: Option<&str>) {}
    fn approve(&mut self, call: &ToolCall) -> bool;
    /// Show the user exactly what would go to the cloud model, send it only on a clear yes,
    /// and return the answer. The default (unattended runs) never sends anything.
    fn advise(&mut self, _req: &AdvisorRequest) -> Option<String> {
        None
    }
}

/// A question for a cloud model, already cleaned by [`outbound::prepare`].
#[derive(Debug, Clone)]
pub struct AdvisorRequest {
    pub reason: String,
    pub outbound: outbound::Outbound,
}

/// Build the cleaned advisor question: the task, the problem and the last few steps (not the
/// system prompt or the repo map, to send as little as possible).
pub fn advisor_request(project: &Project, msgs: &[Message], task: &str, reason: &str) -> Result<AdvisorRequest, String> {
    let mut text = format!("I am a small local coding model working on this task:\n{task}\n\nProblem: {reason}.\n");
    let recent: Vec<&Message> = msgs.iter().filter(|m| m.role != agent_llm::Role::System).rev().take(6).collect();
    if !recent.is_empty() {
        text.push_str("\nRecent steps (oldest first):\n");
    }
    for m in recent.into_iter().rev() {
        let who = if m.role == agent_llm::Role::Assistant { "me (tool call)" } else { "tool result / user" };
        text.push_str(&format!("--- {who}:\n{}\n", agent_tools::truncate(&m.content, 1500)));
    }
    text.push_str(ADVICE_FORMAT);
    let outbound = outbound::prepare(&text, &outbound::known_secrets(&project.root), &project.config.cloud_mask)?;
    Ok(AdvisorRequest { reason: reason.to_string(), outbound })
}

/// The answer shape every advisor CLI (Claude Code, Codex, Antigravity, Copilot) is asked for, so
/// [`compact_advice`] can hand the small model short, concrete steps whichever CLI answered.
pub const ADVICE_FORMAT: &str = "\n\nYou cannot see the project files: use only the text above. Reply in EXACTLY this format, nothing before or after it:\n\
CAUSE: <one sentence: the most likely cause>\n\
STEPS:\n\
1. <file>:<line or function>: <one concrete change or check>\n\
2. ... (at most 5 steps, in order)\n\
EDITS:\n\
<optional: the exact fix as blocks, SEARCH copied from text shown above>\n\
EDIT path/to/file\n<<<<<<< SEARCH\nexact current lines\n=======\nnew lines\n>>>>>>> REPLACE\n\
CONFIDENCE: high | medium | low";

/// The advisor's answer reduced to its formatted sections (cause, steps, edits, confidence);
/// an answer that ignored the format is kept, shortened.
pub fn compact_advice(answer: &str) -> String {
    let text = answer.replace("\r\n", "\n");
    let section = |name: &str, until: &[&str]| -> Option<String> {
        let start = text.find(&format!("{name}:"))? + name.len() + 1;
        let rest = &text[start..];
        let end = until.iter().filter_map(|u| rest.find(&format!("\n{u}:"))).min().unwrap_or(rest.len());
        Some(rest[..end].trim().to_string()).filter(|s| !s.is_empty())
    };
    let cause = section("CAUSE", &["STEPS", "EDITS", "CONFIDENCE"]);
    let steps = section("STEPS", &["EDITS", "CONFIDENCE"]);
    if cause.is_none() && steps.is_none() {
        return agent_tools::truncate(answer.trim(), 2000);
    }
    let edits = section("EDITS", &["CONFIDENCE"]).filter(|e| e.contains("<<<<<<< SEARCH"));
    let confidence = section("CONFIDENCE", &[]).map(|c| c.lines().next().unwrap_or("").trim().to_lowercase());
    let mut out = String::new();
    if let Some(c) = cause {
        out.push_str(&format!("Cause: {c}\n"));
    }
    if let Some(s) = steps {
        out.push_str(&format!("Steps:\n{s}\n"));
    }
    if let Some(e) = edits {
        out.push_str(&format!("Suggested edits (check them against the file first):\n{}\n", agent_tools::truncate(&e, 2500)));
    }
    if let Some(c) = confidence {
        out.push_str(&format!("Confidence: {c}\n"));
    }
    out
}

/// Cleaned request (and the reviewed task) asking a cloud model whether the last change does what the task asked
/// (cloud trial: the 4B model "finished" with compiling but wrong changes that nothing flagged).
pub fn review_request(project: &Project, store: &Store) -> Result<(AdvisorRequest, String), String> {
    // the newest task whose changes are still on disk: questions, /ask, /review change nothing,
    // and a task undone since shows no diff
    let sessions = store.changing_sessions(&project.root, 20).map_err(|e| e.to_string())?;
    if sessions.is_empty() {
        return Err("no task has changed files in this project yet".into());
    }
    let mut found = None;
    for (session, task) in sessions {
        let mut diffs = String::new();
        for (path, before) in store.snapshots(session).map_err(|e| e.to_string())? {
            let after = std::fs::read_to_string(&path).unwrap_or_default(); // deleted since: shows as removed
            let rel = path.strip_prefix(&project.root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if before.as_deref() != Some(after.as_str()) {
                diffs.push_str(&agent_tools::unified(before.as_deref().unwrap_or(""), &after, &rel));
            }
        }
        if !diffs.is_empty() {
            found = Some((task, diffs));
            break;
        }
    }
    let Some((task, diffs)) = found else { return Err("the changes of recent tasks are no longer on disk (undone?)".into()) };
    let text = format!(
        "A small local coding model made the change below for this task. Review it.\n\nTask:\n{task}\n\nDiff:\n{}\n\n\
         Does the change do exactly what the task asks? List anything wrong, missing or unrelated, with file, line and fix. \
         If it is correct, answer with a first line `LGTM`, then one line `LESSON: <one sentence a small model should remember to get similar tasks in this project right the first time, naming the file or pattern>`. \
         The diff shows only files that were changed: if the task may need changes elsewhere (for example \"everywhere\"), say which text to search for. \
         If it is not correct, after the list give the complete fix as edit blocks against the files as they are now, in exactly this form \
         (SEARCH copied exactly from the current file, unique, a few lines; diff lines start with a ' ', '+' or '-' marker that is not part of the file):\n\
         EDIT path/to/file\n<<<<<<< SEARCH\nexact current lines\n=======\nnew lines\n>>>>>>> REPLACE",
        agent_tools::truncate(&diffs, 8000)
    );
    let outbound = outbound::prepare(&text, &outbound::known_secrets(&project.root), &project.config.cloud_mask)?;
    Ok((AdvisorRequest { reason: "review of the last task's change".into(), outbound }, task))
}

/// Edit blocks in a reviewer's answer (Aider style), as edit calls:
/// `EDIT <path>`, `<<<<<<< SEARCH`, old lines, `=======`, new lines, `>>>>>>> REPLACE`.
/// The 4B model follows a review's "where" but not its "how", so the reviewer writes the fix itself.
pub fn review_edits(answer: &str) -> Vec<ToolCall> {
    let (mut out, mut path, mut search, mut replace) = (Vec::new(), None::<String>, None::<Vec<&str>>, None::<Vec<&str>>);
    for line in answer.lines() {
        match (search.is_some(), replace.is_some()) {
            (false, false) => {
                if let Some(p) = line.trim().strip_prefix("EDIT ") {
                    path = Some(p.trim().trim_matches(['`', '*']).to_string());
                } else if line.trim() == "<<<<<<< SEARCH" && path.is_some() {
                    search = Some(Vec::new());
                }
            }
            (true, false) if line.trim() == "=======" => replace = Some(Vec::new()),
            (true, false) => search.as_mut().unwrap().push(line),
            (_, true) if line.trim() == ">>>>>>> REPLACE" => {
                let (Some(p), Some(s), Some(r)) = (path.clone(), search.take(), replace.take()) else { continue };
                out.push(ToolCall::Edit { path: p, search: s.join("\n"), replace: r.join("\n") });
            }
            (_, true) => replace.as_mut().unwrap().push(line),
        }
    }
    out
}

/// One file's content before and after the reviewer's edits (LF line endings).
#[derive(Debug, Clone)]
pub struct PlannedEdit {
    pub rel: String,
    path: PathBuf,
    before: Option<String>,
    after: String,
}

impl PlannedEdit {
    pub fn diff(&self) -> String {
        agent_tools::unified(self.before.as_deref().unwrap_or(""), &self.after, &self.rel)
    }
}

/// Where SEARCH occurs in `text`: exactly, or line by line allowing each SEARCH line one extra
/// leading space (trial: the reviewer copied the diff's context marker " " into SEARCH).
/// Returns (byte range, which SEARCH lines carried the marker).
fn locate(text: &str, search: &str) -> Result<(std::ops::Range<usize>, Vec<bool>), usize> {
    let n = text.matches(search).count();
    if n == 1 {
        let at = text.find(search).unwrap_or(0);
        return Ok((at..at + search.len(), vec![false; search.lines().count()]));
    }
    if n > 1 {
        return Err(n);
    }
    let want: Vec<&str> = search.lines().collect();
    let lines: Vec<(usize, &str)> = text
        .split_inclusive('\n')
        .scan(0, |at, l| {
            let s = *at;
            *at += l.len();
            Some((s, l))
        })
        .collect();
    let mut hits = Vec::new();
    for i in 0..lines.len().saturating_sub(want.len().saturating_sub(1)) {
        let mut marks = Vec::new();
        let ok = want.iter().enumerate().all(|(k, w)| {
            let have = lines[i + k].1.trim_end_matches(['\n', '\r']);
            let exact = have == *w;
            let marked = !exact && w.strip_prefix(' ') == Some(have);
            marks.push(marked);
            exact || marked
        });
        if ok && !want.is_empty() {
            let (start, last) = (lines[i].0, &lines[i + want.len() - 1]);
            let end = last.0 + last.1.trim_end_matches(['\n', '\r']).len();
            hits.push((start..end, marks));
        }
    }
    match hits.len() {
        1 => Ok(hits.remove(0)),
        n => Err(n),
    }
}

/// The reviewer's edits applied in order to in-memory copies, without touching any file; what the
/// user approves (each file's diff) is exactly what [`apply_planned`] writes.
pub fn plan_edits(project: &Project, edits: &[ToolCall]) -> Result<Vec<PlannedEdit>, String> {
    let ctx = Ctx::new(&project.root, project.bash(), Duration::from_secs(1), MAX_OUTPUT).map_err(|e| e.to_string())?;
    let mut plans: Vec<PlannedEdit> = Vec::new();
    for call in edits {
        let ToolCall::Edit { path, search, replace } = call else { return Err("not an edit".into()) };
        let p = ctx.resolve(path).map_err(|e| e.to_string())?;
        let rel = ctx.rel(&p);
        let i = match plans.iter().position(|pl| pl.path == p) {
            Some(i) => i,
            None => {
                let before =
                    if p.exists() { Some(std::fs::read_to_string(&p).map_err(|e| format!("cannot read {rel}: {e}"))?.replace("\r\n", "\n")) } else { None };
                plans.push(PlannedEdit { rel: rel.clone(), path: p.clone(), after: before.clone().unwrap_or_default(), before });
                plans.len() - 1
            }
        };
        let plan = &mut plans[i];
        if search.is_empty() {
            if plan.before.is_some() {
                return Err(format!("{rel} already exists"));
            }
            plan.after = replace.clone();
            continue;
        }
        let (range, marks) = locate(&plan.after, search).map_err(|n| format!("{rel}: the reviewer's SEARCH text matches {n} places (needs exactly 1)"))?;
        // a SEARCH line that carried the diff marker means its REPLACE line carries it too
        let fixed: Vec<&str> =
            replace.lines().enumerate().map(|(k, l)| if marks.get(k) == Some(&true) { l.strip_prefix(' ').unwrap_or(l) } else { l }).collect();
        plan.after.replace_range(range, &fixed.join("\n"));
    }
    // trial: the reviewer sent SEARCH == REPLACE (both kept the stray space it meant to remove)
    plans.retain(|pl| pl.before.as_deref() != Some(pl.after.as_str()));
    if plans.is_empty() {
        return Err("they change nothing (SEARCH and REPLACE give the same text)".into());
    }
    Ok(plans)
}

/// Write approved plans as their own session, so /undo reverts them; keeps CRLF files CRLF.
pub fn apply_planned(project: &Project, store: &Store, plans: &[PlannedEdit]) -> Result<Vec<String>, String> {
    let session = store.new_session(&project.root, "/review: apply the reviewer's edits").map_err(|e| e.to_string())?;
    let mut done = Vec::new();
    for pl in plans {
        let raw = pl.before.as_ref().map(|_| std::fs::read_to_string(&pl.path).unwrap_or_default());
        let crlf = raw.as_deref().is_some_and(|r| r.contains("\r\n"));
        if let Some(dir) = pl.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        store.snapshot(session, &pl.path, raw.as_deref()).map_err(|e| e.to_string())?;
        let text = if crlf { pl.after.replace('\n', "\r\n") } else { pl.after.clone() };
        std::fs::write(&pl.path, text).map_err(|e| format!("cannot write {}: {e} (written before it: {})", pl.rel, done.join(", ")))?;
        done.push(pl.rel.clone());
    }
    Ok(done)
}

/// The lesson in an approving review (`LGTM` first, then `LESSON: ...`); `None` when the review
/// found problems or gave no lesson.
pub fn review_lesson(answer: &str) -> Option<String> {
    let mut lines = answer.lines().map(str::trim).filter(|l| !l.is_empty());
    if !lines.next()?.trim_matches(['*', '`', '.', '!']).eq_ignore_ascii_case("lgtm") {
        return None;
    }
    lines.find_map(|l| l.trim_start_matches(['*', '-', ' ']).strip_prefix("LESSON:").map(|s| s.trim().trim_matches('`').to_string())).filter(|s| !s.is_empty())
}

/// Commands run without asking only if they are on the allow list and use no shell operators.
pub fn is_allowed(command: &str, allow: &[String]) -> bool {
    let c = command.trim();
    // `run` already merges stderr, so a trailing 2>&1 changes nothing
    let c = c.strip_suffix("2>&1").map_or(c, str::trim_end);
    if c.contains([';', '&', '|', '`', '$', '>', '<', '\n', '(', ')']) {
        return false;
    }
    allow.iter().any(|a| c == a || c.strip_prefix(a.as_str()).is_some_and(|rest| rest.starts_with(' ')))
}

fn repo_map_text(project: &Project) -> Option<String> {
    project.config.repo_map.then(|| {
        Ctx::new(&project.root, project.bash(), Duration::from_secs(1), MAX_OUTPUT).map(|c| agent_tools::repo_map(&c, REPO_MAP_CHARS)).unwrap_or_default()
    })
}

/// The model cannot see every file: the map was cut to fit its budget, or there is no map.
fn map_truncated(project: &Project) -> bool {
    repo_map_text(project).is_none_or(|m| m.contains("more files not shown"))
}

pub fn system_prompt(project: &Project) -> String {
    let verify = project.verify_command();
    let map = repo_map_text(project);
    let mut system = prompt::system(&project.root, project.config.code_mode);
    if project.config.read_all {
        system.push_str(
            "\nRead permission: read_all is enabled; read commands may open paths anywhere on this drive, except blocked secrets and VCS internals.\n",
        );
    } else if !project.config.read_only_dirs.is_empty() {
        system.push_str(&format!(
            "\nAdditional read-only directories: {}\n",
            project.config.read_only_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
        ));
    }
    system + &prompt::project(&project.stacks(), verify.as_deref(), project.agents_md().as_deref(), map.as_deref())
}

pub async fn run<L: Llm>(llm: &L, project: &Project, store: &Store, ui: &mut dyn Ui, task: &str, cancel: &CancellationToken) -> Result<(i64, Outcome)> {
    run_in(llm, project, store, ui, &mut Vec::new(), task, cancel).await
}

/// Like [`run`], continuing the conversation in `msgs` (empty = new conversation). The history only
/// grows, so follow-up tasks reuse the server's prompt cache.
pub async fn run_in<L: Llm>(
    llm: &L,
    project: &Project,
    store: &Store,
    ui: &mut dyn Ui,
    msgs: &mut Vec<Message>,
    task: &str,
    cancel: &CancellationToken,
) -> Result<(i64, Outcome)> {
    let session = store.new_session(&project.root, task)?;
    let outcome = Session { llm, project, store, ui, session, cancel }.run(msgs, task).await;
    let outcome = match outcome {
        Err(_) if cancel.is_cancelled() => Outcome::Cancelled,
        Err(e) => {
            let reason = format!("{e:#}");
            Session { llm, project, store, ui, session, cancel }.emit(Event::Failed { reason: reason.clone() });
            Outcome::Failed(reason)
        }
        Ok(o) => o,
    };
    Ok((session, outcome))
}

struct Session<'a, L> {
    llm: &'a L,
    project: &'a Project,
    store: &'a Store,
    ui: &'a mut dyn Ui,
    session: i64,
    cancel: &'a CancellationToken,
}

impl<L: Llm> Session<'_, L> {
    fn emit(&mut self, e: Event) {
        // a broken log must not stop the agent; the UI still shows the event
        let _ = self.store.log(self.session, &e);
        self.ui.event(&e);
    }

    fn fail(&mut self, reason: String) -> Outcome {
        self.emit(Event::Failed { reason: reason.clone() });
        Outcome::Failed(reason)
    }

    async fn chat(&mut self, msgs: &[Message], s: Sampling, schema: Option<&Value>, phase: &'static str) -> Result<Reply> {
        self.ui.busy(Some("Thinking"));
        let ui = &mut *self.ui;
        let r = self.llm.chat(msgs, s, schema, self.cancel, &mut |d| ui.delta(d)).await;
        self.ui.busy(None);
        let r = r?;
        self.emit(Event::Llm { phase, timings: r.timings });
        Ok(r)
    }

    /// Let the model name English code keywords for the request (Vietnamese requests do not match
    /// English code), rank the project's files with FTS5 and return the list for the model. The
    /// keyword request extends the conversation, so the server reuses its cached prefix.
    async fn retrieve(&mut self, msgs: &[Message], ctx: &Ctx) -> Result<Option<String>> {
        let mut req = msgs.to_vec();
        req.push(Message::user(prompt::KEYWORDS_REQUEST));
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "keywords": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 8 } },
            "required": ["keywords"]
        });
        let r = self.chat(&req, KEYWORDS, Some(&schema), "keywords").await?;
        let keywords: Vec<String> =
            serde_json::from_str::<Value>(&r.content).ok().and_then(|v| serde_json::from_value(v["keywords"].clone()).ok()).unwrap_or_default();
        let words = retrieve::words(&keywords);
        if words.is_empty() {
            return Ok(None);
        }
        let conn = retrieve::index(ctx)?;
        // few files, one line each: a longer list cost more turns than it saved on ripgrep
        let files = retrieve::rank(&conn, ctx, &words, 3)?;
        if files.is_empty() {
            return Ok(None);
        }
        self.emit(Event::Retrieved { keywords: keywords.clone(), files: files.iter().map(|f| f.0.clone()).collect() });
        Ok(Some(retrieve::render(&keywords, &files)))
    }

    /// Ask the cloud advisor if this repo allows it; the UI asks the user before anything is sent.
    fn advise(&mut self, msgs: &[Message], task: &str, reason: &str) -> Option<String> {
        if !self.project.config.cloud {
            return None;
        }
        let req = match advisor_request(self.project, msgs, task, reason) {
            Ok(r) => r,
            Err(e) => {
                self.emit(Event::Advice { reason: reason.to_string(), text: None, note: Some(e) });
                return None;
            }
        };
        let reply = self.ui.advise(&req).map(|r| compact_advice(&req.outbound.unmask(&r)));
        let note = reply.is_none().then(|| "not sent".to_string());
        self.emit(Event::Advice { reason: reason.to_string(), text: reply.clone(), note });
        reply
    }

    /// Replace everything after the system prompt with a summary written by the model. The system
    /// prompt stays first, so the server still reuses its cached prefix.
    async fn compact(&mut self, msgs: &mut Vec<Message>, task: &str, edited: &HashSet<PathBuf>, ctx: &Ctx, tokens_before: u32) -> Result<()> {
        let mut req = msgs.clone();
        req.push(Message::user(prompt::COMPACT_REQUEST));
        let r = self.chat(&req, SUMMARY, None, "compact").await?;
        let mut text = format!(
            "{}
{}",
            prompt::COMPACTED_HEADER,
            r.content.trim()
        );
        // the file list comes from the harness, not from the model's memory
        let mut files: Vec<String> = edited.iter().map(|p| ctx.rel(p)).collect();
        files.sort();
        if !files.is_empty() {
            text.push_str(&format!(
                "
Files changed so far in this task: {}",
                files.join(", ")
            ));
        }
        text.push_str(&format!(
            "
Current request: {task}
Continue from here. Re-read a file before editing it."
        ));
        let tail = msgs.split_off(msgs.len() - KEEP_TAIL);
        msgs.truncate(1);
        msgs.push(Message::user(text.clone()));
        msgs.extend(tail);
        self.emit(Event::Compacted { tokens_before, summary: text });
        Ok(())
    }

    async fn run(&mut self, msgs: &mut Vec<Message>, task: &str) -> Result<Outcome> {
        let cfg = self.project.config.clone();
        let ctx = Ctx::new_with_read_roots(
            &self.project.root,
            &cfg.read_only_dirs,
            cfg.read_all,
            self.project.bash(),
            Duration::from_secs(cfg.run_timeout_secs),
            MAX_OUTPUT,
        )?;
        let schema = agent_tools::schema_for(cfg.code_mode);
        let verify = self.project.verify_command();
        let require_git_review = agent_tools::has_git_repo(&ctx);
        // first error line of every failed verification, to tell the model what it already tried
        let mut verify_history: Vec<String> = Vec::new();
        let mut verify_edit_history: Vec<String> = Vec::new();
        // the verify command already runs unattended on done, so the model may run it to read errors
        let allow: Vec<String> = cfg.allow.iter().cloned().chain(verify.clone()).collect();
        self.emit(Event::Start { task: task.to_string(), root: ctx.root.display().to_string(), verify: verify.clone() });

        if msgs.is_empty() {
            msgs.push(Message::system(system_prompt(self.project)));
        }
        msgs.push(Message::user(task));
        let learned = lessons::relevant(&lessons::load(&self.project.root), task);
        if !learned.is_empty() {
            msgs.push(Message::user(format!("{}\n- {}", prompt::LESSONS_HEADER, learned.join("\n- "))));
            self.emit(Event::Lessons { lessons: learned });
        }
        let want_retrieval = match cfg.retrieval {
            Retrieval::Off => false,
            Retrieval::On => true,
            Retrieval::Auto => map_truncated(self.project),
        };
        if want_retrieval && let Some(found) = self.retrieve(msgs, &ctx).await? {
            msgs.push(Message::user(found));
        }
        let planning_enabled = cfg.plan || (cfg.auto_plan && should_plan(task));
        let mut progress = TaskProgress::default();
        if planning_enabled {
            msgs.push(Message::user(prompt::PLAN_REQUEST));
            let r = self.chat(msgs, Sampling::PLAN, None, "plan").await?;
            self.emit(Event::Plan { text: r.content.clone() });
            msgs.push(Message::assistant(r.content));
            msgs.push(Message::user(format!("{} Follow the task checklist supplied by the agent and choose the next incomplete step.", prompt::PLAN_GO)));
            let steps = progress.steps(false, verify.is_some(), require_git_review);
            self.emit(Event::Progress { steps: steps.clone() });
            msgs.push(Message::user(progress.message(false, verify.is_some(), require_git_review)));
        }

        let (context_limit, compact_at) = limits(&cfg, self.llm.n_ctx().await);
        let mut edited: HashSet<PathBuf> = HashSet::new();
        let mut verify_failures = 0;
        let mut advised = false; // at most one cloud question per task
        // each call with the number of successful edits before it: repeating a call is useless
        // only while nothing changed (searching for leftovers after an edit is the point)
        let mut history: Vec<(ToolCall, usize)> = Vec::new();
        let mut edits = 0usize;
        // tokens the server counted after the last reply, and how many messages that covered
        let (mut last_ctx, mut counted) = (0u32, 0usize);
        for turn in 0..cfg.max_turns {
            // 2/5 of the budget gone with nothing edited (turn 10 of 25), or 2/3 without finishing: a good
            // moment for a second opinion (trials: turn 16 came too late; turn 8 interrupted a model still reading)
            let reason = if turn == cfg.max_turns * 2 / 5 && edits == 0 {
                Some(format!("{turn} of {} turns used and no file changed yet", cfg.max_turns))
            } else if turn == cfg.max_turns * 2 / 3 {
                Some(format!("{turn} of {} turns used without finishing", cfg.max_turns))
            } else {
                None
            };
            if let (Some(reason), true) = (reason, turn > 0 && !advised) {
                advised = true;
                if let Some(a) = self.advise(msgs, task, &reason) {
                    msgs.push(Message::user(format!("{}\n{a}", prompt::ADVICE_HEADER)));
                }
            }
            let est = if counted == 0 { approx_tokens(msgs) } else { last_ctx + approx_tokens(&msgs[counted..]) };
            // after compacting, msgs is [system, summary, tail]: wait for new messages before compacting again
            if est > compact_at && msgs.len() > 2 + KEEP_TAIL {
                self.compact(msgs, task, &edited, &ctx, est).await?;
                let after = approx_tokens(msgs);
                if after > context_limit {
                    return Ok(self.fail(format!("context still too large after compacting (~{after} > {context_limit} tokens)")));
                }
            }
            let r = self.chat(msgs, Sampling::ACT, Some(&schema), "act").await?;
            last_ctx = r.timings.context_tokens();
            msgs.push(Message::assistant(r.content.clone()));
            counted = msgs.len();
            let call: ToolCall = match serde_json::from_str(&r.content) {
                Ok(ToolCall::Run { command }) => agent_tools::read_alias(&command).unwrap_or(ToolCall::Run { command }),
                Ok(c) => c,
                Err(e) => {
                    msgs.push(Message::user(format!("Invalid tool call ({e}). Reply with exactly one JSON tool call.")));
                    continue;
                }
            };
            // small models loop, often alternating two calls, so count repeats anywhere in the session
            let repeats = history.iter().filter(|(c, e)| *c == call && *e == edits).count();
            history.push((call.clone(), edits));
            self.emit(Event::ToolCall { call: call.clone() });
            if repeats > MAX_REPEATS {
                return Ok(self.fail(format!("stuck: made the same {} call {} times", call.name(), repeats + 1)));
            }

            if let ToolCall::Done { summary } = &call {
                if require_git_review && !edited.is_empty() && !(progress.git_status && progress.git_diff) {
                    let note = "Before finishing, inspect both git_status and git_diff, then call done again.";
                    if planning_enabled {
                        let steps = progress.steps(true, verify.is_some(), require_git_review);
                        self.emit(Event::Progress { steps });
                    }
                    msgs.push(Message::user(note));
                    continue;
                }
                if let (Some(cmd), false) = (&verify, edited.is_empty()) {
                    self.ui.busy(Some(&format!("Verifying: {cmd}")));
                    let out = agent_tools::execute(&ToolCall::Run { command: cmd.clone() }, &ctx, self.cancel).await;
                    self.ui.busy(None);
                    self.emit(Event::Verify { command: cmd.clone(), ok: !out.is_error, output: out.text.clone() });
                    if out.is_error {
                        verify_failures += 1;
                        if verify_failures >= cfg.max_verify_attempts {
                            return Ok(self.fail(format!("verification `{cmd}` still fails after {verify_failures} attempts")));
                        }
                        let digest = verify_digest(&out.text, 2500);
                        let first = digest.lines().find(|l| !l.trim().is_empty() && !l.starts_with("exit code")).unwrap_or("").trim().to_string();
                        let mut note = format!("Verification `{cmd}` failed:\n{digest}\n");
                        if !verify_edit_history.is_empty() {
                            note.push_str(
                                "Changes made since the previous verification attempt (review these before editing; do not repeat an ineffective change):\n",
                            );
                            for edit in &verify_edit_history {
                                note.push_str(&format!("- {edit}\n"));
                            }
                        }
                        verify_edit_history.clear();
                        if !verify_history.is_empty() {
                            note.push_str("Earlier attempts failed with:\n");
                            for (i, h) in verify_history.iter().enumerate() {
                                note.push_str(&format!("{}. {h}\n", i + 1));
                            }
                            if verify_history.contains(&first) {
                                note.push_str("The same error came back: your last change did not fix it. Re-read the code around the error and try a different change.\n");
                            }
                        }
                        verify_history.push(first);
                        if verify_failures == 2 && !advised {
                            advised = true;
                            let reason = format!("verification `{cmd}` failed twice:\n{}", agent_tools::truncate(&out.text, 1500));
                            if let Some(a) = self.advise(msgs, task, &reason) {
                                note.push_str(&format!("\n{}\n{a}\n", prompt::ADVICE_HEADER));
                            }
                        }
                        note.push_str("Fix the errors, then call done again.");
                        msgs.push(Message::user(note));
                        continue;
                    }
                    progress.verified = true;
                    if planning_enabled {
                        let steps = progress.steps(true, verify.is_some(), require_git_review);
                        self.emit(Event::Progress { steps: steps.clone() });
                    }
                }
                self.emit(Event::Done { summary: summary.clone() });
                return Ok(Outcome::Done(summary.clone()));
            }

            let needs_ok = matches!(&call, ToolCall::Run { command } if !is_allowed(command, &allow));
            let out = if repeats >= MAX_REPEATS {
                ToolOutput::err(format!(
                    "You have repeated this exact {} call {} times. This attempt was not run. Use the result already in the conversation, choose a different path or line range, or finish the task; do not repeat this call again.",
                    call.name(),
                    repeats + 1
                ))
            } else if repeats > 0 {
                // eval: warning but still running repeats let the model loop on the same empty search
                ToolOutput::err(
                    "Not run: you already made this exact call and nothing was edited since, so the result would be the same. Use the earlier result, or make a different call (another pattern, read_file, edit).",
                )
            } else if needs_ok && !self.ui.approve(&call) {
                self.emit(Event::Denied { call: call.clone() });
                ToolOutput::err("The user denied this action. Choose another approach or call done.")
            } else {
                if let ToolCall::Run { command } = &call {
                    self.ui.busy(Some(&format!("Running {command}")));
                }
                let out = agent_tools::execute(&call, &ctx, self.cancel).await;
                self.ui.busy(None);
                out
            };
            if self.cancel.is_cancelled() {
                return Ok(Outcome::Cancelled);
            }
            let previous_progress = progress.clone();
            for ed in &out.edited {
                self.store.snapshot(self.session, &ed.path, ed.before.as_deref())?;
                edited.insert(ed.path.clone());
                edits += 1;
                verify_edit_history.push(format!("{}\n{}", ctx.rel(&ed.path), agent_tools::truncate(&ed.diff, 800)));
                self.emit(Event::Edited { path: ctx.rel(&ed.path), diff: ed.diff.clone(), before: ed.before.clone() });
            }
            if !out.is_error {
                match &call {
                    ToolCall::Search { .. } | ToolCall::ReadFile { .. } | ToolCall::Read { .. } => progress.inspected = true,
                    ToolCall::Code { script } if script.contains("repo.read(") || script.contains("repo.search(") => progress.inspected = true,
                    ToolCall::GitStatus { .. } => progress.git_status = true,
                    ToolCall::GitDiff { .. } => progress.git_diff = true,
                    ToolCall::Run { command } if verify.as_deref() == Some(command.as_str()) => progress.verified = true,
                    _ => {}
                }
            }
            if !out.edited.is_empty() {
                progress = TaskProgress { inspected: progress.inspected, implemented: true, ..TaskProgress::default() };
            }
            let progress_changed = progress != previous_progress;
            if planning_enabled && progress_changed {
                let steps = progress.steps(!edited.is_empty(), verify.is_some(), require_git_review);
                self.emit(Event::Progress { steps });
            }
            self.emit(Event::ToolResult { tool: call.name(), text: out.text.clone(), is_error: out.is_error });
            let mut text = format!("Result of {}:\n{}", call.name(), out.text);
            if repeats >= 1 && !advised {
                advised = true;
                if let Some(a) = self.advise(msgs, task, &format!("I keep repeating the same {} call and am stuck", call.name())) {
                    text.push_str(&format!("\n{}\n{a}", prompt::ADVICE_HEADER));
                }
            }
            if planning_enabled && progress_changed {
                text.push_str(&format!("\n\n{}", progress.message(!edited.is_empty(), verify.is_some(), require_git_review)));
            }
            msgs.push(Message::user(text));
        }
        Ok(self.fail(format!("turn limit reached ({} turns)", cfg.max_turns)))
    }
}

fn should_plan(task: &str) -> bool {
    let s = task.to_lowercase();
    let cues = [
        "multiple crates",
        "all crates",
        "across crates",
        "across the workspace",
        "refactor",
        "migration",
        "end-to-end",
        "several files",
        "multiple files",
        "implement and",
        "then update",
        "and update",
        "and add",
        "full support",
        "nhiều crate",
        "các crate",
        "toàn bộ workspace",
        "nhiều file",
        "các file",
        "nhiều bước",
        "nhiều phần",
        "phức tạp",
        "các mục",
        "xử lý nốt",
        "hoàn thiện",
        "sau đó",
        "rồi cập nhật",
    ];
    if cues.iter().any(|cue| s.contains(cue)) {
        return true;
    }
    let clauses = s.matches(" and ").count() + s.matches("; ").count() + s.matches(" then ").count() + s.matches(" và ").count();
    let crate_mentions = s.matches("crate").count() + s.matches("workspace").count();
    clauses >= 2 || crate_mentions >= 2
}

/// The part of a failed verification worth a small model's context: error/failure blocks of
/// compilers and test runners (cargo, tsc, pytest, go, jest), not warnings or progress lines.
/// Short output is kept whole when it has no recognizable error block.
pub fn verify_digest(text: &str, cap: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let is_start = |l: &str| {
        let t = l.trim_start().to_lowercase();
        ((t.starts_with("error[e") || t.starts_with("error:")) && !t.starts_with("error: could not compile") && !t.starts_with("error: test failed"))
            || t.starts_with("---- ")
            || t.starts_with("failed ")
            || t.starts_with("failures:")
            || t.starts_with("test result: failed")
            || t.starts_with("fail ")
            || t.contains("panicked at")
            || t.starts_with("traceback")
            || t.contains("assertionerror")
            || t.contains(": error ts")
            || t.contains("● ")
    };
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        if !is_start(lines[i]) {
            i += 1;
            continue;
        }
        let mut block = String::new();
        let mut n = 0;
        while i < lines.len() && n < 14 && (n == 0 || (!lines[i].trim().is_empty() && !is_start(lines[i]))) {
            block.push_str(lines[i]);
            block.push('\n');
            i += 1;
            n += 1;
        }
        if out.contains(&block) {
            continue;
        }
        if out.len() + block.len() > cap {
            out.push_str("[... more errors omitted ...]\n");
            break;
        }
        out.push_str(&block);
    }
    if out.is_empty() {
        if text.len() <= cap { text.to_string() } else { agent_tools::truncate(text, cap) }
    } else if out.len() > cap {
        agent_tools::truncate(&out, cap)
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn allow_list_rejects_chaining() {
        let allow: Vec<String> = ["git status", "ls", "cargo check"].map(String::from).to_vec();
        assert!(is_allowed("git status", &allow));
        assert!(is_allowed("ls src", &allow));
        assert!(is_allowed("cargo check -p x", &allow));
        assert!(!is_allowed("lsof", &allow));
        assert!(!is_allowed("ls; rm -rf /", &allow));
        assert!(!is_allowed("ls && curl x", &allow));
        assert!(!is_allowed("ls | sh", &allow));
        assert!(!is_allowed("ls $(rm x)", &allow));
        assert!(!is_allowed("ls > out", &allow));
        assert!(!is_allowed("rm -rf /", &allow));
        assert!(is_allowed("cargo check 2>&1", &allow));
        assert!(!is_allowed("ls 2>&1 | sh", &allow));
        assert!(!is_allowed("ls; rm x 2>&1", &allow));
    }

    #[test]
    fn context_limits_follow_the_server_unless_configured() {
        let mut cfg = agent_project::Config::default();
        assert_eq!(limits(&cfg, Some(16_384)), (12_348, 9_261));
        assert_eq!(limits(&cfg, Some(32_768)), (28_732, 21_549));
        assert_eq!(limits(&cfg, None), (12_000, 9_000));
        cfg.context_limit = Some(10_000);
        assert_eq!(limits(&cfg, Some(32_768)), (10_000, 7_500));
        cfg.compact_at = Some(50_000);
        assert_eq!(limits(&cfg, Some(32_768)), (10_000, 10_000), "compact_at never above the limit");
    }

    #[test]
    fn prompt_mentions_every_tool() {
        let p = prompt::system(std::path::Path::new("C:/p"), true);
        for t in ["search", "read_file", "edit", "run", "done", "code"] {
            assert!(p.contains(&format!("- {t} ")), "{t}");
        }
        assert!(!prompt::system(std::path::Path::new("C:/p"), false).contains("- code "));
    }

    #[test]
    fn advice_is_reduced_to_the_requested_format() {
        let a = "Sure! Here is my take.\nCAUSE: add subtracts.\nSTEPS:\n1. calc.py:2: return a + b\n2. run the tests\nEDITS:\nEDIT calc.py\n<<<<<<< SEARCH\n    return a - b\n=======\n    return a + b\n>>>>>>> REPLACE\nCONFIDENCE: High\nHope it helps!";
        let c = compact_advice(a);
        assert!(c.starts_with("Cause: add subtracts.\nSteps:\n1. calc.py:2"), "{c}");
        assert!(c.contains(">>>>>>> REPLACE") && c.contains("Confidence: high") && !c.contains("Sure!") && !c.contains("Hope"), "{c}");
        assert_eq!(compact_advice("just prose"), "just prose");
        assert!(ADVICE_FORMAT.contains("CAUSE:") && ADVICE_FORMAT.contains("CONFIDENCE:"));
    }

    #[test]
    fn verify_digest_keeps_errors_only() {
        let noise = "   Compiling x v0.1.0\n".repeat(200);
        let out = format!(
            "{noise}warning: unused variable: `a`\n --> src/a.rs:1:5\n\nerror[E0308]: mismatched types\n --> src/b.rs:3:9\n  |\n3 |     x\n\nerror: could not compile `x`\n"
        );
        let d = verify_digest(&out, 2500);
        assert!(d.contains("error[E0308]") && d.contains("src/b.rs:3:9"), "{d}");
        assert!(!d.contains("Compiling") && !d.contains("unused variable") && !d.contains("could not compile"), "{d}");
        assert_eq!(verify_digest("short", 2500), "short");
        assert_eq!(verify_digest("noise\nerror[E0425]: missing name\n  --> src/a.rs:1:1\n", 2500), "error[E0425]: missing name\n  --> src/a.rs:1:1\n");
    }

    #[test]
    fn auto_plan_selects_complex_requests() {
        assert!(should_plan("Update the config across multiple crates and add tests"));
        assert!(should_plan("Refactor the parser; then update callers"));
        assert!(should_plan("Sửa nhiều crate và cập nhật cấu hình"));
        assert!(should_plan("Làm hoàn thiện task tracker cho tôi"));
        assert!(!should_plan("Fix the typo in README"));
    }

    #[test]
    fn task_progress_updates_only_when_tool_work_succeeds() {
        let mut p = TaskProgress::default();
        assert!(p.steps(false, true, true)[0].starts_with("[ ]"));
        p.inspected = true;
        p.implemented = true;
        p.git_status = true;
        assert!(p.steps(true, true, true)[0].starts_with("[x]"));
        assert!(p.steps(true, true, true)[1].starts_with("[x]"));
        assert!(p.steps(true, true, true)[3].starts_with("[x]"));
        assert!(p.steps(true, true, true)[4].starts_with("[ ]"));
        p.git_diff = true;
        assert!(p.steps(true, true, true)[4].starts_with("[x]"));
    }

    /// Replays canned tool calls; records the messages it was sent.
    struct Fake {
        replies: RefCell<Vec<&'static str>>,
        seen: RefCell<Vec<Vec<Message>>>,
    }
    impl Llm for Fake {
        async fn chat(&self, msgs: &[Message], _: Sampling, _: Option<&Value>, _: &CancellationToken, _: &mut dyn FnMut(Delta<'_>)) -> Result<Reply> {
            self.seen.borrow_mut().push(msgs.to_vec());
            let content = self.replies.borrow_mut().remove(0).to_string();
            // token counts roughly like a real server's, so context budgeting behaves realistically
            Ok(Reply { content, timings: Timings { prompt_n: approx_tokens(msgs), ..Default::default() }, ..Default::default() })
        }
    }

    struct Rec {
        events: Vec<Event>,
        approve: bool,
        busy: Vec<Option<String>>,
        asked: Vec<AdvisorRequest>,
        reply: Option<String>,
    }
    impl Ui for Rec {
        fn event(&mut self, e: &Event) {
            self.events.push(e.clone());
        }
        fn approve(&mut self, _: &ToolCall) -> bool {
            self.approve
        }
        fn busy(&mut self, what: Option<&str>) {
            self.busy.push(what.map(String::from));
        }
        fn advise(&mut self, req: &AdvisorRequest) -> Option<String> {
            self.asked.push(req.clone());
            self.reply.clone()
        }
    }

    fn setup(verify: Option<&str>) -> (Project, Store) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("agent-core-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".agent")).unwrap();
        let mut p = Project::open_with(&root, std::path::Path::new("Z:/no/user/config.toml")).unwrap();
        p.config.retrieval = Retrieval::Off; // scripted replies below have no keyword turn; retrieval has its own test
        p.config.verify = verify.map(String::from);
        let store = Store::open(&root.join("t.db")).unwrap();
        (p, store)
    }

    #[tokio::test]
    async fn verify_failure_feeds_back_until_fixed_then_undo_data_exists() {
        let (p, store) = setup(Some("grep -q fixed a.txt"));
        if !p.bash().exists() {
            eprintln!("skipped: Git Bash not found");
            return;
        }
        let llm = Fake {
            replies: RefCell::new(vec![
                r#"{"tool":"edit","args":{"path":"a.txt","search":"","replace":"broken\n"}}"#,
                r#"{"tool":"done","args":{"summary":"first try"}}"#,
                r#"{"tool":"edit","args":{"path":"a.txt","search":"broken","replace":"fixed"}}"#,
                r#"{"tool":"done","args":{"summary":"fixed it"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        let (session, out) = run(&llm, &p, &store, &mut ui, "make a.txt say fixed", &CancellationToken::new()).await.unwrap();
        assert_eq!(out, Outcome::Done("fixed it".into()));
        assert_eq!(std::fs::read_to_string(p.root.join("a.txt")).unwrap(), "fixed\n");
        let verifies: Vec<bool> = ui.events.iter().filter_map(|e| if let Event::Verify { ok, .. } = e { Some(*ok) } else { None }).collect();
        assert_eq!(verifies, [false, true]);
        // the failed verification output reached the model
        let third_call = &llm.seen.borrow()[2];
        assert!(third_call.last().unwrap().content.starts_with("Verification `grep -q fixed a.txt` failed")); // prompt prefix stays identical across turns (prompt cache)
        let seen = llm.seen.borrow();
        assert!(seen.windows(2).all(|w| w[1].starts_with(&w[0])));
        // the created file is recorded so undo can delete it
        assert_eq!(store.snapshots(session).unwrap(), vec![(p.root.join("a.txt"), None)]);
    }

    #[tokio::test]
    async fn an_edit_after_the_git_review_needs_a_new_review() {
        let (p, store) = setup(None);
        assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&p.root).status().unwrap().success());
        const STATUS: &str = r#"{"tool":"git_status","args":{}}"#;
        const DIFF: &str = r#"{"tool":"git_diff","args":{"path":null}}"#;
        const DONE: &str = r#"{"tool":"done","args":{"summary":"ok"}}"#;
        let llm = Fake {
            replies: RefCell::new(vec![
                r#"{"tool":"edit","args":{"path":"a.txt","search":"","replace":"one\n"}}"#,
                STATUS,
                DIFF,
                r#"{"tool":"edit","args":{"path":"a.txt","search":"one","replace":"two"}}"#,
                DONE,
                STATUS,
                DIFF,
                DONE,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        let (_, out) = run(&llm, &p, &store, &mut ui, "t", &CancellationToken::new()).await.unwrap();
        assert_eq!(out, Outcome::Done("ok".into()));
        let seen = llm.seen.borrow();
        assert_eq!(seen.len(), 8);
        assert!(seen[5].last().unwrap().content.starts_with("Before finishing, inspect both git_status and git_diff"));
    }

    #[tokio::test]
    async fn follow_up_task_continues_the_conversation() {
        let (p, store) = setup(None);
        let llm = Fake {
            replies: RefCell::new(vec![r#"{"tool":"done","args":{"summary":"one"}}"#, r#"{"tool":"done","args":{"summary":"two"}}"#]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        let mut history = Vec::new();
        let none = CancellationToken::new();
        run_in(&llm, &p, &store, &mut ui, &mut history, "first", &none).await.unwrap();
        let (_, out) = run_in(&llm, &p, &store, &mut ui, &mut history, "second", &none).await.unwrap();
        assert_eq!(out, Outcome::Done("two".into()));
        let seen = llm.seen.borrow();
        assert!(seen[1].starts_with(&seen[0]), "second task extends the first conversation (prompt cache)");
        assert_eq!(seen[1].iter().filter(|m| m.role == agent_llm::Role::System).count(), 1);
        assert_eq!(seen[1].last().unwrap().content, "second");
        assert_eq!(history.len(), 5); // system, first, done, second, done
        let thinking = Some("Thinking".to_string());
        assert_eq!(ui.busy, [thinking.clone(), None, thinking, None], "spinner on around every model call");
    }

    #[tokio::test]
    async fn compacts_when_the_context_grows() {
        let (mut p, store) = setup(None);
        p.config.repo_map = false;
        let base = approx_tokens(&[Message::system(system_prompt(&p)), Message::user("make n.txt")]);
        p.config.compact_at = Some(base + 10); // the first tool round trip pushes it over
        let llm = Fake {
            replies: RefCell::new(vec![
                r#"{"tool":"edit","args":{"path":"n.txt","search":"","replace":"hello\n"}}"#,
                r#"{"tool":"read_file","args":{"path":"n.txt"}}"#,
                "User wants n.txt; created it with hello.", // the summary
                r#"{"tool":"done","args":{"summary":"done"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        let mut history = Vec::new();
        let (_, out) = run_in(&llm, &p, &store, &mut ui, &mut history, "make n.txt", &CancellationToken::new()).await.unwrap();
        assert_eq!(out, Outcome::Done("done".into()));
        assert!(ui.events.iter().any(|e| matches!(e, Event::Compacted { .. })));
        let seen = llm.seen.borrow();
        assert!(seen[2].last().unwrap().content.starts_with("The conversation is getting too long"), "summary request");
        // after compacting: system prompt (cache prefix kept) + summary + the last call and its result
        assert_eq!(seen[3].len(), 4);
        assert_eq!(seen[3][0], seen[0][0]);
        assert_eq!(seen[3][2..], seen[2][seen[2].len() - 3..seen[2].len() - 1], "latest exchange kept verbatim");
        assert!(seen[3][3].content.contains("hello"), "the file just read is still there");
        let summary = &seen[3][1].content;
        assert!(
            summary.contains("created it with hello")
                && summary.contains("Files changed so far in this task: n.txt")
                && summary.contains("Current request: make n.txt"),
            "{summary}"
        );
        assert_eq!(history.len(), 5, "conversation keeps the compacted form: system, summary, call, result, done");
    }

    /// Verify fails twice, so the agent wants advice. Returns the UI and what the model saw.
    async fn twice_failing_verify(cloud: bool) -> (Rec, Vec<Vec<Message>>, Project) {
        let (mut p, store) = setup(Some("grep -q ok a.txt"));
        p.config.cloud = cloud;
        p.config.repo_map = false;
        std::fs::write(p.root.join(".env"), "API_TOKEN=supersecret-123456\n").unwrap();
        std::fs::write(p.root.join("cfg.txt"), "token = supersecret-123456\n").unwrap();
        let llm = Fake {
            replies: RefCell::new(vec![
                r#"{"tool":"read_file","args":{"path":"cfg.txt"}}"#,
                r#"{"tool":"edit","args":{"path":"a.txt","search":"","replace":"bad\n"}}"#,
                r#"{"tool":"done","args":{"summary":"1"}}"#,
                r#"{"tool":"done","args":{"summary":"2"}}"#,
                r#"{"tool":"edit","args":{"path":"a.txt","search":"bad","replace":"ok"}}"#,
                r#"{"tool":"done","args":{"summary":"3"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: Some("write ok into a.txt".into()) };
        let (_, out) = run(&llm, &p, &store, &mut ui, "make a.txt say ok", &CancellationToken::new()).await.unwrap();
        assert_eq!(out, Outcome::Done("3".into()));
        let seen = llm.seen.borrow().clone();
        (ui, seen, p)
    }

    #[tokio::test]
    async fn cloud_off_never_asks() {
        if !Project::open_with(std::env::temp_dir().as_path(), std::path::Path::new("Z:/x")).unwrap().bash().exists() {
            return;
        }
        let (ui, seen, _) = twice_failing_verify(false).await;
        assert!(ui.asked.is_empty(), "cloud is off by default: nothing may be prepared or sent");
        assert!(!seen.iter().flatten().any(|m| m.content.contains("Advice from a stronger model")));
    }

    #[tokio::test]
    async fn cloud_on_asks_once_with_secrets_removed() {
        if !Project::open_with(std::env::temp_dir().as_path(), std::path::Path::new("Z:/x")).unwrap().bash().exists() {
            return;
        }
        let (ui, seen, _) = twice_failing_verify(true).await;
        assert_eq!(ui.asked.len(), 1, "one question per task");
        let sent = &ui.asked[0].outbound.text;
        assert!(sent.contains("make a.txt say ok") && sent.contains("failed twice"), "{sent}");
        assert!(!sent.contains("supersecret-123456"), "a .env value read via another file must be removed: {sent}");
        assert!(ui.asked[0].outbound.redactions >= 1);
        // the answer reaches the model together with the failure
        let after = seen.iter().find(|msgs| msgs.last().is_some_and(|m| m.content.contains("Advice from a stronger model"))).expect("advice delivered");
        assert!(after.last().unwrap().content.contains("write ok into a.txt"));
        assert!(ui.events.iter().any(|e| matches!(e, Event::Advice { text: Some(_), .. })));
    }

    #[tokio::test]
    async fn retrieval_adds_ranked_files_after_the_task() {
        let (mut p, store) = setup(None);
        p.config.retrieval = Retrieval::Auto; // no repo map counts as "cannot see every file"
        p.config.repo_map = false;
        std::fs::create_dir_all(p.root.join("src")).unwrap();
        std::fs::write(p.root.join("src/line_buffer.rs"), "pub const DEFAULT_BUFFER_CAPACITY: usize = 64;\n").unwrap();
        std::fs::write(p.root.join("src/other.rs"), "fn x() {}\n").unwrap();
        let llm = Fake {
            replies: RefCell::new(vec![r#"{"keywords":["bufferCapacity","line buffer"]}"#, r#"{"tool":"done","args":{"summary":"ok"}}"#]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        run(&llm, &p, &store, &mut ui, "Tăng bộ đệm đọc lên 256 KB", &CancellationToken::new()).await.unwrap();
        let seen = llm.seen.borrow();
        assert!(seen[0].last().unwrap().content.starts_with("Before acting, list"), "keyword request extends the conversation");
        let act = &seen[1];
        assert_eq!(act[1].content, "Tăng bộ đệm đọc lên 256 KB");
        assert!(act[2].content.contains("- src/line_buffer.rs\n    1: pub const DEFAULT_BUFFER_CAPACITY"), "{}", act[2].content);
        assert!(!act.iter().any(|m| m.content.starts_with("Before acting, list")), "the keyword request itself is not kept");
        assert!(ui.events.iter().any(|e| matches!(e, Event::Retrieved { files, .. } if files[0] == "src/line_buffer.rs")));
    }

    #[tokio::test]
    async fn asks_for_advice_after_two_thirds_of_the_turns() {
        let (mut p, store) = setup(None);
        p.config.cloud = true;
        p.config.max_turns = 3;
        let llm = Fake {
            replies: RefCell::new(vec![
                // an edit first, so the "nothing changed after a third" question does not fire
                r#"{"tool":"edit","args":{"path":"n.txt","search":"","replace":"x"}}"#,
                r#"{"tool":"search","args":{"pattern":"b"}}"#,
                r#"{"tool":"done","args":{"summary":"ok"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: Some("look in x.rs".into()) };
        run(&llm, &p, &store, &mut ui, "t", &CancellationToken::new()).await.unwrap();
        assert_eq!(ui.asked.len(), 1);
        assert!(ui.asked[0].reason.starts_with("2 of 3 turns used without finishing"), "{}", ui.asked[0].reason);
        assert!(llm.seen.borrow()[2].last().unwrap().content.contains("look in x.rs"));
    }

    #[tokio::test]
    async fn reviewer_edits_are_parsed_previewed_and_applied_with_undo_data() {
        let (p, store) = setup(None);
        std::fs::write(p.root.join("types.rs"), "    (&[\"tf\"], &[\n        \"*.tf\",\n    ]),\n    (&[\"tofu\"], &[\"*.tofu\"]),\n").unwrap();
        let answer = "- types.rs:4: new type instead of extending tf\n\n```\nEDIT `types.rs`\n<<<<<<< SEARCH\n        \"*.tf\",\n    ]),\n    (&[\"tofu\"], &[\"*.tofu\"]),\n=======\n        \"*.tf\", \"*.tofu\",\n    ]),\n>>>>>>> REPLACE\n```\n";
        let edits = review_edits(answer);
        assert_eq!(edits.len(), 1);
        assert!(matches!(&edits[0], ToolCall::Edit { path, search, .. } if path == "types.rs" && search.ends_with("(&[\"tofu\"], &[\"*.tofu\"]),")));
        let plans = plan_edits(&p, &edits).unwrap();
        let diff = plans[0].diff();
        assert!(diff.contains("+        \"*.tf\", \"*.tofu\",") && diff.contains("-    (&[\"tofu\"], &[\"*.tofu\"]),"), "{diff}");
        assert_eq!(std::fs::read_to_string(p.root.join("types.rs")).unwrap().matches("tofu").count(), 2, "planning writes nothing");
        assert_eq!(apply_planned(&p, &store, &plans).unwrap(), ["types.rs"]);
        assert_eq!(std::fs::read_to_string(p.root.join("types.rs")).unwrap(), "    (&[\"tf\"], &[\n        \"*.tf\", \"*.tofu\",\n    ]),\n");
        // recorded as its own session, so /undo restores the file
        let (session, task) = store.last_changing_session(&p.root).unwrap().unwrap();
        assert!(task.starts_with("/review"));
        assert_eq!(store.snapshots(session).unwrap()[0].1.as_deref().unwrap().matches("tofu").count(), 2);
        // a SEARCH that no longer matches is refused before anything is written
        assert!(plan_edits(&p, &edits).unwrap_err().contains("matches 0 places"));
        assert!(review_edits("LGTM\nLESSON: x").is_empty());
    }

    #[test]
    fn reviewer_search_copied_with_the_diff_marker_still_applies_as_shown() {
        // trial: the reviewer wrote " ///" for the context line "///" (the diff's marker kept)
        let (p, _store) = setup(None);
        std::fs::write(p.root.join("l.rs"), "/// contextual lines.\r\n///\r\n /// The default is `==`.\r\n#[derive(Clone)]\r\n").unwrap();
        let answer = "EDIT l.rs\n<<<<<<< SEARCH\n ///\n /// The default is `==`.\n=======\n ///\n/// The default is `==`.\n>>>>>>> REPLACE\n";
        let plans = plan_edits(&p, &review_edits(answer)).unwrap();
        assert_eq!(plans[0].after, "/// contextual lines.\n///\n/// The default is `==`.\n#[derive(Clone)]\n");
        // two edits to one file build on each other
        let two = "EDIT l.rs\n<<<<<<< SEARCH\n/// contextual lines.\n=======\n/// context lines.\n>>>>>>> REPLACE\nEDIT l.rs\n<<<<<<< SEARCH\n#[derive(Clone)]\n=======\n#[derive(Clone, Debug)]\n>>>>>>> REPLACE\n";
        let plans = plan_edits(&p, &review_edits(two)).unwrap();
        assert_eq!(plans.len(), 1);
        assert!(plans[0].after.starts_with("/// context lines.\n") && plans[0].after.contains("#[derive(Clone, Debug)]"));
        // an edit that changes nothing is refused instead of "applied"
        let noop = "EDIT l.rs\n<<<<<<< SEARCH\n /// The default is `==`.\n=======\n /// The default is `==`.\n>>>>>>> REPLACE\n";
        assert!(plan_edits(&p, &review_edits(noop)).unwrap_err().contains("change nothing"));
    }

    #[test]
    fn approving_review_yields_a_lesson() {
        let ok = "LGTM\nLESSON: File type globs live in crates/ignore/src/default_types.rs; extend the existing type.";
        assert_eq!(review_lesson(ok).as_deref(), Some("File type globs live in crates/ignore/src/default_types.rs; extend the existing type."));
        assert_eq!(review_lesson("**LGTM**\n\n- LESSON: `keep the list sorted`").as_deref(), Some("keep the list sorted"));
        assert!(review_lesson("- default_types.rs:289: wrong type\nLESSON: x").is_none(), "problems found: no lesson");
        assert!(review_lesson("LGTM").is_none());
    }

    #[tokio::test]
    async fn relevant_lessons_go_in_front_of_the_task() {
        let (p, store) = setup(None);
        lessons::append(&p.root, "Default file types are in default_types.rs.", "Thêm Pipfile vào loại file toml").unwrap();
        let llm = Fake { replies: RefCell::new(vec![r#"{"tool":"done","args":{"summary":"ok"}}"#]), seen: RefCell::new(vec![]) };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        run(&llm, &p, &store, &mut ui, "Thêm *.tofu vào loại file tf", &CancellationToken::new()).await.unwrap();
        let first = &llm.seen.borrow()[0];
        assert!(first[2].content.starts_with(prompt::LESSONS_HEADER) && first[2].content.contains("default_types.rs"), "{}", first[2].content);
        assert!(ui.events.iter().any(|e| matches!(e, Event::Lessons { lessons } if lessons.len() == 1)));
        // an unrelated task gets none
        let llm = Fake { replies: RefCell::new(vec![r#"{"tool":"done","args":{"summary":"ok"}}"#]), seen: RefCell::new(vec![]) };
        run(&llm, &p, &store, &mut ui, "Tăng bộ đệm lên 256 KB", &CancellationToken::new()).await.unwrap();
        assert!(!llm.seen.borrow()[0].iter().any(|m| m.content.starts_with(prompt::LESSONS_HEADER)));
    }

    #[tokio::test]
    async fn review_request_sends_the_task_and_the_whole_change() {
        let (p, store) = setup(None);
        assert_eq!(review_request(&p, &store).unwrap_err(), "no task has changed files in this project yet");
        std::fs::write(p.root.join("types.rs"), "(&[\"tf\"], &[\"*.tf\"]),\n").unwrap();
        let llm = Fake {
            replies: RefCell::new(vec![
                r#"{"tool":"edit","args":{"path":"types.rs","search":"(&[\"tf\"], &[\"*.tf\"]),","replace":"(&[\"tf\", \"tofu\"], &[\"*.tf\"]),"}}"#,
                r#"{"tool":"done","args":{"summary":"ok"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        run(&llm, &p, &store, &mut ui, "Add *.tofu to the tf type", &CancellationToken::new()).await.unwrap();
        let text = review_request(&p, &store).unwrap().0.outbound.text;
        assert!(text.contains("Task:\nAdd *.tofu to the tf type"), "{text}");
        assert!(text.contains("-(&[\"tf\"], &[\"*.tf\"]),\n+(&[\"tf\", \"tofu\"], &[\"*.tf\"]),"), "{text}");
        assert!(text.contains("--- types.rs"), "{text}");
        // a later task that changed nothing does not hide the change
        let llm = Fake { replies: RefCell::new(vec![r#"{"tool":"done","args":{"summary":"nothing"}}"#]), seen: RefCell::new(vec![]) };
        run(&llm, &p, &store, &mut ui, "look around", &CancellationToken::new()).await.unwrap();
        assert!(review_request(&p, &store).unwrap().0.outbound.text.contains("Task:\nAdd *.tofu to the tf type"));
        // a newer task that was undone shows no diff, so review falls back to the older change
        let llm = Fake {
            replies: RefCell::new(vec![
                r#"{"tool":"edit","args":{"path":"x.rs","search":"","replace":"stray\n"}}"#,
                r#"{"tool":"done","args":{"summary":"x"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        run(&llm, &p, &store, &mut ui, "unrelated edit", &CancellationToken::new()).await.unwrap();
        assert!(review_request(&p, &store).unwrap().0.outbound.text.contains("Task:\nunrelated edit"));
        std::fs::remove_file(p.root.join("x.rs")).unwrap(); // what /undo does for a created file
        assert!(review_request(&p, &store).unwrap().0.outbound.text.contains("Task:\nAdd *.tofu to the tf type"));
        // once every change is reverted there is nothing left to review
        std::fs::write(p.root.join("types.rs"), "(&[\"tf\"], &[\"*.tf\"]),\n").unwrap();
        assert_eq!(review_request(&p, &store).unwrap_err(), "the changes of recent tasks are no longer on disk (undone?)");
    }

    #[tokio::test]
    async fn asks_early_when_two_fifths_of_the_turns_changed_nothing() {
        let (mut p, store) = setup(None);
        p.config.cloud = true;
        p.config.max_turns = 6;
        let llm = Fake {
            replies: RefCell::new(vec![
                r#"{"tool":"search","args":{"pattern":"a"}}"#,
                r#"{"tool":"search","args":{"pattern":"b"}}"#,
                r#"{"tool":"search","args":{"pattern":"c"}}"#,
                r#"{"tool":"search","args":{"pattern":"d"}}"#,
                r#"{"tool":"search","args":{"pattern":"e"}}"#,
                r#"{"tool":"done","args":{"summary":"ok"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: Some("look in y.rs".into()) };
        run(&llm, &p, &store, &mut ui, "t", &CancellationToken::new()).await.unwrap();
        // asked at turn 2 of 6, and not again at 4 of 6 (one question per task)
        assert_eq!(ui.asked.len(), 1);
        assert!(ui.asked[0].reason.starts_with("2 of 6 turns used and no file changed yet"), "{}", ui.asked[0].reason);
        assert!(llm.seen.borrow()[2].last().unwrap().content.contains("look in y.rs"));
    }

    #[tokio::test]
    async fn retrieval_auto_stays_off_when_the_map_shows_every_file() {
        let (mut p, store) = setup(None);
        p.config.retrieval = Retrieval::Auto;
        p.config.repo_map = true; // tiny project: the whole map fits
        std::fs::write(p.root.join("a.rs"), "fn a() {}\n").unwrap();
        let llm = Fake { replies: RefCell::new(vec![r#"{"tool":"done","args":{"summary":"ok"}}"#]), seen: RefCell::new(vec![]) };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        run(&llm, &p, &store, &mut ui, "t", &CancellationToken::new()).await.unwrap();
        assert_eq!(llm.seen.borrow().len(), 1, "no keyword turn");
    }

    #[tokio::test]
    async fn alternating_repeats_warn_then_stop() {
        let (p, store) = setup(None);
        const A: &str = r#"{"tool":"search","args":{"pattern":"x"}}"#;
        const B: &str = r#"{"tool":"search","args":{"pattern":"x","files_only":true}}"#;
        let llm = Fake { replies: RefCell::new(vec![A, B, A, B, A, B, A, B, A]), seen: RefCell::new(vec![]) };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        let (_, out) = run(&llm, &p, &store, &mut ui, "t", &CancellationToken::new()).await.unwrap();
        assert!(matches!(out, Outcome::Failed(ref r) if r.starts_with("stuck")), "{out:?}");
        let seen = llm.seen.borrow();
        assert!(!seen[2].last().unwrap().content.contains("already made"));
        assert!(seen[3].last().unwrap().content.contains("Not run: you already made this exact call"));
        assert!(seen[7].last().unwrap().content.contains("do not repeat this call again"));
        assert_eq!(seen.len(), 9);
    }

    #[tokio::test]
    async fn repeat_after_an_edit_runs_again() {
        let (p, store) = setup(None);
        const S: &str = r#"{"tool":"search","args":{"pattern":"needle"}}"#;
        let llm = Fake {
            replies: RefCell::new(vec![
                S,
                r#"{"tool":"edit","args":{"path":"n.txt","search":"","replace":"needle"}}"#,
                S,
                S,
                r#"{"tool":"done","args":{"summary":"ok"}}"#,
            ]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        let (_, out) = run(&llm, &p, &store, &mut ui, "t", &CancellationToken::new()).await.unwrap();
        assert!(matches!(out, Outcome::Done(_)), "{out:?}");
        let seen = llm.seen.borrow();
        assert!(seen[1].last().unwrap().content.contains("no matches"));
        assert!(seen[3].last().unwrap().content.contains("n.txt:1: needle"), "{:?}", seen[3].last());
        assert!(seen[4].last().unwrap().content.contains("Not run"));
    }

    #[tokio::test]
    async fn denied_command_and_invalid_json_and_turn_limit() {
        let (mut p, store) = setup(None);
        p.config.max_turns = 3;
        let llm = Fake {
            replies: RefCell::new(vec![r#"{"tool":"run","args":{"command":"rm -rf /"}}"#, "not json", r#"{"tool":"read_file","args":{"path":"../x"}}"#]),
            seen: RefCell::new(vec![]),
        };
        let mut ui = Rec { events: vec![], approve: false, busy: vec![], asked: vec![], reply: None };
        let (_, out) = run(&llm, &p, &store, &mut ui, "t", &CancellationToken::new()).await.unwrap();
        assert!(matches!(out, Outcome::Failed(ref r) if r.contains("turn limit")), "{out:?}");
        assert!(ui.events.iter().any(|e| matches!(e, Event::Denied { .. })));
        let seen = llm.seen.borrow();
        assert!(seen[1].last().unwrap().content.contains("denied"));
        assert!(seen[2].last().unwrap().content.starts_with("Invalid tool call"));
    }
}
