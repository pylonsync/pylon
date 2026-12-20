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
// __APP_NAME__ (the internal-tool template): a back-office app for one team.
// It starts with an approval queue for requests. Rename Request and Activity
// to fit your own work; the access rules below do not change.
//
//   • User     — an account. Auth writes it.
//   • Member   — a person on the team, with a role. A row with no `userId`
//                is an open invite.
//   • Invite   — lets an email create an account. Sign-up deletes it.
//   • Settings — one row: the workspace name.
//   • Request  — something a member asks for. An admin approves or rejects it.
//   • Activity — what happened to a request: created, comments, the decision.
//
// WHO GETS IN. Two gates, both on the server:
//
// 1. Sign-up. `auth({ signup })` below creates an account only for an email
//    in OWNERS, at a domain in TEAM_DOMAINS, or with an Invite row, and only
//    after the person proves the email with a code.
// 2. Membership. Every policy requires a Member row for the signed-in user.
//    `joinTeam` creates that row on the first sign-in, from the same rules.
//    An account without one (made before a domain left TEAM_DOMAINS, say)
//    reads nothing and writes nothing.
//
// Admins invite, remove, and change roles (functions/inviteTeammate.ts,
// removeTeammate.ts, setRole.ts). The server refuses to remove or demote the
// last admin.
// ---------------------------------------------------------------------------

/** The signed-in user is on the team. */
const MEMBER = "exists(Member where userId == auth.userId)";
/** The signed-in user is an admin of the team. */
const ADMIN = 'exists(Member where userId == auth.userId and role == "admin")';
/**
 * A member reads the accounts of people on the team only. An account whose
 * invite was withdrawn stays hidden.
 */
const TEAMMATE_ACCOUNT = `${MEMBER} && exists(Member where userId == data.id)`;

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

// Sign-up reads this table, and deletes the rows for an email when that
// email creates an account. `inviteTeammate` writes it, in lowercase.
const Invite = entity(
  "Invite",
  {
    email: field.string().max(320),
    invitedBy: field.id("User").owner(),
    createdAt: field.datetime().defaultNow(),
  },
  {
    indexes: [{ name: "by_email", fields: ["email"], unique: true }],
    // The Team page lists open invites from Member rows, so clients do not
    // need this table.
    sync: false,
  },
);

// One row per person on the team, keyed by the lowercase email. `userId`
// is empty until the person signs in, so an open invite is a row with no
// `userId`. Only the team functions write it.
const Member = entity(
  "Member",
  {
    email: field.string().max(320),
    userId: field.id("User").optional(),
    // "admin" | "member" — see ROLES in lib/team.ts.
    role: field.string().default("member"),
    invitedBy: field.id("User").optional(),
    invitedAt: field.datetime().defaultNow(),
    joinedAt: field.datetime().optional(),
  },
  {
    indexes: [
      { name: "by_email", fields: ["email"], unique: true },
      { name: "by_user", fields: ["userId"], unique: false },
      { name: "by_role", fields: ["role"], unique: false },
    ],
  },
);

// The workspace name, in one row that `updateSettings` writes.
const Settings = entity("Settings", {
  workspaceName: field.string().max(80),
  updatedById: field.id("User").optional(),
  updatedAt: field.datetime().defaultNow(),
});

const Request = entity(
  "Request",
  {
    title: field.string().max(200),
    details: field.string().max(4000).optional(),
    // Whole cents. Optional: not every request costs money.
    amountCents: field.number().optional(),
    // "software" | "hardware" | "travel" | "other" — see CATEGORIES.
    category: field.string().default("other"),
    // "pending" | "approved" | "rejected". Only `decideRequest` changes it.
    status: field.string().default("pending").readonly(),
    requesterId: field.id("User").readonly(),
    // Names are stored, so they stay readable after a person leaves.
    requesterName: field.string().readonly(),
    decidedById: field.id("User").readonly().optional(),
    decidedByName: field.string().readonly().optional(),
    decidedAt: field.datetime().readonly().optional(),
    decisionNote: field.string().readonly().optional(),
    createdAt: field.datetime().defaultNow(),
    updatedAt: field.datetime().defaultNow(),
  },
  {
    indexes: [
      { name: "by_status", fields: ["status"], unique: false },
      { name: "by_requester", fields: ["requesterId"], unique: false },
    ],
  },
);

// The history of a request. Append-only: only the functions write it.
const Activity = entity(
  "Activity",
  {
    requestId: field.id("Request"),
    actorId: field.id("User").optional(),
    actorName: field.string(),
    // "created" | "edited" | "commented" | "approved" | "rejected"
    kind: field.string(),
    text: field.string().max(4000).optional(),
    createdAt: field.datetime().defaultNow(),
  },
  { indexes: [{ name: "by_request", fields: ["requestId"], unique: false }] },
);

/** Members read (or `read`, when given). Nobody writes from the client. */
const membersRead = (name: string, entityName: string, read: string = MEMBER) =>
  policy({
    name,
    entity: entityName,
    allowRead: read,
    allowInsert: "false",
    allowUpdate: "false",
    allowDelete: "false",
  });

// Every write goes through a function in functions/. The function checks the
// caller's membership or role and validates the input, then writes with
// `ctx.db.unsafe`. The policies let members read and refuse direct writes.
const policies = [
  membersRead("user_team_read", "User", TEAMMATE_ACCOUNT),
  membersRead("member_team_read", "Member"),
  membersRead("settings_team_read", "Settings"),
  membersRead("request_team_read", "Request"),
  membersRead("activity_team_read", "Activity"),
  // Open sign-up tickets. Only admins see them.
  policy({
    name: "invite_admin_read",
    entity: "Invite",
    allowRead: ADMIN,
    allowInsert: "false",
    allowUpdate: "false",
    allowDelete: "false",
  }),
];

// The first admin comes from OWNERS. A TEAM_DOMAINS sign-up joins as a
// member, so without an owner nobody could approve a request or invite.
if (OWNERS.length === 0) {
  throw new Error(
    "The team has no admin: add your email to OWNERS in lib/team.ts, then invite your team from the Team page.",
  );
}

// Every non-internal function in functions/ becomes a manifest entry —
// this is what makes them show up in /api/manifest, the OpenAPI spec,
// and `pylon codegen`.
const fns = await discoverFunctions();

const manifest = buildManifest({
  name: "__APP_NAME__",
  version: "0.1.0",
  entities: [User, Invite, Member, Settings, Request, Activity],
  queries: fns.queries,
  actions: fns.actions,
  policies,
  // Invite-only: an account is created only for OWNERS, TEAM_DOMAINS, or an
  // email with an Invite row, and only once the person proves the email.
  auth: auth({
    signup: { allow: [...OWNERS, ...TEAM_DOMAINS], invites: "Invite" },
  }),
  // Self-hosted Instrument Sans: the build fetches the woff2, serves it
  // same-origin, preloads it, and synthesizes a size-adjusted fallback so
  // there's no layout shift.
  fonts: [
    font({
      family: "Instrument Sans",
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
