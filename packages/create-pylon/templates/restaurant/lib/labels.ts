// Date and time labels shared by the booking picker and the owner dashboard.

/** For an ISO instant (a slot's `startsAt`), in the viewer's local time. */
export function labelDow(iso: string): string {
  return new Date(iso).toLocaleDateString(undefined, { weekday: "short" });
}
export function labelDay(iso: string): string {
  return new Date(iso).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
export function labelTime(iso: string): string {
  return new Date(iso).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
}
/** "Tue Sep 29 at 10:30 AM". */
export function labelWhen(iso: string): string {
  return `${labelDow(iso)} ${labelDay(iso)} at ${labelTime(iso)}`;
}

// A local day key ("YYYY-MM-DD") is parsed from its parts. `new Date("2026-06-15")`
// is UTC midnight, which is the day before in zones west of UTC.
function keyToLocalDate(key: string): Date {
  const [y, m, d] = key.split("-").map(Number);
  return new Date(y, m - 1, d);
}
export function dowOfKey(key: string): string {
  return keyToLocalDate(key).toLocaleDateString(undefined, { weekday: "short" });
}
export function dayOfKey(key: string): string {
  return keyToLocalDate(key).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
