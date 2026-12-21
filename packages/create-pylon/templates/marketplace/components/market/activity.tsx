import { Link } from "@pylonsync/react";
import { Badge } from "@/components/ui/badge";
import { Card, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { money, timeAgo } from "@/client/market";
import type { ActivityEvent } from "@/lib/activity";
import { cn } from "@/lib/utils";
import { ListingThumb } from "./listing-thumb";
import { LiveDot } from "./live-dot";

function Sentence({ event }: { event: ActivityEvent }) {
  if (event.kind === "listed") {
    return (
      <>
        <span className="font-medium text-foreground">{event.who}</span> listed{" "}
        <span className="text-foreground">{event.title}</span>
      </>
    );
  }
  if (event.kind === "sold") {
    return (
      <>
        <span className="text-foreground">{event.title}</span> sold for{" "}
        <span className="font-medium tabular-nums text-foreground">{money(event.amount)}</span>
      </>
    );
  }
  return (
    <>
      <span className="font-medium text-foreground">{event.who}</span> offered{" "}
      <span className="font-medium tabular-nums text-foreground">{money(event.amount)}</span> on{" "}
      <span className="text-foreground">{event.title}</span>
    </>
  );
}

const KIND_LABEL = { listed: "Listed", offer: "Offer", sold: "Sold" } as const;

function KindBadge({ kind }: { kind: ActivityEvent["kind"] }) {
  return (
    <Badge variant={kind === "sold" ? "default" : kind === "offer" ? "outline" : "secondary"} className="h-4 px-1.5 text-[10px]">
      {KIND_LABEL[kind]}
    </Badge>
  );
}

/** The activity panel beside the browse grid on wide screens. */
export function ActivityRail({
  events,
  forSale,
  openOffers,
  isNew,
}: {
  events: ActivityEvent[];
  forSale: number;
  openOffers: number;
  /** True for an event that arrived after the first render. */
  isNew: (key: string) => boolean;
}) {
  return (
    <section aria-labelledby="activity-heading">
    <Card className="gap-3 pb-2">
      <CardHeader>
        <CardTitle id="activity-heading" className="flex items-center gap-2 text-sm">
          <LiveDot />
          Live activity
        </CardTitle>
      </CardHeader>
      <dl className="mx-4 grid grid-cols-2 gap-px overflow-hidden rounded-xl bg-border">
        <div className="bg-card px-3 py-2.5">
          <dt className="text-xs text-muted-foreground">For sale</dt>
          <dd className="font-display text-[28px] leading-8 tabular-nums">{forSale}</dd>
        </div>
        <div className="bg-card px-3 py-2.5">
          <dt className="text-xs text-muted-foreground">Open offers</dt>
          <dd className="font-display text-[28px] leading-8 tabular-nums">{openOffers}</dd>
        </div>
      </dl>
      <ol aria-live="polite" className="flex flex-col px-2">
        {events.map((event) => {
          const fresh = isNew(event.key);
          return (
            <li key={event.key} className={cn(fresh && "market-rise")}>
              <Link
                href={event.href}
                seed={event.listing}
                className={cn(
                  "flex items-start gap-3 rounded-xl px-2 py-2 transition-colors hover:bg-accent",
                  fresh && "market-flash",
                )}
              >
                <ListingThumb listing={event.listing} sizes="48px" className="h-[50px] w-10" />
                <span className="min-w-0 flex-1">
                  <span className="line-clamp-2 text-[13px] leading-[18px] text-muted-foreground">
                    <Sentence event={event} />
                  </span>
                  <span className="mt-1 flex items-center gap-2">
                    <KindBadge kind={event.kind} />
                    <span className="text-[11px] text-muted-foreground">{timeAgo(event.at)}</span>
                  </span>
                </span>
              </Link>
            </li>
          );
        })}
      </ol>
    </Card>
    </section>
  );
}

/** The activity row above the grid on narrow screens. It scrolls sideways. */
export function ActivityStrip({ events, isNew }: { events: ActivityEvent[]; isNew: (key: string) => boolean }) {
  if (events.length === 0) return null;
  return (
    <section aria-label="Live activity" className="-mx-4 sm:-mx-8">
      <ol className="hide-scrollbar flex gap-2 overflow-x-auto px-4 sm:px-8">
        <li className="flex shrink-0 items-center gap-2 pr-1 text-xs font-semibold">
          <LiveDot />
          Live
        </li>
        {events.map((event) => {
          const fresh = isNew(event.key);
          return (
            <li key={event.key} className={cn("shrink-0", fresh && "market-rise")}>
              <Link
                href={event.href}
                seed={event.listing}
                className={cn(
                  "flex w-64 items-center gap-2.5 rounded-xl border bg-card p-1.5 pr-3",
                  fresh && "market-flash",
                )}
              >
                <ListingThumb listing={event.listing} sizes="48px" className="h-10 w-8" />
                <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">
                  <Sentence event={event} />
                </span>
              </Link>
            </li>
          );
        })}
      </ol>
    </section>
  );
}

export function ActivityRailSkeleton() {
  return (
    <Card className="gap-4 p-4">
      <Skeleton className="h-4 w-28" />
      <Skeleton className="h-16 rounded-xl" />
      <div className="flex flex-col gap-3">
        {Array.from({ length: 6 }).map((_, i) => (
          <div key={i} className="flex gap-3">
            <Skeleton className="h-[50px] w-10 rounded-lg" />
            <div className="flex flex-1 flex-col gap-2 pt-1">
              <Skeleton className="h-3" />
              <Skeleton className="h-3 w-1/2" />
            </div>
          </div>
        ))}
      </div>
    </Card>
  );
}
