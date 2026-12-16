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

/** Bookings grouped by local calendar day, in the order given. */
export function groupByDay(bookings: BookingRow[]): Array<{ day: string; bookings: BookingRow[] }> {
  const groups = new Map<string, BookingRow[]>();
  for (const booking of bookings) {
    const day = new Date(booking.startsAt).toLocaleDateString("en-US", {
      weekday: "long",
      month: "short",
      day: "numeric",
    });
    const list = groups.get(day) ?? [];
    list.push(booking);
    groups.set(day, list);
  }
  return Array.from(groups, ([day, list]) => ({ day, bookings: list }));
}
