// Small display helpers shared across views. Pure, so the timeline and the
// queue can't drift on how they render the same instant.

/** Initials for an avatar: "Dana Whitfield" → "DW", "jordan@x.com" → "JO". */
export function initials(nameOrEmail: string | null | undefined): string {
  const raw = (nameOrEmail ?? "").trim();
  if (!raw) return "?";
  const name = raw.includes("@") ? raw.split("@")[0] : raw;
  const parts = name.split(/[\s._-]+/).filter(Boolean);
  if (parts.length === 0) return "?";
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return (parts[0][0] + parts[parts.length - 1][0]).toUpperCase();
}


/** "just now" / "4h ago" / "Mar 3". */
export function relativeTime(
  iso: string | null | undefined,
  now: number = Date.now(),
): string {
  if (!iso) return "";
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return "";
  const seconds = Math.round((now - then) / 1000);
  if (seconds < 45) return "just now";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.round(hours / 24);
  if (days < 7) return `${days}d ago`;
  return new Date(then).toLocaleDateString("en-US", { month: "short", day: "numeric" });
}

/** "3h 20m" / "45m" / "2d" — a duration an agent reads at a glance. */
export function duration(minutes: number): string {
  const abs = Math.abs(Math.round(minutes));
  if (abs < 60) return `${abs}m`;
  if (abs < 1440) {
    const hours = Math.floor(abs / 60);
    const rest = abs % 60;
    return rest === 0 ? `${hours}h` : `${hours}h ${rest}m`;
  }
  return `${Math.floor(abs / 1440)}d`;
}

const DAY = /^\d{4}-\d{2}-\d{2}$/;

const SHORT_DAY = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", timeZone: "UTC" });

/**
 * A calendar day, "YYYY-MM-DD", or "" when `value` is not one. A due date is
 * a day, not an instant, so it is stored and shown with no time zone.
 */
export function calendarDay(value: string | null | undefined): string {
  if (!value || !DAY.test(value)) return "";
  // Reject days that do not exist, such as 2026-02-30.
  const date = new Date(`${value}T00:00:00Z`);
  return !Number.isNaN(date.getTime()) && date.toISOString().startsWith(value) ? value : "";
}

/** "Dec 18" for "2026-12-18", the same in every time zone. "" for no day. */
export function shortDay(value: string | null | undefined): string {
  const day = calendarDay(value);
  return day ? SHORT_DAY.format(new Date(`${day}T00:00:00Z`)) : "";
}
