import { query, v } from "@pylonsync/functions";
import { MAX_LISTING_IDS, type MarketCounts } from "../lib/market-counts";

// myMarketCounts — the counts on the "Your market" dashboard, for the signed-in
// user. Each is a count in the database, so the numbers are right however many
// rows the dashboard has loaded. `listingIds` asks for the pending offers on
// those listings of yours (the offer pill on each listing card).
export default query({
  auth: "user",
  args: { listingIds: v.optional(v.array(v.string())) },
  async handler(ctx, args): Promise<MarketCounts> {
    const me = ctx.auth.userId;
    const pendingByListing: Record<string, number> = {};
    for (const listingId of [...new Set(args.listingIds ?? [])].slice(0, MAX_LISTING_IDS)) {
      pendingByListing[listingId] = await ctx.db.count("Offer", { listingId, sellerId: me, status: "pending" });
    }
    return {
      listed: await ctx.db.count("Listing", { sellerId: me, status: "active" }),
      listings: await ctx.db.count("Listing", { sellerId: me }),
      waiting: await ctx.db.count("Offer", { sellerId: me, status: "pending" }),
      sent: await ctx.db.count("Offer", { buyerId: me }),
      // Watch rows are readable only by their owner, so a count needs the
      // unsafe reader. The filter on the caller's own id is the gate.
      watching: await ctx.db.unsafe.count("Watch", { userId: me }),
      pendingByListing,
    };
  },
});
