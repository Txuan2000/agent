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
  const onWindows = process.platform === 'win32';
  const child = spawn(o.bin, ['run', o.task, '--json'], { cwd: o.cwd, windowsHide: true, detached: !onWindows });
  let over = false;
  const finish = (code) => { if (!over) { over = true; o.onClose(code); } };
  const reply = (answer) => { if (!over && child.stdin.writable) child.stdin.write(JSON.stringify(answer) + '\n'); };
  child.stdin.on('error', () => {});
  readline.createInterface({ input: child.stdout }).on('line', async (line) => {
    let e;
    try { e = JSON.parse(line); } catch { return o.onLog(line); }
    if (e.kind === 'approve_request') {
      let ok = false;
      try { ok = await o.approve(e.call); } finally { reply({ approve: ok }); }
      return;
    }
    if (e.kind === 'advisor_request') {
      // the agent waits for exactly one reply line; null = not sent
      let advice = null;
      try { advice = o.advise ? await o.advise(e) : null; } finally { reply({ advice }); }
      return;
    }
    o.onEvent(e);
  });
  readline.createInterface({ input: child.stderr }).on('line', o.onLog);
  child.on('error', (err) => { o.onLog(`cannot start ${o.bin}: ${err.message}`); finish(null); });
  child.on('close', finish);
  return {
    child,
    cancel() {
      if (over || child.pid === undefined || child.exitCode !== null) return;
      if (onWindows) {
        const killer = spawn('taskkill', ['/T', '/F', '/PID', String(child.pid)], { windowsHide: true });
        killer.on('error', () => child.kill());
        killer.on('close', (code) => { if (code !== 0) child.kill(); });
        return;
      }
      const signalGroup = (signal) => { try { process.kill(-child.pid, signal); } catch { child.kill(signal); } };
      signalGroup('SIGINT');
      setTimeout(() => signalGroup('SIGKILL'), o.killAfterMs ?? 3000).unref();
    },
  };
}

module.exports = { startRun };
