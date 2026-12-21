import React from "react";
import { Skeleton } from "@/components/ui/skeleton";
import { metrics, money, percent, type Deal } from "@/lib/pipeline";

/**
 * The four numbers a sales lead actually looks at. Derived, never stored — see
 * lib/pipeline.ts, where the arithmetic is unit-tested.
 */
export function MetricsBar({ deals, loading = false }: { deals: Deal[]; loading?: boolean }) {
  const m = metrics(deals);
  // While loading, each value is a placeholder: "$0" there reads as an empty
  // pipeline.
  const value = (text: string) => (loading ? null : text);
  return (
    <dl
      className="grid shrink-0 grid-cols-2 gap-px border-b border-border bg-border lg:grid-cols-4"
      aria-busy={loading || undefined}
    >
      <Metric
        label="Open pipeline"
        value={value(money(m.open))}
        hint={loading ? "open deals" : `${m.openCount} deal${m.openCount === 1 ? "" : "s"}`}
      />
      <Metric
        label="Weighted"
        value={value(money(m.weighted))}
        hint="by stage probability"
      />
      <Metric label="Won" value={value(money(m.won))} hint="closed won" />
      <Metric label="Win rate" value={value(percent(m.winRate))} hint="of closed deals" />
    </dl>
  );
}

function Metric({
  label,
  value,
  hint,
}: {
  label: string;
  /** `null` shows a placeholder of the same height. */
  value: string | null;
  hint: string;
}) {
  return (
    <div className="min-w-0 bg-background px-4 py-2.5 md:px-5 md:py-3.5">
      <dt className="truncate text-[12px] text-muted-foreground">{label}</dt>
      <dd className="tabular mt-1 text-[18px] font-semibold leading-none tracking-[-0.02em] md:text-[22px]">
        {value ?? (
          <Skeleton className="h-[18px] w-20 md:h-[22px]" />
        )}
      </dd>
      <p className="mt-1 truncate text-[11.5px] text-muted-foreground md:mt-1.5">{hint}</p>
    </div>
  );
}
