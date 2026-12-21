# __APP_NAME__

A small DTC store built with [Pylon](https://pylonsync.com), with a
server-rendered storefront, cart, Stripe Checkout, live inventory, and a
private owner dashboard.

Each product shows current stock. When someone buys the last unit, it changes
to "Sold out" on every open page.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321. Add the last unit of an item to your cart and check
out in one tab, then watch it change to "Sold out" in another.

> Checkout works with **zero config**: with no Stripe keys set, it holds the
> stock and records a "reserved" order for you to follow up on. Add
> `STRIPE_SECRET_KEY` (see [Checkout](#checkout)) to take real card payments.

## How the realtime works

- `Product` is a public-read entity holding live stock;
  `app/(marketing)/shop-client.tsx` reads it with `db.useQuery`, so every
  card's stock count is live. The hero's shelf count reads the same totals
  through `lib/shelf-store.ts`.
- `functions/checkout.ts` is a public **action**. It calls
  `functions/reserveCart.ts` (an internal **mutation**) to re-check stock under a
  per-product advisory lock and HOLD it before the order is recorded — so two
  shoppers can't both buy the last unit. Every function that changes stock
  takes the same product locks, in slug order (`lib/order-lock.ts`). The stock change syncs to every open
  grid. With Stripe configured it then opens a hosted Checkout Session.
- `functions/cancelOrder.ts` returns units to stock (a sold-out item can come
  back live); `functions/restockProduct.ts` lets the owner add stock. The
  owner's order actions and the webhook's settle mutations lock the cart
  first, so units come back once and a cancelled order cannot be fulfilled.
- The functions write `Product` and `Order` with `ctx.db.unsafe`, because the
  policies deny client writes. Each one checks the caller or the input first.
  Run `pylon dev` with `PYLON_STRICT_FN_POLICIES=1` to check that every other
  write passes the entity policies.
- `functions/seedProducts.ts` loads the catalog from config into the DB on first
  visit (idempotent).

## Privacy

The `Order` entity holds the customer's name + email (PII), so its policy in
`app.ts` **denies every client read and write**. The public page only reads
`Product` (catalog + stock, no PII). Orders come back only through
`ordersForOwner`, gated to the owner server-side.

## The owner dashboard

`/dashboard` shows sales stats, the orders in tabs (To fulfill, Awaiting payment,
Fulfilled, Cancelled), and the live stock of each product. A row menu opens an
order in a side sheet with the customer's details, marks it fulfilled, or
cancels it after a confirmation dialog. Add stock opens a dialog for the number
of units. Everything updates live as orders land.

The open tab loads 50 orders at a time, newest first, and Show more loads the
next page. The tab counts are counts in the database. Units sold and revenue
come from one `SalesTotal` row: every function that moves an order into or out
of paid, reserved, or fulfilled changes it in the same transaction
(`lib/sales-total.ts`). If you change an order's status another way, such as
in Studio, change `SalesTotal` too.

Set `PYLON_OWNER_EMAIL` in `.env` (see `.env.example`) to the email you'll sign
in with, then create that account at `/login`.

## Checkout

Checkout is a single public `checkout` action that holds stock, then:

- **With `STRIPE_SECRET_KEY` set** → opens a hosted **Stripe Checkout** session
  (all cart lines priced inline from your catalog — no Stripe Products to set
  up) and redirects the shopper to it. The signed `stripeWebhook` action (at
  `/api/webhooks/stripeWebhook`) marks the order **paid** on success and
  **returns held stock** if a checkout is abandoned. Stripe collects a US
  shipping address and charges the shipping terms from `lib/site.config.ts`
  (flat rate, free over a threshold), the same numbers the cart shows. The
  webhook signature is verified with `@pylonsync/stripe`'s constant-time
  verifier before any event is trusted.
- **Without Stripe keys** → the order is held as **reserved** for you to follow
  up on, and the shopper lands on `/success?order=reserved`. The store still
  works end-to-end, so you can demo live inventory with zero setup.

See `.env.example` for the two env vars and the Stripe dashboard / `stripe
listen` setup.

## Rebrand it

Brand, colors, hero and studio copy, products and starting stock, shipping
terms, reviews, and policies live in **`lib/site.config.ts`**. Editing that
file updates the store, and a fresh database seeds products from it.

Photos live in `public/images/`. Product photos are 4:5 portrait JPEGs
(1200x1500 works well); the hero is a wide landscape photo with open space on
the left for the headline. `tests/shop.test.ts` fails if the config points at
an image that is not in `public/`.

The tab icon is `app/icon.svg`, with `public/favicon.ico` for browsers that
request `/favicon.ico` and `app/apple-icon.png` for the iOS home screen. All
three carry this brand's mark and colors. Replace them when you rename the
brand.

## Layout

```
app.ts                     Product (public, live stock) + Order (PII) + SalesTotal + User
lib/site.config.ts         ALL copy + brand + product catalog (edit this)
functions/seedProducts.ts  idempotent catalog seed from config
functions/checkout.ts      public action: hold stock + open Stripe Checkout
functions/reserveCart.ts   internal mutation: race-safe stock hold (per cart)
functions/stripeWebhook.ts public webhook: verify signature, settle the order
functions/{markGroupPaid,releaseGroup}.ts  internal: settle/restore on webhook
functions/ordersForOwner.ts  owner-only query: one page of a tab, with customer PII
functions/orderSummaryForOwner.ts  owner-only query: tab counts and sales totals
functions/orderForOwner.ts   owner-only query: one order by id, for the open sheet
functions/{fulfill,cancel}Order.ts, restockProduct.ts  owner-only mutations
app/(marketing)/layout.tsx       announcement bar, nav, footer
app/(marketing)/page.tsx         the storefront (server-rendered)
app/(marketing)/shop-client.tsx  client island: live product grid, cart, and checkout call
app/(marketing)/success/page.tsx order confirmation (Stripe or reserved)
lib/cart-store.ts, lib/shelf-store.ts  state shared between client islands
lib/order-lock.ts          cart and product locks for the order functions
lib/sales-total.ts         the running units-sold and revenue totals
lib/key-page.ts            key paging for the owner list
lib/use-paged-list.ts      the client hook behind Show more
lib/report-failure.ts      shows a failed dashboard action in a toast
public/images/             hero and product photos
app/dashboard/             owner dashboard (auth-gated, live)
components/ui/             the shadcn kit on ui-sdk (do not edit by hand)
components/shop/           product card, cart sheet, checkout form
components/dashboard/      stats, order tabs, order sheet, stock list, dialogs
```

## Deploy

```bash
pylon deploy
```

Docs: https://docs.pylonsync.com
