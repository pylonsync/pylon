import { Inbox } from "lucide-react";
import { EmptyState } from "@/components/empty-state";
import { money, timeAgo, type Offer } from "@/client/market";
import { percentOfAsk } from "@/lib/catalog";
import { cn } from "@/lib/utils";
import { PersonAvatar } from "./person-avatar";
import { StatusBadge } from "./status-badge";

/** The public list of offers on a listing, newest first. Shows the six newest. */
export function OfferHistory({
  offers,
  price,
  isNew = () => false,
}: {
  offers: Offer[];
  price: number;
  /** True for an offer that arrived after the first render. */
  isNew?: (id: string) => boolean;
}) {
  const pending = offers.filter((o) => o.status === "pending").length;
  return (
    <section aria-labelledby="offers-heading">
      <div className="flex items-baseline justify-between">
        <h2 id="offers-heading" className="text-base font-semibold">
          Offers
        </h2>
        <p className="text-[13px] text-muted-foreground">
          {pending} open · {offers.length} total
        </p>
      </div>
      {offers.length === 0 ? (
        <EmptyState
          icon={<Inbox />}
          title="No offers yet"
          description="A new offer shows here when a buyer sends one."
          className="mt-3 rounded-2xl border border-dashed py-8"
        />
      ) : (
        <ol aria-live="polite" className="mt-3 flex flex-col">
          {offers.slice(0, 6).map((o) => (
            <li
              key={o.id}
              className={cn(
                "flex items-center gap-3 rounded-xl border-b px-2 py-2.5 last:border-b-0",
                isNew(o.id) && "market-rise market-flash",
              )}
            >
              <PersonAvatar name={o.buyerName} />
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm">
                  <span className="font-medium">{o.buyerName}</span>{" "}
                  <span className="text-muted-foreground">
                    {o.message === "Bought at list price" ? "bought it" : "offered"}
                  </span>
                </p>
                <p className="text-xs text-muted-foreground">{timeAgo(o.createdAt)}</p>
              </div>
              <div className="text-right">
                <p className="text-sm font-semibold tabular-nums">{money(o.amount)}</p>
                <p className="text-[11px] tabular-nums text-muted-foreground">{percentOfAsk(o.amount, price)}% of ask</p>
              </div>
              <StatusBadge status={o.status} />
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
