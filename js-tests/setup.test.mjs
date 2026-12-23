import { mkdtemp, readFile, writeFile, mkdir, rm, access } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { fixture } from './fixtures/binaries.mjs';
import { runInTerminal } from './fixtures/terminal.mjs';

let root;
before(async () => { root = await mkdtemp(join(tmpdir(), 'dispatch-setup-tests-')); });
after(async () => { await rm(root, { recursive: true, force: true }); });
const terminal = (args, steps = [], { configDir = join(root, 'absent'), env = {} } = {}) => runInTerminal({
  command: [fixture, ...args], steps,
  env: { PATH: process.env.PATH, HOME: join(root, 'home'), DISPATCH_CONFIG_DIR: configDir, ...env },
});
const step = (expect, send) => ({ expect, send: send + '\r' });
const identity = (id = 'work') => [step('Account ID: ', id), step('Email address: ', `${id}@example.com`), step('Provider (gmail/yahoo/custom) [custom]: ', 'custom')];
const custom = () => [step('IMAP host: ', 'imap.example.com'), step('Security (tls/starttls) [tls]: ', 'starttls'), step('IMAP port [143]: ', '')];
const credential = mode => step(`Credential source (${process.platform === 'darwin' ? 'env/keychain/new-keychain' : 'env'}) [env]: `, mode);

test('guided and imported accounts persist equivalent v2 config and sanitized summaries', async () => {
  const configDir = join(root, 'guided');
  const result = await terminal(['account', 'add'], [...identity(), ...custom(), credential('env'), step('Environment variable name: ', 'DISPATCH_TEST_PASSWORD')], { configDir });
  assert.equal(result.status, 0, result.output); assert.match(result.output, /Added work/);
  assert.doesNotMatch(result.output, /synthetic-password/);
  const saved = JSON.parse(await readFile(join(configDir, 'config.json'), 'utf8'));
  const expected = { id: 'work', email: 'work@example.com', capabilities: ['read'], retrieval: {
    backend: 'imap', imap: { host: 'imap.example.com', port: 143, secure: false }, auth: { kind: 'password', secretRef: { kind: 'env', name: 'DISPATCH_TEST_PASSWORD' } },
  } };
  assert.deepEqual(saved, { version: 2, accounts: [expected] });
  const path = join(root, 'import.json'); await writeFile(path, JSON.stringify(expected));
  const imported = join(root, 'imported');
  const importedResult = await terminal(['account', 'add', '--config', path, '--json', '--non-interactive'], [], { configDir: imported });
  assert.equal(importedResult.status, 0); assert.doesNotMatch(importedResult.output, /Account ID:|secretRef/);
  assert.deepEqual(JSON.parse(await readFile(join(imported, 'config.json'), 'utf8')), saved);
  const testResult = await terminal(['account', 'test', '--account', 'work', '--json'], [], { configDir });
  assert.equal(JSON.parse(testResult.output).data.id, 'work');
});
test('widening an account needs a terminal and no machine flags; revoking does not', async () => {
  const configDir = join(root, 'authority'); await mkdir(configDir);
  const path = join(configDir, 'config.json'); const trace = join(root, 'authority.trace');
  const original = JSON.stringify({ version: 2, accounts: [{ id: 'work', email: 'work@example.com', capabilities: ['read'], retrieval: {
    backend: 'imap', imap: { host: 'imap.example.com', port: 993, secure: true }, auth: { kind: 'password', secretRef: { kind: 'env', name: 'DISPATCH_TEST_PASSWORD' } } } }] });
  await writeFile(path, original);
  const update = (...args) => terminal(['account', 'update', '--account', 'work', ...args], [], { configDir, env: { TEST_TRACE: trace } });
  for (const flag of ['--json', '--non-interactive']) {
    const denied = await update('--enable-moves', flag);
    assert.equal(denied.status, 2); assert.match(denied.output, /INTERACTIVE_REQUIRED/);
  }
  assert.equal(await readFile(path, 'utf8'), original); await assert.rejects(access(trace));
  assert.match((await update('--enable-moves')).output, /archive\/trash/);
  const revoked = await update('--disable-moves', '--json', '--non-interactive');
  assert.equal(revoked.status, 0, revoked.output);
  const file = join(root, 'widened.json');
  await writeFile(file, original.replace('"backend":"imap"', '"backend":"imap","allowMoves":true').replace(/^.*"accounts":\[/, '').slice(0, -2));
  const add = (...flags) => terminal(['account', 'add', '--config', file, ...flags], [], { configDir: join(root, 'widened') });
  assert.match((await add('--json')).output, /INTERACTIVE_REQUIRED/);
  assert.equal((await add()).status, 0);
});
test('bind-secret shows each server and needs a typed yes in a terminal', async () => {
  const configDir = join(root, 'bind'); await mkdir(configDir);
  const path = join(configDir, 'config.json'); const trace = join(root, 'bind.trace');
  const auth = { kind: 'password', secretRef: { kind: 'keychain', service: 'dispatch.v2', account: 'work\u202eitem' } };
  const account = { id: 'work', email: 'work@example.com', capabilities: ['read'],
    retrieval: { backend: 'imap', imap: { host: 'imap.example.com', port: 993, secure: true }, auth },
    submission: { backend: 'smtp', smtp: { host: 'smtp.example.com', port: 465, secure: true }, auth, allowedFrom: ['work@example.com'] } };
  const original = JSON.stringify({ version: 2, accounts: [account] });
  await writeFile(path, original);
  const bind = (steps = [], env = {}, ...flags) => terminal(['account', 'bind-secret', '--account', 'work', ...flags], steps, { configDir, env: { TEST_TRACE: trace, ...env } });
  const answer = text => [step('Is every server correct? (yes/no) [no]: ', text)];
  for (const flag of ['--json', '--non-interactive']) {
    const denied = await bind([], {}, flag);
    assert.equal(denied.status, 2); assert.match(denied.output, /INTERACTIVE_REQUIRED/); assert.doesNotMatch(denied.output, /imap\.example/);
  }
  const declined = await bind(answer(''));
  assert.equal(declined.status, 130); assert.match(declined.output, /IMAP {2}imap\.example\.com {2}port 993 .*\r?\n {2}SMTP {2}smtp\.example\.com {2}port 465/);
  assert.match(declined.output, /work\\u202eitem/); assert.ok(!declined.output.includes('\u202e'));
  await assert.rejects(access(trace));
  const failed = await bind(answer('yes'), { TEST_ERROR: 'AUTH_FAILED' });
  assert.equal(failed.status, 3); assert.doesNotMatch(await readFile(trace, 'utf8'), /secret.bind/);
  await rm(trace);
  const approved = await bind(answer('yes'));
  assert.equal(approved.status, 0, approved.output); assert.match(approved.output, /Credential approved: work/);
  const rows = (await readFile(trace, 'utf8')).trim().split('\n').map(JSON.parse);
  assert.deepEqual(rows.map(row => row.destinations?.map(to => `${to.protocol}:${to.host}:${to.port}`) ?? row.operation), ['account.test', ['imap:imap.example.com:993'], ['smtp:smtp.example.com:465']]);
  assert.equal(await readFile(path, 'utf8'), original);
});
test('rename changes the ID in a terminal only, and request IDs still apply', async () => {
  const configDir = join(root, 'rename'); await mkdir(configDir);
  const path = join(configDir, 'config.json'); const trace = join(root, 'rename.trace');
  const auth = { kind: 'password', secretRef: { kind: 'env', name: 'DISPATCH_TEST_ONLY' } };
  const smtp = { backend: 'smtp', smtp: { host: 'smtp.example.com', port: 465, secure: true }, auth, allowedFrom: ['work@example.com'] };
  const accounts = ['work', 'home'].map(id => ({ id, email: 'work@example.com', capabilities: ['send'], submission: smtp }));
  const original = JSON.stringify({ version: 2, accounts });
  await writeFile(path, original);
  const input = join(root, 'rename.json');
  await writeFile(input, JSON.stringify({ to: ['you@example.com'], subject: 'Hi', body: { text: 'Hello' } }));
  const run = (args, ...flags) => terminal([...args, ...flags], [], { configDir, env: { TEST_TRACE: trace } });
  const rename = (from, to, ...flags) => run(['account', 'rename', '--account', from, '--to', to], ...flags);
  const send = id => run(['message', 'send', '--account', id, '--input', input, '--request-id', 'one'], '--json');
  assert.equal((await send('work')).status, 0);
  for (const flag of ['--json', '--non-interactive']) {
    const denied = await rename('work', 'office', flag);
    assert.equal(denied.status, 2); assert.match(denied.output, /INTERACTIVE_REQUIRED/);
  }
  const taken = await rename('work', 'home');
  assert.equal(taken.status, 2); assert.match(taken.output, /INVALID_ARGUMENT[^]*must differ/);
  assert.equal((await rename('missing', 'office')).status, 3);
  assert.equal(await readFile(path, 'utf8'), original);
  const renamed = await rename('work', 'office');
  assert.equal(renamed.status, 0, renamed.output); assert.match(renamed.output, /Renamed: office {2}work@example\.com/);
  const again = await send('office');
  assert.equal(again.status, 0, again.output); assert.match(again.output, /"account":"office"/);
  assert.equal((await readFile(trace, 'utf8')).match(/"operation":"submit"/g).length, 1);
});
test('TTY still suppresses prompts under JSON, non-interactive, config mode and conflicting modes', async () => {
  for (const [args, code] of [
    [['--json'], 'INTERACTIVE_REQUIRED'], [['--non-interactive'], 'INTERACTIVE_REQUIRED'],
    [['--interactive', '--json'], 'INVALID_ARGUMENT'], [['--interactive', '--non-interactive'], 'INVALID_ARGUMENT'],
    [['--interactive', '--config', 'missing'], 'INVALID_ARGUMENT'], [['--config', 'missing'], 'INVALID_CONFIG'],
  ]) {
    const result = await terminal(['account', 'add', ...args]);
    assert.match(result.output, new RegExp(code)); assert.doesNotMatch(result.output, /Account ID:|Credential source/);
  }
});
test('validates IDs, addresses, security and ports without probing until input is valid', async () => {
  const result = await terminal(['account', 'add', '--interactive'], [
    step('Account ID: ', '../bad'), step('Account ID: ', 'validated'),
    step('Email address: ', 'bad'), step('Email address: ', 'validated@example.com'),
    step('Provider (gmail/yahoo/custom) [custom]: ', ''), step('IMAP host: ', 'imap.example.com'),
    step('Security (tls/starttls) [tls]: ', 'plain'), step('Security (tls/starttls) [tls]: ', ''),
    step('IMAP port [993]: ', '0'), step('IMAP port [993]: ', ''), credential('env'),
    step('Environment variable name: ', 'bad name'), step('Environment variable name: ', 'DISPATCH_TEST_PASSWORD'),
  ], { configDir: join(root, 'validated') });
  assert.equal(result.status, 0, result.output); assert.match(result.output, /Invalid value; try again/);
});
test('prompt time is excluded from the verification deadline', async () => {
  const result = await terminal(['account', 'add', '--timeout-ms', '100'], [
    { ...step('Account ID: ', 'delayed'), delay: 0.25 }, ...identity('delayed').slice(1), ...custom(), credential('env'), step('Environment variable name: ', 'DISPATCH_TEST_PASSWORD'),
  ], { configDir: join(root, 'delayed') });
  assert.equal(result.status, 0, result.output);
});
test('cancellation while answering or verifying restores the terminal and leaves config absent', async () => {
  for (const [name, steps, env, code] of [
    ['ctrl-c', [{ expect: 'Account ID: ', send: '\u0003' }], {}, 130],
    ['ctrl-d', [{ expect: 'Account ID: ', send: '\u0004' }], {}, 130],
    ['term', [{ expect: 'Email address: ', signal: 'SIGTERM' }], {}, 143],
    ['verifying', [...custom(), credential('env'), step('Environment variable name: ', 'DISPATCH_TEST_PASSWORD'), { expect: 'Verifying read access', send: '\u0003' }], { TEST_MODE: 'wait' }, 130],
    ['timeout', [...custom(), credential('env'), step('Environment variable name: ', 'DISPATCH_TEST_PASSWORD')], { TEST_MODE: 'wait' }, 5],
  ]) {
    const configDir = join(root, name);
    const answers = name === 'term' ? [identity()[0], ...steps] : ['verifying', 'timeout'].includes(name) ? [...identity(), ...steps] : steps;
    const result = await terminal(['account', 'add', '--timeout-ms', '200'], answers, { configDir, env });
    assert.equal(result.status, code, result.output); await assert.rejects(access(configDir));
  }
});
test('failed authentication and legacy config preserve existing bytes', async () => {
  const configDir = join(root, 'fail'); await mkdir(configDir);
  const path = join(configDir, 'config.json'); const original = '{"version":2,"accounts":[]}\n'; await writeFile(path, original);
  const failed = await terminal(['account', 'add'], [...identity(), ...custom(), credential('env'), step('Environment variable name: ', 'DISPATCH_TEST_PASSWORD')], { configDir, env: { TEST_ERROR: 'AUTH_FAILED' } });
  assert.equal(failed.status, 3); assert.equal(await readFile(path, 'utf8'), original);
  const legacy = '{"version":"1.0.0","password":"synthetic-secret"}'; await writeFile(path, legacy);
  const old = await terminal(['account', 'add'], [], { configDir });
  assert.match(old.output, /CONFIG_MIGRATION_REQUIRED/); assert.doesNotMatch(old.output, /Account ID:|synthetic-secret/);
  assert.equal(await readFile(path, 'utf8'), legacy);
});
test('new Keychain passwords are masked, edited correctly and never persisted in config', { skip: process.platform !== 'darwin' }, async () => {
  const configDir = join(root, 'keychain'); const trace = join(root, 'keychain.trace');
  const result = await terminal(['account', 'add'], [
    identity()[0], step('Email address: ', 'me@gmail.com'), step('Provider (gmail/yahoo/custom) [gmail]: ', ''), credential('new-keychain'),
    step('Password/app password (masked): ', 'discard\u0015synthetic-passwordX\u007f日本'),
  ], { configDir, env: { TEST_TRACE: trace, TEST_EXPECT_SECRET: 'synthetic-password日本' } });
  assert.equal(result.status, 0, result.output); assert.match(result.output, /\*{5}/); assert.doesNotMatch(result.output, /discard|synthetic-password|日本/);
  const saved = await readFile(join(configDir, 'config.json'), 'utf8'); assert.doesNotMatch(saved, /synthetic-password|日本/);
  const ref = JSON.parse(saved).accounts[0].retrieval.auth.secretRef;
  assert.equal(ref.service, 'dispatch.v2'); assert.match(ref.account, /^work\.[a-f0-9-]{36}$/);
  assert.deepEqual((await readFile(trace, 'utf8')).trim().split('\n').map(JSON.parse).map(row => row.operation), ['account.test', 'secret.create']);
  assert.match(await readFile(trace, 'utf8'), /"destinations":\[\{"protocol":"imap","host":"imap.gmail.com","port":993\}\]/);
});
test('existing Keychain references do not create secrets; failed new-item writes do not save', { skip: process.platform !== 'darwin' }, async () => {
  const trace = join(root, 'reference.trace');
  const result = await terminal(['account', 'add'], [...identity(), ...custom(), credential('keychain'), step('Keychain account: ', 'existing')],
    { configDir: join(root, 'keychain-reference'), env: { TEST_TRACE: trace } });
  assert.equal(result.status, 0, result.output);
  const saved = JSON.parse(await readFile(join(root, 'keychain-reference', 'config.json'), 'utf8'));
  assert.deepEqual(saved.accounts[0].retrieval.auth.secretRef, { kind: 'keychain', service: 'dispatch.v2', account: 'existing' });
  assert.doesNotMatch(await readFile(trace, 'utf8'), /secret.create/);
  const configDir = join(root, 'keychain-failed');
  const failed = await terminal(['account', 'add'], [...identity(), ...custom(), credential('new-keychain'), step('Password/app password (masked): ', 'private-synthetic')],
    { configDir, env: { TEST_SECRET_ERROR: '1' } });
  assert.equal(failed.status, 3); assert.doesNotMatch(failed.output, /private-synthetic/); await assert.rejects(access(configDir));
});
test('cancelling masked entry never verifies or creates a credential', { skip: process.platform !== 'darwin' }, async () => {
  const configDir = join(root, 'masked-cancel'); const trace = join(root, 'masked-cancel.trace');
  const result = await terminal(['account', 'add'], [...identity(), ...custom(), credential('new-keychain'),
    { expect: 'Password/app password (masked): ', send: 'private-synthetic\u0003' }], { configDir, env: { TEST_TRACE: trace } });
  assert.equal(result.status, 130); assert.doesNotMatch(result.output, /private-synthetic/);
  await assert.rejects(access(configDir)); await assert.rejects(access(trace));
});
test('oversized terminal input fails without saving and restores terminal settings', async () => {
  const configDir = join(root, 'oversized');
  const result = await terminal(['account', 'add'], [step('Account ID: ', 'x'.repeat(1025))], { configDir });
  assert.equal(result.status, 2); assert.match(result.output, /INVALID_ARGUMENT/); await assert.rejects(access(configDir));
});
