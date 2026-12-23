import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { executable } from './fixtures/binaries.mjs';

function run(args) {
  return spawnSync(executable, args, {
    encoding: 'utf8', input: '', timeout: 5000,
    env: { PATH: process.env.PATH, HOME: '/nonexistent-dispatch-test-home' },
  });
}
test('help succeeds without config or an interactive terminal', () => {
  for (const args of [[], ['--help']]) {
    const result = run(args);
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /Usage: dispatch /);
    assert.match(result.stdout, /schema/);
    assert.equal(result.stderr, '');
  }
});
test('schema returns exactly one JSON envelope without credentials', () => {
  for (const args of [['schema', '--json'], ['--json', 'schema']]) {
    const result = run(args);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout.trim().split('\n').length, 1);
    const value = JSON.parse(result.stdout);
    assert.equal(value.schemaVersion, 1);
    assert.equal(value.ok, true);
    assert.equal(value.data.operations['message.search'].available, true);
    assert.equal(value.data.limits.page.max, 100);
    assert.equal(value.data.operations['message.send'].available, true);
    assert.equal(value.data.submissionLimits.bodyBytes, 262144);
    assert.equal(result.stderr, '');
  }
});
test('JSON help uses the same envelope', () => {
  for (const args of [['--json'], ['--help', '--json'], ['schema', '--help', '--json']]) {
    const result = run(args);
    assert.equal(result.status, 0);
    assert.equal(JSON.parse(result.stdout).ok, true);
  }
});
test('usage errors are structured, redacted, and exit with code 2', () => {
  for (const args of [['message', 'search'], ['message', 'send'], ['message', 'reply'], ['--password=secret'], ['schema', 'extra'], ['schema', '--unknown']]) {
    const result = run([...args, '--json']);
    assert.equal(result.status, 2, result.stderr);
    const value = JSON.parse(result.stdout);
    assert.equal(value.ok, false);
    assert.equal(value.error.code, 'INVALID_ARGUMENT');
    assert.equal(result.stderr, '');
    assert.doesNotMatch(result.stdout, /secret/);
  }
});
