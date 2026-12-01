import { useEffect, useRef, useState } from 'react';
import { changedFields, rebase } from './formSync';
import { emitHubChanged, HUB_QUERIES, onHubChanged } from './hubChanges';
import { queryClient } from './query';

/** The hub changed outside this page (an agent's change went through): refresh the cache and tell the panels. */
export function hubChanged(): void {
  for (const key of HUB_QUERIES) void queryClient.invalidateQueries({ queryKey: [key] });
  emitHubChanged();
}

/** Run `fn` (the latest one) whenever a change to the hub went through. */
export function useHubChanged(fn: () => void): void {
  const latest = useRef(fn);
  latest.current = fn;
  useEffect(() => {
    return onHubChanged(() => latest.current());
  }, []);
}

/**
 * A settings form over a server object that may be read again while the person types (see
 * lib/formSync): untouched fields follow the server, typed ones stay; `conflict` — the server
 * changed a field the person is editing. `patch` holds only the changed fields (what to save).
 * Give the component a `key` per object: another object must start a new form.
 */
export function useServerForm<T extends object>(server: T) {
  const [base, setBase] = useState(server);
  const [form, setForm] = useState(server);
  const [conflict, setConflict] = useState(false);
  const now = useRef({ base, form });
  now.current = { base, form };
  const sig = JSON.stringify(server);
  useEffect(() => {
    const r = rebase(now.current.base, now.current.form, server);
    setBase(server);
    setForm(r.form);
    if (r.conflicts.length) setConflict(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sig]);
  const patch = changedFields(base, form);
  const dirty = Object.keys(patch).length > 0;
  return {
    form,
    set: (p: Partial<T>) => setForm((f) => ({ ...f, ...p })),
    patch,
    dirty,
    conflict: conflict && dirty,
    /** Drop the edits: the form shows the server's version. */
    reload: () => {
      setForm(base);
      setConflict(false);
    },
    /** A save went through: `next` is what the server now holds. */
    saved: (next: T) => {
      setBase(next);
      setForm(next);
      setConflict(false);
    },
  };
}
