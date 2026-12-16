// Pure helpers for the owner dashboard: the open days with their
// reservations, the stat numbers, and the seatings of one day. Tests call
// them directly.

import type { ReservationRow } from "./reservation";
import type { DayHours } from "./site.config";
import { localDateKey } from "./slots";

/** A reservation can still change until an hour after its seating. */
const GRACE_MS = 3_600_000;

/** The local "YYYY-MM-DD" of an instant. */
export function dayKey(iso: string): string {
  const d = new Date(iso);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

export function isActive(row: ReservationRow): boolean {
  return row.status !== "cancelled";
}

/** True once the seating is more than an hour gone. Such a row takes no action. */
export function isPast(row: ReservationRow, nowMs: number): boolean {
  return Date.parse(row.startsAt) < nowMs - GRACE_MS;
}

export interface BookDay {
  key: string;
  rows: ReservationRow[];
  /** Guests across the day's reservations that are not cancelled. */
  covers: number;
}

/** The next `count` open days from today, each with its reservations by time. */
export function openDays(
  reservations: ReservationRow[],
  hours: Record<number, DayHours>,
  nowMs: number,
  count = 14,
): BookDay[] {
  const byDay = new Map<string, ReservationRow[]>();
  for (const row of reservations) {
    const key = dayKey(row.startsAt);
    const list = byDay.get(key) ?? [];
    list.push(row);
    byDay.set(key, list);
  }
  const out: BookDay[] = [];
  for (let i = 0; i < 21 && out.length < count; i++) {
    const key = localDateKey(i, nowMs);
    const [y, m, d] = key.split("-").map(Number);
    if (!hours[new Date(y, m - 1, d).getDay()]) continue;
    const rows = [...(byDay.get(key) ?? [])].sort((a, b) => a.startsAt.localeCompare(b.startsAt));
    out.push({ key, rows, covers: rows.filter(isActive).reduce((n, r) => n + r.partySize, 0) });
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

export function bookStats(reservations: ReservationRow[], nowMs: number): BookStats {
  const active = reservations.filter(isActive);
  const upcoming = active.filter((r) => !isPast(r, nowMs));
  const today = localDateKey(0, nowMs);
  // Every active table today, seated or not, so the number matches the day strip.
  const tonight = active.filter((r) => dayKey(r.startsAt) === today);
  const weekEnd = nowMs + 7 * 86_400_000;
  return {
    tonight: tonight.length,
    tonightCovers: tonight.reduce((n, r) => n + r.partySize, 0),
    weekCovers: upcoming.filter((r) => Date.parse(r.startsAt) < weekEnd).reduce((n, r) => n + r.partySize, 0),
    upcoming: upcoming.length,
    pending: upcoming.filter((r) => r.status === "pending").length,
  };
}

/** One day's reservations grouped by seating time, in time order. */
export function bySeating(rows: ReservationRow[]): Array<{ startsAt: string; rows: ReservationRow[] }> {
  const groups = new Map<string, ReservationRow[]>();
  for (const row of rows) {
    const list = groups.get(row.startsAt) ?? [];
    list.push(row);
    groups.set(row.startsAt, list);
  }
  return Array.from(groups, ([startsAt, list]) => ({ startsAt, rows: list }));
}
