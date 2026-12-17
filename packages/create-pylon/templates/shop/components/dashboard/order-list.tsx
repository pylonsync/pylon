"use client";

import { PackageCheck } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from "@/components/ui/item";
import { canFulfill, formatPrice, type OrderRow } from "@/lib/shop";
import { cn } from "@/lib/utils";
import { OrderActions } from "./order-actions";
import { StatusBadge } from "./status-badge";

export interface OrderHandlers {
  onOpen: (order: OrderRow) => void;
  onFulfill: (order: OrderRow) => void;
  onCancel: (order: OrderRow) => void;
}

/** Orders as rows: the product and quantity, the customer, the total, and the actions. */
export function OrderList({
  orders,
  busyIds,
  onOpen,
  onFulfill,
  onCancel,
}: {
  orders: OrderRow[];
  /** The orders with an action in flight. */
  busyIds: ReadonlySet<string>;
} & OrderHandlers) {
  return (
    <div className="divide-y overflow-hidden rounded-xl border bg-card">
      {orders.map((order) => {
        const label = `${order.qty}× ${order.productName} for ${order.customerName}`;
        return (
          <Item key={order.id} className="rounded-none px-4 py-3">
            <ItemContent className="min-w-0">
              <ItemTitle className="flex-wrap">
                <Button
                  variant="link"
                  className={cn(
                    "h-auto p-0 text-[14px] font-medium text-foreground",
                    order.status === "cancelled" && "line-through",
                  )}
                  onClick={() => onOpen(order)}
                >
                  {order.qty}× {order.productName}
                </Button>
                <StatusBadge status={order.status} />
              </ItemTitle>
              <ItemDescription className="truncate">
                {order.customerName} · {order.customerEmail} · {formatPrice(order.qty * order.unitPriceCents)}
              </ItemDescription>
            </ItemContent>
            <ItemActions>
              {canFulfill(order.status) ? (
                <Button
                  size="sm"
                  disabled={busyIds.has(order.id)}
                  onClick={() => onFulfill(order)}
                  className="max-sm:hidden"
                >
                  <PackageCheck />
                  Mark fulfilled
                </Button>
              ) : null}
              <OrderActions
                label={label}
                status={order.status}
                busy={busyIds.has(order.id)}
                onOpen={() => onOpen(order)}
                onFulfill={() => onFulfill(order)}
                onCancel={() => onCancel(order)}
              />
            </ItemActions>
          </Item>
        );
      })}
    </div>
  );
}
