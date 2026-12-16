// Date formats for the dashboard.

/** "Mar 4" for a YYYY-MM-DD day. */
export function formatDay(iso?: string): string {
  if (!iso) return "";
  const date = new Date(`${iso}T00:00:00Z`);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleDateString("en-US", { month: "short", day: "numeric", timeZone: "UTC" });
}

/** "Mar 4, 3:05 PM" for an ISO time, in the viewer's time zone. */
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

/** The subscribers as CSV text: a header row, then email and join time. */
export function subscribersCsv(rows: ReadonlyArray<{ email: string; createdAt: string }>): string {
  const cell = (v: string) => (/[",\n]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v);
  return ["email,subscribed_at", ...rows.map((r) => `${cell(r.email)},${cell(r.createdAt)}`)].join("\n");
}
