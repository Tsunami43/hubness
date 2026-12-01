import type { GitStatus } from '@hubness/shared';

/**
 * Pure parts of the file tree (Explorer): git marks of files and folders, the folder keys to
 * expand, where a dragged entry lands, file search ranking. A loaded folder is keyed
 * `<repo>:<path>` (the root folder of a repository is `<repo>:`).
 */

/** git status letter for a file: M modified, A added, U new (untracked), D deleted, R renamed, ! conflict. */
export function gitMarks(git: GitStatus | null | undefined) {
  const files = new Map<string, string>();
  for (const f of git?.files ?? []) {
    const l = f.conflicted ? '!' : f.untracked ? 'U' : f.index !== ' ' && f.index !== '?' ? f.index : f.worktree;
    files.set(f.path, l === '?' ? 'U' : l);
  }
  // folder: "modified" (yellow) if it contains changes; only new files means green
  const dirs = new Map<string, 'changed' | 'new'>();
  for (const [p, l] of files) {
    const parts = p.split('/');
    for (let i = 1; i < parts.length; i++) {
      const d = parts.slice(0, i).join('/');
      if (l !== 'U' && l !== 'A') dirs.set(d, 'changed');
      else if (!dirs.has(d)) dirs.set(d, 'new');
    }
  }
  return { files, dirs };
}

export const parentOf = (p: string) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '');
export const joinPath = (dir: string, name: string) => (dir ? `${dir}/${name.trim()}` : name.trim());

/** A folder key split back into repository and path. */
export function splitKey(k: string): [root: string, path: string] {
  const i = k.indexOf(':');
  return [k.slice(0, i), k.slice(i + 1)];
}

/**
 * The folder keys that must be expanded for `dir` to show: every folder on the way, and the
 * repository itself when the tree has several (a single repository is the tree).
 */
export function ancestorKeys(root: string, dir: string, multi: boolean): string[] {
  return [...(multi ? [`${root}:`] : []), ...(dir ? dir.split('/').map((_, i, a) => `${root}:${a.slice(0, i + 1).join('/')}`) : [])];
}

/** Where `from` lands when dropped into folder `dir`; null when that is where it is, or into itself. */
export function moveTarget(from: string, dir: string): string | null {
  const to = joinPath(dir, from.slice(from.lastIndexOf('/') + 1));
  return to === from || dir === from || dir.startsWith(`${from}/`) ? null : to;
}

/** The folders that hold the changed paths; null (all of them) when the change list overflowed. */
export const changedDirs = (m: { paths: string[]; overflow?: boolean }): Set<string> | null => (m.overflow ? null : new Set(m.paths.map(parentOf)));

/**
 * File search: every word in the path; files whose name holds the first word first, then
 * shorter paths; at most 200.
 */
export function fileSearchHits<F extends { path: string }>(files: F[], query: string): F[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  return files
    .filter((f) => words.every((w) => f.path.toLowerCase().includes(w)))
    .sort((a, b) => {
      const an = a.path.split('/').pop()!.toLowerCase().includes(words[0]!) ? 0 : 1;
      const bn = b.path.split('/').pop()!.toLowerCase().includes(words[0]!) ? 0 : 1;
      return an - bn || a.path.length - b.path.length;
    })
    .slice(0, 200);
}
