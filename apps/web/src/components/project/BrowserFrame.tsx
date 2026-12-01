import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useNavigate } from 'react-router';
import {
  ArrowLeft,
  ArrowRight,
  ExternalLink,
  Fullscreen,
  Maximize2,
  Minimize2,
  Monitor,
  MousePointerClick,
  QrCode,
  RotateCcw,
  RotateCw,
  Smartphone,
  SquareTerminal,
  Tablet,
} from 'lucide-react';
import { api } from '../../lib/api';
import { setAskDraft } from '../../lib/askDraft';
import { emptyLogs, markSeen, unseenErrors } from '../../lib/previewLogs';
import { logsDraft, pickDraft } from '../../lib/previewDrafts';
import { parseFrameMessage, typedPath } from '../../lib/previewMessages';
import { deviceSize, type Device } from '../../lib/previewDevice';
import { t } from '../../i18n';
import { IconButton, Spinner } from '../ui';
import { useLocalStorage } from '../../lib/hooks';
import { useDeviceScale, usePreviewLogs, usePreviewReach } from './browserHooks';
import { ConsoleDrawer, QrSheet, SendToAgent, Unreachable } from './browserPanels';

const LOOPBACK = ['localhost', '127.0.0.1', '[::1]', '::1'];

/**
 * The app being built, in a small browser: address bar with back / forward, device sizes,
 * console with what the page reported (errors, failed requests — also from the agent's own
 * browser), "pick an element" and "send to agent", a QR code for a real phone, full screen.
 * Talks to the page through the helper the preview proxy injects (another origin: only
 * postMessage gets through). One instance per preview port: the caller keys it by the port, so
 * another target starts from a clean state.
 */
export function BrowserFrame({ projectId, previewPort, appPort, toolbar }: { projectId: string; previewPort: number; appPort: number; toolbar?: ReactNode }) {
  const navigate = useNavigate();
  const origin = `${window.location.protocol}//${window.location.hostname}:${previewPort}`;
  // the address the agent knows the app by (its preview tools route it through the proxy themselves)
  const appOrigin = `http://localhost:${appPort}`;
  const frame = useRef<HTMLIFrameElement>(null);
  const area = useRef<HTMLDivElement>(null);
  const [src, setSrc] = useState('/');
  const [nonce, setNonce] = useState(0);
  const [path, setPath] = useState('/');
  const [draft, setDraft] = useState('/');
  const [device, setDevice] = useLocalStorage<Device>('hub.preview.device', 'fill');
  const [rotated, setRotated] = useState(false);
  const [full, setFull] = useState(false);
  const [picking, setPicking] = useState(false);
  const [helper, setHelper] = useState(false);
  const [consoleOpen, setConsoleOpen] = useState(false);
  const [qr, setQr] = useState(false);
  const [send, setSend] = useState<string | null>(null);
  const { reach, retry } = usePreviewReach(projectId, appPort, origin);

  // the page's messages: only from our frame and its origin, each checked (lib/previewMessages)
  const pickingRef = useRef(picking);
  pickingRef.current = picking;
  useEffect(() => {
    const onMessage = (e: MessageEvent) => {
      const m = parseFrameMessage(e.data, { fromFrame: e.source === frame.current?.contentWindow, origin: e.origin, expectedOrigin: origin, picking: pickingRef.current });
      if (!m) return;
      if (m.type === 'ready') {
        // a new document: its picker is off, whatever the old one was doing
        setHelper(true);
        setPicking(false);
      } else if (m.type === 'location') {
        setPath(m.path);
        setDraft(m.path);
      } else if (m.type === 'pick') {
        setPicking(false);
        const p = m.element;
        setSend(pickDraft(p, t('preview.pickIntro', { url: appOrigin + p.path, width: p.viewport.width, height: p.viewport.height }), t('preview.untrusted')));
      } else setPicking(false);
    };
    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [origin, appOrigin]);

  // what the page reported, polled while the frame is shown
  const { log, logRef, updateLog } = usePreviewLogs(projectId, previewPort);

  // fit a device frame into the area
  const size = deviceSize(device, rotated);
  const scale = useDeviceScale(area, size, full, consoleOpen);

  useEffect(() => {
    if (!full) return;
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && !send && setFull(false);
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [full, send]);

  const post = (type: string) => frame.current?.contentWindow?.postMessage({ hubness: 1, type }, origin);
  // reload where the page is now (it may have navigated inside the frame)
  const load = (next: string) => {
    setSrc(next);
    // the new document starts without a helper and without a picker
    setHelper(false);
    setPicking(false);
    setNonce((n) => n + 1);
  };
  const reload = () => load(path);
  const go = (p: string) => {
    const next = typedPath(p);
    setPath(next);
    setDraft(next);
    load(next);
  };
  const togglePick = () => {
    post(picking ? 'pick-cancel' : 'pick');
    setPicking(!picking);
  };

  const unseen = unseenErrors(log, consoleOpen);
  // opening and closing are both "looked at": what was on screen is not new afterwards
  const showConsole = (open: boolean) => {
    setConsoleOpen(open);
    updateLog(markSeen(logRef.current));
  };
  const remote = !LOOPBACK.includes(window.location.hostname);

  return (
    <div className={full ? 'ui-solid inset-app pt-safe fixed z-40 flex flex-col bg-bg' : 'flex min-h-0 flex-1 flex-col'}>
      <div className="flex shrink-0 flex-wrap items-center gap-1 border-b border-line px-1.5 py-1">
        {toolbar}
        <IconButton label={t('preview.back')} onClick={() => post('back')} disabled={!helper} className="size-7">
          <ArrowLeft className="size-3.5" />
        </IconButton>
        <IconButton label={t('preview.forward')} onClick={() => post('forward')} disabled={!helper} className="size-7">
          <ArrowRight className="size-3.5" />
        </IconButton>
        <IconButton label={t('preview.reload')} onClick={reload} className="size-7">
          <RotateCw className="size-3.5" />
        </IconButton>
        <form
          className="flex min-w-32 flex-1 items-center border border-line bg-bg px-2"
          onSubmit={(e) => {
            e.preventDefault();
            go(draft);
          }}
        >
          <input value={draft} onChange={(e) => setDraft(e.target.value)} className="min-w-0 flex-1 bg-transparent px-1 py-0.5 font-mono text-[12.5px] outline-none" spellCheck={false} autoCapitalize="off" aria-label={t('preview.address')} />
        </form>
        <div className="flex items-center gap-0.5">
          {(
            [
              ['fill', Maximize2, t('preview.deviceFill')],
              ['phone', Smartphone, t('preview.devicePhone')],
              ['tablet', Tablet, t('preview.deviceTablet')],
              ['laptop', Monitor, t('preview.deviceLaptop')],
            ] as const
          ).map(([id, Icon, label]) => (
            <IconButton key={id} label={label} onClick={() => setDevice(id)} className={`size-7 ${device === id ? 'bg-sunken text-accent' : ''}`}>
              <Icon className="size-3.5" />
            </IconButton>
          ))}
          {device !== 'fill' ? (
            <IconButton label={t('preview.rotate')} onClick={() => setRotated(!rotated)} className="size-7">
              <RotateCcw className="size-3.5" />
            </IconButton>
          ) : null}
        </div>
        <IconButton label={t('preview.pick')} onClick={togglePick} disabled={!helper} className={`size-7 ${picking ? 'bg-accent text-accent-fg hover:bg-accent hover:text-accent-fg' : ''}`}>
          <MousePointerClick className="size-3.5" />
        </IconButton>
        <IconButton label={t('preview.console')} onClick={() => showConsole(!consoleOpen)} className={`relative size-7 ${consoleOpen ? 'bg-sunken text-accent' : ''}`}>
          <SquareTerminal className="size-3.5" />
          {unseen > 0 ? <span className="absolute -top-0.5 -right-0.5 min-w-4 rounded-full bg-danger px-1 text-[10px] leading-4 font-semibold text-white">{unseen > 99 ? '99+' : unseen}</span> : null}
        </IconButton>
        <IconButton label={t('preview.qr')} onClick={() => setQr(true)} className="size-7">
          <QrCode className="size-3.5" />
        </IconButton>
        <a href={origin + path} target="_blank" rel="noopener" title={t('preview.newTab')} className="ui-icon inline-flex size-7 items-center justify-center text-muted hover:bg-sunken hover:text-fg">
          <ExternalLink className="size-3.5" />
        </a>
        <IconButton label={full ? t('preview.exitFull') : t('preview.full')} onClick={() => setFull(!full)} className="size-7">
          {full ? <Minimize2 className="size-3.5" /> : <Fullscreen className="size-3.5" />}
        </IconButton>
      </div>
      {picking ? <div className="shrink-0 bg-accent/15 px-3 py-1 text-xs text-accent">{t('preview.pickHint')}</div> : null}

      <div ref={area} className={`relative min-h-0 flex-1 overflow-hidden ${size ? 'flex items-start justify-center bg-sunken p-2' : ''}`}>
        {reach === 'no' ? (
          <Unreachable previewPort={previewPort} onRetry={retry} />
        ) : reach === 'checking' ? (
          // the frame waits for the port: a page that failed to load would stay blank
          <div className="flex h-full w-full items-center justify-center">
            <Spinner />
          </div>
        ) : (
          <>
            {/* one element in both modes: switching devices keeps the page where it is */}
            <div style={size ? { width: size[0]! * scale, height: size[1]! * scale } : undefined} className={size ? 'shrink-0' : 'h-full w-full'}>
              <iframe
                ref={frame}
                key={nonce}
                src={origin + src}
                title={t('preview.title')}
                // the helper in the page talks only to a parent that greets it from the hub
                onLoad={() => post('hello')}
                style={size ? { width: size[0], height: size[1], transform: `scale(${scale})`, transformOrigin: '0 0' } : undefined}
                className={size ? 'rounded-md border border-line bg-white shadow-lg' : 'h-full w-full bg-white'}
              />
            </div>
          </>
        )}
        {size && reach === 'ok' ? <div className="absolute right-2 bottom-1 font-mono text-[10px] text-muted">{`${size[0]}×${size[1]}${scale < 1 ? ` · ${Math.round(scale * 100)}%` : ''}`}</div> : null}
      </div>

      {consoleOpen ? (
        <ConsoleDrawer
          logs={log.logs}
          onClose={() => showConsole(false)}
          onClear={() => {
            // from the start again: the server answers with what is left (nothing), then the new ones
            updateLog(emptyLogs());
            void api.clearPreviewLogs(projectId, previewPort).catch(() => {});
          }}
          onAsk={() => setSend(logsDraft(log.logs, t('preview.logsIntro', { url: appOrigin + path }), t('preview.untrusted')))}
        />
      ) : null}

      {qr ? <QrSheet url={origin + path} remote={remote} onClose={() => setQr(false)} /> : null}
      {send !== null ? (
        <SendToAgent
          projectId={projectId}
          initial={send}
          onClose={() => setSend(null)}
          onNewChat={(text) => {
            setAskDraft(text, projectId);
            navigate('/');
          }}
        />
      ) : null}
    </div>
  );
}
