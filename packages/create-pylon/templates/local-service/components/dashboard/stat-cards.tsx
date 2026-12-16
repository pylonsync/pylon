import { Card, CardDescription, CardHeader } from "@/components/ui/card";
import type { BookingStats } from "@/lib/bookings-view";

/** The four numbers at the top of the dashboard. */
export function StatCards({ stats }: { stats: BookingStats }) {
  const cards = [
    { label: "Upcoming", value: String(stats.upcoming) },
    { label: "Today", value: String(stats.today) },
    { label: "To confirm", value: String(stats.pending) },
    { label: "Booked, next 7 days", value: `$${stats.nextWeekUsd.toLocaleString("en-US")}` },
  ];
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
      {cards.map((card) => (
        <Card key={card.label} size="sm" className="ring-ink/30">
          <CardHeader>
            <CardDescription>{card.label}</CardDescription>
            <p className="font-display text-[2.5rem] leading-none tabular-nums">{card.value}</p>
          </CardHeader>
        </Card>
      ))}
    </div>
  );
}
