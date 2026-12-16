"use client";

import { CalendarX } from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import { BOOKING_TABS, type BookingTab } from "@/lib/bookings-view";
import type { BookingRow } from "@/lib/booking";
import type { ServiceItem } from "@/lib/site.config";
import { BookingList, type BookingListHandlers } from "./booking-list";

const EMPTY: Record<BookingTab, { title: string; description: string }> = {
  upcoming: {
    title: "No upcoming bookings",
    description: "A new booking shows here when a customer books a time on the site.",
  },
  pending: { title: "Nothing to confirm", description: "You confirmed every upcoming booking." },
  past: { title: "No past bookings", description: "A booking moves here after its time ends." },
  cancelled: { title: "No cancelled bookings", description: "A booking you cancel moves here." },
};

/** The bookings split into tabs, each with its count. */
export function BookingTabs({
  tab,
  onTabChange,
  tabs,
  services,
  busyId,
  ...handlers
}: {
  tab: BookingTab;
  onTabChange: (tab: BookingTab) => void;
  tabs: Record<BookingTab, BookingRow[]>;
  services: ServiceItem[];
  busyId: string | null;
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
              <span className="text-xs tabular-nums text-muted-foreground">{tabs[t.id].length}</span>
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {BOOKING_TABS.map((t) => (
        <TabsContent key={t.id} value={t.id}>
          {tabs[t.id].length === 0 ? (
            <EmptyState
              icon={<CalendarX />}
              title={EMPTY[t.id].title}
              description={EMPTY[t.id].description}
              className="border border-dashed border-ink/40"
            />
          ) : (
            <BookingList bookings={tabs[t.id]} services={services} busyId={busyId} {...handlers} />
          )}
        </TabsContent>
      ))}
    </Tabs>
  );
}
