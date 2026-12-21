import { Card, CardDescription, CardHeader } from "@/components/ui/card";

/** The four counts at the top of the dashboard. */
export function MarketStats({ stats }: { stats: Array<[label: string, value: number]> }) {
  return (
    <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
      {stats.map(([label, value]) => (
        <Card key={label} size="sm">
          <CardHeader>
            <CardDescription>{label}</CardDescription>
            <p className="font-display text-[40px] leading-none tabular-nums">{value}</p>
          </CardHeader>
        </Card>
      ))}
    </div>
  );
}
