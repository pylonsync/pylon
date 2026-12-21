import { mutation, v } from "@pylonsync/functions";
import { closeListing, lockActiveListing } from "../lib/listing-lock";

/**
 * Buy a listing outright at its asking price. Records the purchase as an
 * accepted Offer (so it shows up in both parties' views exactly like a
 * negotiated sale), marks the listing sold, and declines any other pending
 * offers. The cross-entity, multi-row work is why this is a function rather
 * than a plain db.insert.
 */

interface BuyNowArgs {
  listingId: string;
  buyerName: string;
  _optimisticId?: string;
}

interface BuyNowResult {
  id: string;
}

export default mutation<BuyNowArgs, BuyNowResult>({
  // Defaults to auth: "user" — only signed-in members can buy.
  args: {
    listingId: v.id("Listing"),
    buyerName: v.string(),
    // Threaded by db.useMutation({ optimistic }) so the server's accepted
    // Offer reuses the id of the optimistic ghost the client painted.
    _optimisticId: v.optional(v.string()),
  },
  async handler(ctx, args) {
    if (!ctx.auth.userId) throw ctx.error("UNAUTHENTICATED", "Sign in first.");

    const listing = await lockActiveListing(ctx, args.listingId);
    if (listing.sellerId === ctx.auth.userId) {
      throw ctx.error("INVALID_ARGS", "You cannot buy your own listing.");
    }

    // Offer denies client writes. The checks above are the gate.
    const id = await ctx.db.unsafe.insert("Offer", {
      id: args._optimisticId,
      listingId: args.listingId,
      listingTitle: listing.title,
      sellerId: listing.sellerId,
      buyerId: ctx.auth.userId,
      buyerName: args.buyerName || "anonymous",
      amount: listing.price,
      message: "Bought at list price",
      status: "accepted",
      createdAt: new Date().toISOString(),
    });
    await closeListing(ctx, args.listingId);
    return { id };
  },
});
