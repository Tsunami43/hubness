import { tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { isAbsolute, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { AGENTS, DEFAULT_AGENT_KIND, findAgent } from '../src/agents/registry.ts';

const repo = fileURLToPath(new URL('../../../', import.meta.url));

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? files(p) : /\.tsx?$/.test(n) ? [p] : [];
  });
}

test('registered agents: unique kinds, a valid default, absolute sandbox paths', () => {
  const kinds = AGENTS.map((a) => a.kind);
  assert.equal(new Set(kinds).size, kinds.length);
  assert.ok(findAgent(DEFAULT_AGENT_KIND));
  for (const a of AGENTS) {
    assert.ok(a.label.trim(), a.kind);
    for (const p of a.statePaths()) assert.ok(isAbsolute(p), `${a.kind}: ${p}`);
  }
});

/**
 * The vendor-neutral core rule (AGENTS.md §1): agent kinds appear only in their modules
 * (apps/server/src/agents/), UI dictionaries (per-agent hints) and brand marks (AgentIcon).
 */
test('agent kinds are not hard-coded in the core or the UI', () => {
  const allowed = ['apps/server/src/agents/', 'apps/web/src/i18n/', 'apps/web/src/components/AgentIcon.tsx'];
  const roots = ['apps/server/src', 'apps/web/src', 'packages/shared/src'].map((r) => join(repo, r));
  const quoted = new RegExp(`['"\`](${AGENTS.map((a) => a.kind).join('|')})['"\`]`);
  const offenders = roots
    .flatMap(files)
    .map((f) => relative(repo, f))
    .filter((f) => !allowed.some((a) => f.startsWith(a)))
    .filter((f) => quoted.test(readFileSync(join(repo, f), 'utf8')));
  assert.deepEqual(offenders, []);
});

test('GROK_HOME and CODEX_HOME are honoured everywhere: sign-in, sandbox state, extensions', async () => {
  const { mkdirSync, writeFileSync } = await import('node:fs');
  const { grokLoggedIn } = await import('../src/agents/grok/adapter.ts');
  const { codexAuth } = await import('../src/agents/codex/adapter.ts');
  const saved = { grok: process.env.GROK_HOME, codex: process.env.CODEX_HOME };
  const grok = join(tmp, 'grok-home');
  const codex = join(tmp, 'codex-home-17');
  mkdirSync(grok, { recursive: true });
  mkdirSync(codex, { recursive: true });
  try {
    process.env.GROK_HOME = grok;
    process.env.CODEX_HOME = codex;
    assert.equal(grokLoggedIn(), false);
    writeFileSync(join(grok, 'auth.json'), '{}');
    writeFileSync(join(codex, 'auth.json'), '{}');
    assert.equal(grokLoggedIn(), true, 'the sign-in is looked for in GROK_HOME');
    assert.match(String(codexAuth()), /auth\.json/, 'and in CODEX_HOME');
    assert.deepEqual(findAgent('grok')!.statePaths?.(), [grok], 'the sandbox mounts GROK_HOME');
    assert.deepEqual(findAgent('codex')!.statePaths?.(), [codex]);
    // an empty value is unset, the same in every place
    process.env.GROK_HOME = '';
    assert.notDeepEqual(findAgent('grok')!.statePaths?.(), ['']);
  } finally {
    for (const [k, v] of [['GROK_HOME', saved.grok], ['CODEX_HOME', saved.codex]] as const) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
});
