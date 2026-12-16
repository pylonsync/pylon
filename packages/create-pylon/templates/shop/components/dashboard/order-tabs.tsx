"use client";

import { Inbox } from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import { ORDER_TABS, ordersByTab, type OrderRow, type OrderTab } from "@/lib/shop";
import { OrderList, type OrderHandlers } from "./order-list";

const EMPTY: Record<OrderTab, string> = {
  open: "A paid or reserved order shows here until you mark it fulfilled.",
  pending: "A Stripe checkout shows here until the customer pays. Its stock stays on hold.",
  fulfilled: "An order shows here after you mark it fulfilled.",
  cancelled: "A cancelled order shows here. Its units went back on the shelf.",
};

/** The orders, one tab per status group, with a count on each tab. */
export function OrderTabs({
  orders,
  value,
  onValueChange,
  busyId,
  ...handlers
}: {
  orders: OrderRow[];
  value: OrderTab;
  onValueChange: (tab: OrderTab) => void;
  busyId: string | null;
} & OrderHandlers) {
  const groups = ordersByTab(orders);
  return (
    <Tabs value={value} onValueChange={(next) => onValueChange(next as OrderTab)} className="gap-4">
      <div className="-mx-1 overflow-x-auto px-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
        <TabsList variant="line" aria-label="Orders">
          {ORDER_TABS.map((tab) => (
            <TabsTrigger key={tab.value} value={tab.value} className="shrink-0">
              {tab.label}
              <span className="tabular-nums text-muted-foreground">{groups[tab.value].length}</span>
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {ORDER_TABS.map((tab) => (
        <TabsContent key={tab.value} value={tab.value}>
          {groups[tab.value].length === 0 ? (
            <EmptyState
              icon={<Inbox />}
              title={`No orders in ${tab.label}`}
              description={EMPTY[tab.value]}
              className="rounded-xl border border-dashed"
            />
          ) : (
            <OrderList orders={groups[tab.value]} busyId={busyId} {...handlers} />
          )}
        </TabsContent>
      ))}
    </Tabs>
  );
}
