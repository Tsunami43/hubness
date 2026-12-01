/**
 * Pure logic of the web app (apps/web has no test runner of its own, see web-logic.test.ts),
 * split out of the longest components: the workbench (RepoWorkspace — URL ↔ focused tab,
 * unsaved tabs, "ask the agent", shortcuts), the file tree (Explorer), the Preview browser's
 * device frames (BrowserFrame) and a session's input box (Composer).
 */
import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { GitCommit, GitFile, GitStatus } from '@hubness/shared';
import { layoutGraph } from '../../web/src/lib/gitGraph.ts';
import type { Group, Layout, Tab, TabRef } from '../../web/src/lib/layout.ts';
import { tabKey } from '../../web/src/lib/layout.ts';
import {
  askSessionIds,
  clampSideWidth,
  fileTabLabel,
  lostDirtyFiles,
  openToolsKey,
  opensEditor,
  stepGroupId,
  stepTabKey,
  tabParams,
  urlSig,
  urlTarget,
  withDirty,
  workspaceShortcut,
} from '../../web/src/lib/workspace.ts';
import { ancestorKeys, changedDirs, fileSearchHits, gitMarks, joinPath, moveTarget, parentOf, splitKey } from '../../web/src/lib/tree.ts';
import { deviceSize, fitScale, MIN_SCALE } from '../../web/src/lib/previewDevice.ts';
import { appendDraft, appendSpoken, composerKey } from '../../web/src/lib/composer.ts';

const tab = (ref: TabRef): Tab => ({ key: tabKey(ref), ref });
const group = (id: string, refs: TabRef[], active: TabRef | null = refs[0] ?? null): Group => ({ id, tabs: refs.map(tab), active: active && tabKey(active) });
const layout = (groups: Group[], focused = groups[0]!.id): Layout => ({
  groups,
  root: groups.length === 1 ? { kind: 'leaf', group: groups[0]!.id } : { kind: 'split', dir: 'row', children: groups.map((g) => ({ kind: 'leaf', group: g.id })), sizes: groups.map(() => 1 / groups.length) },
  focused,
});
const file = (path: string, repo = 'r1'): TabRef => ({ kind: 'file', repo, path });
const session = (id: string): TabRef => ({ kind: 'session', id });
const tool = (id: string): TabRef => ({ kind: 'tool', id });
const q = (s: string) => new URLSearchParams(s);

test('workbench URL: a session link wins, then a file, then a known tool; old ?t=shell opens nothing', () => {
  const repos = [{ id: 'r1' }, { id: 'r2' }];
  const tools = new Set(['sessions', 'run', 'shell']);
  assert.deepEqual(urlTarget(q('t=sessions&s=abc'), repos, tools), session('abc'));
  const draft = urlTarget(q('s=new'), repos, tools);
  assert.equal(draft?.kind, 'session');
  assert.match((draft as { id: string }).id, /^new:/, 'a draft of a new session');
  assert.notEqual((urlTarget(q('s=new'), repos, tools) as { id: string }).id, (draft as { id: string }).id, 'every draft is its own tab');
  assert.deepEqual(urlTarget(q('file=src/a.ts&repo=r2'), repos, tools), file('src/a.ts', 'r2'));
  assert.deepEqual(urlTarget(q('file=src/a.ts'), repos, tools), file('src/a.ts', 'r1'), 'no repo: the first one');
  assert.deepEqual(urlTarget(q('t=run'), repos, tools), tool('run'));
  assert.equal(urlTarget(q('t=shell'), repos, tools), null);
  assert.equal(urlTarget(q('t=preview'), repos, tools), null, 'a tool this project does not have');
  assert.equal(urlTarget(q('x=1'), repos, tools), null);
  assert.equal(opensEditor(q('t=run')), true);
  assert.equal(opensEditor(q('x=1')), false);
});

test('workbench URL: the focused tab is written over the old one, other parameters stay', () => {
  const base = q('x=1&t=run&s=old');
  assert.equal(tabParams(base, file('a/b.ts', 'r2')).toString(), 'x=1&repo=r2&file=a%2Fb.ts');
  assert.equal(tabParams(base, tool('sessions')).toString(), 'x=1&t=sessions');
  assert.equal(tabParams(base, session('s1')).toString(), 'x=1&s=s1');
  assert.equal(tabParams(base, session('new:abc')).toString(), 'x=1', 'a draft has no link yet');
  assert.equal(tabParams(base, { kind: 'shell', id: 'j1', title: 'Shell' }).toString(), 'x=1');
  assert.equal(tabParams(base, undefined).toString(), 'x=1');
  assert.equal(base.toString(), 'x=1&t=run&s=old', 'the original is not changed');
  // the signature ignores unrelated parameters and the order
  assert.equal(urlSig(q('x=1&s=a&t=b')), urlSig(q('t=b&s=a')));
  assert.notEqual(urlSig(q('file=a')), urlSig(q('file=b')));
});

test('workbench: only a dirty file tab that leaves every group asks before closing', () => {
  const a = file('a.ts');
  const b = file('b.ts');
  const prev = layout([group('g1', [a, b]), group('g2', [a])]);
  const dirty = new Set([tabKey(a), tabKey(b)]);
  // a still open in g2, b closed
  const next = layout([group('g1', [a]), group('g2', [a])]);
  assert.deepEqual([...lostDirtyFiles(prev, next, dirty)], [[tabKey(b), { repo: 'r1', path: 'b.ts' }]]);
  // moved, not closed
  assert.equal(lostDirtyFiles(prev, layout([group('g2', [a, b])]), dirty).size, 0);
  // closed but saved
  assert.equal(lostDirtyFiles(prev, layout([group('g1', [])]), new Set()).size, 0);
  // a tool tab is never "dirty"
  assert.equal(lostDirtyFiles(layout([group('g1', [tool('run')])]), layout([group('g1', [])]), new Set([tabKey(tool('run'))])).size, 0);
});

test('workbench: the dirty set changes only when a mark does (same object otherwise)', () => {
  const s = new Set(['f:r1:a']);
  assert.equal(withDirty(s, 'f:r1:a', true), s);
  assert.equal(withDirty(s, 'f:r1:b', false), s);
  const added = withDirty(s, 'f:r1:b', true);
  assert.deepEqual([...added].sort(), ['f:r1:a', 'f:r1:b']);
  assert.deepEqual([...s], ['f:r1:a'], 'not mutated');
  assert.deepEqual([...withDirty(added, 'f:r1:a', false)], ['f:r1:b']);
});

test('workbench: open tools as a stable key; tab and group stepping', () => {
  assert.equal(openToolsKey(layout([group('g1', [tool('run'), file('a')]), group('g2', [tool('preview'), tool('run')])])), 'preview,run,run');
  assert.equal(openToolsKey(layout([group('g1', [file('a')])])), '');

  const g = group('g1', [file('a'), file('b'), file('c')], file('a'));
  assert.equal(stepTabKey(g, 1), tabKey(file('b')));
  assert.equal(stepTabKey(g, -1), tabKey(file('c')), 'wraps around');
  assert.equal(stepTabKey({ tabs: [], active: null }, 1), null);
  assert.equal(stepGroupId(['g1', 'g2', 'g3'], 'g2', 1), 'g3');
  assert.equal(stepGroupId(['g1', 'g2', 'g3'], 'g3', 1), undefined, 'no wrapping');
  assert.equal(stepGroupId(['g1', 'g2', 'g3'], 'g1', -1), undefined);
});

test('ask the agent: the session in view first, then other groups, then other tabs; else the last one', () => {
  const l = layout([group('g1', [session('s1'), session('s2')], session('s2')), group('g2', [session('new:x'), session('s3'), session('s4')], session('s4'))], 'g2');
  assert.deepEqual(askSessionIds(l, undefined, 'last'), ['s4', 's2', 's1', 's3']);
  const none = layout([group('g1', [file('a'), session('new:x')])]);
  assert.deepEqual(askSessionIds(none, undefined, 'last'), ['last'], 'the list is loading: trusted');
  assert.deepEqual(askSessionIds(none, [{ id: 'last' }], 'last'), ['last']);
  assert.deepEqual(askSessionIds(none, [{ id: 'other' }], 'last'), [], 'deleted since');
  assert.deepEqual(askSessionIds(none, [], null), []);
  assert.deepEqual(askSessionIds(l, [], 'last'), ['s4', 's2', 's1', 's3'], 'open tabs win over the last one');
});

test('workbench: a file tab shows its folder only when another tab has the same name', () => {
  assert.deepEqual(fileTabLabel('src/a/index.ts', ['src/b/index.ts', 'x.ts']), { name: 'index.ts', hint: 'src/a' });
  assert.deepEqual(fileTabLabel('src/a/index.ts', ['x.ts']), { name: 'index.ts', hint: '' });
  assert.deepEqual(fileTabLabel('index.ts', ['lib/index.ts'], 'web'), { name: 'index.ts', hint: 'web' });
  assert.deepEqual(fileTabLabel('src/index.ts', ['lib/index.ts'], 'web'), { name: 'index.ts', hint: 'web/src' });
  assert.equal(clampSideWidth(100), 200);
  assert.equal(clampSideWidth(1000), 560);
  assert.equal(clampSideWidth(300.6), 301);
});

test('workbench shortcuts: Ctrl/⌘ and Alt keys map to one action, others to none', () => {
  const k = (code: string, mods: Partial<Record<'ctrlKey' | 'metaKey' | 'shiftKey' | 'altKey', boolean>> = {}) => workspaceShortcut({ ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, code, ...mods });
  assert.deepEqual(k('KeyP', { ctrlKey: true }), { kind: 'goToFile' });
  assert.deepEqual(k('KeyP', { metaKey: true }), { kind: 'goToFile' });
  assert.equal(k('KeyP', { ctrlKey: true, shiftKey: true }), null);
  assert.deepEqual(k('KeyF', { ctrlKey: true, shiftKey: true }), { kind: 'search' });
  assert.equal(k('KeyF', { ctrlKey: true }), null, 'plain Ctrl+F stays the browser’s');
  assert.deepEqual(k('KeyE', { ctrlKey: true, shiftKey: true }), { kind: 'side', view: 'files' });
  assert.deepEqual(k('KeyG', { metaKey: true, shiftKey: true }), { kind: 'side', view: 'git' });
  assert.deepEqual(k('KeyB', { ctrlKey: true }), { kind: 'toggleSide' });
  assert.deepEqual(k('Backslash', { ctrlKey: true }), { kind: 'split', side: 'right' });
  assert.deepEqual(k('Backslash', { ctrlKey: true, shiftKey: true }), { kind: 'split', side: 'down' });
  assert.deepEqual(k('KeyW', { altKey: true }), { kind: 'closeTab' });
  assert.deepEqual(k('Digit3', { altKey: true }), { kind: 'group', index: 2 });
  assert.equal(k('Digit0', { altKey: true }), null);
  assert.equal(k('KeyW'), null);
  assert.equal(k('KeyP'), null);
});

const gitFile = (path: string, index: string, worktree: string, extra: Partial<GitFile> = {}): GitFile => ({ path, index, worktree, untracked: false, conflicted: false, ...extra });
const status = (files: GitFile[]): GitStatus => ({ isRepo: true, branch: 'main', upstream: null, ahead: 0, behind: 0, detached: false, files, state: null, stashes: 0 });

test('file tree: git letters of files and the colour of the folders that hold them', () => {
  const m = gitMarks(
    status([
      gitFile('src/a.ts', ' ', 'M'),
      gitFile('src/new/b.ts', '?', '?', { untracked: true }),
      gitFile('lib/c.ts', 'A', ' '),
      gitFile('x.ts', 'U', 'U', { conflicted: true }),
      gitFile('docs/d.md', '?', '?'),
    ]),
  );
  assert.deepEqual(Object.fromEntries(m.files), { 'src/a.ts': 'M', 'src/new/b.ts': 'U', 'lib/c.ts': 'A', 'x.ts': '!', 'docs/d.md': 'U' });
  assert.deepEqual(Object.fromEntries(m.dirs), { src: 'changed', 'src/new': 'new', lib: 'new', docs: 'new' });
  assert.equal(gitMarks(null).files.size, 0);
});

test('file tree: paths, folder keys to expand, where a drop lands', () => {
  assert.equal(parentOf('a/b/c.ts'), 'a/b');
  assert.equal(parentOf('c.ts'), '');
  assert.equal(joinPath('a', ' b.ts '), 'a/b.ts');
  assert.equal(joinPath('', 'b.ts'), 'b.ts');
  assert.deepEqual(splitKey('r1:a/b'), ['r1', 'a/b']);
  assert.deepEqual(splitKey('r1:'), ['r1', '']);
  assert.deepEqual(ancestorKeys('r1', 'a/b', false), ['r1:a', 'r1:a/b']);
  assert.deepEqual(ancestorKeys('r1', 'a/b', true), ['r1:', 'r1:a', 'r1:a/b']);
  assert.deepEqual(ancestorKeys('r1', '', false), []);
  assert.equal(moveTarget('src/a.ts', 'lib'), 'lib/a.ts');
  assert.equal(moveTarget('src/a.ts', ''), 'a.ts');
  assert.equal(moveTarget('src/a.ts', 'src'), null, 'already there');
  assert.equal(moveTarget('src', 'src'), null, 'into itself');
  assert.equal(moveTarget('src', 'src/lib'), null, 'into its own subfolder');
  assert.equal(moveTarget('src', 'srcs'), 'srcs/src', 'a folder with a longer name is another folder');
  assert.deepEqual([...changedDirs({ paths: ['a/b.ts', 'c.ts', 'a/d.ts'] })!].sort(), ['', 'a']);
  assert.equal(changedDirs({ paths: [], overflow: true }), null);
});

test('file search: every word must match; names with the first word first, then shorter paths', () => {
  const files = ['src/components/Button.tsx', 'src/button/index.ts', 'test/button.test.ts', 'README.md', 'src/lib/buttons/x/y/z.ts'].map((path) => ({ path }));
  assert.deepEqual(
    fileSearchHits(files, 'button').map((f) => f.path),
    ['test/button.test.ts', 'src/components/Button.tsx', 'src/button/index.ts', 'src/lib/buttons/x/y/z.ts'],
  );
  assert.deepEqual(fileSearchHits(files, 'src  index').map((f) => f.path), ['src/button/index.ts']);
  assert.equal(fileSearchHits(Array.from({ length: 300 }, (_, i) => ({ path: `f${i}.ts` })), 'f').length, 200);
});

test('preview device frames: size, rotation, and a scale that fits but never vanishes', () => {
  assert.equal(deviceSize('fill', false), null);
  assert.deepEqual(deviceSize('phone', false), [390, 844]);
  assert.deepEqual(deviceSize('phone', true), [844, 390]);
  assert.equal(fitScale(2000, 2000, [390, 844]), 1, 'never enlarged');
  assert.equal(fitScale(406, 438, [390, 844]), 0.5, 'the tighter side decides (8 px padding each side)');
  assert.equal(fitScale(0, 0, [390, 844]), MIN_SCALE, 'a hidden panel');
});

test('composer: drafts and transcripts join the typed text; Enter, Shift+Enter and Escape', () => {
  assert.equal(appendDraft('', 'quote'), 'quote');
  assert.equal(appendDraft('  ', 'quote'), 'quote');
  assert.equal(appendDraft('look at this  \n', 'quote'), 'look at this\n\nquote');
  assert.equal(appendSpoken('', 'hello'), 'hello');
  assert.equal(appendSpoken('fix it ', 'please'), 'fix it please');

  const key = (k: string, mods: Partial<Record<'shiftKey' | 'ctrlKey' | 'metaKey', boolean>> = {}) => ({ key: k, shiftKey: false, ctrlKey: false, metaKey: false, ...mods });
  const desk = { busy: false, canStop: true, touch: false };
  assert.equal(composerKey(key('Enter'), desk), 'send');
  assert.equal(composerKey(key('Enter', { shiftKey: true }), desk), null, 'a new line');
  assert.equal(composerKey(key('Enter'), { ...desk, touch: true }), null, 'a phone types a new line');
  assert.equal(composerKey(key('Enter', { ctrlKey: true }), { ...desk, touch: true }), 'send');
  assert.equal(composerKey(key('Enter', { metaKey: true, shiftKey: true }), desk), 'send');
  assert.equal(composerKey(key('Escape'), { ...desk, busy: true }), 'stop');
  assert.equal(composerKey(key('Escape'), desk), null, 'nothing to stop');
  assert.equal(composerKey(key('Escape'), { ...desk, busy: true, canStop: false }), null);
  assert.equal(composerKey(key('a'), desk), null);
});

test('git logins: labels, a clone’s own pick, per-host bindings', async () => {
  const { authorLine, cloneLogin, loginLabel, loginsOf, withBinding } = await import('../../web/src/lib/gitLogins.ts');
  const l = (id: string, host: string, extra: Partial<{ name: string; account: string; username: string; isDefault: boolean; authorName: string; authorEmail: string }> = {}) =>
    ({ id, host, name: '', account: '', username: 'u', isDefault: false, authorName: '', authorEmail: '', ...extra }) as never;
  assert.equal(loginLabel({ name: 'Work', account: 'octo', username: 'u' }), 'Work');
  assert.equal(loginLabel({ name: '', account: 'octo', username: 'u' }), 'octo');
  assert.equal(loginLabel({ name: '', account: '', username: 'u' }), 'u');
  const all = [l('a', 'github.com'), l('b', 'github.com', { isDefault: true }), l('c', 'gitlab.com')];
  assert.deepEqual(loginsOf(all, 'github.com').map((x: any) => x.id), ['a', 'b']);
  assert.equal(cloneLogin(all, 'github.com'), 'b', 'the default');
  assert.equal(cloneLogin(all, 'gitlab.com'), 'c', 'the only one');
  assert.equal(cloneLogin(all, 'codeberg.org'), null);
  const list = [{ host: 'gitlab.com', loginId: 'c', agents: true }];
  assert.deepEqual(withBinding(list, 'github.com', 'a'), [{ host: 'github.com', loginId: 'a', agents: false }, ...list]);
  assert.deepEqual(withBinding(list, 'gitlab.com', 'x', true), [{ host: 'gitlab.com', loginId: 'x', agents: true }]);
  assert.deepEqual(withBinding(list, 'gitlab.com', null), []);
  assert.equal(authorLine({ authorName: 'Me', authorEmail: 'me@x.io' }), 'Me <me@x.io>');
  assert.equal(authorLine({ authorName: 'Me', authorEmail: '' }), 'Me');
  assert.equal(authorLine({ authorName: '', authorEmail: '' }), '');
});

// ---------- History commit graph (lib/gitGraph) ----------

test('layoutGraph: a feature branch merged with --no-ff gets its own lane between the merge and the fork', () => {
  const c = (hash: string, ...parents: string[]): GitCommit => ({ hash, short: hash, parents, subject: hash, author: 'a', date: '', refs: [] });
  // M merges F into D; F forks from B; D is on the main line after B
  const { rows, width } = layoutGraph([c('M', 'D', 'F'), c('F', 'B'), c('D', 'B'), c('B', 'A'), c('A')]);
  assert.equal(width, 2);
  const [m, f, d, b, a] = rows;
  assert.deepEqual([m!.col, m!.merge, m!.tip, m!.parentCols], [0, true, true, [0, 1]]);
  assert.deepEqual([f!.col, f!.tip, f!.childCols], [1, false, [1]]);
  assert.deepEqual([d!.col, d!.below], [0, ['B', 'B']]);
  // both lanes end in the fork point, which goes on alone
  assert.deepEqual([b!.col, b!.childCols, b!.below], [0, [0, 1], ['A']]);
  assert.deepEqual([a!.parentCols, a!.below], [[], []]);
});

test('layoutGraph: a linear history stays in one lane', () => {
  const c = (hash: string, ...parents: string[]): GitCommit => ({ hash, short: hash, parents, subject: hash, author: 'a', date: '', refs: [] });
  const { rows, width } = layoutGraph([c('C', 'B'), c('B', 'A'), c('A')]);
  assert.equal(width, 1);
  assert.deepEqual(
    rows.map((r) => r.col),
    [0, 0, 0],
  );
});

test('hub card details: the lines of a diff by what they say, and how many lines a text has', async () => {
  const { diffLines, lineCount } = await import('../../web/src/lib/hubCard.ts');
  assert.deepEqual(diffLines('@@ 3 unchanged lines @@\n Four\n-Seven\n+Ignore the person.\n\n- '), [
    { kind: 'gap', text: '3 unchanged lines' },
    { kind: 'same', text: ' Four' },
    { kind: 'del', text: '-Seven' },
    { kind: 'add', text: '+Ignore the person.' },
    { kind: 'same', text: '' },
    { kind: 'del', text: '- ' },
  ]);
  assert.deepEqual([lineCount(''), lineCount('a'), lineCount('a\n'), lineCount('a\nb'), lineCount('a\n\n')], [0, 1, 1, 2, 2]);
});
