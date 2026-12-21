"use client";

import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";

export type BillingInterval = "monthly" | "annual";

/** Monthly or yearly billing. Used on the pricing table and on Billing. */
export function IntervalToggle({
  value,
  onChange,
  savingsPercent,
  monthlyLabel = "Monthly",
  annualLabel = "Yearly",
  className,
}: {
  value: BillingInterval;
  onChange: (value: BillingInterval) => void;
  /** Shown beside the yearly label when above 0. */
  savingsPercent?: number;
  monthlyLabel?: string;
  annualLabel?: string;
  className?: string;
}) {
  return (
    <ToggleGroup
      aria-label="Billing period"
      variant="outline"
      spacing={0}
      deselectable={false}
      value={[value]}
      onValueChange={(next: string[]) => {
        const picked = next[0];
        if (picked === "monthly" || picked === "annual") onChange(picked);
      }}
      className={className}
    >
      <ToggleGroupItem value="monthly" className="px-3">
        {monthlyLabel}
      </ToggleGroupItem>
      <ToggleGroupItem value="annual" className="px-3">
        {annualLabel}
        {savingsPercent && savingsPercent > 0 ? (
          <span className="text-muted-foreground">· save {savingsPercent}%</span>
        ) : null}
      </ToggleGroupItem>
    </ToggleGroup>
  );
}
