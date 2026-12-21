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
  // The request belongs to one order. Another order opened meanwhile is not
  // locked, and the end of the request closes the dialog only while it shows
  // the same order.
  const [pendingId, setPendingId] = useState<string | null>(null);
  const shownId = useRef<string | null>(null);
  useEffect(() => {
    shownId.current = order?.id ?? null;
  });
  const pending = order !== null && pendingId === order.id;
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
              const id = order.id;
              setPendingId(id);
              try {
                await onCancel(order);
                if (shownId.current === id) onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPendingId((cur) => (cur === id ? null : cur));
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
