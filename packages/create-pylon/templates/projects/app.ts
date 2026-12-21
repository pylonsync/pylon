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
// Workbench (the projects template) — client project delivery for a small team: projects, a task board,
// and time logged against the work.
//
// TIME IS A LEDGER. A task\'s logged hours are the sum of its TimeEntry rows,
// never a running total on the task. Two people logging against the same task at
// once is normal, and a mutable total loses one of them. It also means every
// hour on an invoice traces to who logged it and when — the question a client
// asks.
//
//   • Client    — who the work is for.
//   • Project   — budget, rate, due date, status.
//   • Task      — the board. Status, assignee, estimate.
//   • TimeEntry — minutes against a task. Append-only.
//   • User      — a team member (email/password).
//   • Invite    — an email a member invited. It may then create an account.
//
// Minutes are integers. Hours as floats produce 7.999999 on a timesheet.
//
// The realtime hook: drag a task and it moves on every teammate\'s board
// instantly, so a standup doesn\'t start with reconciling two views of the work.
//
// TRUST MODEL: an internal tool for ONE team. Sign-up is invite-only (see
// `signup` below and lib/team.ts), and guest sessions are off, so every
// signed-in user is a member. Every entity is readable and writable by a member
// and by nobody else. There is no client portal; adding one means a separate,
// narrower policy for that client's own projects.
// ---------------------------------------------------------------------------

// Signed-in members. With sign-up limited, the runtime refuses guest sessions,
// so a session with a userId belongs to someone who was invited.
const TEAM = "auth.userId != null";

const Client = entity(
  "Client",
  {
    name: field.string(),
    email: field.string().optional(),
    createdAt: field.datetime().defaultNow(),
  },
  { indexes: [{ name: "by_name", fields: ["name"], unique: false }] },
);

const Project = entity(
  "Project",
  {
    name: field.string(),
    clientId: field.id("Client").optional(),
    // "active" | "paused" | "complete" — see PROJECT_STATUSES.
    status: field.string().default("active"),
    // Agreed budget in whole MINUTES; 0 means no budget to track against.
    budgetMinutes: field.number().default(0),
    hourlyRateCents: field.number().default(0),
    // A calendar day, "YYYY-MM-DD". A due date has no time and no time zone.
    dueDate: field.string().optional(),
    createdAt: field.datetime().defaultNow(),
  },
  {
    indexes: [
      { name: "by_status", fields: ["status"], unique: false },
      { name: "by_client", fields: ["clientId"], unique: false },
    ],
  },
);

// Tasks are added by `createTask` and moved by `moveTask`, which set the
// column position under the project's lock. The client cannot write
// `projectId`, `status` or `position` directly.
const Task = entity(
  "Task",
  {
    // Fixed: logged time copies it, so a task cannot change project.
    projectId: field.id("Project").readonly(),
    title: field.string(),
    // "todo" | "doing" | "review" | "done" — see TASK_STATUSES.
    status: field.string().default("todo").readonly(),
    assigneeId: field.id("User").optional(),
    estimateMinutes: field.number().default(0),
    // Order within a column. The end of the column is the highest position.
    position: field.number().default(0).readonly(),
    createdAt: field.datetime().defaultNow(),
    updatedAt: field.datetime().defaultNow(),
  },
  {
    indexes: [
      { name: "by_project", fields: ["projectId"], unique: false },
      { name: "by_status", fields: ["status"], unique: false },
    ],
  },
);

// APPEND-ONLY, like a stock ledger. `projectId` is denormalised so project
// totals don\'t need a join through Task on every read — the task can\'t change
// project, so it can\'t go stale.
const TimeEntry = entity(
  "TimeEntry",
  {
    taskId: field.id("Task"),
    projectId: field.id("Project"),
    minutes: field.number(),
    note: field.string().optional(),
    userId: field.id("User").readonly().optional(),
    // The name of the person who logged the entry, set by logTime. It names
    // the entry on a timesheet after the person is removed from the team.
    authorName: field.string().readonly().optional(),
    spentOn: field.datetime().defaultNow(),
  },
  {
    indexes: [
      { name: "by_task", fields: ["taskId"], unique: false },
      { name: "by_project", fields: ["projectId"], unique: false },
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

// Clients, projects and tasks are never deleted: logged time points at them,
// and a delete would leave billed hours that no project explains. A finished
// project is set to Complete instead.
const teamPolicy = (name: string, entityName: string) =>
  policy({
    name,
    entity: entityName,
    allowRead: TEAM,
    allowInsert: TEAM,
    allowUpdate: TEAM,
    allowDelete: "false",
  });

// Tasks: as teamPolicy, but inserts go through `createTask`.
const taskPolicy = policy({
  name: "task_team",
  entity: "Task",
  allowRead: TEAM,
  allowInsert: "false",
  allowUpdate: TEAM,
  allowDelete: "false",
});

// Logged time is append-only: editing an entry would quietly change what a
// client was billed, and deleting one would make a total unexplainable. A
// correction is a negative entry, which stays visible in the history.
//
// Clients cannot insert an entry either: `logTime` takes the project from the
// task and limits an entry to one day. A direct insert could name any project.
const timePolicy = policy({
  name: "time_append_only",
  entity: "TimeEntry",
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
  entities: [Client, Project, Task, TimeEntry, User, Invite],
  queries: fns.queries,
  actions: fns.actions,
  policies: [
    teamPolicy("client_team", "Client"),
    teamPolicy("project_team", "Project"),
    taskPolicy,
    timePolicy,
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
      family: "Manrope",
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
