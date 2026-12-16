// Number and date formats for the dashboard. Each one uses a fixed locale, so
// the server render and the browser print the same string and hydration
// matches.

const COUNT_FORMAT = new Intl.NumberFormat("en-US");

/** A count with thousands separators: 1284 → "1,284". */
export function formatCount(n: number): string {
  return COUNT_FORMAT.format(n);
}

/** "Mar 4, 2026" from an ISO timestamp, or "—" when it does not parse. */
export function formatDate(iso: string | null | undefined): string {
  const t = Date.parse(iso ?? "");
  if (Number.isNaN(t)) return "—";
  return new Date(t).toLocaleDateString("en-US", {
    year: "numeric",
    month: "short",
    day: "numeric",
    timeZone: "UTC",
  });
}

/** An ISO timestamp from unix seconds (the invite API's `expires_at`). */
export function unixToIso(seconds: number): string {
  return new Date(seconds * 1000).toISOString();
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/**
 * "Sep 30" from `YYYY-MM-DD`, read as a calendar day (no time zone shift).
 * The year is added when it differs from the year of `today`: "Nov 3, 2025".
 */
export function shortDay(day: string, today?: string): string {
  const [y, m, d] = day.split("-").map(Number);
  const label = `${MONTHS[(m ?? 1) - 1]} ${d}`;
  return today && today.slice(0, 4) !== day.slice(0, 4) ? `${label}, ${y}` : label;
}

/** "1 task", "3 tasks". */
export function plural(n: number, one: string, many = `${one}s`): string {
  return `${formatCount(n)} ${n === 1 ? one : many}`;
}
