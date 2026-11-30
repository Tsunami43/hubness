import { useEffect, useState } from 'react';
import { Link } from 'react-router';
import { Blocks, Plus, X } from 'lucide-react';
import type { ProjectMcpBinding, ProjectMcpServer } from '@hubness/shared';
import { api } from '../../lib/api';
import { useAction } from '../../lib/query';
import { t } from '../../i18n';
import { Button, ErrorLine, IconButton, inputCls, Spinner } from '../ui';

type Scope = { projectId: string } | { groupId: string };

const howRun = (s: ProjectMcpServer) => (s.transport === 'stdio' ? [s.command, ...s.args].join(' ') : s.url);

/**
 * MCP tab of a project or group: which of the MCP servers the hub keeps its agent sessions get
 * for each turn, and what each is for here (the note goes to the agent with the description).
 */
export function McpBindingsPanel({ scope }: { scope: Scope }) {
  const [all, setAll] = useState<ProjectMcpServer[] | null>(null);
  const [list, setList] = useState<{ serverId: string; note: string }[] | null>(null);
  const [saved, setSaved] = useState('');
  const key = 'projectId' in scope ? scope.projectId : scope.groupId;

  const apply = (b: ProjectMcpBinding[]) => {
    const next = b.map((x) => ({ serverId: x.server.id, note: x.note }));
    setList(next);
    setSaved(JSON.stringify(next));
  };
  useEffect(() => {
    // another project or group: nothing of the previous one stays editable while this loads
    let stale = false;
    setError(null);
    setAll(null);
    setList(null);
    Promise.all([api.mcpServers(), api.mcpBindings(scope)]).then(
      ([servers, bound]) => {
        if (stale) return;
        setAll(servers);
        apply(bound);
      },
      (e) => !stale && setError((e as Error).message),
    );
    return () => {
      stale = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  const { run: save, busy, error, setError } = useAction(async (next: { serverId: string; note: string }[]) => apply(await api.setMcpBindings(scope, next)));

  if (!all || !list)
    return (
      <div className="p-3">
        {error ? <ErrorLine error={error} /> : <Spinner />}
      </div>
    );
  const byId = new Map(all.map((s) => [s.id, s]));
  const free = all.filter((s) => !list.some((b) => b.serverId === s.id));
  const dirty = JSON.stringify(list) !== saved;

  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-3">
      <div className="mx-auto max-w-2xl space-y-4">
        <p className="text-sm text-muted">{t('pmcp.bindHint')}</p>
        {list.length ? (
          <ul className="space-y-2">
            {list.map((b, i) => {
              const s = byId.get(b.serverId);
              if (!s) return null;
              return (
                <li key={b.serverId} className="space-y-2 rounded-xl border border-line p-3">
                  <div className="flex flex-wrap items-center gap-2">
                    <Blocks className="size-4 shrink-0 text-accent" />
                    <span className="font-mono font-medium">{s.name}</span>
                    <span className="min-w-0 flex-1 truncate font-mono text-xs text-muted">{howRun(s)}</span>
                    <IconButton label={t('pmcp.unbind')} className="size-8" onClick={() => setList(list.filter((_, j) => j !== i))}>
                      <X className="size-3.5" />
                    </IconButton>
                  </div>
                  {s.description ? <p className="text-xs text-muted">{s.description}</p> : null}
                  <input
                    className={`${inputCls} text-sm`}
                    value={b.note}
                    onChange={(e) => setList(list.map((x, j) => (j === i ? { ...x, note: e.target.value } : x)))}
                    placeholder={t('pmcp.notePlaceholder')}
                  />
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="text-sm text-muted">{t('pmcp.none')}</p>
        )}
        {free.length ? (
          <div className="flex flex-wrap gap-2">
            {free.map((s) => (
              <Button key={s.id} size="sm" onClick={() => setList([...list, { serverId: s.id, note: '' }])}>
                <Plus className="size-3.5" />
                <span className="font-mono">{s.name}</span>
              </Button>
            ))}
          </div>
        ) : null}
        <p className="text-xs text-muted">
          {t('pmcp.manageHint')}{' '}
          <Link to="/harness/mcp" className="text-accent hover:underline">
            Harness → MCP
          </Link>
        </p>
        <div className="flex justify-end">
          <Button variant="primary" loading={busy} disabled={!dirty} onClick={() => void save(list)}>
            {t('common.save')}
          </Button>
        </div>
        <ErrorLine error={error} />
      </div>
    </div>
  );
}
