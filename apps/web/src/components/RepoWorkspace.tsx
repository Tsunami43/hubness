import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { FileText, Files, GitBranch, MessageSquare, Search, SquareTerminal, type LucideIcon } from 'lucide-react';
import type { GitStatus } from '@hubness/shared';
import { useLocalStorage, useSessions, type SessionScope } from '../lib/hooks';
import { type Repo } from '../lib/repo';
import { AskContext } from '../lib/ask';
import * as L from '../lib/layout';
import { WorkbenchContext } from '../lib/workbench';
import { fileTabLabel, type SideView } from '../lib/workspace';
import { t } from '../i18n';
import { Explorer } from './Explorer';
import { FileViewer } from './FileViewer';
import { FileIcon } from './FileIcon';
import { GitStatusLine } from './GitStatusLine';
import { useSideRight } from '../lib/editorPrefs';
import { SearchView } from './SearchView';
import { Empty, StatusDot, TopBar } from './ui';
import { usePhoneFullscreen } from './Layout';
import { useDragging } from '../lib/dnd';
import { NewSessionView, SessionView } from './SessionView';
import { ShellTab } from './project/shell';
import { ActivityButton, Title, ToolBar, ToolLauncher } from './workspace/chrome';
import { GitTool, Readme } from './workspace/git';
import { ContextMenu, GroupBody } from './workspace/tabs';
import { EditorGroups } from './workspace/groups';
import { PhoneNav, type SideViewItem, type TabLabel } from './workspace/phone';
import {
  sessionCreated,
  useAskSessions,
  useDesktop,
  useShellTabs,
  useWorkbenchApi,
  useWorkbenchLeaderKeys,
  useWorkspaceKeys,
  useWorkspaceLayout,
  useWorkspaceResize,
} from './workspace/hooks';

/** Project tool: opens as a tab in the editor area (Sessions, Run, Shell…). */
export interface Tool {
  id: string;
  label: string;
  icon: LucideIcon;
  /** Badge: a number (changes) or a dot (a run is in progress). */
  badge?: number | 'dot' | null;
  render: () => ReactNode;
}

/** Leader keys of side views and tools (tab numbers 1–9 jump inside the focused group). */
const SIDE_KEYS: Record<SideView, string> = { files: 'e', search: 'f', git: 'g' };
/** Icon colors of side views and tools: theme variables, so every theme keeps its palette. */
export const ICON_COLOR: Record<string, string> = {
  files: 'var(--syntax-entity, var(--color-accent))',
  search: 'var(--syntax-constant, var(--color-accent))',
  git: 'var(--color-accent)',
  sessions: 'var(--syntax-function, var(--color-accent))',
  run: 'var(--color-ok)',
  preview: 'var(--syntax-tag, var(--color-accent))',
  shell: 'var(--syntax-keyword, var(--color-accent))',
  secrets: 'var(--color-warn)',
  settings: 'var(--syntax-string, var(--color-muted))',
};

export const TOOL_KEYS: Record<string, string> = { sessions: 'c', run: 'r', preview: 'v', shell: 't', secrets: 'k', settings: 'o' };


/**
 * Project or group workbench (like VS Code / Neovim), without popups.
 *
 * Desktop: activity bar (Files, Search, Git) → side bar → editor groups
 * side by side. Every group has its own tab line; a tab is a file or a tool (Sessions,
 * Run, Preview, Shell…). Tabs are dragged between groups, onto the right edge to split,
 * reordered; right click — close others/right, split, move. Single click in the tree opens
 * a preview tab (italic), double click or an edit keeps it. Opened tabs stay mounted
 * (terminals and sessions are not recreated). Layout is remembered per project; the
 * focused tab is in the URL.
 *
 * Phone: one strip — Files / Search / Git, then open tabs and «+» for tools; each full screen.
 *
 * State lives in workspace/hooks.ts (layout, shells, ask, keys, resizing), pure decisions in
 * lib/workspace.ts; this component renders.
 */
export function RepoWorkspace({
  storageKey,
  title,
  badge,
  subtitle,
  repos,
  git,
  refreshGit,
  tools,
  actions,
  empty,
  onOpenTools,
  sessions,
}: {
  /** Agent sessions of this project/group: each opens as its own tab. */
  sessions: { scope: SessionScope; root?: string; title: string };
  storageKey: string;
  title: string;
  badge?: string;
  subtitle?: ReactNode;
  repos: Repo[];
  /** git status by repository (the owner's useGitByRepo). */
  git: Record<string, GitStatus | null>;
  refreshGit?: () => void;
  tools: Tool[];
  /** Header buttons (Run). */
  actions?: ReactNode;
  /** Shown instead of the tree when there are no repositories (empty group). */
  empty?: ReactNode;
  /** Which tools have an open tab (the owner polls Run state only when needed). */
  onOpenTools?: (ids: string[]) => void;
}) {
  const desktop = useDesktop();
  // the owner rebuilds `tools` every render: key the set by ids so effects don't re-run
  const toolIdsKey = tools.map((x) => x.id).join(',');
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const toolIds = useMemo(() => new Set(tools.map((x) => x.id)), [toolIdsKey]);
  const toolById = useMemo(() => new Map(tools.map((x) => [x.id, x])), [tools]);

  const { layout, setLayout, focused, current, mobileView, setMobileView, dirty, setDirtyKey } = useWorkspaceLayout({ storageKey, repos, toolIds, onOpenTools });
  const [side, setSide] = useLocalStorage<SideView>('hub.side.view', 'files');
  const [sideOpen, setSideOpen] = useLocalStorage('hub.side.open', true);
  const [sideWidth, setSideWidth] = useLocalStorage('hub.side.width', 280);
  const [filesFocus, setFilesFocus] = useState(0);
  const [searchFocus, setSearchFocus] = useState(0);
  const dragging = useDragging();
  const [menu, setMenu] = useState<{ x: number; y: number; group: string; key: string } | null>(null);

  // titles and statuses for session tabs
  const { sessions: sessionList } = useSessions(sessions.scope);
  const wb = useWorkbenchApi({ storageKey, scope: sessions.scope, setLayout, setMobileView });
  useShellTabs(storageKey, sessions.scope, layout, setLayout);
  const ask = useAskSessions(layout, sessionList, storageKey, wb);

  const showSide = (v: SideView) => {
    if (!desktop) return setMobileView(v);
    if (sideOpen && side === v) return setSideOpen(false);
    setSide(v);
    setSideOpen(true);
  };

  const keyState = { desktop, sideOpen, setSide, setSideOpen, setMobileView, setFilesFocus, setSearchFocus, setLayout };
  useWorkspaceKeys(keyState);
  const sideRight = useSideRight();
  const { mainRef, startSideDrag, startGroupDrag } = useWorkspaceResize(setSideWidth, setLayout);

  const changes = repos.reduce((n, r) => n + (git[r.id]?.files.length ?? 0), 0);
  const multi = repos.length > 1;
  const selected = current?.ref.kind === 'file' ? { repo: current.ref.repo, path: current.ref.path } : null;

  const sideViews: SideViewItem[] = [
    { id: 'files', label: t('side.files'), icon: Files },
    { id: 'search', label: t('side.search'), icon: Search },
    ...(repos.length ? [{ id: 'git' as const, label: t('side.git'), icon: GitBranch, badge: changes }] : []),
  ];
  const hiddenView = mobileView !== 'editor' && !sideViews.some((v) => v.id === mobileView);
  useEffect(() => {
    if (hiddenView) setMobileView('editor');
  }, [hiddenView]);

  const statusLine = repos.length ? (
    <GitStatusLine
      repos={repos}
      git={git}
      onOpen={() => {
        if (!desktop) return setMobileView('git');
        setSide('git');
        setSideOpen(true);
      }}
    />
  ) : null;

  const renderSide = (v: SideView) => {
    if (v === 'files')
      return repos.length ? (
        <Explorer
          storageKey={storageKey}
          repos={repos}
          gitByRoot={git}
          selected={selected}
          focusNonce={filesFocus}
          onSelect={(s, pinned) => wb.openFile(s.repo, s.path, { preview: !pinned })}
          reloadKey={0}
        />
      ) : (
        (empty ?? <Empty title={t('groups.noRepos')} />)
      );
    if (v === 'search') return <SearchView repos={repos} focusNonce={searchFocus} />;
    return <GitTool repos={repos} git={git} refresh={refreshGit ?? (() => {})} />;
  };

  const renderTab = (tab: L.Tab, groupId: string) => {
    if (tab.ref.kind === 'tool') return toolById.get(tab.ref.id)?.render() ?? null;
    if (tab.ref.kind === 'shell') {
      const key = tab.key;
      return <ShellTab jobId={tab.ref.id} title={tab.ref.title} onExit={() => setLayout((l) => L.closeKey(l, key))} />;
    }
    if (tab.ref.kind === 'session') {
      const ref = tab.ref;
      // back: this tab turns into the Sessions list again
      const toList = () => setLayout((l) => L.open(l, { kind: 'tool', id: 'sessions' }, { group: groupId, replace: tab.key }));
      const base = 'projectId' in sessions.scope ? `/projects/${sessions.scope.projectId}/s` : `/groups/${sessions.scope.groupId}/s`;
      return ref.id.startsWith('new:') ? (
        <NewSessionView
          scope={sessions.scope}
          backTo=""
          basePath={base}
          title={t('session.newIn', { project: sessions.title })}
          onBack={toList}
          onCreated={(id) => sessionCreated(storageKey, setLayout, ref, id)}
          draftKey={`${storageKey}:new`}
        />
      ) : (
        <SessionView key={ref.id} sessionId={ref.id} backTo="" root={sessions.root} onBack={toList} draftKey={`${storageKey}:${ref.id}`} />
      );
    }
    const { repo, path } = tab.ref;
    return (
      <FileViewer
        projectId={repo}
        rootName={multi ? repos.find((r) => r.id === repo)?.name : undefined}
        path={path}
        git={git[repo] ?? null}
        line={tab.line}
        nonce={tab.nonce}
        initialMode={tab.mode}
        onDirty={(d) => setDirtyKey(tab.key, d)}
        onPin={() => setLayout((l) => L.pin(l, groupId, tab.key))}
        onBack={desktop ? undefined : () => setMobileView('files')}
      />
    );
  };

  const welcome = repos[0] ? (
    <Readme repo={repos[0]} multi={multi} />
  ) : (
    <Empty icon={<FileText className="size-8" />} title={t('files.pick')} hint={t('files.pickHint')} />
  );

  const tabLabel = (tab: L.Tab, group: L.Group): TabLabel => {
    if (tab.ref.kind === 'shell') return { name: tab.ref.title, hint: '', icon: <SquareTerminal className="size-3.5 shrink-0" style={{ color: ICON_COLOR.shell }} />, badge: null };
    if (tab.ref.kind === 'session') {
      const ref = tab.ref;
      const s = sessionList?.find((x) => x.id === ref.id);
      const name = ref.id.startsWith('new:') ? t('psessions.newSession') : (s?.title || t('psessions.new'));
      return { name, hint: '', icon: s ? <StatusDot status={s.status} /> : <MessageSquare className="size-3.5 shrink-0" />, badge: null };
    }
    if (tab.ref.kind === 'tool') {
      const tool = toolById.get(tab.ref.id);
      return { name: tool?.label ?? tab.ref.id, hint: '', icon: tool ? <tool.icon className="size-3.5 shrink-0" /> : null, badge: tool?.badge };
    }
    const ref = tab.ref;
    const others = group.tabs.flatMap((o) => (o !== tab && o.ref.kind === 'file' ? [o.ref.path] : []));
    const { name, hint } = fileTabLabel(ref.path, others, multi ? repos.find((r) => r.id === ref.repo)?.name : '');
    return { name, hint, icon: <FileIcon name={name} className="size-4 shrink-0" />, badge: null };
  };

  useWorkbenchLeaderKeys({
    ...keyState,
    focused,
    tabName: (tab) => tabLabel(tab, focused).name,
    views: sideViews.map((v) => ({ id: v.id, label: v.label, key: SIDE_KEYS[v.id] })),
    tools: tools.map((x) => ({ id: x.id, label: x.label, key: TOOL_KEYS[x.id] })),
    openTool: wb.openTool,
  });

  // phone: an open session takes the whole screen like a chat (its own header with «back»):
  // no project bar, tab strip or bottom navigation around it
  const sessionFull = !desktop && mobileView === 'editor' && focused.tabs.find((x) => x.key === focused.active)?.ref.kind === 'session';
  usePhoneFullscreen(sessionFull);

  const ctx = (
    <ContextMenu
      menu={menu}
      layout={layout}
      onClose={() => setMenu(null)}
      apply={(fn) => {
        setLayout(fn);
        setMenu(null);
      }}
    />
  );

  // ---------- phone ----------
  if (!desktop) {
    return (
      <WorkbenchContext.Provider value={wb}>
        <AskContext.Provider value={ask}>
          <div className="flex min-h-0 flex-1 flex-col">
            {sessionFull ? null : <TopBar title={<Title title={title} badge={badge} />} subtitle={subtitle} back="/projects" actions={actions} />}
            <PhoneNav
              hidden={sessionFull}
              views={sideViews}
              mobileView={mobileView}
              setMobileView={setMobileView}
              layout={layout}
              focused={focused}
              label={tabLabel}
              dirty={dirty}
              setLayout={setLayout}
              tools={tools}
              openTool={wb.openTool}
            />
            {sideViews.map((v) => (
              <div key={v.id} className={`min-h-0 flex-1 flex-col bg-surface ${mobileView === v.id ? 'flex' : 'hidden'}`}>
                {renderSide(v.id)}
              </div>
            ))}
            {mobileView !== 'editor' ? <div className="bg-surface">{statusLine}</div> : null}
            <div className={`min-h-0 flex-1 flex-col ${mobileView === 'editor' ? 'flex' : 'hidden'}`}>
              {focused.tabs.length ? (
                <GroupBody key={focused.id} group={focused} renderTab={renderTab} />
              ) : (
                <ToolLauncher tools={tools} onOpen={wb.openTool}>
                  {welcome}
                </ToolLauncher>
              )}
            </div>
          </div>
        </AskContext.Provider>
      </WorkbenchContext.Provider>
    );
  }

  // ---------- desktop ----------
  return (
    <WorkbenchContext.Provider value={wb}>
      <AskContext.Provider value={ask}>
        <div className="flex min-h-0 flex-1 flex-col">
          <TopBar
            title={<Title title={title} badge={badge} />}
            subtitle={subtitle}
            back="/projects"
          />
          <div className={`flex min-h-0 flex-1 ${sideRight ? 'flex-row-reverse' : ''}`}>
            {/* side bar (left or right, Settings → Appearance): the views row on top (tools live in the editor tab bar), views stay mounted */}
            {sideOpen ? (
              <aside className={`relative flex min-h-0 shrink-0 flex-col border-line bg-surface ${sideRight ? 'border-l' : 'border-r'}`} style={{ width: sideWidth }}>
                <div className="flex h-9 shrink-0 items-stretch border-b border-line">
                  {sideViews.map((v) => (
                    <ActivityButton key={v.id} label={v.label} text={sideWidth >= 340 ? (v.id === 'git' ? t('side.gitShort') : v.label) : undefined} active={side === v.id} onClick={() => showSide(v.id)} badge={v.badge} jump={SIDE_KEYS[v.id]}>
                      <v.icon className="size-4" style={{ color: ICON_COLOR[v.id] }} />
                    </ActivityButton>
                  ))}
                </div>
                {sideViews.map((v) => (
                  <div key={v.id} className={`min-h-0 flex-1 flex-col ${side === v.id ? 'flex' : 'hidden'}`}>
                    {renderSide(v.id)}
                  </div>
                ))}
                {statusLine}
                <div
                  onPointerDown={(e) => startSideDrag(e.clientX, sideWidth, sideRight ? -1 : 1)}
                  className={`absolute inset-y-0 z-10 w-2 cursor-col-resize hover:bg-accent/30 ${sideRight ? '-left-1' : '-right-1'}`}
                  title={t('ws.resize')}
                />
              </aside>
            ) : null}

            <div className="flex min-h-0 min-w-0 flex-1 flex-col">
              {/* tools are always one click away, whatever tabs are open */}
              <ToolBar tools={tools} layout={layout} onOpen={wb.openTool} />
              <EditorGroups
                mainRef={mainRef}
                layout={layout}
                setLayout={setLayout}
                label={tabLabel}
                dirty={dirty}
                dragging={dragging}
                renderTab={renderTab}
                welcome={welcome}
                onMenu={(e, group, key) => {
                  e.preventDefault();
                  setMenu({ x: e.clientX, y: e.clientY, group, key });
                }}
                onDividerDown={startGroupDrag}
              />
            </div>
          </div>
          {ctx}
        </div>
      </AskContext.Provider>
    </WorkbenchContext.Provider>
  );
}
