// Pure helpers for the owner dashboard: the tabs, which bookings can still
// change, and the day groups. Tests call them directly.

import type { BookingRow } from "./booking";
import { addDays, dayKeyOf, dayStart, zonedParts } from "./zoned-time";

export type BookingTab = "upcoming" | "pending" | "past" | "cancelled";

export const BOOKING_TABS: Array<{ id: BookingTab; label: string }> = [
  { id: "upcoming", label: "Upcoming" },
  { id: "pending", label: "To confirm" },
  { id: "past", label: "Past" },
  { id: "cancelled", label: "Cancelled" },
];

/** The numbers in the stat cards. */
export interface BookingStats {
  upcoming: number;
  today: number;
  pending: number;
  /** The sum of the service prices booked in the next 7 days, in dollars. */
  nextWeekUsd: number;
}

/** True while a booking can still be confirmed or cancelled. */
export function isChangeable(booking: BookingRow): boolean {
  return booking.status !== "cancelled";
}

/** The end of the business day that contains `nowMs`, as an ISO string. */
export function businessDayEnd(nowMs: number, timeZone: string): string {
  return new Date(dayStart(addDays(dayKeyOf(nowMs, timeZone), 1), timeZone)).toISOString();
}

/**
 * Bookings grouped by business day in `timeZone`, in the order given. `key`
 * is the day as "YYYY-MM-DD". The label has the year when it is not the year
 * of `nowMs`.
 */
export function groupByDay(
  bookings: BookingRow[],
  timeZone: string,
  nowMs = Date.now(),
): Array<{ key: string; day: string; bookings: BookingRow[] }> {
  const thisYear = zonedParts(nowMs, timeZone).year;
  const groups = new Map<string, { key: string; day: string; bookings: BookingRow[] }>();
  for (const booking of bookings) {
    const at = Date.parse(booking.startsAt);
    const key = dayKeyOf(at, timeZone);
    let group = groups.get(key);
    if (!group) {
      const day = new Date(at).toLocaleDateString("en-US", {
        timeZone,
        weekday: "long",
        month: "short",
        day: "numeric",
        year: zonedParts(at, timeZone).year === thisYear ? undefined : "numeric",
      });
      group = { key, day, bookings: [] };
      groups.set(key, group);
    }
    group.bookings.push(booking);
  }
  return Array.from(groups.values());
}
