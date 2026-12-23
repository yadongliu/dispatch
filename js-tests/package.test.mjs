// The checks of scripts/test-package.mjs that concern the program rather than its npm packages.
import { mkdir, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { executable } from './fixtures/binaries.mjs';
import { checkRetrieval } from './fixtures/package-retrieval.mjs';

test('retrieves, marks, moves and renames over TLS with real adapters', async t => {
  const temporary = await mkdtemp(join(tmpdir(), 'dispatch-package-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const config = join(temporary, 'config');
  await mkdir(config);
  await checkRetrieval({ executable, consumer: temporary, temporary, config });
});
