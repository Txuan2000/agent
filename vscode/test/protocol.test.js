// End-to-end check of the editor protocol against the real binary and a running llama-server.
// Usage: node vscode/test/protocol.test.js [path-to-agent.exe]
const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { startRun } = require('../protocol');

const bin = process.argv[2] || path.join(__dirname, '..', '..', 'target', 'release', process.platform === 'win32' ? 'agent.exe' : 'agent');
const fixture = path.join(__dirname, '..', '..', 'eval', 'tasks', 'py-fix-add', 'repo');
const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'agent-protocol-'));
fs.cpSync(fixture, cwd, { recursive: true });
fs.mkdirSync(path.join(cwd, '.agent'));

const events = [];
const asked = [];
startRun({
  bin, cwd,
  task: 'Hàm add trong calc.py đang trả về sai kết quả, hãy sửa nó.',
  onEvent: (e) => events.push(e),
  onLog: (l) => console.log('log:', l),
  approve: async (call) => { asked.push(call); return false; }, // unattended: deny commands
  onClose: (code) => {
    const kinds = events.map((e) => e.kind);
    console.log(kinds.join(' '));
    assert.strictEqual(kinds[0], 'start');
    assert.ok(kinds.includes('tool_call') && kinds.includes('llm'));
    const edit = events.find((e) => e.kind === 'edited');
    assert.ok(edit && edit.path === 'calc.py' && edit.before.includes('return a - b'), 'edited event carries the old content');
    assert.deepStrictEqual(events.at(-1), { kind: 'exit', session: events.at(-1).session, outcome: 'done' });
    assert.strictEqual(code, 0);
    assert.match(fs.readFileSync(path.join(cwd, 'calc.py'), 'utf8'), /return a \+ b/);
    console.log(`protocol OK (${asked.length} approval request(s) answered)`);
  },
});
