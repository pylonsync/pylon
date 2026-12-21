// Opening hours in the shop's time zone: the slot grid, the server check in
// createBooking, and daylight saving time.
import { describe, expect, test } from "bun:test";
import createBooking from "../functions/createBooking";
import { checkSlot, slotsForDay } from "../lib/slots";
import { siteConfig } from "../lib/site.config";
import { addDays, dayKeyOf, isTimeZone, weekdayOfKey, zonedInstant } from "../lib/zoned-time";
import { fakeCtx, fakeDb, run } from "./fake-db";

const CHICAGO = "America/Chicago";
const at = (key: string, hhmm: string, timeZone = CHICAGO) => {
  const [h, m] = hhmm.split(":").map(Number);
  return zonedInstant(key, h * 60 + m, timeZone)!;
};
const iso = (ms: number) => new Date(ms).toISOString();

describe("zoned time", () => {
  test("the site config names a real time zone", () => {
    expect(isTimeZone(siteConfig.booking.timeZone)).toBe(true);
    expect(isTimeZone("Mars/Olympus")).toBe(false);
  });

  test("9 AM is 15:00 UTC in winter and 14:00 UTC in summer, on each side of the change", () => {
    // Daylight saving time starts in Chicago on Sunday 2027-03-14 at 2 AM.
    expect(iso(at("2027-03-13", "09:00"))).toBe("2027-03-13T15:00:00.000Z");
    expect(iso(at("2027-03-14", "09:00"))).toBe("2027-03-14T14:00:00.000Z");
    // It ends on Sunday 2027-11-07 at 2 AM.
    expect(iso(at("2027-11-06", "09:00"))).toBe("2027-11-06T14:00:00.000Z");
    expect(iso(at("2027-11-07", "09:00"))).toBe("2027-11-07T15:00:00.000Z");
  });

  test("a skipped wall time does not exist, and a repeated one gives the earlier instant", () => {
    expect(zonedInstant("2027-03-14", 2 * 60 + 30, CHICAGO)).toBeNull();
    expect(iso(at("2027-11-07", "01:30"))).toBe("2027-11-07T06:30:00.000Z");
  });

  test("a repeated wall time gives the earlier instant in a zone east of UTC", () => {
    // Berlin leaves summer time on 2027-10-31 at 03:00, so 02:30 happens twice.
    expect(new Date(zonedInstant("2027-10-31", 150, "Europe/Berlin")!).toISOString()).toBe("2027-10-31T00:30:00.000Z");
    expect(zonedInstant("2027-03-28", 150, "Europe/Berlin")).toBeNull();
  });

  test("zones more than 12 hours from UTC keep their times around a change of offset", () => {
    const iso = (key: string, minutes: number, timeZone: string) => {
      const ms = zonedInstant(key, minutes, timeZone);
      return ms === null ? null : new Date(ms).toISOString();
    };
    // Chatham (UTC+13:45 in summer) goes back to UTC+12:45 on 2027-04-04 at
    // 03:45, so 02:45 to 03:45 happens twice.
    expect(iso("2027-04-04", 120, "Pacific/Chatham")).toBe("2027-04-03T12:15:00.000Z");
    expect(iso("2027-04-04", 150, "Pacific/Chatham")).toBe("2027-04-03T12:45:00.000Z");
    expect(iso("2027-04-04", 180, "Pacific/Chatham")).toBe("2027-04-03T13:15:00.000Z");
    // On 2027-09-26 Chatham skips 02:45 to 03:45.
    expect(iso("2027-09-26", 180, "Pacific/Chatham")).toBeNull();
    // Kiritimati is UTC+14 and Pago Pago is UTC-11.
    expect(iso("2027-01-01", 60, "Pacific/Kiritimati")).toBe("2026-12-31T11:00:00.000Z");
    expect(iso("2027-01-01", 23 * 60, "Pacific/Pago_Pago")).toBe("2027-01-02T10:00:00.000Z");
  });

  test("day keys and weekdays follow the shop's calendar, not UTC", () => {
    // 11 PM Tuesday in Chicago is already Wednesday in UTC.
    const lateTuesday = at("2026-09-29", "23:00");
    expect(iso(lateTuesday).slice(0, 10)).toBe("2026-09-30");
    expect(dayKeyOf(lateTuesday, CHICAGO)).toBe("2026-09-29");
    expect(weekdayOfKey("2026-09-29")).toBe(2);
    expect(addDays("2026-12-31", 1)).toBe("2027-01-01");
  });
});

describe("slotsForDay across daylight saving time", () => {
  const base = { slotMinutes: 60, durationMin: 60, leadTimeHours: 0, busy: [], nowMs: 0, timeZone: CHICAGO };

  test("hours that span the skipped hour leave out the time that does not exist", () => {
    const slots = slotsForDay({ ...base, dayISODate: "2027-03-14", open: "00:00", close: "05:00" });
    // 00:00 CST, 01:00 CST, (02:00 does not exist), 03:00 CDT, 04:00 CDT.
    expect(slots.map((s) => s.startsAt)).toEqual([
      "2027-03-14T06:00:00.000Z",
      "2027-03-14T07:00:00.000Z",
      "2027-03-14T08:00:00.000Z",
      "2027-03-14T09:00:00.000Z",
    ]);
  });

  test("a normal day on the change uses that day's offset", () => {
    const slots = slotsForDay({ ...base, dayISODate: "2027-11-07", open: "09:00", close: "11:00" });
    expect(slots.map((s) => s.startsAt)).toEqual(["2027-11-07T15:00:00.000Z", "2027-11-07T16:00:00.000Z"]);
  });
});

describe("checkSlot", () => {
  // Tuesday 2026-09-29: open 09:00–18:00. A haircut is 45 minutes on a 30-minute grid.
  const opts = (startMs: number, durationMin = 45) => ({
    startMs,
    durationMin,
    hours: siteConfig.booking.hours,
    timeZone: CHICAGO,
    slotMinutes: 30,
  });

  test("accepts the first slot and the last slot that ends by close", () => {
    expect(checkSlot(opts(at("2026-09-29", "09:00")))).toBeNull();
    expect(checkSlot(opts(at("2026-09-29", "17:00")))).toBeNull();
    expect(checkSlot(opts(at("2026-09-29", "17:30"), 30))).toBeNull();
  });

  test("refuses a slot that ends after close", () => {
    expect(checkSlot(opts(at("2026-09-29", "17:30")))).toBe("closed");
  });

  test("refuses a time before opening, after closing, and on a closed day", () => {
    expect(checkSlot(opts(at("2026-09-29", "08:30")))).toBe("closed");
    expect(checkSlot(opts(at("2026-09-29", "18:00")))).toBe("closed");
    // Monday is closed.
    expect(checkSlot(opts(at("2026-09-28", "10:00")))).toBe("closed");
  });

  test("refuses a time inside the hours that is not on the grid", () => {
    expect(checkSlot(opts(at("2026-09-29", "10:15")))).toBe("off_grid");
    expect(checkSlot(opts(at("2026-09-29", "10:00") + 1000))).toBe("off_grid");
  });

  test("reads the hours in the shop's zone, not in UTC or the server's zone", () => {
    // 09:00 UTC is 4 AM in Chicago: closed, although 09:00 is opening time.
    expect(checkSlot(opts(Date.parse("2026-09-29T09:00:00.000Z")))).toBe("closed");
  });

  test("uses the summer offset after daylight saving time starts", () => {
    // Tuesday 2027-03-16, two days after the change: 9 AM CDT is 14:00 UTC.
    expect(checkSlot(opts(Date.parse("2027-03-16T14:00:00.000Z")))).toBeNull();
    // 15:00 UTC would be 9 AM in winter, but is 10 AM now: still on the grid.
    expect(checkSlot(opts(Date.parse("2027-03-16T15:00:00.000Z")))).toBeNull();
    // 13:30 UTC is 8:30 AM CDT: before opening.
    expect(checkSlot(opts(Date.parse("2027-03-16T13:30:00.000Z")))).toBe("closed");
  });
});

describe("createBooking", () => {
  const args = (startsAt: string) => ({
    serviceSlug: "haircut",
    startsAt,
    customerName: "Ana",
    customerEmail: "ana@example.com",
  });
  // A Tuesday far enough ahead for the lead time.
  const tuesday = "2099-06-02";
  // createBooking reads the opening hours in the configured time zone.
  const local = (key: string, hhmm: string) => iso(at(key, hhmm, siteConfig.booking.timeZone));

  test("books a time on the grid and locks the shop's day", async () => {
    const { db, table, log } = fakeDb(7);
    const res = await run(createBooking, fakeCtx(db, "guest"), args(local(tuesday, "17:00")));
    expect(res).toEqual({ ok: true });
    expect(table("Booking")).toHaveLength(1);
    expect(log).toContain(`lock booking_day:${tuesday}`);
  });

  test("an evening booking that starts after midnight UTC locks the shop's day", async () => {
    // Thursday 2099-12-03 is open until 19:00 CST (01:00 UTC). 18:00 CST is 00:00 UTC Friday.
    // The shop's zone is set to Chicago for this test, whatever the config says.
    const configured = siteConfig.booking.timeZone;
    siteConfig.booking.timeZone = CHICAGO;
    try {
      const { db, log } = fakeDb(7);
      const start = at("2099-12-03", "18:00");
      expect(iso(start)).toBe("2099-12-04T00:00:00.000Z");
      expect(await run(createBooking, fakeCtx(db, "guest"), args(iso(start)))).toEqual({ ok: true });
      expect(log).toContain("lock booking_day:2099-12-03");
    } finally {
      siteConfig.booking.timeZone = configured;
    }
  });

  test("refuses a time outside the hours, a slot that ends after close, and an off-grid time", async () => {
    const { db, table } = fakeDb(7);
    const ctx = fakeCtx(db, "guest");
    expect(await run(createBooking, ctx, args(local(tuesday, "07:00")))).toEqual({ ok: false, reason: "closed" });
    expect(await run(createBooking, ctx, args(local(tuesday, "17:30")))).toEqual({ ok: false, reason: "closed" });
    expect(await run(createBooking, ctx, args(local("2099-06-01", "10:00")))).toEqual({ ok: false, reason: "closed" });
    expect(await run(createBooking, ctx, args(local(tuesday, "10:10")))).toEqual({ ok: false, reason: "off_grid" });
    expect(table("Booking")).toHaveLength(0);
  });
});
