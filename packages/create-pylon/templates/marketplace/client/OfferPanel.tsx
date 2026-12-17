"use client";

import { useEffect, useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { Skeleton } from "@/components/ui/skeleton";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { AcceptOfferDialog } from "@/components/market/accept-offer-dialog";
import { BuyBox } from "@/components/market/buy-box";
import { BuyDialog } from "@/components/market/buy-dialog";
import { OfferDialog } from "@/components/market/offer-dialog";
import { OfferHistory } from "@/components/market/offer-history";
import { SellerOffers } from "@/components/market/seller-offers";
import { useArrivals } from "@/components/market/use-arrivals";
import { MarketProvider, useIdentity } from "./MarketProvider";
import { SignInDialog } from "./SignInDialog";
import { money, type Offer } from "./market";

interface Props {
  listingId: string;
  sellerId: string;
  sellerName: string;
  title: string;
  price: number;
  status: "active" | "sold";
  initialOffers?: Offer[];
}

const newestFirst = (offers: Offer[]) => [...offers].sort((a, b) => b.createdAt.localeCompare(a.createdAt));

// Buy box + live offers for one listing. One live query (every offer on this
// listing) drives all of it: the buyer's own offer status, the public offer
// list, and the seller's accept/decline queue. An offer sent from any tab
// shows up here without a refresh.
function Panel(props: Props) {
  const { listingId, sellerId } = props;
  const identity = useIdentity();
  const isSeller = !!identity && identity.userId === sellerId;

  const { data, loading } = db.useQuery<Offer>("Offer", { where: { listingId }, orderBy: { createdAt: "desc" } });
  const offers = loading && (data ?? []).length === 0 ? newestFirst(props.initialOffers ?? []) : (data ?? []);
  const isNew = useArrivals(offers.map((o) => o.id));
  const isSold = props.status === "sold" || offers.some((o) => o.status === "accepted");

  if (isSeller) return <SellerPanel offers={offers} price={props.price} isNew={isNew} />;

  const myOffer = identity ? offers.find((o) => o.buyerId === identity.userId) : undefined;
  return (
    <div className="flex flex-col gap-8">
      <BuyerPanel {...props} myOffer={myOffer} isSold={isSold} />
      <OfferHistory offers={offers} price={props.price} isNew={isNew} />
    </div>
  );
}

function SellerPanel({ offers, price, isNew }: { offers: Offer[]; price: number; isNew: (id: string) => boolean }) {
  const [busyId, setBusyId] = useState<string | null>(null);
  const [accepting, setAccepting] = useState<Offer | null>(null);

  // The direct function call stays reliable across dev-server reconnects;
  // the live query applies the offer + listing updates when the server
  // broadcasts them.
  async function respond(offer: Offer, accept: boolean) {
    setBusyId(offer.id);
    try {
      await reportFailure(accept ? "The offer was not accepted" : "The offer was not declined", () =>
        callFn("respondToOffer", { offerId: offer.id, accept }),
      );
      toast.success(accept ? `Sold for ${money(offer.amount)}` : "Offer declined");
    } finally {
      setBusyId(null);
    }
  }

  // The dialog closes when the offer stops being pending, for example when
  // a buyer buys the listing at the asking price in another tab.
  const live = accepting ? offers.find((o) => o.id === accepting.id) : undefined;

  return (
    <>
      <SellerOffers
        offers={offers}
        price={price}
        busyId={busyId}
        isNew={isNew}
        onAccept={setAccepting}
        onDecline={(offer) => void respond(offer, false).catch(() => {})}
      />
      <AcceptOfferDialog
        offer={live?.status === "pending" ? live : null}
        onOpenChange={(open) => {
          if (!open) setAccepting(null);
        }}
        onAccept={(offer) => respond(offer, true)}
      />
    </>
  );
}

function BuyerPanel({
  listingId,
  title,
  sellerId,
  sellerName,
  price,
  myOffer,
  isSold,
}: Props & { myOffer?: Offer; isSold: boolean }) {
  const identity = useIdentity();
  const userId = identity?.userId ?? "";
  const name = identity?.name ?? "you";
  const [open, setOpen] = useState<"offer" | "buy" | "signin" | null>(null);

  // db.useMutation paints the Offer into the local store the moment the
  // buyer submits (the `optimistic` row), so "Your offer" renders before the
  // server answers. makeOffer reuses the same id (threaded as
  // _optimisticId), so the server row replaces it in place; on failure the
  // engine rolls it back.
  const makeOffer = db.useMutation<
    { listingId: string; amount: number; message: string; buyerName: string },
    { id: string }
  >("makeOffer", {
    optimistic: (args, ctx) => ({
      entity: "Offer",
      data: {
        id: ctx.id,
        listingId,
        listingTitle: title,
        sellerId,
        buyerId: userId,
        buyerName: name,
        amount: args.amount,
        message: args.message,
        status: "pending",
        createdAt: ctx.now,
      },
    }),
  });

  // Buy now: the optimistic row is an accepted offer at the asking price;
  // the server marks the listing sold and declines the other offers.
  const buyNow = db.useMutation<{ listingId: string; buyerName: string }, { id: string }>("buyNow", {
    optimistic: (_args, ctx) => ({
      entity: "Offer",
      data: {
        id: ctx.id,
        listingId,
        listingTitle: title,
        sellerId,
        buyerId: userId,
        buyerName: name,
        amount: price,
        message: "Bought at list price",
        status: "accepted",
        createdAt: ctx.now,
      },
    }),
  });

  function start(next: "offer" | "buy") {
    setOpen(identity ? next : "signin");
  }

  async function buy() {
    await reportFailure("The purchase did not go through", () => buyNow.mutate({ listingId, buyerName: name }));
    toast.success("Purchase confirmed", { description: `${title} is yours. Arrange pickup with ${sellerName}.` });
  }

  async function offer({ amount, message }: { amount: number; message: string }) {
    await reportFailure("The offer was not sent", () =>
      makeOffer.mutate({ listingId, amount, message, buyerName: name }),
    );
    toast.success("Offer sent", { description: `${money(amount)} to ${sellerName}.` });
  }

  // A declined offer lets the buyer try again, so the box goes back to idle.
  const shown = myOffer && myOffer.status === "declined" && open === "offer" ? undefined : myOffer;
  // An offer sent from another tab is pending here too: the offer dialog
  // closes, so the buyer does not send a second one. This tab's own offer is
  // pending (optimistic) while it sends; the dialog closes when it resolves.
  const offerPending = myOffer?.status === "pending" && !makeOffer.loading;
  useEffect(() => {
    if (offerPending) setOpen((current) => (current === "offer" ? null : current));
  }, [offerPending]);
  const close = (next: boolean) => {
    if (!next) setOpen(null);
  };

  return (
    <>
      <BuyBox
        sellerName={sellerName}
        myOffer={shown}
        isSold={isSold}
        onBuy={() => start("buy")}
        onOffer={() => start("offer")}
      />
      {/* A sold listing takes no purchase or offer, so both dialogs close when it sells. */}
      <BuyDialog open={open === "buy" && !isSold} onOpenChange={close} title={title} price={price} onBuy={buy} />
      <OfferDialog
        open={open === "offer" && !isSold && !offerPending}
        onOpenChange={close}
        title={title}
        price={price}
        sellerName={sellerName}
        buyerName={name}
        sending={makeOffer.loading}
        onSubmit={offer}
      />
      <SignInDialog
        open={open === "signin"}
        onOpenChange={close}
        title="Sign in to buy or make an offer"
        blurb="The demo account is filled in. Select Log in to continue."
      />
    </>
  );
}

export function OfferPanel(props: Props) {
  return (
    <MarketProvider
      fallback={
        <div className="flex flex-col gap-8">
          <div className="flex flex-col gap-2 rounded-xl border p-4 sm:flex-row">
            <Skeleton className="h-12 flex-1 rounded-full" />
            <Skeleton className="h-12 flex-1 rounded-full" />
          </div>
          <OfferHistory offers={newestFirst(props.initialOffers ?? [])} price={props.price} />
        </div>
      }
    >
      <Panel {...props} />
    </MarketProvider>
  );
}
