import { Card, CardDescription, CardHeader } from "@/components/ui/card";
import { formatPrice, type OrderStats } from "@/lib/shop";

/** The three numbers at the top of the dashboard. */
export function StatCards({ stats }: { stats: OrderStats }) {
  const cards = [
    { label: "To fulfill", value: String(stats.toFulfill) },
    { label: "Units sold", value: stats.unitsSold.toLocaleString("en-US") },
    { label: "Revenue", value: formatPrice(stats.revenueCents) },
  ];
  return (
    <div className="grid gap-3 sm:grid-cols-3">
      {cards.map((card) => (
        <Card key={card.label} size="sm">
          <CardHeader>
            <CardDescription>{card.label}</CardDescription>
            <p className="font-display text-[2.25rem] font-light leading-none tabular-nums">{card.value}</p>
          </CardHeader>
        </Card>
      ))}
    </div>
  );
}
