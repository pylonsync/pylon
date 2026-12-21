// Queued writes are stored apart from the replica rows, in save order.

import { expect, mock, test } from "bun:test";

const items = new Map<string, string>();
/** Delay for the next setItem calls, in call order. */
const delays: number[] = [];
/** Keys whose removal fails. */
const failRemove = new Set<string>();

mock.module("@react-native-async-storage/async-storage", () => ({
  default: {
    getItem: async (k: string) => items.get(k) ?? null,
    setItem: async (k: string, v: string) => {
      const delay = delays.shift() ?? 0;
      if (delay > 0) await new Promise((r) => setTimeout(r, delay));
      items.set(k, v);
    },
    removeItem: async (k: string) => {
      if (failRemove.has(k)) throw new Error("storage full");
      items.delete(k);
    },
    getAllKeys: async () => [...items.keys()],
  },
}));

const { AsyncStorageReplicaPersistence } = await import("./replica-persistence");

function mutation(id: string) {
  return {
    id,
    change: { entity: "Todo", row_id: id, kind: "insert", data: { id } },
    status: "pending",
    createdAt: Date.now(),
  } as never;
}

test("the newest queue snapshot is the one on disk", async () => {
  items.clear();
  const persistence = new AsyncStorageReplicaPersistence("order");
  const queue = persistence.mutationPersistence();
  // The first write is slow; a naive adapter would let it land last.
  delays.push(30, 0);
  const first = queue.saveAll([mutation("a")]);
  const second = queue.saveAll([mutation("a"), mutation("b")]);
  await Promise.all([first, second]);
  expect((await queue.loadAll()).map((m) => m.id)).toEqual(["a", "b"]);
});

const note = (id: string) =>
  ({ seq: 1, entity: "Todo", row_id: id, kind: "insert", data: { id }, timestamp: "" }) as const;

test("deleting the rows on a tag change keeps queued writes", async () => {
  items.clear();
  const persistence = new AsyncStorageReplicaPersistence("clear");
  expect(await persistence.saveTag({ userId: "a", tenantId: null, replica: "r1" }, null, true)).toBe(true);
  expect(await persistence.commit("r1", [note("t1")], { last_seq: 3 })).toBe(true);
  await persistence.mutationPersistence().saveAll([mutation("a")]);
  expect(await persistence.saveTag({ userId: "b", tenantId: null, replica: "r2" }, "r1", true)).toBe(true);
  const fresh = new AsyncStorageReplicaPersistence("clear");
  const snapshot = await fresh.loadSnapshot();
  expect(snapshot.entities).toEqual({});
  expect(snapshot.cursor).toBeNull();
  expect(snapshot.identity).toMatchObject({ userId: "b", replica: "r2" });
  expect((await fresh.mutationPersistence().loadAll()).map((m) => m.id)).toEqual(["a"]);
});

test("a write for another replica stores nothing", async () => {
  items.clear();
  const persistence = new AsyncStorageReplicaPersistence("other");
  await persistence.saveTag({ userId: "a", tenantId: null, replica: "r1" }, null, true);
  expect(await persistence.commit("r0", [note("t1")], { last_seq: 3 })).toBe(false);
  expect(await persistence.saveTag({ userId: "b", tenantId: null, replica: "r2" }, "r0", true)).toBe(false);
  const snapshot = await new AsyncStorageReplicaPersistence("other").loadSnapshot();
  expect(snapshot.entities).toEqual({});
  expect(snapshot.identity).toMatchObject({ userId: "a", replica: "r1" });
});

test("a tag change whose row delete fails keeps the earlier tag", async () => {
  items.clear();
  const persistence = new AsyncStorageReplicaPersistence("fail");
  await persistence.saveTag({ userId: "a", tenantId: null, replica: "r1" }, null, true);
  await persistence.commit("r1", [note("t1")], { last_seq: 3 });
  failRemove.add("pylon:fail:replica:e:Todo");
  try {
    expect(await persistence.saveTag({ userId: "b", tenantId: null, replica: "r2" }, "r1", true)).toBe(false);
  } finally {
    failRemove.clear();
  }
  const snapshot = await new AsyncStorageReplicaPersistence("fail").loadSnapshot();
  // The rows left are still under a's tag, with no cursor.
  expect(snapshot.identity).toMatchObject({ userId: "a" });
  expect(snapshot.cursor).toBeNull();
});

test("an unreadable stored row blob is a failed read", async () => {
  items.clear();
  items.set("pylon:cut:replica:e:Todo", "[{cut off");
  await expect(new AsyncStorageReplicaPersistence("cut").loadSnapshot()).rejects.toThrow();
});

test("a tag from an older build names the user only", async () => {
  items.clear();
  items.set("pylon:old:replica:identity", "u1");
  expect(await new AsyncStorageReplicaPersistence("old").loadIdentity()).toEqual({ userId: "u1" });
});

test("an unreadable stored queue is a failed read", async () => {
  items.clear();
  items.set("pylon:broken:mutations", "{cut off");
  const queue = new AsyncStorageReplicaPersistence("broken").mutationPersistence();
  await expect(queue.loadAll()).rejects.toThrow();
  items.set("pylon:broken:mutations", '{"not":"a list"}');
  await expect(queue.loadAll()).rejects.toThrow();
});

test("an adapter's write fails once another adapter for the app replaced the tag", async () => {
  items.clear();
  const first = new AsyncStorageReplicaPersistence("two");
  const second = new AsyncStorageReplicaPersistence("two");
  expect(await first.saveTag({ userId: "a", tenantId: null, replica: "r1" }, null, true)).toBe(true);
  await second.loadIdentity();
  expect(await second.saveTag({ userId: "b", tenantId: null, replica: "r2" }, "r1", true)).toBe(true);
  expect(await first.commit("r1", [note("t1")], { last_seq: 3 })).toBe(false);
  const snapshot = await second.loadSnapshot();
  expect(snapshot.entities).toEqual({});
  expect(snapshot.identity).toMatchObject({ userId: "b", replica: "r2" });
});
