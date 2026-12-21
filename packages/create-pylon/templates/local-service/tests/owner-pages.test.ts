// The owner dashboard reads its lists a page at a time and its numbers with
// counts. These tests run the owner functions against a fake database that,
// like a server with a small PYLON_QUERY_MAX_LIMIT, returns at most a few rows
// from any query. A list that stops on a short page, or a number that comes
// from loaded rows, comes out wrong here.
import { afterEach, beforeEach, describe, expect, setSystemTime, test } from "bun:test";
import bookingsForOwner from "../functions/bookingsForOwner";
import bookingSummaryForOwner from "../functions/bookingSummaryForOwner";
import cancelBooking from "../functions/cancelBooking";
import { pageByKey, type KeyPage, type PageCursor } from "../lib/key-page";
import { siteConfig } from "../lib/site.config";
import { fakeCtx, fakeDb, run } from "./fake-db";

const OWNER = "owner@example.com";

afterEach(() => setSystemTime());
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
          keyType: "datetime",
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
    const opts = { entity: "Row", filter: {}, key: "at", keyType: "datetime" as const, dir: "asc" as const, size: 6 };
    const first = await pageByKey<{ id: string; at: string }>(db, { ...opts, after: null });
    const second = await pageByKey<{ id: string; at: string }>(db, { ...opts, after: first.next });
    expect(first.rows).toHaveLength(6);
    expect(second.rows).toHaveLength(6);
    expect(second.next).toBeNull();
  });

  test("checks for more rows by reading one row, not by counting the rest", async () => {
    const { db, log } = fakeDb(100);
    const base = Date.UTC(2026, 0, 1);
    for (let i = 0; i < 40; i++) await db.insert("Row", { at: iso(base + i * HOUR) });
    log.length = 0;
    const page = await pageByKey<{ id: string; at: string }>(db, { entity: "Row", filter: {}, key: "at", keyType: "datetime", dir: "asc", size: 5, after: null });
    expect(page.next).not.toBeNull();
    expect(log.filter((line) => line.startsWith("count"))).toEqual([]);
  });

  test("a page cut short inside a group of equal keys checks for more rows once", async () => {
    const { db, log } = fakeDb(3);
    const at = iso(Date.UTC(2026, 0, 1));
    for (let i = 0; i < 7; i++) await db.insert("Row", { at });
    const read = (after: PageCursor | null) =>
      pageByKey<{ id: string; at: string }>(db, { entity: "Row", filter: {}, key: "at", keyType: "datetime", dir: "asc", size: 10, after });
    const first = await read(null);
    log.length = 0;
    const second = await read(first.next);
    expect(second.rows).toHaveLength(3);
    expect(second.next).not.toBeNull();
    // One read of the rows and one read to check for more.
    expect(log).toEqual(["query Row", "query Row"]);
  });

  test("a cursor outside the filter's range on the key returns no rows", async () => {
    const { db } = fakeDb(100);
    const base = Date.UTC(2026, 0, 1);
    for (let i = 0; i < 6; i++) await db.insert("Row", { at: iso(base + i * HOUR) });
    const page = await pageByKey<{ id: string; at: string }>(db, {
      entity: "Row",
      filter: { at: { $gte: iso(base + 3 * HOUR) } },
      key: "at",
      keyType: "datetime",
      dir: "asc",
      size: 5,
      after: { at: iso(base), id: "" },
    });
    expect(page).toEqual({ rows: [], next: null });
  });

  test("a cursor at the range's bound in another date format still pages", async () => {
    const { db } = fakeDb(100);
    const base = Date.UTC(2026, 0, 1);
    for (let i = 0; i < 6; i++) await db.insert("Row", { at: iso(base + i * HOUR) });
    // The range starts at the cursor's instant, written without milliseconds.
    const page = await pageByKey<{ id: string; at: string }>(db, {
      entity: "Row",
      filter: { at: { $gte: iso(base + 3 * HOUR).replace(".000Z", "Z") } },
      key: "at",
      keyType: "datetime",
      dir: "asc",
      size: 5,
      after: { at: iso(base + 3 * HOUR), id: "" },
    });
    expect(page.rows.map((r) => r.at)).toEqual([iso(base + 3 * HOUR), iso(base + 4 * HOUR), iso(base + 5 * HOUR)]);
  });

  test("a string key compares cursors as strings, not as dates", async () => {
    const { db } = fakeDb(100);
    for (const at of ["10", "2", "3"]) await db.insert("Row", { at });
    const read = (after: PageCursor | null) =>
      pageByKey<{ id: string; at: string }>(db, {
        entity: "Row",
        filter: { at: { $gte: "10" } },
        key: "at",
        keyType: "string",
        dir: "asc",
        size: 2,
        after,
      });
    const first = await read(null);
    const second = await read(first.next);
    expect([...first.rows, ...second.rows].map((r) => r.at)).toEqual(["10", "2", "3"]);
    expect(second.next).toBeNull();
  });

  test("a datetime cursor that is not a date returns no rows, with or without a range on the key", async () => {
    const { db } = fakeDb(100);
    const base = Date.UTC(2026, 0, 1);
    for (let i = 0; i < 3; i++) await db.insert("Row", { at: iso(base + i * HOUR), status: "cancelled" });
    for (const filter of [{ at: { $gte: iso(base) } }, { status: "cancelled" }]) {
      const page = await pageByKey<{ id: string; at: string }>(db, {
        entity: "Row",
        filter,
        key: "at",
        keyType: "datetime",
        // Descending, so a cursor read as a string comes after every row.
        dir: "desc",
        size: 5,
        after: { at: "not a date", id: "" },
      });
      expect(page).toEqual({ rows: [], next: null });
    }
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
    const first = await pageByKey<{ id: string; at: string }>(db, { entity: "Row", filter: {}, key: "at", keyType: "datetime", dir: "asc", size: 3, after: null });
    await db.insert("Row", { at: iso(base - HOUR) });
    const second = await pageByKey<{ id: string; at: string }>(db, { entity: "Row", filter: {}, key: "at", keyType: "datetime", dir: "asc", size: 3, after: first.next });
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

  // The summary tests below use fixed times in Chicago, so they set the
  // shop's time zone to Chicago and put the configured one back after.
  const configuredZone = siteConfig.booking.timeZone;
  beforeEach(() => {
    siteConfig.booking.timeZone = "America/Chicago";
  });
  afterEach(() => {
    siteConfig.booking.timeZone = configuredZone;
  });

  test("the counts include every booking past the server's limit", async () => {
    // 10:00 in Chicago, so the shop's day has 14 hours left.
    setSystemTime(new Date("2026-09-29T15:00:00.000Z"));
    const { db, ctx } = await ownerSetup(3);
    const now = Date.now();
    const [first, second] = siteConfig.services.items;
    for (let i = 1; i <= 12; i++) await addBooking(db, now + i * HOUR, "confirmed", first.slug);
    for (let i = 1; i <= 5; i++) await addBooking(db, now + 2 * 86_400_000 + i * HOUR, "pending", second.slug);
    for (let i = 1; i <= 4; i++) await addBooking(db, now + 9 * 86_400_000, "pending", first.slug);
    for (let i = 1; i <= 6; i++) await addBooking(db, now - i * HOUR, "confirmed");
    for (let i = 1; i <= 7; i++) await addBooking(db, now + i * HOUR, "cancelled");

    const summary = await run(bookingSummaryForOwner, ctx, {});
    expect(summary).toEqual({
      authorized: true,
      counts: { upcoming: 21, pending: 9, past: 6, cancelled: 7 },
      today: 12,
      nextWeekUsd: 12 * first.priceUsd + 5 * second.priceUsd,
    });
  });

  test("Today counts the bookings that start on the shop's day, not one that started yesterday", async () => {
    // 00:05 in Chicago. A booking from 23:45 to 00:15 is still upcoming, but it started yesterday.
    setSystemTime(new Date("2026-09-30T05:05:00.000Z"));
    const { db, ctx } = await ownerSetup(3);
    await db.insert("Booking", {
      serviceSlug: siteConfig.services.items[0].slug,
      startsAt: "2026-09-30T04:45:00.000Z",
      endsAt: "2026-09-30T05:15:00.000Z",
      customerName: "Customer",
      customerEmail: "c@example.com",
      status: "confirmed",
      createdAt: "2026-09-29T12:00:00.000Z",
    });
    // 23:30 tonight in Chicago is tomorrow in UTC, and still today for the shop.
    await addBooking(db, Date.parse("2026-10-01T04:30:00.000Z"), "confirmed");
    const summary = await run(bookingSummaryForOwner, ctx, {});
    expect(summary.counts.upcoming).toBe(2);
    expect(summary.today).toBe(1);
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
