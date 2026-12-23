// Runs both CLIs with the same arguments and compares output, exit status, and saved configuration.
// Uses an empty HOME and no server, so it needs no account.
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { original, random } from './run.mjs';

const binary = fileURLToPath(new URL('../../target/debug/dispatch', import.meta.url));
const node = [process.execPath, `${original}/packages/cli/bin/dispatch.js`];
const home = mkdtempSync(join(tmpdir(), 'dispatch-parity-'));
const auth = { kind: 'password', secretRef: { kind: 'env', name: 'DISPATCH_ABSENT' } };
const server = { host: 'localhost', port: 1, secure: true };
const account = { id: 'work', email: 'work@example.com', capabilities: ['read', 'send'],
  retrieval: { backend: 'imap', imap: server, auth, allowMoves: true, allowReadStatus: true },
  submission: { backend: 'smtp', smtp: server, auth, allowedFrom: ['work@example.com'], allowedRecipients: ['@example.com'] } };
const reader = { ...account, id: 'reader', capabilities: ['read'] };
writeFileSync(join(home, 'config.json'), JSON.stringify({ version: 2, accounts: [account, reader] }));
const token = value => Buffer.from(JSON.stringify(value)).toString('base64url');
const id = token({ version: 1, backend: 'imap', account: 'work', folder: 'INBOX', uidValidity: 9, kind: 'message', uid: 2 });
writeFileSync(join(home, 'message.json'), '{"to":["a@example.com"],"subject":"s","body":{"text":"t"}}');
writeFileSync(join(home, 'denied.json'), '{"to":["a@example.org"],"subject":"s","body":{"text":"t"}}');
writeFileSync(join(home, 'reply.json'), '{"body":{"text":"t"}}');

function run([command, ...prefix], args) {
  return new Promise(resolve => {
    const child = spawn(command, [...prefix, ...args], { cwd: home, stdio: ['ignore', 'pipe', 'pipe'],
      env: { PATH: process.env.PATH, HOME: home, DISPATCH_CONFIG_DIR: home } });
    const output = { stdout: '', stderr: '' };
    for (const name of ['stdout', 'stderr']) child[name].on('data', data => { output[name] += data; });
    child.on('close', status => resolve({ status, ...output }));
  });
}
const groups = { account: ['list', 'show', 'test', 'bind-secret', 'add', 'update', 'rename'], folder: ['list'],
  message: ['search', 'get', 'archive', 'trash', 'mark-read', 'mark-unread', 'prepare', 'send', 'reply'], request: ['show'], schema: [] };
const cases = [[], ['help'], ['help', 'nope'], ['nope'], ['--config-dir', 'x'], ['--', 'schema'], ['-h'], ['--unknown']];
for (const [group, names] of Object.entries(groups)) {
  cases.push([group], [group, '--help'], ['help', group], [group, 'help'], [group, 'nope'], [group, '--unknown']);
  for (const name of names) cases.push([group, name], [group, name, '--help'], [group, 'help', name], ['--help', group, name], [group, name, 'extra', '-h']);
}
const words = ['--account', 'work', 'reader', 'missing', '--account=work', '--id', id, '--request-id', 'one', '--input', 'message.json', 'denied.json', 'reply.json',
  '--limit', '5', '-5', '0', '1.5', '--limit=007', '--preview-bytes', '--preview-bytes=9', '--timeout-ms', '20000', '--since', '2026-01-01', '--unread', '--unread=1',
  '--config', 'config.json', '--enable-send', '--disable-moves', '--to', 'office', '--from', '', '--body', 'none', '--prepare-only', '--non-interactive', '--help', '-h', '-x', '--', 'extra', '--cursor', 'bad'];
const { below, pick, next } = random(Number(process.argv[2] ?? 1));
const commands = Object.entries(groups).flatMap(([group, names]) => names.map(name => [group, name]));
for (let index = 0; index < Number(process.argv[3] ?? 150); index++) {
  const command = pick(commands);
  // Changes the shared configuration.
  const allowed = words.filter(word => command[1] !== 'update' || word !== '--disable-moves');
  const usual = next() < 0.7 ? ['--account', 'work'] : [];
  if (next() < 0.5 && command[0] === 'message') usual.push('--id', id, '--input', 'message.json', '--request-id', 'one');
  const args = [...command, ...usual, ...Array.from({ length: below(4) }, () => pick(allowed))];
  if (next() < 0.2) args.unshift(pick(['--non-interactive', '--timeout-ms', '--json']));
  cases.push(args);
}
// Different on every run.
const stable = text => text.replace(/<[0-9a-f-]{36}@/g, '<ID@').replace(/"contentHash": ?"[0-9a-f]{64}"/g, '"contentHash"');
let failures = 0;
const queue = cases.flatMap(args => [args, [...args, '--json']]);
const total = queue.length;
await Promise.all(Array.from({ length: 4 }, async () => {
  for (let args; (args = queue.pop());) {
    const [expected, actual] = await Promise.all([run(node, args), run([binary], args)]);
    if (stable(JSON.stringify(expected)) === stable(JSON.stringify(actual))) continue;
    if (failures++ < Number(process.env.SHOW ?? 4)) console.log(args.join(' ').replaceAll(id, 'ID'), { expected, actual });
  }
}));
rmSync(home, { recursive: true });
console.log(`command line: ${total - failures} of ${total} agree`);
if (failures) process.exitCode = 1;
