# Copilot Instructions

## Build, Test, and Lint Commands

Run the `dg` commands in `dg/`.

- **Check**: `dg check src/main.dg` (also `src/relay_main.dg`, `src/eval.dg`)
- **Build Release CLI**: `dg build --release` (or `make install` in the repo root)
- **Run Full Test Suite**: `make test` in the repo root
- **Run a Single Test**: `dg test src/tests.dg <name>`
- **Prove Contracts**: `dg verify src/main.dg`
- **Format**: `dg fmt src`
- **Run Eval Sanity Check**: `dg build src/eval.dg --release -o build/windows-x64/eval.exe`, then `dg/build/windows-x64/eval.exe --sanity` in the repo root
- **Build VS Code Extension**: `cd vscode && npx @vscode/vsce package --allow-missing-repository --skip-license`
- **Extension Protocol Tests**: `node vscode/test/protocol.test.js` (requires active model server)

## High-Level Architecture

This repository implements a local coding agent in Dungeon (`.dg`) powered by `llama-server` (local LLM via llama.cpp), with a companion VS Code extension. Modules in `dg/src/`:

- **`model.dg`**: Client for `llama-server` and OpenAI-compatible servers: streaming, prompt cache reuse, timings, sampling.
- **`tools.dg`, `edit.dg`, `search.dg`, `shell.dg`, `git.dg`, `script.dg`**: Tool calls (`tools.Call`), the JSON schema that constrains model output, path and secret checks (`tools.resolve`), code mode.
- **`project.dg`, `config.dg`**: Repository discovery and config (`.agent/config.toml` over `%LOCALAPPDATA%\agent\config.toml`).
- **`agent.dg`, `prompt.dg`, `context.dg`, `store.dg`, `retrieve.dg`, `outbound.dg`**: Agent loop (optional plan, single tool calls, verify on completion), compaction, SQLite persistence and undo, FTS5 retrieval, secret scrubbing for cloud advisor queries.
- **`main.dg`, `commands.dg`, `repl.dg`, `terminal.dg`, `skills.dg`, `server.dg`**: Entry point, console, slash commands, Claude skills, starting `llama-server`.
- **`remote.dg`, `relay.dg`, `relay_main.dg`**: Phone control (`/rc`) and its relay; the page is in `dg/web/`.
- **`eval.dg`**: Runs the tasks in `eval/tasks/`.
- **`vscode/`**: VS Code extension interacting with the `agent` CLI over a JSON protocol.

## Key Conventions

- **Grammar-Constrained Output**: Tool calls must strictly adhere to the `tools.schema` output fed to `llama-server` as `response_format`.
- **Security & Secret Scrubbing**: Files matching sensitive patterns (`.env*`, `*.pem`, `*.key`, `.git`) are blocked in `tools.resolve` (except `.env.example`/template files). Any outbound cloud requests (`cloud = true`) strictly redact credentials and masked terms before user review.
- **Compaction Retention**: Conversation compaction preserves the last tool call and its result so the agent maintains state and avoids repeated file reads.
- **Formatting**: `dg fmt src` in `dg/`.
