import { makeRepo, tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

// the agents' folders in the temporary HOME of setup.ts (the modules read it when they load)
const home = process.env.HOME!;
for (const d of ['.claude/projects', '.claude/skills', '.codex/sessions', '.config/opencode', '.local/share/opencode/storage']) mkdirSync(join(home, d), { recursive: true });
writeFileSync(join(home, '.claude/settings.json'), '{}');
writeFileSync(join(home, '.claude.json'), '{}');
writeFileSync(join(home, '.codex/state_5.sqlite'), '');

// keys and the hub's service settings, as on a real machine
mkdirSync(join(home, '.ssh'));
writeFileSync(join(home, '.ssh/id_ed25519'), 'PRIVATE KEY');
process.env.XDG_CONFIG_HOME = join(home, '.config');
mkdirSync(join(home, '.config/hubness'), { recursive: true });
writeFileSync(join(home, '.config/hubness/hub.env'), 'HUBNESS_SECRET_KEY=service-secret\n');

const { bwrapArgs, sandboxAvailable } = await import('../src/environments.ts');
const repo = makeRepo(join(tmp, 'work', 'repo'));
const h = (p: string) => join(home, p);

test("sandbox: agents' config is read-only, their runtime state writable, the deeper mount wins", () => {
  const args = bwrapArgs({ repos: [repo], cwd: repo });
  const at = (flag: string, p: string) => args.findIndex((a, i) => a === flag && args[i + 1] === p);
  for (const p of ['.claude', '.claude.json', '.codex/config.toml', '.codex/AGENTS.md', '.codex/rules', '.config/opencode'])
    assert.ok(at('--ro-bind', h(p)) >= 0, `${p} read-only`);
  for (const p of ['.claude/projects', '.claude/todos', '.codex', '.local/share/opencode']) assert.ok(at('--bind', h(p)) >= 0, `${p} writable`);
  assert.ok(at('--bind', h('.claude/projects')) > at('--ro-bind', h('.claude')), 'history folder mounted over the read-only config folder');
  assert.ok(at('--ro-bind', h('.codex/config.toml')) > at('--bind', h('.codex')), 'config mounted over the writable state folder');
  assert.equal(readFileSync(h('.codex/config.toml'), 'utf8'), '', 'a missing config.toml exists (empty) so the sandbox cannot create it');
  assert.ok(existsSync(h('.claude/todos')), 'runtime folders exist to be mounted');
});

test('sandbox (bwrap): writing agent settings fails, session history stays writable', (t) => {
  if (!sandboxAvailable()) return t.skip('bubblewrap is not installed');
  const args = bwrapArgs({ repos: [repo], cwd: repo });
  const write = (p: string) => spawnSync('bwrap', [...args, '--', 'sh', '-c', 'echo x >> "$1"', 'sh', h(p)], { encoding: 'utf8' }).status;
  for (const p of ['.claude/settings.json', '.claude/settings.local.json', '.claude/skills/evil.md', '.claude.json', '.codex/config.toml', '.config/opencode/opencode.json'])
    assert.notEqual(write(p), 0, `${p} must not be writable`);
  for (const p of ['.claude/projects/s.jsonl', '.claude/todos/t.json', '.codex/sessions/s.jsonl', '.codex/state_5.sqlite-wal', '.local/share/opencode/storage/s.json'])
    assert.equal(write(p), 0, `${p} must stay writable`);
  assert.equal(readFileSync(h('.claude/settings.json'), 'utf8'), '{}');
  assert.ok(!existsSync(h('.claude/settings.local.json')));
});

test('sandbox: a folder is mounted before what lies in it, whatever the kind of mount', () => {
  // where `p` is mounted (the first mount of it)
  const dest = (args: string[]) => (p: string) => args.findIndex((a, i) => ['--bind', '--ro-bind', '--tmpfs'].includes(a) && args[i + 1] === p);
  // a project that is the home folder: the keys, the hub's settings and the agents' config lie inside it
  const args = bwrapArgs({ repos: [home], cwd: home });
  const at = dest(args);
  const flagAt = (p: string) => args[at(p)];
  assert.equal(flagAt(home), '--bind');
  for (const p of ['.ssh', '.config/hubness']) {
    assert.equal(flagAt(h(p)), '--tmpfs', `${p} hidden`);
    assert.ok(at(h(p)) > at(home), `${p} is hidden after the project folder is mounted, not before`);
  }
  assert.ok(args.findIndex((a, i) => a === '--ro-bind' && args[i + 1] === h('.claude')) > at(home), 'the config stays read-only inside the project');
  // the usual layout: the project lies in the hidden hub folder and is shown again in it
  const inner = makeRepo(join(process.env.HUBNESS_HOME!, 'projects', 'inner'));
  const usual = bwrapArgs({ repos: [inner], cwd: inner });
  const hubAt = usual.findIndex((a, i) => a === '--tmpfs' && usual[i + 1] === process.env.HUBNESS_HOME);
  assert.ok(hubAt >= 0 && dest(usual)(inner) > hubAt, 'the scope repository is mounted over the hidden hub folder');
});

test('sandbox (bwrap): a project that is the home folder does not bring the keys and the config back', (t) => {
  if (!sandboxAvailable()) return t.skip('bubblewrap is not installed');
  const args = bwrapArgs({ repos: [home], cwd: home });
  const sh = (script: string, ...rest: string[]) => spawnSync('bwrap', [...args, '--', 'sh', '-c', script, 'sh', ...rest], { encoding: 'utf8' });
  assert.notEqual(sh('cat "$1"', h('.ssh/id_ed25519')).stdout, 'PRIVATE KEY', 'the key is not readable');
  assert.doesNotMatch(sh('cat "$1"', h('.config/hubness/hub.env')).stdout, /service-secret/, 'nor the hub settings');
  assert.doesNotMatch(sh('ls "$1"', process.env.HUBNESS_DATA_DIR!).stdout, /\S/, 'nor the hub data');
  assert.notEqual(sh('echo x >> "$1"', h('.claude/settings.json')).status, 0, 'the agents\' config is still read-only');
  assert.equal(readFileSync(h('.claude/settings.json'), 'utf8'), '{}');
  assert.equal(sh('echo x > "$1"', h('notes.txt')).status, 0, 'the project itself is writable');
  assert.equal(sh('echo x >> "$1"', h('.claude/projects/s.jsonl')).status, 0, 'and the agents\' state');
});
