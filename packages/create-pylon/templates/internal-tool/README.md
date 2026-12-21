# __APP_NAME__

An internal tool for one team. Only people on the team can sign in. The sample
screen is a request queue: members file requests, and admins approve or reject
them. One [Pylon](https://pylonsync.com) app: SSR frontend, API, auth, and
realtime sync from one process on one port.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321 and create your account with the email in
`OWNERS` in `lib/team.ts` (create-pylon wrote yours there). Sign-up sends a
code to that email; a dev server fills in the code for you. You join the team
as an admin. Then invite your team from the Team page.

Your first sign-in seeds about 25 demo requests, filed by you and four demo
teammates, with comments and decisions. Each demo teammate is a User row with a
`@demo.invalid` address and no password, so outside dev mode nobody can sign in
as one (`lib/demo-team.ts`). When the team works for real, delete
`functions/seedWorkspace.ts`, `lib/seed.ts` and the `seedWorkspace` call in
`app/workspace.tsx`, then remove the demo people on the Team page.

## Who can get in

The server checks two things, and the browser cannot change either.

1. **Sign-up.** The server creates an account only for an email that has an
   invite, is in `OWNERS`, or is at a domain in `TEAM_DOMAINS` (both lists
   are in `lib/team.ts`). The person must also enter the code that the server
   sends to that email.
2. **Membership.** Every read policy in `app.ts` requires a `Member` row for
   the signed-in account. An account with no `Member` row reads no rows and
   cannot call a function that writes. On each sign-in, `functions/joinTeam.ts`
   adds the `Member` row for an invited, owner or team-domain email that the
   person has proved.

**Invite a person.** An admin selects Invite on the Team page and enters the
email. The person opens the app, selects "Create your account", and signs up
with that email. They join as a member. An admin can withdraw an invite that
nobody has used.

**Allow a whole email domain.** Add the domain to `TEAM_DOMAINS` in
`lib/team.ts`, with the `@`:

```ts
export const TEAM_DOMAINS: string[] = ["@acme.com"];
```

Anyone with a proven `@acme.com` address can then sign up without an invite,
and joins as a member. Subdomains do not match. The Settings page shows the
list. The server reads it when it starts, so you change it in the code, not in
the app.

**Roles.** An admin decides requests, invites and removes people, and changes
roles. A member files requests and comments. The server functions check the
role on every call; the screens only hide the buttons. The team always keeps
one admin: the server refuses to demote or remove the last one. Removing a
person deletes their account and signs them out on every device. Their
requests and comments stay.

**Deploy keeps the same rules.** `pylon deploy` ships `app.ts`,
`lib/team.ts` and the functions together, so production checks the same
lists and policies as `pylon dev`. In production the server emails the
sign-up code. Stack0 Cloud sends it for you. On your own server, set
`PYLON_EMAIL_PROVIDER`, `PYLON_EMAIL_API_KEY` and `PYLON_EMAIL_FROM` before
you invite people.

## What's interesting here

**Every write goes through a server function.** No entity accepts a write
from the client. A function checks the caller's membership or role, validates
the input, and then writes with `ctx.db.unsafe`. Run `pylon dev` with
`PYLON_STRICT_FN_POLICIES=1` to check that no function writes past a policy
by accident.

**Decisions cannot cross.** `decideRequest` and `editRequest` take the same
lock (`request:<id>`), so two admins who decide at once, or a requester who
edits while an admin decides, run one after the other. The second decision
finds the request decided and is refused.

**An edit sends only what changed.** The edit form compares the draft with
the request it opened with (`changedFields` in `lib/requests.ts`), so it does
not write back a field that someone else changed while the form was open.

**The open request is in the URL.** Selecting a row adds `?request=<id>`, so
Back closes the sheet and a link opens the same request.

**The list logic is pure.** Filters, counts, sort, paging and amounts are in
`lib/requests.ts`, with no React and no `db`, and `tests/requests.test.ts`
tests them directly.

## Brand and layout

The product name is in `lib/brand.ts`. The name at the top of the sidebar is
the workspace name, which an admin changes on the Settings page. The mark is `components/brand-mark.tsx`;
`app/icon.svg`, `app/apple-icon.png` and `public/favicon.ico` draw the same
shape. The accent colour is `--brand` at the top of `app/globals.css`, and the
typeface is set in `fonts` in `app.ts`.

The frame is `components/app-shell.tsx`. From 768px up the sidebar is a fixed
rail. Below that it opens as a sheet from the button in each page header, the
request table becomes a list of rows, and the request sheet fills the screen.
The account menu holds the theme (light, dark or the system setting) and
sign-out. `/internal/design` shows every token.

## Layout

```
app.ts                    entities, policies, invite-only sign-up
app/
  page.tsx                "/": the request queue
  requests-view.tsx       filters, the sheet, the dialogs; calls the functions
  workspace.tsx           joins the team, reads every entity, passes rows down
  team/                   members, invites, roles
  settings/               workspace name, who can sign up
  internal/design/        this app's tokens (the rest of /internal is the kit)
components/               props in, callbacks out; no db calls
  ui/                     the shadcn ui-sdk kit (npx shadcn add)
  requests/               table, phone list, sheet, dialogs
  team/                   Team page tables, invite dialog, row menu
  settings/               Settings page cards
lib/access.ts             requireMember, requireAdmin: the checks in every function
lib/requests.ts           statuses, categories, list logic, amounts: pure
lib/team.ts               who may sign up (OWNERS, TEAM_DOMAINS), roles
functions/                server functions
tests/                    access, functions, list logic, policies
```

## Grow it

- **Rename the sample.** `Request` and `Activity` in `app.ts`, the functions
  that write them, and `lib/requests.ts`. The access layer does not change.
- **Add a field.** Add it to the entity in `app.ts`, to `RequestDraft` and
  `draftProblem` in `lib/requests.ts`, and to `components/requests/request-form.tsx`.
- **Add a page.** Add `app/reports/page.tsx` and an entry in `NAV` in
  `components/nav.tsx`. Wrap the page in `RequireAuth` and `Workspace` like
  the others.
- **Add an entity.** Give it `membersRead(...)` in `app.ts`, and write it from
  a function that starts with `requireMember` or `requireAdmin`.

## Deploy

```bash
pylon lint --strict
pylon test
pylon deploy
```

Docs: https://docs.pylonsync.com
