import "fake-indexeddb/auto";
// The queue reads its stored entries before it saves anything, and keeps
// them ahead of writes added while the read was out.

import { expect, test } from "bun:test";
import { MutationQueue, type MutationQueuePersistence, type PendingMutation } from "./mutation-queue";

function change(id: string) {
  return { op_id: id, entity: "A", row_id: id, kind: "delete" as const };
}

function slowStore(): {
  store: MutationQueuePersistence;
  load: (rows: PendingMutation[] | Error) => void;
  saves: PendingMutation[][];
} {
  let load!: (rows: PendingMutation[] | Error) => void;
  const saves: PendingMutation[][] = [];
  const store: MutationQueuePersistence = {
    loadAll: () =>
      new Promise((resolve, reject) => {
        load = (rows) => (rows instanceof Error ? reject(rows) : resolve(rows));
      }),
    saveAll: async (rows) => {
      saves.push(rows);
    },
  };
  return { store, load: (rows) => load(rows), saves };
}

test("a write added while the stored queue loads is saved, after the stored ones", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue();
  queue.attachPersistence(store);
  const hydration = queue.hydrate();
  queue.add(change("new"));
  // Nothing is saved before the stored queue is read.
  expect(saves).toEqual([]);
  load([{ id: "old", change: change("old"), status: "pending" }]);
  await hydration;
  await queue.saved();
  expect(queue.pending().map((m) => m.id)).toEqual(["old", "new"]);
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["old", "new"]);
});

test("an empty stored queue still saves the writes added during the read", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue();
  queue.attachPersistence(store);
  const hydration = queue.hydrate();
  queue.add(change("new"));
  load([]);
  await hydration;
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["new"]);
});

test("a failed read leaves the stored queue alone", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue(store);
  const hydration = queue.hydrate();
  load(new Error("disk read failed"));
  await hydration;
  queue.add(change("new"));
  await queue.saved();
  expect(saves).toEqual([]);
  expect(queue.pending().map((m) => m.id)).toEqual(["new"]);
});

test("a write added during the read on the constructor path waits for the read", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue(store);
  const hydration = queue.hydrate();
  queue.add(change("new"));
  expect(saves).toEqual([]);
  load([{ id: "old", change: change("old"), status: "pending" }]);
  await hydration;
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["old", "new"]);
});

test("saved() waits for the read and the save that follows it", async () => {
  const { store, load } = slowStore();
  const queue = new MutationQueue();
  queue.attachPersistence(store);
  const hydration = queue.hydrate();
  queue.add(change("new"));
  let done = false;
  const confirmed = queue.saved().then(() => {
    done = true;
  });
  await new Promise((r) => setTimeout(r, 20));
  expect(done).toBe(false);
  load([]);
  await hydration;
  await confirmed;
  expect(done).toBe(true);
});

test("full-snapshot saves land in the order they were made", async () => {
  const stored: PendingMutation[][] = [];
  let first = true;
  const queue = new MutationQueue({
    loadAll: async () => [],
    saveAll: async (rows) => {
      // The first save is slow; the second is fast.
      if (first) {
        first = false;
        await new Promise((r) => setTimeout(r, 30));
      }
      stored.push(rows);
    },
  });
  queue.add(change("a"));
  queue.add(change("b"));
  await queue.saved();
  expect(stored.at(-1)?.map((m) => m.id)).toEqual(["a", "b"]);
});

test("a wipe after a failed read clears the stored queue", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue(store);
  const hydration = queue.hydrate();
  load(new Error("disk read failed"));
  await hydration;
  queue.add(change("old identity"));
  queue.clearAll();
  await queue.saved();
  expect(saves.at(-1)).toEqual([]);
  // Saves work again: the store now matches the queue.
  queue.add(change("new identity"));
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["new identity"]);
});

test("the read's save keeps a write another tab stored during the read", async () => {
  const { IndexedDBMutationPersistence, IndexedDBPersistence } = await import("./persistence");
  const db = new IndexedDBPersistence(`two-tabs-${crypto.randomUUID()}`);
  await db.open();
  const shared = new IndexedDBMutationPersistence(db);
  const other = new MutationQueue(shared);
  const queue = new MutationQueue();
  let tabWrites!: () => void;
  queue.attachPersistence({
    saveAll: (rows) => shared.saveAll(rows),
    saveChanges: (upserts, removed) => shared.saveChanges(upserts, removed),
    loadAll: async () => {
      const rows = await shared.loadAll();
      // The other tab queues a write after this read.
      tabWrites();
      await other.saved();
      return rows;
    },
  });
  tabWrites = () => {
    other.add(change("other tab"));
  };
  const hydration = queue.hydrate();
  queue.add(change("this tab"));
  await hydration;
  await queue.saved();
  expect((await shared.loadAll()).map((m) => m.id).sort()).toEqual(["other tab", "this tab"]);
  db.connection?.close();
});
