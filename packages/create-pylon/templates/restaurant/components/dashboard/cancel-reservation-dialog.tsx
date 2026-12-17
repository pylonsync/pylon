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
import type { ReservationRow } from "@/lib/reservation";

/**
 * Asks before a reservation is cancelled. The dialog stays open until
 * `onCancel` finishes.
 */
export function CancelReservationDialog({
  reservation,
  onOpenChange,
  onCancel,
}: {
  /** The reservation to cancel. Null closes the dialog: pass null once it can no longer change. */
  reservation: ReservationRow | null;
  onOpenChange: (open: boolean) => void;
  onCancel: (reservation: ReservationRow) => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  return (
    <AlertDialog open={reservation !== null} onOpenChange={onOpenChange} dismissible={!pending}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Cancel this reservation?</AlertDialogTitle>
          <AlertDialogDescription>
            {reservation ? `${reservation.customerName}, party of ${reservation.partySize}, ${labelWhen(reservation.startsAt)}. ` : null}
            The table opens again on the site. The site does not tell the guest, so call
            or email them.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={pending}>Keep reservation</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={pending}
            onClick={async () => {
              if (!reservation) return;
              setPending(true);
              try {
                await onCancel(reservation);
                onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPending(false);
              }
            }}
          >
            {pending ? "Cancelling…" : "Cancel reservation"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
