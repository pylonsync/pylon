// The "Your market" counts are counts in the database, and closing a listing
// declines every pending offer. These tests run them against a fake database
// that, like a server with a small PYLON_QUERY_MAX_LIMIT, returns at most two
// rows from any query.
import { expect, test } from "bun:test";
import myMarketCounts from "../functions/myMarketCounts";
import { closeListing } from "../lib/listing-lock";
import { hasMoreRows, listingIdBatches } from "../lib/market-counts";
import { fakeCtx, fakeDb, run } from "./fake-db";

test("myMarketCounts counts the caller's rows past the server's limit", async () => {
  const { db } = fakeDb(2);
  const ctx = fakeCtx(db, "me");
  const mine: string[] = [];
  for (let i = 0; i < 7; i++) mine.push(await db.insert("Listing", { sellerId: "me", status: i < 5 ? "active" : "sold" }));
  await db.insert("Listing", { sellerId: "other", status: "active" });
  for (let i = 0; i < 9; i++) await db.insert("Offer", { listingId: mine[i % 2], sellerId: "me", buyerId: "b", status: i < 6 ? "pending" : "declined" });
  for (let i = 0; i < 4; i++) await db.insert("Offer", { listingId: "x", sellerId: "other", buyerId: "me", status: "pending" });
  for (let i = 0; i < 3; i++) await db.insert("Watch", { userId: "me", listingId: `w${i}` });
  await db.insert("Watch", { userId: "other", listingId: "w0" });

  expect(await run(myMarketCounts, ctx, { listingIds: [mine[0], mine[1], mine[2]] })).toEqual({
    listed: 5,
    listings: 7,
    waiting: 6,
    sent: 4,
    watching: 3,
    pendingByListing: { [mine[0]]: 3, [mine[1]]: 3, [mine[2]]: 0 },
  });
});

test("closeListing declines every pending offer past the server's limit", async () => {
  const { db, table } = fakeDb(2);
  const ctx = fakeCtx(db, "seller");
  const listingId = await db.insert("Listing", { sellerId: "seller", status: "active" });
  for (let i = 0; i < 9; i++) await db.insert("Offer", { listingId, status: "pending" });
  await db.insert("Offer", { listingId, status: "accepted" });
  await closeListing(ctx as never, listingId);
  expect(table("Listing")[0].status).toBe("sold");
  expect(table("Offer").map((o) => o.status).sort()).toEqual(["accepted", ...Array(9).fill("declined")]);
});

test("hasMoreRows uses the server count, or a full page before the count is known", () => {
  expect(hasMoreRows(24, 24, 30)).toBe(true);
  expect(hasMoreRows(30, 48, 30)).toBe(false);
  expect(hasMoreRows(24, 24, null)).toBe(true);
  expect(hasMoreRows(10, 24, null)).toBe(false);
  expect(hasMoreRows(0, 24, 5)).toBe(false);
});

test("listingIdBatches splits the ids into calls of at most 100", () => {
  const ids = Array.from({ length: 230 }, (_, i) => `l${i}`);
  expect(listingIdBatches(ids).map((b) => b.length)).toEqual([100, 100, 30]);
  expect(listingIdBatches([])).toEqual([[]]);
});
