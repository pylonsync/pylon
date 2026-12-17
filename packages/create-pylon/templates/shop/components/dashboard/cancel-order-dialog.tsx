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
import type { OrderRow } from "@/lib/shop";

/** Asks before an order is cancelled. The dialog stays open until `onCancel` finishes. */
export function CancelOrderDialog({
  order,
  onOpenChange,
  onCancel,
}: {
  /** The order to cancel. Null closes the dialog. */
  order: OrderRow | null;
  onOpenChange: (open: boolean) => void;
  onCancel: (order: OrderRow) => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  return (
    <AlertDialog open={order !== null} onOpenChange={onOpenChange} dismissible={!pending}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Cancel this order?</AlertDialogTitle>
          <AlertDialogDescription>
            {order ? `${order.qty}× ${order.productName} for ${order.customerName}. ` : null}
            The units go back on the shelf. The site does not refund a payment or email the customer.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={pending}>Keep order</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={pending}
            onClick={async () => {
              if (!order) return;
              setPending(true);
              try {
                await onCancel(order);
                onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPending(false);
              }
            }}
          >
            {pending ? "Cancelling…" : "Cancel order"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
