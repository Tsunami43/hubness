import { useMemo, type MouseEvent as ReactMouseEvent, type ReactNode, type RefObject } from 'react';
import * as L from '../../lib/layout';
import { DropZone, GroupBody, TabStrip } from './tabs';
import type { TabLabel } from './phone';

/**
 * Desktop editor groups: absolutely placed by the split tree, so changing the tree never
 * remounts a group (terminals, editors and sessions keep their state); dividers between them
 * are dragged (useWorkspaceResize).
 */
export function EditorGroups({
  mainRef,
  layout,
  setLayout,
  label,
  dirty,
  dragging,
  renderTab,
  welcome,
  onMenu,
  onDividerDown,
}: {
  mainRef: RefObject<HTMLDivElement | null>;
  layout: L.Layout;
  setLayout: (fn: (l: L.Layout) => L.Layout) => void;
  label: (tab: L.Tab, group: L.Group) => TabLabel;
  dirty: Set<string>;
  /** A tab or a file is being dragged: drop zones are shown over the groups. */
  dragging: boolean;
  renderTab: (tab: L.Tab, groupId: string) => ReactNode;
  /** Shown in a group without tabs. */
  welcome: ReactNode;
  onMenu: (e: ReactMouseEvent, group: string, key: string) => void;
  onDividerDown: (div: L.Divider, at: number) => void;
}) {
  const geo = useMemo(() => L.geometry(layout.root), [layout.root]);
  const canSplit = layout.groups.length < L.MAX_GROUPS;
  return (
    <div ref={mainRef} className="relative min-h-0 min-w-0 flex-1">
      {layout.groups.map((g) => {
        const r = geo.rects.get(g.id) ?? { x: 0, y: 0, w: 1, h: 1 };
        return (
          <section
            key={g.id}
            className="absolute flex min-h-0 min-w-0 flex-col"
            style={{ left: `${r.x * 100}%`, top: `${r.y * 100}%`, width: `${r.w * 100}%`, height: `${r.h * 100}%` }}
            onPointerDownCapture={() => g.id !== layout.focused && setLayout((l) => L.focus(l, g.id))}
          >
            {g.tabs.length || layout.groups.length > 1 ? (
              <TabStrip
                group={g}
                focused={g.id === layout.focused}
                canSplit={canSplit}
                multiGroup={layout.groups.length > 1}
                label={(tab) => label(tab, g)}
                dirty={dirty}
                setLayout={setLayout}
                onMenu={(e, key) => onMenu(e, g.id, key)}
              />
            ) : null}
            <div className="relative flex min-h-0 flex-1 flex-col">
              {g.tabs.length ? <GroupBody group={g} focused={g.id === layout.focused} renderTab={renderTab} /> : <div className="flex min-h-0 flex-1 flex-col overflow-auto">{welcome}</div>}
              {dragging ? <DropZone group={g} canSplit={canSplit} setLayout={setLayout} /> : null}
            </div>
          </section>
        );
      })}
      {geo.dividers.map((d) => {
        const row = d.dir === 'row';
        return (
          <div
            key={`${d.path.join('.')}:${d.index}`}
            onPointerDown={(e) => onDividerDown(d, row ? e.clientX : e.clientY)}
            className={`absolute z-10 bg-line hover:bg-accent/60 after:absolute ${row ? 'w-px cursor-col-resize after:inset-y-0 after:-right-1 after:-left-1' : 'h-px cursor-row-resize after:inset-x-0 after:-top-1 after:-bottom-1'}`}
            style={row ? { left: `${d.rect.x * 100}%`, top: `${d.rect.y * 100}%`, height: `${d.rect.h * 100}%` } : { left: `${d.rect.x * 100}%`, top: `${d.rect.y * 100}%`, width: `${d.rect.w * 100}%` }}
          />
        );
      })}
    </div>
  );
}
