import type { Listing, Offer } from "../client/market";

// One line in the live activity feed: a listing posted, an offer sent, or a sale.
export type ActivityEvent = {
  key: string;
  kind: "listed" | "offer" | "sold";
  at: string;
  listing?: Listing;
  title: string;
  href: string;
  who: string;
  amount: number;
};

/** The newest listings, offers, and sales, merged and sorted newest first. */
export function activityEvents(listings: Listing[], offers: Offer[], limit: number): ActivityEvent[] {
  const byId = new Map(listings.map((l) => [l.id, l]));
  return [
    ...listings.slice(0, 20).map((l) => ({
      key: `l-${l.id}`,
      kind: "listed" as const,
      at: l.createdAt,
      listing: l,
      title: l.title,
      href: `/listing/${l.slug || l.id}`,
      who: l.sellerName,
      amount: l.price,
    })),
    ...offers.map((o) => {
      const listing = byId.get(o.listingId);
      return {
        key: `o-${o.id}`,
        kind: o.status === "accepted" ? ("sold" as const) : ("offer" as const),
        at: o.createdAt,
        listing,
        title: o.listingTitle,
        href: `/listing/${listing?.slug || o.listingId}`,
        who: o.buyerName,
        amount: o.amount,
      };
    }),
  ]
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at))
    .slice(0, limit);
}
