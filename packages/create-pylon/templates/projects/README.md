# __APP_NAME__

Client project delivery for a small team — projects, a task board, and time
logged against the work. One [Pylon](https://pylonsync.com) app: SSR frontend,
API, auth, and realtime sync from one process on one port.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321 and create an account with the email you gave
create-pylon (it is in `OWNERS` in `lib/team.ts`). Sign-up sends a code to the
email; in dev mode the server returns the code and the form fills it in.

The first sign-in seeds ten
projects across active, paused, and complete, with two active ones over budget,
so every state is visible on first load. Delete `functions/seedWorkspace.ts` and
`lib/seed.ts` once you have real work.

The tasks and timesheets are spread across you and four demo teammates. Each is a User
row with a `@demo.invalid` address and no password, so outside dev mode nobody
can sign in as one (see `lib/demo-team.ts`). Delete those users along with the
seed.

## Who can sign up

Workbench is invite-only. An account is created only for:

- an email in `OWNERS` in `lib/team.ts`,
- an address at a domain in `TEAM_DOMAINS`, or
- an email that a member invited from the Team page.

`auth({ signup })` in `app.ts` enforces this on every sign-up route and turns
guest sessions off, so every signed-in user is a member. An owner can remove a
member from the Team page, which deletes the account and signs the person out
on every device. The time they logged stays in the ledger.

## What's interesting here

**Time is a ledger, not a total.** A task\'s logged hours are the sum of its
`TimeEntry` rows. Two people logging against the same task at once is normal,
and a mutable total loses one of them. It also means every hour on an invoice
traces to who logged it and when — which is the question a client asks.

Entries are **append-only at the policy level**:

```ts
allowInsert: "false",
allowUpdate: "false",
allowDelete: "false",
```

The only way to add an entry is the `logTime` server function, which takes the
project from the task.

Editing an entry would quietly change what someone was billed. A correction is a
negative entry (type `-30m` in the task panel), which stays visible in the
history.

**Progress and budget are measured separately.** Progress counts tasks done;
budget tracks time spent. A project can be 90% through its budget and 20% done,
and a status report that conflates the two lies.

**The board is live.** Drag a task and it moves on every teammate\'s board
through the same write → sync → re-render path your own move takes, so a standup
doesn\'t start with reconciling two views of the work. A task is added by
`createTask` and moved by `moveTask`. Both put it after the last task in the
column, under the project's lock, so two people at once do not get the same
position. The client cannot write `status`, `position` or `projectId`.

**Each entry stores who logged it.** `logTime` stores the person's name on the
entry, so a timesheet still names them after they leave the team.

**A due date is a day.** `dueDate` is a `"YYYY-MM-DD"` string with no time and
no time zone, and every teammate sees the same day.

**Time input is lenient on purpose.** "90", "1.5h", "1h30", "45m" all work.
Rejecting "1h30" because it isn\'t "90" is the kind of friction that stops time
being logged at all, which costs far more than a forgiving parser. Values over a
day are refused — a typo on a timesheet becomes a typo on an invoice.

## Brand and layout

The product ships as **Workbench**. The name lives in `lib/brand.ts`, and the
sidebar, sign-in screen, page titles, and phone drawer all read it. The mark is
`components/brand-mark.tsx`; `app/icon.svg`, `app/apple-icon.png`, and
`public/favicon.ico` draw the same shape for browsers and home screens. The
accent colour is `--brand` at the top of `app/globals.css`, and the typeface
(Manrope) is set in `fonts` in `app.ts`.

The frame is `components/app-shell.tsx`: the kit's `Sidebar` in a
`SidebarProvider`, and the `Toaster`. From 768px up the sidebar is a fixed
rail; below that it opens in a sheet from the button in each page header,
tables drop their lower-priority columns (`hideBelow` in
`components/data-table.tsx`), and boards scroll one column at a time. The nav
links are in `components/nav.tsx`. Every nav count comes from `navCounts` in
`app/workspace.tsx`, and page headers and tabs read the same numbers.

The screens use the shadcn components in `components/ui` (on ui-sdk):

- New and edited projects open in a dialog (`components/project-dialog.tsx`),
  with a date picker for the due date. An edit saves only the fields you
  changed, so it does not undo a teammate's change to another field.
- A new task opens in a dialog (`components/task-dialog.tsx`).
- A task opens in a side sheet (`components/task-sheet.tsx`) with its status,
  assignee, the time logged, and a form to log more. The open task is in the
  URL (`?task=<id>`), so a link opens it and Back closes it.
- Each project row has a menu: edit, and set the status. Each client row has
  a menu: new project, edit client.
- Tabs filter the project list by status, with counts.

`/internal/design` shows the design tokens and `/internal/components` shows
every kit component.

## Layout

```
app.ts                    entities + policies (note the append-only ledger)
app/
  page.tsx                "/" — the project list
  projects-view.tsx       list container
  workspace.tsx           app shell — the ONLY place that touches `db`
  projects/[id]/          task board, budget, time logging
  clients/                client list + billable rollups
  team/                   members and invites
components/               presentational — props in, callbacks out
  ui/                     the shadcn kit on @ui-sdk/react (do not edit)
lib/work.ts               statuses, time, budget, progress — pure
lib/format.ts             time, dates + initials — pure
lib/team.ts               owners and team domains
functions/                server functions
tests/                    pure logic + component tests
```

Minutes are integers. Hours as floats produce 7.999999 on a timesheet, and
nobody wants to explain that.

## Access

Every entity is readable by any **signed-in** user, and by nobody else.
Members create and edit clients, projects and tasks, but nobody deletes them:
logged time points at them. New tasks go through `createTask`, and a task
changes column only through `moveTask`. Sign-up is invite-only, so a signed-in user is a member. Nobody edits or
deletes a time entry, and a new one goes through `logTime`. Users and invites
change only through the team functions (`inviteTeammate`, `withdrawInvite`,
`removeTeammate`).

There is no client portal. Adding one means a separate, narrower policy scoped
to that client\'s own projects, not loosening these.

## Grow it

- **Add a column:** `TASK_STATUSES` in `lib/work.ts`. The board, the validator,
  and the skeleton all read from it.
- **Invoice from time:** the billable rollup is already there
  (`billableCents`) — pair it with the `invoices` template.
- **Per-person timesheets:** group `TimeEntry` by `userId`; the rows already
  carry it.

## Deploy

```bash
pylon lint --strict
pylon test
pylon deploy
```

Docs: https://docs.pylonsync.com
