import type { Group, Layout, TabRef } from './layout.ts';

/**
 * Pure decisions of the project / group workbench (RepoWorkspace): URL ↔ focused tab, the
 * tabs a layout change would drop with unsaved edits, where "ask the agent" can go, the
 * desktop shortcuts. No React, no `t()` — tested in apps/server/test/web-logic*.test.ts.
 */

export type SideView = 'files' | 'search' | 'git';
export type MobileView = SideView | 'editor';

/** The URL parameters that name the focused tab. */
const TAB_PARAMS = ['t', 'repo', 'file', 's'] as const;

/** URL ↔ the focused tab: ?file=&repo= for a file, ?t= for a tool, ?s= for a session (links and reloads keep working). */
export const urlSig = (p: URLSearchParams) => TAB_PARAMS.map((k) => p.get(k) ?? '').join('|');

/** The URL names a tab: the phone shows the editor rather than the file tree. */
export const opensEditor = (p: URLSearchParams) => Boolean(p.get('file') || p.get('t') || p.get('s'));

let draftSeq = 0;
/** A new-session draft tab (several can be open at once). */
export const draftRef = (): TabRef => ({ kind: 'session', id: `new:${Date.now().toString(36)}${(draftSeq++).toString(36)}` });

/** What a URL asks to open (null: nothing). */
export function urlTarget(p: URLSearchParams, repos: { id: string }[], tools: Set<string>): TabRef | null {
  const file = p.get('file');
  const tool = p.get('t');
  const sid = p.get('s');
  // a session link wins (old links carry ?t=sessions&s=<id>)
  if (sid) return sid === 'new' ? draftRef() : { kind: 'session', id: sid };
  if (file) return { kind: 'file', repo: p.get('repo') ?? repos[0]?.id ?? '', path: file };
  // ?t=shell from old links: shells are tabs of their own now
  if (tool && tool !== 'shell' && tools.has(tool)) return { kind: 'tool', id: tool };
  return null;
}

/** The URL parameters with the focused tab written in (other parameters are kept). */
export function tabParams(p: URLSearchParams, ref: TabRef | undefined): URLSearchParams {
  const next = new URLSearchParams(p);
  for (const k of TAB_PARAMS) next.delete(k);
  if (ref?.kind === 'file') {
    next.set('repo', ref.repo);
    next.set('file', ref.path);
  } else if (ref?.kind === 'tool') next.set('t', ref.id);
  else if (ref?.kind === 'session' && !ref.id.startsWith('new:')) next.set('s', ref.id);
  return next;
}

/**
 * File tabs with unsaved edits that `next` drops entirely (closed, not moved: a copy in
 * another group keeps the file open), by tab key.
 */
export function lostDirtyFiles(prev: Layout, next: Layout, dirty: Set<string>): Map<string, { repo: string; path: string }> {
  const open = new Set(next.groups.flatMap((g) => g.tabs.map((x) => x.key)));
  const lost = new Map<string, { repo: string; path: string }>();
  for (const g of prev.groups) for (const x of g.tabs) if (x.ref.kind === 'file' && dirty.has(x.key) && !open.has(x.key)) lost.set(x.key, { repo: x.ref.repo, path: x.ref.path });
  return lost;
}

/** The dirty set with `key` marked or cleared; the same set when nothing changes (no re-render). */
export function withDirty(s: Set<string>, key: string, dirty: boolean): Set<string> {
  if (s.has(key) === dirty) return s;
  const n = new Set(s);
  if (dirty) n.add(key);
  else n.delete(key);
  return n;
}

/** Ids of the tools that have a tab, sorted and joined: a stable key for an effect. */
export const openToolsKey = (l: Layout) =>
  l.groups
    .flatMap((g) => g.tabs.flatMap((x) => (x.ref.kind === 'tool' ? [x.ref.id] : [])))
    .sort()
    .join(',');

const sessionInView = (g: Group | undefined) => {
  const tab = g?.tabs.find((x) => x.key === g.active);
  return tab?.ref.kind === 'session' ? tab.ref.id : undefined;
};

/**
 * Sessions "ask the agent" can go to: the session in view first, then the ones shown in other
 * groups, then the rest of the session tabs (drafts of new sessions are not sessions yet).
 * With none open — the last opened session of the scope (`last`), if it still exists
 * (`known` is undefined while the list is loading: then it is trusted).
 */
export function askSessionIds(l: Layout, known: { id: string }[] | undefined, last: string | null): string[] {
  const ids: string[] = [];
  const add = (id: string | undefined) => {
    if (id && !id.startsWith('new:') && id !== 'new' && !ids.includes(id)) ids.push(id);
  };
  add(sessionInView(l.groups.find((g) => g.id === l.focused) ?? l.groups[0]));
  for (const g of l.groups) add(sessionInView(g));
  for (const g of l.groups) for (const tab of g.tabs) if (tab.ref.kind === 'session') add(tab.ref.id);
  if (!ids.length && last && (!known || known.some((x) => x.id === last))) add(last);
  return ids;
}

/** The tab `d` steps away from the active one in the group, wrapping around (null: no tabs). */
export function stepTabKey(g: Pick<Group, 'tabs' | 'active'>, d: number): string | null {
  const i = g.tabs.findIndex((x) => x.key === g.active);
  return g.tabs[(i + d + g.tabs.length) % Math.max(1, g.tabs.length)]?.key ?? null;
}

/** The group `d` steps away from `focused` in reading order (no wrapping). */
export const stepGroupId = (order: string[], focused: string, d: number): string | undefined => order[order.indexOf(focused) + d];

/** Name of a file tab and, when another file tab of the group has the same name, its folder (like VS Code). */
export function fileTabLabel(path: string, others: string[], repoName?: string): { name: string; hint: string } {
  const base = (p: string) => p.slice(p.lastIndexOf('/') + 1);
  const name = base(path);
  const twin = others.some((o) => base(o) === name);
  const dir = path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '';
  return { name, hint: twin ? [repoName, dir].filter(Boolean).join('/') : '' };
}

/** The side bar is dragged wider or narrower within these bounds. */
export const clampSideWidth = (w: number) => Math.round(Math.max(200, Math.min(560, w)));

/** A desktop shortcut of the workbench (a terminal keeps its own keys: checked by the caller). */
export type Shortcut =
  | { kind: 'goToFile' }
  | { kind: 'search' }
  | { kind: 'side'; view: 'files' | 'git' }
  | { kind: 'toggleSide' }
  | { kind: 'split'; side: 'right' | 'down' }
  | { kind: 'closeTab' }
  | { kind: 'group'; index: number };

type KeyLike = Pick<KeyboardEvent, 'ctrlKey' | 'metaKey' | 'shiftKey' | 'altKey' | 'code'>;

/**
 * Ctrl/⌘+P go to file, Ctrl+Shift+F search, Ctrl+Shift+E files, Ctrl+Shift+G git, Ctrl+B side
 * bar, Ctrl+\ split right (Shift: down), Alt+W close the tab, Alt+1…9 focus a group.
 */
export function workspaceShortcut(e: KeyLike): Shortcut | null {
  const mod = e.ctrlKey || e.metaKey;
  if (mod && !e.shiftKey && e.code === 'KeyP') return { kind: 'goToFile' };
  if (mod && e.shiftKey && e.code === 'KeyF') return { kind: 'search' };
  if (mod && e.shiftKey && e.code === 'KeyE') return { kind: 'side', view: 'files' };
  if (mod && e.shiftKey && e.code === 'KeyG') return { kind: 'side', view: 'git' };
  if (mod && !e.shiftKey && e.code === 'KeyB') return { kind: 'toggleSide' };
  if (mod && e.code === 'Backslash') return { kind: 'split', side: e.shiftKey ? 'down' : 'right' };
  if (e.altKey && e.code === 'KeyW') return { kind: 'closeTab' };
  if (e.altKey && /^Digit[1-9]$/.test(e.code)) return { kind: 'group', index: Number(e.code.slice(5)) - 1 };
  return null;
}
