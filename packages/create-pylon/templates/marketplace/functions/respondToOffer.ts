import { mutation, v } from "@pylonsync/functions";
import { closeListing, lockListing } from "../lib/listing-lock";

/**
 * Seller accepts or declines an offer. Accepting is the interesting path:
 * it marks the offer accepted, flips the listing to "sold", and declines
 * every other pending offer on that listing — all in one mutation, fanned
 * out to every watching tab by the change log.
 *
 * Ownership is enforced here (not in a policy expression) because the rule
 * spans two entities: "the caller must own the LISTING the OFFER points at."
 */

interface RespondToOfferArgs {
  offerId: string;
  accept: boolean;
}

interface RespondToOfferResult {
  accepted: boolean;
}

export default mutation<RespondToOfferArgs, RespondToOfferResult>({
  // Defaults to auth: "user" — only the signed-in seller responds.
  args: {
    offerId: v.id("Offer"),
    accept: v.boolean(),
  },
  async handler(ctx, args) {
    if (!ctx.auth.userId) throw ctx.error("UNAUTHENTICATED", "Sign in first.");

    type OfferRow = { id: string; listingId: string; sellerId: string; status: string };
    const first = (await ctx.db.get("Offer", args.offerId)) as OfferRow | null;
    if (!first) throw ctx.error("NOT_FOUND", "This offer does not exist.");
    // makeOffer and buyNow take the same lock. Read the offer again under it:
    // a purchase that finished meanwhile has declined it.
    await lockListing(ctx, first.listingId);
    const offer = (await ctx.db.get("Offer", args.offerId)) as OfferRow | null;
    if (!offer) throw ctx.error("NOT_FOUND", "This offer does not exist.");
    if (offer.sellerId !== ctx.auth.userId) {
      throw ctx.error("UNAUTHORIZED", "Only the seller can answer this offer.");
    }
    if (offer.status !== "pending") {
      throw ctx.error("INVALID_ARGS", "This offer has an answer already.");
    }

    // Offer denies client writes. The checks above are the gate.
    if (!args.accept) {
      await ctx.db.unsafe.update("Offer", args.offerId, { status: "declined" });
      return { accepted: false };
    }
    await ctx.db.unsafe.update("Offer", args.offerId, { status: "accepted" });
    await closeListing(ctx, offer.listingId);
    return { accepted: true };
  },
});
