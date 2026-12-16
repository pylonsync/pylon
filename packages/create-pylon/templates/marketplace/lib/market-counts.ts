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

/** The most listings one call can ask about. */
export const MAX_LISTING_IDS = 100;
