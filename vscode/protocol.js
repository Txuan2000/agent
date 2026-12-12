// Talks to `agent run --json`: one JSON event per stdout line, approvals answered on stdin.
// Kept free of the `vscode` module so it can be tested with plain Node.
const { spawn } = require('child_process');
const readline = require('readline');

/**
 * @param {{bin: string, cwd: string, task: string,
 *          onEvent: (e: any) => void, onLog: (line: string) => void,
 *          approve: (call: any) => Promise<boolean>, onClose: (code: number|null) => void,
 *          advise?: (req: {reason: string, prompt: string, redactions: number, masked: number}) => Promise<string|null>}} o
 */
function startRun(o) {
  const child = spawn(o.bin, ['run', o.task, '--json'], { cwd: o.cwd, windowsHide: true });
  readline.createInterface({ input: child.stdout }).on('line', async (line) => {
    let e;
    try { e = JSON.parse(line); } catch { return o.onLog(line); }
    if (e.kind === 'approve_request') {
      let ok = false;
      try { ok = await o.approve(e.call); } finally { child.stdin.write(JSON.stringify({ approve: ok }) + '\n'); }
      return;
    }
    if (e.kind === 'advisor_request') {
      // the agent waits for exactly one reply line; null = not sent
      let advice = null;
      try { advice = o.advise ? await o.advise(e) : null; } finally { child.stdin.write(JSON.stringify({ advice }) + '\n'); }
      return;
    }
    o.onEvent(e);
  });
  readline.createInterface({ input: child.stderr }).on('line', o.onLog);
  child.on('error', (err) => { o.onLog(`cannot start ${o.bin}: ${err.message}`); o.onClose(null); });
  child.on('close', (code) => o.onClose(code));
  return {
    child,
    // the agent runs bash children; kill the whole tree so nothing keeps running
    cancel() {
      if (process.platform === 'win32') spawn('taskkill', ['/T', '/F', '/PID', String(child.pid)], { windowsHide: true });
      else child.kill('SIGINT');
    },
  };
}

module.exports = { startRun };
