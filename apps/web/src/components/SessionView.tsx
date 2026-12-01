import { useEffect, useRef, useState } from 'react';
import { useNavigate } from 'react-router';
import { Archive, ArchiveRestore, FolderInput, Pencil, RotateCcw, Settings2, Trash2 } from 'lucide-react';
import type { AgentConfig, HubEvent, ProjectSuggestion } from '@hubness/shared';
import { api } from '../lib/api';
import { useAction } from '../lib/query';
import { hubChanged } from '../lib/serverForm';
import { askDeleteSession } from './deleteSession';
import { agentLabel, permissionLabel } from '../lib/format';
import { useLocalStorage, useSessionStream, type SessionScope } from '../lib/hooks';
import { AgentPicker } from './AgentPicker';
import { useAgents, validAgent } from '../lib/agents';
import { ApprovalCard } from './ApprovalCard';
import { EventItem } from './EventItem';
import { AgentIcon } from './AgentIcon';
import { PaneView } from './PaneView';
import { Button, ErrorLine, Field, IconButton, inputCls, PanelHeader, Sheet, Spinner, StatusBadge, TopBar } from './ui';
import { t } from '../i18n';
import { pushDraft } from '../lib/ask';
import { createWithFiles, sendWithFiles, type PendingFile } from '../lib/attachments';
import { Composer } from './Composer';
import { useHubSettings } from '../lib/hubSettings';

/** Agent chip in the input box: icon, name, mode; opens the session settings. */
function AgentChip({ agent, onClick }: { agent: AgentConfig; onClick: () => void }) {
  return (
    <button type="button" onClick={onClick} title={t('session.settings')} className="inline-flex min-w-0 items-center gap-1.5 hover:text-fg">
      <AgentIcon kind={agent.kind} className="size-3 shrink-0" />
      <span className="truncate text-accent">{agentLabel(agent)}</span>
      <span className="shrink-0">· {permissionLabel(agent.permissionMode ?? 'ask')}</span>
    </button>
  );
}

/** New session: agent picker + first message. */
export function NewSessionView({
  scope,
  backTo,
  basePath,
  title,
  onBack,
  onCreated,
  draftKey,
}: {
  draftKey?: string;
  /** Project or group; null means a plain chat. */
  scope: SessionScope | null;
  backTo: string;
  basePath: string;
  title: string;
  /** Embedded mode (project tab): compact header and "back" without navigation. */
  onBack?: () => void;
  onCreated?: (sessionId: string) => void;
}) {
  const nav = useNavigate();
  const [stored, setAgent] = useLocalStorage<AgentConfig | null>(scope ? 'hub.agent.project' : 'hub.agent.chat', null);
  // the remembered agent if it is still registered, otherwise the hub default
  const agent = validAgent(stored, useAgents());
  // a new session starts with the default permissions (Settings → Agent); harness and model are remembered
  const defaultPermission = useHubSettings()?.defaultPermission;
  useEffect(() => {
    if (agent && defaultPermission && agent.permissionMode !== defaultPermission) setAgent({ ...agent, permissionMode: defaultPermission });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [defaultPermission, agent?.kind]);
  const [error, setError] = useState<string | null>(null);

  const send = async (prompt: string, files: PendingFile[]) => {
    if (!agent) return false;
    try {
      const s = await createWithFiles({ ...(scope ?? {}), agent }, prompt, files);
      if (onCreated) onCreated(s.id);
      else nav(`${basePath}/${s.id}`, { replace: true });
      return true;
    } catch (e) {
      setError((e as Error).message);
      return false;
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      {onBack ? <PanelHeader title={title} onBack={onBack} /> : <TopBar title={title} back={backTo} />}
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-6">
        <div className="mx-auto max-w-xl space-y-4">
          <div className="text-sm text-muted">{t('agent.who')}</div>
          {agent ? <AgentPicker value={agent} onChange={setAgent} /> : <Spinner />}
          <ErrorLine error={error} />
        </div>
      </div>
      <Composer
        onSend={send}
        busy={false}
        minRows={3}
        autoFocus
        draftKey={draftKey}
        placeholder={scope ? t('session.placeholderProject') : t('session.placeholderNew')}
      />
    </div>
  );
}

/** Inbox chat where code appeared: offer to move it into a project. */
function ConvertBanner({ sessionId, status }: { sessionId: string; status: string }) {
  const nav = useNavigate();
  const [sugg, setSugg] = useState<ProjectSuggestion | null>(null);
  const [open, setOpen] = useState(false);
  const [name, setName] = useState('');
  const root = (useHubSettings()?.projectsRoot ?? '~/hub/projects').replace(/\/+$/, '');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [dismissed, setDismissed] = useState(false);

  // check after every agent turn
  useEffect(() => {
    if (status !== 'idle') return;
    api.projectSuggestion(sessionId).then((r) => {
      setSugg(r);
      setName(r.name);
    }, () => {});
  }, [sessionId, status]);

  if (!sugg?.suggest || dismissed) return null;
  return (
    <>
      <div className="shrink-0 border-t border-line bg-accent/8 px-4 py-2">
        <div className="mx-auto flex max-w-3xl flex-wrap items-center gap-2 text-sm">
          <FolderInput className="size-4 shrink-0 text-accent" />
          <span className="min-w-0 flex-1">
            {t('convert.banner')} <span className="text-muted">({sugg.reason})</span>
          </span>
          <Button size="sm" variant="primary" onClick={() => setOpen(true)}>
            {t('convert.action')}
          </Button>
          <button type="button" className="text-xs text-muted hover:text-fg" onClick={() => setDismissed(true)}>
            {t('convert.later')}
          </button>
        </div>
      </div>
      <Sheet
        open={open}
        onClose={() => setOpen(false)}
        title={t('convert.title')}
        footer={
          <Button
            className="flex-1"
            variant="primary"
            loading={busy}
            disabled={!name.trim()}
            onClick={async () => {
              setBusy(true);
              try {
                const r = await api.convertSession(sessionId, name);
                nav(`/projects/${r.project.id}/s/${sessionId}`, { replace: true });
              } catch (e) {
                setError((e as Error).message);
                setBusy(false);
              }
            }}
          >
            {t('convert.confirm')}
          </Button>
        }
      >
        <div className="space-y-4">
          <p className="text-sm text-muted">{t('convert.hint', { root })}</p>
          <Field label={t('common.name')} hint={t('convert.nameHint', { root, name: name.trim() || '…' })}>
            <input className={inputCls} value={name} onChange={(e) => setName(e.target.value)} />
          </Field>
          <ErrorLine error={error} />
        </div>
      </Sheet>
    </>
  );
}

/** Existing session: live feed, answers to requests, continuing the conversation, agent panel. */
export function SessionView({
  sessionId,
  backTo,
  root,
  onBack,
  draftKey: draftKeyProp,
}: {
  sessionId: string;
  backTo: string;
  root?: string;
  draftKey?: string;
  /** Embedded mode (project tab): compact header, agent panel as a tab. */
  onBack?: () => void;
}) {
  // the input always has a drafts key ("Edit" on a failed message puts the text there)
  const draftKey = draftKeyProp ?? `session:${sessionId}`;
  // in embedded mode the panel is narrow, so use the phone layout (no lg split)
  const wide = !onBack;
  const nav = useNavigate();
  const { session, setSession, events, pane, setPane } = useSessionStream(sessionId);
  const [error, setError] = useState<string | null>(null);
  const [settings, setSettings] = useState(false);
  const [mobileTab, setMobileTab] = useState<'chat' | 'pane'>('chat');
  const scrollRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);

  // Autoscroll to the bottom if the user was already at the bottom
  useEffect(() => {
    const el = scrollRef.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [events, mobileTab]);

  // the feed got shorter (on-screen keyboard, a taller input box): keep the last message in view
  const loaded = Boolean(session);
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => {
      if (stick.current) el.scrollTop = el.scrollHeight;
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, [loaded, mobileTab]);

  // a new panel from the agent: show it right away on phone
  useEffect(() => {
    setMobileTab(pane ? 'pane' : 'chat');
  }, [pane?.at]);
  const [retrying, setRetrying] = useState(false);

  if (!session) {
    return (
      <div className="flex h-full flex-col">
        {onBack ? <PanelHeader title="…" onBack={onBack} /> : <TopBar title="…" back={backTo} />}
        <div className="flex flex-1 items-center justify-center">
          <Spinner />
        </div>
      </div>
    );
  }

  const busy = session.status === 'running' || session.status === 'waiting';
  // the last message got no successful answer (error, Stop, hub restart, no reply): offer to resend it
  const lastUser = [...events].reverse().find((e): e is Extract<HubEvent, { kind: 'user' }> => e.kind === 'user');
  const answered = lastUser ? events.some((e) => e.kind === 'result' && e.ok && e.seq > lastUser.seq) : true;
  const retry = !busy && lastUser && !answered ? lastUser : null;
  const resend = async () => {
    if (!retry) return;
    setRetrying(true);
    setError(null);
    try {
      await api.send(sessionId, retry.text, retry.attachments);
      stick.current = true;
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setRetrying(false);
    }
  };
  const pending = events.filter((e): e is Extract<HubEvent, { kind: 'approval' }> => e.kind === 'approval' && e.status === 'pending');
  // paths in tool cards are relative to the project or chat folder
  root = root ?? session.cwd ?? undefined;

  const send = async (text: string, files: PendingFile[]) => {
    try {
      setError(null);
      await sendWithFiles(sessionId, text, files);
      stick.current = true;
      setMobileTab('chat');
      return true;
    } catch (e) {
      setError((e as Error).message);
      return false;
    }
  };

  const closePane = () => {
    setPane(null);
    void api.closePane(sessionId);
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      {onBack ? (
        <PanelHeader
          title={session.title}
          onBack={onBack}
          actions={
            <IconButton label={t('session.settings')} onClick={() => setSettings(true)} className="size-7">
              <Settings2 className="size-4" />
            </IconButton>
          }
        />
      ) : (
        <TopBar
          title={session.title}
          subtitle={
            <span className="inline-flex items-center gap-1.5">
              <AgentIcon kind={session.agent.kind} className="size-3" />
              {agentLabel(session.agent)}
              {` · ${permissionLabel(session.agent.permissionMode ?? 'ask')}`}
            </span>
          }
          back={backTo}
          actions={
            <IconButton label={t('session.settings')} onClick={() => setSettings(true)}>
              <Settings2 className="size-4" />
            </IconButton>
          }
        />
      )}
      {pane ? (
        <div className={`flex shrink-0 gap-1 border-b border-line bg-surface p-1 ${wide ? 'lg:hidden' : ''}`}>
          {(['chat', 'pane'] as const).map((tab) => (
            <button
              key={tab}
              type="button"
              onClick={() => setMobileTab(tab)}
              className={`flex-1 rounded-lg py-1.5 text-sm ${mobileTab === tab ? 'bg-sunken font-medium text-fg' : 'text-muted'}`}
            >
              {tab === 'chat' ? t('pane.chat') : pane.title || t('pane.panel')}
            </button>
          ))}
        </div>
      ) : null}
      <div className="flex min-h-0 flex-1">
        <div className={`min-h-0 min-w-0 flex-1 flex-col ${pane && mobileTab === 'pane' ? (wide ? 'hidden lg:flex' : 'hidden') : 'flex'}`}>
          <div
            ref={scrollRef}
            onScroll={(e) => {
              const el = e.currentTarget;
              stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
            }}
            className="min-h-0 flex-1 overflow-y-auto px-4 pt-4 pb-6"
          >
            <div className="mx-auto max-w-3xl space-y-2.5">
              {events.map((ev) =>
                ev.kind === 'approval' && ev.status === 'pending' ? (
                  <ApprovalCard
                    key={ev.uid}
                    ev={ev}
                    root={root}
                    onDecide={async (d) => {
                      try {
                        await api.approve(sessionId, ev.requestId, d);
                        // the answer comes once the hub change is made: open panels read it again
                        if (ev.hub && d.decision === 'allow') hubChanged();
                      } catch (e) {
                        setError((e as Error).message);
                      }
                    }}
                  />
                ) : (
                  <EventItem key={ev.uid} ev={ev} root={root} sessionId={sessionId} />
                ),
              )}
              {retry ? (
                <div className="flex flex-wrap items-center gap-2 text-xs text-muted">
                  <span className="min-w-0 flex-1">{t('session.noAnswer')}</span>
                  <Button size="sm" variant="ghost" onClick={() => pushDraft(draftKey, retry.text)} title={t('session.editHint')}>
                    <Pencil className="size-3.5" /> {t('session.edit')}
                  </Button>
                  <Button size="sm" loading={retrying} onClick={() => void resend()}>
                    <RotateCcw className="size-3.5" /> {t('session.retry')}
                  </Button>
                </div>
              ) : null}
              <ErrorLine error={error} />
            </div>
          </div>
          {pending.length > 0 ? (
            <div className="shrink-0 border-t border-line bg-warn/10 px-4 py-1.5 text-center text-sm text-warn">
              <StatusBadge status="waiting" /> — {t('session.answerAbove')}
            </div>
          ) : null}
          {session.archivedAt ? (
            <div className="flex shrink-0 flex-wrap items-center gap-2 border-t border-line bg-sunken px-4 py-1.5 text-sm">
              <Archive className="size-3.5 shrink-0 text-muted" />
              <span className="min-w-0 flex-1 text-muted">{t('archive.banner')}</span>
              <Button size="sm" onClick={() => api.restoreSession(sessionId).then(setSession, (e: Error) => setError(e.message))}>
                <ArchiveRestore className="size-3.5" /> {t('archive.restore')}
              </Button>
            </div>
          ) : null}
          {!session.projectId && !session.groupId ? <ConvertBanner sessionId={sessionId} status={session.status} /> : null}
          <Composer
            onSend={send}
            onStop={() => void api.stop(sessionId)}
            busy={busy}
            autoFocus
            draftKey={draftKey}
            quick
            placeholder={busy ? t('session.placeholderBusy') : t('session.placeholderReply')}
            toolbar={<AgentChip agent={session.agent} onClick={() => setSettings(true)} />}
          />
        </div>
        {pane ? (
          <div className={`min-h-0 w-full flex-col border-l border-line ${wide ? 'lg:flex lg:w-[48%]' : ''} ${mobileTab === 'pane' ? 'flex' : 'hidden'}`}>
            <PaneView sessionId={sessionId} projectId={session.projectId} pane={pane} onClose={closePane} />
          </div>
        ) : null}
      </div>
      <SessionSettings
        open={settings}
        onClose={() => setSettings(false)}
        session={session}
        onSaved={setSession}
        onDeleted={() => (onBack ? onBack() : nav(backTo, { replace: true }))}
      />
    </div>
  );
}

function SessionSettings({
  open,
  onClose,
  session,
  onSaved,
  onDeleted,
}: {
  open: boolean;
  onClose: () => void;
  session: NonNullable<ReturnType<typeof useSessionStream>['session']>;
  onSaved: (s: typeof session) => void;
  onDeleted: () => void;
}) {
  const [title, setTitle] = useState(session.title);
  const [agent, setAgent] = useState(session.agent);

  useEffect(() => {
    if (open) {
      setTitle(session.title);
      setAgent(session.agent);
      setError(null);
    }
  }, [open, session]);

  const { run: save, busy, error, setError } = useAction(async () => {
    onSaved(await api.updateSession(session.id, { title, agent: { model: agent.model, permissionMode: agent.permissionMode } }));
    onClose();
  });

  const remove = async () => {
    const ok = await askDeleteSession(session, t('session.deleteConfirm'));
    if (!ok) return;
    await api.deleteSession(session.id, ok.folder);
    onDeleted();
  };
  // to the archive and back: the session stays open
  const toggleArchive = async () => {
    try {
      onSaved(await (session.archivedAt ? api.restoreSession(session.id) : api.archiveSession(session.id)));
      onClose();
    } catch (e) {
      setError((e as Error).message);
    }
  };

  return (
    <Sheet
      open={open}
      onClose={onClose}
      title={t('session.settingsTitle')}
      footer={
        <>
          <Button variant="danger" onClick={remove} title={t('common.delete')} aria-label={t('common.delete')}>
            <Trash2 className="size-4" />
          </Button>
          <Button
            onClick={() => void toggleArchive()}
            title={session.archivedAt ? t('archive.restore') : t('archive.move')}
            aria-label={session.archivedAt ? t('archive.restore') : t('archive.move')}
          >
            {session.archivedAt ? <ArchiveRestore className="size-4" /> : <Archive className="size-4" />}
          </Button>
          <Button className="flex-1" variant="primary" loading={busy} onClick={save}>
            {t('common.save')}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <Field label={t('session.title')}>
          <input className={inputCls} value={title} onChange={(e) => setTitle(e.target.value)} />
        </Field>
        <div className="rounded-lg bg-sunken px-3 py-2 text-sm text-muted">
          {t('session.agentLocked', { agent: agentLabel(session.agent) })}
        </div>
        <AgentPicker value={agent} onChange={setAgent} lockKind />
        <ErrorLine error={error} />
      </div>
    </Sheet>
  );
}
