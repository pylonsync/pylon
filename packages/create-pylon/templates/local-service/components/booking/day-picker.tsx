"use client";

import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { dayOfKey, dowOfKey } from "@/lib/labels";

/** The open days ahead, as a row that scrolls sideways on a phone. */
export function DayPicker({
  days,
  value,
  onChange,
  disabled = false,
}: {
  /** Local day keys, "YYYY-MM-DD". */
  days: string[];
  value: string;
  onChange: (day: string) => void;
  /** Locks the choice, for example while a booking request runs. */
  disabled?: boolean;
}) {
  return (
    <div className="-mx-1 overflow-x-auto px-1 pb-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
      <ToggleGroup
        aria-label="Day"
        variant="outline"
        deselectable={false}
        disabled={disabled}
        value={[value]}
        onValueChange={(next) => {
          if (next[0]) onChange(next[0]);
        }}
        className="flex-nowrap"
      >
        {days.map((key) => (
          <ToggleGroupItem
            key={key}
            value={key}
            aria-label={`${dowOfKey(key)} ${dayOfKey(key)}`}
            className="h-auto min-w-16 flex-col gap-0 border-ink/40 px-3 py-2 hover:border-ink hover:bg-transparent aria-pressed:border-brand aria-pressed:bg-brand aria-pressed:text-cream"
          >
            <span className="text-[11px] font-medium uppercase tracking-wide opacity-60">
              {dowOfKey(key)}
            </span>
            <span className="text-[15px] font-semibold">{dayOfKey(key)}</span>
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
    </div>
  );
}
