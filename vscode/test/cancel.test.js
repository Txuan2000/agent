const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { startRun } = require('../protocol');

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'agent-cancel-'));
fs.writeFileSync(path.join(dir, 'run'), `
  const { spawn } = require('child_process');
  const grandchild = spawn(process.execPath, ['-e', 'process.on("SIGINT", () => {}); console.log("up"); setInterval(() => {}, 1000)'], { stdio: ['ignore', 'pipe', 'inherit'] });
  process.on('SIGINT', () => { if (process.argv[2] !== 'stubborn') process.exit(130); });
  grandchild.stdout.once('data', () => {
    console.log(JSON.stringify({ kind: 'started', pids: [process.pid, grandchild.pid] }));
    console.log(JSON.stringify({ kind: 'approve_request', call: {} }));
  });
  setInterval(() => {}, 1000);
`);

const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const wait = (ms) => new Promise((done) => setTimeout(done, ms));

async function cancelled(task) {
  let pids, closes = 0, answer;
  await new Promise((done) => {
    const run = startRun({
      bin: process.execPath, cwd: dir, task, killAfterMs: 300,
      onEvent: (e) => { if (e.kind === 'started') pids = e.pids; },
      onLog: () => {},
      approve: () => { setTimeout(() => run.cancel(), 50); return new Promise((r) => { answer = r; }); },
      onClose: () => { closes++; answer(true); setTimeout(done, 200); run.cancel(); },
    });
  });
  for (let i = 0; i < 30 && pids.some(alive); i++) await wait(100);
  assert.deepStrictEqual(pids.filter(alive), [], `${task}: nothing keeps running`);
  assert.strictEqual(closes, 1, `${task}: closed once`);
}

(async () => {
  await cancelled('stubborn');
  if (process.platform !== 'win32') await cancelledPolitely();
  let closes = 0;
  await new Promise((done) => {
    const run = startRun({ bin: path.join(dir, 'missing'), cwd: dir, task: 'x', onEvent: () => {}, onLog: () => {}, approve: async () => false, onClose: () => { closes++; setTimeout(done, 200); } });
    run.cancel();
  });
  assert.strictEqual(closes, 1, 'a missing agent is reported once');
  console.log(`cancel OK on ${process.platform}`);
})();

async function cancelledPolitely() {
  await new Promise((done, fail) => {
    fs.writeFileSync(path.join(dir, 'polite.sh'), '#!/bin/sh\ntrap "exit 130" INT\necho \'{"kind":"started"}\'\nwhile :; do sleep 0.1; done\n', { mode: 0o755 });
    const run = startRun({ bin: path.join(dir, 'polite.sh'), cwd: dir, task: 'x', killAfterMs: 5000, onEvent: () => run.cancel(), onLog: () => {}, approve: async () => false, onClose: (code) => (code === 130 ? done() : fail(new Error(`exit ${code}`))) });
  });
}
