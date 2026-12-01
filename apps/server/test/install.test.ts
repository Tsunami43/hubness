import { tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join, resolve } from 'node:path';
import { minisignKey } from './fixtures/minisign.ts';

// install.sh against a release folder on disk (HUBNESS_RELEASE_URL=file://…): the "binaries"
// are scripts that only answer --version, naming the archive they came from
const script = resolve(import.meta.dirname, '../../../install.sh');
const os = execFileSync('uname', ['-s'], { encoding: 'utf8' }).trim();
const arch = execFileSync('uname', ['-m'], { encoding: 'utf8' }).trim();
const target = os === 'Linux' && /x86_64|amd64/.test(arch) ? 'x86_64-unknown-linux-gnu' : os === 'Darwin' && /arm64|aarch64/.test(arch) ? 'aarch64-apple-darwin' : null;

const root = join(tmp, 'install');
const releases = join(root, 'releases');
mkdirSync(join(releases, 'latest', 'download'), { recursive: true });
writeFileSync(join(releases, 'latest', 'download', 'VERSION'), 'v9.9.9\n');
// the release key of these tests (install.sh gets it through HUBNESS_RELEASE_PUBKEY)
const key = minisignKey();

/** A release like release.yml makes it: the binary under both names (-full, and -client for
 * former client builds), .sha256 files, SHA256SUMS and its signature. */
function release(version: string, signature: 'good' | 'forged' | 'none' = 'good', tamper = false) {
  const out = join(releases, 'download', `v${version}`);
  mkdirSync(out, { recursive: true });
  const sums: string[] = [];
  for (const flavor of ['full', 'client']) {
    const name = `hubness-${version}-${target}-${flavor}`;
    const dir = join(root, 'build', name);
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, 'hubness'), `#!/bin/sh\necho "hubness ${version} ${target} ${flavor}"\n`);
    chmodSync(join(dir, 'hubness'), 0o755);
    execFileSync('tar', ['-czf', join(out, `${name}.tar.gz`), '-C', join(root, 'build'), name]);
    const sum = createHash('sha256').update(readFileSync(join(out, `${name}.tar.gz`))).digest('hex');
    writeFileSync(join(out, `${name}.tar.gz.sha256`), `${sum}  ${name}.tar.gz\n`);
    sums.push(`${tamper ? '0'.repeat(64) : sum}  ${name}.tar.gz\n`);
  }
  const list = Buffer.from(sums.join(''));
  writeFileSync(join(out, 'SHA256SUMS'), list);
  if (signature !== 'none') writeFileSync(join(out, 'SHA256SUMS.minisig'), (signature === 'good' ? key : minisignKey()).sign(list));
}
if (target) release('9.9.9');

// a `minisign` that really checks the signature (node:crypto; CI has no minisign), or none
const fakeMinisign = join(root, 'minisign');
writeFileSync(fakeMinisign, `#!/bin/sh\nexec ${process.execPath} --disable-warning=ExperimentalWarning ${join(import.meta.dirname, 'fixtures', 'fake-minisign.ts')} "$@"\n`);
chmodSync(fakeMinisign, 0o755);
const noMinisign = join(root, 'no-such-minisign');

function install(dir: string, ...args: string[]) {
  return installWith(noMinisign, dir, ...args);
}
function installWith(minisign: string, dir: string, ...args: string[]) {
  return spawnSync('sh', [script, '--no-start', '--dir', dir, ...args], {
    encoding: 'utf8',
    // never the real systemd, profile, binaries or release key
    env: {
      PATH: process.env.PATH,
      HOME: join(root, 'home'),
      HUBNESS_RELEASE_URL: `file://${releases}`,
      HUBNESS_RELEASE_PUBKEY: key.publicKey,
      HUBNESS_MINISIGN: minisign,
      HUBNESS_SYSTEMCTL: '/bin/false',
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}
/** Which archive the installed "binary" came from (the fixtures name it). */
const flavorOf = (dir: string) => execFileSync(join(dir, 'hubness'), ['--version'], { encoding: 'utf8' }).trim().split(' ').pop();

test('install.sh: one build; --tui-only (gone) installs it without a hub, also over a former client build', { skip: !target && 'no release target for this machine' }, () => {
  const bin = join(root, 'bin');
  mkdirSync(bin, { recursive: true });
  writeFileSync(join(bin, 'hubness'), `#!/bin/sh\necho "hubness 0.4.9 (client) ${target}"\n`);
  chmodSync(join(bin, 'hubness'), 0o755);
  const run = spawnSync('sh', [script, '--tui-only', '--dir', bin], {
    encoding: 'utf8',
    env: { PATH: process.env.PATH, HOME: join(root, 'home'), HUBNESS_RELEASE_URL: `file://${releases}`, HUBNESS_RELEASE_PUBKEY: key.publicKey, HUBNESS_MINISIGN: noMinisign, HUBNESS_SYSTEMCTL: '/bin/false' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  assert.equal(run.status, 0, run.stderr);
  assert.match(run.stderr, /--tui-only is gone/);
  assert.equal(flavorOf(bin), 'full', 'the one build replaced the client build');
  assert.doesNotMatch(run.stdout, /Starting the hub/);
});

test('install.sh: checks the release signature (with minisign) and the archive against SHA256SUMS', { skip: !target && 'no release target for this machine' }, () => {
  const signed = fakeMinisign;
  const bin = join(root, 'signed-bin');
  const good = installWith(signed, bin);
  assert.equal(good.status, 0, good.stderr);
  assert.match(good.stdout, /signature verified/);
  assert.match(good.stdout, /checksum verified/);
  assert.equal(flavorOf(bin), 'full');

  const plain = install(join(root, 'plain-bin'));
  assert.equal(plain.status, 0, plain.stderr);
  assert.match(plain.stderr, /minisign is not installed: the release signature is NOT checked/, 'without minisign: says plainly that the signature is not checked');
  assert.doesNotMatch(plain.stdout, /signature verified/);

  release('9.9.8', 'forged');
  const forged = installWith(signed, join(root, 'forged-bin'), '--version', '9.9.8');
  assert.notEqual(forged.status, 0, 'a signature by another key is refused');
  assert.match(forged.stderr, /doesn't match the hubness release key/);

  release('9.9.7', 'good', true);
  const tampered = installWith(signed, join(root, 'tampered-bin'), '--version', '9.9.7');
  assert.notEqual(tampered.status, 0, 'an archive that differs from SHA256SUMS is refused');
  assert.match(tampered.stderr, /checksum mismatch/);
});

test('install.sh: a release from the first signed one on is not installed without its signature', { skip: !target && 'no release target for this machine' }, () => {
  const first = readFileSync(script, 'utf8').match(/^FIRST_SIGNED="([^"]+)"$/m)?.[1];
  const core = readFileSync(resolve(import.meta.dirname, '../../../crates/core/src/version.rs'), 'utf8').match(/^pub const FIRST_SIGNED: &str = "([^"]+)";$/m)?.[1];
  assert.ok(first, 'install.sh names the first signed release');
  assert.equal(first, core, 'the same one as hubness itself (crates/core/src/version.rs)');
  const [major, minor, patch] = first.split('.').map(Number) as [number, number, number];

  // whoever can replace release files could also delete the signature: that is no way around it
  const stripped = [first, `${major}.${minor}.${patch + 1}`, `${major + 1}.0.0-rc.1`];
  for (const version of stripped) {
    release(version, 'none');
    const r = installWith(fakeMinisign, join(root, `stripped-${version}`), '--version', version);
    assert.notEqual(r.status, 0, `${version} without a signature is refused`);
    assert.match(r.stderr, new RegExp(`has no signature .*releases from ${first.replaceAll('.', '\\.')} on are signed`), version);
    assert.throws(() => readFileSync(join(root, `stripped-${version}`, 'hubness')), 'nothing was installed');
  }
  // without minisign nothing can be checked either way: installed, and said so
  const unchecked = install(join(root, 'unchecked-bin'), '--version', first);
  assert.equal(unchecked.status, 0, unchecked.stderr);
  assert.match(unchecked.stderr, /the release signature is NOT checked/);

  // releases made before signing (and pre-releases of the first signed one) have none
  const before = [`${major}.${minor}.${patch}-rc.1`, minor > 0 ? `${major}.${minor - 1}.9` : '0.0.9'];
  for (const version of before) {
    release(version, 'none');
    const r = installWith(fakeMinisign, join(root, `before-${version}`), '--version', version);
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stderr, /is not signed \(a release made before /, version);
    assert.equal(flavorOf(join(root, `before-${version}`)), 'full');
  }
  for (const version of [...stripped, ...before]) rmSync(join(releases, 'download', `v${version}`), { recursive: true });

  const odd = installWith(fakeMinisign, join(root, 'odd-bin'), '--version', '9.9.9/../x');
  assert.notEqual(odd.status, 0);
  assert.match(odd.stderr, /not a version/);
});

test('install.sh carries the release key of minisign.pub (the one built into hubness update)', () => {
  const pub = readFileSync(resolve(import.meta.dirname, '../../../minisign.pub'), 'utf8').split('\n')[1]!.trim();
  const sh = readFileSync(script, 'utf8').match(/^RELEASE_KEY="\$\{HUBNESS_RELEASE_PUBKEY:-([^}]+)\}"$/m)?.[1];
  assert.equal(sh, pub);
});
