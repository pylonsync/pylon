"use client";

import { Check, Mail, Phone, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { labelWhen } from "@/lib/labels";
import type { BookingRow } from "@/lib/booking";
import { siteConfig, type ServiceItem } from "@/lib/site.config";
import { StatusBadge } from "./status-badge";

/** One booking with the customer's contact details, beside the list. */
export function BookingSheet({
  booking,
  service,
  busy,
  onOpenChange,
  onConfirm,
  onCancel,
}: {
  /** The booking to show. Null closes the sheet. */
  booking: BookingRow | null;
  service: ServiceItem | undefined;
  busy: boolean;
  onOpenChange: (open: boolean) => void;
  onConfirm: (booking: BookingRow) => void;
  onCancel: (booking: BookingRow) => void;
}) {
  return (
    <Sheet open={booking !== null} onOpenChange={onOpenChange}>
      <SheetContent className="w-full sm:max-w-md">
        {booking ? (
          <>
            <SheetHeader className="gap-2 pr-12">
              <SheetTitle className="font-display text-[2rem] leading-none">{booking.customerName}</SheetTitle>
              <SheetDescription>{labelWhen(booking.startsAt)}</SheetDescription>
              <div>
                <StatusBadge status={booking.status} />
              </div>
            </SheetHeader>
            <Separator />
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-6 gap-y-3 px-4 text-sm">
              <Detail label="Service" value={service ? service.name : booking.serviceSlug} />
              <Detail label="Length" value={service ? `${service.durationMin} min` : "—"} />
              <Detail label="Price" value={service ? service.price : "—"} />
              <Detail
                label="Booked"
                value={new Date(booking.createdAt).toLocaleString(undefined, { timeZone: siteConfig.booking.timeZone })}
              />
            </dl>
            <Separator />
            <div className="flex flex-col gap-2 px-4">
              <Button
                variant="outline"
                className="justify-start border-ink/40"
                render={<a href={`mailto:${booking.customerEmail}`} />}
              >
                <Mail />
                <span className="truncate">{booking.customerEmail}</span>
              </Button>
              {booking.customerPhone ? (
                <Button
                  variant="outline"
                  className="justify-start border-ink/40"
                  render={<a href={`tel:${booking.customerPhone}`} />}
                >
                  <Phone />
                  {booking.customerPhone}
                </Button>
              ) : null}
            </div>
            {booking.status !== "cancelled" ? (
              <SheetFooter className="flex-row justify-end border-t">
                <Button variant="ghost" disabled={busy} onClick={() => onCancel(booking)}>
                  <X />
                  Cancel booking
                </Button>
                {booking.status === "pending" ? (
                  <Button disabled={busy} onClick={() => onConfirm(booking)}>
                    <Check />
                    Confirm
                  </Button>
                ) : null}
              </SheetFooter>
            ) : null}
          </>
        ) : null}
      </SheetContent>
    </Sheet>
  );
}

function Detail({ label, value }: { label: string; value: string }) {
  return (
    <>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="font-medium">{value}</dd>
    </>
  );
}
