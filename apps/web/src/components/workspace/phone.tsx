import { useState, type ReactNode } from 'react';
import { Plus, X, type LucideIcon } from 'lucide-react';
import * as L from '../../lib/layout';
import type { MobileView, SideView } from '../../lib/workspace';
import { t } from '../../i18n';
import { JumpLabel } from '../LeaderOverlay';
import { ICON_COLOR, type Tool } from '../RepoWorkspace';
import { ToolBadge } from './chrome';

export interface SideViewItem {
  id: SideView;
  label: string;
  icon: LucideIcon;
  badge?: number;
}

export interface TabLabel {
  name: string;
  hint: string;
  icon: ReactNode;
  badge: Tool['badge'];
}

/** Phone strip: Files / Search / Git, then every open tab (of all groups), then «+» for tools. */
export function PhoneNav({
  hidden,
  views,
  mobileView,
  setMobileView,
  layout,
  focused,
  label,
  dirty,
  setLayout,
  tools,
  openTool,
}: {
  /** A session is shown full screen: the strip stays mounted but out of sight. */
  hidden: boolean;
  views: SideViewItem[];
  mobileView: MobileView;
  setMobileView: (v: MobileView) => void;
  layout: L.Layout;
  focused: L.Group;
  label: (tab: L.Tab, group: L.Group) => TabLabel;
  dirty: Set<string>;
  setLayout: (fn: (l: L.Layout) => L.Layout) => void;
  tools: Tool[];
  openTool: (id: string) => void;
}) {
  const [toolMenu, setToolMenu] = useState(false);
  const all = layout.groups.flatMap((g) => g.tabs.map((tab) => ({ tab, g })));
  return (
    <nav className={`shrink-0 items-stretch border-b border-line bg-surface ${hidden ? 'hidden' : 'flex'}`}>
      {views.map((v) => (
        <button
          key={v.id}
          type="button"
          title={v.label}
          aria-label={v.label}
          onClick={() => setMobileView(v.id)}
          className={`relative inline-flex w-10 shrink-0 items-center justify-center border-b-2 pointer-coarse:w-12 ${mobileView === v.id ? 'border-accent text-accent' : 'border-transparent text-muted'}`}
        >
          <v.icon className="size-4 pointer-coarse:size-5" style={{ color: ICON_COLOR[v.id] }} />
          {v.badge ? <span className="absolute top-1 right-0.5 text-[10px] text-warn">{v.badge}</span> : null}
        </button>
      ))}
      <span className="my-2 w-px shrink-0 bg-line" />
      <div className="flex min-w-0 flex-1 overflow-x-auto [scrollbar-width:none]">
        {all.map(({ tab, g }) => {
          const lb = label(tab, g);
          const on = mobileView === 'editor' && g.id === focused.id && g.active === tab.key;
          const idx = g.id === focused.id ? focused.tabs.indexOf(tab) : -1;
          return (
            <div key={`${g.id}:${tab.key}`} className={`relative flex shrink-0 items-center border-b-2 ${on ? 'border-accent text-fg' : 'border-transparent text-muted'}`}>
              <JumpLabel k={idx >= 0 && idx < 9 ? String(idx + 1) : undefined} />
              <button
                type="button"
                onClick={() => {
                  setLayout((l) => L.activate(l, g.id, tab.key));
                  setMobileView('editor');
                }}
                className={`flex max-w-[60vw] items-center gap-1.5 py-2 pl-2.5 text-[13px] whitespace-nowrap pointer-coarse:py-3.5 ${tab.preview ? 'italic' : ''}`}
              >
                {lb.icon}
                <span className="truncate">{lb.name}</span>
                <ToolBadge b={lb.badge} />
                {dirty.has(tab.key) ? <span className="size-1.5 rounded-full bg-fg" /> : null}
              </button>
              <button type="button" aria-label={t('tabs.close')} onClick={() => setLayout((l) => L.close(l, g.id, tab.key))} className="tap inline-flex items-center justify-center px-1.5 py-2 text-muted">
                <X className="size-3.5 pointer-coarse:size-4" />
              </button>
            </div>
          );
        })}
      </div>
      <div className="relative shrink-0">
        <button type="button" aria-label={t('tabs.openTool')} title={t('tabs.openTool')} onClick={() => setToolMenu(!toolMenu)} className="inline-flex h-full w-10 items-center justify-center text-muted pointer-coarse:w-12">
          <Plus className="size-4 pointer-coarse:size-5" />
        </button>
        {toolMenu ? (
          <>
            <div className="fixed inset-0 z-30" onClick={() => setToolMenu(false)} />
            <div className="ui-solid absolute top-full right-0 z-40 min-w-44 border border-line bg-surface py-1 shadow-lg">
              {tools.map((x) => (
                <button
                  key={x.id}
                  type="button"
                  onClick={() => {
                    setToolMenu(false);
                    openTool(x.id);
                  }}
                  className="flex w-full items-center gap-2 px-3 py-2 text-left text-sm hover:bg-sunken pointer-coarse:py-3.5 pointer-coarse:text-[15px]"
                >
                  <x.icon className="size-4 text-muted" /> {x.label} <ToolBadge b={x.badge} />
                </button>
              ))}
            </div>
          </>
        ) : null}
      </div>
    </nav>
  );
}
