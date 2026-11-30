import { useCallback, useEffect, useState } from 'react';
import { CircleAlert, CircleCheck, KeyRound, Plus, RefreshCw, Trash2 } from 'lucide-react';
import type { GitLoginInfo } from '@hubness/shared';
import { api } from '../../lib/api';
import { authorLine, loginLabel } from '../../lib/gitLogins';
import { t } from '../../i18n';
import { Button, ErrorLine, IconButton, Spinner } from '../../components/ui';
import { confirmDialog } from '../../components/Confirm';
import { GitLoginSheet } from '../../components/GitLogin';
import { Header } from './parts';

/** The account's picture (kept by the hub, see git-login-check), or a key when there is none. */
function Avatar({ c }: { c: GitLoginInfo }) {
  const [broken, setBroken] = useState(false);
  // a new check may bring a new picture: its time is part of the address
  const src = `/api/git-logins/${encodeURIComponent(c.id)}/avatar?v=${encodeURIComponent(c.checkedAt ?? '')}`;
  useEffect(() => setBroken(false), [src]);
  return (
    <span className="flex size-9 shrink-0 items-center justify-center overflow-hidden rounded-full border border-line bg-sunken">
      {c.avatar && !broken ? <img src={src} alt="" className="size-full object-cover" onError={() => setBroken(true)} /> : <KeyRound className="size-4 text-accent" />}
    </span>
  );
}

/** What the last check said, in one line. */
function Status({ c, checking }: { c: GitLoginInfo; checking: boolean }) {
  if (checking)
    return (
      <span className="inline-flex items-center gap-1 text-muted">
        <Spinner className="size-3" /> {t('gitauth.checking')}
      </span>
    );
  if (c.status === 'ok')
    return (
      <span className="inline-flex items-center gap-1 text-ok">
        <CircleCheck className="size-3.5 shrink-0" />
        {c.account && c.account !== c.username ? t('gitauth.signedInAs', { name: c.account }) : t('gitauth.signedIn')}
      </span>
    );
  if (c.status === 'failed')
    return (
      <span className="inline-flex items-start gap-1 text-danger">
        <CircleAlert className="mt-0.5 size-3.5 shrink-0" />
        {c.error || t('gitauth.refused')}
      </span>
    );
  return <span className="text-muted">{c.error || t('gitauth.notChecked')}</span>;
}

/**
 * System → Git access: logins for git over HTTPS, by host (secrets are never shown). A host may
 * have several; its default serves the projects that have not picked one (project → Git access).
 */
export function GitSection() {
  const [list, setList] = useState<GitLoginInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [edit, setEdit] = useState<GitLoginInfo | 'new' | null>(null);
  const [checking, setChecking] = useState<Set<string>>(new Set());

  const reload = useCallback(() => api.gitLogins().then(setList, (e) => setError((e as Error).message)), []);
  const put = (l: GitLoginInfo) => setList((cur) => (cur ? cur.map((x) => (x.id === l.id ? l : x)) : cur));

  /** Ask the host: is the login still accepted, who is it, what does it look like now. */
  const check = useCallback(async (id: string) => {
    setChecking((s) => new Set(s).add(id));
    try {
      const l = await api.checkGitLogin(id);
      setList((cur) => (cur ? cur.map((x) => (x.id === l.id ? l : x)) : cur));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setChecking((s) => {
        const next = new Set(s);
        next.delete(id);
        return next;
      });
    }
  }, []);

  useEffect(() => {
    api.gitLogins().then(
      (l) => {
        setList(l);
        // logins saved before the hub could check them (or by the GitHub sign-in): once, quietly
        for (const c of l) if (c.status === 'unknown' && !c.checkedAt) void check(c.id);
      },
      (e) => setError((e as Error).message),
    );
  }, [check]);

  const remove = async (c: GitLoginInfo) => {
    if (!(await confirmDialog({ message: t('gitauth.deleteConfirm', { name: loginLabel(c), host: c.host }), confirmLabel: t('common.delete'), danger: true }))) return;
    api.deleteGitLogin(c.id).then(setList, (e) => setError((e as Error).message));
  };

  const makeDefault = (c: GitLoginInfo) => {
    setError(null);
    // the previous default of the host changes too: the whole list
    api.updateGitLogin(c.id, { isDefault: true }).then(() => void reload(), (e) => setError((e as Error).message));
  };

  /** A saved login is checked at once when its secret changed: its state and picture show without another click. */
  const saved = (l: GitLoginInfo) => {
    const before = list?.find((x) => x.id === l.id);
    setEdit(null);
    void reload().then(() => {
      if (!before || before.updatedAt !== l.updatedAt) void check(l.id);
    });
  };

  const hosts = [...new Set((list ?? []).map((l) => l.host))];

  return (
    <div className="space-y-4">
      <Header
        title={t('gitauth.title')}
        hint={t('gitauth.intro')}
        actions={
          <Button variant="primary" onClick={() => setEdit('new')}>
            <Plus className="size-4" />
            {t('gitauth.add')}
          </Button>
        }
      />
      {list === null ? (
        <Spinner />
      ) : list.length ? (
        hosts.map((host) => {
          const own = list.filter((l) => l.host === host);
          return (
            <section key={host} className="space-y-1.5">
              <h3 className="px-1 font-mono text-sm text-muted">{host}</h3>
              <ul className="divide-y divide-line overflow-hidden rounded-xl border border-line bg-surface">
                {own.map((c) => (
                  <li key={c.id} className="flex flex-wrap items-center gap-3 px-4 py-2.5">
                    <Avatar c={c} />
                    <div className="min-w-0 flex-1">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="truncate text-sm font-medium">{loginLabel(c)}</span>
                        {own.length > 1 && c.isDefault ? <span className="shrink-0 border border-accent/40 px-1.5 text-[11px] text-accent">{t('gitauth.default')}</span> : null}
                      </div>
                      <div className="truncate text-xs text-muted">
                        <span className="font-mono">{c.username}</span> · {c.kind === 'token' ? t('gitauth.kindToken') : t('gitauth.kindPassword')}
                      </div>
                      {authorLine(c) ? <div className="truncate text-xs text-muted">{t('gitauth.authorLine', { author: authorLine(c) })}</div> : null}
                      <div className="mt-0.5 text-xs">
                        <Status c={c} checking={checking.has(c.id)} />
                      </div>
                    </div>
                    <div className="flex items-center gap-1">
                      {!c.isDefault ? (
                        <Button size="sm" variant="ghost" onClick={() => makeDefault(c)}>
                          {t('gitauth.makeDefault')}
                        </Button>
                      ) : null}
                      <IconButton label={t('gitauth.check')} className="size-8" disabled={checking.has(c.id)} onClick={() => void check(c.id)}>
                        <RefreshCw className={`size-3.5 ${checking.has(c.id) ? 'animate-spin' : ''}`} />
                      </IconButton>
                      <Button size="sm" variant="ghost" onClick={() => setEdit(c)}>
                        {t('gitauth.edit')}
                      </Button>
                      <IconButton label={t('common.delete')} className="size-8" onClick={() => void remove(c)}>
                        <Trash2 className="size-3.5" />
                      </IconButton>
                    </div>
                  </li>
                ))}
              </ul>
            </section>
          );
        })
      ) : (
        <p className="rounded-xl border border-line bg-surface px-4 py-3 text-sm text-muted">{t('gitauth.empty')}</p>
      )}
      <ErrorLine error={error} />
      <GitLoginSheet
        open={edit !== null}
        existing={edit && edit !== 'new' ? edit : undefined}
        onClose={() => setEdit(null)}
        onSaved={(l) => {
          put(l);
          saved(l);
        }}
      />
    </div>
  );
}
