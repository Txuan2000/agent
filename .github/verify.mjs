import { spawnSync } from 'node:child_process';

const knownAssumptions = ['skip_while', 'ends_raw', 'raw_text', 'text_at', 'skip_name', 'arguments'].map((name) => `script.${name}`);

const run = spawnSync('dg verify src/main.dg --json', { cwd: 'dg', shell: true, encoding: 'utf8', maxBuffer: 1 << 26 });
if (!run.stdout.trim()) throw new Error(`dg verify printed nothing (exit ${run.status}): ${run.stderr}`);
const { functions } = JSON.parse(run.stdout);
const proven = functions.filter((f) => f.status === 'proven');
const bad = functions.filter((f) => f.status !== 'proven' && !(f.status === 'conditional' && knownAssumptions.includes(f.name)));

console.log(`${proven.length} of ${functions.length} functions proven, ${functions.length - proven.length - bad.length} with known assumptions`);
for (const f of bad) {
  console.log(`${f.status}: ${f.name} (${f.location})`);
  for (const o of f.obligations.filter((o) => o.status !== 'proven')) console.log(`  ${o.location}: ${o.status}: ${o.message}`);
}
if (proven.length === 0 || bad.length > 0) process.exit(1);
