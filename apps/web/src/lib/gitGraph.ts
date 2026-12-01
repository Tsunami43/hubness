import type { GitCommit } from '@hubness/shared';

/**
 * Commit graph layout (lanes) for the History list. Commits come in topological order;
 * each lane "waits" for a commit hash. A row knows the lanes above and below its node:
 * that is enough to draw it as an SVG strip of any height.
 */

export interface GraphRow {
  /** Lane of this commit's node. */
  col: number;
  /** Lanes entering the row from above (hash each lane waits for, or null). */
  above: (string | null)[];
  /** Lanes leaving the row downwards. */
  below: (string | null)[];
  /** Lanes (from `below`) that the node connects to: its parents. */
  parentCols: number[];
  /** Lanes from `above` that end in this node (its children). */
  childCols: number[];
  merge: boolean;
  /** Nothing above leads here: a branch tip (no line enters from the top). */
  tip: boolean;
}

export function layoutGraph(commits: GitCommit[]): { rows: GraphRow[]; width: number } {
  let lanes: (string | null)[] = [];
  let width = 1;
  const rows = commits.map((c) => {
    let col = lanes.indexOf(c.hash);
    const tip = col < 0;
    if (tip) {
      col = lanes.indexOf(null);
      if (col < 0) col = lanes.length;
      lanes[col] = c.hash;
    }
    const above = lanes.slice();
    const childCols = tip ? [] : above.flatMap((h, i) => (h === c.hash ? [i] : []));
    // the children's lanes end in the node
    for (let i = 0; i < lanes.length; i++) if (lanes[i] === c.hash) lanes[i] = null;
    const parentCols: number[] = [];
    c.parents.forEach((p, n) => {
      // the first parent continues the commit's own lane (lanes waiting for one commit meet
      // in it), the others join a lane that already waits for them or take a free one
      if (n === 0 && lanes[col] === null) {
        lanes[col] = p;
        parentCols.push(col);
        return;
      }
      const existing = lanes.indexOf(p);
      if (existing >= 0) {
        parentCols.push(existing);
        return;
      }
      let slot = lanes.indexOf(null);
      if (slot < 0) slot = lanes.length;
      lanes[slot] = p;
      parentCols.push(slot);
    });
    while (lanes.length && lanes[lanes.length - 1] === null) lanes.pop();
    const below = lanes.slice();
    width = Math.max(width, above.length, below.length);
    lanes = below.slice();
    return { col, above, below, parentCols, childCols, merge: c.parents.length > 1, tip };
  });
  return { rows, width };
}

/** Lanes drawn at most: a narrow sidebar keeps room for the subjects. */
export const GRAPH_MAX = 6;

/**
 * Where a lane is drawn: the first GRAPH_MAX in their own columns; every lane beyond shares one
 * more column, where only the commits' nodes are drawn (no lines) — a commit is never left
 * without its node, however many branches run side by side.
 */
export const drawnLane = (lane: number) => Math.min(lane, GRAPH_MAX);

/** Columns the graph takes for a layout `width` lanes wide (one more than GRAPH_MAX when lanes are folded). */
export const drawnColumns = (width: number) => Math.min(Math.max(width, 1), GRAPH_MAX + 1);

/** Lane colors of the History commit graph: theme syntax/status variables, so every theme keeps its own palette. */
export const LANE_COLORS = [
  'var(--color-accent)',
  'var(--syntax-entity, var(--color-ok))',
  'var(--syntax-constant, var(--color-warn))',
  'var(--syntax-keyword, var(--color-danger))',
  'var(--syntax-function, var(--color-fg))',
  'var(--syntax-tag, var(--color-ok))',
  'var(--color-muted)',
];
export const laneColor = (i: number) => LANE_COLORS[i % LANE_COLORS.length];
