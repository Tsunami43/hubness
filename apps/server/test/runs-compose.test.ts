import { tmp } from './setup.ts';
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { chmodSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

// A fake `docker` first on PATH: it logs its folder and arguments; `compose … up` then stays
// alive like the real client, `compose … stop` takes STOP_DELAY seconds.
const bin = join(tmp, 'fake-bin');
const log = join(tmp, 'docker.log');
mkdirSync(bin);
writeFileSync(
  join(bin, 'docker'),
  `#!/bin/sh
echo "$PWD|$*" >> ${log}
case "$*" in
  *" up"*) exec sleep 30 ;;
  *" stop"*) sleep "\${STOP_DELAY:-0}"; echo "stopped" >> ${log} ;;
esac
`,
);
chmodSync(join(bin, 'docker'), 0o755);
process.env.PATH = `${bin}:${process.env.PATH}`;

const { projects } = await import('../src/db/index.ts');
const { setRuntime } = await import('../src/environments.ts');
const { composeStopsDone, createRun, startRun, stopRun, stopProjectProcesses } = await import('../src/runs.ts');
const { killAllJobs } = await import('../src/terminal.ts');

after(() => killAllJobs());

const lines = () => (existsSync(log) ? readFileSync(log, 'utf8').split('\n').filter(Boolean) : []);
async function until(what: string, pred: () => boolean) {
  for (let i = 0; i < 300 && !pred(); i++) await new Promise((r) => setTimeout(r, 20));
  assert.ok(pred(), `${what}: ${JSON.stringify(lines())}`);
}

function project(name: string) {
  const dir = join(tmp, name);
  mkdirSync(join(dir, 'infra'), { recursive: true });
  const p = projects.create(name, dir);
  // on the server itself: the sandbox has no Docker socket (and the fake docker lives outside it)
  setRuntime(p, { sandbox: false });
  return projects.get(p.id)!;
}

test('Stop of a compose run stops the containers once, where the `up` ran; Start waits for it', async () => {
  const p = project('shop');
  const run = createRun(p, { name: 'stack', command: 'cd infra && docker compose -p shop up' });
  await startRun(p, run.id, {});
  const infra = join(p.path, 'infra');
  await until('the compose client runs', () => lines().includes(`${infra}|compose -p shop up`));

  process.env.STOP_DELAY = '0.4';
  stopRun(p, run.id);
  // pressed twice: still one stop
  stopRun(p, run.id);
  stopProjectProcesses(p.id);
  // started again at once: the new `up` comes after the old containers are down
  await startRun(p, run.id, {});
  delete process.env.STOP_DELAY;
  await until('the second up', () => lines().filter((l) => l.endsWith('compose -p shop up')).length === 2);
  assert.deepEqual(lines(), [`${infra}|compose -p shop up`, `${infra}|compose -p shop stop`, 'stopped', `${infra}|compose -p shop up`]);
  stopRun(p, run.id);
  await composeStopsDone(p.id);
});

test('Stop of a compose run whose folder is gone does not take the hub down', async () => {
  rmSync(log, { force: true });
  const p = project('gone');
  const run = createRun(p, { name: 'stack', command: 'docker compose up' });
  await startRun(p, run.id, {});
  await until('the compose client runs', () => lines().includes(`${p.path}|compose up`));
  rmSync(p.path, { recursive: true, force: true });
  // an unhandled 'error' of the stop's spawn would end this process (and the test with it)
  stopRun(p, run.id);
  await composeStopsDone(p.id);
  await new Promise((r) => setTimeout(r, 100));
  assert.ok(!lines().some((l) => l.endsWith(' stop')), 'nowhere to run the stop');
});

test('a sandboxed run gets no compose stop: it would run outside the sandbox', async () => {
  const { execCommand, sandboxAvailable } = await import('../src/environments.ts');
  const p = project('boxed');
  assert.equal(execCommand({ kind: 'project', project: p }, 'docker compose up', {}).sandboxed, undefined, 'on the server itself');
  if (!sandboxAvailable()) return;
  setRuntime(p, { sandbox: true });
  const boxed = projects.get(p.id)!;
  assert.equal(execCommand({ kind: 'project', project: boxed }, 'docker compose up', {}).sandboxed, true);
  assert.equal(execCommand({ kind: 'project', project: boxed }, 'docker compose up', {}, { noSandbox: true }).sandboxed, undefined, 'a Docker command leaves the sandbox');
});
