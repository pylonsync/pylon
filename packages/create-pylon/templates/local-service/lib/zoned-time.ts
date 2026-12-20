// Calendar math in one IANA time zone (the business's), with no dependency.
// The server and every browser use it, so opening hours, day keys and labels
// mean the same wall-clock time wherever the code runs.
//
// A day key is "YYYY-MM-DD" in the zone. A wall time is minutes after the
// zone's midnight on that day.

const formatters = new Map<string, Intl.DateTimeFormat>();

function partsFormatter(timeZone: string): Intl.DateTimeFormat {
  let f = formatters.get(timeZone);
  if (!f) {
    f = new Intl.DateTimeFormat("en-US", {
      timeZone,
      hourCycle: "h23",
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
    });
    formatters.set(timeZone, f);
  }
  return f;
}

export interface ZonedParts {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
}

/** The wall-clock date and time of an instant in `timeZone`. */
export function zonedParts(ms: number, timeZone: string): ZonedParts {
  const out: Record<string, number> = {};
  for (const p of partsFormatter(timeZone).formatToParts(new Date(ms))) {
    if (p.type !== "literal") out[p.type] = Number(p.value);
  }
  return { year: out.year, month: out.month, day: out.day, hour: out.hour, minute: out.minute };
}

/** True when `timeZone` is an IANA name this runtime knows. */
export function isTimeZone(timeZone: string): boolean {
  try {
    partsFormatter(timeZone);
    return true;
  } catch {
    return false;
  }
}

/** The zone's offset from UTC at an instant, in ms (Chicago in winter: -6 h). */
function offsetAt(ms: number, timeZone: string): number {
  const p = zonedParts(ms, timeZone);
  const wallAsUtc = Date.UTC(p.year, p.month - 1, p.day, p.hour, p.minute);
  return wallAsUtc - Math.floor(ms / 60_000) * 60_000;
}

function sameWall(ms: number, timeZone: string, key: string, minutes: number): boolean {
  const p = zonedParts(ms, timeZone);
  return keyOf(p.year, p.month, p.day) === key && p.hour * 60 + p.minute === minutes;
}

/**
 * The instant of a wall time on a day in `timeZone`, or null when that wall
 * time does not exist (the hour skipped when daylight saving time starts).
 * A wall time that happens twice (when it ends) gives the earlier instant.
 */
export function zonedInstant(key: string, minutes: number, timeZone: string): number | null {
  const [y, m, d] = key.split("-").map(Number);
  const wallAsUtc = Date.UTC(y, m - 1, d, 0, minutes);
  // UTC offsets run from -12 to +14 hours, so the instant is within 14 hours
  // of `wallAsUtc`. Try the offsets 24 hours before, at, and 24 hours after
  // it: a change of offset near the instant is between two of them.
  const candidates = [-24, 0, 24].map((h) => wallAsUtc - offsetAt(wallAsUtc + h * 3_600_000, timeZone));
  const hits = candidates.filter((ms) => sameWall(ms, timeZone, key, minutes));
  return hits.length > 0 ? Math.min(...hits) : null;
}

/** The first instant of a day in `timeZone`. Midnight can be skipped, so it may be later. */
export function dayStart(key: string, timeZone: string): number {
  for (let minutes = 0; minutes < 24 * 60; minutes += 15) {
    const ms = zonedInstant(key, minutes, timeZone);
    if (ms !== null) return ms;
  }
  throw new Error(`No time on ${key} in ${timeZone}.`);
}

function keyOf(y: number, m: number, d: number): string {
  return `${y}-${String(m).padStart(2, "0")}-${String(d).padStart(2, "0")}`;
}

/** The day key of an instant in `timeZone`. */
export function dayKeyOf(ms: number, timeZone: string): string {
  const p = zonedParts(ms, timeZone);
  return keyOf(p.year, p.month, p.day);
}

/** The day key `days` after `key` (negative goes back). */
export function addDays(key: string, days: number): string {
  const [y, m, d] = key.split("-").map(Number);
  const t = new Date(Date.UTC(y, m - 1, d + days));
  return keyOf(t.getUTCFullYear(), t.getUTCMonth() + 1, t.getUTCDate());
}

/** The weekday of a day key, 0 = Sunday. */
export function weekdayOfKey(key: string): number {
  const [y, m, d] = key.split("-").map(Number);
  return new Date(Date.UTC(y, m - 1, d)).getUTCDay();
}

/** "HH:MM" as minutes after midnight, or null when it is not a time of day. */
export function minutesOf(hhmm: string): number | null {
  const match = /^(\d{1,2}):(\d{2})$/.exec(hhmm);
  if (!match) return null;
  const minutes = Number(match[1]) * 60 + Number(match[2]);
  return Number(match[2]) < 60 && minutes <= 24 * 60 ? minutes : null;
}

/** The city part of an IANA name: "America/New_York" gives "New York". */
export function zoneCity(timeZone: string): string {
  return (timeZone.split("/").pop() ?? timeZone).replace(/_/g, " ");
}
