import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useSearchParams } from 'react-router';
import type { GitStatus, Session } from '@hubness/shared';
import { api } from '../../lib/api';
import type { SessionScope } from '../../lib/hooks';
import type { Repo } from '../../lib/repo';
import { lastSessionKey, pushDraft, type AskApi } from '../../lib/ask';
import * as L from '../../lib/layout';
import type { WorkbenchApi } from '../../lib/workbench';
import { useFileChanges, useFileWatch } from '../../lib/fileWatch';
import { useKeyActions, type KeyAction } from '../../lib/keys';
import {
  askSessionIds,
  clampSideWidth,
  draftRef,
  lostDirtyFiles,
  openToolsKey,
  opensEditor,
  stepGroupId,
  stepTabKey,
  tabParams,
  urlSig,
  urlTarget,
  withDirty,
  workspaceShortcut,
  type MobileView,
  type SideView,
} from '../../lib/workspace';
import { t } from '../../i18n';
import { discardDraft, saveDraft } from '../FileViewer';
import { choiceDialog, confirmDialog } from '../Confirm';
import { ptySize } from '../project/shell';

/**
 * The workbench's state, one job per hook: the layout (persisted, synced with the URL,
 * guarded against losing unsaved edits), shell tabs, the API panels open tabs through,
 * "ask the agent", keyboard, and dragging the side bar and group dividers.
 */

type SetLayout = (u: L.Layout | ((l: L.Layout) => L.Layout)) => void;

/**
 * git status of each repository: refreshed on changes on disk (the workbench's file stream is
 * opened here) and every 10 s as a fallback.
 */
export function useGitByRepo(repos: Repo[]) {
  const key = repos.map((r) => r.id).join(',');
  const [git, setGit] = useState<Record<string, GitStatus | null>>({});
  const refresh = useCallback(() => {
    for (const r of repos) api.gitStatus(r.id).then((g) => setGit((m) => ({ ...m, [r.id]: g })), () => setGit((m) => ({ ...m, [r.id]: null })));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  useEffect(() => {
    setGit({});
    refresh();
    const timer = setInterval(refresh, 10_000);
    return () => clearInterval(timer);
  }, [refresh]);
  useFileWatch(repos.map((r) => r.id));
  const soon = useRef<ReturnType<typeof setTimeout> | null>(null);
  useFileChanges(() => {
    soon.current ??= setTimeout(() => {
      soon.current = null;
      refresh();
    }, 300);
  });
  useEffect(() => () => void (soon.current && clearTimeout(soon.current)), []);
  return { git, refresh };
}

const DESKTOP = '(min-width: 1024px)';

/** Re-render when the window width crosses the desktop/phone boundary. */
export function useDesktop() {
  const [desk, setDesk] = useState(() => window.matchMedia(DESKTOP).matches);
  useEffect(() => {
    const m = window.matchMedia(DESKTOP);
    const fn = () => setDesk(m.matches);
    m.addEventListener('change', fn);
    return () => m.removeEventListener('change', fn);
  }, []);
  return desk;
}

const readLayout = (key: string): L.Layout | null => {
  try {
    return JSON.parse(localStorage.getItem(`hub.layout.${key}`) ?? 'null') as L.Layout | null;
  } catch {
    return null;
  }
};

function fromUrl(l: L.Layout, p: URLSearchParams, repos: Repo[], tools: Set<string>): L.Layout {
  const ref = urlTarget(p, repos, tools);
  return ref ? L.open(l, ref) : l;
}

/** The project's remembered layout (its shells are not restored: they get tabs from the server), then the URL's tab. */
const restoreLayout = (storageKey: string, p: URLSearchParams, repos: Repo[], tools: Set<string>) =>
  fromUrl(L.closeKey(L.sanitize(readLayout(storageKey), tools, { restore: true }), 't:shell'), p, repos, tools);

/**
 * The layout of editor groups and tabs: remembered per project, the focused tab mirrored in
 * the URL (links, the Run button and "ask the agent" open tabs through it), the phone's
 * current view, and the file tabs with unsaved edits.
 */
export function useWorkspaceLayout({ storageKey, repos, toolIds, onOpenTools }: { storageKey: string; repos: Repo[]; toolIds: Set<string>; onOpenTools?: (ids: string[]) => void }) {
  const [params, setParams] = useSearchParams();
  const [layout, setLayoutRaw] = useState<L.Layout>(() => restoreLayout(storageKey, params, repos, toolIds));
  const [mobileView, setMobileView] = useState<MobileView>(() => (opensEditor(params) ? 'editor' : 'files'));
  const [dirty, setDirty] = useState<Set<string>>(() => new Set());
  /**
   * Every layout change goes through here: a file tab with unsaved edits that would leave the
   * layout entirely (closed, not moved; its copy in another group keeps it open) asks first —
   * Save / Discard / Cancel. Cancel or a failed save keeps everything as it was.
   */
  const layoutRef = useRef(layout);
  layoutRef.current = layout;
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  const setLayout: SetLayout = useCallback((u) => {
    const fn = typeof u === 'function' ? u : () => u;
    const lost = lostDirtyFiles(layoutRef.current, fn(layoutRef.current), dirtyRef.current);
    if (!lost.size) return setLayoutRaw(fn);
    void (async () => {
      for (const ref of lost.values()) {
        const name = ref.path.split('/').pop() ?? ref.path;
        const choice = await choiceDialog({
          title: t('files.closeDirtyTitle'),
          message: t('files.closeDirty', { name }),
          choices: [
            { id: 'discard', label: t('files.dontSave'), variant: 'danger' },
            { id: 'save', label: t('common.save'), variant: 'primary' },
          ],
        });
        if (!choice) return;
        if (choice === 'discard') discardDraft(ref.repo, ref.path);
        else {
          const err = await saveDraft(ref.repo, ref.path);
          if (err) return void (await confirmDialog({ title: t('files.closeDirtyTitle'), message: err }));
        }
      }
      setLayoutRaw(fn);
    })();
  }, []);
  const setDirtyKey = useCallback((key: string, d: boolean) => setDirty((s) => withDirty(s, key, d)), []);

  // the project changed (route reused): reload its layout
  const loadedFor = useRef(storageKey);
  useEffect(() => {
    if (loadedFor.current === storageKey) return;
    loadedFor.current = storageKey;
    setLayoutRaw(restoreLayout(storageKey, params, repos, toolIds));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [storageKey]);
  // tools may disappear (e.g. Run is only for normal projects)
  useEffect(() => setLayout((l) => L.sanitize(l, toolIds)), [toolIds]);
  useEffect(() => {
    try {
      localStorage.setItem(`hub.layout.${storageKey}`, JSON.stringify(layout));
    } catch {}
  }, [layout, storageKey]);

  const focused = L.focusedGroup(layout);
  const current = L.activeTab(focused);

  // URL → layout (links, the Run button, "ask the agent"); layout → URL (the focused tab)
  const written = useRef(urlSig(params));
  const sig = urlSig(params);
  useEffect(() => {
    if (sig === written.current) return;
    written.current = sig;
    setLayout((l) => fromUrl(l, params, repos, toolIds));
    if (opensEditor(params)) setMobileView('editor');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sig]);
  useEffect(() => {
    const next = tabParams(params, current?.ref);
    const s = urlSig(next);
    if (s === sig) return;
    written.current = s;
    setParams(next, { replace: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [current?.key]);

  const toolsKey = openToolsKey(layout);
  useEffect(() => {
    onOpenTools?.(toolsKey ? toolsKey.split(',') : []);
  }, [toolsKey, onOpenTools]);

  return { layout, setLayout, focused, current, mobileView, setMobileView, dirty, setDirtyKey };
}

/**
 * Shell tabs: running shells without a tab (opened on another device, or before shells became
 * tabs) get one, so none keeps running out of reach; a shell whose last tab was closed is
 * stopped (copies in other groups keep it alive).
 */
export function useShellTabs(storageKey: string, scope: SessionScope, layout: L.Layout, setLayout: SetLayout) {
  // shell jobs with a tab, as of the last layout
  const shellsOpen = useRef<Set<string> | null>(null);
  // another project's layout: its shells are not "closed tabs"
  const loadedFor = useRef(storageKey);
  useEffect(() => {
    if (loadedFor.current === storageKey) return;
    loadedFor.current = storageKey;
    shellsOpen.current = null;
  }, [storageKey]);

  useEffect(() => {
    let alive = true;
    api.shells(scope).then(
      (list) => {
        if (!alive || !list.length) return;
        setLayout((l) => {
          const have = L.shellIds(l);
          return list.filter((j) => !have.has(j.id)).reduce((acc, j) => L.open(acc, { kind: 'shell', id: j.id, title: j.title }), l);
        });
      },
      () => {},
    );
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [storageKey]);

  useEffect(() => {
    const now = L.shellIds(layout);
    const before = shellsOpen.current;
    shellsOpen.current = now;
    if (!before) return;
    for (const id of before) if (!now.has(id)) void api.jobKill(id).catch(() => {});
  }, [layout]);
}

const rememberSession = (storageKey: string, id: string) => {
  try {
    localStorage.setItem(lastSessionKey(storageKey), JSON.stringify(id));
  } catch {}
};

/** What panels open tabs through (WorkbenchContext): files, tools, sessions; renames and deletes from the tree. */
export function useWorkbenchApi({ storageKey, scope, setLayout, setMobileView }: { storageKey: string; scope: SessionScope; setLayout: SetLayout; setMobileView: (v: MobileView) => void }) {
  return useMemo<WorkbenchApi>(
    () => ({
      openFile: (repo, path, opts) => {
        setLayout((l) => L.open(l, { kind: 'file', repo, path }, opts));
        setMobileView('editor');
      },
      openTool: (id) => {
        setMobileView('editor');
        // Shell: every click is a new shell in its own tab
        if (id === 'shell') {
          void api.shell(scope, { ...ptySize(), fresh: true }).then(
            (job) => setLayout((l) => L.open(l, { kind: 'shell', id: job.id, title: job.title })),
            () => {},
          );
          return;
        }
        setLayout((l) => L.open(l, { kind: 'tool', id }));
      },
      openSession: (id, opts) => {
        if (id !== 'new') rememberSession(storageKey, id);
        setLayout((l) => {
          // already open in a group (e.g. next to the file): show that tab instead of a copy here
          if (id !== 'new' && !opts?.group && !opts?.replace) {
            const key = L.tabKey({ kind: 'session', id });
            const g = l.groups.find((x) => x.active === key) ?? l.groups.find((x) => x.tabs.some((tab) => tab.key === key));
            if (g) return L.activate(l, g.id, key);
          }
          return L.open(l, id === 'new' ? draftRef() : { kind: 'session', id }, opts);
        });
        setMobileView('editor');
      },
      renamed: (repo, from, to) => setLayout((l) => L.renamePath(l, repo, from, to)),
      deleted: (repo, path) => setLayout((l) => L.closePath(l, repo, path)),
    }),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [storageKey],
  );
}

/** A new-session tab became a real session: remember it as the scope's last one and retarget the tab. */
export function sessionCreated(storageKey: string, setLayout: SetLayout, draft: L.TabRef, id: string) {
  rememberSession(storageKey, id);
  setLayout((l) => L.retarget(l, draft, { kind: 'session', id }));
}

/** "Ask the agent" about a selection: a draft in a chosen session (or a new one). */
export function useAskSessions(layout: L.Layout, sessionList: Session[] | undefined, storageKey: string, wb: WorkbenchApi): AskApi {
  const sessions = useMemo(() => {
    const title = (id: string) => sessionList?.find((x) => x.id === id)?.title || t('psessions.new');
    let last: string | null = null;
    try {
      last = JSON.parse(localStorage.getItem(lastSessionKey(storageKey)) ?? 'null');
    } catch {}
    return askSessionIds(layout, sessionList, last).map((id) => ({ id, title: title(id) }));
  }, [layout, sessionList, storageKey]);
  return {
    sessions,
    ask: (text, sid) => {
      if (sid === 'new') {
        // drafts of new sessions share one key, like the Sessions tool always did
        pushDraft(`${storageKey}:new`, text);
        wb.openSession('new');
      } else {
        pushDraft(`${storageKey}:${sid}`, text);
        wb.openSession(sid);
      }
    },
  };
}

interface SideState {
  desktop: boolean;
  sideOpen: boolean;
  setSide: (v: SideView) => void;
  setSideOpen: (open: boolean) => void;
  setMobileView: (v: MobileView) => void;
  /** Bumped to focus the file search box (Ctrl+P) / the search view. */
  setFilesFocus: (fn: (n: number) => number) => void;
  setSearchFocus: (fn: (n: number) => number) => void;
  setLayout: SetLayout;
}

/** Desktop shortcuts (lib/workspace `workspaceShortcut`): not inside a terminal — it needs its own Ctrl keys. */
export function useWorkspaceKeys({ desktop, sideOpen, setSide, setSideOpen, setFilesFocus, setSearchFocus, setLayout }: Omit<SideState, 'setMobileView'>) {
  useEffect(() => {
    if (!desktop) return;
    const onKey = (e: KeyboardEvent) => {
      if ((e.target as Element | null)?.closest?.('.xterm')) return;
      const k = workspaceShortcut(e);
      if (!k) return;
      e.preventDefault();
      if (k.kind === 'goToFile' || k.kind === 'search') {
        setSide(k.kind === 'search' ? 'search' : 'files');
        setSideOpen(true);
        (k.kind === 'search' ? setSearchFocus : setFilesFocus)((n) => n + 1);
      } else if (k.kind === 'side') {
        setSide(k.view);
        setSideOpen(true);
      } else if (k.kind === 'toggleSide') setSideOpen(!sideOpen);
      else if (k.kind === 'split') setLayout((l) => L.split(l, l.focused, k.side));
      else if (k.kind === 'closeTab')
        setLayout((l) => {
          const g = L.focusedGroup(l);
          return g.active ? L.close(l, g.id, g.active) : l;
        });
      else
        setLayout((l) => {
          const id = L.groupOrder(l)[k.index];
          return id ? L.focus(l, id) : l;
        });
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [desktop, sideOpen, setSide, setSideOpen]);
}

/** Leader-key actions of the workbench (see lib/keys.ts): tabs, groups, side views, tools. */
export function useWorkbenchLeaderKeys({
  desktop,
  sideOpen,
  setSide,
  setSideOpen,
  setMobileView,
  setFilesFocus,
  setLayout,
  focused,
  tabName,
  views,
  tools,
  openTool,
}: Omit<SideState, 'setSearchFocus'> & {
  focused: L.Group;
  tabName: (tab: L.Tab) => string;
  views: { id: SideView; label: string; key: string }[];
  tools: { id: string; label: string; key?: string }[];
  openTool: (id: string) => void;
}) {
  const sec = { tabs: t('keys.tabs'), views: t('keys.views'), tools: t('keys.tools') };
  const step = (d: number) =>
    setLayout((l) => {
      const g = L.focusedGroup(l);
      const key = stepTabKey(g, d);
      return key ? L.activate(l, g.id, key) : l;
    });
  const stepGroup = (d: number) =>
    setLayout((l) => {
      const id = stepGroupId(L.groupOrder(l), l.focused, d);
      return id ? L.focus(l, id) : l;
    });
  const actions: KeyAction[] = [
    ...focused.tabs.slice(0, 9).map((tab, i) => ({
      key: String(i + 1),
      label: tabName(tab),
      section: sec.tabs,
      run: () => {
        setLayout((l) => L.activate(l, focused.id, tab.key));
        setMobileView('editor');
      },
    })),
    { key: 'h', label: t('keys.prevTab'), section: sec.tabs, run: () => step(-1) },
    { key: 'l', label: t('keys.nextTab'), section: sec.tabs, run: () => step(1) },
    { key: 'w', label: t('tabs.close'), section: sec.tabs, run: () => setLayout((l) => (L.focusedGroup(l).active ? L.close(l, l.focused, L.focusedGroup(l).active!) : l)) },
    ...(desktop
      ? [
          { key: 's', label: t('tabs.split'), section: sec.tabs, run: () => setLayout((l) => L.split(l, l.focused, 'right')) },
          { key: 'd', label: t('tabs.splitDown'), section: sec.tabs, run: () => setLayout((l) => L.split(l, l.focused, 'down')) },
          { key: '[', label: t('keys.prevGroup'), section: sec.tabs, run: () => stepGroup(-1) },
          { key: ']', label: t('keys.nextGroup'), section: sec.tabs, run: () => stepGroup(1) },
          { key: 'b', label: t('keys.sidebar'), section: sec.views, run: () => setSideOpen(!sideOpen) },
        ]
      : []),
    ...views.map((v) => ({ key: v.key, label: v.label, section: sec.views, run: () => (desktop ? (setSide(v.id), setSideOpen(true)) : setMobileView(v.id)) })),
    {
      key: 'p',
      label: t('keys.goToFile'),
      section: sec.views,
      run: () => {
        if (desktop) {
          setSide('files');
          setSideOpen(true);
        } else setMobileView('files');
        setFilesFocus((n) => n + 1);
      },
    },
    ...tools.flatMap((x) => (x.key ? [{ key: x.key, label: x.label, section: sec.tools, run: () => openTool(x.id) }] : [])),
  ];
  useKeyActions('workbench', actions);
}

/** Dragging the side bar's edge (its width) and the dividers between groups (their shares of a split). */
export function useWorkspaceResize(setSideWidth: (w: number) => void, setLayout: SetLayout) {
  const sideDrag = useRef<{ x: number; w: number; dir: 1 | -1 } | null>(null);
  // works in both directions of the split tree
  const mainRef = useRef<HTMLDivElement>(null);
  const groupDrag = useRef<{ div: L.Divider; at: number } | null>(null);
  useEffect(() => {
    const move = (e: PointerEvent) => {
      if (sideDrag.current) {
        e.preventDefault();
        setSideWidth(clampSideWidth(sideDrag.current.w + (e.clientX - sideDrag.current.x) * sideDrag.current.dir));
      } else if (groupDrag.current && mainRef.current) {
        e.preventDefault();
        const { div } = groupDrag.current;
        const row = div.dir === 'row';
        const pos = row ? e.clientX : e.clientY;
        // pixels → share of that split
        const span = (row ? mainRef.current.clientWidth * div.parent.w : mainRef.current.clientHeight * div.parent.h) || 1;
        const d = (pos - groupDrag.current.at) / span;
        groupDrag.current.at = pos;
        setLayout((l) => L.resize(l, div.path, div.index, d));
      }
    };
    const up = () => {
      sideDrag.current = null;
      groupDrag.current = null;
      document.body.style.userSelect = '';
      document.body.style.cursor = '';
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    return () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [setSideWidth]);
  const grab = (cursor: string) => {
    document.body.style.userSelect = 'none';
    document.body.style.cursor = cursor;
  };
  return {
    mainRef,
    startSideDrag: (x: number, w: number, dir: 1 | -1) => {
      sideDrag.current = { x, w, dir };
      grab('col-resize');
    },
    startGroupDrag: (div: L.Divider, at: number) => {
      groupDrag.current = { div, at };
      grab(div.dir === 'row' ? 'col-resize' : 'row-resize');
    },
  };
}
