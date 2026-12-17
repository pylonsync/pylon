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
import { money } from "@/client/market";

/** Asks before a buyer pays the asking price. The dialog stays open until `onBuy` finishes. */
export function BuyDialog({
  open,
  onOpenChange,
  title,
  price,
  onBuy,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  price: number;
  /** Buys the listing. The dialog stays open when it throws; the caller shows that error. */
  onBuy: () => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange} dismissible={!pending}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>
            Buy {title} for {money(price)}?
          </AlertDialogTitle>
          <AlertDialogDescription>
            You pay the asking price and the listing is marked sold. Arrange payment and pickup with the seller.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={pending}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            disabled={pending}
            onClick={async () => {
              setPending(true);
              try {
                await onBuy();
                onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPending(false);
              }
            }}
          >
            {pending ? <Spinner /> : null}
            {pending ? "Buying" : "Confirm purchase"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
