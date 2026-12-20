"use client";

import { useEffect, useRef, useState } from "react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { labelWhen } from "@/lib/labels";
import type { BookingRow } from "@/lib/booking";

/**
 * Asks before a booking is cancelled. The dialog stays open until
 * `onCancel` finishes.
 */
export function CancelBookingDialog({
  booking,
  onOpenChange,
  onCancel,
}: {
  /** The booking to cancel. Null closes the dialog. */
  booking: BookingRow | null;
  onOpenChange: (open: boolean) => void;
  onCancel: (booking: BookingRow) => Promise<void>;
}) {
  // The request belongs to one booking. Another booking opened meanwhile is not
  // locked, and the end of the request closes the dialog only while it shows
  // the same booking.
  const [pendingId, setPendingId] = useState<string | null>(null);
  const shownId = useRef<string | null>(null);
  useEffect(() => {
    shownId.current = booking?.id ?? null;
  });
  const pending = booking !== null && pendingId === booking.id;
  return (
    <AlertDialog open={booking !== null} onOpenChange={onOpenChange} dismissible={!pending}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Cancel this booking?</AlertDialogTitle>
          <AlertDialogDescription>
            {booking ? `${booking.customerName}, ${labelWhen(booking.startsAt)}. ` : null}
            The time opens again on the booking page. The site does not tell the customer, so call
            or email them.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={pending}>Keep booking</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={pending}
            onClick={async () => {
              if (!booking) return;
              const id = booking.id;
              setPendingId(id);
              try {
                await onCancel(booking);
                if (shownId.current === id) onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPendingId((cur) => (cur === id ? null : cur));
              }
            }}
          >
            {pending ? "Cancelling…" : "Cancel booking"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
