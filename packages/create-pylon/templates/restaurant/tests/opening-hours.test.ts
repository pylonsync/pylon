// Service hours in the restaurant's time zone: the seating grid, the server
// check in createReservation, and daylight saving time.
import { describe, expect, test } from "bun:test";
import createReservation from "../functions/createReservation";
import { checkSeating, seatingsForDay } from "../lib/slots";
import { siteConfig } from "../lib/site.config";
import { isTimeZone, zonedInstant } from "../lib/zoned-time";
import { fakeCtx, fakeDb, run } from "./fake-db";

const CHICAGO = "America/Chicago";
const at = (key: string, hhmm: string, timeZone = CHICAGO) => {
  const [h, m] = hhmm.split(":").map(Number);
  return zonedInstant(key, h * 60 + m, timeZone)!;
};
const iso = (ms: number) => new Date(ms).toISOString();
const cfg = siteConfig.reservations;
const check = (startMs: number) =>
  checkSeating({ startMs, hours: cfg.hours, timeZone: CHICAGO, slotMinutes: cfg.slotMinutes });

test("the site config names a real time zone", () => {
  expect(isTimeZone(cfg.timeZone)).toBe(true);
});

describe("checkSeating", () => {
  // Wednesday 2026-09-30: seatings 17:00 to 21:30, every 30 minutes.
  test("accepts the first and the last seating", () => {
    expect(check(at("2026-09-30", "17:00"))).toBeNull();
    expect(check(at("2026-09-30", "21:30"))).toBeNull();
  });

  test("refuses a seating after the last one, one before the first, and a closed day", () => {
    expect(check(at("2026-09-30", "22:00"))).toBe("closed");
    expect(check(at("2026-09-30", "16:30"))).toBe("closed");
    // Monday is closed.
    expect(check(at("2026-09-28", "18:00"))).toBe("closed");
  });

  test("refuses a time between seatings", () => {
    expect(check(at("2026-09-30", "18:10"))).toBe("off_grid");
  });

  test("reads the hours in the restaurant's zone: a late seating is the next day in UTC", () => {
    // 9:30 PM Wednesday in Chicago is 02:30 UTC Thursday.
    expect(iso(at("2026-09-30", "21:30"))).toBe("2026-10-01T02:30:00.000Z");
    expect(check(Date.parse("2026-10-01T02:30:00.000Z"))).toBeNull();
    // 17:00 UTC is noon in Chicago: closed.
    expect(check(Date.parse("2026-09-30T17:00:00.000Z"))).toBe("closed");
  });

  test("uses each day's offset across daylight saving time", () => {
    // Sunday 2027-03-14 (the change): 5 PM CDT is 22:00 UTC. The Sunday before: 23:00 UTC.
    expect(check(Date.parse("2027-03-14T22:00:00.000Z"))).toBeNull();
    expect(check(Date.parse("2027-03-07T23:00:00.000Z"))).toBeNull();
    // 21:30 UTC on the change day is 4:30 PM CDT: before the first seating.
    expect(check(Date.parse("2027-03-14T21:30:00.000Z"))).toBe("closed");
    // Sunday 2027-11-07 (back to CST): the last seating, 9 PM, is 03:00 UTC Monday.
    expect(check(Date.parse("2027-11-08T03:00:00.000Z"))).toBeNull();
    expect(check(Date.parse("2027-11-08T03:30:00.000Z"))).toBe("closed");
  });

  test("leaves out a seating time that does not exist on the day of the change", () => {
    // 2027-03-14 is a Sunday.
    const seatings = seatingsForDay({
      dayISODate: "2027-03-14",
      hours: { 0: { open: "01:00", close: "03:00" } },
      timeZone: CHICAGO,
      slotMinutes: 30,
      leadTimeHours: 0,
      nowMs: 0,
    });
    // 01:00 and 01:30 CST, then 03:00 CDT. 02:00 and 02:30 do not exist.
    expect(seatings.map((s) => s.startsAt)).toEqual([
      "2027-03-14T07:00:00.000Z",
      "2027-03-14T07:30:00.000Z",
      "2027-03-14T08:00:00.000Z",
    ]);
  });
});

describe("zonedInstant", () => {
  test("a repeated wall time gives the earlier instant in a zone east of UTC", () => {
    // Berlin leaves summer time on 2027-10-31 at 03:00, so 02:30 happens twice.
    expect(new Date(zonedInstant("2027-10-31", 150, "Europe/Berlin")!).toISOString()).toBe("2027-10-31T00:30:00.000Z");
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
});

describe("a last seating at midnight", () => {
  // Wednesday seatings from 23:00 to "24:00", every 30 minutes.
  const late = { ...cfg.hours, 3: { open: "23:00", close: "24:00" } };

  test("the grid ends with midnight, which is 00:00 on the next day", () => {
    const seatings = seatingsForDay({
      dayISODate: "2026-09-30",
      hours: late,
      timeZone: CHICAGO,
      slotMinutes: 30,
      leadTimeHours: 0,
      nowMs: 0,
    });
    expect(seatings.map((s) => s.startsAt)).toEqual([
      iso(at("2026-09-30", "23:00")),
      iso(at("2026-09-30", "23:30")),
      iso(at("2026-10-01", "00:00")),
    ]);
  });

  test("when the next day opens at 00:00, midnight is a seating of the next day only", () => {
    // Every day from 00:00 to "24:00".
    const allDay = Object.fromEntries([0, 1, 2, 3, 4, 5, 6].map((d) => [d, { open: "00:00", close: "24:00" }]));
    const grid = (day: string) =>
      seatingsForDay({ dayISODate: day, hours: allDay, timeZone: CHICAGO, slotMinutes: 30, leadTimeHours: 0, nowMs: 0 }).map(
        (s) => s.startsAt,
      );
    const wednesday = grid("2026-09-30");
    const thursday = grid("2026-10-01");
    const midnight = iso(at("2026-10-01", "00:00"));
    expect(wednesday.at(-1)).toBe(iso(at("2026-09-30", "23:30")));
    expect(thursday[0]).toBe(midnight);
    expect(wednesday.filter((t) => thursday.includes(t))).toEqual([]);
  });

  test("the server accepts midnight as the day before's last seating", () => {
    const opts = { hours: late, timeZone: CHICAGO, slotMinutes: 30 };
    expect(checkSeating({ ...opts, startMs: at("2026-10-01", "00:00") })).toBeNull();
    expect(checkSeating({ ...opts, startMs: at("2026-10-01", "00:30") })).toBe("closed");
    expect(checkSeating({ ...opts, startMs: at("2026-09-30", "23:15") })).toBe("off_grid");
  });

  test("when the next day opens at 00:00, the time before midnight is still off the grid", () => {
    // Wednesday 23:00 to "24:00", and Thursday opens at 00:00.
    const shared = { ...late, 4: { open: "00:00", close: "02:00" } };
    const opts = { hours: shared, timeZone: CHICAGO, slotMinutes: 30 };
    expect(checkSeating({ ...opts, startMs: at("2026-09-30", "23:45") })).toBe("off_grid");
    expect(checkSeating({ ...opts, startMs: at("2026-10-01", "00:00") })).toBeNull();
    expect(checkSeating({ ...opts, startMs: at("2026-10-01", "00:15") })).toBe("off_grid");
  });
});

describe("createReservation", () => {
  const args = (startsAt: string) => ({
    startsAt,
    partySize: 2,
    customerName: "Ana",
    customerEmail: "ana@example.com",
  });
  // A Wednesday far enough ahead for the lead time.
  const wednesday = "2099-06-03";
  // createReservation reads the seatings in the configured time zone.
  const local = (key: string, hhmm: string) => iso(at(key, hhmm, cfg.timeZone));

  test("reserves the last seating", async () => {
    const { db, table } = fakeDb(7);
    expect(await run(createReservation, fakeCtx(db, "guest"), args(local(wednesday, "21:30")))).toEqual({ ok: true });
    expect(table("Reservation")).toHaveLength(1);
  });

  test("refuses a time after the last seating, on a closed day, and between seatings", async () => {
    const { db, table } = fakeDb(7);
    const ctx = fakeCtx(db, "guest");
    expect(await run(createReservation, ctx, args(local(wednesday, "22:00")))).toEqual({ ok: false, reason: "closed" });
    expect(await run(createReservation, ctx, args(local("2099-06-01", "18:00")))).toEqual({ ok: false, reason: "closed" });
    expect(await run(createReservation, ctx, args(local(wednesday, "18:15")))).toEqual({ ok: false, reason: "off_grid" });
    expect(table("Reservation")).toHaveLength(0);
  });
});
