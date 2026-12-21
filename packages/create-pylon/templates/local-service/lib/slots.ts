// Pure slot math, shared by the client time picker (which slots to show and
// which to grey out) and the server checks in createBooking (is the time on
// the grid, inside opening hours, and still free). Both sides use the same
// code, so they agree.
//
// Opening hours are wall-clock times in the business time zone
// (`booking.timeZone` in site.config), so a slot is the same instant on the
// server and in every browser. Overlap and lead-time checks compare instants.

import type { DayHours } from "./site.config";
import { addDays, dayKeyOf, dayStart, minutesOf, weekdayOfKey, zonedInstant } from "./zoned-time";

export interface BusyRange {
  startsAt: string;
  endsAt: string;
}

export interface Slot {
  /** ISO-8601 start instant. */
  startsAt: string;
  /** ISO-8601 end instant (start + service duration). */
  endsAt: string;
  /** False when the slot is in the past (within lead time) or overlaps a booking. */
  available: boolean;
  /** Why it is unavailable: "past" (too soon to book) or "taken" (booked). */
  state: "open" | "past" | "taken";
}

/** Half-open interval overlap: [aStart,aEnd) intersects [bStart,bEnd). */
export function rangesOverlap(
  aStart: number,
  aEnd: number,
  bStart: number,
  bEnd: number,
): boolean {
  return aStart < bEnd && bStart < aEnd;
}

/**
 * The bookable slots of one business day for one service.
 *
 * `dayISODate` is a day key ("YYYY-MM-DD") and `open`/`close` are "HH:MM",
 * both in `timeZone`. A slot starts every `slotMinutes` from `open` and lasts
 * `durationMin`; it must end by `close`. A start time that does not exist on
 * that day (skipped when daylight saving time starts) is left out. A slot is
 * unavailable if it starts before `now + leadTimeHours` or overlaps a `busy` range.
 */
export function slotsForDay(opts: {
  dayISODate: string;
  open: string;
  close: string;
  timeZone: string;
  slotMinutes: number;
  durationMin: number;
  leadTimeHours: number;
  busy: BusyRange[];
  nowMs: number;
}): Slot[] {
  const { dayISODate, timeZone, slotMinutes, durationMin, leadTimeHours, busy, nowMs } = opts;
  const window = dayWindow(dayISODate, opts.open, opts.close, timeZone);
  if (!window || slotMinutes <= 0) return [];
  const minStart = nowMs + leadTimeHours * 3_600_000;
  const dur = durationMin * 60_000;
  const busyMs = busy.map((b) => [Date.parse(b.startsAt), Date.parse(b.endsAt)] as const);

  const slots: Slot[] = [];
  for (let wall = window.openMin; wall < window.closeMin; wall += slotMinutes) {
    const s = zonedInstant(dayISODate, wall, timeZone);
    if (s === null) continue;
    const e = s + dur;
    if (e > window.closeMs) break;
    const past = s < minStart;
    const taken = busyMs.some(([bs, be]) => rangesOverlap(s, e, bs, be));
    slots.push({
      startsAt: new Date(s).toISOString(),
      endsAt: new Date(e).toISOString(),
      available: !past && !taken,
      state: past ? "past" : taken ? "taken" : "open",
    });
  }
  return slots;
}

/** Why a requested start time cannot be booked, before lead time and overlap checks. */
export type SlotProblem = "closed" | "off_grid";

/**
 * Checks a requested booking against the opening hours and the slot grid.
 * "closed": the day is closed, or the booking starts before opening or ends
 * after closing. "off_grid": inside the hours, but not a start time the
 * picker offers. Null: the time is on the grid.
 */
export function checkSlot(opts: {
  startMs: number;
  durationMin: number;
  hours: Record<number, DayHours>;
  timeZone: string;
  slotMinutes: number;
}): SlotProblem | null {
  const { startMs, durationMin, hours, timeZone, slotMinutes } = opts;
  const day = dayKeyOf(startMs, timeZone);
  const today = hours[weekdayOfKey(day)];
  const window = today ? dayWindow(day, today.open, today.close, timeZone) : null;
  if (!today || !window) return "closed";
  if (startMs < window.openMs || startMs + durationMin * 60_000 > window.closeMs) return "closed";
  const grid = slotsForDay({
    dayISODate: day,
    open: today.open,
    close: today.close,
    timeZone,
    slotMinutes,
    durationMin,
    leadTimeHours: 0,
    busy: [],
    nowMs: 0,
  });
  const iso = new Date(startMs).toISOString();
  return grid.some((slot) => slot.startsAt === iso) ? null : "off_grid";
}

/** A day's opening window as wall minutes and as instants, or null when the hours are not valid. */
export function dayWindow(day: string, open: string, close: string, timeZone: string) {
  const openMin = minutesOf(open);
  const closeMin = minutesOf(close);
  if (openMin === null || closeMin === null || closeMin <= openMin) return null;
  const openMs = firstInstantFrom(day, openMin, timeZone);
  const closeMs = firstInstantFrom(day, closeMin, timeZone);
  if (openMs === null || closeMs === null) return null;
  return { openMin, closeMin, openMs, closeMs };
}

/** The instant of a wall time, or of the first wall time after it that exists. */
function firstInstantFrom(day: string, minutes: number, timeZone: string): number | null {
  for (let m = minutes; m <= minutes + 120 && m < 24 * 60; m++) {
    const ms = zonedInstant(day, m, timeZone);
    if (ms !== null) return ms;
  }
  return minutes === 24 * 60 ? dayStart(addDays(day, 1), timeZone) : null;
}

/** The weekday (0=Sun..6=Sat) of a day key. */
export const weekdayOf = weekdayOfKey;

/** The business day key `daysFromToday` days from the day of `nowMs` in `timeZone`. */
export function businessDayKey(daysFromToday: number, nowMs: number, timeZone: string): string {
  return addDays(dayKeyOf(nowMs, timeZone), daysFromToday);
}
