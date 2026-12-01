/**
 * Pure logic of the web app (apps/web has no test runner of its own, see web-logic.test.ts):
 * forms over data the server changes under them (lib/formSync, lib/hubChanges), git hosts as
 * typed (lib/gitHost), the Harness extensions matrix (lib/extRows), values of MCP variables
 * (lib/mcpValues) and the History graph's edge cases (lib/gitGraph).
 */
import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { GitCommit, HarnessExtensions } from '@hubness/shared';
import { changedFields, freshRead, outsideChange, rebase } from '../../web/src/lib/formSync.ts';
import { emitHubChanged, isHubChange, onHubChanged } from '../../web/src/lib/hubChanges.ts';
import { hostingOf, hostOf, tokenPages } from '../../web/src/lib/gitHost.ts';
import { rowsOf } from '../../web/src/lib/extRows.ts';
import { filledValues, nameTaken, pairValues } from '../../web/src/lib/mcpValues.ts';
import { drawnColumns, drawnLane, GRAPH_MAX, layoutGraph, type GraphRow } from '../../web/src/lib/gitGraph.ts';

// ---------- forms over server data (lib/formSync) ----------

test('rebase: untouched fields follow the server, typed ones stay; a field changed on both sides is a conflict', () => {
  const base = { name: 'api', description: 'old', instructions: '' };
  // the agent changed the instructions while the person was typing a description
  const r = rebase(base, { ...base, description: 'mine' }, { ...base, instructions: 'by the agent' });
  assert.deepEqual(r.form, { name: 'api', description: 'mine', instructions: 'by the agent' });
  assert.deepEqual(r.conflicts, []);
  // both changed the description
  const c = rebase(base, { ...base, description: 'mine' }, { ...base, description: 'theirs' });
  assert.equal(c.form.description, 'mine', 'typing is never lost');
  assert.deepEqual(c.conflicts, ['description']);
  // the server now holds what was typed (the person's own save read back): no conflict
  assert.deepEqual(rebase(base, { ...base, description: 'mine' }, { ...base, description: 'mine' }).conflicts, []);
  // a clean form simply takes the new version; lists compare by value
  const g = { members: ['a', 'b'] };
  assert.deepEqual(rebase(g, { members: ['a', 'b'] }, { members: ['a', 'b', 'c'] }), { form: { members: ['a', 'b', 'c'] }, conflicts: [] });
});

test('changedFields: a save sends only what the person changed', () => {
  const base = { name: 'api', description: 'old', members: ['a'] };
  assert.deepEqual(changedFields(base, { ...base }), {});
  assert.deepEqual(changedFields(base, { ...base, description: 'new' }), { description: 'new' });
  assert.deepEqual(changedFields(base, { ...base, members: ['a'] }), {}, 'an equal list is not a change');
  assert.deepEqual(changedFields(base, { ...base, members: ['a', 'b'] }), { members: ['a', 'b'] });
});

test('outsideChange: a list saved as a whole is reloaded when clean, announced when it has unsaved edits', () => {
  const saved = JSON.stringify([{ serverId: 's1', note: '' }]);
  assert.equal(outsideChange(saved, false, [{ serverId: 's1', note: '' }]), 'same');
  assert.equal(outsideChange(saved, true, [{ serverId: 's1', note: '' }]), 'same', 'nothing changed on the server: the edits are just edits');
  assert.equal(outsideChange(saved, false, [{ serverId: 's1', note: '' }, { serverId: 's2', note: '' }]), 'apply');
  assert.equal(outsideChange(saved, true, [{ serverId: 's1', note: '' }, { serverId: 's2', note: '' }]), 'stale');
});

test('freshRead: an editor waits for the read made on opening, not the cached copy', () => {
  assert.equal(freshRead(null, undefined, undefined, false), null, 'closed');
  assert.equal(freshRead(null, '/a.md', '/a.md', true), null, 'the cache answers at once, the read is still on its way');
  assert.equal(freshRead(null, '/a.md', '/a.md', false), '/a.md');
  assert.equal(freshRead('/a.md', '/a.md', '/a.md', true), '/a.md', 'a later refetch does not take the text away');
  assert.equal(freshRead('/a.md', '/b.md', '/a.md', true), null, 'another file');
  assert.equal(freshRead('/a.md', undefined, '/a.md', false), null, 'closed: the next opening waits again');
});

test('hub changes: only an allowed hub approval counts; subscribers are told and can leave', () => {
  assert.equal(isHubChange({ kind: 'approval', status: 'allowed', hub: { action: 'mcp.bind' } }), true);
  assert.equal(isHubChange({ kind: 'approval', status: 'pending', hub: { action: 'mcp.bind' } }), false);
  assert.equal(isHubChange({ kind: 'approval', status: 'denied', hub: { action: 'mcp.bind' } }), false);
  assert.equal(isHubChange({ kind: 'approval', status: 'allowed' }), false, 'a tool permission of the agent is not a hub change');
  assert.equal(isHubChange({ kind: 'tool', status: 'allowed', hub: {} }), false);
  let n = 0;
  const off = onHubChanged(() => n++);
  emitHubChanged();
  emitHubChanged();
  off();
  emitHubChanged();
  assert.equal(n, 2);
});

// ---------- git hosts (lib/gitHost) ----------

test('hostOf: URLs, scp-like remotes, ports and IPv6', () => {
  assert.equal(hostOf('https://github.com/a/b.git'), 'github.com');
  assert.equal(hostOf('  GitLab.Example.com/group/repo '), 'gitlab.example.com');
  assert.equal(hostOf('https://user:pa:ss@host.example/x'), 'host.example');
  assert.equal(hostOf('https://host.example:8443/x'), 'host.example:8443', 'a port stays');
  assert.equal(hostOf('gitlab.example.com:8443'), 'gitlab.example.com:8443');
  assert.equal(hostOf('ssh://git@host.example:2222/x.git'), 'host.example:2222');
  assert.equal(hostOf('git@github.com:acme/x.git'), 'github.com');
  assert.equal(hostOf('git@github.com:1234/x.git'), 'github.com', 'scp-like: digits after the colon are a path, not a port');
  assert.equal(hostOf('git@github.com:1234'), 'github.com');
  assert.equal(hostOf('http://[::1]:3000/x'), '[::1]:3000');
  assert.equal(hostOf('https://[2001:db8::1]/x.git'), '[2001:db8::1]');
  assert.equal(hostOf('git@[::1]:group/x.git'), '[::1]');
  assert.equal(hostOf('file:///home/x/repo'), '');
  assert.equal(hostOf(''), '');
});

test('hostingOf and tokenPages: a known hosting has one token page, another domain the likely two, a non-domain none', () => {
  assert.equal(hostingOf('github.com'), 'github');
  assert.equal(hostingOf('github.acme.io'), 'github');
  assert.equal(hostingOf('gitlab.acme.io'), 'gitlab');
  assert.equal(hostingOf('git.acme.io'), null);
  assert.equal(hostingOf('codeberg.org'), 'gitea');
  assert.equal(hostingOf('bitbucket.org'), 'bitbucket');
  assert.deepEqual(tokenPages('github.com'), [{ label: null, url: 'https://github.com/settings/tokens/new?scopes=repo,workflow&description=hubness' }]);
  assert.deepEqual(tokenPages('git.acme.io').map((p) => p.label), ['GitLab', 'Gitea / Forgejo']);
  assert.match(tokenPages('git.acme.io:8443')[0]!.url, /^https:\/\/git\.acme\.io:8443\//);
  assert.deepEqual(tokenPages('localhost'), []);
  assert.deepEqual(tokenPages('[::1]:3000'), []);
  assert.deepEqual(tokenPages(''), []);
});

// ---------- Harness extensions matrix (lib/extRows) ----------

test('rowsOf: one row per item with a cell per agent; rules by scope, the rest by name', () => {
  const ext = (kind: string, x: Partial<HarnessExtensions>): HarnessExtensions => ({ kind, rules: [], agents: [], commands: [], plugins: [], skills: [], ...x }) as never;
  const words = { enabled: 'on', disabled: 'off' };
  const all = [
    ext('claude', {
      rules: [{ scope: 'project', label: 'CLAUDE.md', path: '/p/CLAUDE.md', exists: true, size: 10 }] as never,
      agents: [
        { name: 'reviewer', description: '', scope: 'user', path: '/c/agents/reviewer.md', model: 'opus' },
        { name: 'bundled', description: 'from a plugin', scope: 'plugin', path: '/c/plugins/x/agents/bundled.md', model: null },
      ] as never,
      commands: [{ name: 'ship', description: 'Ship it', scope: 'user', path: '/c/commands/ship.md' }] as never,
      plugins: [{ name: 'tools', scope: 'user', path: '/c/plugins/tools', version: '1.2', enabled: false }] as never,
    }),
    ext('opencode', {
      rules: [{ scope: 'user', label: 'AGENTS.md', path: '/o/AGENTS.md', exists: false, size: 0 }] as never,
      agents: [
        { name: 'reviewer', description: 'Reviews code', scope: 'project', path: '/p/.opencode/agent/reviewer.md', model: null },
        { name: 'inline', description: '', scope: 'user', path: '/o/opencode.json', model: null },
      ] as never,
    }),
  ];
  const rules = rowsOf('rules', all, words);
  assert.deepEqual(rules.map((r) => r.key), ['user:AGENTS.md', 'project:CLAUDE.md'], 'user files first');
  assert.equal(rules[0]!.cells.opencode![0]!.rules!.exists, false);

  const agents = rowsOf('subagents', all, words);
  assert.deepEqual(agents.map((r) => r.name), ['bundled', 'inline', 'reviewer']);
  const reviewer = agents[2]!;
  assert.equal(reviewer.description, 'Reviews code', 'the first description that is not empty');
  assert.deepEqual(Object.keys(reviewer.cells).sort(), ['claude', 'opencode']);
  assert.equal(reviewer.cells.claude![0]!.aside, 'opus');
  assert.equal(reviewer.cells.claude![0]!.writable, true);
  assert.equal(agents[0]!.cells.claude![0]!.writable, false, 'a plugin’s file is read-only');
  assert.deepEqual([agents[1]!.cells.opencode![0]!.viewable, agents[1]!.cells.opencode![0]!.writable], [false, false], 'an agent defined in a JSON config is never opened');

  assert.deepEqual(rowsOf('commands', all, words).map((r) => [r.key, r.name]), [['ship', '/ship']]);
  assert.equal(rowsOf('plugins', all, words)[0]!.cells.claude![0]!.aside, '1.2 · off');
  assert.deepEqual(rowsOf('plugins', [], words), []);
});

// ---------- MCP values (lib/mcpValues) ----------

test('pairValues: null removes a stored value, an empty stored row keeps it, a new row is sent', () => {
  const row = (name: string, value: string, stored: boolean, remove = false) => ({ name, value, stored, remove });
  assert.deepEqual(
    pairValues([row('KEEP', '', true), row('REPLACE', 'new', true), row('DROP', '', true, true), row(' NEW ', 'v', false), row('EMPTY_NEW', '', false), row('  ', 'ignored', false)]),
    { REPLACE: 'new', DROP: null, NEW: 'v', EMPTY_NEW: '' },
  );
  assert.deepEqual(pairValues([]), {});
});

test('filledValues and nameTaken', () => {
  assert.deepEqual(filledValues({ TOKEN: ' abc ', EMPTY: '', BLANK: '   ' }), { TOKEN: ' abc ' }, 'blank ones are left out, the rest go as typed');
  assert.equal(nameTaken(['GitHub', 'linear'], ' github '), true);
  assert.equal(nameTaken(['GitHub'], 'git'), false);
  assert.equal(nameTaken([''], ' '), false);
});

// ---------- History commit graph: edge cases (lib/gitGraph) ----------

const c = (hash: string, ...parents: string[]): GitCommit => ({ hash, short: hash, subject: hash, author: 'a', date: '', refs: [], parents }) as GitCommit;

/** What a drawing relies on: lanes run on from row to row, a node sits in a lane that waited for it, parents get their lanes. */
function checkGraph(commits: GitCommit[], rows: GraphRow[]) {
  assert.equal(rows.length, commits.length);
  rows.forEach((r, i) => {
    const prev = i ? rows[i - 1]!.below : [];
    for (let k = 0; k < Math.max(prev.length, r.above.length); k++) {
      if (r.tip && k === r.col) continue;
      assert.equal(r.above[k] ?? null, prev[k] ?? null, `row ${i}, lane ${k}: continues the row above`);
    }
    assert.equal(r.above[r.col], commits[i]!.hash, `row ${i}: the node is in its own lane`);
    assert.deepEqual(r.parentCols.map((k) => r.below[k]), commits[i]!.parents, `row ${i}: every parent has a lane below`);
    assert.equal(new Set(r.parentCols).size, r.parentCols.length, `row ${i}: parents in different lanes`);
    r.above.forEach((h, k) => {
      if (h && h !== commits[i]!.hash) assert.equal(r.below[k], h, `row ${i}, lane ${k}: a passing lane goes on`);
    });
  });
}

test('layoutGraph: an empty history and a single commit', () => {
  assert.deepEqual(layoutGraph([]), { rows: [], width: 1 });
  const { rows, width } = layoutGraph([c('A')]);
  assert.equal(width, 1);
  assert.deepEqual(rows[0], { col: 0, above: ['A'], below: [], parentCols: [], childCols: [], merge: false, tip: true });
});

test('layoutGraph: an octopus merge opens a lane per parent, all closing in the common ancestor', () => {
  const commits = [c('M', 'A1', 'B1', 'C1'), c('C1', 'R'), c('B1', 'R'), c('A1', 'R'), c('R')];
  const { rows, width } = layoutGraph(commits);
  checkGraph(commits, rows);
  assert.equal(width, 3);
  assert.deepEqual(rows[0]!.parentCols, [0, 1, 2]);
  assert.equal(rows[0]!.merge, true);
  assert.deepEqual(rows[4]!.childCols, [0, 1, 2], 'the three lanes meet in the root');
  assert.deepEqual(rows[4]!.below, []);
});

test('layoutGraph: two tips with a common parent', () => {
  const commits = [c('X', 'B'), c('Y', 'B'), c('B', 'A'), c('A')];
  const { rows, width } = layoutGraph(commits);
  checkGraph(commits, rows);
  assert.equal(width, 2);
  assert.deepEqual(rows.map((r) => [r.col, r.tip]), [[0, true], [1, true], [0, false], [0, false]]);
  assert.deepEqual(rows[2]!.childCols, [0, 1]);
  assert.deepEqual(rows[2]!.below, ['A'], 'one lane goes on');
});

test('layoutGraph: a page cut before the parents leaves their lanes open at the bottom', () => {
  const commits = [c('M', 'D', 'F'), c('F', 'B'), c('D', 'B')];
  const { rows } = layoutGraph(commits);
  checkGraph(commits, rows);
  assert.deepEqual(rows[2]!.below, ['B', 'B'], 'both wait for a commit of the next page');
  // the next page continues them: the same rows, then the lanes close
  const more = [...commits, c('B', 'A'), c('A')];
  const next = layoutGraph(more);
  checkGraph(more, next.rows);
  assert.deepEqual(next.rows.slice(0, 3), rows);
  assert.deepEqual(next.rows[3]!.childCols, [0, 1]);
});

test('layoutGraph: unrelated roots end their lanes without touching the others', () => {
  const commits = [c('X1', 'X0'), c('Y1', 'Y0'), c('X0'), c('Y0')];
  const { rows, width } = layoutGraph(commits);
  checkGraph(commits, rows);
  assert.equal(width, 2);
  assert.deepEqual(rows[2]!.below, [null, 'Y0'], 'the first lane is free, the second goes on in place');
  assert.equal(rows[3]!.col, 1);
  assert.deepEqual(rows[3]!.below, []);
});

test('graph drawing: lanes beyond the drawn ones share one column, so every commit keeps its node', () => {
  const tips = Array.from({ length: 10 }, (_, i) => c(`T${i}`, 'R'));
  const commits = [...tips, c('R')];
  const { rows, width } = layoutGraph(commits);
  checkGraph(commits, rows);
  assert.equal(width, 10);
  assert.deepEqual(rows.slice(0, 10).map((r) => drawnLane(r.col)), [0, 1, 2, 3, 4, 5, GRAPH_MAX, GRAPH_MAX, GRAPH_MAX, GRAPH_MAX]);
  assert.equal(drawnColumns(width), GRAPH_MAX + 1, 'the drawn lanes and the shared column');
  assert.equal(drawnColumns(GRAPH_MAX), GRAPH_MAX, 'no extra column when every lane is drawn');
  assert.equal(drawnColumns(1), 1);
  assert.equal(drawnColumns(0), 1);
});
