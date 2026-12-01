/**
 * Texts of the hub tools' cards and answers (hub-tools.ts): one-line summaries that say when
 * they are cut, the diff of a file about to be rewritten, and addresses without what may be a
 * secret. Pure: no imports of code. The same in the Rust server (`hub_tools/text.rs`).
 */
import type { HubActionDetail } from '@hubness/shared';

/** The longest text a card shows in full; a longer one is refused, never approved unseen. */
export const MAX_CARD_TEXT = 100_000;
/** The longest one-line summary on a card. */
export const LINE_MAX = 300;

/** Newlines (and the blanks around them) become one space. */
export const oneLine = (t: string) => t.replace(/\s*\n\s*/g, ' ').trim();

/** One line of at most `n` characters; a cut one says how much of it is shown. */
export function cutNote(t: string, n = LINE_MAX): string {
  const chars = Array.from(oneLine(t));
  if (!chars.length) return '(empty)';
  return chars.length > n ? `${chars.slice(0, n).join('')}… (${n} of ${chars.length} characters)` : chars.join('');
}

/** Does the one-line summary leave something out (cut, or several lines folded into one)? */
export const needsDetail = (t: string, n = LINE_MAX) => Array.from(oneLine(t)).length > n || t.trim().includes('\n');

/**
 * A text of a change on its card: one line (a cut one says how much of it is shown), and the
 * whole text in `details` when the line leaves something out.
 */
export function textLine(label: string, text: string, details: HubActionDetail[]): string {
  if (needsDetail(text)) details.push({ label, text });
  return `${label}: ${cutNote(text)}${Array.from(oneLine(text)).length > LINE_MAX ? ', the whole text is below' : ''}`;
}

export const withDetails = (details: HubActionDetail[]) => (details.length ? { details } : {});

/**
 * An address without what may be a secret: the user and password before the host and the query
 * are left out (`https://host/path?…`). Anything that is not `scheme://…` is given as it is.
 */
export function maskUrl(url: string): string {
  const m = /^([A-Za-z][A-Za-z0-9+.-]*:\/\/)([^/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/s.exec(url);
  if (!m) return url;
  const authority = m[2]!;
  return `${m[1]}${authority.slice(authority.lastIndexOf('@') + 1)}${m[3]}${m[4] ? '?…' : ''}`;
}

/** The lines of a text; the newline at its end starts no line. */
function linesOf(t: string): string[] {
  if (t === '') return [];
  const l = t.split('\n');
  if (l[l.length - 1] === '') l.pop();
  return l;
}

/** Up to this many cells the changed middle is compared line by line; a larger one is shown as removed, then added. */
const DIFF_CELLS = 250_000;
const CONTEXT = 3;

/**
 * What changes between two texts, line by line: `-` a line that goes, `+` a line that comes,
 * a space for one that stays (three around each change; `@@ N unchanged lines @@` for the rest).
 * Empty when nothing changes.
 */
export function lineDiff(before: string, after: string): string {
  const a = linesOf(before);
  const b = linesOf(after);
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const x = a.slice(head, a.length - tail);
  const y = b.slice(head, b.length - tail);
  if (!x.length && !y.length) return '';

  const ops: [string, string][] = a.slice(0, head).map((l) => [' ', l]);
  const n = x.length;
  const m = y.length;
  if (n * m <= DIFF_CELLS) {
    // the longest common subsequence, from the end: lcs[i * (m + 1) + j] of x[i..] and y[j..]
    const w = m + 1;
    const lcs = new Uint32Array((n + 1) * w);
    for (let i = n - 1; i >= 0; i--)
      for (let j = m - 1; j >= 0; j--) lcs[i * w + j] = x[i] === y[j] ? lcs[(i + 1) * w + j + 1]! + 1 : Math.max(lcs[(i + 1) * w + j]!, lcs[i * w + j + 1]!);
    let i = 0;
    let j = 0;
    while (i < n && j < m) {
      if (x[i] === y[j]) {
        ops.push([' ', x[i]!]);
        i++;
        j++;
      } else if (lcs[(i + 1) * w + j]! >= lcs[i * w + j + 1]!) ops.push(['-', x[i++]!]);
      else ops.push(['+', y[j++]!]);
    }
    while (i < n) ops.push(['-', x[i++]!]);
    while (j < m) ops.push(['+', y[j++]!]);
  } else {
    for (const l of x) ops.push(['-', l]);
    for (const l of y) ops.push(['+', l]);
  }
  for (const l of a.slice(a.length - tail)) ops.push([' ', l]);

  // every change with its context; the unchanged runs between are counted, not shown
  const keep = new Array<boolean>(ops.length).fill(false);
  ops.forEach(([kind], k) => {
    if (kind === ' ') return;
    for (let c = Math.max(0, k - CONTEXT); c <= Math.min(ops.length - 1, k + CONTEXT); c++) keep[c] = true;
  });
  const out: string[] = [];
  let skipped = 0;
  const flush = () => {
    if (skipped) out.push(`@@ ${skipped} unchanged ${skipped === 1 ? 'line' : 'lines'} @@`);
    skipped = 0;
  };
  ops.forEach(([kind, text], k) => {
    if (!keep[k]) return void skipped++;
    flush();
    out.push(`${kind}${text}`);
  });
  flush();
  return out.join('\n');
}
