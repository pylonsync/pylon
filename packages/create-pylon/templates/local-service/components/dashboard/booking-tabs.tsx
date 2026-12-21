"use client";

import { CalendarX } from "lucide-react";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import { BOOKING_TABS, type BookingTab } from "@/lib/bookings-view";
import type { BookingRow } from "@/lib/booking";
import type { ServiceItem } from "@/lib/site.config";
import { BookingList, type BookingListHandlers } from "./booking-list";
import { ShowMore } from "./show-more";

const EMPTY: Record<BookingTab, { title: string; description: string }> = {
  upcoming: {
    title: "No upcoming bookings",
    description: "A new booking shows here when a customer books a time on the site.",
  },
  pending: { title: "Nothing to confirm", description: "You confirmed every upcoming booking." },
  past: { title: "No past bookings", description: "A booking moves here after its time ends." },
  cancelled: { title: "No cancelled bookings", description: "A booking you cancel moves here." },
};

/** The bookings split into tabs. Each tab shows its count; the open tab lists its bookings a page at a time. */
export function BookingTabs({
  tab,
  onTabChange,
  counts,
  rows,
  hasMore,
  loadingMore,
  onShowMore,
  services,
  busyIds,
  ...handlers
}: {
  tab: BookingTab;
  onTabChange: (tab: BookingTab) => void;
  counts: Record<BookingTab, number>;
  /** The loaded bookings of the open tab, or null while the first page loads. */
  rows: BookingRow[] | null;
  hasMore: boolean;
  loadingMore: boolean;
  onShowMore: () => void;
  services: ServiceItem[];
  busyIds: ReadonlySet<string>;
} & BookingListHandlers) {
  return (
    <Tabs
      value={tab}
      onValueChange={(next) => {
        if (BOOKING_TABS.some((t) => t.id === next)) onTabChange(next as BookingTab);
      }}
      className="gap-6"
    >
      <div className="overflow-x-auto border-b border-ink [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
        <TabsList variant="line" aria-label="Bookings">
          {BOOKING_TABS.map((t) => (
            <TabsTrigger key={t.id} value={t.id} className="text-[14px]">
              {t.label}
              <span className="text-xs tabular-nums text-muted-foreground">{counts[t.id].toLocaleString("en-US")}</span>
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {BOOKING_TABS.map((t) => (
        <TabsContent key={t.id} value={t.id}>
          {t.id !== tab ? null : !rows ? (
            <Skeleton className="h-72 bg-ink/10" />
          ) : rows.length === 0 ? (
            <EmptyState
              icon={<CalendarX />}
              title={EMPTY[t.id].title}
              description={EMPTY[t.id].description}
              className="border border-dashed border-ink/40"
            />
          ) : (
            <div className="flex flex-col gap-6">
              <BookingList
                bookings={rows}
                services={services}
                busyIds={busyIds}
                lastDayComplete={!hasMore}
                {...handlers}
              />
              {hasMore ? <ShowMore loading={loadingMore} onClick={onShowMore} /> : null}
            </div>
          )}
        </TabsContent>
      ))}
    </Tabs>
  );
}
