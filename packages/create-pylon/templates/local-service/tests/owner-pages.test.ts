// The owner dashboard reads its lists a page at a time and its numbers with
// counts. These tests run the owner functions against a fake database that,
// like a server with a small PYLON_QUERY_MAX_LIMIT, returns at most a few rows
// from any query. A list that stops on a short page, or a number that comes
// from loaded rows, comes out wrong here.
import { describe, expect, test } from "bun:test";
import bookingsForOwner from "../functions/bookingsForOwner";
import bookingSummaryForOwner from "../functions/bookingSummaryForOwner";
import cancelBooking from "../functions/cancelBooking";
import { pageByKey, type KeyPage, type PageCursor } from "../lib/key-page";
import { siteConfig } from "../lib/site.config";
import { fakeCtx, fakeDb, run } from "./fake-db";

const OWNER = "owner@example.com";
const HOUR = 3_600_000;
const iso = (ms: number) => new Date(ms).toISOString();

async function ownerSetup(maxLimit: number) {
  const { db, table } = fakeDb(maxLimit);
  const userId = await db.insert("User", { email: OWNER });
  const ctx = fakeCtx(db, userId, { PYLON_OWNER_EMAIL: OWNER });
  return { db, table, ctx };
}

async function addBooking(
  db: ReturnType<typeof fakeDb>["db"],
  startMs: number,
  status: string,
  serviceSlug = siteConfig.services.items[0].slug,
) {
  return db.insert("Booking", {
    serviceSlug,
    startsAt: iso(startMs),
    endsAt: iso(startMs + HOUR / 2),
    customerName: "Customer",
    customerEmail: "c@example.com",
    status,
    createdAt: iso(Date.now()),
  });
}

/** Every page of one tab, following `next` until it is null. */
async function allPages(ctx: unknown, tab: string, size: number) {
  const ids: string[] = [];
  let after: PageCursor | null = null;
  for (let pages = 0; pages < 200; pages++) {
    const answer = await run(bookingsForOwner, ctx, after ? { tab, after, size } : { tab, size });
    expect(answer.authorized).toBe(true);
    ids.push(...answer.rows.map((r: { id: string }) => r.id));
    if (!answer.next) return ids;
    after = answer.next;
  }
  throw new Error("the pages did not end");
}

describe("pageByKey", () => {
  test("returns every row once, in order, when the server returns fewer rows than asked", async () => {
    const { db, table } = fakeDb(3);
    const base = Date.UTC(2026, 0, 1);
    // Groups of rows with the same key, larger than the server's limit.
    for (let i = 0; i < 30; i++) await db.insert("Row", { at: iso(base + Math.floor(i / 7) * HOUR) });
    for (const dir of ["asc", "desc"] as const) {
      const seen: Array<{ id: string; at: string }> = [];
      let after: PageCursor | null = null;
      for (;;) {
        const page: KeyPage<{ id: string; at: string }> = await pageByKey(db, {
          entity: "Row",
          filter: {},
          key: "at",
          dir,
          size: 10,
          after,
        });
        seen.push(...page.rows);
        if (!page.next) break;
        after = page.next;
      }
      expect(seen.map((r) => r.id).sort()).toEqual(table("Row").map((r) => r.id).sort());
      expect(new Set(seen.map((r) => r.id)).size).toBe(30);
      // By key in `dir`, then by id ascending inside a group of equal keys.
      const sign = dir === "asc" ? 1 : -1;
      const want = [...seen].sort((a, b) => sign * a.at.localeCompare(b.at) || a.id.localeCompare(b.id));
      expect(seen.map((r) => r.id)).toEqual(want.map((r) => r.id));
    }
  });

  test("a page that continues inside a group of equal keys is full", async () => {
    const { db } = fakeDb(100);
    const base = Date.UTC(2026, 0, 1);
    // Three groups of four rows with the same key.
    for (let i = 0; i < 12; i++) await db.insert("Row", { at: iso(base + Math.floor(i / 4) * HOUR) });
    const opts = { entity: "Row", filter: {}, key: "at", dir: "asc" as const, size: 6 };
    const first = await pageByKey<{ id: string; at: string }>(db, { ...opts, after: null });
    const second = await pageByKey<{ id: string; at: string }>(db, { ...opts, after: first.next });
    expect(first.rows).toHaveLength(6);
    expect(second.rows).toHaveLength(6);
    expect(second.next).toBeNull();
  });

  test("the fake db refuses a $order object with two fields, like the server", async () => {
    const { db } = fakeDb(10);
    await expect(db.query("Row", { $order: { at: "asc", id: "asc" } })).rejects.toMatchObject({ code: "INVALID_ORDER" });
    expect(await db.query("Row", { $order: [{ at: "asc" }, { id: "asc" }] })).toEqual([]);
  });

  test("a row added before the cursor does not repeat a row on the next page", async () => {
    const { db } = fakeDb(100);
    const base = Date.UTC(2026, 0, 1);
    for (let i = 0; i < 6; i++) await db.insert("Row", { at: iso(base + i * HOUR) });
    const first = await pageByKey<{ id: string; at: string }>(db, { entity: "Row", filter: {}, key: "at", dir: "asc", size: 3, after: null });
    await db.insert("Row", { at: iso(base - HOUR) });
    const second = await pageByKey<{ id: string; at: string }>(db, { entity: "Row", filter: {}, key: "at", dir: "asc", size: 3, after: first.next });
    expect(second.rows.map((r) => r.at)).toEqual([3, 4, 5].map((i) => iso(base + i * HOUR)));
    expect(second.next).toBeNull();
  });
});

describe("bookingsForOwner", () => {
  test("a guest who is not the owner gets no rows", async () => {
    const { db } = fakeDb(5);
    const userId = await db.insert("User", { email: "someone@example.com" });
    const ctx = fakeCtx(db, userId, { PYLON_OWNER_EMAIL: OWNER });
    expect(await run(bookingsForOwner, ctx, { tab: "upcoming" })).toEqual({ authorized: false });
    expect(await run(bookingSummaryForOwner, ctx, {})).toEqual({ authorized: false });
  });

  test("each tab pages through all of its bookings past the server's limit", async () => {
    const { db, ctx } = await ownerSetup(4);
    const now = Date.now();
    const want: Record<string, string[]> = { upcoming: [], pending: [], past: [], cancelled: [] };
    for (let i = 1; i <= 23; i++) {
      const id = await addBooking(db, now + i * HOUR, i % 3 === 0 ? "pending" : "confirmed");
      want.upcoming.push(id);
      if (i % 3 === 0) want.pending.push(id);
    }
    for (let i = 1; i <= 17; i++) want.past.unshift(await addBooking(db, now - i * HOUR, "confirmed"));
    want.past.reverse();
    // Cancelled bookings can share a start time.
    for (let i = 0; i < 9; i++) want.cancelled.push(await addBooking(db, now + HOUR, "cancelled"));

    for (const tab of Object.keys(want)) {
      const ids = await allPages(ctx, tab, 5);
      if (tab === "cancelled") expect(ids.sort()).toEqual(want.cancelled.sort());
      else expect(ids).toEqual(want[tab]);
    }
  });

  test("the counts include every booking past the server's limit", async () => {
    const { db, ctx } = await ownerSetup(3);
    const now = Date.now();
    const [first, second] = siteConfig.services.items;
    for (let i = 1; i <= 12; i++) await addBooking(db, now + i * HOUR, "confirmed", first.slug);
    for (let i = 1; i <= 5; i++) await addBooking(db, now + 2 * 86_400_000 + i * HOUR, "pending", second.slug);
    for (let i = 1; i <= 4; i++) await addBooking(db, now + 9 * 86_400_000, "pending", first.slug);
    for (let i = 1; i <= 6; i++) await addBooking(db, now - i * HOUR, "confirmed");
    for (let i = 1; i <= 7; i++) await addBooking(db, now + i * HOUR, "cancelled");

    const dayEnd = iso(now + 10.5 * HOUR);
    const summary = await run(bookingSummaryForOwner, ctx, { dayEnd });
    expect(summary).toEqual({
      authorized: true,
      counts: { upcoming: 21, pending: 9, past: 6, cancelled: 7 },
      today: 10,
      nextWeekUsd: 12 * first.priceUsd + 5 * second.priceUsd,
    });
  });
});

test("cancelBooking frees every slot of the booking past the server's limit", async () => {
  const { db, table, ctx } = await ownerSetup(2);
  const bookingId = await addBooking(db, Date.now() + HOUR, "confirmed");
  for (let i = 0; i < 7; i++) await db.insert("BookedSlot", { bookingId, startsAt: iso(i), endsAt: iso(i + 1) });
  await db.insert("BookedSlot", { bookingId: "other", startsAt: iso(0), endsAt: iso(1) });
  await run(cancelBooking, ctx, { bookingId });
  expect(table("BookedSlot").map((s) => s.bookingId)).toEqual(["other"]);
  expect(table("Booking")[0].status).toBe("cancelled");
});
