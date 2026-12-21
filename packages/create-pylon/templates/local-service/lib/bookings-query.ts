// The filters behind the owner dashboard: which bookings each tab holds, in
// what order, and the filters the stat cards count. The server functions
// use them; tests call them directly.

import type { BookingTab } from "./bookings-view";

/** Rows in one page of the owner list. */
export const BOOKING_PAGE = 50;

export interface TabQuery {
  filter: Record<string, unknown>;
  dir: "asc" | "desc";
}

/**
 * Upcoming and To confirm run soonest first. Past and Cancelled run latest
 * first. A booking is upcoming until its end time.
 */
export function tabQuery(tab: BookingTab, nowIso: string): TabQuery {
  switch (tab) {
    case "upcoming":
      return { filter: { status: { $not: "cancelled" }, endsAt: { $gte: nowIso } }, dir: "asc" };
    case "pending":
      return { filter: { status: "pending", endsAt: { $gte: nowIso } }, dir: "asc" };
    case "past":
      return { filter: { status: { $not: "cancelled" }, endsAt: { $lt: nowIso } }, dir: "desc" };
    case "cancelled":
      return { filter: { status: "cancelled" }, dir: "desc" };
  }
}
