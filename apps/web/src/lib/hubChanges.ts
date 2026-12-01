/**
 * An agent changed the hub (hub MCP `hub_*` tools, allowed on a card in the feed): the screens
 * that show what may have changed read it again. No React here — `useHubChanged`
 * (lib/serverForm.ts) is the hook; tested in apps/server/test/web-logic4.test.ts.
 */

/** A feed event that says a change to the hub went through (allowed on its card, or remembered for the session). */
export function isHubChange(ev: { kind: string; status?: string; hub?: unknown }): boolean {
  return ev.kind === 'approval' && ev.status === 'allowed' && Boolean(ev.hub);
}

/** Cached queries a hub change may have touched (first element of their keys). */
export const HUB_QUERIES = ['project', 'projects', 'group', 'groups', 'mcp-servers', 'ssh', 'settings', 'harness-skills', 'harness-ext-all', 'harness-mcp'] as const;

const listeners = new Set<() => void>();

/** Subscribe to hub changes; returns the unsubscribe. */
export function onHubChanged(fn: () => void): () => void {
  listeners.add(fn);
  return () => void listeners.delete(fn);
}

/** Tell every subscriber the hub changed. */
export function emitHubChanged(): void {
  for (const fn of [...listeners]) fn();
}
