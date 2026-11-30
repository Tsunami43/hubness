import { useEffect, useRef, type ReactNode } from 'react';
import { ChevronRight } from 'lucide-react';
import type { FsEntry } from '@hubness/shared';
import { t } from '../../i18n';
import { endDrag, startDrag } from '../../lib/dnd';
import { Button, Layer } from '../ui';
import { FileIcon } from '../FileIcon';

/** Pieces of the file tree (Explorer): a row, the inline name input, the menu, the toolbar button, the delete prompt. */

const MARK_COLOR: Record<string, string> = { M: 'text-warn', A: 'text-ok', U: 'text-ok', D: 'text-danger', R: 'text-warn', '!': 'text-danger' };

/**
 * One entry of the tree. A file is dragged into the editor (tab line / group edge) or onto a
 * folder (move); a folder — only onto another folder.
 */
export function TreeRow({
  entry: e,
  root,
  depth,
  open,
  mark,
  changedDir,
  look,
  onClick,
  onMenu,
  onPin,
  canDrop,
  onDropTarget,
  onDragDone,
  onDropHere,
}: {
  entry: FsEntry;
  root: string;
  depth: number;
  open: boolean;
  /** git letter of a file (lib/tree `gitMarks`). */
  mark?: string;
  /** A folder that holds changes. */
  changedDir?: 'changed' | 'new';
  /** A drop target, the file in the editor, the row under the keyboard. */
  look: 'drop' | 'active' | 'cursor' | null;
  onClick: () => void;
  onMenu: (x: number, y: number) => void;
  /** Double click on a file: open it as a regular tab. */
  onPin: () => void;
  /** Can what is being dragged move into this folder? */
  canDrop: () => boolean;
  /** Dragged over (true) or left (false). */
  onDropTarget: (on: boolean) => void;
  onDragDone: () => void;
  onDropHere: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      onContextMenu={(ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        onMenu(ev.clientX, ev.clientY);
      }}
      onDoubleClick={() => (e.dir ? undefined : onPin())}
      draggable
      onDragStart={(ev) => {
        ev.dataTransfer.effectAllowed = 'copyMove';
        ev.dataTransfer.setData('text/plain', e.path);
        startDrag(e.dir ? { kind: 'dir', repo: root, path: e.path } : { kind: 'ref', ref: { kind: 'file', repo: root, path: e.path } });
      }}
      onDragEnd={() => {
        endDrag();
        onDragDone();
      }}
      onDragOver={(ev) => {
        if (!e.dir || !canDrop()) return;
        ev.preventDefault();
        ev.stopPropagation();
        onDropTarget(true);
      }}
      onDragLeave={() => onDropTarget(false)}
      onDrop={(ev) => {
        if (!e.dir) return;
        ev.preventDefault();
        ev.stopPropagation();
        onDropHere();
      }}
      style={{ paddingLeft: 8 + depth * 14 }}
      className={`group flex w-full items-center gap-1.5 py-[5px] pr-2 text-left text-[13.5px] pointer-coarse:py-[10px] lg:py-[3px] ${
        look === 'drop' ? 'bg-accent/25 outline outline-1 outline-accent' : look === 'active' ? 'bg-accent/15 text-fg' : look === 'cursor' ? 'bg-sunken' : 'hover:bg-sunken'
      } ${e.ignored ? 'opacity-50' : ''}`}
    >
      {e.dir ? <ChevronRight className={`size-3.5 shrink-0 text-muted transition-transform ${open ? 'rotate-90' : ''}`} /> : <span className="w-3.5 shrink-0" />}
      <FileIcon name={e.name} dir={e.dir} open={open} />
      <span className={`min-w-0 flex-1 truncate ${mark ? MARK_COLOR[mark] : changedDir === 'changed' ? 'text-warn/90' : changedDir === 'new' ? 'text-ok/90' : ''}`}>{e.name}</span>
      {mark ? <span className={`shrink-0 font-mono text-[11px] font-semibold ${MARK_COLOR[mark]}`}>{mark}</span> : null}
      {changedDir ? <span className={`size-1.5 shrink-0 rounded-full ${changedDir === 'changed' ? 'bg-warn/80' : 'bg-ok/80'}`} /> : null}
    </button>
  );
}

/** Delete prompt under the tree (F2 / Delete keys and the menu lead here). */
export function DeleteConfirm({ entry, onDelete, onCancel }: { entry: { path: string; dir: boolean }; onDelete: () => void; onCancel: () => void }) {
  return (
    <div className="shrink-0 space-y-2 border-t border-danger/40 bg-danger/5 p-2 text-[13px]">
      <div className="break-all">
        {t('files.deleteConfirm', { name: entry.path })}
        {entry.dir ? <span className="text-muted"> {t('files.deleteFolderHint')}</span> : null}
      </div>
      <div className="flex gap-2">
        <Button size="sm" variant="danger" onClick={onDelete}>
          {t('common.delete')}
        </Button>
        <Button size="sm" variant="ghost" onClick={onCancel}>
          {t('common.cancel')}
        </Button>
      </div>
    </div>
  );
}

/** Inline name input in the tree (new file/folder, rename): Enter saves, Esc cancels. */
export function NameInput({ depth, dir, initial, onCommit, onCancel }: { depth: number; dir: boolean; initial: string; onCommit: (name: string) => void; onCancel: () => void }) {
  const ref = useRef<HTMLInputElement>(null);
  const done = useRef(false);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.focus();
    // select the name without the extension (like VS Code)
    const dot = initial.lastIndexOf('.');
    el.setSelectionRange(0, !dir && dot > 0 ? dot : initial.length);
  }, [dir, initial]);
  const finish = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    const name = ref.current?.value.trim() ?? '';
    if (save && name && !name.includes('..')) onCommit(name);
    else onCancel();
  };
  return (
    <div style={{ paddingLeft: 8 + depth * 14 }} className="flex items-center gap-1.5 py-[2px] pr-2">
      <span className="w-3.5 shrink-0" />
      <FileIcon name={initial || (dir ? 'folder' : 'file')} dir={dir} />
      <input
        ref={ref}
        defaultValue={initial}
        placeholder={dir ? t('files.folderName') : t('files.fileName')}
        className="min-w-0 flex-1 border border-accent bg-bg px-1 py-[1px] text-[13px] outline-none"
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === 'Enter') finish(true);
          if (e.key === 'Escape') finish(false);
        }}
        onBlur={() => finish(true)}
      />
    </div>
  );
}

/** Right-click menu of the tree. */
export function TreeMenu({ x, y, items, onClose }: { x: number; y: number; items: ({ label: string; hint?: string; danger?: boolean; run: () => void } | null)[]; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const off = (e: Event) => {
      if (e instanceof KeyboardEvent && e.key !== 'Escape') return;
      if (e.type === 'mousedown' && ref.current?.contains(e.target as Node)) return;
      onClose();
    };
    window.addEventListener('mousedown', off);
    window.addEventListener('keydown', off);
    window.addEventListener('blur', off);
    return () => {
      window.removeEventListener('mousedown', off);
      window.removeEventListener('keydown', off);
      window.removeEventListener('blur', off);
    };
  }, [onClose]);
  return (
    <Layer>
      <div ref={ref} role="menu" className="ui-solid fixed z-50 min-w-48 border border-line bg-surface py-1 text-[13px] shadow-lg" style={{ left: Math.min(x, window.innerWidth - 210), top: Math.min(y, window.innerHeight - 220) }}>
        {items.map((it, i) =>
          it ? (
            <button
              key={i}
              type="button"
              role="menuitem"
              onClick={() => {
                onClose();
                it.run();
              }}
              className={`flex w-full items-center gap-4 px-3 py-1.5 text-left hover:bg-sunken ${it.danger ? 'text-danger' : ''}`}
            >
              <span className="flex-1">{it.label}</span>
              {it.hint ? <span className="text-[11px] text-muted">{it.hint}</span> : null}
            </button>
          ) : (
            <div key={i} className="my-1 h-px bg-line" />
          ),
        )}
      </div>
    </Layer>
  );
}

export function ToolButton({ label, onClick, children, active }: { label: string; onClick: () => void; children: ReactNode; active?: boolean }) {
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      onClick={onClick}
      className={`inline-flex size-8 shrink-0 items-center justify-center rounded-lg hover:bg-sunken ${active ? 'text-accent' : 'text-muted hover:text-fg'}`}
    >
      {children}
    </button>
  );
}
