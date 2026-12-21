// Shared directory types. The Submission row is what the owner dashboard sees
// (with PII); the client imports only the type, never server code.

// A public listing as it syncs to the browse grid (no PII).
export interface ListingRow {
  id: string;
  name: string;
  tagline: string;
  url: string;
  category: string;
  tags?: string | null;
  description?: string | null;
  votes: number;
  featured: boolean;
  createdAt: string;
}

export interface SubmissionRow {
  id: string;
  submitterName: string;
  submitterEmail: string;
  name: string;
  tagline: string;
  url: string;
  category: string;
  tags?: string | null;
  description?: string | null;
  status: string; // "new" | "approved" | "rejected"
  createdAt: string;
}

// submissionsForOwner returns a discriminated result rather than throwing on a
// non-owner (a query has no `ctx.error`; a bare throw becomes a stripped
// HANDLER_ERROR). A non-owner gets `{ authorized: false }` and NO data.
export type OwnerSubmissionsResult =
  | { authorized: true; submissions: SubmissionRow[] }
  | { authorized: false };

// Split a comma-separated tag string into trimmed chips.
export function parseTags(tags?: string | null): string[] {
  return (tags ?? "")
    .split(",")
    .map((t) => t.trim())
    .filter(Boolean);
}

// A tool's mark in the list: its initials on a neutral square. Swap in real
// logos by adding a `logoUrl` field if your directory has them.
export function monogram(name: string): { letters: string } {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters =
    words.length >= 2
      ? (words[0][0] + words[1][0]).toUpperCase()
      : (words[0] ?? "?").slice(0, 2).replace(/^./, (c) => c.toUpperCase());
  return { letters };
}

// How long ago an ISO time was, in short form: "5m ago", "3h ago", "2d ago".
export function ago(iso: string, now = Date.now()): string {
  const mins = Math.max(0, Math.round((now - Date.parse(iso)) / 60_000));
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.round(mins / 60);
  if (hours < 48) return `${hours}h ago`;
  return `${Math.round(hours / 24)}d ago`;
}

export type SubmissionStatus = "new" | "approved" | "rejected";

export const STATUS_LABEL: Record<SubmissionStatus, string> = {
  new: "Pending",
  approved: "Approved",
  rejected: "Rejected",
};
