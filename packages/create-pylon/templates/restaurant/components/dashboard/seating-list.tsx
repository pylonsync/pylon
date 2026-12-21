"use client";

import { Check, Utensils } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";
import { EmptyState } from "@/components/empty-state";
import { labelTime } from "@/lib/labels";
import { bySeating, isPast } from "@/lib/reservations-view";
import type { BookRow, ReservationRow } from "@/lib/reservation";
import { cn } from "@/lib/utils";
import { ReservationActions } from "./reservation-actions";
import { ShowMore } from "./show-more";
import { StatusBadge } from "./status-badge";

export interface ReservationHandlers {
  onOpen: (row: ReservationRow) => void;
  onConfirm: (row: ReservationRow) => void;
  onCancel: (row: ReservationRow) => void;
}

/** One day's book, grouped by seating time, with the tables taken at each. */
export function SeatingList({
  rows,
  tablesPerSlot,
  nowMs,
  busyIds,
  hasMore = false,
  loadingMore = false,
  onShowMore = () => {},
  ...handlers
}: {
  rows: BookRow[];
  tablesPerSlot: number;
  nowMs: number;
  /** The reservations with an action in flight. */
  busyIds: ReadonlySet<string>;
  /** True while more of the day's reservations are on the next page. */
  hasMore?: boolean;
  loadingMore?: boolean;
  onShowMore?: () => void;
} & ReservationHandlers) {
  if (rows.length === 0) {
    return (
      <EmptyState
        icon={<Utensils />}
        title="No reservations this day"
        description="A reservation shows here when a guest books a table on the site."
        className="rounded-xl border border-dashed"
      />
    );
  }
  return (
    <div className="flex flex-col gap-4">
      <div className="overflow-hidden rounded-xl border">
        {bySeating(rows).map((seating) => (
          <section
            key={seating.startsAt}
            aria-label={labelTime(seating.startsAt)}
            className="grid border-b last:border-b-0 sm:grid-cols-[7rem_1fr]"
          >
            <div className="bg-card px-4 py-3 sm:border-r">
              <div className="font-display text-[20px] leading-none">{labelTime(seating.startsAt)}</div>
              <div className="mt-1 text-xs text-muted-foreground">
                {seating.tablesTaken}/{tablesPerSlot} tables
              </div>
            </div>
            <div className="divide-y">
              {seating.rows.map((row) => (
                <SeatingRow key={row.id} row={row} past={isPast(row, nowMs)} busy={busyIds.has(row.id)} {...handlers} />
              ))}
            </div>
          </section>
        ))}
      </div>
      {hasMore ? <ShowMore loading={loadingMore} onClick={onShowMore} /> : null}
    </div>
  );
}

function SeatingRow({
  row,
  past,
  busy,
  onOpen,
  onConfirm,
  onCancel,
}: {
  row: ReservationRow;
  past: boolean;
  busy: boolean;
} & ReservationHandlers) {
  const cancelled = row.status === "cancelled";
  return (
    <Item className={cn("rounded-none px-4 py-3", cancelled && "opacity-60")}>
      <ItemMedia
        aria-label={`Party of ${row.partySize}`}
        className="size-9 rounded-full border font-display text-[17px] tabular-nums"
      >
        {row.partySize}
      </ItemMedia>
      <ItemContent className="min-w-0">
        <ItemTitle className="flex-wrap">
          <Button
            variant="link"
            className={cn("h-auto p-0 text-[15px] font-medium text-foreground", cancelled && "line-through")}
            onClick={() => onOpen(row)}
          >
            {row.customerName}
          </Button>
          {row.status !== "confirmed" ? <StatusBadge status={row.status} /> : null}
        </ItemTitle>
        <ItemDescription className="truncate">
          {row.notes ? <span className="italic text-foreground">{row.notes} · </span> : null}
          {row.customerPhone || row.customerEmail}
        </ItemDescription>
      </ItemContent>
      <ItemActions>
        {row.status === "pending" && !past ? (
          <Button size="sm" disabled={busy} onClick={() => onConfirm(row)} className="rounded-full max-sm:hidden">
            <Check />
            Confirm
          </Button>
        ) : null}
        <ReservationActions
          customerName={row.customerName}
          status={row.status}
          changeable={!past}
          busy={busy}
          onOpen={() => onOpen(row)}
          onConfirm={() => onConfirm(row)}
          onCancel={() => onCancel(row)}
        />
      </ItemActions>
    </Item>
  );
}
