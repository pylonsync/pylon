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

test("a read after a removal sees the removal", async () => {
  let stored: PendingMutation[] = [{ id: "a", change: change("a"), status: "pending" }];
  const queue = new MutationQueue({
    loadAll: async () => stored.map((m) => ({ ...m })),
    saveAll: async (rows) => {
      await new Promise((r) => setTimeout(r, 30));
      stored = rows;
    },
  });
  await queue.hydrate();
  queue.remove("a");
  // A restart of the same queue while the removal is still being saved.
  await queue.hydrate();
  expect(queue.get("a")).toBeUndefined();
});

test("a failed read keeps no record of later writes", async () => {
  const { store, load } = slowStore();
  const queue = new MutationQueue(store);
  const hydration = queue.hydrate();
  load(new Error("disk read failed"));
  await hydration;
  for (let i = 0; i < 100; i++) {
    const id = queue.add(change(`w${i}`));
    queue.markApplied(id);
  }
  queue.clear();
  expect((queue as unknown as { unsaved: Set<string> }).unsaved.size).toBe(0);
});

test("a failed delta write is written again by the next save", async () => {
  const stored = new Map<string, PendingMutation>();
  let failNext = true;
  const queue = new MutationQueue({
    loadAll: async () => [...stored.values()],
    saveAll: async (rows) => {
      stored.clear();
      for (const m of rows) stored.set(m.id, m);
    },
    saveChanges: async (upserts, removed) => {
      if (failNext) {
        failNext = false;
        throw new Error("disk busy");
      }
      for (const m of upserts) stored.set(m.id, m);
      for (const id of removed) stored.delete(id);
    },
  });
  await queue.hydrate();
  queue.add(change("a"));
  await queue.saved();
  queue.add(change("b"));
  await queue.saved();
  expect([...stored.keys()].sort()).toEqual(["a", "b"]);
});

test("saves held for storage confirm a write only after the read and its save", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue();
  // The engine holds saves while its replica opens.
  queue.holdSavesForStorage();
  queue.add(change("early"));
  let done = false;
  const confirmed = queue.saved().then(() => {
    done = true;
  });
  await new Promise((r) => setTimeout(r, 20));
  expect(done).toBe(false);
  queue.attachPersistence(store);
  const hydration = queue.hydrate();
  load([]);
  await hydration;
  await confirmed;
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["early"]);
});

test("released saves confirm at once when no storage comes", async () => {
  const queue = new MutationQueue();
  queue.holdSavesForStorage();
  queue.add(change("memory only"));
  queue.releaseSaves();
  await queue.saved();
  expect(queue.pending()).toHaveLength(1);
});

test("a write added before storage attaches is saved by the read", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue();
  queue.add(change("before storage"));
  queue.attachPersistence(store);
  const hydration = queue.hydrate();
  load([]);
  await hydration;
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["before storage"]);
});

test("writes made in the same millisecond keep their order through IndexedDB", async () => {
  const { IndexedDBMutationPersistence, IndexedDBPersistence } = await import("./persistence");
  const db = new IndexedDBPersistence(`order-${crypto.randomUUID()}`);
  await db.open();
  const disk = new IndexedDBMutationPersistence(db);
  const queue = new MutationQueue(disk);
  await queue.hydrate();
  const now = Date.now;
  Date.now = () => 1_800_000_000_000;
  const made: string[] = [];
  try {
    for (let i = 0; i < 20; i++) {
      made.push(queue.add({ entity: "A", row_id: "r", kind: "update", data: { n: i } }));
    }
  } finally {
    Date.now = now;
  }
  await queue.saved();
  const reloaded = new MutationQueue(disk);
  await reloaded.hydrate();
  expect(reloaded.pending().map((m) => m.id)).toEqual(made);
  db.connection?.close();
});
