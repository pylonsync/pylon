// Pure helpers for the owner dashboard: the tabs, which bookings can still
// change, and the day groups. Tests call them directly.

import type { BookingRow } from "./booking";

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

/** The end of the local day that contains `nowMs`, as an ISO string. */
export function localDayEnd(nowMs: number): string {
  const d = new Date(nowMs);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + 1).toISOString();
}

/**
 * Bookings grouped by local calendar day, in the order given. `key` is the
 * day as "YYYY-MM-DD". The label has the year when it is not the year of `nowMs`.
 */
export function groupByDay(
  bookings: BookingRow[],
  nowMs = Date.now(),
): Array<{ key: string; day: string; bookings: BookingRow[] }> {
  const thisYear = new Date(nowMs).getFullYear();
  const groups = new Map<string, { key: string; day: string; bookings: BookingRow[] }>();
  for (const booking of bookings) {
    const at = new Date(booking.startsAt);
    const key = `${at.getFullYear()}-${String(at.getMonth() + 1).padStart(2, "0")}-${String(at.getDate()).padStart(2, "0")}`;
    let group = groups.get(key);
    if (!group) {
      const day = at.toLocaleDateString("en-US", {
        weekday: "long",
        month: "short",
        day: "numeric",
        year: at.getFullYear() === thisYear ? undefined : "numeric",
      });
      group = { key, day, bookings: [] };
      groups.set(key, group);
    }
    group.bookings.push(booking);
  }
  return Array.from(groups.values());
}
