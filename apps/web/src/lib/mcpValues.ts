/**
 * Values of an MCP server's variables / headers as forms send them (Harness → MCP, the hub
 * approval card). Pure, tested in apps/server/test/web-logic4.test.ts.
 */

/** A row of the "kept by the hub" server form: a value stored on the server is never shown, only replaced or removed. */
export interface ValuePair {
  name: string;
  value: string;
  /** The server holds a value under this name already. */
  stored: boolean;
  /** Marked for removal (stored rows only; a new row is simply dropped from the list). */
  remove: boolean;
}

/**
 * What a save sends for the rows: `null` removes a stored value, a typed value sets it, a
 * stored row left empty is left out (its value is kept), a new row is sent even when empty.
 * Rows without a name are skipped; names are trimmed.
 */
export function pairValues(list: ValuePair[]): Record<string, string | null> {
  const out: Record<string, string | null> = {};
  for (const p of list) {
    const name = p.name.trim();
    if (!name) continue;
    if (p.remove) out[name] = null;
    else if (p.value !== '' || !p.stored) out[name] = p.value;
  }
  return out;
}

/**
 * What a save sends for the values of the kind the server no longer uses: a stdio server takes
 * variables, a remote one headers. After a change of transport the stored ones of the other
 * kind would stay on the server for good (the form shows one kind only): they are removed.
 */
export const dropStored = (names: string[]): Record<string, null> => Object.fromEntries(names.map((n) => [n, null]));

/** The values that were filled in (anything but blanks), as typed: optional ones left empty are not sent. */
export function filledValues(values: Record<string, string>): Record<string, string> {
  return Object.fromEntries(Object.entries(values).filter(([, v]) => v.trim() !== ''));
}

/** Is `name` taken among `names`? Server names differ by more than letter case. */
export const nameTaken = (names: string[], name: string) => names.some((n) => n.toLowerCase() === name.trim().toLowerCase()) && name.trim() !== '';
