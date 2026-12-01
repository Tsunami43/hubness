import { useEffect, useRef, useState } from 'react';
import { Link } from 'react-router';
import { Plus, X } from 'lucide-react';
import type { GitLoginBinding, GitLoginChoice, GitLoginInfo } from '@hubness/shared';
import { api } from '../../lib/api';
import { useAction } from '../../lib/query';
import { outsideChange } from '../../lib/formSync';
import { useHubChanged } from '../../lib/serverForm';
import { loginLabel, loginsOf, withBinding } from '../../lib/gitLogins';
import { t } from '../../i18n';
import { Select } from '../Select';
import { GitLoginSheet } from '../GitLogin';
import { StaleNotice } from '../StaleNotice';
import { Button, Checkbox, ErrorLine, IconButton, Spinner } from '../ui';

type Scope = { projectId: string } | { groupId: string };

/** '' in the picker: no login of its own here, what it inherits is used. */
const INHERIT = '';

/**
 * Git access tab of a project or group: which login git uses for each host — for fetch, pull and
 * push from the Git panel, and as the commits' author — and whether the agent may push with it.
 * Hosts come from the remotes (of the members, for a group) and from the bindings.
 */
export function GitLoginsPanel({ scope }: { scope: Scope }) {
  const [logins, setLogins] = useState<GitLoginInfo[] | null>(null);
  const [effective, setEffective] = useState<GitLoginChoice[]>([]);
  const [list, setList] = useState<GitLoginBinding[] | null>(null);
  const [saved, setSaved] = useState('');
  const [extra, setExtra] = useState<string[]>([]);
  const [adding, setAdding] = useState<string | null>(null);
  const key = 'projectId' in scope ? scope.projectId : scope.groupId;
  const group = 'groupId' in scope;

  // the bindings changed on the server while this list has unsaved edits
  const [changed, setChanged] = useState(false);
  const now = useRef({ key, list, saved });
  now.current = { key, list, saved };

  const apply = (of: { bindings: GitLoginBinding[]; effective: GitLoginChoice[] }) => {
    setList(of.bindings);
    setSaved(JSON.stringify(of.bindings));
    setEffective(of.effective);
    setChanged(false);
  };
  /**
   * Read the logins and what this project / group uses again: the logins and what "inherit"
   * means always, the bindings at once without unsaved edits (or when `force`d), else only announced.
   */
  const refresh = (force = false) => {
    const asked = key;
    Promise.all([api.gitLogins(), api.gitLoginsOf(scope)]).then(
      ([all, of]) => {
        const cur = now.current;
        if (cur.key !== asked || !cur.list) return;
        setLogins(all);
        setEffective(of.effective);
        const what = force ? 'apply' : outsideChange(cur.saved, JSON.stringify(cur.list) !== cur.saved, of.bindings);
        if (what === 'apply') apply(of);
        else if (what === 'stale') setChanged(true);
      },
      (e) => force && setError((e as Error).message),
    );
  };
  // a change to the hub went through elsewhere: a save from the old list must not wipe it
  useHubChanged(() => refresh());
  useEffect(() => {
    // another project or group: nothing of the previous one stays editable while this loads
    let stale = false;
    setError(null);
    setLogins(null);
    setList(null);
    setExtra([]);
    setChanged(false);
    Promise.all([api.gitLogins(), api.gitLoginsOf(scope)]).then(
      ([all, of]) => {
        if (stale) return;
        setLogins(all);
        apply(of);
      },
      (e) => !stale && setError((e as Error).message),
    );
    return () => {
      stale = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  const { run: saveBindings, busy, error, setError } = useAction(async (next: GitLoginBinding[]) => {
    const asked = key;
    const of = await api.setGitLoginBindings(scope, next.map((b) => ({ loginId: b.loginId, agents: b.agents })));
    // the answer of another project's save (a fast switch) is not this one's list
    if (now.current.key !== asked) return;
    apply(of);
    setExtra([]);
  });

  if (!logins || !list)
    return (
      <div className="p-3">
        {error ? <ErrorLine error={error} /> : <Spinner />}
      </div>
    );

  const hosts = [...new Set([...effective.map((c) => c.host), ...list.map((b) => b.host), ...extra])].sort();
  const addable = [...new Set(logins.map((l) => l.host))].filter((h) => !hosts.includes(h));
  const dirty = JSON.stringify(list) !== saved;
  const byId = new Map(logins.map((l) => [l.id, l]));

  /** What "inherit" means for a host, as the server last said (unknown once the project's own was saved). */
  const inherited = (host: string): string => {
    const c = effective.find((x) => x.host === host);
    const was = JSON.parse(saved) as GitLoginBinding[];
    if (!c || was.some((b) => b.host === host)) {
      const d = loginsOf(logins, host).find((l) => l.isDefault);
      return group ? (d ? t('gitauth.inheritDefault', { login: loginLabel(d) }) : t('gitauth.inheritNone')) : t('gitauth.inheritAny');
    }
    const l = c.loginId ? byId.get(c.loginId) : undefined;
    if (c.source === 'group' && l) return t('gitauth.inheritGroup', { login: loginLabel(l) });
    if (c.source === 'default' && l) return t('gitauth.inheritDefault', { login: loginLabel(l) });
    return t('gitauth.inheritNone');
  };

  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-3">
      <div className="mx-auto max-w-2xl space-y-4">
        <p className="text-sm text-muted">{group ? t('gitauth.bindHintGroup') : t('gitauth.bindHint')}</p>
        {changed ? <StaleNotice kind="list" onReload={() => refresh(true)} /> : null}
        {hosts.length ? (
          <ul className="space-y-2">
            {hosts.map((host) => {
              const own = list.find((b) => b.host === host);
              const options = loginsOf(logins, host);
              return (
                <li key={host} className="space-y-2 rounded-xl border border-line p-3">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="min-w-0 flex-1 truncate font-mono text-sm">{host}</span>
                    {extra.includes(host) && !own ? (
                      <IconButton label={t('common.cancel')} className="size-8" onClick={() => setExtra(extra.filter((h) => h !== host))}>
                        <X className="size-3.5" />
                      </IconButton>
                    ) : null}
                  </div>
                  {options.length ? (
                    <Select
                      value={own?.loginId ?? INHERIT}
                      label={t('gitauth.pickTitle', { host })}
                      className="w-full"
                      options={[
                        { value: INHERIT, label: inherited(host) },
                        ...options.map((l) => ({ value: l.id, label: `${loginLabel(l)} · ${l.username}` })),
                      ]}
                      onChange={(v) => setList(withBinding(list, host, v || null, own?.agents ?? false))}
                    />
                  ) : (
                    <div className="flex flex-wrap items-center gap-2 text-sm text-muted">
                      <span className="min-w-0 flex-1">{t('gitauth.noLoginsFor', { host })}</span>
                      <Button size="sm" onClick={() => setAdding(host)}>
                        <Plus className="size-3.5" /> {t('gitauth.add')}
                      </Button>
                    </div>
                  )}
                  {own ? (
                    <Checkbox checked={own.agents} onChange={(v) => setList(withBinding(list, host, own.loginId, v))}>
                      <span className="text-sm">{t('gitauth.agents')}</span>
                      <span className="block text-xs text-muted">{t('gitauth.agentsHint', { host })}</span>
                    </Checkbox>
                  ) : null}
                  {own && byId.get(own.loginId)?.authorEmail ? (
                    <p className="text-xs text-muted">{t('gitauth.authorLine', { author: `${byId.get(own.loginId)!.authorName} <${byId.get(own.loginId)!.authorEmail}>` })}</p>
                  ) : null}
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="text-sm text-muted">{t('gitauth.noHosts')}</p>
        )}
        {addable.length ? (
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-xs text-muted">{t('gitauth.addHost')}</span>
            {addable.map((h) => (
              <Button key={h} size="sm" onClick={() => setExtra([...extra, h])}>
                <Plus className="size-3.5" />
                <span className="font-mono">{h}</span>
              </Button>
            ))}
          </div>
        ) : null}
        <p className="text-xs text-muted">
          {t('gitauth.manageHint')}{' '}
          <Link to="/system/git" className="text-accent hover:underline">
            {t('nav.system')} → {t('gitauth.title')}
          </Link>
        </p>
        <div className="flex justify-end">
          <Button variant="primary" loading={busy} disabled={!dirty || changed} onClick={() => void saveBindings(list)}>
            {t('common.save')}
          </Button>
        </div>
        <ErrorLine error={error} />
      </div>
      <GitLoginSheet
        open={adding !== null}
        host={adding ?? undefined}
        onClose={() => setAdding(null)}
        onSaved={(l) => {
          setAdding(null);
          setLogins([...logins, l]);
          // a host's first login becomes its default: what "inherit" means has changed
          refresh();
        }}
      />
    </div>
  );
}
