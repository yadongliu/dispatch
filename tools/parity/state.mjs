// Alternates between both CLIs on one configuration directory: saved accounts, prepared messages, request
// records, move records, and references made by one must work in the other.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { executable, fixture } from '../../js-tests/fixtures/binaries.mjs';
import { checkRetrieval } from '../../js-tests/fixtures/package-retrieval.mjs';
import { original, random } from './run.mjs';

const cli = `${original}/packages/cli`;
const root = await mkdtemp(join(tmpdir(), 'dispatch-state-'));
const both = [['node', [process.execPath, `${cli}/test/fixtures/run.mjs`]], ['rust', [fixture]]];
function run([, [command, ...prefix]], config, args, input = '') {
  return new Promise(resolve => {
    const child = spawn(command, [...prefix, ...args, '--json'], { env: { PATH: process.env.PATH, HOME: root, DISPATCH_CONFIG_DIR: config } });
    let output = '';
    child.stdout.on('data', data => { output += data; });
    child.on('close', status => resolve({ status, ...JSON.parse(output) }));
    child.stdin.end(input);
  });
}
const { below, pick } = random(Number(process.argv[2] ?? 1));
const pieces = ['Hello', ' ', 'é', '日本', '😀', '\n', '\t', '"', '\\', '/', '\u007f', '\u2028', '\ufeff', '<b>', '0'];
const text = () => 'x' + Array.from({ length: below(12) }, () => pick(pieces)).join('');
const auth = { kind: 'password', secretRef: { kind: 'env', name: 'DISPATCH_ABSENT' } };
const server = { host: 'localhost', port: 465, secure: true };
const account = { id: 'work', email: 'Work@example.com', capabilities: ['read', 'send'], retrieval: { backend: 'imap', imap: server, auth },
  submission: { backend: 'smtp', smtp: server, auth, allowedFrom: ['work@example.com'], limits: { messagesPerHour: 1000 } } };
try {
  // The same import is saved with the same bytes.
  const saved = [];
  for (const program of both) {
    const config = join(root, `import-${program[0]}`), file = join(root, 'account.json');
    await writeFile(file, JSON.stringify({ retrieval: account.retrieval, email: account.email, id: 'import' }));
    assert.equal((await run(program, config, ['account', 'add', '--config', file])).ok, true);
    saved.push(await readFile(join(config, 'config.json'), 'utf8'));
  }
  assert.equal(saved[0], saved[1]);

  const config = join(root, 'shared');
  await mkdir(config);
  await writeFile(join(config, 'config.json'), JSON.stringify({ version: 2, accounts: [account] }));
  const flags = ['--account', 'work'];
  const count = Number(process.argv[3] ?? 12);
  await Promise.all(Array.from({ length: count }, async (_, index) => {
    const [first, second] = index % 2 ? both : [...both].reverse();
    const body = pick([['text'], ['html'], ['text', 'html']]);
    const message = { to: ['a@example.com', 'A@Example.com'], cc: ['b@example.com'], subject: `s${text().replace(/[\n\t\u007f\u2028]/g, '')}`,
      body: Object.fromEntries(body.map(key => [key, text()])) };
    const prepared = await run(first, config, ['message', 'prepare', ...flags, '--input', '-'], JSON.stringify(message));
    assert.equal(prepared.ok, true, JSON.stringify([message, prepared]));
    for (const [id, input] of [[`prepared-${index}`, prepared.data], [`plain-${index}`, message]]) {
      const send = ['message', 'send', ...flags, '--request-id', id, '--input', '-'];
      const sent = await run(second, config, send, JSON.stringify(input));
      assert.equal(sent.ok, true, JSON.stringify([input, sent]));
      assert.deepEqual(await run(first, config, send, JSON.stringify(input)), sent);
      const show = ['request', 'show', ...flags, '--request-id', id];
      assert.deepEqual(await run(first, config, show), await run(second, config, show));
      const changed = await run(first, config, send, JSON.stringify({ ...message, subject: 'other' }));
      assert.equal(changed.error.code, 'REQUEST_ID_CONFLICT');
    }
    const search = args => run(second, config, ['message', 'search', ...flags, '--subject', 'É', ...args]);
    const page = await search([]);
    const next = await run(first, config, ['message', 'search', ...flags, '--cursor', page.data.nextCursor]);
    assert.equal(next.data.messages[0].subject, 'Message 1');
    assert.deepEqual(await run(first, config, ['message', 'search', ...flags, '--subject', 'É']), page);
    const reply = ['message', 'reply', ...flags, '--id', page.data.messages[0].id, '--request-id', `reply-${index}`, '--input', '-'];
    const answer = JSON.stringify({ replyAll: true, body: { text: text() } });
    assert.deepEqual(await run(second, config, reply, answer), await run(first, config, reply, answer));
  }));

  // Real adapters, moves, and renames, with every command run by the other program than the one before it.
  await Promise.all([0, 1].map(async offset => {
    const temporary = join(root, `mixed-${offset}`), moves = join(temporary, 'config');
    await mkdir(moves, { recursive: true });
    const mixed = join(temporary, 'mixed');
    await writeFile(mixed, `#!/bin/bash\necho >> '${temporary}/count'\nif [ $(( ($(wc -l < '${temporary}/count') + ${offset}) % 2 )) = 0 ]
then exec '${process.execPath}' '${cli}/bin/dispatch.js' "$@"\nelse exec '${executable}' "$@"\nfi\n`);
    await chmod(mixed, 0o755);
    await checkRetrieval({ executable: mixed, consumer: temporary, temporary, config: moves });
  }));
  console.log(`shared state: ${count} message exchanges and 2 mixed mailbox runs agree`);
} finally { await rm(root, { recursive: true, force: true }); }
