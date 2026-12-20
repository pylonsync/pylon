// Shape of a reservation row as the owner dashboard sees it, shared by the
// server queries (functions/reservationsForOwner.ts,
// functions/reservationSummaryForOwner.ts) and the client view. The client
// imports only the types, never server code.

import type { PageCursor } from "./key-page";
import type { BookStats } from "./reservations-view";

export interface ReservationRow {
  id: string;
  startsAt: string;
  partySize: number;
  customerName: string;
  customerEmail: string;
  customerPhone?: string | null;
  notes?: string | null;
  status: string; // "pending" | "confirmed" | "cancelled"
  createdAt: string;
}

/** A row of a day's book, with the tables taken at its seating. */
export interface BookRow extends ReservationRow {
  tablesTaken: number;
}

// The owner queries return a discriminated result rather than throwing on a
// non-owner: a query has no `ctx.error`, and a bare throw reaches the client as
// a stripped HANDLER_ERROR. A non-owner gets `{ authorized: false }` and NO data.
export type ReservationResult =
  | { authorized: true; reservation: ReservationRow | null }
  | { authorized: false };

export type BookPageResult =
  | { authorized: true; rows: BookRow[]; next: PageCursor | null }
  | { authorized: false };

export type BookSummaryResult =
  | {
      authorized: true;
      /** The tables booked on each day the dashboard asked about, by day key. */
      tablesByDay: Record<string, number>;
      stats: BookStats;
    }
  | { authorized: false };
