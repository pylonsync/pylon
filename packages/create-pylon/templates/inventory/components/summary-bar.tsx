import { cn } from "@/lib/utils";
import { money, type Summary } from "@/lib/stock";

/**
 * What's on the shelves and what needs attention. All derived from the ledger —
 * see lib/stock.ts, where the arithmetic is unit-tested.
 */
export function SummaryBar({ summary: s }: { summary: Summary }) {
  return (
    <dl className="grid shrink-0 grid-cols-2 gap-px border-b border-border bg-border lg:grid-cols-4">
      <Metric label="Products" value={String(s.skuCount)} hint="Active SKUs" />
      <Metric label="Units on hand" value={s.unitCount.toLocaleString("en-US")} hint="All products" />
      <Metric label="Stock value" value={money(s.valuationCents)} hint="At cost" />
      <Metric
        label="Needs reorder"
        value={String(s.lowCount + s.outCount)}
        hint={`${s.outCount} out of stock`}
        alarming={s.outCount > 0}
      />
    </dl>
  );
}

function Metric({
  label,
  value,
  hint,
  alarming,
}: {
  label: string;
  value: string;
  hint: string;
  alarming?: boolean;
}) {
  return (
    <div className="min-w-0 bg-background px-4 py-2.5 md:px-5 md:py-3.5">
      <dt className="truncate text-xs text-muted-foreground">{label}</dt>
      <dd
        className={cn(
          "tabular mt-1 text-lg leading-none font-semibold tracking-tight md:text-2xl",
          alarming && "text-destructive",
        )}
      >
        {value}
      </dd>
      <p className="mt-1 truncate text-xs text-muted-foreground md:mt-1.5">{hint}</p>
    </div>
  );
}
