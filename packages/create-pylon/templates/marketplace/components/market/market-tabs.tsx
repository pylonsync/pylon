"use client";

import type { ReactNode } from "react";
import { Link } from "@pylonsync/react";
import { Heart, Inbox, Send, Tag } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import type { Listing, Offer, Watch } from "@/client/market";
import { InboundOfferList, MyListingGrid, SentOfferList, WatchList } from "./market-lists";
import { ShowMore } from "./show-more";

export type MarketTab = "waiting" | "listings" | "sent" | "watching";

/** The dashboard's four lists, one tab each, with a count on each tab. */
export function MarketTabs({
  value,
  onValueChange,
  counts,
  onShowMore,
  waiting,
  listings,
  sent,
  watching,
  listingById,
  pendingFor,
  busyId,
  isNew,
  onAccept,
  onDecline,
  sellAction,
}: {
  value: MarketTab;
  onValueChange: (tab: MarketTab) => void;
  /** The size of each list, counted on the server. A list shows "Show more" while it has loaded fewer rows. */
  counts: Record<MarketTab, number>;
  onShowMore: (tab: MarketTab) => void;
  waiting: Offer[];
  listings: Listing[];
  sent: Offer[];
  watching: Watch[];
  listingById: Map<string, Listing>;
  pendingFor: (listingId: string) => number;
  busyId: string | null;
  isNew: (id: string) => boolean;
  onAccept: (offer: Offer) => void;
  onDecline: (offer: Offer) => void;
  /** The control that opens the sell form, for the empty listings tab. */
  sellAction: ReactNode;
}) {
  const tabs: Array<{ value: MarketTab; label: string }> = [
    { value: "waiting", label: "Offers waiting" },
    { value: "listings", label: "Your listings" },
    { value: "sent", label: "Offers sent" },
    { value: "watching", label: "Watching" },
  ];
  const loaded: Record<MarketTab, number> = {
    waiting: waiting.length,
    listings: listings.length,
    sent: sent.length,
    watching: watching.length,
  };
  const more = (tab: MarketTab) =>
    loaded[tab] > 0 && loaded[tab] < counts[tab] ? <ShowMore onClick={() => onShowMore(tab)} /> : null;
  return (
    <Tabs value={value} onValueChange={(next) => onValueChange(next as MarketTab)} className="gap-5">
      <div className="hide-scrollbar -mx-4 overflow-x-auto px-4 sm:mx-0 sm:px-0">
        <TabsList variant="line" aria-label="Your market">
          {tabs.map((tab) => (
            <TabsTrigger key={tab.value} value={tab.value} className="shrink-0">
              {tab.label}
              <span className="tabular-nums text-muted-foreground">{counts[tab.value].toLocaleString("en-US")}</span>
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      <TabsContent value="waiting">
        {waiting.length === 0 ? (
          <Empty icon={<Inbox />} title="No offers waiting" description="A new offer on your listings shows here at once." />
        ) : (
          <>
            <InboundOfferList
              offers={waiting}
              listingById={listingById}
              busyId={busyId}
              isNew={isNew}
              onAccept={onAccept}
              onDecline={onDecline}
            />
            {more("waiting")}
          </>
        )}
      </TabsContent>
      <TabsContent value="listings">
        {listings.length === 0 ? (
          <Empty icon={<Tag />} title="Nothing listed yet" description="Post an item to receive offers." action={sellAction} />
        ) : (
          <>
            <MyListingGrid listings={listings} pendingFor={pendingFor} />
            {more("listings")}
          </>
        )}
      </TabsContent>
      <TabsContent value="sent">
        {sent.length === 0 ? (
          <Empty
            icon={<Send />}
            title="You have not made an offer"
            description="Open a listing and select Make an offer."
            action={
              <Button variant="outline" render={<Link href="/" />}>
                Browse listings
              </Button>
            }
          />
        ) : (
          <>
            <SentOfferList offers={sent} listingById={listingById} isNew={isNew} />
            {more("sent")}
          </>
        )}
      </TabsContent>
      <TabsContent value="watching">
        {watching.length === 0 ? (
          <Empty
            icon={<Heart />}
            title="Nothing saved yet"
            description="Select the heart on a listing to save it here. Only you can see this list."
          />
        ) : (
          <>
            <WatchList watches={watching} listingById={listingById} />
            {more("watching")}
          </>
        )}
      </TabsContent>
    </Tabs>
  );
}

function Empty(props: { icon: ReactNode; title: string; description: string; action?: ReactNode }) {
  return <EmptyState {...props} className="rounded-2xl border border-dashed" />;
}
