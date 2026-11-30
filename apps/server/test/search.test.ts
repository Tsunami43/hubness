import { tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { searchNode } from '../src/search.ts';

test('search without ripgrep skips a named pipe instead of blocking on it', async () => {
  // outside git the folder walk lists the pipe; reading it would block the event loop until a writer comes
  const dir = join(tmp, 'search-fifo');
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'a.txt'), 'needle\n');
  execFileSync('mkfifo', [join(dir, 'pipe')]);
  const r = await searchNode(dir, 'needle', { q: 'needle' });
  assert.deepEqual(r.files.map((f) => f.path), ['a.txt']);
});
