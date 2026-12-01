/**
 * A form over data the server may change under it (an agent's change to the hub that the
 * person allowed, another tab): what to do with a newer server version while the person is
 * typing. Pure, tested in apps/server/test/web-logic4.test.ts.
 */

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/**
 * A newer server version `next` of a form that was started from `base`: the fields the person
 * has not touched take the new values, the touched ones keep what was typed. `conflicts` — the
 * touched fields the server changed too (to something else than what was typed).
 */
export function rebase<T extends object>(base: T, form: T, next: T): { form: T; conflicts: (keyof T)[] } {
  const out = { ...form };
  const conflicts: (keyof T)[] = [];
  for (const k of Object.keys(next) as (keyof T)[]) {
    if (same(form[k], base[k])) out[k] = next[k];
    else if (!same(next[k], base[k]) && !same(next[k], form[k])) conflicts.push(k);
  }
  return { form: out, conflicts };
}

/** The fields of `form` that differ from `base`: what a save sends, so it never writes back a field the person did not change. */
export function changedFields<T extends object>(base: T, form: T): Partial<T> {
  const out: Partial<T> = {};
  for (const k of Object.keys(form) as (keyof T)[]) if (!same(form[k], base[k])) out[k] = form[k];
  return out;
}

/**
 * A list saved as a whole (bindings) when the server's copy arrives again: `same` — nothing
 * changed; `apply` — take it (the person has no unsaved edits); `stale` — keep the edits on
 * screen, say the data changed and offer to reload (a save would wipe the change).
 * `saved` is the JSON of the list as last loaded.
 */
export function outsideChange(saved: string, dirty: boolean, incoming: unknown): 'same' | 'apply' | 'stale' {
  if (JSON.stringify(incoming) === saved) return 'same';
  return dirty ? 'stale' : 'apply';
}

/**
 * An editor over a cached read of a file: the cache may still hold the file as it was before
 * the last save (or before someone else changed it), and it is shown at once while the read
 * made on opening is on its way. Typing over that copy would bring the old text back, so the
 * editor waits for a finished read: `seen` is the path a finished read was seen for since the
 * editor opened (null: none yet) — the new value of it.
 */
export function freshRead(seen: string | null, path: string | undefined, loadedPath: string | undefined, loading: boolean): string | null {
  if (!path) return null;
  if (loadedPath === path && !loading) return path;
  return seen === path ? seen : null;
}
