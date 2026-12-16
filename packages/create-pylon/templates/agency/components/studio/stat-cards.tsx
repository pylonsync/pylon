import type { ReactNode } from "react";
import { Card, CardAction, CardContent, CardDescription, CardHeader } from "@/components/ui/card";

export interface Stat {
  label: string;
  value: string;
  hint?: string;
  /** A small button in the card's corner, such as Edit. */
  action?: ReactNode;
}

/** A row of numbers at the top of a page. */
export function StatCards({ stats }: { stats: Stat[] }) {
  return (
    <div className="grid gap-3 sm:grid-cols-3">
      {stats.map((stat) => (
        <Card key={stat.label} size="sm">
          <CardHeader>
            <CardDescription>{stat.label}</CardDescription>
            {stat.action ? <CardAction>{stat.action}</CardAction> : null}
          </CardHeader>
          <CardContent>
            <p className="font-display text-4xl leading-none text-ink tabular-nums">{stat.value}</p>
            {stat.hint ? <p className="mt-1.5 text-xs text-muted-foreground">{stat.hint}</p> : null}
          </CardContent>
        </Card>
      ))}
    </div>
  );
}
