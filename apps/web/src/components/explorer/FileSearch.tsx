import { useEffect, useState } from 'react';
import type { Repo } from '../../lib/repo';
import { api } from '../../lib/api';
import { fileSearchHits } from '../../lib/tree';
import { t } from '../../i18n';
import { Spinner } from '../ui';
import { FileIcon } from '../FileIcon';
import type { Selection } from '../Explorer';

/** Search across all project files (git ls-files) by substring match in the path. */
export function FileSearch({ repos, query, enterTick, onSelect }: { repos: Repo[]; query: string; enterTick: number; onSelect: (s: Selection, pinned?: boolean) => void }) {
  const [files, setFiles] = useState<{ root: string; rootName: string; path: string }[] | null>(null);
  useEffect(() => {
    let alive = true;
    Promise.all(
      repos.map((r) =>
        api.projectFiles(r.id).then(
          (x) => x.files.map((path) => ({ root: r.id, rootName: r.name, path })),
          () => [],
        ),
      ),
    ).then((all) => alive && setFiles(all.flat()));
    return () => {
      alive = false;
    };
  }, [repos]);

  const hits = fileSearchHits(files ?? [], query);
  const first = hits[0];
  useEffect(() => {
    if (enterTick && first) onSelect({ repo: first.root, path: first.path }, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [enterTick]);

  if (!files)
    return (
      <div className="flex justify-center py-6">
        <Spinner />
      </div>
    );
  if (!hits.length) return <div className="px-3 py-2 text-sm text-muted">{t('files.noMatches')}</div>;
  const multi = repos.length > 1;
  return (
    <ul>
      {hits.map((f) => {
        const i = f.path.lastIndexOf('/');
        return (
          <li key={`${f.root}:${f.path}`}>
            <button
              type="button"
              onClick={() => onSelect({ repo: f.root, path: f.path }, false)}
              onDoubleClick={() => onSelect({ repo: f.root, path: f.path }, true)}
              className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[13.5px] hover:bg-sunken"
            >
              <FileIcon name={f.path.slice(f.path.lastIndexOf('/') + 1)} />
              <span className="shrink-0">{f.path.slice(i + 1)}</span>
              <span className="min-w-0 flex-1 truncate text-xs text-muted">
                {multi ? `${f.rootName}/` : ''}
                {i > 0 ? f.path.slice(0, i) : ''}
              </span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}
