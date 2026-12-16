import { Card, CardDescription, CardHeader } from "@/components/ui/card";

/** The subscriber totals above the chart. */
export function StatCards({ stats }: { stats: Array<{ label: string; value: number }> }) {
  return (
    <div className="grid grid-cols-3 gap-3">
      {stats.map((stat) => (
        <Card key={stat.label} size="sm" aria-label={`${stat.label}: ${stat.value}`}>
          <CardHeader>
            <CardDescription>{stat.label}</CardDescription>
            <p className="text-2xl leading-none font-medium tabular-nums sm:text-3xl">
              {stat.value.toLocaleString("en-US")}
            </p>
          </CardHeader>
        </Card>
      ))}
    </div>
  );
}
