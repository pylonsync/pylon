"use client";

import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";

/** The party size, from 1 to the largest party the site takes online. */
export function PartyPicker({
  max,
  value,
  onChange,
  disabled = false,
}: {
  max: number;
  value: number;
  onChange: (size: number) => void;
  /** Locks the choice, for example while a reservation request runs. */
  disabled?: boolean;
}) {
  return (
    <div className="flex flex-wrap items-center gap-3">
      <span id="party-label" className="text-[13px] font-medium text-muted-foreground">
        Party
      </span>
      <ToggleGroup
        aria-labelledby="party-label"
        variant="outline"
        deselectable={false}
        disabled={disabled}
        value={[String(value)]}
        onValueChange={(next) => {
          if (next[0]) onChange(Number(next[0]));
        }}
        className="flex-wrap"
      >
        {Array.from({ length: max }, (_, i) => String(i + 1)).map((n) => (
          <ToggleGroupItem
            key={n}
            value={n}
            aria-label={`${n} ${n === "1" ? "guest" : "guests"}`}
            className="size-8 rounded-full p-0 tabular-nums aria-pressed:border-ink aria-pressed:bg-ink aria-pressed:text-cream"
          >
            {n}
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
    </div>
  );
}
