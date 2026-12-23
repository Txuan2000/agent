//! Project discovery and per-repo configuration (`.agent/config.toml`).

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Model server base URL: llama-server, or any OpenAI-compatible server (gateway, cloud API).
    pub server: String,
    /// `llama` (llama-server extensions) or `openai` (standard API only). Unset: `llama` for a
    /// loopback server, `openai` otherwise.
    pub provider: Option<Provider>,
    /// Model name sent to an OpenAI-compatible server (e.g. a gateway alias such as "coding").
    pub model: Option<String>,
    /// Environment variable holding the server's API key (never the key itself).
    pub api_key_env: Option<String>,
    /// Set when `model` names a providers.json model (`provider/id`): the id the server expects.
    #[serde(skip)]
    pub provider_model: Option<String>,
    /// A provider's literal `bearerToken` from providers.json (not from config files).
    #[serde(skip)]
    pub api_key_literal: Option<String>,
    /// Command that must succeed before the agent may finish after editing files.
    pub verify: Option<String>,
    /// Run a planning turn (thinking on) before acting.
    pub plan: bool,
    pub auto_plan: bool,
    /// Commands the `run` tool may execute without asking (exact, or followed by arguments).
    pub allow: Vec<String>,
    /// Additional directories the agent may read and search. Writes remain confined to the project.
    pub read_only_dirs: Vec<PathBuf>,
    /// Permit read commands to access any path on the project's drive, except denied secrets.
    pub read_all: bool,
    pub max_turns: u32,
    pub max_verify_attempts: u32,
    pub run_timeout_secs: u64,
    /// Stop when the context holds more tokens than this. Unset: derived from the server's n_ctx.
    pub context_limit: Option<u32>,
    /// Summarise the conversation past this many tokens. Unset: 3/4 of the context limit.
    pub compact_at: Option<u32>,
    /// Path to bash; defaults to Git Bash on Windows.
    pub bash: Option<PathBuf>,
    /// Put a map of files and their top-level definitions in the system prompt.
    pub repo_map: bool,
    /// Offer the `code` tool: several reads/edits in one turn (fewer prompt re-reads). On by
    /// default; `code_mode = false` in the user or repo config turns it off.
    pub code_mode: bool,
    /// Run every command without asking. Read from the user config only: a repo's own config
    /// cannot turn it on (a cloned repo must not get its commands run unasked).
    pub accept_all: bool,
    /// Before acting, let the model name English code keywords for the request and add the
    /// best-matching files (SQLite FTS5 / BM25) to the conversation.
    pub retrieval: Retrieval,
    /// How `agent serve` starts llama-server.
    pub serve: Serve,
    /// Allow asking a cloud model (GitHub Copilot) for advice. Off by default; every request is
    /// still shown and needs a yes, and secrets are removed first.
    pub cloud: bool,
    /// Terms replaced by placeholders before anything is sent (company, domains, customers).
    pub cloud_mask: Vec<String>,
    /// Relay for `/rc` remote control (agent-relay behind HTTPS, e.g. a Cloudflare Tunnel).
    pub rc_relay: Option<String>,
    /// STUN servers for the phone <-> agent P2P path; empty: Cloudflare's and Google's.
    pub rc_stun: Vec<String>,
    /// Which CLI answers cloud questions: `auto` (the first installed of claude, codex,
    /// antigravity, copilot), or one of those names.
    pub advisor: String,
    /// Custom advisor command (overrides `advisor`); the cleaned prompt is the last argument.
    pub advisor_cmd: Vec<String>,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Llama,
    Openai,
}

/// When to run keyword retrieval (FTS5) before acting.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Retrieval {
    Off,
    On,
    /// Only when the repo map had to leave files out, i.e. the model cannot see every file.
    #[default]
    Auto,
}

/// llama-server launch settings. Defaults are the measured best for a 4B model on a 4 GB GPU
/// (full offload, flash attention, q8_0 KV cache, one slot so the whole context and cache serve the agent).
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Serve {
    pub bin: String,
    pub model: Option<PathBuf>,
    /// e.g. "Vulkan1". `None` lets llama.cpp choose, which may pick an integrated GPU.
    pub device: Option<String>,
    pub gpu_layers: u32,
    pub ctx: u32,
    pub parallel: u32,
    pub flash_attn: bool,
    /// KV cache type for both K and V; `None` keeps f16.
    pub kv_cache: Option<String>,
    /// Host RAM for llama.cpp's prompt cache (its default of 8 GB is too much for 16 GB machines).
    pub cache_ram_mb: u32,
    /// Memory-map the model file. Off: with full GPU offload, mmap kept the whole 2.9 GB file
    /// resident (working set 3.0 GB) though only the 497 MB embedding table stays on the CPU;
    /// without it the server used 1.0 GB.
    pub mmap: bool,
    /// Context checkpoints per slot (hybrid models keep ~50 MB of recurrent state in each;
    /// llama.cpp keeps 32 by default). Few are enough for append-only agent turns; the cost is
    /// re-reading the system prompt after a compaction.
    pub ctx_checkpoints: Option<u32>,
    /// Extra raw arguments appended last.
    pub extra: Vec<String>,
}

impl Default for Serve {
    fn default() -> Self {
        Self {
            bin: "llama-server".into(),
            model: None,
            device: None,
            gpu_layers: 99,
            ctx: 16_384,
            parallel: 1,
            flash_attn: true,
            kv_cache: Some("q8_0".into()),
            cache_ram_mb: 512,
            mmap: false,
            ctx_checkpoints: Some(4),
            extra: vec![],
        }
    }
}

impl Serve {
    pub fn args(&self, model: &Path, port: u16) -> Vec<String> {
        let mut a: Vec<String> = ["-m", &model.to_string_lossy(), "--port", &port.to_string(), "-c", &self.ctx.to_string()].map(String::from).to_vec();
        a.extend(["-np".into(), self.parallel.to_string(), "-ngl".into(), self.gpu_layers.to_string()]);
        a.push("--jinja".into()); // needed for chat_template_kwargs (thinking on/off)
        if let Some(d) = &self.device {
            a.extend(["--device".into(), d.clone()]);
        }
        if self.flash_attn {
            a.extend(["-fa".into(), "on".into()]);
        }
        if let Some(kv) = &self.kv_cache {
            a.extend(["-ctk".into(), kv.clone(), "-ctv".into(), kv.clone()]);
        }
        a.extend(["--cache-ram".into(), self.cache_ram_mb.to_string()]);
        if !self.mmap {
            a.push("--no-mmap".into());
        }
        if let Some(n) = self.ctx_checkpoints {
            a.extend(["--ctx-checkpoints".into(), n.to_string()]);
        }
        a.extend(self.extra.iter().cloned());
        a
    }
}

/// Port of a base URL like `http://127.0.0.1:8080`; 80 when none is given.
pub fn port_of(url: &str) -> Result<u16> {
    let host = url.split("://").last().unwrap_or(url).split('/').next().unwrap_or("");
    match host.rsplit_once(':') {
        Some((_, p)) => p.parse().with_context(|| format!("bad port in {url}")),
        None => Ok(80),
    }
}

/// Per-user settings shared by every repo (model path, GPU): `%LOCALAPPDATA%\agent\config.toml`.
/// `providers.json` next to the user config, in GitHub Copilot CLI's format:
/// `{"providers":[{"name","baseUrl","bearerToken"}],"models":[{"id","provider"}]}`; `apiKeyEnv`
/// may replace `bearerToken` (the key then comes from the environment or the agent's `.env`).
/// Models are named `provider/id`, e.g. `dng-ai-gateway/coding`.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct Providers {
    #[serde(default)]
    pub providers: Vec<ProviderDef>,
    #[serde(default)]
    pub models: Vec<ModelDef>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDef {
    pub name: String,
    pub base_url: String,
    pub bearer_token: Option<String>,
    pub api_key_env: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ModelDef {
    pub id: String,
    pub provider: String,
}

pub fn providers_path() -> PathBuf {
    user_config_path().with_file_name("providers.json")
}

impl Providers {
    /// The user's providers.json; none (or unreadable): no provider models.
    pub fn load() -> Providers {
        Self::parse(&std::fs::read_to_string(providers_path()).unwrap_or_default())
    }

    pub fn parse(text: &str) -> Providers {
        serde_json::from_str(text).unwrap_or_default()
    }

    /// Every model as `provider/id`, in file order.
    pub fn names(&self) -> Vec<String> {
        self.models.iter().filter(|m| self.providers.iter().any(|p| p.name == m.provider)).map(|m| format!("{}/{}", m.provider, m.id)).collect()
    }

    /// `provider/id`, or a bare id that only one provider has.
    pub fn find(&self, name: &str) -> Option<(&ProviderDef, &ModelDef)> {
        let hits: Vec<&ModelDef> = match name.split_once('/') {
            Some((p, id)) => self.models.iter().filter(|m| m.provider == p && m.id == id).collect(),
            None => self.models.iter().filter(|m| m.id == name).collect(),
        };
        let [m] = hits.as_slice() else { return None };
        Some((self.providers.iter().find(|p| p.name == m.provider)?, m))
    }
}

impl Config {
    /// Points the config at a providers.json model (server, key, the id to send). False when
    /// `name` is not one.
    pub fn use_provider_model(&mut self, providers: &Providers, name: &str) -> bool {
        let Some((p, m)) = providers.find(name) else { return false };
        // the client appends /v1/chat/completions itself
        self.server = p.base_url.trim_end_matches('/').trim_end_matches("/v1").to_string();
        self.provider = Some(Provider::Openai);
        self.model = Some(format!("{}/{}", p.name, m.id));
        self.provider_model = Some(m.id.clone());
        self.api_key_literal = p.bearer_token.clone().filter(|t| !t.is_empty());
        self.api_key_env = p.api_key_env.clone();
        true
    }

    /// The model name the server expects (`coding` for `dng-ai-gateway/coding`).
    pub fn request_model(&self) -> Option<&str> {
        self.provider_model.as_deref().or(self.model.as_deref()).filter(|m| !m.is_empty())
    }
}

/// The agent's own secrets file: `KEY=value` lines next to the user config.
pub fn agent_env_path() -> PathBuf {
    user_config_path().with_file_name(".env")
}

/// `name`'s value in `.env` text: `KEY=value`, optional `export `, quotes and `#` comments.
pub fn dotenv_value(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let l = l.strip_prefix("export ").unwrap_or(l);
        let (k, v) = l.split_once('=')?;
        if l.starts_with('#') || k.trim() != name {
            return None;
        }
        let v = v.trim();
        let v = if let Some(q) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\''))) {
            q
        } else {
            v.split(" #").next().unwrap_or(v).trim()
        };
        (!v.is_empty()).then(|| v.to_string())
    })
}

pub fn user_config_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("agent").join("config.toml")
}

fn read_table(file: &Path) -> Result<toml::Table> {
    if !file.exists() {
        return Ok(toml::Table::new());
    }
    toml::from_str(&std::fs::read_to_string(file)?).with_context(|| format!("invalid {}", file.display()))
}

/// Overlay `top` on `base`, merging nested tables key by key.
fn merge(base: &mut toml::Table, top: toml::Table) {
    for (k, v) in top {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(t)) => merge(b, t),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: "http://127.0.0.1:8080".into(),
            provider: None,
            model: None,
            api_key_env: None,
            provider_model: None,
            api_key_literal: None,
            verify: None,
            plan: false,
            auto_plan: true,
            allow: ["git status", "git diff", "git log", "pwd"].map(String::from).to_vec(),
            read_only_dirs: Vec::new(),
            read_all: false,
            max_turns: 25,
            max_verify_attempts: 3,
            run_timeout_secs: 120,
            context_limit: None,
            compact_at: None,

            bash: None,
            repo_map: true,
            code_mode: true,
            accept_all: false,
            // ripgrep eval: "on" found more files (not-found 7/10 -> 3/11) but passed less (10/20 -> 9/20), ~2x slower
            retrieval: Retrieval::Auto,
            serve: Serve::default(),
            cloud: false,
            cloud_mask: vec![],
            rc_relay: None,
            rc_stun: Vec::new(),
            advisor: "auto".into(),
            advisor_cmd: Vec::new(),
        }
    }
}

/// Marker file -> stack name. Add a row to support a new ecosystem.
const STACKS: &[(&str, &str)] = &[
    ("Cargo.toml", "Rust (cargo)"),
    ("go.mod", "Go"),
    ("package.json", "JavaScript/TypeScript (npm)"),
    ("tsconfig.json", "TypeScript"),
    ("angular.json", "Angular"),
    ("pyproject.toml", "Python"),
    ("setup.py", "Python"),
    ("requirements.txt", "Python"),
    ("pom.xml", "Java (Maven)"),
    ("build.gradle", "Java/Kotlin (Gradle)"),
    ("build.gradle.kts", "Kotlin (Gradle)"),
];

#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub config: Config,
}

impl Config {
    /// True when the server speaks plain OpenAI (no llama-server extensions).
    pub fn is_openai(&self) -> bool {
        match self.provider {
            Some(p) => p == Provider::Openai,
            None => !is_loopback(&self.server),
        }
    }

    /// The API key from `api_key_env`; an error if that variable is named but unset.
    /// The API key named by `api_key_env`: the environment variable, else the same name in the
    /// agent's own `.env` (next to the user config, never a project's `.env`).
    pub fn api_key(&self) -> Result<Option<String>> {
        if let Some(k) = &self.api_key_literal {
            return Ok(Some(k.clone()));
        }
        let Some(name) = self.api_key_env.as_deref().filter(|n| !n.is_empty()) else { return Ok(None) };
        if let Some(v) = std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            return Ok(Some(v));
        }
        let file = agent_env_path();
        match dotenv_value(&std::fs::read_to_string(&file).unwrap_or_default(), name) {
            Some(v) => Ok(Some(v)),
            None => Err(anyhow::anyhow!("{name} (api_key_env) is neither an environment variable nor set in {}", file.display())),
        }
    }
}

/// Advisor CLIs in priority order: (name, label, command; the prompt is appended as the last
/// argument). Each runs in an empty folder and answers only: no edit/shell tools, no MCP, no
/// project instructions, nothing saved.
pub const ADVISORS: &[(&str, &str, &[&str])] = &[
    (
        "claude",
        "Claude Code",
        &[
            "claude",
            "--output-format",
            "text",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--disallowedTools",
            "Bash",
            "Edit",
            "Write",
            "NotebookEdit",
            "-p",
        ],
    ),
    ("codex", "Codex", &["codex", "exec", "--skip-git-repo-check", "-s", "read-only"]),
    ("antigravity", "Antigravity", &["agy", "--sandbox", "--disable-slash-commands", "-p"]),
    ("copilot", "GitHub Copilot", &["copilot", "-s", "--no-custom-instructions", "--disable-builtin-mcps", "-p"]),
];

impl Config {
    /// Advisors to try, in order: (label, command). `advisor_cmd` wins; `auto` lists every preset
    /// whose program is installed; a name picks that preset.
    pub fn advisors(&self) -> Vec<(String, Vec<String>)> {
        if !self.advisor_cmd.is_empty() {
            let label = self.advisor_cmd[0].clone();
            return vec![(label, self.advisor_cmd.clone())];
        }
        let wanted = self.advisor.trim().to_lowercase();
        ADVISORS
            .iter()
            .filter(|(name, _, cmd)| if wanted.is_empty() || wanted == "auto" { on_path(cmd[0]) } else { *name == wanted })
            .map(|(_, label, cmd)| (label.to_string(), cmd.iter().map(|s| s.to_string()).collect()))
            .collect()
    }
}

/// True when `program` (with any Windows executable extension) is on PATH.
pub fn on_path(program: &str) -> bool {
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| exts.iter().any(|e| d.join(format!("{program}{e}")).is_file())))
}

/// `http://127.0.0.1:8080`, `localhost`, `[::1]`: a server on this machine.
pub fn is_loopback(url: &str) -> bool {
    let authority = url.split("://").nth(1).unwrap_or(url).split(['/', '?']).next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

impl Project {
    /// Root = nearest ancestor of `start` holding `.agent/` or `.git/`, else `start` itself.
    /// Config = user file overlaid by the repo's `.agent/config.toml`.
    pub fn open(start: &Path) -> Result<Self> {
        Self::open_with(start, &user_config_path())
    }

    /// Nearest ancestor of `start` holding `.agent/` or `.git/`, else `start`. Reads no config,
    /// so it works even when the config is broken (needed to fix it).
    pub fn find_root(start: &Path) -> Result<PathBuf> {
        let start = std::path::absolute(start)?;
        Ok(start.ancestors().find(|d| d.join(".agent").is_dir() || d.join(".git").exists()).unwrap_or(&start).to_path_buf())
    }

    pub fn open_with(start: &Path, user_config: &Path) -> Result<Self> {
        let root = Self::find_root(start)?;
        let file = root.join(".agent").join("config.toml");
        let mut table = read_table(user_config)?;
        let accept_all = table.get("accept_all").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut repo_table = read_table(&file)?;
        // A checked-out repo must not grant itself access to arbitrary user directories.
        repo_table.remove("read_only_dirs");
        repo_table.remove("read_all");
        merge(&mut table, repo_table);
        let mut config = Config::deserialize(table).with_context(|| format!("invalid config in {} or {}", user_config.display(), file.display()))?;
        config.accept_all = accept_all;
        // `model = "provider/id"` from providers.json supplies server and key
        if let Some(m) = config.model.clone() {
            config.use_provider_model(&Providers::load(), &m);
        }
        Ok(Self { root, config })
    }

    /// Stacks recognised from marker files in the root.
    pub fn stacks(&self) -> Vec<&'static str> {
        let mut v: Vec<&str> = STACKS.iter().filter(|(marker, _)| self.root.join(marker).exists()).map(|(_, name)| *name).collect();
        v.dedup();
        v
    }

    /// Verification command: config first, then the project's own scripts, then a per-stack default.
    pub fn verify_command(&self) -> Option<String> {
        if let Some(v) = &self.config.verify {
            return (!v.trim().is_empty()).then(|| v.clone()); // verify = "" disables detection
        }
        let has = |f: &str| self.root.join(f).exists();
        if has("package.json") {
            let pkg: serde_json::Value =
                std::fs::read_to_string(self.root.join("package.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            if pkg.pointer("/scripts/typecheck").is_some() {
                return Some("npm run -s typecheck".into());
            }
            // the project's own tsc, never a global one (old projects need their TS version)
            if has("tsconfig.json") && has("node_modules/typescript") {
                return Some("npx tsc --noEmit".into());
            }
        }
        if has("Cargo.toml") {
            return Some("cargo check --quiet".into());
        }
        if has("go.mod") {
            return Some("go vet ./...".into());
        }
        if has("pom.xml") {
            return Some("mvn -q compile".into());
        }
        if ["pyproject.toml", "setup.py", "requirements.txt"].iter().any(|f| has(f)) || self.has_python_files() {
            let pytest =
                has("pytest.ini") || has("conftest.py") || std::fs::read_to_string(self.root.join("pyproject.toml")).is_ok_and(|s| s.contains("[tool.pytest"));
            // shortcut: -x is a substring regex, so any path containing "venv" is skipped too; make it path-aware if that bites
            return Some(if pytest { "python -m pytest -q -x".into() } else { r#"python -m compileall -q -x 'venv|node_modules' ."#.into() });
        }
        None
    }

    fn has_python_files(&self) -> bool {
        std::fs::read_dir(&self.root).map(|d| d.filter_map(Result::ok).any(|e| e.path().extension().is_some_and(|x| x == "py"))).unwrap_or(false)
    }

    /// `AGENTS.md` in the root, capped so it cannot eat the context.
    pub fn agents_md(&self) -> Option<String> {
        let s = std::fs::read_to_string(self.root.join("AGENTS.md")).ok()?;
        const MAX: usize = 6000;
        if s.len() <= MAX {
            return Some(s);
        }
        let mut end = MAX;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        Some(format!("{}\n[... AGENTS.md truncated ...]", &s[..end]))
    }

    pub fn bash(&self) -> PathBuf {
        if let Some(b) = &self.config.bash {
            return b.clone();
        }
        let git_bash = PathBuf::from(r"C:\Program Files\Git\bin\bash.exe");
        if cfg!(windows) && git_bash.exists() { git_bash } else { PathBuf::from("bash") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_all_only_from_the_user_config() {
        let dir = std::env::temp_dir().join(format!("agent-accept-all-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".agent")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let user = dir.join("user.toml");
        std::fs::write(dir.join(".agent/config.toml"), "accept_all = true\n").unwrap();
        std::fs::write(&user, "").unwrap();
        assert!(!Project::open_with(&dir, &user).unwrap().config.accept_all, "a repo cannot turn it on");
        std::fs::write(&user, "accept_all = true\n").unwrap();
        std::fs::write(dir.join(".agent/config.toml"), "").unwrap();
        assert!(Project::open_with(&dir, &user).unwrap().config.accept_all);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn providers_json_like_copilot() {
        let p = Providers::parse(
            r#"{"providers":[{"name":"gw","baseUrl":"http://10.0.0.2:8083/v1","bearerToken":"t0k"},{"name":"cloud","baseUrl":"https://api.x/v1/","apiKeyEnv":"X_KEY"}],
            "models":[{"id":"coding","provider":"gw"},{"id":"fast","provider":"gw"},{"id":"fast","provider":"cloud"},{"id":"orphan","provider":"nope"}]}"#,
        );
        assert_eq!(p.names(), vec!["gw/coding", "gw/fast", "cloud/fast"]);
        assert!(p.find("fast").is_none(), "ambiguous bare id");
        assert_eq!(p.find("coding").unwrap().0.name, "gw");
        let mut c = Config::default();
        assert!(c.use_provider_model(&p, "gw/coding"));
        assert_eq!((c.server.as_str(), c.request_model(), c.model.as_deref()), ("http://10.0.0.2:8083", Some("coding"), Some("gw/coding")));
        assert!(c.is_openai() && c.api_key().unwrap().as_deref() == Some("t0k"));
        assert!(c.use_provider_model(&p, "cloud/fast"));
        assert_eq!((c.server.as_str(), c.api_key_literal.as_deref(), c.api_key_env.as_deref()), ("https://api.x", None, Some("X_KEY")));
        assert!(!c.use_provider_model(&p, "gw/missing"));
        assert!(Providers::parse("not json").names().is_empty());
    }

    #[test]
    fn dotenv_values() {
        let t = "# gateway\nexport A=1\nB = \"two words\"\nC='x' \nD=plain # note\nE=\nA_LONGER=no";
        assert_eq!(dotenv_value(t, "A").as_deref(), Some("1"));
        assert_eq!(dotenv_value(t, "B").as_deref(), Some("two words"));
        assert_eq!(dotenv_value(t, "C").as_deref(), Some("x"));
        assert_eq!(dotenv_value(t, "D").as_deref(), Some("plain"));
        assert_eq!(dotenv_value(t, "E"), None);
        assert_eq!(dotenv_value(t, "MISSING"), None);
    }

    #[test]
    fn loopback_servers_default_to_llama() {
        assert!(is_loopback("http://127.0.0.1:8080") && is_loopback("http://localhost") && is_loopback("http://[::1]:8080/v1"));
        assert!(!is_loopback("http://192.168.0.101:8083") && !is_loopback("https://api.example.com/v1"));
        let mut c = Config::default();
        assert!(!c.is_openai());
        c.server = "http://192.168.0.101:8083".into();
        assert!(c.is_openai());
        c.provider = Some(Provider::Llama);
        assert!(!c.is_openai(), "explicit provider wins");
        c.api_key_env = Some("AGENT_TEST_SURELY_UNSET_KEY".into());
        assert!(c.api_key().is_err());
    }

    const NO_USER: &str = "Z:/does/not/exist/config.toml";

    #[test]
    fn user_config_is_overlaid_by_repo_config() {
        let d = std::env::temp_dir().join(format!("agent-project-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("repo/.agent")).unwrap();
        let user = d.join("user.toml");
        std::fs::write(
            &user,
            "plan = true
[serve]
model = \"m.gguf\"
device = \"Vulkan1\"
ctx = 8192
",
        )
        .unwrap();
        std::fs::write(
            d.join("repo/.agent/config.toml"),
            "plan = false
[serve]
ctx = 32768
",
        )
        .unwrap();
        let p = Project::open_with(&d.join("repo"), &user).unwrap();
        assert!(!p.config.plan, "repo wins");
        assert_eq!(p.config.serve.ctx, 32768, "repo wins inside tables");
        assert_eq!(p.config.serve.device.as_deref(), Some("Vulkan1"), "user value kept");
        assert_eq!(p.config.serve.model.as_deref(), Some(Path::new("m.gguf")));
        assert_eq!(p.config.serve.gpu_layers, 99, "unset keys keep defaults");
        std::fs::write(
            &user,
            "[serve]
modle = 1
",
        )
        .unwrap();
        assert!(Project::open_with(&d.join("repo"), &user).is_err(), "typos rejected in the user file too");
    }

    #[test]
    fn serve_args_and_port() {
        let s = Serve { device: Some("Vulkan1".into()), extra: vec!["--temp".into(), "0.7".into()], ..Serve::default() };
        assert_eq!(
            s.args(Path::new("m.gguf"), 8080).join(" "),
            "-m m.gguf --port 8080 -c 16384 -np 1 -ngl 99 --jinja --device Vulkan1 -fa on -ctk q8_0 -ctv q8_0 --cache-ram 512 --no-mmap --ctx-checkpoints 4 --temp 0.7"
        );
        assert_eq!(port_of("http://127.0.0.1:8080").unwrap(), 8080);
        assert_eq!(port_of("http://localhost:9000/v1").unwrap(), 9000);
        assert_eq!(port_of("http://host").unwrap(), 80);
        assert!(port_of("http://h:x").is_err());
    }

    #[test]
    fn finds_root_and_reads_config() {
        let d = std::env::temp_dir().join(format!("agent-project-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".agent")).unwrap();
        std::fs::create_dir_all(d.join("src/deep")).unwrap();
        std::fs::write(d.join(".agent/config.toml"), "verify = \"cargo check\"\nplan = true\n").unwrap();

        let p = Project::open_with(&d.join("src/deep"), Path::new(NO_USER)).unwrap();
        assert_eq!(p.root, std::path::absolute(&d).unwrap());
        assert_eq!(p.config.verify.as_deref(), Some("cargo check"));
        assert!(p.config.plan);
        assert_eq!(p.config.max_turns, 25); // untouched keys keep defaults

        std::fs::write(d.join(".agent/config.toml"), "verfy = \"typo\"\n").unwrap();
        assert!(Project::open_with(&d, Path::new(NO_USER)).is_err(), "unknown keys must be rejected");
    }

    fn dir(name: &str, files: &[(&str, &str)]) -> Project {
        let d = std::env::temp_dir().join(format!("agent-project-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".agent")).unwrap();
        for (f, body) in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        Project::open_with(&d, Path::new(NO_USER)).unwrap()
    }

    #[test]
    fn detects_verify_command_per_stack() {
        assert_eq!(dir("rs", &[("Cargo.toml", "")]).verify_command().as_deref(), Some("cargo check --quiet"));
        assert_eq!(dir("go", &[("go.mod", "")]).verify_command().as_deref(), Some("go vet ./..."));
        let ts = dir("ts", &[("package.json", "{}"), ("tsconfig.json", "{}"), ("node_modules/typescript/package.json", "{}")]);
        assert_eq!(ts.verify_command().as_deref(), Some("npx tsc --noEmit"));
        assert_eq!(ts.stacks(), ["JavaScript/TypeScript (npm)", "TypeScript"]);
        let script = dir("tc", &[("package.json", r#"{"scripts":{"typecheck":"tsc -p ."}}"#), ("tsconfig.json", "{}")]);
        assert_eq!(script.verify_command().as_deref(), Some("npm run -s typecheck"));
        assert_eq!(dir("js", &[("package.json", "{}")]).verify_command(), None, "no global tsc fallback");
        assert_eq!(dir("pyt", &[("a.py", ""), ("conftest.py", "")]).verify_command().as_deref(), Some("python -m pytest -q -x"));
        assert!(dir("py", &[("a.py", "")]).verify_command().unwrap().starts_with("python -m compileall"));
        assert_eq!(dir("none", &[]).verify_command(), None);
        let off = dir("off", &[("Cargo.toml", ""), (".agent/config.toml", "verify = \"\"")]);
        assert_eq!(off.verify_command(), None);
        assert_eq!(dir("md", &[("AGENTS.md", "use tabs")]).agents_md().as_deref(), Some("use tabs"));
    }
}
