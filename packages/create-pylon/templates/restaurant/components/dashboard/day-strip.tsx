"use client";

import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { dayOfKey, dowOfKey } from "@/lib/labels";

export interface StripDay {
  key: string;
  /** The tables booked that day, or null while the count loads. */
  tables: number | null;
}

/** The open days ahead, each with its booked tables. It scrolls sideways on a phone. */
export function DayStrip({
  days,
  value,
  todayKey,
  onChange,
}: {
  days: StripDay[];
  value: string;
  todayKey: string;
  onChange: (key: string) => void;
}) {
  return (
    <div className="-mx-1 overflow-x-auto px-1 pb-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
      <ToggleGroup
        aria-label="Day"
        variant="outline"
        deselectable={false}
        value={[value]}
        onValueChange={(next) => {
          if (next[0]) onChange(next[0]);
        }}
        className="flex-nowrap"
      >
        {days.map((day) => (
          <ToggleGroupItem
            key={day.key}
            value={day.key}
            className="h-auto shrink-0 flex-col items-start gap-0 bg-card px-3.5 py-2.5 text-left aria-pressed:border-brand aria-pressed:bg-brand aria-pressed:text-white"
          >
            <span className="text-xs font-normal opacity-75">
              {day.key === todayKey ? "Tonight" : dowOfKey(day.key)}
            </span>
            <span className="font-display text-[20px] leading-tight">{dayOfKey(day.key)}</span>
            <span className="text-xs font-normal tabular-nums opacity-75">
              {day.tables === null ? "\u00a0" : `${day.tables} ${day.tables === 1 ? "table" : "tables"}`}
            </span>
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
    </div>
  );
}
