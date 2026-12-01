/**
 * The longer texts of a hub change's card (`HubActionInfo.details`): how many lines one has, and
 * the lines of a diff by what they say. Pure: tested from the server's tests.
 */

/** A line of a diff the hub made (hub-text.ts `lineDiff`): added, removed, kept, or a count of lines left out. */
export interface DiffLine {
  kind: 'add' | 'del' | 'same' | 'gap';
  text: string;
}

export function diffLines(text: string): DiffLine[] {
  return text.split('\n').map((l) => {
    if (l.startsWith('@@')) return { kind: 'gap', text: l.replace(/^@@\s*|\s*@@$/g, '') };
    if (l.startsWith('+')) return { kind: 'add', text: l };
    if (l.startsWith('-')) return { kind: 'del', text: l };
    return { kind: 'same', text: l };
  });
}

/** The lines of a text as a reader counts them: the newline at its end starts no line. */
export function lineCount(text: string): number {
  if (!text) return 0;
  const n = text.split('\n').length;
  return text.endsWith('\n') ? n - 1 : n;
}
