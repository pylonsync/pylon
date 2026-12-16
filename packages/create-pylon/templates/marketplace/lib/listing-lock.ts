import type { MutationCtx } from "@pylonsync/functions";

type Ctx = Pick<MutationCtx, "db" | "error">;

/** Rows a server function reads at a time when it changes many. */
export const BATCH = 200;

export interface LockedListing {
  id: string;
  title: string;
  price: number;
  sellerId: string;
  status: string;
}

/**
 * Lock one listing for the rest of the transaction and read it again.
 *
 * makeOffer, buyNow and respondToOffer all call this first, so an offer cannot
 * land on a listing while another request sells it, and two buyers cannot
 * both buy it.
 */
export async function lockListing(ctx: Ctx, listingId: string): Promise<LockedListing> {
  await ctx.db.advisoryLock(`listing:${listingId}`);
  const listing = (await ctx.db.get("Listing", listingId)) as LockedListing | null;
  if (!listing) throw ctx.error("NOT_FOUND", "This listing does not exist.");
  return listing;
}

/** `lockListing`, and refuse a listing that is no longer for sale. */
export async function lockActiveListing(ctx: Ctx, listingId: string): Promise<LockedListing> {
  const listing = await lockListing(ctx, listingId);
  if (listing.status !== "active") {
    throw ctx.error("INVALID_ARGS", "This listing sold. It is no longer for sale.");
  }
  return listing;
}

/**
 * Mark a listing sold and decline every offer on it that is still pending.
 * The caller holds the listing lock and has already accepted the winning
 * offer, so that offer is not pending.
 */
export async function closeListing(ctx: Ctx, listingId: string): Promise<void> {
  // Listing.status is readonly and Offer denies client writes. The caller's
  // checks are the gate.
  await ctx.db.unsafe.update("Listing", listingId, { status: "sold" });
  // Each pass declines the offers it read, so the next query returns the rest.
  // Stop on an empty answer only: the server can return fewer than BATCH.
  for (;;) {
    const pending = (await ctx.db.query("Offer", {
      listingId,
      status: "pending",
      $limit: BATCH,
    })) as unknown as { id: string }[];
    if (pending.length === 0) return;
    for (const offer of pending) await ctx.db.unsafe.update("Offer", offer.id, { status: "declined" });
  }
}
