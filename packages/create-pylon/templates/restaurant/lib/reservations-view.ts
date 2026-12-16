// Pure helpers for the owner dashboard: the open days with their bounds, the
// stat numbers, and the seatings of one day. Tests call them directly.

import type { BookRow, ReservationRow } from "./reservation";
import type { DayHours } from "./site.config";
import type { DayRange } from "./book-query";
import { GRACE_MS } from "./book-query";
import { localDateKey } from "./slots";

export function isActive(row: ReservationRow): boolean {
  return row.status !== "cancelled";
}

/** True once the seating is more than an hour gone. Such a row takes no action. */
export function isPast(row: ReservationRow, nowMs: number): boolean {
  return Date.parse(row.startsAt) < nowMs - GRACE_MS;
}

/** The local day of a "YYYY-MM-DD" key, as the instants that start and end it. */
export function dayRange(key: string): DayRange {
  const [y, m, d] = key.split("-").map(Number);
  return { key, from: new Date(y, m - 1, d).toISOString(), to: new Date(y, m - 1, d + 1).toISOString() };
}

/** The next `count` open days from today. */
export function openDayKeys(hours: Record<number, DayHours>, nowMs: number, count = 14): string[] {
  const out: string[] = [];
  for (let i = 0; i < 21 && out.length < count; i++) {
    const key = localDateKey(i, nowMs);
    const [y, m, d] = key.split("-").map(Number);
    if (hours[new Date(y, m - 1, d).getDay()]) out.push(key);
  }
  return out;
}

export interface BookStats {
  tonight: number;
  tonightCovers: number;
  weekCovers: number;
  upcoming: number;
  pending: number;
}

/** One day's reservations grouped by seating time, in the order given. */
export function bySeating(rows: BookRow[]): Array<{ startsAt: string; tablesTaken: number; rows: BookRow[] }> {
  const groups = new Map<string, BookRow[]>();
  for (const row of rows) {
    const list = groups.get(row.startsAt) ?? [];
    list.push(row);
    groups.set(row.startsAt, list);
  }
  return Array.from(groups, ([startsAt, list]) => ({
    startsAt,
    tablesTaken: Math.max(...list.map((r) => r.tablesTaken)),
    rows: list,
  }));
}
