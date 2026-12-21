"use client";

import { Skeleton } from "@/components/ui/skeleton";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { labelTime } from "@/lib/labels";

export interface Seating {
  startsAt: string;
  /** Tables still free at this seating. */
  remaining: number;
  available: boolean;
}

/**
 * The seatings of one day, each with the tables left. A full seating stays
 * in the grid, disabled, so a guest sees the night fill up.
 */
export function SeatingGrid({
  seatings,
  closed,
  selected,
  onSelect,
  disabled = false,
}: {
  seatings: Seating[];
  /** The restaurant does not open that day. */
  closed: boolean;
  /** The `startsAt` of the chosen seating, or null. */
  selected: string | null;
  onSelect: (startsAt: string) => void;
  /** Locks the choice, for example while a reservation request runs. */
  disabled?: boolean;
}) {
  if (closed) {
    return <p className="py-6 text-center text-sm text-muted-foreground">Closed that day. Pick another day.</p>;
  }
  if (seatings.length === 0) {
    return (
      <p className="py-6 text-center text-sm text-muted-foreground">No seatings are left that day. Pick another day.</p>
    );
  }
  return (
    <div className="flex flex-col gap-3">
      <ToggleGroup
        aria-label="Seating"
        variant="outline"
        value={selected ? [selected] : []}
        disabled={disabled}
        onValueChange={(next) => {
          if (next[0]) onSelect(next[0]);
        }}
        className="grid w-full grid-cols-3 sm:grid-cols-4"
      >
        {seatings.map((seat) => (
          <ToggleGroupItem
            key={seat.startsAt}
            value={seat.startsAt}
            disabled={!seat.available}
            aria-label={`${labelTime(seat.startsAt)}, ${seat.available ? `${seat.remaining} tables left` : "full"}`}
            className="h-auto w-full flex-col gap-0 py-2 tabular-nums hover:border-brand disabled:opacity-40 aria-pressed:border-brand aria-pressed:bg-brand aria-pressed:text-white"
          >
            <span>{labelTime(seat.startsAt)}</span>
            <span className="text-[10px] font-normal opacity-70">
              {seat.available ? `${seat.remaining} left` : "Full"}
            </span>
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
      <p className="text-xs text-muted-foreground">The tables left update when other guests reserve.</p>
    </div>
  );
}

/** The grid's shape while the taken tables load. */
export function SeatingGridSkeleton() {
  return (
    <div className="grid grid-cols-3 gap-2 sm:grid-cols-4">
      {Array.from({ length: 8 }).map((_, i) => (
        <Skeleton key={i} className="h-12" />
      ))}
    </div>
  );
}
