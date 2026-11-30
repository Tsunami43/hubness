import { copyText } from '../lib/clipboard';
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  ChevronRight,
  ChevronsDownUp,
  Eye,
  EyeOff,
  FilePlus,
  FolderGit2,
  FolderPlus,
  RefreshCw,
  Search,
  X,
} from 'lucide-react';
import type { GitStatus } from '@hubness/shared';
import type { Repo } from '../lib/repo';
import { api } from '../lib/api';
import { useLocalStorage } from '../lib/hooks';
import { t } from '../i18n';
import { ErrorLine, Spinner } from './ui';
import { endDrag, getDrag } from '../lib/dnd';
import { useWorkbench } from '../lib/workbench';
import { ancestorKeys, gitMarks, joinPath, moveTarget, parentOf } from '../lib/tree';
import { useTreeChildren } from './explorer/useTreeChildren';
import { DeleteConfirm, NameInput, ToolButton, TreeMenu, TreeRow } from './explorer/parts';
import { FileSearch } from './explorer/FileSearch';

/**
 * Project file tree (like Explorer in VS Code / Zed): lazy folder loading,
 * git status for files and folders, git-ignored files can be hidden, search across
 * all files. In a group, one branch per repository.
 */

/** Selected file: repository (project id) and the path inside it. */
export interface Selection {
  repo: string;
  path: string;
}

export function Explorer({
  storageKey,
  repos,
  gitByRoot,
  selected,
  onSelect,
  reloadKey,
  focusNonce,
}: {
  /** Key for remembering expanded folders (project or group). */
  storageKey: string;
  repos: Repo[];
  /** git status by repository id. */
  gitByRoot: Record<string, GitStatus | null>;
  selected: Selection | null;
  /** Single click — preview (pinned = false), double click — a regular tab. */
  onSelect: (s: Selection, pinned?: boolean) => void;
  /** When it changes, the file search box gets focus (Ctrl+P). */
  focusNonce?: number;
  /** When it changes, the tree is reloaded (after git operations etc.). */
  reloadKey?: number;
}) {
  const roots = repos;
  const multi = roots.length > 1;
  const [expandedList, setExpandedList] = useLocalStorage<string[]>(`hub.tree.${storageKey}`, multi ? roots.map((r) => `${r.id}:`) : []);
  const expanded = useMemo(() => new Set(expandedList), [expandedList]);
  const [showIgnored, setShowIgnored] = useLocalStorage('hub.tree.ignored', false);
  const [query, setQuery] = useState('');
  const [searching, setSearching] = useState(false);
  const [enterTick, setEnterTick] = useState(0);
  const searchRef = useRef<HTMLInputElement>(null);
  const wb = useWorkbench();
  // file operations: the row under the keyboard (F2 / Delete), inline name input, menu, confirm
  const [cursor, setCursor] = useState<Entry | null>(null);
  const [edit, setEdit] = useState<{ type: 'new'; root: string; parent: string; dir: boolean } | { type: 'rename'; root: string; path: string; dir: boolean } | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; root: string; entry: Entry | null } | null>(null);
  const [confirmDel, setConfirmDel] = useState<Entry | null>(null);
  const [dropKey, setDropKey] = useState<string | null>(null);
  const [opError, setOpError] = useState<string | null>(null);
  useEffect(() => {
    if (!focusNonce) return;
    searchRef.current?.focus();
    searchRef.current?.select();
  }, [focusNonce]);

  const { children, load, refresh } = useTreeChildren({ storageKey, roots, multi, expanded, expandedList, reloadKey });
  /** Expand every folder in `need` (keys) that is collapsed. */
  const expandAll = (need: string[]) => {
    if (need.some((k) => !expanded.has(k))) setExpandedList([...new Set([...expandedList, ...need])]);
  };

  // expand the path to the selected file
  useEffect(() => {
    if (!selected) return;
    expandAll(ancestorKeys(selected.repo, parentOf(selected.path), multi));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected?.repo, selected?.path]);

  const toggle = (key: string) => setExpandedList(expanded.has(key) ? expandedList.filter((k) => k !== key) : [...expandedList, key]);
  const marks = useMemo(() => Object.fromEntries(roots.map((r) => [r.id, gitMarks(gitByRoot[r.id])])), [roots, gitByRoot]);

  const run = async (fn: () => Promise<void>) => {
    setOpError(null);
    try {
      await fn();
    } catch (e) {
      setOpError((e as Error).message);
    }
  };
  /** New file/folder: in the folder under the cursor (or next to the file). */
  const startNew = (root: string, dir: boolean, at?: Entry | null) => {
    const base = at === undefined ? (cursor?.root === root ? cursor : null) : at;
    const parent = base ? (base.dir ? base.path : parentOf(base.path)) : '';
    expandAll(ancestorKeys(root, parent, multi));
    setEdit({ type: 'new', root, parent, dir });
  };
  const commitNew = (root: string, parent: string, dir: boolean, name: string) =>
    run(async () => {
      const r = await api.fsCreate(root, joinPath(parent, name), dir);
      load(root, parent, true);
      if (!dir) onSelect({ repo: root, path: r.path }, true);
      setCursor({ root, path: r.path, dir });
    });
  const commitRename = (root: string, path: string, dir: boolean, name: string) =>
    run(async () => {
      const r = await api.fsRename(root, path, joinPath(parentOf(path), name));
      load(root, parentOf(path), true);
      wb?.renamed(root, path, r.path);
      setCursor({ root, path: r.path, dir });
    });
  const moveInto = (root: string, from: string, dir: string) => {
    const to = moveTarget(from, dir);
    if (to === null) return;
    void run(async () => {
      const r = await api.fsRename(root, from, to);
      load(root, parentOf(from), true);
      load(root, dir, true);
      wb?.renamed(root, from, r.path);
    });
  };
  const doDelete = (e: Entry) =>
    run(async () => {
      await api.fsDelete(e.root, e.path);
      setConfirmDel(null);
      load(e.root, parentOf(e.path), true);
      wb?.deleted(e.root, e.path);
      if (cursor?.path === e.path) setCursor(null);
    });
  /** Drag over a folder (or a root): a file or folder from the same repository can move there. */
  const canDrop = (root: string) => {
    const d = getDrag();
    return (d?.kind === 'ref' && d.ref.kind === 'file' && d.ref.repo === root) || (d?.kind === 'dir' && d.repo === root);
  };
  const dropInto = (root: string, dir: string) => {
    const d = getDrag();
    endDrag();
    setDropKey(null);
    if (d?.kind === 'ref' && d.ref.kind === 'file') moveInto(root, d.ref.path, dir);
    else if (d?.kind === 'dir') moveInto(root, d.path, dir);
  };

  const renderDir = (root: string, path: string, depth: number): ReactNode => {
    const c = children.get(`${root}:${path}`);
    if (!c || c === 'loading')
      return (
        <div style={{ paddingLeft: 12 + depth * 14 }} className="py-1.5">
          <Spinner />
        </div>
      );
    if ('error' in c)
      return (
        <div style={{ paddingLeft: 12 + depth * 14 }} className="py-1 text-xs text-danger">
          {c.error}
        </div>
      );
    const list = showIgnored ? c : c.filter((e) => !e.ignored);
    const creating = edit?.type === 'new' && edit.root === root && edit.parent === path ? edit : null;
    const input = creating ? (
      <NameInput
        key="new"
        depth={depth}
        dir={creating.dir}
        initial=""
        onCancel={() => setEdit(null)}
        onCommit={(name) => {
          setEdit(null);
          void commitNew(root, path, creating.dir, name);
        }}
      />
    ) : null;
    if (!list.length)
      return (
        input ?? (
          <div style={{ paddingLeft: 28 + depth * 14 }} className="py-1 text-xs text-muted">
            {t('files.empty')}
          </div>
        )
      );
    return [input, ...list.map((e) => {
      const key = `${root}:${e.path}`;
      const open = e.dir && expanded.has(key);
      const m = marks[root];
      const mark = e.dir ? undefined : m?.files.get(e.path);
      const changedDir = e.dir ? m?.dirs.get(e.path) : undefined;
      const active = selected?.repo === root && selected.path === e.path;
      const entry: Entry = { root, path: e.path, dir: e.dir };
      if (edit?.type === 'rename' && edit.root === root && edit.path === e.path)
        return (
          <div key={key}>
            <NameInput
              depth={depth}
              dir={e.dir}
              initial={e.name}
              onCancel={() => setEdit(null)}
              onCommit={(name) => {
                setEdit(null);
                if (name !== e.name) void commitRename(root, e.path, e.dir, name);
              }}
            />
            {open ? renderDir(root, e.path, depth + 1) : null}
          </div>
        );
      return (
        <div key={key}>
          <TreeRow
            entry={e}
            root={root}
            depth={depth}
            open={open}
            mark={mark}
            changedDir={changedDir}
            look={dropKey === key ? 'drop' : active ? 'active' : cursor?.root === root && cursor.path === e.path ? 'cursor' : null}
            onClick={() => {
              if (e.dir && open) {
                // collapsing: the folder is no longer the target for "new file" — its parent is
                const up = parentOf(e.path);
                setCursor(up ? { root, path: up, dir: true } : null);
              } else setCursor(entry);
              if (e.dir) toggle(key);
              else onSelect({ repo: root, path: e.path }, false);
            }}
            onMenu={(x, y) => {
              setCursor(entry);
              setMenu({ x, y, root, entry });
            }}
            onPin={() => onSelect({ repo: root, path: e.path }, true)}
            canDrop={() => canDrop(root)}
            onDropTarget={(on) => (on ? setDropKey(key) : dropKey === key && setDropKey(null))}
            onDragDone={() => setDropKey(null)}
            onDropHere={() => dropInto(root, e.path)}
          />
          {open ? renderDir(root, e.path, depth + 1) : null}
        </div>
      );
    })];
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center gap-1 border-b border-line px-2 py-1.5">
        <label className="flex min-w-0 flex-1 items-center gap-1.5 rounded-lg bg-sunken px-2">
          <Search className="size-3.5 shrink-0 text-muted" />
          <input
            ref={searchRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onFocus={() => setSearching(true)}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                setQuery('');
                e.currentTarget.blur();
              }
              // Enter — open the first match
              if (e.key === 'Enter') setEnterTick((n) => n + 1);
            }}
            placeholder={t('files.search')}
            className="min-w-0 flex-1 bg-transparent py-1.5 text-sm outline-none"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
          />
          {query ? (
            <button type="button" onClick={() => setQuery('')} aria-label={t('common.close')} className="text-muted hover:text-fg">
              <X className="size-3.5" />
            </button>
          ) : null}
        </label>
        {roots.length ? (
          <>
            <ToolButton label={t('files.newFile')} onClick={() => startNew(cursor?.root ?? roots[0]!.id, false)}>
              <FilePlus className="size-4" />
            </ToolButton>
            <ToolButton label={t('files.newFolder')} onClick={() => startNew(cursor?.root ?? roots[0]!.id, true)}>
              <FolderPlus className="size-4" />
            </ToolButton>
          </>
        ) : null}
        <ToolButton label={showIgnored ? t('files.hideIgnored') : t('files.showIgnored')} onClick={() => setShowIgnored(!showIgnored)} active={showIgnored}>
          {showIgnored ? <Eye className="size-4" /> : <EyeOff className="size-4" />}
        </ToolButton>
        <ToolButton
          label={t('files.collapseAll')}
          onClick={() => {
            setExpandedList([]);
            // nothing stays selected in a collapsed tree: new files go to the root
            setCursor(null);
          }}
        >
          <ChevronsDownUp className="size-4" />
        </ToolButton>
        <ToolButton label={t('files.refresh')} onClick={refresh}>
          <RefreshCw className="size-4" />
        </ToolButton>
      </div>
      <div
        className="min-h-0 flex-1 overflow-y-auto py-1 outline-none"
        tabIndex={-1}
        // a click on the empty space below the tree drops the selection (new files go to the root)
        onClick={(e) => e.target === e.currentTarget && setCursor(null)}
        onKeyDown={(e) => {
          if (edit || !cursor || (e.target as HTMLElement).tagName === 'INPUT') return;
          if (e.key === 'F2') {
            e.preventDefault();
            setEdit({ type: 'rename', root: cursor.root, path: cursor.path, dir: cursor.dir });
          } else if (e.key === 'Delete') {
            e.preventDefault();
            setConfirmDel(cursor);
          }
        }}
        onContextMenu={(e) => {
          if (!roots[0] || multi) return;
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY, root: roots[0].id, entry: null });
        }}
        onDragOver={(e) => {
          if (multi || !roots[0] || !canDrop(roots[0].id)) return;
          e.preventDefault();
          setDropKey('root');
        }}
        onDragLeave={(e) => e.target === e.currentTarget && setDropKey(null)}
        onDrop={(e) => {
          if (multi || !roots[0]) return;
          e.preventDefault();
          dropInto(roots[0].id, '');
        }}
      >
        {query.trim() && searching ? (
          <FileSearch repos={repos} query={query.trim()} enterTick={enterTick} onSelect={(s, pinned) => onSelect(s, pinned)} />
        ) : multi ? (
          roots.map((r) => {
            const key = `${r.id}:`;
            const open = expanded.has(key);
            const g = gitByRoot[r.id];
            return (
              <div key={r.id}>
                <button
                  type="button"
                  onClick={() => toggle(key)}
                  className="flex w-full items-center gap-1.5 px-2 py-1.5 text-left text-[13px] font-semibold tracking-wide uppercase hover:bg-sunken"
                  title={r.path}
                >
                  <ChevronRight className={`size-3.5 shrink-0 text-muted transition-transform ${open ? 'rotate-90' : ''}`} />
                  <FolderGit2 className="size-4 shrink-0 text-accent" />
                  <span className="min-w-0 flex-1 truncate">{r.name}</span>
                  {g?.branch ? <span className="shrink-0 font-mono text-[11px] font-normal text-muted normal-case">{g.branch}</span> : null}
                  {g?.files.length ? <span className="shrink-0 rounded-full bg-warn/20 px-1.5 text-[11px] font-medium text-warn">{g.files.length}</span> : null}
                </button>
                {open ? renderDir(r.id, '', 1) : null}
              </div>
            );
          })
        ) : roots[0] ? (
          renderDir(roots[0].id, '', 0)
        ) : null}
      </div>
      {confirmDel ? <DeleteConfirm entry={confirmDel} onDelete={() => void doDelete(confirmDel)} onCancel={() => setConfirmDel(null)} /> : null}
      {opError ? (
        <div className="shrink-0 border-t border-line px-2 py-1">
          <ErrorLine error={opError} />
        </div>
      ) : null}
      {menu ? (
        <TreeMenu
          x={menu.x}
          y={menu.y}
          onClose={() => setMenu(null)}
          items={[
            { label: t('files.newFile'), run: () => startNew(menu.root, false, menu.entry) },
            { label: t('files.newFolder'), run: () => startNew(menu.root, true, menu.entry) },
            ...(menu.entry
              ? [
                  null,
                  { label: t('files.rename'), hint: 'F2', run: () => setEdit({ type: 'rename', root: menu.root, path: menu.entry!.path, dir: menu.entry!.dir }) },
                  { label: t('files.delete'), hint: 'Del', danger: true, run: () => setConfirmDel(menu.entry) },
                  null,
                  { label: t('files.copyPath'), run: () => void copyText(menu.entry!.path) },
                ]
              : []),
          ]}
        />
      ) : null}
    </div>
  );
}

/** A tree entry under the keyboard / menu. */
interface Entry {
  root: string;
  path: string;
  dir: boolean;
}
