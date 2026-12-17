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
import type { ReservationRow } from "@/lib/reservation";
import { siteConfig } from "@/lib/site.config";
import { StatusBadge } from "./status-badge";

/** One reservation with the guest's contact details, beside the book. */
export function ReservationSheet({
  reservation,
  changeable,
  busy,
  onOpenChange,
  onConfirm,
  onCancel,
}: {
  /** The reservation to show. Null closes the sheet. */
  reservation: ReservationRow | null;
  /** False for a past seating: the sheet shows no actions. */
  changeable: boolean;
  busy: boolean;
  onOpenChange: (open: boolean) => void;
  onConfirm: (row: ReservationRow) => void;
  onCancel: (row: ReservationRow) => void;
}) {
  const r = reservation;
  return (
    <Sheet open={r !== null} onOpenChange={onOpenChange}>
      <SheetContent className="w-full sm:max-w-md">
        {r ? (
          <>
            <SheetHeader className="gap-2 pr-12">
              <SheetTitle className="font-display text-2xl">{r.customerName}</SheetTitle>
              <SheetDescription>
                Party of {r.partySize} · {labelWhen(r.startsAt)}
              </SheetDescription>
              <div>
                <StatusBadge status={r.status} />
              </div>
            </SheetHeader>
            <Separator />
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-6 gap-y-3 px-4 text-sm">
              <dt className="text-muted-foreground">Notes</dt>
              <dd className="font-medium wrap-break-word whitespace-pre-wrap">{r.notes || "None"}</dd>
              <dt className="text-muted-foreground">Reserved</dt>
              <dd className="font-medium">
                {new Date(r.createdAt).toLocaleString(undefined, { timeZone: siteConfig.reservations.timeZone })}
              </dd>
            </dl>
            <Separator />
            <div className="flex flex-col gap-2 px-4">
              <Button variant="outline" className="justify-start" render={<a href={`mailto:${r.customerEmail}`} />}>
                <Mail />
                <span className="truncate">{r.customerEmail}</span>
              </Button>
              {r.customerPhone ? (
                <Button variant="outline" className="justify-start" render={<a href={`tel:${r.customerPhone}`} />}>
                  <Phone />
                  {r.customerPhone}
                </Button>
              ) : null}
            </div>
            {r.status !== "cancelled" && changeable ? (
              <SheetFooter className="flex-row justify-end border-t">
                <Button variant="ghost" disabled={busy} onClick={() => onCancel(r)}>
                  <X />
                  Cancel reservation
                </Button>
                {r.status === "pending" ? (
                  <Button disabled={busy} onClick={() => onConfirm(r)}>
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
