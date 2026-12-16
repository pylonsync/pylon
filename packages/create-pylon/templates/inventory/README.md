# __APP_NAME__

Stock control for a small business — products, an append-only movement ledger,
and the levels derived from it. One [Pylon](https://pylonsync.com) app: SSR
frontend, API, auth, and realtime sync from one process on one port.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321 and create an account with the email you gave
create-pylon (it is in `OWNERS` in `lib/team.ts`). Sign-up sends a code to the
email; in dev mode the server returns the code and the form fills it in.

The first sign-in seeds a realistic shelf — including one line out of stock and one below its reorder
point — so those states are visible rather than theoretical. Delete
`functions/seedWorkspace.ts` and `lib/seed.ts` once you stock real products.

The movements are spread across you and four demo teammates. Each is a User
row with a `@demo.invalid` address and no password, so outside dev mode nobody
can sign in as one (see `lib/demo-team.ts`). Delete those users along with the
seed.

## Who can sign up

Stockroom is invite-only. An account is created only for:

- an email in `OWNERS` in `lib/team.ts`,
- an address at a domain in `TEAM_DOMAINS`, or
- an email that a member invited from the Team page.

`auth({ signup })` in `app.ts` enforces this on every sign-up route and turns
guest sessions off, so every signed-in user is a member. An owner can remove a
member from the Team page, which deletes the account and signs the person out
on every device. The movements they recorded stay in the ledger.

## The one design decision that matters

**There is no `quantity` column.** On-hand is the SUM of a product\'s movements.

A mutable counter is the classic inventory bug: two people receive the same
delivery, both read 10, both write 15, and five units vanish with nothing to
audit. Appending `+5` twice gives 20 and shows exactly who did it.

It also makes every count explainable. "Why do we have 3?" is answerable from
the same rows that produced the number — the product page runs the balance
backwards so each movement shows what the shelf held right after it.

The ledger is **append-only at the policy level**, not by convention:

```ts
allowInsert: "false",
allowUpdate: "false",
allowDelete: "false",
```

The only way to add a movement is the `recordMovement` server function, which
checks the reason and the stock level under a per-product lock.

Editing a movement would silently rewrite a past valuation; deleting one would
make the current level unexplainable. A correction is a new movement in the
opposite direction — the way paper stock books have always worked.

## What else is interesting

**The reason has to agree with the direction.** A "Sold" that adds stock is a
mis-click, and `recordMovement` refuses it. The whole value of storing a reason
is being able to trust it later.

**You type positive numbers.** The sign comes from the reason. Asking someone to
type `-3` for a sale is how you get a `+3` sale and a shelf that disagrees with
the system. A stock count is the exception: you type what you counted, and the
delta is computed from the current level.

**Negative stock is refused.** It\'s always a miscount or a mistake, and
recording it turns one error into a valuation that quietly lies. Correct it with
a stock count instead.

**It\'s live.** A movement recorded at the back door updates the level on the
shop floor\'s screen immediately, so nobody sells what was just damaged.

## Brand and layout

The product ships as **Stockroom**. The name lives in `lib/brand.ts`, and the
sidebar, sign-in screen, page titles, and phone drawer all read it. The mark is
`components/brand-mark.tsx`; `app/icon.svg`, `app/apple-icon.png`, and
`public/favicon.ico` draw the same shape for browsers and home screens. The
accent colour is `--brand` at the top of `app/globals.css`, and the typeface
(IBM Plex Sans (and IBM Plex Mono for SKUs)) is set in `fonts` in `app.ts`.

The frame is `components/app-shell.tsx`: the kit's `Sidebar` in a
`SidebarProvider`, and the `Toaster`. From 768px up the sidebar is a fixed
rail; below that it opens in a sheet from the button in each page header, and
tables drop their lower-priority columns (`hideBelow` in
`components/data-table.tsx`). The nav links are in `components/nav.tsx`. Every
nav count comes from `navCounts` in `app/workspace.tsx`, and page headers and
tabs read the same numbers.

The screens use the shadcn components in `components/ui` (on ui-sdk):

- New and edited products open in a dialog (`components/product-dialog.tsx`).
- A movement opens in one dialog from every page, from ⌘K, and from the `m`
  key (`components/movement-dialog.tsx`). The product picker is a combobox
  that finds a product by name or SKU.
- Each product row has a menu: record a movement, edit, archive. Archive asks
  first (`components/archive-product-dialog.tsx`, held by the page). An
  archived product takes no movements: `setProductArchived` and
  `recordMovement` take the same per-product lock. If a teammate archives the
  product in an open movement dialog, the dialog closes.
- An edit saves only the fields you changed, so it does not undo a
  teammate's change to another field.
- Each movement stores the name of the person who recorded it, so the ledger
  still names them after they leave the team.
- Tabs filter the stock list by level and the ledger by reason, with counts.

`/internal/design` shows the design tokens and `/internal/components` shows
every kit component.

## Layout

```
app.ts                    entities + policies (note the append-only ledger)
app/
  page.tsx                "/" — the stock list
  products-view.tsx       list container
  workspace.tsx           app shell — the ONLY place that touches `db`
  products/[id]/          product detail + running balance history
  movements/              the full ledger
  team/                   members and invites
components/               presentational — props in, callbacks out
  ui/                     the shadcn kit on @ui-sdk/react (do not edit)
lib/stock.ts              levels, valuation, reorder state — pure
lib/format.ts             time + initials — pure
lib/team.ts               owners and team domains
functions/                server functions
tests/                    pure logic + component tests
```

Money is integer cents; quantities are whole units. You cannot hold half a
physical thing, and allowing it hides unit-of-measure mistakes.

## Access

Every entity is readable by any **signed-in** user and by nobody else. Sign-up
is invite-only, so a signed-in user is a member. Nobody edits or deletes a
movement, and a new one goes through `recordMovement`. Users and invites change
only through the team functions (`inviteTeammate`, `withdrawInvite`,
`removeTeammate`). Nobody deletes a product; archive it with
`setProductArchived`, which is the only way to change `archived`.

## Grow it

- **Add a reason:** `REASONS` in `lib/stock.ts`, with its allowed direction. The
  dialog, the validator, and the ledger view all read from it.
- **Multiple locations:** add a `locationId` to `Movement` and group the sum by
  it — the model already supports it without a schema migration on levels,
  because there are no levels to migrate.
- **Purchase orders:** a `PurchaseOrder` entity whose receipt writes movements.

## Deploy

```bash
pylon lint --strict
pylon test
pylon deploy
```

Docs: https://docs.pylonsync.com
