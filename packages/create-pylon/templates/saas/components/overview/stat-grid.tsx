import type { ReactNode } from "react";
import { Card, CardContent } from "@/components/ui/card";
import { cn } from "@/lib/utils";

export interface Stat {
  label: string;
  value: ReactNode;
  note: ReactNode;
  /** True when the note needs attention, such as overdue tasks. */
  alert?: boolean;
}

/** The Overview's headline numbers: four cells in one card. */
export function StatGrid({ stats }: { stats: Stat[] }) {
  return (
    <Card className="gap-0 py-0">
      <CardContent className="grid grid-cols-2 gap-px bg-border p-0 lg:grid-cols-4">
        {stats.map((s) => (
          <div key={s.label} className="min-w-0 bg-card p-4">
            <div className="truncate text-[13px] text-muted-foreground">{s.label}</div>
            <div className="mt-1.5 truncate text-2xl font-semibold leading-none tracking-tight tabular-nums">
              {s.value}
            </div>
            <div className={cn("mt-2 truncate text-xs", s.alert ? "text-destructive" : "text-muted-foreground")}>
              {s.note}
            </div>
          </div>
        ))}
      </CardContent>
    </Card>
  );
}
