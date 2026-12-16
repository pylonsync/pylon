const MINUTE = 60_000;
const DAY_FORMAT = new Intl.DateTimeFormat("en-US", { weekday: "long" });
const DATE_FORMAT = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });
const DATE_YEAR_FORMAT = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", year: "numeric" });
const FULL_FORMAT = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeStyle: "short" });

function parse(iso: string | null | undefined): Date | null {
  if (!iso) return null;
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? null : date;
}

function startOfDay(date: Date): number {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/**
 * A short time for a list row, in local time:
 * - "Just now" for less than a minute (and for a time in the future),
 * - "N min ago" for less than an hour,
 * - "N hours ago" earlier on the same day,
 * - "Yesterday",
 * - the weekday for the 6 days before that,
 * - a date after that ("Mar 4", or "Mar 4, 2025" in another year).
 */
export function relativeTime(iso: string | null | undefined, now: Date): string {
  const date = parse(iso);
  if (!date) return "";
  const elapsed = now.getTime() - date.getTime();
  if (elapsed < MINUTE) return "Just now";
  if (elapsed < 60 * MINUTE) return `${Math.floor(elapsed / MINUTE)} min ago`;
  // Count days on the calendar, so 23:50 yesterday is "Yesterday" at 00:10.
  const days = Math.round((startOfDay(now) - startOfDay(date)) / (24 * 60 * MINUTE));
  if (days === 0) {
    const hours = Math.floor(elapsed / (60 * MINUTE));
    return hours === 1 ? "1 hour ago" : `${hours} hours ago`;
  }
  if (days === 1) return "Yesterday";
  if (days < 7) return DAY_FORMAT.format(date);
  return date.getFullYear() === now.getFullYear() ? DATE_FORMAT.format(date) : DATE_YEAR_FORMAT.format(date);
}

/** The full local date and time, for a tooltip or a title attribute. */
export function fullTime(iso: string | null | undefined): string {
  const date = parse(iso);
  return date ? FULL_FORMAT.format(date) : "";
}
