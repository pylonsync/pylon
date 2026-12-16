import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { money, type Offer } from "@/client/market";
import { StatusBadge } from "./status-badge";

/**
 * The buyer's box on a listing page. It shows the buyer's own offer when
 * there is one, a sold notice when the listing sold, or Buy now and Make an offer.
 */
export function BuyBox({
  sellerName,
  myOffer,
  isSold,
  onBuy,
  onOffer,
}: {
  sellerName: string;
  /** The signed-in buyer's offer on this listing, if any. */
  myOffer?: Offer;
  isSold: boolean;
  onBuy: () => void;
  onOffer: () => void;
}) {
  if (myOffer) {
    const bought = myOffer.message === "Bought at list price";
    return (
      <Card>
        <CardHeader>
          <div className="flex items-center justify-between gap-3">
            <CardTitle className="text-sm">{bought ? "You bought this item" : "Your offer"}</CardTitle>
            <StatusBadge status={myOffer.status} />
          </div>
        </CardHeader>
        <CardContent className="flex flex-col gap-3">
          <p className="text-[32px] font-semibold leading-none tabular-nums tracking-[-0.02em]">
            {money(myOffer.amount)}
          </p>
          <p className="text-sm text-muted-foreground">
            {myOffer.status === "pending"
              ? `The offer went to ${sellerName}. The answer shows here when they respond.`
              : myOffer.status === "accepted"
                ? `${bought ? "The purchase is confirmed." : `${sellerName} accepted.`} Arrange payment and pickup with the seller.`
                : `${sellerName} declined this offer.`}
          </p>
          {myOffer.status === "declined" && !isSold ? (
            <Button variant="outline" className="h-10 self-start rounded-full px-4" onClick={onOffer}>
              Make a new offer
            </Button>
          ) : null}
        </CardContent>
      </Card>
    );
  }

  if (isSold) {
    return (
      <Card>
        <CardHeader>
          <CardTitle className="font-display text-2xl font-normal">This item sold</CardTitle>
          <CardDescription>The seller accepted an offer. Other listings are on the home page.</CardDescription>
        </CardHeader>
      </Card>
    );
  }

  return (
    <Card>
      <CardContent className="flex flex-col gap-2 sm:flex-row">
        <Button className="h-12 flex-1 rounded-full text-[15px]" onClick={onBuy}>
          Buy now
        </Button>
        <Button variant="outline" className="h-12 flex-1 rounded-full text-[15px]" onClick={onOffer}>
          Make an offer
        </Button>
      </CardContent>
    </Card>
  );
}
