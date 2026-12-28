const vscode = require('vscode');
const path = require('path');
const { spawn } = require('child_process');
const { startRun } = require('./protocol');

/** File contents before each agent edit, served to vscode.diff as the left side. */
const befores = new Map();
let nextId = 0;
let panel, run;

function bin() {
  return vscode.workspace.getConfiguration('localAgent').get('path') || 'agent';
}

function root() {
  const f = vscode.workspace.workspaceFolders?.[0];
  if (!f) vscode.window.showErrorMessage('Local Agent: open a folder first.');
  return f?.uri.fsPath;
}

function post(msg) {
  panel?.webview.postMessage(msg);
}

function startTask(task) {
  const cwd = root();
  if (!cwd || run) return;
  post({ type: 'busy', busy: true });
  post({ type: 'line', cls: 'user', text: task });
  run = startRun({
    bin: bin(),
    cwd,
    task,
    onLog: (text) => post({ type: 'line', cls: 'dim', text }),
    approve: async (call) => {
      const cmd = call.args?.command ?? JSON.stringify(call);
      const pick = await vscode.window.showWarningMessage(`Agent wants to run:\n${cmd}`, { modal: true }, 'Allow');
      post({ type: 'line', cls: 'dim', text: `${pick === 'Allow' ? 'allowed' : 'denied'}: ${cmd}` });
      return pick === 'Allow';
    },
    // every cloud request is shown in full and needs an explicit click; nothing is sent otherwise
    advise: async (req) => {
      const SEND = 'Send to Copilot';
      const pick = await vscode.window.showWarningMessage(
        `Local Agent wants to ask GitHub Copilot: ${req.reason.split('\n')[0]}`,
        { modal: true, detail: `${req.redactions} secret(s) removed, ${req.masked} term(s) masked. Exactly this text would be sent:\n\n${req.prompt}` },
        SEND,
      );
      if (pick !== SEND) return null;
      try {
        const [model] = await vscode.lm.selectChatModels({ vendor: 'copilot' });
        if (!model) throw new Error('no Copilot chat model available; sign in to GitHub Copilot in VS Code');
        const res = await model.sendRequest([vscode.LanguageModelChatMessage.User(req.prompt)], {}, new vscode.CancellationTokenSource().token);
        let text = '';
        for await (const part of res.text) text += part;
        return text.trim() || null;
      } catch (err) {
        vscode.window.showErrorMessage(`Local Agent: Copilot request failed: ${err.message}`);
        return null;
      }
    },
    onEvent: (e) => {
      switch (e.kind) {
        case 'start': return post({ type: 'line', cls: 'dim', text: `verify: ${e.verify ?? '(none)'}` });
        case 'llm': {
          const t = e.timings;
          return post({ type: 'line', cls: 'dim', text: `[${e.phase}] prompt ${t.prompt_n} (+${t.cache_n} cached), out ${t.predicted_n} tok, ${((t.prompt_ms + t.predicted_ms) / 1000).toFixed(1)}s` });
        }
        case 'plan': return post({ type: 'line', cls: 'plan', text: e.text });
        case 'advice': return post(e.text
          ? { type: 'line', cls: 'plan', text: `✦ Advice from Copilot\n${e.text}` }
          : { type: 'line', cls: 'dim', text: `advisor: ${e.note}` });
        case 'compacted': return post({ type: 'line', cls: 'dim', text: `✻ compacted the conversation (~${e.tokens_before} tokens) into a summary` });
        case 'tool_call': return post({ type: 'line', cls: 'tool', text: `→ ${e.call.tool} ${JSON.stringify(e.call.args)}` });
        case 'tool_result':
          if (e.tool === 'edit' && !e.is_error) return;
          return post({ type: 'line', cls: e.is_error ? 'err' : 'out', text: e.text.split('\n').slice(0, 12).join('\n') });
        case 'edited': {
          const id = String(nextId++);
          befores.set(id, { path: e.path, before: e.before ?? '' });
          return post({ type: 'edit', id, path: e.path, diff: e.diff });
        }
        case 'denied': return;
        case 'hook': return post({ type: 'line', cls: 'err', text: `${e.event} hook ${e.blocked ? 'says' : 'failed'}: ${e.text}` });
        case 'verify': return post({ type: 'line', cls: e.ok ? 'ok' : 'err', text: `${e.ok ? '✓' : '✗'} ${e.command}${e.ok ? '' : '\n' + e.output.split('\n').slice(0, 15).join('\n')}` });
        case 'done': return post({ type: 'line', cls: 'ok', text: `Done: ${e.summary}` });
        case 'failed': return post({ type: 'line', cls: 'err', text: `Failed: ${e.reason}` });
        case 'exit': return post({ type: 'line', cls: 'dim', text: `session ${e.session}: ${e.outcome}` });
      }
    },
    onClose: () => {
      run = undefined;
      post({ type: 'busy', busy: false });
    },
  });
}

async function undo() {
  const cwd = root();
  if (!cwd) return;
  const ok = await vscode.window.showWarningMessage('Restore every file the last agent session changed? Later edits to those files are lost.', { modal: true }, 'Undo');
  if (ok !== 'Undo') return;
  const p = spawn(bin(), ['undo', '--yes'], { cwd, windowsHide: true });
  let out = '';
  p.stdout.on('data', (d) => (out += d));
  p.stderr.on('data', (d) => (out += d));
  p.on('close', () => post({ type: 'line', cls: 'dim', text: out.trim() }));
  p.on('error', (err) => vscode.window.showErrorMessage(`cannot start ${bin()}: ${err.message}`));
}

/** Config files opened through the command; saving one triggers validation. */
const configFiles = new Set();

function agentOut(args, cwd) {
  return new Promise((resolve) => {
    const p = spawn(bin(), args, { cwd, windowsHide: true });
    let out = '', err = '';
    p.stdout.on('data', (d) => (out += d));
    p.stderr.on('data', (d) => (err += d));
    p.on('error', (e) => resolve({ code: -1, out, err: `cannot start ${bin()}: ${e.message}` }));
    p.on('close', (code) => resolve({ code, out: out.trim(), err: err.trim() }));
  });
}

/** @param {'project'|'user'} [which] skips the picker (keybindings, tests) */
async function editConfig(which) {
  const cwd = root();
  if (!cwd) return;
  const pick = which ? { user: which === 'user' } : await vscode.window.showQuickPick(
    [
      { label: 'Project config', description: '.agent/config.toml: verify, allow list, limits', user: false },
      { label: 'User config', description: 'shared by all repos: model, GPU, server', user: true },
    ],
    { placeHolder: 'Which agent config?' },
  );
  if (!pick) return;
  const r = await agentOut(['config', '--path', ...(pick.user ? ['--user'] : [])], cwd);
  if (r.code !== 0) {
    vscode.window.showErrorMessage(`Local Agent: ${r.err || r.out}`); // not awaited: it resolves only when dismissed
    return;
  }
  configFiles.add(path.normalize(r.out).toLowerCase());
  await vscode.window.showTextDocument(await vscode.workspace.openTextDocument(r.out));
}

async function validateOnSave(doc) {
  if (!configFiles.has(path.normalize(doc.uri.fsPath).toLowerCase())) return;
  const r = await agentOut(['config', '--validate'], root());
  if (r.code === 0) vscode.window.setStatusBarMessage('Local Agent: config OK', 3000);
  else vscode.window.showErrorMessage(`Local Agent config: ${r.err || r.out}`);
}

async function startServer() {
  const cwd = root();
  if (!cwd) return;
  // `agent serve` refuses a second server and exits at once, which a terminal shows only as
  // "failed to launch"; check first and say why
  const r = await agentOut(['status', '--json'], cwd);
  let st;
  try { st = JSON.parse(r.out); } catch {
    vscode.window.showErrorMessage(`Local Agent: ${r.err || r.out || 'cannot run agent status (rebuild/reinstall the agent?)'}`);
    return;
  }
  if (st.running) {
    vscode.window.showInformationMessage(`Local Agent: llama-server is already running at ${st.server}.`);
    return;
  }
  if (!st.model) {
    vscode.window.showWarningMessage('Local Agent: no model configured. Set [serve] model in the user config.', 'Edit User Config').then((p) => p && editConfig('user'));
    return;
  }
  // run the binary as the terminal process (no shell quoting issues); closing the terminal stops the server
  vscode.window.createTerminal({ name: 'llama-server', cwd, shellPath: bin(), shellArgs: ['serve'] }).show();
}

function openPanel(ctx) {
  if (panel) return panel.reveal();
  panel = vscode.window.createWebviewPanel('localAgent', 'Local Agent', vscode.ViewColumn.Beside, { enableScripts: true, retainContextWhenHidden: true });
  panel.webview.html = html();
  panel.onDidDispose(() => (panel = undefined), null, ctx.subscriptions);
  panel.webview.onDidReceiveMessage((m) => {
    if (m.type === 'run' && m.task.trim()) startTask(m.task.trim());
    if (m.type === 'cancel') run?.cancel();
    if (m.type === 'undo') undo();
    if (m.type === 'diff') {
      const b = befores.get(m.id);
      const cwd = root();
      if (!b || !cwd) return;
      const left = vscode.Uri.from({ scheme: 'agent-before', path: '/' + b.path, query: m.id });
      vscode.commands.executeCommand('vscode.diff', left, vscode.Uri.file(path.join(cwd, b.path)), `${b.path} (before ↔ after agent edit)`);
    }
  }, null, ctx.subscriptions);
}

function html() {
  const nonce = Math.random().toString(36).slice(2);
  return `<!DOCTYPE html><html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonce}';">
<style>
 body{font-family:var(--vscode-font-family);font-size:var(--vscode-font-size);color:var(--vscode-foreground);display:flex;flex-direction:column;height:100vh;margin:0;padding:0 8px;box-sizing:border-box}
 #log{flex:1;overflow:auto;padding:8px 0}
 .l{white-space:pre-wrap;font-family:var(--vscode-editor-font-family);margin:2px 0}
 .user{font-weight:bold;margin-top:10px}.dim{opacity:.6}.tool{color:var(--vscode-textLink-foreground)}
 .err{color:var(--vscode-errorForeground)}.ok{color:var(--vscode-testing-iconPassed,#3c3)}.plan{border-left:2px solid var(--vscode-textLink-foreground);padding-left:6px}
 pre.diff{background:var(--vscode-textCodeBlock-background);padding:4px;overflow:auto;margin:2px 0}
 #bar{display:flex;gap:6px;padding:8px 0}textarea{flex:1;min-height:3em;background:var(--vscode-input-background);color:var(--vscode-input-foreground);border:1px solid var(--vscode-input-border,transparent)}
 button{background:var(--vscode-button-background);color:var(--vscode-button-foreground);border:none;padding:4px 10px;cursor:pointer}button:disabled{opacity:.5}
</style></head><body>
<div id="log" role="log" aria-live="polite"></div>
<div id="bar"><textarea id="task" aria-label="Task" placeholder="Describe the task (Ctrl+Enter to run)"></textarea>
<div style="display:flex;flex-direction:column;gap:4px"><button id="run">Run</button><button id="cancel" disabled>Cancel</button><button id="undo">Undo</button></div></div>
<script nonce="${nonce}">
const vscode = acquireVsCodeApi(), log = document.getElementById('log'), task = document.getElementById('task');
const runB = document.getElementById('run'), cancelB = document.getElementById('cancel');
function add(el){ log.appendChild(el); log.scrollTop = log.scrollHeight; }
function send(){ vscode.postMessage({type:'run', task: task.value}); task.value=''; }
runB.onclick = send;
task.onkeydown = (e) => { if (e.key === 'Enter' && e.ctrlKey) send(); };
cancelB.onclick = () => vscode.postMessage({type:'cancel'});
document.getElementById('undo').onclick = () => vscode.postMessage({type:'undo'});
window.addEventListener('message', ({data: m}) => {
  if (m.type === 'busy') { runB.disabled = m.busy; cancelB.disabled = !m.busy; return; }
  if (m.type === 'line') { const d = document.createElement('div'); d.className = 'l ' + m.cls; d.textContent = m.text; return add(d); }
  if (m.type === 'edit') {
    const w = document.createElement('div');
    const b = document.createElement('button'); b.textContent = 'Open diff: ' + m.path; b.onclick = () => vscode.postMessage({type:'diff', id: m.id});
    const p = document.createElement('pre'); p.className = 'diff'; p.textContent = m.diff.split('\\n').slice(0, 30).join('\\n');
    w.append(b, p); add(w);
  }
});
</script></body></html>`;
}

function activate(ctx) {
  ctx.subscriptions.push(
    vscode.workspace.registerTextDocumentContentProvider('agent-before', { provideTextDocumentContent: (uri) => befores.get(uri.query)?.before ?? '' }),
    vscode.commands.registerCommand('localAgent.open', () => openPanel(ctx)),
    vscode.commands.registerCommand('localAgent.undo', undo),
    vscode.commands.registerCommand('localAgent.config', editConfig),
    vscode.commands.registerCommand('localAgent.serve', startServer),
    vscode.workspace.onDidSaveTextDocument(validateOnSave),
  );
}

function deactivate() {
  run?.cancel();
}

module.exports = { activate, deactivate };
