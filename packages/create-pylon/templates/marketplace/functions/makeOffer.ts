import { mutation, v } from "@pylonsync/functions";
import { lockActiveListing } from "../lib/listing-lock";

/**
 * Make an offer on a listing. Denormalizes the listing title + seller id
 * onto the offer so the seller's inbox + the buyer's "my offers" list can
 * render without a join.
 */

interface MakeOfferArgs {
  listingId: string;
  amount: number;
  message?: string;
  buyerName: string;
  _optimisticId?: string;
}

interface MakeOfferResult {
  id: string;
}

export default mutation<MakeOfferArgs, MakeOfferResult>({
  // Defaults to auth: "user" — only signed-in members can bid.
  args: {
    listingId: v.id("Listing"),
    amount: v.number(),
    message: v.optional(v.string()),
    buyerName: v.string(),
    // Threaded by db.useMutation({ optimistic }) so the server row reuses the
    // id of the optimistic ghost the client already painted — the broadcast
    // merges in place instead of flashing a temp row.
    _optimisticId: v.optional(v.string()),
  },
  async handler(ctx, args) {
    if (!ctx.auth.userId) throw ctx.error("UNAUTHENTICATED", "Sign in first.");

    if (!Number.isFinite(args.amount) || args.amount <= 0) {
      throw ctx.error("INVALID_ARGS", "Enter an offer greater than zero.");
    }
    // buyNow and respondToOffer take the same lock, so the offer cannot land
    // on a listing that sells while this runs.
    const listing = await lockActiveListing(ctx, args.listingId);
    if (listing.sellerId === ctx.auth.userId) {
      throw ctx.error("INVALID_ARGS", "You cannot make an offer on your own listing.");
    }

    // Offer denies client writes. The checks above are the gate.
    const id = await ctx.db.unsafe.insert("Offer", {
      id: args._optimisticId,
      listingId: args.listingId,
      listingTitle: listing.title,
      sellerId: listing.sellerId,
      buyerId: ctx.auth.userId,
      buyerName: args.buyerName || "anonymous",
      amount: Math.round(args.amount * 100) / 100,
      message: (args.message ?? "").trim(),
      status: "pending",
      createdAt: new Date().toISOString(),
    });
    return { id };
  },
});
