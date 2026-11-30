import { useEffect, useRef, useState, type RefObject } from 'react';
import { api } from '../../lib/api';
import { emptyLogs, mergeLogs, type LogState } from '../../lib/previewLogs';
import { fitScale } from '../../lib/previewDevice';
import { reachable } from '../../lib/previewState';

/**
 * Can the browser open the preview port at all? (a proxy in front of the hub may not pass it.)
 * `retry` checks again — after asking the hub for the preview once more: behind Tailscale Serve
 * that is when it tries to open the port again.
 */
export function usePreviewReach(projectId: string, appPort: number, origin: string) {
  const [reach, setReach] = useState<'checking' | 'ok' | 'no'>('checking');
  const [probe, setProbe] = useState(0);
  useEffect(() => {
    let stale = false;
    void (probe ? api.previewPort(projectId, appPort).catch(() => {}) : Promise.resolve())
      .then(() => reachable(origin))
      .then((ok) => {
        if (!stale) setReach(ok ? 'ok' : 'no');
      });
    return () => {
      stale = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [origin, probe]);
  const retry = () => {
    setReach('checking');
    setProbe((n) => n + 1);
  };
  return { reach, retry };
}

/**
 * The preview console: what the page reported, polled every 1.5 s while the frame is shown,
 * one request at a time. `logRef` is what the poll reads — its cursor must follow a Clear at
 * once, so every change goes through `updateLog`.
 */
export function usePreviewLogs(projectId: string, previewPort: number) {
  const [log, setLog] = useState<LogState>(emptyLogs);
  const logRef = useRef(log);
  const updateLog = (next: LogState) => {
    logRef.current = next;
    setLog(next);
  };
  useEffect(() => {
    let stop = false;
    let busy = false;
    const tick = () => {
      // one request at a time: a slow answer must not be asked for twice
      if (busy) return;
      busy = true;
      api
        .previewLogs(projectId, previewPort, logRef.current.since)
        .then(
          (r) => {
            if (!stop) updateLog(mergeLogs(logRef.current, r.logs));
          },
          () => {},
        )
        .finally(() => (busy = false));
    };
    tick();
    const id = setInterval(tick, 1500);
    return () => {
      stop = true;
      clearInterval(id);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectId, previewPort]);
  return { log, logRef, updateLog };
}

/**
 * Scale of a device frame fitted into the area, kept up to date as the area resizes; 1 when
 * the page fills the area. Full screen and the console change the area too.
 */
export function useDeviceScale(area: RefObject<HTMLDivElement | null>, size: [number, number] | null, full: boolean, consoleOpen: boolean) {
  const [scale, setScale] = useState(1);
  useEffect(() => {
    const el = area.current;
    if (!el || !size) return setScale(1);
    const fit = () => setScale(fitScale(el.clientWidth, el.clientHeight, size));
    fit();
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    return () => ro.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [size?.[0], size?.[1], full, consoleOpen]);
  return scale;
}
