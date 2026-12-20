// The owner dashboard reads a day's book a page at a time and its numbers
// with counts. These tests run the owner functions against a fake database
// that, like a server with a small PYLON_QUERY_MAX_LIMIT, returns at most a
// few rows from any query. A list that stops on a short page, or a number
// that comes from loaded rows, comes out wrong here.
import { describe, expect, test } from "bun:test";
import reservationsForOwner from "../functions/reservationsForOwner";
import reservationSummaryForOwner from "../functions/reservationSummaryForOwner";
import cancelReservation from "../functions/cancelReservation";
import { coversOf, parseDay } from "../lib/book-query";
import type { PageCursor } from "../lib/key-page";
import { dayRange } from "../lib/reservations-view";
import { businessDayKey } from "../lib/slots";
import { zonedInstant } from "../lib/zoned-time";
import { siteConfig } from "../lib/site.config";

const TZ = siteConfig.reservations.timeZone;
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

function addReservation(db: ReturnType<typeof fakeDb>["db"], startMs: number, status: string, partySize = 2) {
  return db.insert("Reservation", {
    startsAt: iso(startMs),
    partySize,
    customerName: "Guest",
    customerEmail: "g@example.com",
    status,
    createdAt: iso(Date.now()),
  });
}

/** A day of the restaurant a few days ahead, at 6 PM there. */
function evening(daysAhead: number) {
  const key = businessDayKey(daysAhead, Date.now(), TZ);
  return { key, at: zonedInstant(key, 18 * 60, TZ)! };
}

describe("reservationsForOwner", () => {
  test("a guest who is not the owner gets no rows", async () => {
    const { db } = fakeDb(5);
    const userId = await db.insert("User", { email: "someone@example.com" });
    const ctx = fakeCtx(db, userId, { PYLON_OWNER_EMAIL: OWNER });
    const day = dayRange(businessDayKey(0, Date.now(), TZ), TZ);
    expect(await run(reservationsForOwner, ctx, { day })).toEqual({ authorized: false });
    expect(await run(reservationSummaryForOwner, ctx, { days: [day], today: day })).toEqual({ authorized: false });
  });

  test("pages through a whole day past the server's limit, with the tables of each seating", async () => {
    const { db, ctx } = await ownerSetup(3);
    const { key, at } = evening(3);
    const want: string[] = [];
    // Many reservations at one seating: cancelled guests leave rows behind.
    for (let i = 0; i < 11; i++) want.push(await addReservation(db, at, i < 4 ? "confirmed" : "cancelled"));
    for (let i = 0; i < 6; i++) want.push(await addReservation(db, at + HOUR, "pending"));
    // The day before and after stay out.
    await addReservation(db, at - 24 * HOUR, "confirmed");
    await addReservation(db, at + 24 * HOUR, "confirmed");

    const seen: Array<{ id: string; startsAt: string; tablesTaken: number }> = [];
    let after: PageCursor | null = null;
    for (let pages = 0; ; pages++) {
      if (pages > 100) throw new Error("the pages did not end");
      const answer = await run(reservationsForOwner, ctx, after ? { day: dayRange(key, TZ), after, size: 5 } : { day: dayRange(key, TZ), size: 5 });
      seen.push(...answer.rows);
      if (!answer.next) break;
      after = answer.next;
    }
    expect(seen.map((r) => r.id).sort()).toEqual(want.sort());
    expect(new Set(seen.map((r) => r.id)).size).toBe(17);
    for (const r of seen) expect(r.tablesTaken).toBe(r.startsAt === iso(at) ? 4 : 6);
  });

  test("a cursor from another day returns no rows", async () => {
    const { db, ctx } = await ownerSetup(10);
    const day1 = evening(3);
    const day2 = evening(4);
    await addReservation(db, day1.at, "confirmed");
    await addReservation(db, day1.at + HOUR, "confirmed");
    await addReservation(db, day2.at, "confirmed");
    const first = await run(reservationsForOwner, ctx, { day: dayRange(day1.key, TZ), size: 1 });
    expect(first.next).not.toBeNull();
    // The first day's cursor, sent with the second day.
    const crossed = await run(reservationsForOwner, ctx, { day: dayRange(day2.key, TZ), after: first.next, size: 5 });
    expect(crossed.rows).toEqual([]);
    expect(crossed.next).toBeNull();
  });

  test("refuses a day range that is not a day", () => {
    const day = dayRange("2026-09-29", TZ);
    expect(parseDay(day)).toEqual(day);
    expect(parseDay({ ...day, to: iso(Date.parse(day.from) + 40 * 24 * HOUR) })).toBeNull();
    expect(parseDay({ ...day, key: "today" })).toBeNull();
    expect(parseDay(null)).toBeNull();
  });
});

describe("reservationSummaryForOwner", () => {
  test("counts tables and covers past the server's limit", async () => {
    const { db, ctx } = await ownerSetup(2);
    const today = businessDayKey(0, Date.now(), TZ);
    const later = evening(2);
    for (let i = 0; i < 9; i++) await addReservation(db, later.at, "confirmed", 4);
    for (let i = 0; i < 5; i++) await addReservation(db, later.at + HOUR, "pending", 3);
    for (let i = 0; i < 7; i++) await addReservation(db, later.at, "cancelled", 8);
    // Ten days ahead: upcoming, but past the 7-day covers window.
    for (let i = 0; i < 3; i++) await addReservation(db, evening(10).at, "pending", 2);

    const days = [today, later.key].map((key) => dayRange(key, TZ));
    const summary = await run(reservationSummaryForOwner, ctx, { days, today: dayRange(today, TZ) });
    expect(summary).toEqual({
      authorized: true,
      tablesByDay: { [today]: 0, [later.key]: 14 },
      stats: { tonight: 0, tonightCovers: 0, weekCovers: 9 * 4 + 5 * 3, upcoming: 17, pending: 8 },
    });
  });

  test("covers include a party larger than the current limit", async () => {
    const { db } = fakeDb(2);
    const { at } = evening(2);
    const max = siteConfig.reservations.maxPartySize;
    await addReservation(db, at, "confirmed", 3);
    for (let i = 0; i < 5; i++) await addReservation(db, at, "confirmed", max + 4);
    expect(await coversOf(db, { status: { $not: "cancelled" } }, max)).toBe(3 + 5 * (max + 4));
  });
});

test("cancelReservation frees every marker of the reservation past the server's limit", async () => {
  const { db, table, ctx } = await ownerSetup(2);
  const reservationId = await addReservation(db, evening(2).at, "confirmed");
  for (let i = 0; i < 7; i++) await db.insert("ReservationSlot", { reservationId, startsAt: iso(i) });
  await db.insert("ReservationSlot", { reservationId: "other", startsAt: iso(0) });
  await run(cancelReservation, ctx, { reservationId });
  expect(table("ReservationSlot").map((s) => s.reservationId)).toEqual(["other"]);
  expect(table("Reservation")[0].status).toBe("cancelled");
});
