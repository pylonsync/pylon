"use client";

import { useState } from "react";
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
  const [pending, setPending] = useState(false);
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
              setPending(true);
              try {
                await onCancel(booking);
                onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPending(false);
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
