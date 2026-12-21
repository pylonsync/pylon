"use client";

import { Check } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Item, ItemActions, ItemContent, ItemDescription, ItemGroup, ItemTitle } from "@/components/ui/item";
import { labelTime } from "@/lib/labels";
import { groupByDay } from "@/lib/bookings-view";
import type { BookingRow } from "@/lib/booking";
import { siteConfig, type ServiceItem } from "@/lib/site.config";
import { BookingActions } from "./booking-actions";
import { StatusBadge } from "./status-badge";

export interface BookingListHandlers {
  onOpen: (booking: BookingRow) => void;
  onConfirm: (booking: BookingRow) => void;
  onCancel: (booking: BookingRow) => void;
}

/** Bookings under a heading for each day. */
export function BookingList({
  bookings,
  services,
  busyIds,
  lastDayComplete = true,
  ...handlers
}: {
  bookings: BookingRow[];
  services: ServiceItem[];
  /** The bookings with an action in flight. */
  busyIds: ReadonlySet<string>;
  /** False when more bookings of the last day are on the next page. Its count is then left out. */
  lastDayComplete?: boolean;
} & BookingListHandlers) {
  const groups = groupByDay(bookings, siteConfig.booking.timeZone);
  return (
    <div className="flex flex-col gap-8">
      {groups.map((group, index) => (
        <section key={group.key} aria-label={group.day} className="flex flex-col">
          <div className="flex items-baseline justify-between border-b border-ink pb-2">
            <h2 className="font-display text-[2rem] leading-none">{group.day}</h2>
            {lastDayComplete || index < groups.length - 1 ? (
              <span className="text-[13px] text-muted-foreground">
                {group.bookings.length} {group.bookings.length === 1 ? "booking" : "bookings"}
              </span>
            ) : null}
          </div>
          <ItemGroup className="gap-0 divide-y divide-ink/20">
            {group.bookings.map((booking) => (
              <BookingListRow
                key={booking.id}
                booking={booking}
                service={services.find((s) => s.slug === booking.serviceSlug)}
                busy={busyIds.has(booking.id)}
                {...handlers}
              />
            ))}
          </ItemGroup>
        </section>
      ))}
    </div>
  );
}

function BookingListRow({
  booking,
  service,
  busy,
  onOpen,
  onConfirm,
  onCancel,
}: {
  booking: BookingRow;
  service: ServiceItem | undefined;
  busy: boolean;
} & BookingListHandlers) {
  return (
    <Item className="gap-x-4 px-0 py-3.5">
      <div className="w-20 shrink-0 font-display text-[1.6rem] leading-none tabular-nums sm:w-24 sm:text-[1.75rem]">
        {labelTime(booking.startsAt)}
      </div>
      <ItemContent className="min-w-0">
        <ItemTitle className="flex-wrap">
          <Button
            variant="link"
            className="h-auto p-0 text-[15px] font-semibold text-foreground"
            onClick={() => onOpen(booking)}
          >
            {booking.customerName}
          </Button>
          <StatusBadge status={booking.status} />
        </ItemTitle>
        <ItemDescription className="truncate">
          {service ? `${service.name} · ${service.durationMin} min · ${service.price}` : booking.serviceSlug}
          {" · "}
          {booking.customerPhone || booking.customerEmail}
        </ItemDescription>
      </ItemContent>
      <ItemActions>
        {booking.status === "pending" ? (
          <Button variant="secondary" disabled={busy} onClick={() => onConfirm(booking)} className="max-sm:hidden">
            <Check />
            Confirm
          </Button>
        ) : null}
        <BookingActions
          customerName={booking.customerName}
          status={booking.status}
          busy={busy}
          onOpen={() => onOpen(booking)}
          onConfirm={() => onConfirm(booking)}
          onCancel={() => onCancel(booking)}
        />
      </ItemActions>
    </Item>
  );
}
