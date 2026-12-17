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
import { Spinner } from "@/components/ui/spinner";
import { money, type Offer } from "@/client/market";

/** Asks before the seller accepts an offer. The dialog stays open until `onAccept` finishes. */
export function AcceptOfferDialog({
  offer,
  onOpenChange,
  onAccept,
}: {
  /** The offer to accept. Null closes the dialog: pass null once the offer is no longer pending. */
  offer: Offer | null;
  onOpenChange: (open: boolean) => void;
  onAccept: (offer: Offer) => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  return (
    <AlertDialog open={offer !== null} onOpenChange={onOpenChange} dismissible={!pending}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{offer ? `Sell for ${money(offer.amount)}?` : "Accept this offer?"}</AlertDialogTitle>
          <AlertDialogDescription>
            {offer ? `${offer.buyerName} offered ${money(offer.amount)} for ${offer.listingTitle}. ` : null}
            The listing is marked sold and the other offers are declined.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={pending}>Keep listing</AlertDialogCancel>
          <AlertDialogAction
            disabled={pending}
            onClick={async () => {
              if (!offer) return;
              setPending(true);
              try {
                await onAccept(offer);
                onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPending(false);
              }
            }}
          >
            {pending ? <Spinner /> : null}
            {offer ? `Sell for ${money(offer.amount)}` : "Accept"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
