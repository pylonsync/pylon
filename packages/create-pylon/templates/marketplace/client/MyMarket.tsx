"use client";

import { useEffect, useRef, useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { Plus } from "lucide-react";
import { Spinner } from "@/components/ui/spinner";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { AcceptOfferDialog } from "@/components/market/accept-offer-dialog";
import { MarketStats } from "@/components/market/market-stats";
import { MarketTabs, type MarketTab } from "@/components/market/market-tabs";
import { useArrivals } from "@/components/market/use-arrivals";
import { AuthGate, MarketProvider, useIdentity } from "./MarketProvider";
import { SellButton } from "./SellSheet";
import { money, type Listing, type Offer, type Watch } from "./market";
import { useEntityChanges } from "./use-entity-changes";
import { hasMoreRows, type MarketCounts } from "@/lib/market-counts";
import { useMarketCounts } from "./use-market-counts";

function uniqueById<T extends { id: string }>(rows: T[]): T[] {
  return Array.from(new Map(rows.map((row) => [row.id, row])).values());
}

/** Rows each list shows at first, and adds on each "Show more". */
const PAGE = 24;

function Dashboard() {
  // Rendered inside <AuthGate>, so identity is non-null here.
  const identity = useIdentity();
  const userId = identity?.userId ?? "";
  const name = identity?.name ?? "you";
  const [tab, setTab] = useState<MarketTab>("waiting");
  const [busyId, setBusyId] = useState<string | null>(null);
  const [accepting, setAccepting] = useState<Offer | null>(null);
  const [limits, setLimits] = useState<Record<MarketTab, number>>({ waiting: PAGE, listings: PAGE, sent: PAGE, watching: PAGE });

  // Four live queries, each narrowed to this user and to the rows on screen.
  // A new offer on one of your listings, or a seller answering yours, updates
  // in place. The counts come from the server (myMarketCounts), so they stay
  // right when a list shows only its first rows.
  const newest = { createdAt: "desc" } as const;
  const { data: waitingRows, loading: waitingLoading } = db.useQuery<Offer>("Offer", {
    where: { sellerId: userId, status: "pending" },
    orderBy: newest,
    limit: limits.waiting,
  });
  const { data: listingRows } = db.useQuery<Listing>("Listing", {
    where: { sellerId: userId },
    orderBy: newest,
    limit: limits.listings,
  });
  const { data: sentRows, loading: sentLoading } = db.useQuery<Offer>("Offer", {
    where: { buyerId: userId },
    orderBy: newest,
    limit: limits.sent,
  });
  const { data: watchRows } = db.useQuery<Watch>("Watch", { where: { userId }, orderBy: newest, limit: limits.watching });

  const waiting = uniqueById(waitingRows ?? []);
  const myListings = uniqueById(listingRows ?? []);
  const sent = uniqueById(sentRows ?? []);
  const watchlist = uniqueById(watchRows ?? []);
  // The listings the offer and watch rows point to, for their photos and prices.
  const linkedIds = [...new Set([...waiting, ...sent, ...watchlist].map((row) => row.listingId))];
  const { data: linkedRows } = db.useQuery<Listing>("Listing", { where: { id: { $in: linkedIds } } });
  const listingById = new Map([...(linkedRows ?? []), ...myListings].map((l) => [l.id, l]));
  // The offer in the accept dialog, read by id, so its own status controls
  // the dialog wherever it sits in the loaded rows. Offers are public, so the
  // row must also be an offer on this user's listing.
  const { data: acceptingRow } = db.useQueryOne<Offer>("Offer", accepting?.id ?? "");
  const acceptingLive =
    accepting && acceptingRow?.id === accepting.id && acceptingRow.sellerId === userId ? acceptingRow : null;
  // An answered offer closes the dialog and is not opened again.
  useEffect(() => {
    if (acceptingLive && acceptingLive.status !== "pending") setAccepting(null);
  }, [acceptingLive]);
  // The account that opened the dialog. When another account signs in, the
  // dialog closes and is not opened again for the first account.
  const acceptingFor = useRef<string | null>(null);
  useEffect(() => {
    if (accepting && acceptingFor.current !== userId) setAccepting(null);
  }, [accepting, userId]);
  const offerCreatedAt = new Map([...waiting, ...sent].map((o) => [o.id, o.createdAt]));
  const isNew = useArrivals(
    [...waiting, ...sent].map((o) => o.id),
    !waitingLoading && !sentLoading,
    (id) => offerCreatedAt.get(id),
  );

  const changes = useEntityChanges(["Listing", "Offer", "Watch"]);
  const counts = useMarketCounts(
    myListings.map((l) => l.id),
    changes,
    userId,
  );
  // While the server counts are unknown, show the loaded rows. They agree
  // while a list is shorter than its first page.
  const shown: MarketCounts = counts ?? {
    listed: myListings.filter((l) => l.status === "active").length,
    listings: myListings.length,
    waiting: waiting.length,
    sent: sent.length,
    watching: watchlist.length,
    pendingByListing: {},
  };

  async function respond(offer: Offer, accept: boolean) {
    setBusyId(offer.id);
    try {
      await reportFailure(accept ? "The offer was not accepted" : "The offer was not declined", () =>
        callFn("respondToOffer", { offerId: offer.id, accept }),
      );
      toast.success(accept ? `Sold for ${money(offer.amount)}` : "Offer declined", { description: offer.listingTitle });
    } finally {
      setBusyId(null);
    }
  }

  const sellButton = (
    <SellButton className="h-11 rounded-full px-5">
      <Plus aria-hidden="true" />
      Sell an item
    </SellButton>
  );

  return (
    <div className="flex flex-col gap-8 pt-8 pb-6 sm:pt-10">
      <header className="flex flex-col items-start justify-between gap-5 sm:flex-row sm:items-end">
        <div>
          <h1 className="font-display text-[44px] leading-none sm:text-[52px]">Your market</h1>
          <p className="mt-3 text-sm text-muted-foreground">
            You are signed in as <span className="font-medium text-foreground">{name}</span>. Offers and sales update
            here live.
          </p>
        </div>
        {sellButton}
      </header>

      <MarketStats
        stats={[
          ["Listed", shown.listed],
          ["Offers waiting", shown.waiting],
          ["Offers sent", shown.sent],
          ["Watching", shown.watching],
        ]}
      />

      <MarketTabs
        value={tab}
        onValueChange={setTab}
        counts={{ waiting: shown.waiting, listings: shown.listings, sent: shown.sent, watching: shown.watching }}
        hasMore={{
          waiting: hasMoreRows(waiting.length, limits.waiting, counts?.waiting ?? null),
          listings: hasMoreRows(myListings.length, limits.listings, counts?.listings ?? null),
          sent: hasMoreRows(sent.length, limits.sent, counts?.sent ?? null),
          watching: hasMoreRows(watchlist.length, limits.watching, counts?.watching ?? null),
        }}
        onShowMore={(list) => setLimits((prev) => ({ ...prev, [list]: prev[list] + PAGE }))}
        waiting={waiting}
        listings={myListings}
        sent={sent}
        watching={watchlist}
        listingById={listingById}
        pendingFor={(id) => shown.pendingByListing[id] ?? 0}
        busyId={busyId}
        isNew={isNew}
        onAccept={(offer) => {
          acceptingFor.current = userId;
          setAccepting(offer);
        }}
        onDecline={(offer) => void respond(offer, false).catch(() => {})}
        sellAction={sellButton}
      />

      {/* The dialog closes when the offer stops being pending, for example when
          the buyer buys the listing at the asking price in another tab. */}
      <AcceptOfferDialog
        offer={acceptingLive?.status === "pending" ? acceptingLive : null}
        onOpenChange={(open) => {
          if (!open) setAccepting(null);
        }}
        onAccept={(offer) => respond(offer, true)}
      />
    </div>
  );
}

export function MyMarket() {
  return (
    <MarketProvider
      fallback={
        <div className="flex items-center gap-2 pt-10 text-sm text-muted-foreground">
          <Spinner />
          Loading your market
        </div>
      }
    >
      <AuthGate
        title="Sign in to open your dashboard"
        blurb="Your listings, offers, and saved items stay in sync here. The demo account is filled in."
        headingLevel={1}
      >
        <Dashboard />
      </AuthGate>
    </MarketProvider>
  );
}
