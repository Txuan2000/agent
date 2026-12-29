# Repository Guidelines

## Project Structure & Module Organization

The agent is written in Dungeon (`.dg`) in `dg/src/`: `main.dg` (the `agent` command), `repl.dg` (console), `agent.dg` (agent loop), `prompt.dg`, `model.dg` (model API), `tools.dg` with `edit.dg`, `search.dg` and `shell.dg` (tools), `project.dg` and `config.dg` (repo discovery and config). `remote.dg`, `relay.dg` and `relay_main.dg` support phone control; the phone page is in `dg/web/`. `eval.dg` runs the evaluations in `eval/`. The VS Code extension is in `vscode/`, Android assets/build scripts in `android/`, and relay config in `deploy/relay/`. Tests are in `dg/src/tests.dg`.

## Build, Test, and Development Commands

Run the `dg` commands in `dg/`.

- `dg check src/main.dg` finds errors quickly; also check `src/relay_main.dg` and `src/eval.dg` when shared code changes.
- `dg build --release` builds `build/windows-x64/agent.exe`.
- `dg fmt src` formats the code; `dg fmt --check src` only checks it.
- `dg test src/tests.dg` runs the tests; a word after the file filters them.
- `dg verify src/main.dg` proves `requires`/`ensures`/`invariant`.
- `make test` (repo root) runs the tests and the JavaScript crypto check.
- `make install` builds and installs `agent`; rerun after changes.
- `agent check` checks the configured model server and prompt/tool setup. `make eval` runs evaluations and requires a model server.

## Coding Style & Naming Conventions

Format with `dg fmt`. Use `snake_case` for modules, functions, and variables; `PascalCase` for structs and enums. Keep module responsibilities focused. Give functions with numeric limits or indexes `requires`/`ensures` contracts. JavaScript follows the CommonJS style in `vscode/` and uses `.mjs` for the relay crypto test.

## Testing Guidelines

Add regression tests for behavior changes, especially path boundaries, approvals, undo, model protocol, and relay pairing. Run relevant tests while iterating, then `make test`. Evaluations need a running model server.

## Commit & Pull Request Guidelines

Recent commits use short, imperative subjects, often with a component prefix (for example, `rc: switch to a newly scanned token on an open page`). Follow that style. Pull requests should explain behavior and rationale, list validation results, include UI screenshots when relevant, link issues, and note configuration or security implications.

## Security & Configuration

Never commit model credentials or real secrets. Use environment variables or the agent's user-level `.env`; the agent intentionally blocks common secret files from tool access. Keep repo-specific settings in `.agent/config.toml`, and user-wide model/server settings in `%LOCALAPPDATA%\agent\config.toml`. Cloud advice is opt-in and requires explicit review before sending.
