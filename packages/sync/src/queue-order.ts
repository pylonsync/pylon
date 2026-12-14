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
