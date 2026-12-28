# Local coding agent

Coding agent for Windows in [Dungeon](dg/) (`.dg`) on a local model served by llama-server. Needs `dg` 0.1.4.

## Install

```
make install     # builds dg/ and copies agent.exe to ~/.cargo/bin; rerun after every change
```

## Make (Windows)

`make help` lists the targets: `build`, `install`, `check`, `test`, `verify`, `eval`, `relay`, `relay-run`, `pi` (arm64
relay, web page and relay.yml), `android` (`RELAY_HOST=… LAN_HOSTS=…`), `android-install DEVICE=ip:port`, `clean`.
Recipes run in PowerShell. Without make, in `dg/`:

```
dg build --release                                       # build/windows-x64/agent.exe
dg build src/relay_main.dg --release -o relay.exe        # add --target linux-arm64 for a Raspberry Pi
dg test src/tests.dg
dg verify src/main.dg                                    # proves the functions that carry requires/ensures/invariant
```

## Interactive console

```
agent                      # in a project folder
```

It looks and works like Claude Code: type a task, follow up in the same conversation (the prompt cache is reused).

- `/model` opens a list of the models: ↑↓ or a number, Enter to switch, Esc to keep the current one.
- `/` opens the list of commands, `@` the list of files (`@path` adds the file to the request), `!command` runs a bash
  command at once, `?` shows the shortcuts. ↑↓ choose, Tab or Enter accepts, Esc closes.
- **Shift+Tab cycles the modes**: *manual* asks before every edit and command, *accept edits* (the default) asks only
  before commands, *plan* reads files, shows a plan and waits for your answer before it changes anything.
  `/accept-all` runs everything without asking and adds that mode to the cycle.
- Ctrl+O opens the full transcript, with the results that are shortened on the screen.
- **`/tui fullscreen`** keeps the input at the bottom of the window, and the conversation scrolls above it: mouse wheel or
  PgUp/PgDn, Ctrl+Home for the start, Ctrl+End for the latest, Ctrl+L to redraw. The choice is saved; `/tui default` goes back.
  The conversation is printed to the normal window when you leave. The agent then gets the mouse: hold Shift to select text. Clicks do nothing.
- Esc or Ctrl+C cancels the running task. Prompts typed while a task runs wait in a queue. Esc twice clears the input,
  Ctrl+C twice exits.
- Shift+Enter, or `\` at the end of a line, adds a line. ↑/↓ recall earlier prompts (saved in
  `%LOCALAPPDATA%\agent\prompts.jsonl`), Ctrl+R searches them.

If the model server is not running you are asked to start it; a server started here stops when you exit. Git Bash's own
window (mintty) only gets a plain mode, so use Windows Terminal. Long conversations are summarised automatically at
`compact_at` tokens.

## Asking a cloud advisor (optional, off by default)

With `cloud = true` in a repo's `.agent/config.toml`, the agent may ask a stronger cloud model for advice
when verification fails twice or it is stuck, and `/ask <question>` asks directly. The local model still
does the work; the cloud model only advises. Before anything leaves the machine:

1. secret files (`.env`, keys) are never read by the agent at all;
2. every value from the repo's `.env*` files, also in subfolders, and from secret-named environment variables is removed;
3. common credential formats (API keys, tokens, JWTs, private keys, `user:pass@` URLs) are masked;
4. terms in `cloud_mask` become `TERM_n` and are restored in the answer;
5. only the task and the last few steps are sent, never the whole conversation or files;
6. anything that still looks like a credential blocks the request;
7. **you see exactly the text that would be sent and must answer `y` (CLI) or click "Send to Copilot"
   (VS Code); `--yes` does not apply and unattended runs never send.**

The CLI asks the first installed advisor in this order: **Claude Code** (`claude`), **Codex** (`codex`),
**Antigravity** (`agy`), **GitHub Copilot** (`copilot`); if one cannot answer, the next is tried. Each runs in an
empty folder, answer-only (no edit/shell tools, no MCP, nothing saved). `advisor = "claude"` pins one;
`advisor_cmd = [...]` uses any other CLI (prompt appended). The question asks for a fixed answer format
(`CAUSE` / `STEPS` / `EDITS` / `CONFIDENCE`), which is reduced to those parts before the local model sees it.
VS Code uses the Copilot models of the VS Code Language Model API (sign in to Copilot in VS Code).
Filtering cannot catch a hard-coded secret in an unknown format: read the preview.

## Code mode (on by default)

Besides one tool call per turn, the model may send a `code` tool call: a block of
`repo.read/search` and `edit.replace/insert_after/insert_before/create/delete` calls run in one turn, through the
same tools (path checks, secret blocking, undo). Eval on Qwen3.5-4B, 30 tasks: pass 62% vs 48% without it,
~6K vs ~13.5K prompt tokens per task, 8.9 vs 12.8 turns. `code_mode = false` (user or repo config) turns it
off; then the prompt and grammar are exactly what they were before.

## Hand a task to another agent

`/claude`, `/codex`, `/copilot` and `/antigravity` followed by a task start the agent of that name, if it is installed and signed in.
Its messages and actions appear in the console (and on the phone).

- **It works on a copy of the project**, in a temporary folder. The copy leaves out secret files such as `.env`, what `.gitignore`
  excludes, links (symbolic links and junctions), the git history, and settings that other agents would run from the project (`.claude`, `.codex`, `.mcp.json` and the like).
- When it is finished, its changes come into the project like the agent's own edits: manual mode asks for every file, your
  `PreToolUse` and `PostToolUse` hooks run, a file that you changed in the meantime is left alone, and the verify command runs.
  `/undo` takes everything back, also binary files. A changed file that is behind a link, or a copy that was emptied or replaced,
  is reported and not taken over.
- **Environment variables with a secret-looking name are blanked for it**, except the usual sign-in variables of these agents
  (such as `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GH_TOKEN`).
- If it is cancelled (Esc) or fails, nothing in the project changes.
- The same command again goes on in the same session; `/clear` starts a new one. The local model gets the answer and the list of
  changed files, so you can go on from there.
- **What it reads goes to its own service.** You confirm this once per agent and console.
- What it may do is up to your own settings for it: nobody is asked while it runs. The copy is not a sandbox: an agent that may run commands
  or read other folders can still reach the rest of the disk.
- Without ignored folders such as `node_modules` it often cannot run the project's tests; the verify command runs in the project afterwards.
- It is not available in plan mode, and the local model cannot start it. A project with more than 20,000 files or 1 GB is refused.

## Hooks

Hooks are your own commands that run around the agent's actions, in the format of Claude Code. Put them in
`%LOCALAPPDATA%\agent\hooks.json`; `/hooks` lists them. Restart `agent` after a change. A repo cannot add hooks: the agent
does not read them from the project folder.

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "grep -q 'git push' && { echo 'do not push' >&2; exit 2; }; exit 0" }] }
    ],
    "PostToolUse": [
      { "matcher": "Edit|Write", "hooks": [{ "type": "command", "command": "npx prettier --write .", "timeout": 30 }] }
    ]
  }
}
```

| Event | Runs | Exit code 2 |
|---|---|---|
| `UserPromptSubmit` | before a request starts; what it prints is added to the request | the request does not start |
| `PreToolUse` | before a tool, and before you are asked for approval | the tool does not run |
| `PostToolUse` | after a tool that succeeded | the model reads the problem |
| `Stop` | when the task is finished | the agent goes on with the task |

- The tools are `Bash`, `Read`, `Grep`, `Edit` (change a file) and `Write` (create a file). `matcher` is a regular
  expression for the whole name; without it the hook runs for every tool.
- The command runs in Git Bash in the project folder and gets a JSON object on stdin: `hook_event_name`, `cwd`,
  `session_id`, `tool_name`, `tool_input`, `tool_response`, `prompt`, `stop_hook_active`. `$CLAUDE_PROJECT_DIR` is the project.
- With exit code 2 the model reads stderr. A JSON answer on stdout also works: `decision`, `reason`, `continue`,
  `permissionDecision` = `deny`, `additionalContext`. `allow` does not skip the approval; `ask` and `updatedInput` block
  the tool, because they are not supported.
- **Any other exit code, or no answer in `timeout` seconds (60, at most 600), is shown but does not stop the agent.** A hook that must
  protect something has to end with 2.
- Hooks do not run for the verify command, for a command that you type (`!command`, `/bash`), or for a cancelled or failed task.
  `/undo` restores the files that the agent edited, not other files that a hook changed.

## Remote control from a phone (`/rc`)

`/rc` in the console lets a phone drive the session: send tasks (queued while one runs), watch the steps
and the answer, approve commands and cloud questions, stop the task, switch the model. `/rc stop` ends it.

- **One phone per QR code, once.** The phone that scans it first is handed a fresh session token
  (encrypted, only to that phone) and the agent moves to it; the QR page is deleted and the code
  leads nowhere afterwards. That phone reconnects on its own (and scanning the same code again on
  it resumes the session). Another phone: `/rc stop`, then `/rc`.
- **No open port on your computer.** The agent connects out to an `agent-relay` you host (e.g. on a
  Raspberry Pi behind Cloudflare Tunnel). Phone and agent then open a **WebRTC data channel** (direct P2P;
  STUN: `rc_stun`); when NAT blocks it, messages go through the relay **encrypted end to end**
  (AES-256-GCM, key from the session token), so the relay only forwards ciphertext. The WebRTC offer and answer are
  encrypted the same way, and a message that arrives twice is ignored.
- **The relay checks who joins.** The first agent in a room owns it with a random key; nobody else can take its place,
  also for 10 minutes after it disconnects. A phone must prove that it has the token. Malformed messages end the
  connection. An unused QR code expires after 10 minutes.
- **A new token per `/rc`.** It lives only in the link's `#fragment` (never sent to a server) and in the QR
  code shown on the computer; the relay room is `sha256(token)`. Anyone with the link controls the session
  until `/rc stop`.
- **What this does not cover:** the relay also serves the page, so a relay you do not control could serve a changed page
  that steals the token. On plain HTTP (LAN) anyone on the network path can do the same: use HTTPS outside a network you
  trust. A relay can also hold back a message and deliver it later.
- **Update the relay together with the agent.** This agent works with an older relay (through the relay only, no P2P);
  this relay refuses older agents.
- Set the relay once: `rc_relay = "https://rc.example.com"` (`agent config --user`), or `/rc <url>`.
  `AGENT_RC_NO_BROWSER=1` skips opening the QR page.

**Relay on a Pi** (`deploy/relay/`): `make pi` cross-compiles from Windows and fills `deploy/relay/out/` with one arm64
binary, `relay.yml` and the `web/` folder of the phone page. Copy that folder to the Pi and run `agent-relay` from it with
your own service tooling (64-bit Raspberry Pi OS; `chmod +x agent-relay` after copying); `server.web` in `relay.yml` names another page folder.
`relay.yml` works like dng-ai-gateway's `gateway.yml`: `server.addr` (default `0.0.0.0:8084`), limits, and
`android.sha256_cert_fingerprints` (printed by `android/build.sh`, so QR links open the app directly);
strings may use `${NAME:-default}`, filled from the environment or a `.env` beside it. Put any HTTPS
entrance you like in front of it (WebSockets must pass through).

**Android app** (`android/`, a WebView on the relay page; no Gradle, built with the SDK's aapt2/javac/d8):
`RELAY_HOST=rc.example.com ./android/build.sh`, then install over Wi-Fi debugging:
`./android/install.sh <phone-ip:port> [<pair-ip:port> <code>]`. QR links to the relay open in the app.

**On the LAN** (no Cloudflare needed): the relay listens on `0.0.0.0:8084`; run `/rc http://<relay-lan-ip>:8084`
and scan the QR code. Build the app with that host so the link opens in it and plain HTTP is allowed to it
only: `LAN_HOSTS=192.168.0.104,192.168.0.101 RELAY_HOST=rc.example.com ./android/build.sh`. Without
WebCrypto (plain HTTP), the page uses `jscrypto.js` (checked against WebCrypto: `node dg/web/jscrypto.test.mjs`).

## Run the model

```
agent config --user        # once: set model path and GPU under [serve]
agent serve                # starts llama-server with the tuned flags; Ctrl+C stops it
agent serve --dry-run      # print the command only
```

`agent serve` refuses to start a second server: two instances on the 4 GB GPU drop generation from ~40 to ~3
tokens/s. It warns when the model does not fit the GPU's free memory, and the server is tied to the `agent`
process, so closing the window never leaves an orphan holding VRAM. Defaults `mmap = false` and `ctx_checkpoints = 4` keep
the server at ~1 GB of system RAM instead of 3-6 GB (mmap kept the whole model file resident; each
checkpoint of the hybrid model holds ~50 MB). Log: `%LOCALAPPDATA%\agent\llama-server.log`.

## Use a gateway or cloud API instead of llama-server

Any OpenAI-compatible server works (e.g. dng-ai-gateway). In `agent config --user` (or a repo's `.agent/config.toml`):

```toml
server = "http://192.168.0.101:8083"
model = "coding"                  # model name the server expects
api_key_env = "DNG_GATEWAY_KEY"   # environment variable holding the key; never put the key in the file
context_limit = 60000             # such servers do not report n_ctx
# provider = "openai"             # default: "llama" for 127.0.0.1/localhost, "openai" otherwise
```

**Several models (like GitHub Copilot CLI's `providers.json`)**: put a `providers.json` next to the user
config, in Copilot's format, and name models `provider/id`:

```json
{ "providers": [ { "name": "dng-ai-gateway", "baseUrl": "http://192.168.0.101:8083/v1", "apiKeyEnv": "DNG_GATEWAY_KEY" } ],
  "models": [ { "id": "coding", "provider": "dng-ai-gateway" }, { "id": "fast", "provider": "dng-ai-gateway" } ] }
```

`model = "dng-ai-gateway/coding"` then supplies server and key; `/model` (and the phone's picker) lists
these models plus the local GGUF ones and switches at once. `bearerToken` works as in Copilot, but
`apiKeyEnv` keeps the key in the environment or in the agent's `.env` instead of in the file.

Only standard fields are sent (no `cache_prompt`, `top_k`, `chat_template_kwargs`, which a gateway may reject),
with bearer auth; token counts come from `usage`. `agent check` works against it; `/serve` does not apply.
Code and prompts go to that server: choose one you trust with the repo.

## Config

`agent config` opens the repo's `.agent/config.toml` in `$EDITOR` (default nano), `agent config --user` the
shared `%LOCALAPPDATA%\agent\config.toml`. Missing files are created from a commented template; after the
editor closes the config is validated and reopened if it is invalid. In VS Code: **Local Agent: Edit Config**
(validated on save).

## CLI

```
agent check                     # server, prompt size, tool calls, prompt cache
agent run "fix the bug in X"    # asks before running commands not on the allow list
agent run "..." --plan          # planning turn first (did not help in eval)
agent undo                      # restore files changed by the last session
```

**Accept-all**: `/accept-all on|off` in the REPL, `agent run --accept-all` (same as `--yes`), or
`accept_all = true` in the user config runs every command without asking (phone approvals too).
Only the user config can set it: a repo's `.agent/config.toml` cannot.

A repo's own config may set only the keys listed below; every other setting is ignored, and `agent check` names it. So a
repo cannot set the API key, the advisor command, the allowed commands, the programs to start (`[serve]`) or the relay.
It can name another model server: your API key is then not sent there, and if that server is not on this computer, your
`accept_all`, `read_all` and `read_only_dirs` do not apply in that repo. `cloud_mask` is added to yours. A `verify`
command from the repo, or an `npm`/`npx` one that was detected, asks before it runs.

**Commands on the allow list** run without asking only when they are plain words: no quotes, variables, pipes or other
shell syntax, and no path outside the project or to a secret file. Anything else asks, and then runs in bash exactly as shown.
Building or testing a project runs that project's code (`cargo check`, `pytest`...): do not open a repo you do not trust.

Repo settings (`.agent/config.toml`, all optional, unknown keys rejected; they override the user config):

```toml
verify = "npx tsc --noEmit -p src/tsconfig.app.json"  # default: detected; "" disables
plan = false
auto_plan = true
max_turns = 25
run_timeout_secs = 120
context_limit = 12000    # default: server n_ctx - 4036 (room for a reply and a tool result)
compact_at = 9000        # default: 3/4 of context_limit; summarises, keeping the last tool result
repo_map = true          # files + top-level definitions in the prompt (2/6 -> 4/6 on real-repo tasks)
retrieval = "auto"      # FTS5 keyword retrieval runs when the repo map is truncated; use "off" or "on" to override
server = "http://127.0.0.1:8080"
# also: provider, model, max_verify_attempts, code_mode, cloud, cloud_mask
```

`AGENTS.md` in the repo root is added to the system prompt. Logs and undo data: `%LOCALAPPDATA%\agent\agent.db` (secrets redacted).

## VS Code

`localAgent.path` defaults to `agent` from PATH (see Install). Package and install:

```
cd vscode && npx @vscode/vsce package --allow-missing-repository --skip-license && code --install-extension local-agent-0.1.0.vsix --force
```

Command palette: **Local Agent: Open** (chat panel, diffs, cancel, undo), **Undo Last Session**, **Edit Config**,
**Start Model Server** (runs `agent serve` in a terminal; closing the terminal stops the server).

## Eval

```
cd dg && dg build src/eval.dg --release -o build/windows-x64/eval.exe && cd ..
dg/build/windows-x64/eval.exe --sanity              # graders fail on the fixture and pass on solution/
dg/build/windows-x64/eval.exe --repeat 2 --label "what changed"
dg/build/windows-x64/eval.exe --only dg-vi --no-repo-map     # A/B a feature on a subset
node vscode/test/protocol.test.js               # editor protocol end to end (needs the server)
```

Tasks are `eval/tasks/<name>/{task.toml, repo/, solution/}`; `source = "../../.."` in `task.toml` uses a real
codebase (this repo) instead of `repo/`. Results append to `eval/results.jsonl`.
The server is the one in your own config unless `--server` is given.
Rule: keep a change only if the pass rate, tokens or time improve.
