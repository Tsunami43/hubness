/** The error text of a failed request. */
export const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * Wraps a user action (a save, a submit): one run at a time — a call while the previous one is
 * still running is dropped — the error of the previous run cleared when a new one starts, and a
 * failure turned into its error text. Resolves to the action's result, `undefined` on failure
 * or when dropped.
 */
export function guardAction<A extends unknown[], R>(
  fn: (...args: A) => Promise<R>,
  set: { busy: (busy: boolean) => void; error: (error: string | null) => void },
): (...args: A) => Promise<R | undefined> {
  let running = false;
  return async (...args) => {
    if (running) return undefined;
    running = true;
    set.busy(true);
    set.error(null);
    try {
      return await fn(...args);
    } catch (e) {
      set.error(errText(e));
      return undefined;
    } finally {
      running = false;
      set.busy(false);
    }
  };
}
