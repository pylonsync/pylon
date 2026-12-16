# __APP_NAME__

A support inbox for a small team — tickets triaged by priority and SLA, with
shared threads and internal notes. One [Pylon](https://pylonsync.com) app: SSR
frontend, API, auth, and realtime sync from one process on one port.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321 and create your account with the email in
`OWNERS` in `lib/team.ts` (create-pylon wrote yours there). Sign-up sends a
code to that email; a dev server fills in the code for you. Then invite your
team from the Team page.

The first sign-in seeds a
realistic queue — including one urgent ticket already past its first-response
window, so the breach state is visible rather than theoretical. Delete
`functions/seedWorkspace.ts` and `lib/seed.ts` once real tickets arrive.

The tickets are spread across you and four demo teammates. Each is a User
row with a `@demo.invalid` address and no password, so outside dev mode nobody
can sign in as one (see `lib/demo-team.ts`). Delete those users along with the
seed.

## What's interesting here

**The queue answers "what next".** Rows are ordered by `queueOrder` in
`lib/tickets.ts` — breached first, then priority, then **oldest** first. Sorting
newest-first is how a ticket sits at the bottom of a busy queue for a week; this
ordering is pure and unit-tested.

**The SLA is computed, not stored.** Each priority carries a first-response
window; `slaState` compares it against `firstRespondedAt`. A ticket answered
late still counts as met — the question is "did we reply", and re-flagging
answered work only adds noise.

**It's live.** Assignment and replies reach every agent's screen through the
same write → sync → re-render path your own actions take, so two people don't
start the same reply.

**Internal notes are a first-class mode.** Sending one to the customer by
mistake is the expensive error here, so the composer has a Reply / Internal
note switch, a note has a dashed border in the composer and in the thread,
and — deliberately — an internal note does **not** stop the SLA clock. A team that could clear its SLA by talking to itself
would have an SLA worth nothing.

## Brand and layout

The product ships as **Frontdesk**. The name lives in `lib/brand.ts`, and the
sidebar, sign-in screen, page titles, and phone drawer all read it. The mark is
`components/brand-mark.tsx`; `app/icon.svg`, `app/apple-icon.png`, and
`public/favicon.ico` draw the same shape for browsers and home screens. The
accent colour is `--brand` at the top of `app/globals.css`, and the typeface
(Public Sans) is set in `fonts` in `app.ts`.

The frame is `components/app-shell.tsx`. From 768px up the sidebar is a fixed
rail; below that it opens as a drawer from the menu button in each page header,
and tables drop their lower-priority columns (`hideBelow` in
`components/data-table.tsx`). The nav
links are in `components/nav.tsx`. Every nav count comes from `navCounts` in
`app/workspace.tsx`, and page headers and tabs read the same numbers.

## Layout

```
app.ts                    entities + policies
app/
  page.tsx                "/" — the queue
  inbox-view.tsx          queue container (filters, new ticket)
  workspace.tsx           app shell — the ONLY place that touches `db`
  tickets/[id]/           ticket detail + thread
  customers/              customer list
  team/                   members and invites
  internal/design/        the design tokens page
components/               presentational — props in, callbacks out
  ui/                     the shadcn kit on @ui-sdk/react (do not edit)
  team/                   the Team page tables and invite dialog
lib/tickets.ts            statuses, priority, SLA, queue order — pure
lib/team.ts               who may sign up (OWNERS, TEAM_DOMAINS)
lib/format.ts             time + initials — pure
functions/                server functions
tests/                    pure logic + component tests
```

The data boundary lives in exactly one module (`app/workspace.tsx`). Everything
under `components/` takes data as props and reports changes through callbacks,
which is why the component tests render them with fixtures and mock nothing.

## Screens

The screens use the shadcn components in `components/ui` (on `@ui-sdk/react`).
A new ticket opens in a dialog, ticket properties are selects in a side column
(a sheet on a phone), the queue is a table with status tabs, and ⌘K opens the
command menu. `/internal/components` shows every kit component and
`/internal/design` shows the tokens in `app/globals.css`.

## Access

Sign-up is invite-only. An account is created only for an email in `OWNERS`,
at a domain in `TEAM_DOMAINS` (both in `lib/team.ts`), or invited from the Team
page, and only after the person enters the code sent to that email. An owner
can remove an agent on the Team page; their tickets go back to the queue.

Every entity is readable and writable by any **signed-in** user, and by nobody
else — a shared queue is the point of a team helpdesk.

There is **no customer portal** here, and no policy allows an anonymous read.
Adding one means a separate, narrower policy scoped to the customer's own
tickets, not loosening these. Customers' email addresses live in `Customer`.

## Grow it

- **Change an SLA:** `PRIORITIES` in `lib/tickets.ts`. The queue order, the
  indicator, and the counts all read from it.
- **Add a status:** `STATUSES` in the same file; the filter and the detail-page
  picker follow automatically.
- **Take email in:** a `route.ts` webhook that creates a `Ticket` plus a
  `Message` with `fromCustomer: true` — see `functions/createTicket.ts` for the
  shape.

## Deploy

```bash
pylon lint --strict
pylon test
pylon deploy
```

Docs: https://docs.pylonsync.com
