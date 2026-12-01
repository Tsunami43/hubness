import { tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { parse as parseYaml } from 'yaml';
import { parse as parseToml } from 'smol-toml';
import { mcpParam } from '../src/agents/acp.ts';
import { claudeFormat, jsonStore, tomlStore } from '../src/agents/mcp-config.ts';
import type { McpServerSpec } from '../src/agents/types.ts';
import { db, groups, projects } from '../src/db/index.ts';
import { yamlValue } from '../src/extensions.ts';
import { createMcpServer, setMcpBindings, turnMcp, updateMcpServer } from '../src/project-mcp.ts';
import { skillMarkdown } from '../src/skills.ts';
import { dropStored, pairValues } from '../../web/src/lib/mcpValues.ts';

/**
 * Frontmatter values and what they are written as. The same table is in items.rs
 * (`yaml_value_vectors`): the two servers write the same files.
 */
const YAML_VECTORS: [value: string, written: string][] = [
  ['tester', 'tester'],
  ['Ship it', 'Ship it'],
  ['code-reviewer_2', 'code-reviewer_2'],
  ['docs/api v1.2', 'docs/api v1.2'],
  ['Writes tests: unit first', '"Writes tests: unit first"'],
  ['- reviews code', '"- reviews code"'],
  ['-', '"-"'],
  ['-foo', '"-foo"'],
  ['_private', '"_private"'],
  ['null', '"null"'],
  ['Null', '"Null"'],
  ['true', '"true"'],
  ['FALSE', '"FALSE"'],
  ['yes', '"yes"'],
  ['No', '"No"'],
  ['on', '"on"'],
  ['off', '"off"'],
  ['y', '"y"'],
  ['n', '"n"'],
  ['123', '"123"'],
  ['1.5', '"1.5"'],
  ['1e3', '"1e3"'],
  ['0x1F', '"0x1F"'],
  ['2024-01-01', '"2024-01-01"'],
  ['nan', '"nan"'],
  ['trailing ', '"trailing "'],
  ['two\nlines', '"two\\nlines"'],
  ['--- x', '"--- x"'],
  ['say "hi" # now', '"say \\"hi\\" # now"'],
  ['', '""'],
];

test('frontmatter values: written so that YAML reads back the same string', () => {
  for (const [value, written] of YAML_VECTORS) {
    assert.equal(yamlValue(value), written, JSON.stringify(value));
    for (const version of ['1.2', '1.1'] as const) {
      const read = parseYaml(`name: ${yamlValue(value)}\ndescription: ok\n`, { version });
      assert.deepEqual(read, { name: value, description: 'ok' }, `${JSON.stringify(value)} in YAML ${version}`);
    }
  }
  // a skill's name goes through the same rule
  assert.equal(skillMarkdown('123', 'd', 'Body'), '---\nname: "123"\ndescription: "d"\n---\n\nBody\n');
  assert.equal(skillMarkdown('pdf', 'd', 'Body'), '---\nname: pdf\ndescription: "d"\n---\n\nBody\n');
});

test('ACP mcpServers: stdio always, http / sse only when the agent takes them', () => {
  const servers: McpServerSpec[] = [
    { name: 'hub', command: 'node', args: ['mcp.js'], env: { HUB_URL: 'http://x' } },
    { name: 'docs', transport: 'http', command: '', args: [], env: {}, url: 'https://docs.example/mcp', headers: { Authorization: 'Bearer t0k' } },
    { name: 'feed', transport: 'sse', command: '', args: [], env: {}, url: 'https://feed.example/sse', headers: {} },
  ];
  const hub = { name: 'hub', command: 'node', args: ['mcp.js'], env: [{ name: 'HUB_URL', value: 'http://x' }] };
  const docs = { type: 'http', name: 'docs', url: 'https://docs.example/mcp', headers: [{ name: 'Authorization', value: 'Bearer t0k' }] };
  const feed = { type: 'sse', name: 'feed', url: 'https://feed.example/sse', headers: [] };
  assert.deepEqual(mcpParam(servers), [hub]);
  assert.deepEqual(mcpParam(servers, { http: true }), [hub, docs]);
  assert.deepEqual(mcpParam(servers, { http: true, sse: true }), [hub, docs, feed]);
});

test('MCP servers of a turn: a group session gets its own and its repositories’, each once; a value the key no longer opens fails only its server', () => {
  const a = projects.create('mcp-unit-a', '/repos/mcp-unit-a');
  const b = projects.create('mcp-unit-b', '/repos/mcp-unit-b');
  const g = groups.create({ name: 'MCP unit group', projectIds: [a.id, b.id] });
  const grafana = createMcpServer({ name: 'unit-grafana', command: 'mcp-grafana', env: { TOKEN: 'glsa_unit' }, description: 'Grafana' });
  const docs = createMcpServer({ name: 'unit-docs', transport: 'http', url: 'https://docs.example/mcp', headers: { Authorization: 'Bearer unit' } });
  const pg = createMcpServer({ name: 'unit-pg', command: 'mcp-pg', env: { PGPASSWORD: 'pw' } });
  setMcpBindings({ group: g.id }, [{ serverId: grafana.id, note: 'the group note' }]);
  setMcpBindings({ project: a.id }, [{ serverId: grafana.id, note: 'the project note' }, { serverId: docs.id }]);
  setMcpBindings({ project: b.id }, [{ serverId: pg.id }]);

  // a project session: only what is attached to the project itself
  assert.deepEqual(turnMcp([{ project: b.id }]).servers.map((s) => s.name), ['unit-pg']);
  // a group session: the group first (its note wins), then its repositories
  const turn = turnMcp([{ group: g.id }, { project: a.id }, { project: b.id }]);
  // (the value maps have no prototype: compared as JSON)
  assert.deepEqual(JSON.parse(JSON.stringify(turn.servers)), [
    { name: 'unit-grafana', transport: 'stdio', command: 'mcp-grafana', args: [], env: { TOKEN: 'glsa_unit' } },
    { name: 'unit-docs', transport: 'http', command: '', args: [], env: {}, url: 'https://docs.example/mcp', headers: { Authorization: 'Bearer unit' } },
    { name: 'unit-pg', transport: 'stdio', command: 'mcp-pg', args: [], env: { PGPASSWORD: 'pw' } },
  ]);
  assert.match(turn.context, /- `unit-grafana` — Grafana In this project: the group note\n- `unit-docs`\n- `unit-pg`$/);
  assert.deepEqual(turn.failed, []);

  // the secret key changed: the stored value names a key the hub no longer has
  const row = db.prepare('SELECT env FROM mcp_servers WHERE id = ?').get(pg.id) as { env: string };
  const stored = JSON.parse(row.env) as Record<string, string>;
  const [v, , ...rest] = stored.PGPASSWORD!.split(':');
  db.prepare('UPDATE mcp_servers SET env = ? WHERE id = ?').run(JSON.stringify({ PGPASSWORD: [v, 'deadbeef', ...rest].join(':') }), pg.id);
  const after = turnMcp([{ group: g.id }, { project: a.id }, { project: b.id }]);
  assert.deepEqual(after.failed, ['unit-pg']);
  assert.deepEqual(after.servers.map((s) => s.name), ['unit-grafana', 'unit-docs'], 'the others are still handed over');
  assert.ok(!after.context.includes('unit-pg'), 'the agent is not told about a server it does not get');

  // a deleted group or project takes its bindings along
  groups.delete(g.id);
  assert.deepEqual((db.prepare('SELECT COUNT(*) AS n FROM mcp_bindings WHERE server_id = ?').get(grafana.id) as { n: number }).n, 1, 'the project binding stays');
});

test('MCP servers kept by the hub: a NUL is refused, a variable named __proto__ is a variable', () => {
  const bad = (b: Parameters<typeof createMcpServer>[0]) => assert.throws(() => createMcpServer({ name: 'unit-nul', command: 'run', ...b }), { status: 400 });
  bad({ command: 'ru\0n' });
  bad({ args: ['--a', 'b\0c'] });
  bad({ description: 'what\0it is' });
  const p = projects.create('mcp-unit-nul', '/repos/mcp-unit-nul');
  const s = createMcpServer({ name: 'unit-proto', command: 'run', env: JSON.parse('{"__proto__":"p","A":"1"}') });
  assert.deepEqual(s.env, ['A', '__proto__']);
  assert.throws(() => setMcpBindings({ project: p.id }, [{ serverId: s.id, note: 'a\0b' }]), { status: 400 });
  setMcpBindings({ project: p.id }, [{ serverId: s.id }]);
  assert.deepEqual(Object.entries(turnMcp([{ project: p.id }]).servers[0]!.env).sort(), [['A', '1'], ['__proto__', 'p']]);
  assert.deepEqual(updateMcpServer(s.id, { env: JSON.parse('{"__proto__":null}') }).env, ['A']);
});

test('agents’ MCP configs: a server named __proto__ or constructor is a server like any other', () => {
  const dir = join(tmp, 'mcp-proto');
  mkdirSync(dir, { recursive: true });
  const def = (name: string) => ({ name, transport: 'stdio' as const, command: 'run', args: [], env: {}, url: null, headers: {}, enabled: true });

  const file = join(dir, 'claude.json');
  writeFileSync(file, '{"mcpServers":{"keep":{"command":"x"}},"other":1}\n');
  const json = jsonStore({ ...claudeFormat, userFile: () => file, projectFiles: () => [] });
  assert.equal(json.remove(file, 'constructor'), false, 'not there: nothing removed');
  assert.equal(json.remove(file, '__proto__'), false);
  assert.equal(readFileSync(file, 'utf8'), '{"mcpServers":{"keep":{"command":"x"}},"other":1}\n', 'and the file is not rewritten');
  json.put(file, def('__proto__'));
  json.put(file, def('constructor'));
  assert.deepEqual(json.read(file).map((d) => d.name).sort(), ['__proto__', 'constructor', 'keep']);
  assert.equal(json.remove(file, '__proto__'), true);
  assert.deepEqual(json.read(file).map((d) => d.name).sort(), ['constructor', 'keep']);
  assert.equal(JSON.parse(readFileSync(file, 'utf8')).other, 1);

  const tfile = join(dir, 'config.toml');
  writeFileSync(tfile, 'model = "x"\n');
  const toml = tomlStore({ headersKey: 'headers', transports: ['stdio', 'http', 'sse'], userFile: () => tfile, projectFiles: () => [] });
  assert.equal(toml.remove(tfile, 'constructor'), false);
  toml.put(tfile, def('__proto__'));
  assert.deepEqual(toml.read(tfile).map((d) => d.name), ['__proto__']);
  assert.equal((parseToml(readFileSync(tfile, 'utf8')) as any).model, 'x');
  assert.equal(toml.remove(tfile, '__proto__'), true);
  assert.deepEqual(toml.read(tfile), []);
  assert.ok(existsSync(tfile));
});

test('the form of a server kept by the hub: after a change of transport the stored values of the other kind are removed', () => {
  assert.deepEqual(dropStored(['GRAFANA_URL', 'TOKEN']), { GRAFANA_URL: null, TOKEN: null });
  assert.deepEqual(dropStored([]), {});
  // what the server does with it: the headers are set, the variables are gone
  const s = createMcpServer({ name: 'unit-switch', command: 'run', env: { TOKEN: 't', URL: 'u' } });
  const headers = pairValues([{ name: 'Authorization', value: 'Bearer x', stored: false, remove: false }]);
  const changed = updateMcpServer(s.id, { transport: 'http', url: 'https://x.example/mcp', headers, env: dropStored(s.env) });
  assert.deepEqual([changed.transport, changed.env, changed.headers], ['http', [], ['Authorization']]);
});
