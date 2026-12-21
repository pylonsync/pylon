"use client";

import { Inbox } from "lucide-react";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import { ORDER_TABS, type OrderRow, type OrderTab } from "@/lib/shop";
import { OrderList, type OrderHandlers } from "./order-list";
import { ShowMore } from "./show-more";

const EMPTY: Record<OrderTab, string> = {
  open: "A paid or reserved order shows here until you mark it fulfilled.",
  pending: "A Stripe checkout shows here until the customer pays. Its stock stays on hold.",
  fulfilled: "An order shows here after you mark it fulfilled.",
  cancelled: "A cancelled order shows here. Its units went back on the shelf.",
};

/** The orders, one tab per status group, with a count on each tab. The open tab lists its orders a page at a time. */
export function OrderTabs({
  counts,
  rows,
  hasMore,
  loadingMore,
  onShowMore,
  value,
  onValueChange,
  busyIds,
  ...handlers
}: {
  counts: Record<OrderTab, number>;
  /** The loaded orders of the open tab, or null while the first page loads. */
  rows: OrderRow[] | null;
  hasMore: boolean;
  loadingMore: boolean;
  onShowMore: () => void;
  value: OrderTab;
  onValueChange: (tab: OrderTab) => void;
  busyIds: ReadonlySet<string>;
} & OrderHandlers) {
  return (
    <Tabs value={value} onValueChange={(next) => onValueChange(next as OrderTab)} className="gap-4">
      <div className="-mx-1 overflow-x-auto px-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
        <TabsList variant="line" aria-label="Orders">
          {ORDER_TABS.map((tab) => (
            <TabsTrigger key={tab.value} value={tab.value} className="shrink-0">
              {tab.label}
              <span className="tabular-nums text-muted-foreground">{counts[tab.value].toLocaleString("en-US")}</span>
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {ORDER_TABS.map((tab) => (
        <TabsContent key={tab.value} value={tab.value}>
          {tab.value !== value ? null : !rows ? (
            <Skeleton className="h-48" />
          ) : rows.length === 0 ? (
            <EmptyState
              icon={<Inbox />}
              title={`No orders in ${tab.label}`}
              description={EMPTY[tab.value]}
              className="rounded-xl border border-dashed"
            />
          ) : (
            <div className="flex flex-col gap-4">
              <OrderList orders={rows} busyIds={busyIds} {...handlers} />
              {hasMore ? <ShowMore loading={loadingMore} onClick={onShowMore} /> : null}
            </div>
          )}
        </TabsContent>
      ))}
    </Tabs>
  );
}
