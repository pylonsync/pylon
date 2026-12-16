import type { SignupRow } from "@/lib/stats";

/** "Mar 2" for a "YYYY-MM-DD" day in UTC. */
export function formatDay(iso?: string): string {
  if (!iso) return "";
  const day = new Date(`${iso}T00:00:00Z`);
  return day.toLocaleDateString("en-US", { month: "short", day: "numeric", timeZone: "UTC" });
}

/** "Mar 2, 4:05 PM" in the reader's time zone, or "" for a bad value. */
export function formatDateTime(iso: string): string {
  const time = Date.parse(iso);
  if (Number.isNaN(time)) return "";
  return new Date(time).toLocaleString("en-US", {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

/** The signups as CSV: a header row, then one row per signup. */
export function signupsCsv(signups: SignupRow[]): string {
  const cell = (value: string) => (/[",\n]/.test(value) ? `"${value.replace(/"/g, '""')}"` : value);
  return ["email,joined_at", ...signups.map((s) => `${cell(s.email)},${cell(s.createdAt)}`)].join("\n");
}
