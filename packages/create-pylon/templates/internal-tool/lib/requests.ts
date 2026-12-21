// Requests: the statuses, the categories, and the list logic. Pure, so the
// table, the tabs and the server functions share one definition, and the
// tests run without a server.

export type RequestStatus = "pending" | "approved" | "rejected";
export type Category = "software" | "hardware" | "travel" | "other";

export interface RequestRow {
  id: string;
  title: string;
  details?: string | null;
  amountCents?: number | null;
  category: string;
  status: string;
  requesterId: string;
  requesterName: string;
  decidedById?: string | null;
  decidedByName?: string | null;
  decidedAt?: string | null;
  decisionNote?: string | null;
  createdAt?: string | null;
  updatedAt?: string | null;
}

export interface ActivityRow {
  id: string;
  requestId: string;
  actorId?: string | null;
  actorName: string;
  kind: string;
  text?: string | null;
  createdAt?: string | null;
}

export const STATUSES: Array<{ id: RequestStatus; label: string }> = [
  { id: "pending", label: "Pending" },
  { id: "approved", label: "Approved" },
  { id: "rejected", label: "Rejected" },
];

export const CATEGORIES: Array<{ id: Category; label: string }> = [
  { id: "software", label: "Software" },
  { id: "hardware", label: "Hardware" },
  { id: "travel", label: "Travel" },
  { id: "other", label: "Other" },
];

export function isCategory(value: unknown): value is Category {
  return CATEGORIES.some((c) => c.id === value);
}

export function statusLabel(status: string): string {
  return STATUSES.find((s) => s.id === status)?.label ?? status;
}

export function categoryLabel(category: string): string {
  return CATEGORIES.find((c) => c.id === category)?.label ?? category;
}

/** The tabs over the list. "all" shows every status. */
export const TABS = [...STATUSES.map((s) => ({ id: s.id as string, label: s.label })), { id: "all", label: "All" }];

export const SORTS = [
  { id: "newest", label: "Newest first" },
  { id: "oldest", label: "Oldest first" },
  { id: "amount-desc", label: "Highest amount" },
  { id: "amount-asc", label: "Lowest amount" },
] as const;

export type SortId = (typeof SORTS)[number]["id"];

export interface ListFilter {
  tab: string;
  /** Matches the title, the details, and the requester's name. */
  query: string;
  /** A category id, or "" for every category. */
  category: string;
}

/** True when `row` passes every part of the filter except the tab. */
function matches(row: RequestRow, filter: Omit<ListFilter, "tab">): boolean {
  if (filter.category && row.category !== filter.category) return false;
  const q = filter.query.trim().toLowerCase();
  if (!q) return true;
  return [row.title, row.details ?? "", row.requesterName].some((text) => text.toLowerCase().includes(q));
}

/**
 * The count beside each tab, for the rows that pass the search and the
 * category. The counts and the list then always agree.
 */
export function tabCounts(rows: RequestRow[], filter: Omit<ListFilter, "tab">): Record<string, number> {
  const counts: Record<string, number> = { all: 0 };
  for (const s of STATUSES) counts[s.id] = 0;
  for (const row of rows) {
    if (!matches(row, filter)) continue;
    counts.all += 1;
    if (row.status in counts) counts[row.status] += 1;
  }
  return counts;
}

export function filterRequests(rows: RequestRow[], filter: ListFilter): RequestRow[] {
  return rows.filter(
    (row) => (filter.tab === "all" || row.status === filter.tab) && matches(row, filter),
  );
}

/** A new array in the order of `sort`. Ties go to the newest request. */
export function sortRequests(rows: RequestRow[], sort: SortId): RequestRow[] {
  const created = (row: RequestRow) => row.createdAt ?? "";
  const newest = (a: RequestRow, b: RequestRow) =>
    created(b).localeCompare(created(a)) || b.id.localeCompare(a.id);
  // A request with no amount sorts after every amount, in both directions.
  const amount = (row: RequestRow) =>
    typeof row.amountCents === "number" ? row.amountCents : null;
  const byAmount = (direction: 1 | -1) => (a: RequestRow, b: RequestRow) => {
    const x = amount(a);
    const y = amount(b);
    if (x === null && y === null) return newest(a, b);
    if (x === null) return 1;
    if (y === null) return -1;
    return (x - y) * direction || newest(a, b);
  };
  const order = {
    newest,
    oldest: (a: RequestRow, b: RequestRow) => -newest(a, b),
    "amount-desc": byAmount(-1),
    "amount-asc": byAmount(1),
  }[sort];
  return [...rows].sort(order);
}

export interface Page<T> {
  rows: T[];
  /** 1-based, clamped to the pages that exist. */
  page: number;
  pageCount: number;
  /** 1-based position of the first and last row shown; 0 when empty. */
  from: number;
  to: number;
  total: number;
}

export function paginate<T>(rows: T[], page: number, size: number): Page<T> {
  const pageCount = Math.max(1, Math.ceil(rows.length / size));
  const current = Math.min(Math.max(1, Math.trunc(page) || 1), pageCount);
  const start = (current - 1) * size;
  const shown = rows.slice(start, start + size);
  return {
    rows: shown,
    page: current,
    pageCount,
    from: shown.length ? start + 1 : 0,
    to: start + shown.length,
    total: rows.length,
  };
}

/** "$1,250.00" for 125000 cents; "" for no amount. */
export function formatAmount(cents: number | null | undefined): string {
  if (typeof cents !== "number" || !Number.isFinite(cents)) return "";
  return (cents / 100).toLocaleString("en-US", { style: "currency", currency: "USD" });
}

/**
 * Cents from what a person types: "1250", "$1,250.50", "1250.5". A comma
 * only separates groups of three digits. Null for text that is not an
 * amount: "12,50" (a decimal comma), "1,,2", a negative amount, or more than
 * two decimals.
 */
export function parseAmount(input: string): number | null {
  const trimmed = input.trim().replace(/^\$/, "");
  if (!/^(\d{1,3}(,\d{3})+|\d+)(\.\d{1,2})?$/.test(trimmed)) return null;
  const text = trimmed.replace(/,/g, "");
  const [whole, fraction = ""] = text.split(".");
  const cents = Number(whole) * 100 + Number(fraction.padEnd(2, "0"));
  return Number.isSafeInteger(cents) ? cents : null;
}

/** A request as the form submits it. */
export interface RequestDraft {
  title: string;
  details: string | null;
  amountCents: number | null;
  category: Category;
}

/** A saved request in the shape the form submits. */
export function draftOf(row: RequestRow): RequestDraft {
  return {
    title: row.title,
    details: row.details || null,
    amountCents: typeof row.amountCents === "number" ? row.amountCents : null,
    category: isCategory(row.category) ? row.category : "other",
  };
}

/**
 * The fields of `draft` whose values differ from `opened`. An edit sends only
 * these, so it does not write back a field that someone else changed while
 * the form was open.
 */
export function changedFields<T extends object>(opened: T, draft: T): Partial<T> {
  const changes: Partial<T> = {};
  for (const key of Object.keys(draft) as Array<keyof T>) {
    if (draft[key] !== opened[key]) changes[key] = draft[key];
  }
  return changes;
}

/**
 * The URL with the open request set to `requestId`, or removed when it is
 * null. Other query parameters stay.
 */
export function withRequestParam(pathname: string, search: string, requestId: string | null): string {
  const params = new URLSearchParams(search);
  if (requestId) params.set("request", requestId);
  else params.delete("request");
  const query = params.toString();
  return query ? `${pathname}?${query}` : pathname;
}

/** The open request: the one `?request=` names, when it exists. */
export function openRequest(rows: RequestRow[], param: string | null): RequestRow | null {
  if (!param) return null;
  return rows.find((row) => row.id === param) ?? null;
}

/** The limits the server functions apply. The forms apply the same ones. */
export const LIMITS = {
  title: 200,
  details: 4000,
  comment: 4000,
  note: 1000,
  workspaceName: 80,
  /** $10,000,000. */
  amountCents: 1_000_000_000,
} as const;

/**
 * The first problem with the given fields of a request, or null. The server
 * functions call it on what they receive; a field that is absent is not
 * checked, so an edit checks only what it changes.
 */
export function draftProblem(fields: Partial<RequestDraft>): string | null {
  if ("title" in fields) {
    const title = String(fields.title ?? "").trim();
    if (!title) return "Enter a title.";
    if (title.length > LIMITS.title) return `Keep the title to ${LIMITS.title} characters.`;
  }
  if ("details" in fields && fields.details && fields.details.length > LIMITS.details) {
    return `Keep the details to ${LIMITS.details} characters.`;
  }
  if ("amountCents" in fields && fields.amountCents !== null && fields.amountCents !== undefined) {
    const cents = fields.amountCents;
    if (!Number.isSafeInteger(cents) || cents < 0) return "Enter the amount in whole cents, 0 or more.";
    if (cents > LIMITS.amountCents) return "The amount is too large.";
  }
  if ("category" in fields && !isCategory(fields.category)) return "Choose a category.";
  return null;
}

/**
 * The `updatedAt` for an edit made at `now` to a request whose `updatedAt`
 * is `previous`. It is always later than `previous`, also when two edits
 * fall in the same millisecond or the clock went back, so each edit gives
 * the request a new value. decideRequest compares it to refuse a decision
 * on a request that changed. `nextActivityAt` uses it the same way for the
 * times in a request's history.
 */
export function nextUpdatedAt(previous: string | null | undefined, now: Date): string {
  const before = previous ? Date.parse(previous) : Number.NaN;
  const at = Number.isNaN(before) ? now.getTime() : Math.max(now.getTime(), before + 1);
  return new Date(at).toISOString();
}
