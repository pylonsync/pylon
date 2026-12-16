"use client";

import { db } from "@pylonsync/react";
import { ActivityRail as Rail, ActivityRailSkeleton, ActivityStrip as Strip } from "@/components/market/activity";
import { useArrivals } from "@/components/market/use-arrivals";
import { activityEvents } from "@/lib/activity";
import { MarketProvider } from "./MarketProvider";
import type { Listing, Offer } from "./market";

// Live marketplace activity: new listings, offers, and sales, merged from two
// live queries. A row written in any tab (by any visitor) slides in at the
// top with a short highlight. Reads are public, so this runs for signed-out
// visitors on the guest session.
function useActivity(limit: number) {
  const { data: listingRows, loading } = db.useQuery<Listing>("Listing", { orderBy: { createdAt: "desc" } });
  const { data: offerRows } = db.useQuery<Offer>("Offer", { orderBy: { createdAt: "desc" }, limit: 40 });
  const listings = listingRows ?? [];
  const offers = offerRows ?? [];
  const events = activityEvents(listings, offers, limit);
  const isNew = useArrivals(
    events.map((e) => e.key),
    !loading,
  );
  return {
    events,
    isNew,
    forSale: listings.filter((l) => l.status === "active").length,
    openOffers: offers.filter((o) => o.status === "pending").length,
  };
}

function LiveRail() {
  const { events, isNew, forSale, openOffers } = useActivity(9);
  return <Rail events={events} isNew={isNew} forSale={forSale} openOffers={openOffers} />;
}

function LiveStrip() {
  const { events, isNew } = useActivity(8);
  return <Strip events={events} isNew={isNew} />;
}

export function ActivityRail() {
  return (
    <MarketProvider fallback={<ActivityRailSkeleton />}>
      <LiveRail />
    </MarketProvider>
  );
}

export function ActivityStrip() {
  return (
    <MarketProvider fallback={<div className="h-[52px]" />}>
      <LiveStrip />
    </MarketProvider>
  );
}
