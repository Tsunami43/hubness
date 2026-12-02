import type { GitLoginBinding, GitLoginInfo } from '@hubness/shared';

/** What a login is called in lists: its own name, else who it is on the host, else the username. */
export const loginLabel = (l: Pick<GitLoginInfo, 'name' | 'account' | 'username'>): string => l.name || l.account || l.username;

/** A host's logins, in the order they were added (as the server lists them). */
export const loginsOf = (all: GitLoginInfo[], host: string): GitLoginInfo[] => all.filter((l) => l.host === host);

/**
 * The bindings with the one for `host` replaced: `loginId` null — none of its own (it inherits).
 * Other hosts keep theirs; the list stays sorted by host.
 */
export function withBinding(list: GitLoginBinding[], host: string, loginId: string | null, agents = false): GitLoginBinding[] {
  const rest = list.filter((b) => b.host !== host);
  const next = loginId ? [...rest, { host, loginId, agents }] : rest;
  return next.sort((a, b) => a.host.localeCompare(b.host));
}

/** `user.name <user.email>` of a login's commit author, '' without one. */
export function authorLine(l: Pick<GitLoginInfo, 'authorName' | 'authorEmail'>): string {
  if (!l.authorName && !l.authorEmail) return '';
  return l.authorEmail ? `${l.authorName || '?'} <${l.authorEmail}>` : l.authorName;
}
