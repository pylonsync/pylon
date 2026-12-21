import { describe, expect, test } from "bun:test";
import { publicCount, syncWaitlistStat, type StatDb } from "../lib/stats";
import { launchLabel } from "../lib/launch";
import { siteConfig } from "../lib/site.config";

describe("publicCount", () => {
  test("is the table's count when nothing is imported", () => {
    expect(publicCount([{ count: 3 }])).toBe(3);
    expect(publicCount([])).toBe(0);
  });
  test("adds only an explicit, non-negative imported count", () => {
    expect(publicCount([{ count: 3 }], 40)).toBe(43);
    expect(publicCount([{ count: 3 }], -5)).toBe(3);
    expect(publicCount([{ count: 3 }], Number.NaN)).toBe(3);
  });
  test("the shipped config adds nothing to the real count", () => {
    expect(siteConfig.counter.importedCount).toBe(0);
  });
});

// An in-memory stand-in for ctx.db.unsafe.
function fakeDb(signups: number): StatDb & { rows: Record<string, Record<string, unknown>[]>; locks: string[] } {
  const rows: Record<string, Record<string, unknown>[]> = {
    Signup: Array.from({ length: signups }, (_, i) => ({ id: `s${i}` })),
    WaitlistStat: [],
  };
  return {
    rows,
    locks: [] as string[],
    async advisoryLock(key) {
      this.locks.push(key);
    },
    async count(entity) {
      return (rows[entity] ?? []).length;
    },
    async list(entity) {
      return rows[entity] ?? [];
    },
    async insert(entity, data) {
      const id = `${entity}-${rows[entity].length}`;
      rows[entity].push({ id, ...data });
      return id;
    },
    async update(entity, id, data) {
      const row = rows[entity].find((r) => r.id === id);
      if (row) Object.assign(row, data);
      return id;
    },
  };
}

describe("syncWaitlistStat", () => {
  test("creates the stat row with the Signup count", async () => {
    const db = fakeDb(5);
    expect(await syncWaitlistStat(db)).toBe(5);
    expect(db.rows.WaitlistStat).toHaveLength(1);
    expect(db.rows.WaitlistStat[0].count).toBe(5);
    expect(db.locks).toEqual(["waitlist_stat"]);
  });
  test("recounts into the existing row instead of adding one", async () => {
    const db = fakeDb(5);
    await syncWaitlistStat(db);
    db.rows.Signup.push({ id: "late" });
    await syncWaitlistStat(db);
    expect(db.rows.WaitlistStat).toHaveLength(1);
    expect(db.rows.WaitlistStat[0].count).toBe(6);
  });
});

describe("launchLabel", () => {
  const now = Date.parse("2026-09-26T12:00:00Z");
  test("names the month before the date", () => {
    expect(launchLabel("2027-03-02", now)).toBe("Public launch: March 2027");
  });
  test("never shows a date that has passed", () => {
    expect(launchLabel("2026-09-01", now)).toBe("Invites are going out now");
  });
  test("rejects a malformed date", () => {
    expect(launchLabel("fall 2026", now)).toBeNull();
    expect(launchLabel("2026-02-31", now)).toBeNull();
  });
});
