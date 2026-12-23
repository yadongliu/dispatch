// Feeds the same inputs to a Node reference function and to the Rust example, and reports differences.
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../..', import.meta.url));
/** Resolves npm packages from the original checkout. */
export const original = process.env.DISPATCH_JS ?? fileURLToPath(new URL('../../../dispatch', import.meta.url));
export const require = createRequire(`${original}/packages/core/package.json`);

/** A small seeded generator, so a reported failure can be repeated. */
export function random(seed) {
  let state = seed >>> 0;
  const next = () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  return { next, below: n => Math.floor(next() * n), pick: list => list[Math.floor(next() * list.length)] };
}

/** Returned by a reference for input that the original cannot process at all. */
export const skip = Symbol('skip');

/** `read` turns the output of the Rust example into what the reference returns. */
export async function compare(op, inputs, reference, read = value => value) {
  const built = spawnSync('cargo', ['build', '--quiet', '--example', 'parity'], { cwd: root, stdio: 'inherit' });
  if (built.status !== 0) process.exit(1);
  const run = spawnSync(`${root}/target/debug/examples/parity`, {
    input: inputs.map(input => JSON.stringify(typeof input === 'string' ? { op, input } : { op, ...input })).join('\n') + '\n', maxBuffer: 1 << 30, encoding: 'utf8',
  });
  if (run.status !== 0) { console.error(run.stderr); process.exit(1); }
  const actual = run.stdout.trimEnd().split('\n').map(line => JSON.parse(line));
  const failures = [];
  let skipped = 0;
  for (const [index, input] of inputs.entries()) {
    actual[index] = await read(actual[index]);
    const result = await reference(input) ?? null;
    if (result === skip) { skipped++; continue; }
    const expected = JSON.parse(JSON.stringify(result));
    if (JSON.stringify(expected) !== JSON.stringify(actual[index])) failures.push({ input, expected, actual: actual[index] });
  }
  failures.sort((a, b) => JSON.stringify(a.input).length - JSON.stringify(b.input).length);
  const shown = new Set(failures.map(failure => JSON.stringify(failure)));
  const fields = {};
  for (const { expected, actual } of failures) for (const key of Object.keys(Object(expected))) {
    if (JSON.stringify(expected[key]) !== JSON.stringify(actual?.[key])) fields[key] = (fields[key] ?? 0) + 1;
  }
  if (failures.length) console.log('differing fields', fields);
  for (const failure of [...shown].slice(0, Number(process.env.SHOW ?? 8))) console.log(failure);
  const compared = inputs.length - skipped;
  console.log(`${op}: ${compared - failures.length} of ${compared} agree`);
  if (failures.length) process.exitCode = 1;
}
