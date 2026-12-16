"use client";

import { useState } from "react";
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

function uniqueById<T extends { id: string }>(rows: T[]): T[] {
  return Array.from(new Map(rows.map((row) => [row.id, row])).values());
}

function Dashboard() {
  // Rendered inside <AuthGate>, so identity is non-null here.
  const identity = useIdentity();
  const userId = identity?.userId ?? "";
  const name = identity?.name ?? "you";
  const [tab, setTab] = useState<MarketTab>("waiting");
  const [busyId, setBusyId] = useState<string | null>(null);
  const [accepting, setAccepting] = useState<Offer | null>(null);

  // Three live queries. Listings and offers are public-read and narrowed to
  // this user in memory; Watch is policy-scoped to its owner. A new offer on
  // one of your listings, or a seller answering yours, updates in place.
  const { data: listings } = db.useQuery<Listing>("Listing", { orderBy: { createdAt: "desc" } });
  const { data: offers, loading: offersLoading } = db.useQuery<Offer>("Offer", { orderBy: { createdAt: "desc" } });
  const { data: watching } = db.useQuery<Watch>("Watch", { where: { userId }, orderBy: { createdAt: "desc" } });

  const allListings = uniqueById(listings ?? []);
  const listingById = new Map(allListings.map((l) => [l.id, l]));
  const myListings = allListings.filter((l) => l.sellerId === userId);
  const allOffers = uniqueById(offers ?? []);
  const sent = allOffers.filter((o) => o.buyerId === userId);
  const waiting = allOffers.filter((o) => o.sellerId === userId && o.status === "pending");
  const watchlist = uniqueById(watching ?? []);
  const acceptingLive = accepting ? allOffers.find((o) => o.id === accepting.id) : undefined;
  const isNew = useArrivals(
    allOffers.map((o) => o.id),
    !offersLoading,
  );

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
          ["Listed", myListings.filter((l) => l.status === "active").length],
          ["Offers waiting", waiting.length],
          ["Offers sent", sent.length],
          ["Watching", watchlist.length],
        ]}
      />

      <MarketTabs
        value={tab}
        onValueChange={setTab}
        waiting={waiting}
        listings={myListings}
        sent={sent}
        watching={watchlist}
        listingById={listingById}
        pendingFor={(id) => waiting.filter((o) => o.listingId === id).length}
        busyId={busyId}
        isNew={isNew}
        onAccept={setAccepting}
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
