import { describe, expect, test } from "bun:test";
import { publicCount, syncSubscriberCount, type CountDb } from "../lib/stats";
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
    expect(siteConfig.newsletter.importedCount).toBe(0);
  });
});

// An in-memory stand-in for ctx.db.unsafe.
function fakeDb(signups: number) {
  const rows: Record<string, Record<string, unknown>[]> = {
    Subscriber: Array.from({ length: signups }, (_, i) => ({ id: `s${i}` })),
    SubscriberCount: [],
  };
  const calls: string[] = [];
  const db: CountDb & { rows: typeof rows; calls: string[] } = {
    rows,
    calls,
    async advisoryLock(key) {
      calls.push(`lock:${key}`);
    },
    async count(entity) {
      calls.push(`count:${entity}`);
      return (rows[entity] ?? []).length;
    },
    async list(entity) {
      calls.push(`list:${entity}`);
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
  return db;
}

describe("syncSubscriberCount", () => {
  test("creates the stat row with the Subscriber count", async () => {
    const db = fakeDb(5);
    expect(await syncSubscriberCount(db)).toBe(5);
    expect(db.rows.SubscriberCount).toHaveLength(1);
    expect(db.rows.SubscriberCount[0].count).toBe(5);
  });
  test("recounts into the existing row instead of adding one", async () => {
    const db = fakeDb(5);
    await syncSubscriberCount(db);
    db.rows.Subscriber.push({ id: "late" });
    await syncSubscriberCount(db);
    expect(db.rows.SubscriberCount).toHaveLength(1);
    expect(db.rows.SubscriberCount[0].count).toBe(6);
  });
  test("counts in the database under the lock, with no subscriber rows loaded", async () => {
    const db = fakeDb(5);
    await syncSubscriberCount(db);
    expect(db.calls.slice(0, 2)).toEqual(["lock:creator_subscriber_count", "count:Subscriber"]);
    expect(db.calls).not.toContain("list:Subscriber");
  });
});
