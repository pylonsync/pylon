import { Card, CardDescription, CardHeader } from "@/components/ui/card";
import type { BookStats } from "@/lib/reservations-view";

/** The four numbers at the top of the dashboard. */
export function StatCards({ stats }: { stats: BookStats }) {
  const cards = [
    { label: "Tonight", value: String(stats.tonight), note: `${stats.tonightCovers} covers` },
    { label: "Covers, next 7 days", value: stats.weekCovers.toLocaleString("en-US") },
    { label: "Upcoming", value: stats.upcoming.toLocaleString("en-US") },
    { label: "To confirm", value: String(stats.pending) },
  ];
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
      {cards.map((card) => (
        <Card key={card.label} size="sm">
          <CardHeader>
            <CardDescription>{card.label}</CardDescription>
            <p className="flex items-baseline gap-2">
              <span className="font-display text-[2.25rem] leading-none tabular-nums">{card.value}</span>
              {card.note ? <span className="text-xs text-muted-foreground">{card.note}</span> : null}
            </p>
          </CardHeader>
        </Card>
      ))}
    </div>
  );
}
