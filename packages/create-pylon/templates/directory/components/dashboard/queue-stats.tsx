import { Card, CardDescription, CardHeader } from "@/components/ui/card";

/** The three numbers above the queue. */
export function QueueStats({
  pending,
  approved,
  live,
}: {
  pending: number;
  approved: number;
  live: number;
}) {
  const stats = [
    { label: "Pending", value: pending },
    { label: "Approved", value: approved },
    { label: "Live listings", value: live },
  ];
  return (
    <div className="grid grid-cols-3 gap-3">
      {stats.map((stat) => (
        <Card key={stat.label} size="sm" aria-label={`${stat.label}: ${stat.value}`}>
          <CardHeader>
            <CardDescription>{stat.label}</CardDescription>
            <p className="font-mono text-2xl leading-none font-medium tabular-nums">{stat.value}</p>
          </CardHeader>
        </Card>
      ))}
    </div>
  );
}
