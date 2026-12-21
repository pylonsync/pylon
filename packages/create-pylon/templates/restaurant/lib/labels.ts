// Date and time labels shared by the reservation picker and the owner dashboard.
// Every label is in the restaurant's time zone (`reservations.timeZone`), so
// the server and every browser show the same times.

import { siteConfig } from "./site.config";

const timeZone = siteConfig.reservations.timeZone;

/** For an ISO instant (a slot's `startsAt`), in the restaurant's time zone. */
export function labelDow(iso: string): string {
  return new Date(iso).toLocaleDateString(undefined, { timeZone, weekday: "short" });
}
export function labelDay(iso: string): string {
  return new Date(iso).toLocaleDateString(undefined, { timeZone, month: "short", day: "numeric" });
}
export function labelTime(iso: string): string {
  return new Date(iso).toLocaleTimeString(undefined, { timeZone, hour: "numeric", minute: "2-digit" });
}
/** "Tue Sep 29 at 10:30 AM". */
export function labelWhen(iso: string): string {
  return `${labelDow(iso)} ${labelDay(iso)} at ${labelTime(iso)}`;
}

// A day key ("YYYY-MM-DD") names a calendar date, so it is labelled at noon
// UTC in UTC: the same date for every zone.
function keyToDate(key: string): Date {
  const [y, m, d] = key.split("-").map(Number);
  return new Date(Date.UTC(y, m - 1, d, 12));
}
export function dowOfKey(key: string): string {
  return keyToDate(key).toLocaleDateString(undefined, { timeZone: "UTC", weekday: "short" });
}
export function dayOfKey(key: string): string {
  return keyToDate(key).toLocaleDateString(undefined, { timeZone: "UTC", month: "short", day: "numeric" });
}
