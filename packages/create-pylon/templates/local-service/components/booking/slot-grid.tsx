"use client";

import { Skeleton } from "@/components/ui/skeleton";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { labelTime } from "@/lib/labels";
import type { Slot } from "@/lib/slots";

/**
 * The start times of one day. A booked time stays in the grid, struck out and
 * disabled, so a visitor sees the day fill up. Times too soon to book are
 * left out.
 */
export function SlotGrid({
  slots,
  selected,
  onSelect,
  disabled = false,
}: {
  slots: Slot[];
  /** The `startsAt` of the chosen time, or null. */
  selected: string | null;
  onSelect: (slot: Slot) => void;
  /** Locks the choice, for example while a booking request runs. */
  disabled?: boolean;
}) {
  const visible = slots.filter((slot) => slot.state !== "past");
  const open = visible.filter((slot) => slot.available).length;

  if (slots.length === 0) {
    return <p className="py-6 text-center text-sm text-muted-foreground">Closed that day. Pick another day.</p>;
  }
  if (visible.length === 0) {
    return (
      <p className="py-6 text-center text-sm text-muted-foreground">No times are left that day. Pick another day.</p>
    );
  }

  return (
    <div className="flex flex-col gap-3">
      <ToggleGroup
        aria-label="Time"
        variant="outline"
        value={selected ? [selected] : []}
        disabled={disabled}
        onValueChange={(next) => {
          const slot = visible.find((s) => s.startsAt === next[0]);
          if (slot) onSelect(slot);
        }}
        className="grid w-full grid-cols-3 sm:grid-cols-4"
      >
        {visible.map((slot) => (
          <ToggleGroupItem
            key={slot.startsAt}
            value={slot.startsAt}
            disabled={!slot.available}
            aria-label={slot.available ? labelTime(slot.startsAt) : `${labelTime(slot.startsAt)}, booked`}
            className="h-9 w-full border-ink/40 text-[13px] tabular-nums hover:border-brand hover:bg-transparent disabled:border-ink/15 disabled:line-through disabled:opacity-40 aria-pressed:border-brand aria-pressed:bg-brand aria-pressed:text-cream"
          >
            {labelTime(slot.startsAt)}
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
      <p className="text-xs text-muted-foreground">
        {open} open. A struck-out time is booked. The grid updates when someone books.
      </p>
    </div>
  );
}

/** The grid's shape while the booked times load. */
export function SlotGridSkeleton() {
  return (
    <div className="grid grid-cols-3 gap-2 sm:grid-cols-4">
      {Array.from({ length: 8 }).map((_, i) => (
        <Skeleton key={i} className="h-9 bg-ink/10" />
      ))}
    </div>
  );
}
