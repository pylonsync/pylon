// Pure helpers for the owner dashboard: the open days with their bounds, the
// stat numbers, and the seatings of one day. Tests call them directly.

import type { BookRow, ReservationRow } from "./reservation";
import type { DayHours } from "./site.config";
import type { DayRange } from "./book-query";
import { GRACE_MS } from "./book-query";
import { businessDayKey, weekdayOf } from "./slots";
import { addDays, dayStart } from "./zoned-time";

export function isActive(row: ReservationRow): boolean {
  return row.status !== "cancelled";
}

/** True once the seating is more than an hour gone. Such a row takes no action. */
export function isPast(row: ReservationRow, nowMs: number): boolean {
  return Date.parse(row.startsAt) < nowMs - GRACE_MS;
}

/** A day of the restaurant ("YYYY-MM-DD" in `timeZone`), as the instants that start and end it. */
export function dayRange(key: string, timeZone: string): DayRange {
  return {
    key,
    from: new Date(dayStart(key, timeZone)).toISOString(),
    to: new Date(dayStart(addDays(key, 1), timeZone)).toISOString(),
  };
}

/**
 * The next `count` days of the restaurant from today that can hold a
 * reservation: the open days, and a closed day after a day whose last
 * seating is "24:00", as that seating is at 00:00 on the closed day.
 */
export function openDayKeys(hours: Record<number, DayHours>, timeZone: string, nowMs: number, count = 14): string[] {
  const out: string[] = [];
  for (let i = 0; i < 21 && out.length < count; i++) {
    const key = businessDayKey(i, nowMs, timeZone);
    if (hours[weekdayOf(key)] || hours[weekdayOf(addDays(key, -1))]?.close === "24:00") out.push(key);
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
