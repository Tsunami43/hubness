import type { AgentKind, ExtensionScope, HarnessExtensions, RulesFileInfo } from '@hubness/shared';

/**
 * Harness → Rules / Subagents / Commands / Plugins: every agent's extensions folded into one
 * matrix "item × agent". Pure, tested in apps/server/test/web-logic4.test.ts.
 */

export type ListKind = 'rules' | 'subagents' | 'commands' | 'plugins';

export interface ExtItem {
  scope: ExtensionScope;
  path: string;
  /** Opens in the viewer (markdown files only). */
  viewable: boolean;
  /** A subagent / command file of the user's or the project's folders: opens in an editor. */
  writable?: boolean;
  aside?: string | null;
  /** A rules file: exists / size. */
  rules?: RulesFileInfo;
}

export interface ExtRow {
  key: string;
  name: string;
  description: string;
  scope: ExtensionScope;
  cells: Partial<Record<AgentKind, ExtItem[]>>;
}

const SCOPE_ORDER: ExtensionScope[] = ['user', 'project', 'plugin'];

/**
 * Rows of one kind: an item of the same name is one row with a cell per agent (rules files are
 * told apart by scope too). Rules go user → project → plugin, the rest by name. `words` — the
 * plugin states as the page says them.
 */
export function rowsOf(kind: ListKind, all: HarnessExtensions[], words: { enabled: string; disabled: string }): ExtRow[] {
  const map = new Map<string, ExtRow>();
  const add = (key: string, name: string, description: string, scope: ExtensionScope, agent: AgentKind, item: ExtItem) => {
    const row = map.get(key) ?? { key, name, description, scope, cells: {} };
    if (!row.description && description) row.description = description;
    (row.cells[agent] ??= []).push(item);
    map.set(key, row);
  };
  for (const ext of all) {
    if (kind === 'rules') for (const r of ext.rules) add(`${r.scope}:${r.label}`, r.label, '', r.scope, ext.kind, { scope: r.scope, path: r.path, viewable: false, rules: r });
    if (kind === 'subagents') for (const a of ext.agents) add(a.name, a.name, a.description, a.scope, ext.kind, { scope: a.scope, path: a.path, viewable: a.path.endsWith('.md'), writable: a.path.endsWith('.md') && a.scope !== 'plugin', aside: a.model });
    if (kind === 'commands') for (const c of ext.commands) add(c.name, `/${c.name}`, c.description, c.scope, ext.kind, { scope: c.scope, path: c.path, viewable: true, writable: c.scope !== 'plugin' });
    if (kind === 'plugins')
      for (const p of ext.plugins)
        add(p.name, p.name, '', p.scope, ext.kind, { scope: p.scope, path: p.path, viewable: false, aside: [p.version, p.enabled ? words.enabled : words.disabled].filter(Boolean).join(' · ') });
  }
  return [...map.values()].sort((a, b) => (kind === 'rules' ? SCOPE_ORDER.indexOf(a.scope) - SCOPE_ORDER.indexOf(b.scope) || a.name.localeCompare(b.name) : a.name.localeCompare(b.name)));
}
