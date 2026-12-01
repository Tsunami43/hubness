import { useState } from 'react';
import { Pencil, Plus, Trash2 } from 'lucide-react';
import type { McpTransport, ProjectMcpServer, ProjectMcpServerInput } from '@hubness/shared';
import { api } from '../../lib/api';
import { useAction, useApi } from '../../lib/query';
import { dropStored, pairValues, type ValuePair } from '../../lib/mcpValues';
import { Select } from '../../components/Select';
import { confirmDialog } from '../../components/Confirm';
import { Button, ErrorLine, Field, IconButton, Sheet, Spinner, inputCls } from '../../components/ui';
import { t } from '../../i18n';

/** The names of the values the server is run with: variables of a stdio one, headers of a remote one. */
const usedValues = (s: Pick<ProjectMcpServer, 'transport' | 'env' | 'headers'>) => (s.transport === 'stdio' ? s.env : s.headers);

export const howRun = (s: Pick<ProjectMcpServer, 'transport' | 'command' | 'args' | 'url'>) => (s.transport === 'stdio' ? [s.command, ...s.args].join(' ') : s.url);

/**
 * Harness → MCP → For projects: the MCP servers the hub keeps itself and hands to the agent
 * sessions of the projects / groups they are attached to (their MCP tab), for each turn. Values
 * are written once and never shown again.
 */
export function ProjectMcpSection({ onAdd }: { onAdd?: () => void }) {
  const { data, setData, error, reload } = useApi(['mcp-servers'], () => api.mcpServers());
  const [edit, setEdit] = useState<ProjectMcpServer | 'new' | null>(null);
  const [actError, setActError] = useState<string | null>(null);
  const remove = async (s: ProjectMcpServer) => {
    const where = s.projectIds.length + s.groupIds.length;
    if (!(await confirmDialog({ title: t('pmcp.delete'), message: t('pmcp.deleteAsk', { name: s.name, n: where }), confirmLabel: t('pmcp.delete'), danger: true }))) return;
    setActError(null);
    api.deleteMcpServer(s.id).then(
      () => setData((cur) => cur?.filter((x) => x.id !== s.id)),
      (e) => setActError((e as Error).message),
    );
  };
  return (
    <section className="border-t border-line/60">
      <div className="flex flex-wrap items-center gap-2 px-4 pt-3 sm:px-5">
        <h3 className="flex-1 text-sm font-medium">{t('pmcp.title')}</h3>
        {onAdd ? (
          <Button size="sm" onClick={onAdd}>
            {t('mcp.catalog')}
          </Button>
        ) : null}
        <Button size="sm" onClick={() => setEdit('new')}>
          <Plus className="size-3.5" /> {t('mcp.addManual')}
        </Button>
      </div>
      <p className="px-4 pt-1 text-xs text-muted sm:px-5">{t('pmcp.intro')}</p>
      {!data ? (
        <div className="p-4">{error ? <ErrorLine error={error} /> : <Spinner />}</div>
      ) : data.length ? (
        <ul className="divide-y divide-line/50">
          {data.map((s) => (
            <li key={s.id} className="flex items-start gap-3 px-4 py-2.5 sm:px-5">
              <div className="min-w-0 flex-1">
                <div className="font-mono text-sm font-medium">{s.name}</div>
                <div className="truncate font-mono text-xs text-muted">{howRun(s)}</div>
                {s.description ? <div className="text-xs text-muted">{s.description}</div> : null}
                <div className="text-xs text-muted">
                  {usedValues(s).length ? `${usedValues(s).join(', ')} · ` : ''}
                  {t('pmcp.attached', { n: s.projectIds.length + s.groupIds.length })}
                </div>
              </div>
              <IconButton label={t('mcp.edit')} className="size-8" onClick={() => setEdit(s)}>
                <Pencil className="size-3.5" />
              </IconButton>
              <IconButton label={t('pmcp.delete')} className="size-8" onClick={() => void remove(s)}>
                <Trash2 className="size-3.5" />
              </IconButton>
            </li>
          ))}
        </ul>
      ) : (
        <p className="px-4 py-3 text-sm text-muted sm:px-5">{t('pmcp.empty')}</p>
      )}
      {actError ? (
        <div className="px-4 pb-3 sm:px-5">
          <ErrorLine error={actError} />
        </div>
      ) : null}
      <Sheet open={edit !== null} onClose={() => setEdit(null)} title={edit && edit !== 'new' ? t('mcp.editTitle', { name: edit.name }) : t('pmcp.addTitle')}>
        {edit ? (
          <ProjectServerForm
            existing={edit === 'new' ? undefined : edit}
            onDone={() => {
              setEdit(null);
              void reload();
            }}
          />
        ) : null}
      </Sheet>
    </section>
  );
}

type Pair = ValuePair;

/** A server kept by the hub, by hand: values of stored variables are replaced or removed, never shown. */
function ProjectServerForm({ existing, onDone }: { existing?: ProjectMcpServer; onDone: () => void }) {
  const [name, setName] = useState(existing?.name ?? '');
  const [transport, setTransport] = useState<McpTransport>(existing?.transport ?? 'stdio');
  const [command, setCommand] = useState(existing?.command ?? '');
  const [args, setArgs] = useState((existing?.args ?? []).join('\n'));
  const [url, setUrl] = useState(existing?.url ?? '');
  const [description, setDescription] = useState(existing?.description ?? '');
  const stored = (names: string[]) => names.map((n) => ({ name: n, value: '', stored: true, remove: false }));
  const [env, setEnv] = useState<Pair[]>(stored(existing?.env ?? []));
  const [headers, setHeaders] = useState<Pair[]>(stored(existing?.headers ?? []));
  const remote = transport !== 'stdio';
  const pairs = remote ? headers : env;
  const setPairs = remote ? setHeaders : setEnv;

  const { run: save, busy, error } = useAction(async () => {
    const values = pairValues;
    const body: ProjectMcpServerInput = {
      name: name.trim(),
      transport,
      description,
      ...(remote ? { url: url.trim(), headers: values(headers) } : { command: command.trim(), args: args.split('\n').map((a) => a.trim()).filter(Boolean), env: values(env) }),
    };
    // the transport changed: the stored values of the other kind are of no use any more
    if (existing && remote && existing.env.length) body.env = dropStored(existing.env);
    if (existing && !remote && existing.headers.length) body.headers = dropStored(existing.headers);
    if (existing) await api.updateMcpServer(existing.id, body);
    else await api.createMcpServer(body);
    onDone();
  });

  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <Field label={t('mcp.name')} hint={t('pmcp.nameHint')}>
        <input className={`${inputCls} font-mono`} value={name} onChange={(e) => setName(e.target.value)} autoCapitalize="off" spellCheck={false} />
      </Field>
      <div>
        <div className="mb-1 text-xs text-muted">{t('mcp.transport')}</div>
        <Select
          value={transport}
          onChange={setTransport}
          options={[
            { value: 'stdio', label: 'stdio' },
            { value: 'http', label: 'http' },
            { value: 'sse', label: 'sse' },
          ]}
          label={t('mcp.transport')}
          className="w-full"
        />
      </div>
      {remote ? (
        <Field label="URL">
          <input className={`${inputCls} font-mono`} value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://…/mcp" />
        </Field>
      ) : (
        <>
          <Field label={t('mcp.command')}>
            <input className={`${inputCls} font-mono`} value={command} onChange={(e) => setCommand(e.target.value)} placeholder="npx" />
          </Field>
          <Field label={t('mcp.args')} hint={t('mcp.argsHint')}>
            <textarea className={`${inputCls} min-h-16 font-mono text-[13px]`} rows={3} value={args} onChange={(e) => setArgs(e.target.value)} spellCheck={false} />
          </Field>
        </>
      )}
      <Field label={t('pmcp.description')} hint={t('pmcp.descriptionHint')}>
        <textarea className={`${inputCls} min-h-14 text-sm`} rows={2} value={description} onChange={(e) => setDescription(e.target.value)} />
      </Field>
      <div className="space-y-2">
        <div className="text-xs font-medium text-muted">{remote ? t('mcp.headers') : t('mcp.env')}</div>
        {pairs.map((p, i) => (
          <div key={i} className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)_auto] items-center gap-2">
            <input
              className={`${inputCls} font-mono text-sm`}
              value={p.name}
              disabled={p.stored}
              onChange={(e) => setPairs(pairs.map((x, j) => (j === i ? { ...x, name: e.target.value } : x)))}
              placeholder={t('pmcp.varName')}
            />
            <input
              className={`${inputCls} font-mono text-sm`}
              type="password"
              autoComplete="new-password"
              value={p.value}
              disabled={p.remove}
              onChange={(e) => setPairs(pairs.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))}
              placeholder={p.stored ? t('pmcp.keepValue') : t('pmcp.value')}
            />
            <IconButton
              label={t('common.delete')}
              className={`size-8 ${p.remove ? 'text-danger' : ''}`}
              onClick={() => setPairs(p.stored ? pairs.map((x, j) => (j === i ? { ...x, remove: !x.remove } : x)) : pairs.filter((_, j) => j !== i))}
            >
              <Trash2 className="size-3.5" />
            </IconButton>
          </div>
        ))}
        <Button size="sm" variant="ghost" onClick={() => setPairs([...pairs, { name: '', value: '', stored: false, remove: false }])}>
          <Plus className="size-3.5" /> {remote ? t('pmcp.addHeader') : t('pmcp.addVar')}
        </Button>
      </div>
      <p className="text-xs text-muted">{t('pmcp.valuesHint')}</p>
      <ErrorLine error={error} />
      <Button type="submit" size="sm" variant="primary" loading={busy}>
        {t('common.save')}
      </Button>
    </form>
  );
}
