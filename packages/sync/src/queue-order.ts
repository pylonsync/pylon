/**
 * Queue order: by queue time, then by op id. One queue gives out distinct
 * times; equal times come from different tabs, and the id puts them in
 * the same order in every tab. `MutationQueue` keeps its entries in this
 * order, and `LocalStore` applies queued writes in it.
 */
export function queueOrder(aAt: number, aId: string, bAt: number, bId: string): number {
  if (aAt !== bAt) return aAt - bAt;
  if (aId === bId) return 0;
  return aId < bId ? -1 : 1;
}

/**
 * 1 µs after `x`, or the next double when that does not change it. At the
 * largest finite double it stays there, so a queue time is never
 * infinite (equal times then order by id).
 */
export function advance(x: number): number {
  const t = x + 0.001;
  if (t > x && Number.isFinite(t)) return t;
  const up = nextUp(x);
  return Number.isFinite(up) ? up : x;
}

/** The smallest double above `x` (finite, not NaN). */
export function nextUp(x: number): number {
  return -nextDown(-x);
}

/** The largest double below `x` (finite, not NaN). */
export function nextDown(x: number): number {
  if (x === 0) return -Number.MIN_VALUE;
  const f = new Float64Array([x]);
  const bits = new BigUint64Array(f.buffer);
  // Positive: one step toward zero; negative: one step away from it.
  bits[0] = x > 0 ? bits[0]! - 1n : bits[0]! + 1n;
  return f[0]!;
}

/**
 * Queue times are valid within ±2^52 ms (about 142,000 years from 1970).
 * Larger ones come from a clock far off or from bad data: near the
 * largest double, later times cannot be told apart. A queue gives out no
 * time above the bound: once it reaches it, its writes share the bound
 * and go in op id order (the order a tab made its own writes in).
 */
const VALID_WITHIN = 2 ** 52;

/** The lowest valid queue time (`validTime`). */
export const LOWEST_TIME = -VALID_WITHIN;

/** The highest valid queue time (`validTime`). */
export const HIGHEST_TIME = VALID_WITHIN;

/** `at` when it is a finite time within ±2^52 ms; any other value counts
 *  as missing. */
export function validTime(at: number | undefined): number | undefined {
  return at !== undefined && Number.isFinite(at) && Math.abs(at) <= VALID_WITHIN ? at : undefined;
}
