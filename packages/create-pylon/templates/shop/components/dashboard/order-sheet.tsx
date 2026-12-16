"use client";

import { Mail, PackageCheck, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import { Sheet, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { canCancel, canFulfill, formatPrice, type OrderRow } from "@/lib/shop";
import { StatusBadge } from "./status-badge";

/** One order with the customer's details, beside the list. */
export function OrderSheet({
  order,
  busy,
  onOpenChange,
  onFulfill,
  onCancel,
}: {
  /** The order to show. Null closes the sheet. */
  order: OrderRow | null;
  busy: boolean;
  onOpenChange: (open: boolean) => void;
  onFulfill: (order: OrderRow) => void;
  onCancel: (order: OrderRow) => void;
}) {
  const o = order;
  return (
    <Sheet open={o !== null} onOpenChange={onOpenChange}>
      <SheetContent className="w-full sm:max-w-md">
        {o ? (
          <>
            <SheetHeader className="gap-2 pr-12">
              <SheetTitle className="font-display text-2xl font-light">
                {o.qty}× {o.productName}
              </SheetTitle>
              <SheetDescription>
                {o.customerName} · {formatPrice(o.qty * o.unitPriceCents)}
              </SheetDescription>
              <div>
                <StatusBadge status={o.status} />
              </div>
            </SheetHeader>
            <Separator />
            <dl className="grid grid-cols-[auto_1fr] gap-x-6 gap-y-3 px-4 text-sm">
              <dt className="text-muted-foreground">Unit price</dt>
              <dd className="font-medium tabular-nums">{formatPrice(o.unitPriceCents)}</dd>
              <dt className="text-muted-foreground">Ordered</dt>
              <dd className="font-medium">{new Date(o.createdAt).toLocaleString()}</dd>
              <dt className="text-muted-foreground">Checkout</dt>
              <dd className="truncate font-mono text-xs">{o.orderGroupId}</dd>
            </dl>
            <Separator />
            <div className="px-4">
              <Button variant="outline" className="w-full justify-start" render={<a href={`mailto:${o.customerEmail}`} />}>
                <Mail />
                {o.customerEmail}
              </Button>
            </div>
            {canCancel(o.status) ? (
              <SheetFooter className="flex-row justify-end border-t">
                <Button variant="ghost" disabled={busy} onClick={() => onCancel(o)}>
                  <X />
                  Cancel order
                </Button>
                {canFulfill(o.status) ? (
                  <Button disabled={busy} onClick={() => onFulfill(o)}>
                    <PackageCheck />
                    Mark fulfilled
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
