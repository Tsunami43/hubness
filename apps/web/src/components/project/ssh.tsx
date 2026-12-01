import { useCallback, useEffect, useRef, useState } from 'react';
import { Link } from 'react-router';
import { KeyRound, Plug, Plus, X } from 'lucide-react';
import type { SshBinding, SshConnection } from '@hubness/shared';
import { api } from '../../lib/api';
import { useAction } from '../../lib/query';
import { outsideChange } from '../../lib/formSync';
import { useHubChanged } from '../../lib/serverForm';
import { t } from '../../i18n';
import { Button, ErrorLine, IconButton, inputCls, Spinner } from '../ui';
import { StaleNotice } from '../StaleNotice';

type Scope = { projectId: string } | { groupId: string };

/**
 * SSH tab of a project or group: which of the hub's connections its agent sessions get, and
 * what each is for here (the note goes to the agent next to the connection's description).
 */
export function SshBindingsPanel({ scope }: { scope: Scope }) {
  const [all, setAll] = useState<SshConnection[] | null>(null);
  const [list, setList] = useState<{ connectionId: string; note: string }[] | null>(null);
  const [saved, setSaved] = useState<string>('');
  const [testing, setTesting] = useState<string | null>(null);
  const [tested, setTested] = useState<{ id: string; ok: boolean; output: string } | null>(null);
  const key = 'projectId' in scope ? scope.projectId : scope.groupId;

  // the bindings changed on the server while this list has unsaved edits
  const [changed, setChanged] = useState(false);
  const now = useRef({ key, list, saved });
  now.current = { key, list, saved };

  const rows = (b: SshBinding[]) => b.map((x) => ({ connectionId: x.connection.id, note: x.note }));
  const apply = useCallback((b: SshBinding[]) => {
    const next = b.map((x) => ({ connectionId: x.connection.id, note: x.note }));
    setList(next);
    setSaved(JSON.stringify(next));
    setChanged(false);
  }, []);
  /** Read the connections and bindings again: taken at once without unsaved edits (or when `force`d), else only announced. */
  const refresh = (force = false) => {
    const asked = key;
    Promise.all([api.sshConnections(), api.sshBindings(scope)]).then(
      ([c, b]) => {
        const cur = now.current;
        if (cur.key !== asked || !cur.list) return;
        setAll(c);
        const what = force ? 'apply' : outsideChange(cur.saved, JSON.stringify(cur.list) !== cur.saved, rows(b));
        if (what === 'apply') apply(b);
        else if (what === 'stale') setChanged(true);
      },
      (e) => force && setError((e as Error).message),
    );
  };
  // an agent's hub change (hub_ssh_bind…) went through: a save from the old list would wipe it
  useHubChanged(() => refresh());
  useEffect(() => {
    // another project or group: nothing of the previous one stays editable while this loads
    let stale = false;
    setError(null);
    setAll(null);
    setList(null);
    setChanged(false);
    Promise.all([api.sshConnections(), api.sshBindings(scope)]).then(
      ([c, b]) => {
        if (stale) return;
        setAll(c);
        apply(b);
      },
      (e) => !stale && setError((e as Error).message),
    );
    return () => {
      stale = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  const { run: saveBindings, busy, error, setError } = useAction(async (next: { connectionId: string; note: string }[]) => {
    const asked = key;
    const bound = await api.setSshBindings(scope, next);
    // the answer of another project's save (a fast switch) is not this one's list
    if (now.current.key === asked) apply(bound);
  });
  const save = () => (list ? saveBindings(list) : undefined);

  // "Test" right here: the connection becomes the agent's without a trip to System → SSH
  const test = async (id: string) => {
    setTesting(id);
    setError(null);
    try {
      const r = await api.testSsh(id);
      setTested({ id, ok: r.ok, output: r.output });
      setAll((cur) => cur?.map((c) => (c.id === id ? r.connection : c)) ?? cur);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setTesting(null);
    }
  };

  if (!all || !list)
    return (
      <div className="p-3">
        {error ? <ErrorLine error={error} /> : <Spinner />}
      </div>
    );
  const byId = new Map(all.map((c) => [c.id, c]));
  const free = all.filter((c) => !list.some((b) => b.connectionId === c.id));
  const dirty = JSON.stringify(list) !== saved;

  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-3">
      <div className="mx-auto max-w-2xl space-y-4">
        <p className="text-sm text-muted">{t('ssh.bindHint')}</p>
        {changed ? <StaleNotice kind="list" onReload={() => refresh(true)} /> : null}
        {list.length ? (
          <ul className="space-y-2">
            {list.map((b, i) => {
              const c = byId.get(b.connectionId);
              if (!c) return null;
              return (
                <li key={b.connectionId} className="space-y-2 rounded-xl border border-line p-3">
                  <div className="flex flex-wrap items-center gap-2">
                    <KeyRound className="size-4 shrink-0 text-accent" />
                    <span className="font-mono font-medium">{c.name}</span>
                    <span className="min-w-0 flex-1 truncate font-mono text-xs text-muted">
                      {c.username}@{c.host}
                    </span>
                    <IconButton label={t('ssh.unbind')} className="size-8" onClick={() => setList(list.filter((_, j) => j !== i))}>
                      <X className="size-3.5" />
                    </IconButton>
                  </div>
                  {c.description ? <p className="text-xs text-muted">{c.description}</p> : null}
                  {!c.hostKeys ? (
                    <div className="flex flex-wrap items-center gap-2 rounded-lg bg-warn/10 px-2.5 py-1.5 text-xs text-warn">
                      <span className="min-w-0 flex-1">{tested?.id === c.id && !tested.ok ? tested.output || t('git.failed') : t('ssh.notTestedBind')}</span>
                      <Button size="sm" loading={testing === c.id} onClick={() => void test(c.id)}>
                        <Plug className="size-3.5" />
                        {t('ssh.test')}
                      </Button>
                    </div>
                  ) : null}
                  <input
                    className={`${inputCls} text-sm`}
                    value={b.note}
                    onChange={(e) => setList(list.map((x, j) => (j === i ? { ...x, note: e.target.value } : x)))}
                    placeholder={t('ssh.notePlaceholder')}
                  />
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="text-sm text-muted">{t('ssh.noBindings')}</p>
        )}
        {free.length ? (
          <div className="flex flex-wrap gap-2">
            {free.map((c) => (
              <Button key={c.id} size="sm" onClick={() => setList([...list, { connectionId: c.id, note: '' }])}>
                <Plus className="size-3.5" />
                <span className="font-mono">{c.name}</span>
              </Button>
            ))}
          </div>
        ) : null}
        <p className="text-xs text-muted">
          {t('ssh.manageHint')}{' '}
          <Link to="/system/ssh" className="text-accent hover:underline">
            {t('nav.system')} → SSH
          </Link>
        </p>
        <div className="flex justify-end">
          <Button variant="primary" loading={busy} disabled={!dirty || changed} onClick={() => void save()}>
            {t('common.save')}
          </Button>
        </div>
        <ErrorLine error={error} />
      </div>
    </div>
  );
}
