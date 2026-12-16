import { Card, CardContent, CardDescription, CardHeader } from "@/components/ui/card";

/** Three totals in a row: all signups, the last 7 days, and today. */
export function StatCards({
  total,
  last7,
  today,
}: {
  total: number;
  last7: number;
  today: number;
}) {
  const stats = [
    { label: "Total signups", value: total },
    { label: "Last 7 days", value: last7 },
    { label: "Today", value: today },
  ];
  return (
    <div className="grid grid-cols-3 gap-3 sm:gap-4">
      {stats.map((stat) => (
        <Card key={stat.label} className="gap-2 max-sm:[--card-spacing:--spacing(3)]">
          <CardHeader>
            <CardDescription className="font-mono-ui text-xs">{stat.label}</CardDescription>
          </CardHeader>
          <CardContent className="font-display text-2xl leading-none font-bold tabular-nums tracking-[-0.02em] sm:text-4xl">
            {stat.value.toLocaleString("en-US")}
          </CardContent>
        </Card>
      ))}
    </div>
  );
}
