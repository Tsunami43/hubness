import { useState } from 'react';
import { Pencil, Plus, Trash2 } from 'lucide-react';
import type { AgentKind, ExtensionScope, HarnessExtensions, HarnessExtensionsAll, RulesFileInfo } from '@hubness/shared';
import { api } from '../../lib/api';
import { useAction, useApi } from '../../lib/query';
import { fmtSize } from '../../lib/format';
import { useAgents } from '../../lib/agents';
import { AgentIcon } from '../../components/AgentIcon';
import { ScopeBadge } from '../../components/HarnessExtensions';
import { confirmDialog } from '../../components/Confirm';
import { Button, Checkbox, ErrorLine, Field, Sheet, Spinner, inputCls } from '../../components/ui';
import { AgentHeads, EmptyRow, ExtPage, FileViewer, errText, isConflict, matches, useProjectParam } from '../../components/harness/kit';
import { t } from '../../i18n';
import type { MessageKey } from '../../i18n/en';

/**
 * Harness → Extensions → Rules, Subagents, Commands, Plugins: what every agent reads from
 * its folders, as a matrix "item × agent" (GET /harness/extensions). Rules files open in an
 * editor. Subagents and commands are created here (POST /harness/subagents|commands) in the
 * agents' user or project folders; their markdown files open in an editor and can be moved
 * into the hub trash. Plugins are installed in the agents themselves: the page says how.
 */

export type ListKind = 'rules' | 'subagents' | 'commands' | 'plugins';

/** Subagents and commands: the kinds the hub creates and edits. */
type ItemKind = 'subagents' | 'commands';
const isItemKind = (k: ListKind): k is ItemKind => k === 'subagents' || k === 'commands';
const targetsKey = (k: ItemKind) => (k === 'subagents' ? 'agents' : 'commands');

const HELP: Record<ListKind, MessageKey[]> = {
  rules: ['rules.help1', 'rules.help2', 'rules.help3'],
  subagents: ['subagents.help1', 'subagents.help2', 'subagents.help3'],
  commands: ['commands.help1', 'commands.help2'],
  plugins: ['plugins.help1', 'plugins.help2'],
};

export const listHelp = (kind: ListKind) => ({ title: t(`${kind}.helpTitle`), paragraphs: HELP[kind].map((k) => t(k)) });

interface Item {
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

interface Row {
  key: string;
  name: string;
  description: string;
  scope: ExtensionScope;
  cells: Partial<Record<AgentKind, Item[]>>;
}

function rowsOf(kind: ListKind, all: HarnessExtensions[]): Row[] {
  const map = new Map<string, Row>();
  const add = (key: string, name: string, description: string, scope: ExtensionScope, agent: AgentKind, item: Item) => {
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
        add(p.name, p.name, '', p.scope, ext.kind, { scope: p.scope, path: p.path, viewable: false, aside: [p.version, p.enabled ? t('ext.enabled') : t('ext.disabled')].filter(Boolean).join(' · ') });
  }
  const order: ExtensionScope[] = ['user', 'project', 'plugin'];
  return [...map.values()].sort((a, b) => (kind === 'rules' ? order.indexOf(a.scope) - order.indexOf(b.scope) || a.name.localeCompare(b.name) : a.name.localeCompare(b.name)));
}

export function HarnessList({ kind }: { kind: ListKind }) {
  const [project, setProject] = useProjectParam();
  const p = project || undefined;
  const { data, setData, loading, error, reload } = useApi(['harness-ext-all', project], () => api.extensionsAll(p));
  const agents = useAgents()?.agents;
  const [query, setQuery] = useState('');
  const [creating, setCreating] = useState(false);
  const [view, setView] = useState<ViewTarget | null>(null);
  const [edit, setEdit] = useState<{ agent: AgentKind; file: RulesFileInfo } | null>(null);
  const label = (k: AgentKind) => agents?.find((a) => a.kind === k)?.label ?? k;
  const heads = (data?.agents ?? []).map((e) => ({ kind: e.kind, label: label(e.kind) }));
  const all = data ? rowsOf(kind, data.agents) : [];
  const rows = all.filter((r) => matches(query, r.name, r.description, ...Object.values(r.cells).flatMap((c) => c!.map((i) => i.path))));

  return (
    <ExtPage
      title={t(`${kind}.title`)}
      intro={t(`${kind}.intro`)}
      help={listHelp(kind)}
      project={project}
      onProject={setProject}
      query={query}
      onQuery={setQuery}
      searchPlaceholder={t('ext.searchHere')}
      error={error}
      loading={!data && loading}
      actions={
        isItemKind(kind) ? (
          <Button size="sm" variant="primary" onClick={() => setCreating(true)}>
            <Plus className="size-3.5" /> {t(`${kind}.new`)}
          </Button>
        ) : null
      }
      footer={data ? isItemKind(kind) ? <ItemDirs kind={kind} all={data.agents} label={label} hasProject={Boolean(p)} /> : kind === 'plugins' ? <PluginsHow all={data.agents} label={label} /> : null : null}
    >
      {data ? (
        <div className="overflow-x-auto">
          <table className="w-full min-w-[600px] text-sm">
            <thead>
              <tr className="border-b border-line/60 text-left text-xs text-muted">
                <th className="px-4 py-2 font-normal sm:px-5">{t(`${kind}.item`)}</th>
                <AgentHeads agents={heads} />
              </tr>
            </thead>
            <tbody className="divide-y divide-line/50">
              {rows.map((r) => (
                <tr key={r.key} className="align-top">
                  <td className="max-w-sm px-4 py-2.5 sm:px-5">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-medium break-all">{r.name}</span>
                      {kind === 'rules' ? <span className="text-xs text-muted">{r.scope === 'project' ? t('rules.project') : t('rules.global')}</span> : null}
                    </div>
                    {r.description ? <p className="mt-0.5 line-clamp-2 text-xs text-muted">{r.description}</p> : null}
                  </td>
                  {heads.map((h) => (
                    <td key={h.kind} className="px-2 py-2.5 text-center">
                      <div className="flex flex-col items-center gap-1">
                        {(r.cells[h.kind] ?? []).map((it) =>
                          it.rules ? (
                            <button
                              key={it.path}
                              type="button"
                              title={it.path}
                              onClick={() => setEdit({ agent: h.kind, file: it.rules! })}
                              className="inline-flex items-center gap-1 rounded-md border border-line px-1.5 py-0.5 text-[11px] text-muted hover:bg-sunken hover:text-fg"
                            >
                              {it.rules.exists ? <Pencil className="size-3" /> : <Plus className="size-3" />}
                              {it.rules.exists ? fmtSize(it.rules.size) : t('ext.create')}
                            </button>
                          ) : (
                            <button
                              key={it.path}
                              type="button"
                              title={it.path}
                              disabled={!it.viewable}
                              onClick={() => setView({ agent: h.kind, path: it.path, title: r.name, writable: Boolean(it.writable) })}
                              className="inline-flex flex-col items-center gap-0.5 disabled:cursor-default"
                            >
                              <ScopeBadge scope={it.scope} />
                              {it.aside ? <span className="font-mono text-[10px] text-muted">{it.aside}</span> : null}
                            </button>
                          ),
                        )}
                        {!r.cells[h.kind]?.length ? <span className="text-muted/50">—</span> : null}
                      </div>
                    </td>
                  ))}
                </tr>
              ))}
              {!all.length ? <EmptyRow cols={heads.length + 1} text={t(`${kind}.empty`)} /> : !rows.length ? <EmptyRow cols={heads.length + 1} text={t('ext.noMatch')} /> : null}
            </tbody>
          </table>
        </div>
      ) : null}
      <ViewFile target={view && !view.writable ? view : null} project={p} onClose={() => setView(null)} />
      {isItemKind(kind) ? (
        <ItemEditor
          target={view?.writable ? view : null}
          project={p}
          onClose={() => setView(null)}
          onSaved={reload}
          onDeleted={(all) => {
            setData(all);
            setView(null);
          }}
        />
      ) : null}
      {isItemKind(kind) && data ? (
        <Sheet open={creating} onClose={() => setCreating(false)} title={t(`${kind}.new`)} wide>
          {creating ? (
            <NewItem
              kind={kind}
              all={data.agents}
              label={label}
              project={p}
              onDone={(all) => {
                setData(all);
                setCreating(false);
              }}
            />
          ) : null}
        </Sheet>
      ) : null}
      <RulesEditor target={edit} project={p} onClose={() => setEdit(null)} onSaved={reload} />
    </ExtPage>
  );
}

interface ViewTarget {
  agent: AgentKind;
  path: string;
  title: string;
  writable: boolean;
}

function ViewFile({ target, project, onClose }: { target: ViewTarget | null; project?: string; onClose: () => void }) {
  const { data, loading, error } = useApi(['harness-ext-file', target?.agent, target?.path, project], () => api.extensionFile(target!.agent, target!.path, project), { enabled: target !== null });
  const shown = data && data.path === target?.path ? data : undefined;
  return <FileViewer open={target !== null} title={target?.title ?? ''} path={target?.path} content={shown?.content} loading={loading && !shown} error={error} note={t('ext.readOnly')} onClose={onClose} />;
}

/** A rules file in an editor; saves only files the server lists. */
function RulesEditor({ target, project, onClose, onSaved }: { target: { agent: AgentKind; file: RulesFileInfo } | null; project?: string; onClose: () => void; onSaved: () => Promise<void> }) {
  const { data, loading, error } = useApi(['harness-rules-file', target?.agent, target?.file.path, project], () => api.rulesFile(target!.agent, target!.file.path, project), {
    enabled: target !== null,
    staleTime: 0,
  });
  const [text, setText] = useState<string | null>(null);
  const loaded = data && data.path === target?.file.path ? data : undefined;
  const value = text ?? loaded?.content ?? '';
  const close = () => {
    setText(null);
    setSaveError(null);
    onClose();
  };
  const { run: saveFile, busy, error: saveError, setError: setSaveError } = useAction(async (to: NonNullable<typeof target>) => {
    await api.saveRulesFile(to.agent, to.file.path, value, project);
    await onSaved();
    close();
  });
  const save = () => (target ? saveFile(target) : undefined);
  return (
    <Sheet
      open={target !== null}
      onClose={close}
      title={target ? target.file.label : ''}
      wide
      footer={
        <>
          <Button size="sm" variant="primary" loading={busy} disabled={!loaded || (text === null && loaded.exists)} onClick={() => void save()}>
            {t('common.save')}
          </Button>
          <Button size="sm" variant="ghost" onClick={close}>
            {t('common.cancel')}
          </Button>
        </>
      }
    >
      <div className="space-y-2">
        <div className="font-mono text-[11px] break-all text-muted">{target?.file.path}</div>
        <p className="text-xs text-muted">{target?.file.scope === 'project' ? t('rules.editProjectHint') : t('rules.editHint')}</p>
        {error ? <ErrorLine error={error} /> : null}
        {saveError ? <ErrorLine error={saveError} /> : null}
        {loading && !loaded ? (
          <div className="flex justify-center py-6">
            <Spinner />
          </div>
        ) : (
          <textarea
            value={value}
            onChange={(e) => setText(e.target.value)}
            spellCheck={false}
            rows={Math.min(28, Math.max(10, value.split('\n').length + 1))}
            className="w-full resize-y border border-line bg-bg px-3 py-2 font-mono text-[13px] outline-none focus:border-accent"
            aria-label={target?.file.path}
          />
        )}
      </div>
    </Sheet>
  );
}

/** A new subagent or command: name, description, body, where, and for which agents. */
function NewItem({
  kind,
  all,
  label,
  project,
  onDone,
}: {
  kind: ItemKind;
  all: HarnessExtensions[];
  label: (k: AgentKind) => string;
  project?: string;
  onDone: (all: HarnessExtensionsAll) => void;
}) {
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [body, setBody] = useState('');
  const [scope, setScope] = useState<'user' | 'project'>(project ? 'project' : 'user');
  const dirOf = (e: HarnessExtensions) => e.targets[targetsKey(kind)][scope];
  const [picked, setPicked] = useState<AgentKind[]>(all.map((e) => e.kind));
  const chosen = all.filter((e) => picked.includes(e.kind) && dirOf(e));
  const { run: submit, busy, error } = useAction(async () => {
    const input = { name: name.trim(), description, body, scope, agents: chosen.map((e) => e.kind) };
    try {
      onDone(await api.extensionCreate(kind, input, project));
    } catch (e) {
      if (!isConflict(e)) throw e;
      const ok = await confirmDialog({ title: t('items.replaceTitle'), message: `${errText(e)}\n\n${t('items.replaceAsk')}`, confirmLabel: t('items.replace'), danger: true });
      if (ok) onDone(await api.extensionCreate(kind, { ...input, replace: true }, project));
    }
  });
  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <Field label={t('items.name')} hint={kind === 'commands' ? t('commands.nameHint') : t('items.nameHint')}>
        <input className={`${inputCls} font-mono`} value={name} onChange={(e) => setName(e.target.value)} placeholder={kind === 'commands' ? 'release-notes' : 'code-reviewer'} autoFocus />
      </Field>
      <Field label={t('items.description')} hint={t(`${kind}.descriptionHint`)}>
        <textarea className={`${inputCls} min-h-14`} rows={2} value={description} onChange={(e) => setDescription(e.target.value)} placeholder={t(`${kind}.descriptionPlaceholder`)} />
      </Field>
      <Field label={t(`${kind}.body`)} hint={t(`${kind}.bodyHint`)}>
        <textarea className={`${inputCls} min-h-48 font-mono text-[13px]`} rows={12} value={body} onChange={(e) => setBody(e.target.value)} placeholder={t(`${kind}.bodyPlaceholder`)} spellCheck={false} />
      </Field>
      <div>
        <div className="mb-1.5 text-xs text-muted">{t('items.scope')}</div>
        <div className="flex flex-wrap gap-x-4 gap-y-2">
          <Checkbox checked={scope === 'user'} onChange={() => setScope('user')}>
            <span className="text-sm">{t('items.scopeUser')}</span>
          </Checkbox>
          <span title={project ? '' : t('items.pickProject')}>
            <Checkbox checked={scope === 'project'} disabled={!project} onChange={() => setScope('project')}>
              <span className="text-sm">{t('items.scopeProject')}</span>
            </Checkbox>
          </span>
        </div>
        {!project ? <p className="mt-1 text-xs text-muted">{t('items.pickProject')}</p> : null}
      </div>
      <div>
        <div className="mb-1.5 text-xs text-muted">{t('items.agents')}</div>
        <div className="flex flex-wrap gap-x-4 gap-y-2">
          {all.map((e) => {
            const dir = dirOf(e);
            return (
              <span key={e.kind} title={dir ?? t('items.unsupported')}>
                <Checkbox checked={picked.includes(e.kind) && Boolean(dir)} disabled={!dir} onChange={(v) => setPicked((cur) => (v ? [...cur, e.kind] : cur.filter((k) => k !== e.kind)))}>
                  <span className="inline-flex items-center gap-1.5 text-sm">
                    <AgentIcon kind={e.kind} className="size-4" /> {label(e.kind)}
                    {!dir ? <span className="text-xs text-muted">· {t('items.unsupported')}</span> : null}
                  </span>
                </Checkbox>
              </span>
            );
          })}
        </div>
      </div>
      {chosen.length ? (
        <ul className="space-y-0.5 font-mono text-[11px] text-muted">
          {chosen.map((e) => (
            <li key={e.kind} className="break-all">
              {dirOf(e)}/{name.trim() || '…'}.md
            </li>
          ))}
        </ul>
      ) : null}
      {error ? <ErrorLine error={error} /> : null}
      <Button type="submit" size="sm" variant="primary" loading={busy} disabled={!name.trim() || !body.trim() || !chosen.length || (kind === 'subagents' && !description.trim())}>
        {t('items.create')}
      </Button>
    </form>
  );
}

/** A subagent or command file in an editor: save, or move it into the hub trash. */
function ItemEditor({
  target,
  project,
  onClose,
  onSaved,
  onDeleted,
}: {
  target: ViewTarget | null;
  project?: string;
  onClose: () => void;
  onSaved: () => Promise<void>;
  onDeleted: (all: HarnessExtensionsAll) => void;
}) {
  const { data, loading, error } = useApi(['harness-ext-file', target?.agent, target?.path, project], () => api.extensionFile(target!.agent, target!.path, project), {
    enabled: target !== null,
    staleTime: 0,
  });
  const [text, setText] = useState<string | null>(null);
  const loaded = data && data.path === target?.path ? data : undefined;
  const value = text ?? loaded?.content ?? '';
  const close = () => {
    setText(null);
    setActError(null);
    onClose();
  };
  const { run: act, busy, error: actError, setError: setActError } = useAction((fn: () => Promise<void>) => fn());
  const save = (to: ViewTarget) =>
    act(async () => {
      await api.saveExtensionFile(to.agent, to.path, value, project);
      await onSaved();
      close();
    });
  const remove = (to: ViewTarget) =>
    act(async () => {
      const ok = await confirmDialog({ title: t('items.delete'), message: t('items.deleteAsk', { name: to.title, path: to.path }), confirmLabel: t('items.delete'), danger: true });
      if (!ok) return;
      const all = await api.extensionDelete(to.agent, to.path, project);
      setText(null);
      onDeleted(all);
    });
  return (
    <Sheet
      open={target !== null}
      onClose={close}
      title={target?.title ?? ''}
      wide
      footer={
        <>
          <Button size="sm" variant="primary" loading={busy} disabled={!loaded || text === null} onClick={() => (target ? void save(target) : undefined)}>
            {t('common.save')}
          </Button>
          <Button size="sm" variant="ghost" onClick={close}>
            {t('common.cancel')}
          </Button>
          <span className="flex-1" />
          <Button size="sm" variant="ghost" disabled={busy || !loaded} onClick={() => (target ? void remove(target) : undefined)}>
            <Trash2 className="size-3.5" /> {t('items.delete')}
          </Button>
        </>
      }
    >
      <div className="space-y-2">
        <div className="font-mono text-[11px] break-all text-muted">{target?.path}</div>
        <p className="text-xs text-muted">{t('items.editHint')}</p>
        {error ? <ErrorLine error={error} /> : null}
        {actError ? <ErrorLine error={actError} /> : null}
        {loading && !loaded ? (
          <div className="flex justify-center py-6">
            <Spinner />
          </div>
        ) : (
          <textarea
            value={value}
            onChange={(e) => setText(e.target.value)}
            spellCheck={false}
            rows={Math.min(28, Math.max(10, value.split('\n').length + 1))}
            className="w-full resize-y border border-line bg-bg px-3 py-2 font-mono text-[13px] outline-none focus:border-accent"
            aria-label={target?.path}
          />
        )}
      </div>
    </Sheet>
  );
}

/** Where each agent keeps subagents / commands: also how to add one by hand. */
function ItemDirs({ kind, all, label, hasProject }: { kind: ItemKind; all: HarnessExtensions[]; label: (k: AgentKind) => string; hasProject: boolean }) {
  return (
    <section className="rounded-2xl border border-line bg-surface px-4 py-3 sm:px-5">
      <h3 className="mb-2 text-sm font-semibold">{t('items.dirs')}</h3>
      <ul className="space-y-2">
        {all.map((e) => {
          const tg = e.targets[targetsKey(kind)];
          return (
            <li key={e.kind} className="flex flex-wrap items-start gap-x-2 gap-y-0.5 text-sm">
              <AgentIcon kind={e.kind} className="mt-0.5 size-4" />
              <span className="w-28 shrink-0">{label(e.kind)}</span>
              <div className="min-w-0 flex-1 space-y-0.5 font-mono text-xs text-muted">
                {!tg.user && !tg.project ? (
                  <div className="font-sans">{t(`${kind}.none`)}</div>
                ) : (
                  <>
                    <div className="truncate" title={tg.user ?? ''}>
                      <span className="font-sans">{t('items.global')}:</span> {tg.user ?? '—'}
                    </div>
                    {hasProject ? (
                      <div className="truncate" title={tg.project ?? ''}>
                        <span className="font-sans">{t('items.project')}:</span> {tg.project ?? t('items.unsupported')}
                      </div>
                    ) : null}
                  </>
                )}
              </div>
            </li>
          );
        })}
      </ul>
      <p className="mt-2 text-xs text-muted">{hasProject ? t('items.dirsHint') : `${t('items.dirsHint')} ${t('items.dirsProjectHint')}`}</p>
    </section>
  );
}

/** Plugins are installed in the agents: each agent says how (its `pluginsHowTo`). */
function PluginsHow({ all, label }: { all: HarnessExtensions[]; label: (k: AgentKind) => string }) {
  const how = all.filter((e) => e.pluginsHowTo);
  if (!how.length) return null;
  return (
    <section className="space-y-2 rounded-2xl border border-line bg-surface px-4 py-3 text-sm sm:px-5">
      <h3 className="text-sm font-semibold">{t('plugins.howTitle')}</h3>
      <p className="text-xs text-muted">{t('plugins.howHint')}</p>
      {how.map((e) => (
        <div key={e.kind} className="space-y-1 pt-1">
          <div className="flex items-center gap-1.5">
            <AgentIcon kind={e.kind} className="size-4" /> <span className="font-medium">{label(e.kind)}</span>
          </div>
          <code className="block overflow-x-auto bg-bg px-2 py-1 font-mono text-xs whitespace-pre">{e.pluginsHowTo}</code>
        </div>
      ))}
      <p className="text-xs text-muted">{t('plugins.howAfter')}</p>
    </section>
  );
}

export const HarnessRules = () => <HarnessList key="rules" kind="rules" />;
export const HarnessSubagents = () => <HarnessList key="subagents" kind="subagents" />;
export const HarnessCommands = () => <HarnessList key="commands" kind="commands" />;
export const HarnessPlugins = () => <HarnessList key="plugins" kind="plugins" />;
