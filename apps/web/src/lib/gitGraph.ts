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
