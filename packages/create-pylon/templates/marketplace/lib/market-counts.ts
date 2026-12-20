// The numbers on the "Your market" dashboard, as myMarketCounts returns
// them. Shared by the function and the client view.

export interface MarketCounts {
  /** Your listings that are still for sale. */
  listed: number;
  /** All your listings, sold or not. */
  listings: number;
  /** Pending offers on your listings. */
  waiting: number;
  /** Offers you made. */
  sent: number;
  /** Listings you saved. */
  watching: number;
  /** Pending offers on each listing the client asked about, by listing id. */
  pendingByListing: Record<string, number>;
}

/**
 * True when `value` is a myMarketCounts answer to a call for `listingIds`:
 * every count, also each pending count in the answer, is a whole number of
 * zero or more, and there is a pending count for each listing asked about. Anything else (an empty body reads as null)
 * counts as a failed call.
 */
export function isMarketCounts(value: unknown, listingIds: string[]): value is MarketCounts {
  if (!value || typeof value !== "object") return false;
  const v = value as Record<string, unknown>;
  const isCount = (n: unknown) => typeof n === "number" && Number.isInteger(n) && n >= 0;
  if (![v.listed, v.listings, v.waiting, v.sent, v.watching].every(isCount)) return false;
  const pending = v.pendingByListing;
  if (!pending || typeof pending !== "object" || Array.isArray(pending)) return false;
  if (!Object.values(pending).every(isCount)) return false;
  return listingIds.every((id) => Object.hasOwn(pending, id));
}

/** The most listings one call can ask about. */
export const MAX_LISTING_IDS = 100;

/** `ids` in groups of at most MAX_LISTING_IDS, one group for each call. */
export function listingIdBatches(ids: string[]): string[][] {
  const batches: string[][] = [];
  for (let i = 0; i < ids.length; i += MAX_LISTING_IDS) batches.push(ids.slice(i, i + MAX_LISTING_IDS));
  return batches.length > 0 ? batches : [[]];
}

/**
 * True when a list can show more rows. With the server count, while fewer
 * rows are loaded. Without it (it has not arrived or failed), while the list
 * is a full page or more, as more rows can follow.
 */
export function hasMoreRows(loaded: number, limit: number, count: number | null): boolean {
  if (loaded === 0) return false;
  return count === null ? loaded >= limit : loaded < count;
}
