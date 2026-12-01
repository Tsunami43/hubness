import './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ADMIN_TOOL_NAMES, hubToolNames } from '../src/hub-tools-spec.ts';
import { ADMIN_TOOLS } from '../src/hub-tools-admin.ts';
import { hubTools } from '../src/hub-tools.ts';

test('hub tools: the names the agents pre-allow are the tools the hub lists', () => {
  assert.deepEqual(ADMIN_TOOLS.map((t) => t.name), ADMIN_TOOL_NAMES);
  assert.deepEqual(hubToolNames('hub'), hubTools().map((t) => `mcp__hub__${t.name}`));
  for (const t of hubTools()) {
    assert.match(t.name, /^hub_[a-z_]+$/);
    assert.ok(t.description.length > 30, t.name);
    assert.equal(t.inputSchema.type, 'object');
  }
});

test('hub cards: a cut line says how much of it is shown, and the whole text goes along', async () => {
  const { cutNote, needsDetail, textLine } = await import('../src/hub-text.ts');
  assert.equal(cutNote('  a\n\n  b \n c  '), 'a b c');
  assert.equal(cutNote(''), '(empty)');
  assert.equal(cutNote('абвгд', 3), 'абв… (3 of 5 characters)');
  assert.equal(cutNote('😀😀😀', 2), '😀😀… (2 of 3 characters)', 'characters, not UTF-16 units');
  assert.deepEqual([needsDetail('one line'), needsDetail('two\nlines'), needsDetail('x'.repeat(301)), needsDetail('ends with a newline\n')], [false, true, true, false]);
  const details: { label: string; text: string }[] = [];
  assert.equal(textLine('Note', 'short', details), 'Note: short');
  assert.equal(textLine('Note', 'x'.repeat(400), details), `Note: ${'x'.repeat(300)}… (300 of 400 characters), the whole text is below`);
  assert.equal(textLine('Note', 'a\nb', details), 'Note: a b');
  assert.deepEqual(details, [
    { label: 'Note', text: 'x'.repeat(400) },
    { label: 'Note', text: 'a\nb' },
  ]);
});

test('hub cards: an address is shown without its user, password and query', async () => {
  const { maskUrl } = await import('../src/hub-text.ts');
  assert.equal(maskUrl('https://user:pass@host.example:8443/a/b?token=1&x=2#frag'), 'https://host.example:8443/a/b?…');
  assert.equal(maskUrl('https://host.example/a'), 'https://host.example/a');
  assert.equal(maskUrl('https://a@b@host.example'), 'https://host.example');
  assert.equal(maskUrl('ssh://git@host.example/team/app.git'), 'ssh://host.example/team/app.git');
  assert.equal(maskUrl('https://host.example?k=v'), 'https://host.example?…');
  assert.equal(maskUrl('https://host.example/p/@x?k=v'), 'https://host.example/p/@x?…', 'an @ of the path is not a user');
  assert.equal(maskUrl('git@host.example:team/app.git'), 'git@host.example:team/app.git', 'not scheme://: as it is');
  assert.equal(maskUrl(''), '');
});

test('hub cards: the diff of a file about to be rewritten', async () => {
  const { lineDiff } = await import('../src/hub-text.ts');
  assert.equal(lineDiff('a\nb\n', 'a\nb\n'), '');
  assert.equal(lineDiff('', ''), '');
  assert.equal(lineDiff('', 'a\nb\n'), '+a\n+b');
  assert.equal(lineDiff('a\nb', ''), '-a\n-b');
  assert.equal(lineDiff('a\nb\nc\n', 'a\nB\nc\n'), ' a\n-b\n+B\n c');
  assert.equal(lineDiff('a\n', 'a'), '', 'the newline at the end is not a line');
  const many = Array.from({ length: 20 }, (_, i) => `l${i}`);
  const edited = [...many];
  edited[2] = 'two';
  edited.splice(15, 1);
  edited.push('end');
  assert.equal(
    lineDiff(many.join('\n'), edited.join('\n')),
    [' l0', ' l1', '-l2', '+two', ' l3', ' l4', ' l5', '@@ 6 unchanged lines @@', ' l12', ' l13', ' l14', '-l15', ' l16', ' l17', ' l18', ' l19', '+end'].join('\n'),
  );
  // lines moved: what goes is listed before what comes
  assert.equal(lineDiff('x\ny', 'y\nx'), '-x\n y\n+x');
  // a middle too large to compare line by line: removed, then added
  const big = Array.from({ length: 600 }, (_, i) => `a${i}`);
  const other = Array.from({ length: 600 }, (_, i) => `b${i}`);
  const d = lineDiff(['top', ...big, 'bottom'].join('\n'), ['top', ...other, 'bottom'].join('\n')).split('\n');
  assert.deepEqual([d.length, d[0], d[1], d[600], d[601], d[1200], d[1201]], [1202, ' top', '-a0', '-a599', '+b0', '+b599', ' bottom']);
});

test('hub cards: after a restart nothing waits anymore — a pending hub card of any session expires, other events stay', async () => {
  const { sessions, events } = await import('../src/db/index.ts');
  const { expireHubCards } = await import('../src/db/sessions.ts');
  const s = sessions.create({ projectId: null, title: 'idle', agent: { kind: 'claude-code' } });
  const ev = (uid: string, seq: number, body: object) => ({ kind: 'approval', requestId: uid, toolName: 't', input: {}, uid, seq, ts: new Date().toISOString(), ...body }) as never;
  events.put(s.id, ev('ap:hub:1', 1, { status: 'pending', hub: { action: 'ssh.bind', title: 'Attach', lines: [] } }));
  events.put(s.id, ev('ap:hub:2', 2, { status: 'allowed', hub: { action: 'ssh.bind', title: 'Attach', lines: ['"status":"pending"'] } }));
  events.put(s.id, ev('ap:own', 3, { status: 'pending' }));
  expireHubCards();
  assert.deepEqual(events.list(s.id).map((e) => (e as { status?: string }).status), ['expired', 'allowed', 'pending']);
  sessions.delete(s.id);
});
