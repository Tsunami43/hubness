import { tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join, resolve } from 'node:path';

// install.sh against a release folder on disk (HUBNESS_RELEASE_URL=file://…): the "binaries"
// are scripts that only answer --version with their flavor
const script = resolve(import.meta.dirname, '../../../install.sh');
const os = execFileSync('uname', ['-s'], { encoding: 'utf8' }).trim();
const arch = execFileSync('uname', ['-m'], { encoding: 'utf8' }).trim();
const target = os === 'Linux' && /x86_64|amd64/.test(arch) ? 'x86_64-unknown-linux-gnu' : os === 'Darwin' && /arm64|aarch64/.test(arch) ? 'aarch64-apple-darwin' : null;

const root = join(tmp, 'install');
const releases = join(root, 'releases');
mkdirSync(join(releases, 'latest', 'download'), { recursive: true });
writeFileSync(join(releases, 'latest', 'download', 'VERSION'), 'v9.9.9\n');
for (const flavor of ['full', 'client']) {
  if (!target) break;
  const name = `hubness-9.9.9-${target}-${flavor}`;
  const dir = join(root, 'build', name);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'hubness'), `#!/bin/sh\necho "hubness 9.9.9 (${flavor}) ${target}"\n`);
  chmodSync(join(dir, 'hubness'), 0o755);
  const out = join(releases, 'download', 'v9.9.9');
  mkdirSync(out, { recursive: true });
  execFileSync('tar', ['-czf', join(out, `${name}.tar.gz`), '-C', join(root, 'build'), name]);
  const sum = createHash('sha256').update(readFileSync(join(out, `${name}.tar.gz`))).digest('hex');
  writeFileSync(join(out, `${name}.tar.gz.sha256`), `${sum}  ${name}.tar.gz\n`);
}

function install(dir: string, ...args: string[]) {
  return spawnSync('sh', [script, '--no-start', '--dir', dir, ...args], {
    encoding: 'utf8',
    // never the real systemd, profile or binaries
    env: { PATH: process.env.PATH, HOME: join(root, 'home'), HUBNESS_RELEASE_URL: `file://${releases}`, HUBNESS_SYSTEMCTL: '/bin/false' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}
const flavorOf = (dir: string) => execFileSync(join(dir, 'hubness'), ['--version'], { encoding: 'utf8' }).match(/\((\w+)\)/)?.[1];

test('install.sh: --tui-only never replaces an installed full build', { skip: !target && 'no release target for this machine' }, () => {
  const bin = join(root, 'bin');
  const full = install(bin);
  assert.equal(full.status, 0, full.stderr);
  assert.equal(flavorOf(bin), 'full');

  const client = install(bin, '--tui-only');
  assert.notEqual(client.status, 0, 'refused');
  assert.match(client.stderr + client.stdout, /full build/);
  assert.equal(flavorOf(bin), 'full', 'the full build is still there');

  const elsewhere = join(root, 'tui-bin');
  const other = install(elsewhere, '--tui-only');
  assert.equal(other.status, 0, other.stderr);
  assert.equal(flavorOf(elsewhere), 'client', 'another folder is fine');
  const again = install(elsewhere, '--tui-only');
  assert.equal(again.status, 0, 'a client over a client is an upgrade');
  assert.equal(flavorOf(bin), 'full');
});
