// Shape of a booking row as the owner dashboard sees it, shared by the server
// queries (functions/bookingsForOwner.ts, functions/bookingSummaryForOwner.ts)
// and the client view (app/dashboard/dashboard-view.tsx). The client imports
// only the types, never server code.

import type { PageCursor } from "./key-page";
import type { BookingTab } from "./bookings-view";

export interface BookingRow {
  id: string;
  serviceSlug: string;
  startsAt: string;
  endsAt: string;
  customerName: string;
  customerEmail: string;
  customerPhone?: string | null;
  status: string; // "pending" | "confirmed" | "cancelled"
  createdAt: string;
}

// The owner queries return a discriminated result rather than throwing on a
// non-owner: a query has no `ctx.error`, and a bare throw reaches the client as
// a stripped HANDLER_ERROR. A non-owner gets `{ authorized: false }` and NO
// booking data.
export type BookingPageResult =
  | { authorized: true; tab: BookingTab; rows: BookingRow[]; next: PageCursor | null }
  | { authorized: false };

export type BookingResult = { authorized: true; booking: BookingRow | null } | { authorized: false };

export type BookingSummaryResult =
  | {
      authorized: true;
      /** The number of bookings in each tab. */
      counts: Record<BookingTab, number>;
      /** Upcoming bookings that start today in the shop's time zone. */
      today: number;
      /** The sum of the service prices booked in the next 7 days, in dollars. */
      nextWeekUsd: number;
    }
  | { authorized: false };
