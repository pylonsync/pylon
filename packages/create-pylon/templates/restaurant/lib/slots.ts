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
 * The seatings of one day, from its hours in `hours` (0=Sun..6=Sat, null =
 * closed). Times are wall times in `timeZone`. A wall time that does not
 * exist on that day (skipped when daylight saving time starts) is left out.
 * A "24:00" last seating is 00:00 on the next day. When the next day opens
 * at "00:00", that seating is in the next day's grid only, so one instant is
 * one seating.
 */
export function seatingsForDay(opts: {
  dayISODate: string;
  hours: Record<number, DayHours>;
  timeZone: string;
  slotMinutes: number;
  leadTimeHours: number;
  nowMs: number;
}): { startsAt: string; past: boolean }[] {
  const minStart = opts.nowMs + opts.leadTimeHours * 3_600_000;
  return seatingInstants(opts, false).map((s) => ({ startsAt: new Date(s).toISOString(), past: s < minStart }));
}

/**
 * The seating instants of one day, from `open` up to and including `close`.
 * With `keepSharedMidnight`, a "24:00" close stays in the list even when the
 * next day opens at "00:00": the day's hours still end there.
 */
function seatingInstants(
  opts: { dayISODate: string; hours: Record<number, DayHours>; timeZone: string; slotMinutes: number },
  keepSharedMidnight: boolean,
): number[] {
  const { dayISODate, hours, timeZone, slotMinutes } = opts;
  const today = hours[weekdayOfKey(dayISODate)];
  if (!today) return [];
  const openMin = minutesOf(today.open);
  const closeMin = minutesOf(today.close);
  if (openMin === null || closeMin === null || closeMin < openMin || slotMinutes <= 0) return [];
  const nextOpen = hours[weekdayOfKey(addDays(dayISODate, 1))]?.open;
  const nextHasMidnight = nextOpen !== undefined && minutesOf(nextOpen) === 0;

  const out: number[] = [];
  for (let wall = openMin; wall <= closeMin; wall += slotMinutes) {
    if (wall === 24 * 60 && nextHasMidnight && !keepSharedMidnight) break;
    const s = wall === 24 * 60 ? zonedInstant(addDays(dayISODate, 1), 0, timeZone) : zonedInstant(dayISODate, wall, timeZone);
    if (s !== null) out.push(s);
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
  // A seating belongs to its own day, or to the day before when that day's
  // last seating is "24:00".
  const day = dayKeyOf(startMs, timeZone);
  let problem: SeatingProblem = "closed";
  for (const key of [day, addDays(day, -1)]) {
    // The day's own hours, with a shared midnight kept as their end, so the
    // time just before it is off the grid and not closed.
    const grid = seatingInstants({ dayISODate: key, hours, timeZone, slotMinutes }, true);
    if (grid.length === 0) continue;
    if (grid.includes(startMs)) return null;
    if (startMs >= grid[0] && startMs <= grid[grid.length - 1]) problem = "off_grid";
  }
  return problem;
}

/** The weekday (0=Sun..6=Sat) of a day key. */
export const weekdayOf = weekdayOfKey;

/** The business day key `daysFromToday` days from the day of `nowMs` in `timeZone`. */
export function businessDayKey(daysFromToday: number, nowMs: number, timeZone: string): string {
  return addDays(dayKeyOf(nowMs, timeZone), daysFromToday);
}
