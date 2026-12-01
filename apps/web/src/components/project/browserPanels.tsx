import { useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router';
import { Bot, Copy, RotateCw, Trash2, X } from 'lucide-react';
import type { PreviewLog, Session } from '@hubness/shared';
import { api } from '../../lib/api';
import { useAction } from '../../lib/query';
import { qrSvgPath } from '../../lib/qr';
import { isError } from '../../lib/previewLogs';
import { tailscaleOperatorCommand } from '../../lib/previewState';
import { copyText } from '../../lib/clipboard';
import { t } from '../../i18n';
import { Button, ErrorLine, IconButton, Sheet } from '../ui';
import { Select } from '../Select';

/** Panels of the Preview browser (BrowserFrame): unreachable port, console, QR code, "send to agent". */

/**
 * The browser can't open the preview port: said in words, with what to do (a blank frame
 * explains nothing). Typical when the hub is opened through Tailscale Serve or a reverse
 * proxy that passes only the hub's own port.
 */
export function Unreachable({ previewPort, onRetry }: { previewPort: number; onRetry: () => void }) {
  const { hostname } = window.location;
  const command = tailscaleOperatorCommand(hostname);
  const [copied, setCopied] = useState(false);
  return (
    <div className="flex h-full w-full flex-col items-center justify-center gap-3 overflow-auto p-6 text-center">
      <p className="text-sm font-medium">{t('preview.unreachable', { host: hostname, port: previewPort })}</p>
      <p className="max-w-md text-xs text-muted">{t('preview.unreachableWhy', { port: previewPort })}</p>
      {command ? (
        <div className="flex max-w-full flex-col items-center gap-1.5">
          <p className="text-xs text-muted">{t('preview.unreachableTailscale')}</p>
          <code className="max-w-full border border-line bg-sunken px-2 py-1 font-mono text-[11.5px] break-all select-all">{command}</code>
          <Button
            size="sm"
            onClick={() =>
              void copyText(command).then((ok) => {
                setCopied(ok);
                setTimeout(() => setCopied(false), 2000);
              })
            }
          >
            <Copy className="size-3.5" />
            {copied ? t('harness.copied') : t('harness.copy')}
          </Button>
        </div>
      ) : null}
      <Button size="sm" onClick={onRetry}>
        <RotateCw className="size-3.5" />
        {t('common.retry')}
      </Button>
    </div>
  );
}

const LEVEL: Record<PreviewLog['level'], string> = { error: 'text-danger', network: 'text-warn', warn: 'text-warn', log: 'text-muted' };

export function ConsoleDrawer({ logs, onClose, onClear, onAsk }: { logs: PreviewLog[]; onClose: () => void; onClear: () => void; onAsk: () => void }) {
  const [onlyErrors, setOnlyErrors] = useState(false);
  const list = onlyErrors ? logs.filter(isError) : logs;
  const end = useRef<HTMLDivElement>(null);
  // braces matter: newer browsers return a Promise from scrollIntoView, and an effect that
  // returns anything but a function breaks React on the next update
  useEffect(() => {
    void end.current?.scrollIntoView({ block: 'end' });
  }, [list.length]);
  return (
    <div className="flex h-[38%] min-h-32 shrink-0 flex-col border-t border-line bg-surface">
      <div className="flex shrink-0 items-center gap-1.5 border-b border-line/60 px-2 py-1">
        <span className="text-xs font-medium">{t('preview.console')}</span>
        <button type="button" onClick={() => setOnlyErrors(!onlyErrors)} className={`rounded-md px-1.5 py-0.5 text-[11px] ${onlyErrors ? 'bg-sunken text-fg' : 'text-muted hover:text-fg'}`}>
          {t('preview.onlyErrors')}
        </button>
        <span className="flex-1" />
        <Button size="sm" onClick={onAsk} disabled={!logs.length}>
          <Bot className="size-3.5" />
          {t('preview.askAgent')}
        </Button>
        <IconButton label={t('preview.clear')} onClick={onClear} className="size-7">
          <Trash2 className="size-3.5" />
        </IconButton>
        <IconButton label={t('common.close')} onClick={onClose} className="size-7">
          <X className="size-3.5" />
        </IconButton>
      </div>
      <div className="min-h-0 flex-1 overflow-auto font-mono text-[11.5px]">
        {list.length ? (
          list.map((l) => (
            <div key={`${l.source}${l.seq}`} className="flex gap-2 border-b border-line/40 px-2 py-0.5">
              <span className={`w-14 shrink-0 ${LEVEL[l.level]}`}>{l.level}</span>
              {l.source === 'agent' ? <span className="shrink-0 rounded bg-accent/15 px-1 text-[10px] text-accent">{t('preview.fromAgent')}</span> : null}
              <span className="min-w-0 flex-1 break-all whitespace-pre-wrap">{l.text}</span>
            </div>
          ))
        ) : (
          <div className="p-3 font-sans text-xs text-muted">{t('preview.noLogs')}</div>
        )}
        <div ref={end} />
      </div>
    </div>
  );
}

export function QrSheet({ url, remote, onClose }: { url: string; remote: boolean; onClose: () => void }) {
  const q = useMemo(() => {
    try {
      return qrSvgPath(url);
    } catch {
      return null;
    }
  }, [url]);
  return (
    <Sheet open onClose={onClose} title={t('preview.qr')}>
      <div className="flex flex-col items-center gap-3 text-center">
        {q ? (
          <svg viewBox={`0 0 ${q.size} ${q.size}`} className="size-64 rounded-lg bg-white" shapeRendering="crispEdges" role="img" aria-label={url}>
            <path d={q.d} fill="#000" />
          </svg>
        ) : (
          <p className="text-sm text-warn">{t('preview.qrTooLong')}</p>
        )}
        <code className="font-mono text-xs break-all">{url}</code>
        <p className="text-xs text-muted">{remote ? t('preview.qrHint') : t('preview.qrLocal')}</p>
      </div>
    </Sheet>
  );
}

/** The draft, and where it goes: a session of this project, or a new chat. */
export function SendToAgent({ projectId, initial, onClose, onNewChat }: { projectId: string; initial: string; onClose: () => void; onNewChat: (text: string) => void }) {
  const navigate = useNavigate();
  const [text, setText] = useState(initial);
  const [sessions, setSessions] = useState<Session[] | null>(null);
  // null until the user picks (or the sessions arrive): then the newest session
  const [picked, setPicked] = useState<string | null>(null);
  const ref = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    let stale = false;
    api.sessions({ projectId }).then(
      (list) => !stale && setSessions([...list].sort((a, b) => b.updatedAt.localeCompare(a.updatedAt)).slice(0, 15)),
      () => !stale && setSessions([]),
    );
    requestAnimationFrame(() => {
      const el = ref.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(el.value.length, el.value.length);
      el.scrollTop = el.scrollHeight;
    });
    return () => {
      stale = true;
    };
  }, [projectId]);
  const target = picked ?? sessions?.[0]?.id ?? 'new';

  const { run: send, busy, error } = useAction(async (sessionId: string) => {
    await api.send(sessionId, text);
    onClose();
    navigate(`/projects/${projectId}/s/${sessionId}`);
  });
  const submit = () => (target === 'new' ? onNewChat(text) : send(target));

  return (
    <Sheet
      open
      onClose={onClose}
      title={t('preview.sendTitle')}
      wide
      footer={
        <>
          <Select
            size="sm"
            value={target}
            onChange={setPicked}
            className="max-w-64 min-w-0 flex-1"
            options={[{ value: 'new', label: t('preview.newChat') }, ...(sessions ?? []).map((s) => ({ value: s.id, label: s.title || s.id.slice(0, 8) }))]}
          />
          <span className="flex-1" />
          <Button onClick={onClose}>{t('common.cancel')}</Button>
          <Button variant="primary" loading={busy} disabled={!text.trim()} onClick={() => void submit()}>
            {target === 'new' ? t('preview.toNewChat') : t('preview.send')}
          </Button>
        </>
      }
    >
      <textarea
        ref={ref}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => (e.metaKey || e.ctrlKey) && e.key === 'Enter' && text.trim() && void submit()}
        className="ui-input min-h-64 w-full border border-line bg-bg p-2.5 font-mono text-[12.5px] outline-none focus:border-accent"
        placeholder={t('preview.sendPlaceholder')}
      />
      <p className="mt-1 text-xs text-muted">{t('preview.sendHint')}</p>
      <ErrorLine error={error} />
    </Sheet>
  );
}
