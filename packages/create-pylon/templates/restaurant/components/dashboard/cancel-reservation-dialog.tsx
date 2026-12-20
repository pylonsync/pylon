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
  // The request belongs to one reservation. Another reservation opened meanwhile is not
  // locked, and the end of the request closes the dialog only while it shows
  // the same reservation.
  const [pendingId, setPendingId] = useState<string | null>(null);
  const shownId = useRef<string | null>(null);
  useEffect(() => {
    shownId.current = reservation?.id ?? null;
  });
  const pending = reservation !== null && pendingId === reservation.id;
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
              const id = reservation.id;
              setPendingId(id);
              try {
                await onCancel(reservation);
                if (shownId.current === id) onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPendingId((cur) => (cur === id ? null : cur));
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
