import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { executable } from './fixtures/binaries.mjs';

test('Keychain references use mounted secrets, only for the servers they list', { skip: process.platform !== 'linux' }, async () => {
  const root = await mkdtemp(join(tmpdir(), 'dispatch-linux-'));
  try {
    // Port 1 refuses connections, so reaching the network shows that the secret was released.
    const secretRef = { kind: 'keychain', service: 'dispatch.v2', account: 'work' };
    await writeFile(join(root, 'config.json'), JSON.stringify({ version: 2, accounts: [{ id: 'work', email: 'me@example.com',
      capabilities: ['read'], retrieval: { backend: 'imap', imap: { host: '127.0.0.1', port: 1, secure: true },
        auth: { kind: 'password', secretRef } } }] }));
    const code = () => {
      const result = spawnSync(executable, ['account', 'test', '--account', 'work', '--config-dir', root, '--json'],
        { env: { CREDENTIALS_DIRECTORY: root }, encoding: 'utf8' });
      assert.doesNotMatch(result.stdout + result.stderr, /synthetic-password/);
      return JSON.parse(result.stdout).error.code;
    };
    assert.equal(code(), 'AUTH_REQUIRED');
    const provide = server => writeFile(join(root, 'dispatch.v2.work'), `dispatch.binding.v1 ${server}\nsynthetic-password\n`);
    await provide('imap:127.0.0.1:993');
    assert.equal(code(), 'AUTH_REQUIRED');
    await provide('imap:127.0.0.1:1');
    assert.equal(code(), 'NETWORK_ERROR');
  } finally { await rm(root, { recursive: true, force: true }); }
});
