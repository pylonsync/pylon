// Queued writes are stored apart from the replica rows, in save order.

import { expect, mock, test } from "bun:test";

const items = new Map<string, string>();
/** Delay for the next setItem calls, in call order. */
const delays: number[] = [];

mock.module("@react-native-async-storage/async-storage", () => ({
  default: {
    getItem: async (k: string) => items.get(k) ?? null,
    setItem: async (k: string, v: string) => {
      const delay = delays.shift() ?? 0;
      if (delay > 0) await new Promise((r) => setTimeout(r, delay));
      items.set(k, v);
    },
    removeItem: async (k: string) => void items.delete(k),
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

test("clearing the replica keeps queued writes", async () => {
  items.clear();
  const persistence = new AsyncStorageReplicaPersistence("clear");
  await persistence.saveRow("Todo", "t1", { id: "t1" });
  await persistence.mutationPersistence().saveAll([mutation("a")]);
  await persistence.clear();
  expect((await persistence.loadSnapshot()).entities).toEqual({});
  const fresh = new AsyncStorageReplicaPersistence("clear");
  expect((await fresh.mutationPersistence().loadAll()).map((m) => m.id)).toEqual(["a"]);
});

test("an unreadable stored queue is a failed read", async () => {
  items.clear();
  items.set("pylon:broken:mutations", "{cut off");
  const queue = new AsyncStorageReplicaPersistence("broken").mutationPersistence();
  await expect(queue.loadAll()).rejects.toThrow();
  items.set("pylon:broken:mutations", '{"not":"a list"}');
  await expect(queue.loadAll()).rejects.toThrow();
});
