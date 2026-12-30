/** A copy of `list` with the item at `from` moved to `to`. */
export function moveItem<T>(list: readonly T[], from: number, to: number): T[] {
  const next = [...list];
  next.splice(to, 0, ...next.splice(from, 1));
  return next;
}

/** How many of `count` rows have their centre (`mid`, rising) above `y`. */
export function rowsAbove(mid: (i: number) => number, count: number, y: number): number {
  let [lo, hi] = [0, count];
  while (lo < hi) {
    const i = (lo + hi) >> 1;
    if (mid(i) < y) lo = i + 1;
    else hi = i;
  }
  return lo;
}

/** Where a dragged row (from index `from`, centre at `y`) would land among `count` rows with these centres. */
export function dropIndex(mid: (i: number) => number, count: number, from: number, y: number): number {
  const above = rowsAbove(mid, count, y);
  return above > from ? above - 1 : above;
}

/** Which way row `i` shifts (-1 up, 1 down, 0 stays) while row `from` is dragged to `to`. */
export function shift(i: number, from: number, to: number): -1 | 0 | 1 {
  if (from < to && i > from && i <= to) return -1;
  if (to < from && i >= to && i < from) return 1;
  return 0;
}

/** Where row `i` is once row `from` has moved to `to`. */
export const landed = (i: number, from: number, to: number) => (i === from ? to : i + shift(i, from, to));

/** How near a list's edge (px) a drag scrolls it, and how fast at the edge itself (px a second). */
export const EDGE = 64;
const SPEED = 900;

/**
 * How fast a list from `top` to `bottom` scrolls (px a second, up negative) under a drag at `y`, `moved` px
 * from where it began: only towards an edge, so picking up a row that lies near one doesn't start it.
 */
export function edgeSpeed(y: number, top: number, bottom: number, moved: number): number {
  const zone = Math.min(EDGE, (bottom - top) / 4);
  const near = moved < 0 ? top + zone - y : moved > 0 ? y - (bottom - zone) : 0;
  return near > 0 ? Math.sign(moved) * SPEED * Math.min(1, near / zone) : 0;
}

/** The Alt+Arrow target for a key, or null when it isn't a reorder key or would leave the list. */
export function keyTarget(e: { key: string; altKey: boolean }, from: number, count: number): number | null {
  if (!e.altKey) return null;
  const to = e.key === 'ArrowUp' ? from - 1 : e.key === 'ArrowDown' ? from + 1 : -1;
  return to >= 0 && to < count ? to : null;
}
