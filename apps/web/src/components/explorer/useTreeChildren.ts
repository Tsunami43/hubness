import { useCallback, useEffect, useRef, useState } from 'react';
import type { FsEntry } from '@hubness/shared';
import type { Repo } from '../../lib/repo';
import { api } from '../../lib/api';
import { useFileChanges } from '../../lib/fileWatch';
import { changedDirs, splitKey } from '../../lib/tree';

export type Children = FsEntry[] | 'loading' | { error: string };

/**
 * The tree's loaded folders, keyed `<repo>:<path>`: loaded lazily (the root of a single
 * repository and every expanded folder), reloaded on `reloadKey`, on Refresh and when files
 * on disk change in them.
 */
export function useTreeChildren({ storageKey, roots, multi, expanded, expandedList, reloadKey }: { storageKey: string; roots: Repo[]; multi: boolean; expanded: Set<string>; expandedList: string[]; reloadKey?: number }) {
  const [children, setChildren] = useState<Map<string, Children>>(new Map());
  const loadingRef = useRef(new Set<string>());

  const load = useCallback((root: string, path: string, force = false) => {
    const key = `${root}:${path}`;
    if (loadingRef.current.has(key)) return;
    setChildren((m) => {
      if (!force && m.has(key) && m.get(key) !== 'loading') return m;
      loadingRef.current.add(key);
      api
        .tree(root, path)
        .then(
          (list) => setChildren((x) => new Map(x).set(key, list)),
          (e) => setChildren((x) => new Map(x).set(key, { error: (e as Error).message })),
        )
        .finally(() => loadingRef.current.delete(key));
      return new Map(m).set(key, m.get(key) && force ? m.get(key)! : 'loading');
    });
  }, []);

  // roots and expanded folders
  useEffect(() => {
    if (!multi && roots[0]) load(roots[0].id, '');
    for (const k of expanded) load(...splitKey(k));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [storageKey, expandedList]);

  // reload everything that is loaded
  const refresh = useCallback(() => {
    for (const k of children.keys()) load(...splitKey(k), true);
  }, [children, load]);
  useEffect(() => {
    if (reloadKey) refresh();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reloadKey]);

  // changes on disk: reload the loaded folders that contain a changed path
  useFileChanges((m) => {
    const dirs = changedDirs(m);
    for (const k of children.keys()) {
      const [root, path] = splitKey(k);
      if (root === m.projectId && (!dirs || dirs.has(path))) load(root, path, true);
    }
  });

  return { children, load, refresh };
}
