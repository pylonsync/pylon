// The filters behind the owner dashboard and the checks on the day ranges
// the dashboard sends. The server functions use them; tests call them
// directly.

import { pageByKey, type KeyPage, type PageCursor, type PageReader } from "./key-page";

/** Rows in one page of a day's book. */
export const BOOK_PAGE = 50;

/** A reservation can still change until an hour after its seating. */
export const GRACE_MS = 3_600_000;

const HOUR_MS = 3_600_000;

export interface DayRange {
  key: string;
  /** The local midnight that starts the day, as an ISO string. */
  from: string;
  /** The local midnight that ends the day, as an ISO string. */
  to: string;
}

export const NOT_CANCELLED = { $not: "cancelled" } as const;

/**
 * Read one local day the client sends. The server cannot know the browser's
 * time zone, so the browser sends its day bounds. A day is 23 to 25 hours
 * long. Returns null for anything else.
 */
export function parseDay(value: unknown): DayRange | null {
  if (!value || typeof value !== "object") return null;
  const { key, from, to } = value as Record<string, unknown>;
  if (typeof key !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(key)) return null;
  if (typeof from !== "string" || typeof to !== "string" || from.length > 40 || to.length > 40) return null;
  const start = Date.parse(from);
  const end = Date.parse(to);
  if (!Number.isFinite(start) || !Number.isFinite(end)) return null;
  const span = end - start;
  if (span < 23 * HOUR_MS || span > 25 * HOUR_MS) return null;
  return { key, from: new Date(start).toISOString(), to: new Date(end).toISOString() };
}

/**
 * The guests across the reservations that match `filter`. A count per party
 * size is used, so no row is loaded: the sum of count(partySize >= j) for j
 * from 1 to `maxParty` is the sum of the party sizes up to `maxParty`. A
 * party larger than `maxParty` (possible only after the limit was lowered)
 * adds the rest from a key-paged read of those few rows.
 */
export async function coversOf(db: PageReader, filter: Record<string, unknown>, maxParty: number): Promise<number> {
  let covers = 0;
  for (let j = 1; j <= maxParty; j++) {
    covers += await db.count("Reservation", { ...filter, partySize: { $gte: j } });
  }
  if ((await db.count("Reservation", { ...filter, partySize: { $gt: maxParty } })) === 0) return covers;
  let after: PageCursor | null = null;
  for (;;) {
    const page: KeyPage<{ id: string; partySize: number }> = await pageByKey(db, {
      entity: "Reservation",
      filter: { ...filter, partySize: { $gt: maxParty } },
      key: "startsAt",
      keyType: "datetime",
      dir: "asc",
      size: 200,
      after,
    });
    if (page.rows.length === 0) return covers;
    for (const row of page.rows) covers += row.partySize - maxParty;
    if (!page.next) return covers;
    after = page.next;
  }
}
