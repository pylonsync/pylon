// Pure helpers for the owner dashboard: which tab a booking is in, the
// numbers in the stat cards, and the day groups. Tests call them directly.

import type { BookingRow } from "./booking";
import type { ServiceItem } from "./site.config";

export type BookingTab = "upcoming" | "pending" | "past" | "cancelled";

export const BOOKING_TABS: Array<{ id: BookingTab; label: string }> = [
  { id: "upcoming", label: "Upcoming" },
  { id: "pending", label: "To confirm" },
  { id: "past", label: "Past" },
  { id: "cancelled", label: "Cancelled" },
];

/**
 * The bookings in each tab. `bookings` must be sorted by start time.
 * Upcoming and To confirm run soonest first; Past and Cancelled run latest first.
 */
export function bookingsByTab(bookings: BookingRow[], nowMs: number): Record<BookingTab, BookingRow[]> {
  const active = bookings.filter((b) => b.status !== "cancelled");
  const upcoming = active.filter((b) => Date.parse(b.endsAt) >= nowMs);
  return {
    upcoming,
    pending: upcoming.filter((b) => b.status === "pending"),
    past: active.filter((b) => Date.parse(b.endsAt) < nowMs).reverse(),
    cancelled: bookings.filter((b) => b.status === "cancelled").reverse(),
  };
}

/** True while a booking can still be confirmed or cancelled. */
export function isChangeable(booking: BookingRow): boolean {
  return booking.status !== "cancelled";
}

export interface BookingStats {
  upcoming: number;
  today: number;
  pending: number;
  /** The sum of the service prices booked in the next 7 days, in dollars. */
  nextWeekUsd: number;
}

export function bookingStats(bookings: BookingRow[], services: ServiceItem[], nowMs: number): BookingStats {
  const { upcoming, pending } = bookingsByTab(bookings, nowMs);
  const todayKey = new Date(nowMs).toDateString();
  const weekEnd = nowMs + 7 * 86_400_000;
  const price = (slug: string) => services.find((s) => s.slug === slug)?.priceUsd ?? 0;
  return {
    upcoming: upcoming.length,
    today: upcoming.filter((b) => new Date(b.startsAt).toDateString() === todayKey).length,
    pending: pending.length,
    nextWeekUsd: upcoming
      .filter((b) => Date.parse(b.startsAt) < weekEnd)
      .reduce((sum, b) => sum + price(b.serviceSlug), 0),
  };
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
