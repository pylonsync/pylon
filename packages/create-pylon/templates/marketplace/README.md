# __APP_NAME__

A two-sided resale marketplace built with
[Pylon](https://pylonsync.com), with server-rendered product discovery and
realtime offers.

Anyone can list an item; anyone else can make an offer or buy it now; sellers
watch offers arrive and accept or decline them. Every write reaches each open
tab.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321. On first boot the app seeds 10 listings with
photos, a few open offers, and one sale. Open a second tab, post something
from `/sell` in one, and watch it rise into the grid and the activity feed in
the other with no refresh. Sign in (the form prefills a demo account) to buy,
make offers, save listings, and answer the offers waiting on your dashboard.

## How it works

- **Server-rendered for SEO + LCP.** The browse grid (`/`) and every listing
  page (`/listing/:slug`) render on the server with real rows (`serverData` +
  React 19 `use()`). View source and the products are *in the HTML*.
- **Realtime where it matters.** The browse grid (new listings, offer counts,
  sold status), the activity feed, the offers on a listing, and your `/me`
  dashboard all ride the sync engine: one `db.useQuery` per view, no polling.
  The public surface connects with an anonymous **guest session**
  (read-only); writing (list/offer/buy) requires a real sign-in.
- **Unspoofable ownership.** `sellerId`/`buyerId` use `field.owner()`, so the
  framework stamps them from the session and rejects forged values. A listing
  is created with a plain optimistic `db.insert`.
- **Offers go through functions.** `makeOffer`, `buyNow` and `respondToOffer`
  lock the listing (`lib/listing-lock.ts`) and check that it is still for sale,
  so an offer cannot land on a sold listing and two buyers cannot both buy it.
  Accepting marks the listing sold and declines the other offers.
- **Discovery.** Browse by category, search title, description, seller,
  category, or location, and sort by recency or price. The logic is pure and
  covered by tests in `tests/example.test.ts`.
- **Demo data.** `functions/seedMarket.ts` holds the listings and
  `functions/seedOffers.ts` the offers. Photos live in
  `public/images/listings/` (a 1120px and a 640px WebP each). Replace both
  with your own catalog.

## Privacy and policies

- `Listing` + `Offer` are **public-read** (buyers and sellers both see live
  state). A seller edits their own listing, but `Listing.status` and
  `Offer.status` are `.readonly()`, and the client cannot write `Offer` or
  delete a listing. Only the functions above change them, with
  `ctx.db.unsafe` after their own checks. Run `pylon dev` with
  `PYLON_STRICT_FN_POLICIES=1` to check that every other write passes the
  entity policies.
- `Watch` (your saved listings) is **private**. You can only read and write your
  own rows.
- `User` rows are readable only to signed-in users (for seller/buyer names);
  `passwordHash` is `serverOnly` and never serialized. Auth writes go through
  `/api/auth/password/*`, not the entity API.

## Listing photos

Seeded listings include purpose-matched
[Unsplash](https://unsplash.com/license) photography. New listings collect a
JPG, PNG, or WebP upload (up to 8 MB), with a direct-link fallback and preview
before publishing. Uploads use Pylon's direct-to-storage three-step flow
(`/api/files/init` → signed upload URL → `/api/files/confirm`) so large files
do not pass through the app server. `imageUrl` stays optional so older rows
fall back to deterministic category artwork. The generated hero asset is a
44 KB WebP under `public/images`.

## Payments and fulfillment

`buyNow` atomically records an accepted offer, marks the listing sold, and
declines competing bids. It does not transfer money. Add your payment provider
and shipping or pickup workflow before accepting real transactions.

## Rebrand it

The brand ("Reprise") lives in `app/(market)/layout.tsx`; the demo catalog +
seed accounts are in `functions/seedMarket.ts`, `functions/seedOffers.ts`,
and `client/market.ts`. The design tokens are in `app/globals.css`, with a
light set on `:root` and a dark set on `.dark`.

The tab icon is `app/icon.svg`, with `public/favicon.ico` for browsers that
request `/favicon.ico` and `app/apple-icon.png` for the iOS home screen. All
three carry this brand's mark and colors. Replace them when you rename the
brand.

## Layout

```
app.ts                         User + Listing + Offer + Watch + policies
app/(market)/layout.tsx        header, search and footer around the marketplace pages
app/(market)/page.tsx          SSR discovery, search, sort, category facets (a drawer on phones)
app/(market)/listing/[id]/page.tsx  SSR listing detail (+ generateMetadata)
app/(market)/sell/page.tsx     opens the sell sheet (the header Sell button opens it too)
app/(market)/me/page.tsx       your listings, offers, watchlist (live, 24 rows a list, then Show more)
app/internal/                  /internal/design (tokens) and /internal/components (gallery)
components/ui/                 the shadcn kit on ui-sdk (do not edit by hand)
components/market/             listing card, offer dialogs, sell form, dashboard lists (props only)
functions/buyNow.ts, makeOffer.ts, respondToOffer.ts, seedMarket.ts, seedOffers.ts
functions/myMarketCounts.ts    the counts on your dashboard, counted in the database
lib/catalog.ts                 categories, filtering, offer math, sell-form checks (pure, tested)
lib/activity.ts                the live activity feed's events (pure, tested)
lib/listing-lock.ts            the listing lock and sale for the offer functions
lib/report-failure.ts          shows a failed action in a toast
client/*                       the realtime islands: live queries and writes (grid, activity, offers, sell sheet, dashboard)
public/images/listings/        seeded listing photos
```

## Deploy

```bash
pylon deploy
```

Docs: https://docs.pylonsync.com
