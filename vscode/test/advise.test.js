// The advisor round trip in protocol.js, against a fake agent: the request reaches the editor's
// advise() and its answer (or null when the user declines) goes back on stdin.
// Usage: node vscode/test/advise.test.js
const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { startRun } = require('../protocol');

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'agent-advise-'));
// startRun spawns `<bin> run <task> --json`; with bin = node this runs the file named `run`
fs.writeFileSync(path.join(dir, 'run'), `
  const rl = require('readline').createInterface({ input: process.stdin });
  console.log(JSON.stringify({ kind: 'advisor_request', reason: 'verify failed twice', prompt: 'cleaned text', redactions: 2, masked: 1 }));
  rl.once('line', (l) => { console.log(JSON.stringify({ kind: 'echo', reply: JSON.parse(l) })); process.exit(0); });
`);

function once(answer) {
  return new Promise((resolve) => {
    const seen = [];
    startRun({
      bin: process.execPath, cwd: dir, task: 't',
      onLog: () => {}, approve: async () => false,
      advise: async (req) => { seen.push(req); return answer; },
      onEvent: (e) => { if (e.kind === 'echo') resolve({ seen, reply: e.reply }); },
      onClose: () => {},
    });
  });
}

(async () => {
  const yes = await once('look at line 3');
  assert.strictEqual(yes.seen.length, 1);
  assert.deepStrictEqual([yes.seen[0].prompt, yes.seen[0].redactions], ['cleaned text', 2]);
  assert.deepStrictEqual(yes.reply, { advice: 'look at line 3' });
  const no = await once(null);
  assert.deepStrictEqual(no.reply, { advice: null }, 'declined: the agent is told nothing was sent');
  console.log('advise protocol OK');
})();
