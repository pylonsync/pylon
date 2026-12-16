import { Link } from "@pylonsync/react";
import { Badge } from "@/components/ui/badge";
import { money, timeAgo, type Listing, type Offer, type Watch } from "@/client/market";
import { percentOfAsk } from "@/lib/catalog";
import { cn } from "@/lib/utils";
import { ListingThumb } from "./listing-thumb";
import { OfferRowActions } from "./offer-row-actions";
import { StatusBadge } from "./status-badge";

const hrefFor = (listing: Listing | undefined, id: string) => `/listing/${listing?.slug || id}`;

/** Offers waiting for the seller, each with Accept and Decline. */
export function InboundOfferList({
  offers,
  listingById,
  busyId,
  isNew,
  onAccept,
  onDecline,
}: {
  offers: Offer[];
  listingById: Map<string, Listing>;
  busyId: string | null;
  isNew: (id: string) => boolean;
  onAccept: (offer: Offer) => void;
  onDecline: (offer: Offer) => void;
}) {
  return (
    <ul className="flex flex-col gap-2" aria-live="polite">
      {offers.map((offer) => {
        const listing = listingById.get(offer.listingId);
        return (
          <li
            key={offer.id}
            className={cn(
              "flex flex-wrap items-center gap-4 rounded-2xl border bg-card p-3 pr-4",
              isNew(offer.id) && "market-rise market-flash",
            )}
          >
            <Link href={hrefFor(listing, offer.listingId)} seed={listing} className="flex min-w-0 flex-1 items-center gap-3">
              <ListingThumb listing={listing} className="h-16 w-[52px]" />
              <span className="min-w-0">
                <span className="block truncate text-sm font-medium">{offer.listingTitle}</span>
                <span className="block truncate text-[13px] text-muted-foreground">
                  {offer.buyerName} · {timeAgo(offer.createdAt)}
                  {offer.message ? ` · “${offer.message}”` : ""}
                </span>
              </span>
            </Link>
            <span className="text-right">
              <span className="block text-lg font-semibold leading-tight tabular-nums">{money(offer.amount)}</span>
              {listing ? (
                <span className="block text-[11px] tabular-nums text-muted-foreground">
                  {percentOfAsk(offer.amount, listing.price)}% of {money(listing.price)}
                </span>
              ) : null}
            </span>
            <OfferRowActions offer={offer} busy={busyId === offer.id} onAccept={onAccept} onDecline={onDecline} />
          </li>
        );
      })}
    </ul>
  );
}

/** The seller's listings as photo tiles, with a sold or offer-count badge. */
export function MyListingGrid({ listings, pendingFor }: { listings: Listing[]; pendingFor: (id: string) => number }) {
  return (
    <ul className="grid grid-cols-2 gap-x-3 gap-y-5 sm:grid-cols-4 lg:grid-cols-5">
      {listings.map((l) => {
        const waiting = pendingFor(l.id);
        return (
          <li key={l.id}>
            <Link href={hrefFor(l, l.id)} seed={l} className="group block">
              <span className="relative block">
                <ListingThumb listing={l} sizes="200px" className="aspect-[4/5] w-full rounded-xl" />
                {l.status === "sold" ? (
                  <Badge className="absolute top-2 left-2">Sold</Badge>
                ) : waiting > 0 ? (
                  <Badge className="absolute top-2 left-2 bg-white text-neutral-900">
                    <span className="size-1.5 rounded-full bg-signal" aria-hidden="true" />
                    {waiting} {waiting === 1 ? "offer" : "offers"}
                  </Badge>
                ) : null}
              </span>
              <span className="mt-2 block text-sm font-semibold tabular-nums">{money(l.price)}</span>
              <span className="block truncate text-[13px] text-muted-foreground group-hover:text-foreground">
                {l.title}
              </span>
            </Link>
          </li>
        );
      })}
    </ul>
  );
}

/** Offers the user sent, with each offer's status. */
export function SentOfferList({
  offers,
  listingById,
  isNew,
}: {
  offers: Offer[];
  listingById: Map<string, Listing>;
  isNew: (id: string) => boolean;
}) {
  return (
    <ul className="flex flex-col divide-y rounded-2xl border bg-card">
      {offers.map((o) => {
        const listing = listingById.get(o.listingId);
        return (
          <li key={o.id} className={cn(isNew(o.id) && "market-flash")}>
            <Link href={hrefFor(listing, o.listingId)} seed={listing} className="flex items-center gap-3 p-3">
              <ListingThumb listing={listing} className="h-12 w-10" />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-sm font-medium">{o.listingTitle}</span>
                <span className="block text-xs text-muted-foreground">{timeAgo(o.createdAt)}</span>
              </span>
              <span className="text-sm font-semibold tabular-nums">{money(o.amount)}</span>
              <StatusBadge status={o.status} />
            </Link>
          </li>
        );
      })}
    </ul>
  );
}

/** The user's private watchlist. */
export function WatchList({ watches, listingById }: { watches: Watch[]; listingById: Map<string, Listing> }) {
  return (
    <ul className="flex flex-col divide-y rounded-2xl border bg-card">
      {watches.map((w) => {
        const listing = listingById.get(w.listingId);
        return (
          <li key={w.id}>
            <Link href={hrefFor(listing, w.listingId)} seed={listing} className="flex items-center gap-3 p-3">
              <ListingThumb listing={listing} className="h-12 w-10" />
              <span className="min-w-0 flex-1 truncate text-sm font-medium">{w.listingTitle}</span>
              {listing ? <span className="text-sm font-semibold tabular-nums">{money(listing.price)}</span> : null}
              {listing?.status === "sold" ? <StatusBadge status="sold" /> : null}
            </Link>
          </li>
        );
      })}
    </ul>
  );
}
