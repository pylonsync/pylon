import { Inbox } from "lucide-react";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { EmptyState } from "@/components/empty-state";
import { money, timeAgo, type Offer } from "@/client/market";
import { percentOfAsk } from "@/lib/catalog";
import { cn } from "@/lib/utils";
import { OfferRowActions } from "./offer-row-actions";
import { PersonAvatar } from "./person-avatar";
import { StatusBadge } from "./status-badge";

/** The seller's view of a listing: every offer, with Accept and Decline on the pending ones. */
export function SellerOffers({
  offers,
  price,
  busyId,
  isNew,
  onAccept,
  onDecline,
}: {
  offers: Offer[];
  price: number;
  busyId: string | null;
  isNew: (id: string) => boolean;
  onAccept: (offer: Offer) => void;
  onDecline: (offer: Offer) => void;
}) {
  const pending = offers.filter((o) => o.status === "pending");
  return (
    <section aria-labelledby="seller-offers-heading">
      <Card>
        <CardHeader className="flex items-baseline justify-between">
          <CardTitle id="seller-offers-heading" className="text-base">
            Offers on your listing
          </CardTitle>
          <span className="text-[13px] text-muted-foreground">{pending.length} waiting</span>
        </CardHeader>
        <CardContent>
          {offers.length === 0 ? (
            <EmptyState
              icon={<Inbox />}
              title="No offers yet"
              description="A new offer shows here when a buyer sends one."
              className="py-6"
            />
          ) : (
            <ul className="flex flex-col gap-2">
              {offers.map((o) => (
                <li
                  key={o.id}
                  className={cn(
                    "flex flex-wrap items-center gap-3 rounded-xl border bg-background p-3",
                    isNew(o.id) && "market-rise market-flash",
                  )}
                >
                  <PersonAvatar name={o.buyerName} />
                  <div className="min-w-0 flex-1">
                    <p className="flex items-center gap-2">
                      <span className="text-lg font-semibold tabular-nums">{money(o.amount)}</span>
                      <span className="text-xs tabular-nums text-muted-foreground">
                        {percentOfAsk(o.amount, price)}% of ask
                      </span>
                    </p>
                    <p className="truncate text-[13px] text-muted-foreground">
                      {o.buyerName} · {timeAgo(o.createdAt)}
                      {o.message ? ` · “${o.message}”` : ""}
                    </p>
                  </div>
                  {o.status === "pending" ? (
                    <OfferRowActions offer={o} busy={busyId === o.id} onAccept={onAccept} onDecline={onDecline} />
                  ) : (
                    <StatusBadge status={o.status} />
                  )}
                </li>
              ))}
            </ul>
          )}
        </CardContent>
      </Card>
    </section>
  );
}
