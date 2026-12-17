// Pure seating-time math, shared by the client picker (which times to show,
// how many tables are left) and the server checks in createReservation (is
// the time a seating, and is a table left). Both sides use the same code, so
// they agree.
//
// Reservations sit at fixed seating times: every `slotMinutes` from `open`
// up to and including `close`, the last seating. Each seating has
// `tablesPerSlot` tables, and a reservation takes one, so availability is a
// count of markers at one `startsAt`.
//
// Hours are wall-clock times in the restaurant's time zone
// (`reservations.timeZone` in site.config), so a seating is the same instant
// on the server and in every browser.

import type { DayHours } from "./site.config";
import { addDays, dayKeyOf, minutesOf, weekdayOfKey, zonedInstant } from "./zoned-time";

/**
 * The seatings of one day. `dayISODate` is a day key and `open`/`close` are
 * "HH:MM", in `timeZone`. A wall time that does not exist on that day
 * (skipped when daylight saving time starts) is left out.
 */
export function seatingsForDay(opts: {
  dayISODate: string;
  open: string;
  /** The last seating. */
  close: string;
  timeZone: string;
  slotMinutes: number;
  leadTimeHours: number;
  nowMs: number;
}): { startsAt: string; past: boolean }[] {
  const { dayISODate, timeZone, slotMinutes, leadTimeHours, nowMs } = opts;
  const openMin = minutesOf(opts.open);
  const closeMin = minutesOf(opts.close);
  if (openMin === null || closeMin === null || closeMin < openMin || slotMinutes <= 0) return [];
  const minStart = nowMs + leadTimeHours * 3_600_000;

  const out: { startsAt: string; past: boolean }[] = [];
  for (let wall = openMin; wall <= closeMin && wall < 24 * 60; wall += slotMinutes) {
    const s = zonedInstant(dayISODate, wall, timeZone);
    if (s === null) continue;
    out.push({ startsAt: new Date(s).toISOString(), past: s < minStart });
  }
  return out;
}

/** Why a requested time is not a seating. */
export type SeatingProblem = "closed" | "off_grid";

/**
 * Checks a requested time against the hours and the seating grid.
 * "closed": the day is closed, or the time is before the first seating or
 * after the last one. "off_grid": inside the hours, but not a seating time.
 * Null: the time is a seating.
 */
export function checkSeating(opts: {
  startMs: number;
  hours: Record<number, DayHours>;
  timeZone: string;
  slotMinutes: number;
}): SeatingProblem | null {
  const { startMs, hours, timeZone, slotMinutes } = opts;
  const day = dayKeyOf(startMs, timeZone);
  const today = hours[weekdayOfKey(day)];
  if (!today) return "closed";
  const grid = seatingsForDay({
    dayISODate: day,
    open: today.open,
    close: today.close,
    timeZone,
    slotMinutes,
    leadTimeHours: 0,
    nowMs: 0,
  });
  if (grid.length === 0) return "closed";
  const iso = new Date(startMs).toISOString();
  if (grid.some((seat) => seat.startsAt === iso)) return null;
  const first = Date.parse(grid[0].startsAt);
  const last = Date.parse(grid[grid.length - 1].startsAt);
  return startMs < first || startMs > last ? "closed" : "off_grid";
}

/** The weekday (0=Sun..6=Sat) of a day key. */
export const weekdayOf = weekdayOfKey;

/** The business day key `daysFromToday` days from the day of `nowMs` in `timeZone`. */
export function businessDayKey(daysFromToday: number, nowMs: number, timeZone: string): string {
  return addDays(dayKeyOf(nowMs, timeZone), daysFromToday);
}
