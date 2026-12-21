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
// Billfold (the invoices template) — billing for a small business: clients, invoices with line items,
// and payments against them.
//
// The realtime hook: recording a payment updates the balance and flips the
// status everywhere at once, so two people chasing the same overdue invoice
// stop the moment one of them marks it paid.
//
//   • Client   — who gets billed. Holds email + address, so never public.
//   • Invoice  — number, dates, tax rate, status. Totals are DERIVED.
//   • LineItem — description, quantity, unit price. Belongs to one invoice.
//   • Payment  — an amount received against an invoice.
//   • User     — a team member (email/password).
//   • Invite   — an email a member invited. It may then create an account.
//
// MONEY IS INTEGER CENTS. Floating-point dollars is how an invoice ends up a
// penny off after tax, and a penny on a bill is a support ticket. Quantities
// are thousandths for the same reason. See lib/billing.ts.
//
// Totals and "overdue" are NOT stored. An invoice becomes overdue by the clock
// passing; deriving it means no nightly job has to flip a column, and the
// number on screen always matches the line items you can see.
//
// TRUST MODEL: an internal tool for ONE business. Sign-up is invite-only (see
// `signup` below and lib/team.ts), and guest sessions are off, so every
// signed-in user is a member. Every entity is readable by any signed-in user
// and by nobody else. Members write clients and most invoice fields directly;
// an invoice's status, its lines and its payments change only through server
// functions, and a draft is deleted only through one. There is no client
// portal.
// Adding one means a separate, narrower policy for that client's own
// invoices, NOT loosening these.
// ---------------------------------------------------------------------------

// Signed-in members. With sign-up limited, the runtime refuses guest sessions,
// so a session with a userId belongs to someone who was invited.
const TEAM = "auth.userId != null";

const Client = entity(
  "Client",
  {
    name: field.string(),
    email: field.string().optional(),
    address: field.string().optional(),
    // Appears on the invoice — VAT number, company registration, whatever the
    // jurisdiction wants.
    taxId: field.string().optional(),
    createdAt: field.datetime().defaultNow(),
  },
  { indexes: [{ name: "by_name", fields: ["name"], unique: false }] },
);

const Invoice = entity(
  "Invoice",
  {
    // Human-facing series, e.g. INV-2026-0007. Unique so two drafts can't claim
    // the same number — an accountant WILL ask about a duplicate.
    number: field.string().unique(),
    clientId: field.id("Client").optional(),
    // "draft" | "sent" | "paid" | "void" — "overdue" is derived, not stored.
    // Readonly: clients change it only through setInvoiceStatus and
    // recordPayment, which keep a sent invoice from becoming a draft again.
    status: field.string().default("draft").readonly(),
    // Basis points: 875 = 8.75%. Integer, like every other money field.
    taxRateBps: field.number().default(0),
    issueDate: field.datetime().optional(),
    dueDate: field.datetime().optional(),
    notes: field.string().optional(),
    ownerId: field.id("User").readonly().optional(),
    createdAt: field.datetime().defaultNow(),
    updatedAt: field.datetime().defaultNow(),
  },
  {
    indexes: [
      { name: "by_status", fields: ["status"], unique: false },
      { name: "by_client", fields: ["clientId"], unique: false },
    ],
  },
);

const LineItem = entity(
  "LineItem",
  {
    invoiceId: field.id("Invoice"),
    description: field.string(),
    // Thousandths of a unit: 1.5 hours is 1500.
    quantityMilli: field.number().default(1000),
    unitPriceCents: field.number().default(0),
    position: field.number().default(0),
  },
  { indexes: [{ name: "by_invoice", fields: ["invoiceId"], unique: false }] },
);

const Payment = entity(
  "Payment",
  {
    invoiceId: field.id("Invoice"),
    amountCents: field.number(),
    // "bank" | "card" | "cash" | "other" — free text; every business differs.
    method: field.string().optional(),
    reference: field.string().optional(),
    paidAt: field.datetime().defaultNow(),
    recordedBy: field.id("User").readonly().optional(),
  },
  { indexes: [{ name: "by_invoice", fields: ["invoiceId"], unique: false }] },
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

const teamPolicy = (name: string, entityName: string) =>
  policy({
    name,
    entity: entityName,
    allowRead: TEAM,
    allowInsert: TEAM,
    allowUpdate: TEAM,
    allowDelete: TEAM,
  });

// Members edit an invoice's client, dates, tax rate and notes directly. They
// create an invoice only through `createInvoice`, which starts it as a draft
// with the next number, and delete a draft only through `deleteDraft`, which
// deletes its lines with it.
const invoicePolicy = policy({
  name: "invoice_team",
  entity: "Invoice",
  allowRead: TEAM,
  allowInsert: "false",
  allowUpdate: TEAM,
  allowDelete: "false",
});

// Members read lines and payments. They change them only through
// `saveLineItem`, `removeLineItem` and `recordPayment`, which keep a sent
// invoice's lines fixed and refuse a payment above the balance.
const serverWrittenPolicy = (name: string, entityName: string) =>
  policy({
    name,
    entity: entityName,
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
  entities: [Client, Invoice, LineItem, Payment, User, Invite],
  queries: fns.queries,
  actions: fns.actions,
  policies: [
    teamPolicy("client_team", "Client"),
    invoicePolicy,
    serverWrittenPolicy("line_item_team", "LineItem"),
    serverWrittenPolicy("payment_team", "Payment"),
    userPolicy,
    invitePolicy,
  ],
  // Invite-only: an account is created only for OWNERS, TEAM_DOMAINS, or an
  // email with an Invite row, and only once the person proves the email.
  auth: auth({
    signup: { allow: [...OWNERS, ...TEAM_DOMAINS], invites: "Invite" },
  }),
  fonts: [
    font({
      family: "Hanken Grotesk",
      variable: "--font-sans",
      weights: ["400", "500", "600", "700"],
      subsets: ["latin"],
      display: "swap",
      preload: true,
    }),
  ],
  routes: await discoverAppRoutes(),
});

// Not a debug leftover: the CLI runs `bun run app.ts` and parses stdout as
// your manifest (see crates/cli/src/bun.rs). Deleting this line breaks every
// pylon command that reads your schema.
console.log(JSON.stringify(manifest, null, 2));

export default manifest;
