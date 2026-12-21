import {
  entity,
  field,
  policy,
  auth,
  buildManifest,
  discoverAppRoutes,
  discoverFunctions,
  font,
} from "@pylonsync/sdk";
import { OWNERS, TEAM_DOMAINS } from "./lib/team";

// ---------------------------------------------------------------------------
// Stockroom (the inventory template) — stock control for a small business: products, an append-only
// ledger of movements, and the levels derived from it.
//
// THE CENTRAL DECISION: there is no `quantity` column. On-hand is the SUM of a
// product's movements. A mutable counter is the classic inventory bug — two
// people receive the same delivery, both read 10, both write 15, and five units
// vanish with nothing to audit. Appending "+5" twice gives 20 and shows exactly
// who did it. It also makes every count explainable from the same rows that
// produced it.
//
//   • Product  — sku, name, cost, price, reorder point.
//   • Movement — a signed delta with a reason. Append-only; never edited.
//   • User     — a team member (email/password).
//   • Invite   — an email a member invited. It may then create an account.
//
// Money is INTEGER CENTS; quantities are whole units. You cannot hold half a
// physical thing, and allowing it hides unit-of-measure mistakes.
//
// The realtime hook: a movement recorded at the back door updates the level on
// the shop floor's screen immediately — nobody sells what was just damaged.
//
// TRUST MODEL: an internal tool for ONE business. Sign-up is invite-only (see
// `signup` below and lib/team.ts), and guest sessions are off, so every
// signed-in user is a member. Every entity is readable and writable by a
// member and by nobody else.
// ---------------------------------------------------------------------------

// Signed-in members. With sign-up limited, the runtime refuses guest sessions,
// so a session with a userId belongs to someone who was invited.
const TEAM = "auth.userId != null";

const Product = entity(
  "Product",
  {
    // Unique: two rows sharing a SKU means two different answers to "how many
    // do we have", which is the question this app exists to answer.
    sku: field.string().unique(),
    name: field.string(),
    category: field.string().optional(),
    // What it costs YOU — valuation is at cost, not at retail.
    unitCostCents: field.number().default(0),
    unitPriceCents: field.number().default(0),
    // Order more at or below this. 0 / unset means never flag it.
    reorderPoint: field.number().default(0),
    // Discontinued lines stay for their movement history rather than being
    // deleted — removing the product would orphan the ledger that explains
    // last quarter's numbers. Readonly: only `setProductArchived` changes it,
    // under the lock that `recordMovement` also takes.
    archived: field.boolean().default(false).readonly(),
    createdAt: field.datetime().defaultNow(),
  },
  {
    indexes: [
      { name: "by_sku", fields: ["sku"], unique: true },
      { name: "by_category", fields: ["category"], unique: false },
    ],
  },
);

// APPEND-ONLY. Nothing in the app updates or deletes a movement: a correction
// is another movement in the opposite direction, which is what makes the
// history trustworthy. The policy enforces that, not just convention.
const Movement = entity(
  "Movement",
  {
    productId: field.id("Product"),
    // Signed whole units: positive receives, negative issues. Never zero.
    delta: field.number(),
    // "received" | "sold" | "returned" | "damaged" | "count" — see REASONS.
    reason: field.string(),
    note: field.string().optional(),
    actorId: field.id("User").readonly().optional(),
    // The recorder's name when the movement was recorded, set by
    // recordMovement. It names the movement after the person is removed.
    actorName: field.string().readonly().optional(),
    createdAt: field.datetime().defaultNow(),
  },
  {
    indexes: [
      { name: "by_product", fields: ["productId"], unique: false },
      { name: "by_created", fields: ["createdAt"], unique: false },
    ],
  },
);

const User = entity(
  "User",
  {
    email: field.string(),
    displayName: field.string().optional(),
    passwordHash: field.string().serverOnly().optional(),
    avatarColor: field.string().optional(),
    emailVerified: field.datetime().optional(),
    createdAt: field.datetime().defaultNow(),
  },
  { indexes: [{ name: "by_email", fields: ["email"], unique: true }] },
);

// The Team page writes invites through `inviteTeammate`, which lowercases the
// email and skips people who already have an account. Sign-up compares the
// lowercase email with this table.
const Invite = entity(
  "Invite",
  {
    email: field.string().max(320),
    invitedBy: field.id("User").owner(),
    createdAt: field.datetime().defaultNow(),
  },
  { indexes: [{ name: "by_email", fields: ["email"], unique: true }] },
);

// A product is never deleted: its movements explain past stock levels.
// Archive it instead.
const productPolicy = policy({
  name: "product_team",
  entity: "Product",
  allowRead: TEAM,
  allowInsert: TEAM,
  allowUpdate: TEAM,
  allowDelete: "false",
});

// The ledger is append-only. Editing a movement would silently rewrite history
// and change a past valuation; deleting one would make the current level
// unexplainable. Corrections are new rows.
//
// Clients cannot insert a movement either: `recordMovement` checks the reason
// against the direction and refuses negative stock, under a per-product lock.
// A direct insert would skip both checks.
const movementPolicy = policy({
  name: "movement_append_only",
  entity: "Movement",
  allowRead: TEAM,
  allowInsert: "false",
  allowUpdate: "false",
  allowDelete: "false",
});

const userPolicy = policy({
  name: "user_team_read",
  entity: "User",
  allowRead: TEAM,
  allowInsert: "false",
  allowUpdate: "false",
  allowDelete: "false",
});

// Members see pending invites. Invites are created and withdrawn through
// `inviteTeammate` and `withdrawInvite`, so the client cannot write a
// mixed-case email that sign-up would never match.
const invitePolicy = policy({
  name: "invite_team",
  entity: "Invite",
  allowRead: TEAM,
  allowInsert: "false",
  allowUpdate: "false",
  allowDelete: "false",
});

if (OWNERS.length === 0 && TEAM_DOMAINS.length === 0) {
  throw new Error(
    "Nobody can sign up: add your email to OWNERS in lib/team.ts, then invite your team from the Team page.",
  );
}

// Every non-internal function in functions/ becomes a manifest entry —
// this is what makes them show up in /api/manifest, the OpenAPI spec,
// and `pylon codegen`.
const fns = await discoverFunctions();

const manifest = buildManifest({
  name: "__APP_NAME__",
  version: "0.1.0",
  entities: [Product, Movement, User, Invite],
  queries: fns.queries,
  actions: fns.actions,
  policies: [productPolicy, movementPolicy, userPolicy, invitePolicy],
  // Invite-only: an account is created only for OWNERS, TEAM_DOMAINS, or an
  // email with an Invite row, and only once the person proves the email.
  auth: auth({
    signup: { allow: [...OWNERS, ...TEAM_DOMAINS], invites: "Invite" },
  }),
  fonts: [
    font({
      family: "IBM Plex Sans",
      variable: "--font-sans",
      weights: ["400", "500", "600", "700"],
      subsets: ["latin"],
      display: "swap",
      preload: true,
    }),
    // SKUs and quantities in the ledger read best in a fixed-width face.
    font({
      family: "IBM Plex Mono",
      variable: "--font-mono",
      weights: ["400", "500"],
      subsets: ["latin"],
      display: "swap",
    }),
  ],
  routes: await discoverAppRoutes(),
});

// Not a debug leftover: the CLI runs `bun run app.ts` and parses stdout as
// your manifest (see crates/cli/src/bun.rs). Deleting this line breaks every
// pylon command that reads your schema.
console.log(JSON.stringify(manifest, null, 2));

export default manifest;
