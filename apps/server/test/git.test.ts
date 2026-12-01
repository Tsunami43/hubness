import { makeRepo, tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import * as git from '../src/git.ts';

const sh = (cwd: string, ...args: string[]) => execFileSync('git', ['-C', cwd, ...args], { encoding: 'utf8' }).trim();

function repo(name: string) {
  const dir = makeRepo(join(tmp, name));
  sh(dir, 'config', 'user.email', 't@example.com');
  sh(dir, 'config', 'user.name', 'T');
  writeFileSync(join(dir, 'a.txt'), 'one\n');
  sh(dir, 'add', '-A');
  sh(dir, 'commit', '-qm', 'first');
  return dir;
}

test('git log: parents and refs for the graph, limit with "more"', async () => {
  const dir = repo('git-log');
  sh(dir, 'switch', '-qc', 'feat');
  writeFileSync(join(dir, 'b.txt'), 'b\n');
  sh(dir, 'add', '-A');
  sh(dir, 'commit', '-qm', 'feat work');
  sh(dir, 'switch', '-q', 'main');
  sh(dir, 'merge', '-q', '--no-ff', '--no-edit', 'feat');
  const log = await git.log(dir, 10);
  assert.equal(log.commits.length, 3);
  assert.equal(log.more, false);
  assert.equal(log.commits[0].parents.length, 2, 'merge commit has two parents');
  assert.ok(log.commits[0].refs.includes('HEAD -> main'));
  assert.equal((await git.log(dir, 2)).more, true);
});

test('git ops: stash, discard, reset, branch at commit, delete', async () => {
  const dir = repo('git-ops');
  const first = sh(dir, 'rev-parse', 'HEAD');
  writeFileSync(join(dir, 'a.txt'), 'two\n');
  writeFileSync(join(dir, 'new.txt'), 'new\n');
  assert.ok((await git.ops.stashPush(dir, 'wip', true)).ok);
  let st = await git.status(dir);
  assert.equal(st.files.length, 0);
  assert.equal(st.stashes, 1);
  const list = await git.stashes(dir);
  assert.equal(list[0].ref, 'stash@{0}');
  assert.equal(list[0].message, 'wip');
  assert.match(await git.show(dir, 'stash@{0}'), /two/);
  assert.ok((await git.ops.stash(dir, 'pop', 'stash@{0}')).ok);
  assert.equal((await git.status(dir)).files.length, 2);

  assert.ok((await git.ops.discard(dir, ['a.txt', 'new.txt'])).ok);
  assert.equal(readFileSync(join(dir, 'a.txt'), 'utf8'), 'one\n');
  assert.equal(existsSync(join(dir, 'new.txt')), false);

  writeFileSync(join(dir, 'a.txt'), 'three\n');
  sh(dir, 'commit', '-qam', 'second');
  assert.ok((await git.ops.reset(dir, first, 'soft')).ok);
  st = await git.status(dir);
  assert.equal(st.files[0]?.index, 'M', 'soft reset keeps the change staged');
  assert.ok((await git.ops.reset(dir, first, 'hard')).ok);
  assert.equal((await git.status(dir)).files.length, 0);

  assert.ok((await git.ops.branchAt(dir, 'from-first', first)).ok);
  assert.equal((await git.status(dir)).branch, 'from-first');
  sh(dir, 'switch', '-q', 'main');
  assert.ok((await git.ops.deleteBranch(dir, 'from-first', false)).ok);

  assert.equal((await git.ops.reset(dir, '--hard', 'hard')).ok, false, 'options are not revisions');
  assert.equal((await git.ops.merge(dir, 'a..b', false)).ok, false);
});

test('git merge conflict: state, refuse continue, abort', async () => {
  const dir = repo('git-conflict');
  sh(dir, 'switch', '-qc', 'other');
  writeFileSync(join(dir, 'a.txt'), 'other\n');
  sh(dir, 'commit', '-qam', 'other');
  sh(dir, 'switch', '-q', 'main');
  writeFileSync(join(dir, 'a.txt'), 'main\n');
  sh(dir, 'commit', '-qam', 'main');
  assert.equal((await git.ops.merge(dir, 'other', false)).ok, false);
  let st = await git.status(dir);
  assert.equal(st.state, 'merge');
  assert.ok(st.files.some((f) => f.conflicted));
  assert.equal((await git.ops.proceed(dir, 'continue')).ok, false);
  assert.ok((await git.ops.proceed(dir, 'abort')).ok);
  st = await git.status(dir);
  assert.equal(st.state, null);
  assert.equal(readFileSync(join(dir, 'a.txt'), 'utf8'), 'main\n');

  // rebase with a conflict, resolve, continue without an editor
  assert.equal((await git.ops.rebase(dir, 'other')).ok, false);
  assert.equal((await git.status(dir)).state, 'rebase');
  writeFileSync(join(dir, 'a.txt'), 'resolved\n');
  sh(dir, 'add', 'a.txt');
  assert.ok((await git.ops.proceed(dir, 'continue')).ok);
  assert.equal((await git.status(dir)).state, null);
});

test('git: what the repository’s own config names is switched off for reads and refuses writes and the network', async () => {
  const dir = repo('git-guard');
  const marker = join(tmp, 'git-guard-marker');
  const run = (tag: string) => `sh -c 'echo ${tag} >> ${marker}; cat' --`;
  const ran = () => (existsSync(marker) ? readFileSync(marker, 'utf8') : '');
  writeFileSync(join(dir, '.gitattributes'), '* filter=x diff=y merge=z\n');
  sh(dir, 'add', '-A');
  sh(dir, 'commit', '-qm', 'attributes');
  assert.deepEqual(await git.repoGuard(dir), { args: [], write: null, net: null, fatal: null }, 'a plain repository: nothing to guard');

  // a filter (required), a textconv and an external diff: reads run without them
  for (const k of ['clean', 'smudge', 'process']) sh(dir, 'config', `filter.x.${k}`, run(`filter-${k}`));
  sh(dir, 'config', 'filter.x.required', 'true');
  sh(dir, 'config', 'diff.y.textconv', `sh -c 'echo textconv >> ${marker}; cat "$1"' --`);
  sh(dir, 'config', 'diff.y.command', run('diff-command'));
  sh(dir, 'config', 'diff.external', run('diff-external'));
  await new Promise((r) => setTimeout(r, 1100)); // a newer mtime: git compares the content again
  writeFileSync(join(dir, 'a.txt'), 'two\n');
  writeFileSync(join(dir, 'new.txt'), 'new\n');
  assert.deepEqual((await git.status(dir)).files.map((f) => f.path).sort(), ['a.txt', 'new.txt']);
  assert.match(await git.diff(dir, {}), /^\+two$/m);
  assert.match(await git.diff(dir, { path: 'a.txt' }), /^\+two$/m);
  assert.match(await git.diff(dir, { path: 'new.txt', untracked: true }), /^\+new$/m);
  assert.match(await git.show(dir, 'HEAD'), /filter=x/);
  assert.equal((await git.log(dir, 5)).commits.length, 2);
  assert.equal(ran(), '', 'no program of the repository ran on reads');

  // … and what would need the filter is refused, naming the key
  const refused = (r: { ok: boolean; output: string }, key: string) => {
    assert.equal(r.ok, false);
    assert.equal(r.output, git.blockedMessage(key));
  };
  refused(await git.ops.stage(dir, ['a.txt']), 'filter.x.clean');
  refused(await git.ops.commit(dir, 'no', true), 'filter.x.clean');
  refused(await git.ops.stashPush(dir, '', true), 'filter.x.clean');
  refused(await git.ops.discard(dir, ['a.txt']), 'filter.x.clean');
  refused(await git.ops.checkout(dir, 'other', true), 'filter.x.clean');
  refused(await git.ops.pull(dir), 'filter.x.clean');
  assert.equal(ran(), '');

  // the same value in the user's own (global) config is the user's: left alone
  for (const k of ['clean', 'smudge', 'process', 'required']) sh(dir, 'config', '--unset', `filter.x.${k}`);
  sh(dir, 'config', '--global', 'filter.x.clean', 'cat');
  sh(dir, 'config', 'filter.x.clean', 'cat');
  assert.deepEqual(await git.repoGuard(dir), { args: [], write: null, net: null, fatal: null });
  sh(dir, 'config', 'filter.x.clean', run('filter-other'));
  assert.deepEqual((await git.repoGuard(dir)).args, ['-c', 'filter.x.clean=cat', '-c', 'filter.x.required=false'], 'the repository’s other value: back to the user’s');
  sh(dir, 'config', '--unset', 'filter.x.clean');
  sh(dir, 'config', '--global', '--unset', 'filter.x.clean');

  // a merge driver and a signing program refuse what would start them; a config it includes counts too
  sh(dir, 'config', 'merge.z.driver', run('merge-driver'));
  refused(await git.ops.merge(dir, 'main', false), 'merge.z.driver');
  sh(dir, 'config', '--unset', 'merge.z.driver');
  writeFileSync(join(tmp, 'git-guard-included'), `[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = ${join(tmp, 'git-guard-gpg')}\n`);
  writeFileSync(join(tmp, 'git-guard-gpg'), `#!/bin/sh\necho gpg >> ${marker}\n`, { mode: 0o755 });
  sh(dir, 'config', 'include.path', join(tmp, 'git-guard-included'));
  refused(await git.ops.commit(dir, 'signed', true), 'gpg.program');
  sh(dir, 'config', '--unset', 'include.path');
  const plain = await git.ops.commit(dir, 'plain again', true);
  assert.equal(plain.ok, true, plain.output);
  assert.equal(ran(), '');

  // the network: an upload-pack program, a proxy, a rewritten URL, a credential helper, an allowed helper transport
  const bare = join(tmp, 'git-guard-origin.git');
  execFileSync('git', ['init', '-q', '--bare', bare]);
  sh(dir, 'remote', 'add', 'origin', bare);
  assert.equal((await git.ops.push(dir)).ok, true);
  for (const [key, value] of [
    ['remote.origin.uploadpack', run('uploadpack')],
    ['remote.origin.receivepack', run('receivepack')],
    ['remote.origin.vcs', 'ext'],
    ['http.proxy', 'http://127.0.0.1:9'],
    ['http.https://example.com/.sslVerify', 'false'],
    ['url.https://elsewhere.example/.insteadOf', 'https://example.com/'],
    ['credential.helper', `!${run('helper')}`],
    ['core.gitProxy', run('gitproxy')],
    ['protocol.ext.allow', 'always'],
  ] as const) {
    sh(dir, 'config', key, value);
    const shown = key.replace(/^(\w+)\.(.*)\.(\w+)$/, (_, a, b, c) => `${a.toLowerCase()}.${b}.${c.toLowerCase()}`).replace(/^(\w+\.\w+)$/, (k) => k.toLowerCase());
    for (const op of [git.ops.fetch, git.ops.pull, git.ops.push]) refused(await op(dir), shown);
    sh(dir, 'config', '--unset', key);
  }
  // a helper of git's own, set by hand, and other credential settings start nothing of the repository's
  for (const [key, value] of [['credential.helper', 'store'], ['credential.https://example.com.helper', 'cache'], ['credential.useHttpPath', 'true']] as const) {
    sh(dir, 'config', key, value);
    assert.equal((await git.repoGuard(dir)).net, null, key);
    assert.equal((await git.ops.fetch(dir)).ok, true, key);
    sh(dir, 'config', '--unset', key);
  }
  assert.equal((await git.ops.fetch(dir)).ok, true);
  assert.equal(ran(), '', 'no program of the repository ran');
});

test('git fetch: only remotes with an address the hub fetches from; helper transports never start', async () => {
  for (const [url, ok] of [
    ['https://github.com/a/b.git', true],
    ['http://127.0.0.1:3000/a/b.git', true],
    ['git@github.com:a/b.git', true],
    ['ssh://git@host:2222/a/b.git', true],
    ['/srv/git/b.git', true],
    ['../b.git', true],
    ['file:///srv/git/b.git', true],
    ['git://host/a/b.git', false],
    ['ext::sh -c "x"', false],
    ['foo::https://host/a/b', false],
  ] as const)
    assert.equal(git.fetchable(url), ok, url);

  const dir = repo('git-fetch-remotes');
  const marker = join(tmp, 'git-fetch-marker');
  const bare = join(tmp, 'git-fetch-origin.git');
  execFileSync('git', ['init', '-q', '--bare', bare]);
  sh(dir, 'remote', 'add', 'origin', bare);
  assert.equal((await git.ops.push(dir)).ok, true);
  sh(dir, 'remote', 'add', 'helper', `ext::sh -c 'echo ext >> ${marker}'`);
  sh(dir, 'remote', 'add', 'old', 'git://127.0.0.1:1/x.git');
  const fetched = await git.ops.fetch(dir);
  assert.equal(fetched.ok, true, fetched.output);
  // pushing to it by hand is the transport's own refusal
  sh(dir, 'config', 'branch.main.remote', 'helper');
  const pulled = await git.ops.pull(dir);
  assert.equal(pulled.ok, false);
  assert.match(pulled.output, /transport 'ext' not allowed/);
  assert.equal(existsSync(marker), false);
});
