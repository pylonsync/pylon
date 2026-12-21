// Demo data for a brand-new workspace.
//
// The first admin to sign in seeds a working queue: 25 requests across every
// status and category, filed by four demo teammates and by you, with the
// comments and decisions that go with them. The app opens with something to
// look at, then never touches the data again.
//
// Pure data and pure shaping, so the seeding function stays a thin wrapper and
// this file can be edited (or emptied) without reading any server code.

import type { Category, RequestStatus } from "./requests";

export interface SeedTeammate {
  name: string;
  email: string;
}

/** The demo team. Each is a User row with no password (lib/demo-team.ts). */
export const SEED_TEAM: SeedTeammate[] = [
  { name: "Maya Castillo", email: "maya.castillo@demo.invalid" },
  { name: "Jordan Ellis", email: "jordan.ellis@demo.invalid" },
  { name: "Aisha Karim", email: "aisha.karim@demo.invalid" },
  { name: "Noah Brandt", email: "noah.brandt@demo.invalid" },
];

interface SeedRequest {
  title: string;
  details?: string;
  /** Dollars. Omit for a request with no cost. */
  amount?: number;
  category: Category;
  status: RequestStatus;
  /** Days ago it was filed. */
  age: number;
  /** A comment from another teammate, if any. */
  comment?: string;
  /** Why it was rejected, or a note on the approval. */
  note?: string;
}

const REQUESTS: SeedRequest[] = [
  { title: "Figma seats for the two new designers", amount: 1080, category: "software", status: "pending", age: 1, details: "Two Professional seats, billed yearly. The designers start on Monday." },
  { title: "External monitor for the support desk", amount: 329, category: "hardware", status: "pending", age: 1, comment: "The current one flickers at 60 Hz. I checked the cable." },
  { title: "Flights to the Austin customer workshop", amount: 642.4, category: "travel", status: "pending", age: 2, details: "Round trip, economy, 3 to 5 March. Hotel goes on a separate request." },
  { title: "Hotel for the Austin workshop", amount: 516, category: "travel", status: "pending", age: 2 },
  { title: "Replace the office label printer", amount: 189.99, category: "hardware", status: "pending", age: 3, comment: "We print about 40 shipping labels a day. The old one jams twice a week." },
  { title: "Datadog log retention: 15 to 30 days", amount: 2400, category: "software", status: "pending", age: 4, details: "Two incidents last quarter needed logs older than 15 days." },
  { title: "Access to the finance shared drive", category: "other", status: "pending", age: 4, details: "Read access only, for the quarterly close." },
  { title: "Ergonomic chair", amount: 745, category: "hardware", status: "pending", age: 6 },
  { title: "Conference ticket: Config", amount: 1199, category: "travel", status: "pending", age: 7, comment: "The early-bird price ends on Friday." },
  { title: "1Password Business for the contractors", amount: 288, category: "software", status: "approved", age: 3, note: "Approved. Add them to the Contractors vault only." },
  { title: "USB-C docks for the sales team", amount: 1260, category: "hardware", status: "approved", age: 5, details: "Six docks at $210 each." },
  { title: "Train tickets to the Denver office", amount: 184.5, category: "travel", status: "approved", age: 8 },
  { title: "Linear: move to the Business plan", amount: 3360, category: "software", status: "approved", age: 9, note: "Approved for one year. We review it at renewal." },
  { title: "Team lunch for the launch", amount: 410, category: "other", status: "approved", age: 10, comment: "Twelve people. I booked the place on 4th Street." },
  { title: "Replacement laptop battery", amount: 129, category: "hardware", status: "approved", age: 12 },
  { title: "Stock photo licence", amount: 99, category: "software", status: "approved", age: 14 },
  { title: "Parking for the client visit", amount: 36, category: "travel", status: "approved", age: 16 },
  { title: "Standing desk frame", amount: 560, category: "hardware", status: "approved", age: 21 },
  { title: "Notion AI add-on for everyone", amount: 1920, category: "software", status: "rejected", age: 6, note: "Not this quarter. Try the trial with three people first and report back." },
  { title: "Business class to the Berlin offsite", amount: 4280, category: "travel", status: "rejected", age: 11, note: "The travel policy covers economy for flights under 10 hours." },
  { title: "Second monitor for home", amount: 279, category: "hardware", status: "rejected", age: 13, note: "The home-office budget covers one monitor. Use the budget form instead." },
  { title: "Paid Slack workspace for the community", amount: 1500, category: "software", status: "rejected", age: 18, note: "Use the free Discord server we already run." },
  { title: "Admin access to the production database", category: "other", status: "rejected", age: 20, note: "Use the read replica. Production access needs an on-call rotation first." },
  { title: "Courier for the signed contracts", amount: 64, category: "other", status: "pending", age: 0 },
  { title: "Noise-cancelling headphones", amount: 349, category: "hardware", status: "pending", age: 0, details: "For the open-plan area by the kitchen." },
];

export interface ShapedRequest {
  row: {
    title: string;
    details: string | null;
    amountCents: number | null;
    category: Category;
    status: RequestStatus;
    createdAt: string;
    updatedAt: string;
    decidedAt: string | null;
    decisionNote: string | null;
  };
  /** Who filed it, as a position in `[you, ...SEED_TEAM]`. */
  requester: number;
  /** Who commented, as a position in `[you, ...SEED_TEAM]`. */
  commenter: number;
  comment: string | null;
  commentedAt: string;
}

/**
 * The seed rows with absolute times. `now` is a parameter so the tests can
 * pin it. Requesters rotate through the team; the person who signed in files
 * every fifth request, so their own requests show up too.
 */
export function shapeSeed(now: number = Date.now()): ShapedRequest[] {
  const at = (daysAgo: number, hours = 0) =>
    new Date(now - daysAgo * 86_400_000 + hours * 3_600_000).toISOString();
  const team = SEED_TEAM.length + 1;
  return REQUESTS.map((r, index) => {
    const createdAt = at(r.age);
    const decidedAt = r.status === "pending" ? null : at(r.age, 5);
    const requester = index % team;
    return {
      row: {
        title: r.title,
        details: r.details ?? null,
        amountCents: r.amount === undefined ? null : Math.round(r.amount * 100),
        category: r.category,
        status: r.status,
        createdAt,
        updatedAt: decidedAt ?? createdAt,
        decidedAt,
        decisionNote: r.note ?? null,
      },
      requester,
      commenter: (requester + 2) % team,
      comment: r.comment ?? null,
      commentedAt: at(r.age, 2),
    };
  });
}
