import "fake-indexeddb/auto";
// The queue reads its stored entries before it saves anything, and keeps
// them ahead of writes added while the read was out.

import { expect, spyOn, test } from "bun:test";
import { MutationQueue, type MutationQueuePersistence, type PendingMutation } from "./mutation-queue";
import { nextDown as nextDownOf, nextUp as nextUpOf } from "./queue-order";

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
  store.loadAll = async () => [{ id: "stored", change: change("stored"), status: "pending", owner: "uA" }];
  queue.add(change("old identity"));
  queue.clearAll();
  await queue.saved();
  expect(saves.at(-1)).toEqual([]);
  // Saves work again: the store now matches the queue.
  queue.add(change("new identity"));
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["new identity"]);
});

test("a wipe after a failed read keeps the stored writes of an unknown user", async () => {
  const stored: PendingMutation[] = [
    { id: "a", change: change("a"), status: "pending", owner: "uA" },
    { id: "b", change: change("b"), status: "pending", ownerPending: true },
  ];
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue(store);
  const hydration = queue.hydrate();
  load(new Error("disk read failed"));
  await hydration;
  // The storage still fails: nothing is replaced.
  store.loadAll = async () => {
    throw new Error("disk read failed");
  };
  queue.clearAll();
  await queue.saved();
  expect(saves).toEqual([]);
  store.loadAll = async () => structuredClone(stored);
  queue.clearAll();
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["b"]);
  queue.add(change("c"));
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["b", "c"]);
  queue.stampPendingOwner("uB", null, true);
  expect(queue.get("b")?.owner).toBeUndefined();
});

test("a read that starts during a wipe does not make the wipe drop the writes of an unknown user", async () => {
  let stored: PendingMutation[] = [
    { id: "a", change: change("a"), status: "pending", owner: "uA" },
    { id: "b", change: change("b"), status: "pending", ownerPending: true },
  ];
  let failing = true;
  const saves: string[][] = [];
  const queue = new MutationQueue();
  queue.attachPersistence({
    loadAll: async () => {
      if (failing) throw new Error("disk read failed");
      const rows = structuredClone(stored);
      await new Promise((r) => setTimeout(r, 10));
      return rows;
    },
    saveAll: async (rows) => {
      saves.push(rows.map((m) => m.id));
      stored = structuredClone(rows);
    },
  });
  await queue.hydrate();
  failing = false;
  queue.clearAll();
  await queue.hydrate();
  await queue.saved();
  expect(saves.length).toBeGreaterThan(0);
  expect(saves.every((ids) => ids.join() === "b")).toBe(true);
  expect(stored.map((m) => m.id)).toEqual(["b"]);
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
    // Made here (no op_id), as the engine's own writes are.
    const id = queue.add({ entity: "A", row_id: `w${i}`, kind: "delete" });
    queue.markApplied(id);
  }
  queue.clear();
  expect((queue as unknown as { dirty: Map<string, number> }).dirty.size).toBe(0);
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
  // Queue order: the older write first.
  expect([...stored.keys()]).toEqual(["a", "b"]);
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

/** A delta store over a Map (insertion order); `fail` fails the next
 *  `n` writes. */
function mapStore(): {
  store: MutationQueuePersistence;
  stored: Map<string, PendingMutation>;
  fail: (n: number) => void;
  writes: () => number;
} {
  const stored = new Map<string, PendingMutation>();
  let failures = 0;
  let writes = 0;
  const check = () => {
    writes += 1;
    if (failures > 0) {
      failures -= 1;
      throw new Error("disk busy");
    }
  };
  return {
    stored,
    fail: (n) => {
      failures = n;
    },
    writes: () => writes,
    store: {
      loadAll: async () => [...stored.values()].map((m) => ({ ...m })),
      saveAll: async (rows) => {
        check();
        stored.clear();
        for (const m of rows) stored.set(m.id, m);
      },
      saveChanges: async (upserts, removed) => {
        check();
        for (const m of upserts) stored.set(m.id, m);
        for (const id of removed) stored.delete(id);
      },
    },
  };
}

test("a failed save is retried without another write", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  disk.fail(1);
  queue.add(change("a"));
  await queue.saved();
  expect(disk.stored.size).toBe(0);
  await new Promise((r) => setTimeout(r, 1_100));
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual(["a"]);
});

test("the read does not write back entries that are already stored", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  queue.add(change("a"));
  await queue.saved();
  const before = disk.writes();
  // A restart of the same queue.
  queue.holdSavesForStorage();
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  await queue.saved();
  expect(disk.writes()).toBe(before);
});

test("a write removed while saves are held stays removed after the read", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const id = queue.add(change("dismissed"));
  await queue.saved();
  queue.holdSavesForStorage();
  queue.remove(id);
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  await queue.saved();
  expect(queue.get(id)).toBeUndefined();
  expect(disk.stored.has(id)).toBe(false);
});

test("released saves stay blocked for a backend that was never read", async () => {
  const disk = mapStore();
  disk.stored.set("stored", { id: "stored", change: change("stored"), status: "pending" });
  const queue = new MutationQueue();
  queue.attachPersistence({ ...disk.store, loadAll: async () => Promise.reject(new Error("read failed")) });
  await queue.hydrate();
  // A later start fails before it reads the queue again.
  queue.holdSavesForStorage();
  queue.releaseSaves();
  queue.add(change("new"));
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual(["stored"]);
});

test("a stopped queue does not retry its failed save over another queue's", async () => {
  let stored: PendingMutation[] = [];
  let failNext = true;
  const backend: MutationQueuePersistence = {
    loadAll: async () => stored,
    saveAll: async (rows) => {
      if (failNext) {
        failNext = false;
        throw new Error("disk busy");
      }
      stored = rows;
    },
  };
  const first = new MutationQueue(backend);
  first.add(change("old"));
  await first.saved();
  first.stop();
  const second = new MutationQueue(backend);
  await second.hydrate();
  second.add(change("new"));
  await second.saved();
  await new Promise((r) => setTimeout(r, 1_100));
  expect(stored.map((m) => m.id)).toEqual(["new"]);
});

test("a read before a failed wipe's retry does not bring the wiped writes back", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  queue.add(change("old user"));
  await queue.saved();
  disk.fail(1);
  queue.clearAll();
  await queue.saved();
  await queue.hydrate();
  expect(queue.pending()).toEqual([]);
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual([]);
});

test("after a failed read the run does not read the stored queue again; the next run does", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  let readFails = false;
  let reads = 0;
  const backend = {
    ...disk.store,
    loadAll: () => {
      reads += 1;
      return readFails ? Promise.reject(new Error("read failed")) : disk.store.loadAll();
    },
  };
  queue.attachPersistence(backend);
  await queue.hydrate();
  const id = queue.add(change("a"));
  await queue.saved();
  readFails = true;
  queue.attachPersistence(backend);
  await queue.hydrate();
  queue.markFailed(id, "denied");
  readFails = false;
  const before = reads;
  queue.attachPersistence(backend);
  await queue.hydrate();
  await queue.saved();
  expect(reads).toBe(before);
  expect(queue.storageUnreadable()).toBe(true);
  expect(disk.stored.get(id)?.status).toBe("pending");
  // A new run (the engine calls this in start()).
  queue.resetReadFailure();
  queue.attachPersistence(backend);
  await queue.hydrate();
  await queue.saved();
  expect(disk.stored.get(id)?.status).toBe("failed");
});

test("a read from an earlier run that fails after a restart does not stop the new run's reads", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  let fail!: () => void;
  queue.attachPersistence({
    ...disk.store,
    loadAll: () => new Promise((_, reject) => (fail = () => reject(new Error("read failed")))),
  });
  const read = queue.hydrate();
  await Promise.resolve();
  // stop() then start(): the engine resets the failure before attaching.
  queue.holdSavesForStorage();
  queue.resetReadFailure();
  fail();
  await read;
  expect(queue.storageUnreadable()).toBe(false);
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  expect(queue.storageRead()).toBe(true);
});

test("a restart does not undo a wipe whose save was still running", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  let gate: Promise<void> | null = null;
  const backend: MutationQueuePersistence = {
    ...disk.store,
    saveChanges: async (upserts, removed) => {
      if (gate) await gate;
      await disk.store.saveChanges!(upserts, removed);
    },
  };
  queue.attachPersistence(backend);
  await queue.hydrate();
  queue.add(change("a"));
  await queue.saved();
  let open!: () => void;
  gate = new Promise<void>((r) => (open = r));
  queue.clearAll();
  await Promise.resolve();
  // stop() then start() while the wipe's save runs.
  queue.resetReadFailure();
  open();
  await queue.saved();
  gate = null;
  // Another engine stores a write after the wipe.
  disk.stored.set("other", { id: "other", change: change("other"), status: "pending" });
  queue.attachPersistence(backend);
  await queue.hydrate();
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual(["other"]);
});

test("a wipe from an earlier run that finishes after a restart keeps the new run's saves held", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  let gate: Promise<void> | null = null;
  let readFails = true;
  queue.attachPersistence({
    ...disk.store,
    loadAll: () => (readFails ? Promise.reject(new Error("read failed")) : disk.store.loadAll()),
    saveChanges: async (upserts, removed) => {
      if (gate) await gate;
      await disk.store.saveChanges!(upserts, removed);
    },
  });
  // The read fails: only a wipe saves.
  await queue.hydrate();
  readFails = false;
  let open!: () => void;
  gate = new Promise<void>((r) => (open = r));
  queue.clearAll();
  await new Promise((r) => setTimeout(r, 10));
  // stop() then start() while the wipe's save runs, as startInner() does.
  queue.holdSavesForStorage();
  queue.resetReadFailure();
  open();
  await new Promise((r) => setTimeout(r, 10));
  gate = null;
  const before = disk.writes();
  queue.add(change("b"));
  await new Promise((r) => setTimeout(r, 10));
  expect(queue.storageRead()).toBe(false);
  expect(disk.writes()).toBe(before);
});

test("a copy of a stored entry keeps its base when a newer edit of the row commits", () => {
  const queue = new MutationQueue();
  queue.mirror([
    {
      id: "held",
      change: { op_id: "held", entity: "A", row_id: "r", kind: "update", data: { v: 1 }, base_seq: 10 },
      status: "pending",
      autoBaseSeq: true,
      queuedAt: 1,
    },
  ]);
  queue.advanceAutoBaseSeq("A", "r", 10, 11, false);
  expect(queue.get("held")?.change.base_seq).toBe(10);
});

test("a read drops copies of stored entries that are no longer stored", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  queue.mirror([{ id: "gone", change: change("gone"), status: "pending", queuedAt: 1 }]);
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  await queue.saved();
  expect(queue.pending()).toEqual([]);
  expect(disk.stored.size).toBe(0);
});

test("saves stay held for a new backend whose read failed", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  disk.stored.set("unread", { id: "unread", change: change("unread"), status: "pending" });
  queue.attachPersistence({ ...disk.store, loadAll: () => Promise.reject(new Error("read failed")) });
  await queue.hydrate();
  queue.holdSavesForStorage();
  queue.releaseSaves();
  const before = disk.writes();
  queue.add(change("new"));
  await queue.saved();
  expect(disk.writes()).toBe(before);
});

test("overlapping saves keep queue order when the first fails", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  disk.fail(1);
  const a = queue.add(change("insert"));
  const b = queue.add(change("update"));
  await queue.saved();
  await new Promise((r) => setTimeout(r, 1_100));
  await queue.saved();
  const reloaded = new MutationQueue(disk.store);
  await reloaded.hydrate();
  expect(reloaded.pending().map((m) => m.id)).toEqual([a, b]);
});

/** A delta store over a Map; write `n` (1-based) runs `before[n]` first
 *  (a delay, or a throw). */
function scriptedStore(before: Record<number, () => Promise<void>>): {
  store: MutationQueuePersistence;
  stored: Map<string, PendingMutation>;
} {
  const stored = new Map<string, PendingMutation>();
  let writes = 0;
  return {
    stored,
    store: {
      loadAll: async () => [...stored.values()].map((m) => ({ ...m })),
      saveAll: async (rows) => {
        writes += 1;
        await before[writes]?.();
        stored.clear();
        for (const m of rows) stored.set(m.id, m);
      },
      saveChanges: async (upserts, removed) => {
        writes += 1;
        await before[writes]?.();
        for (const m of upserts) stored.set(m.id, m);
        for (const id of removed) stored.delete(id);
      },
    },
  };
}

const wait = (ms: number) => () => new Promise<void>((r) => setTimeout(r, ms));
const fail = (ms: number) => async () => {
  await new Promise((r) => setTimeout(r, ms));
  throw new Error("disk busy");
};
const own = (row: string) => ({ entity: "A", row_id: row, kind: "delete" as const });

test("a write made during a save is still saved after the engine stops", async () => {
  const disk = scriptedStore({ 1: wait(30) });
  const queue = new MutationQueue(disk.store);
  const a = queue.add(own("a"));
  const b = queue.add(own("b"));
  queue.stop();
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual([a, b]);
});

test("a write made during a failed save is tried at once, not after the retry", async () => {
  const disk = scriptedStore({ 1: fail(30) });
  const queue = new MutationQueue(disk.store);
  const a = queue.add(own("a"));
  await new Promise((r) => setTimeout(r, 5));
  const b = queue.add(own("b"));
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual([a, b]);
});

test("a forwarded write applied before its save is removed from storage", async () => {
  const disk = scriptedStore({ 1: wait(30) });
  const queue = new MutationQueue(disk.store);
  queue.add(own("busy"));
  // Another tab stored this write and forwarded it.
  const forwarded = { ...own("forwarded"), op_id: "mut_other_tab" };
  disk.stored.set("mut_other_tab", { id: "mut_other_tab", change: forwarded, status: "pending" });
  queue.add(forwarded);
  queue.markApplied("mut_other_tab");
  queue.clear();
  await queue.saved();
  expect(disk.stored.has("mut_other_tab")).toBe(false);
});

test("a wipe that lands after the backend changes does not unlock the new backend", async () => {
  const first = scriptedStore({ 1: wait(30) });
  const second = scriptedStore({});
  second.stored.set("theirs", { id: "theirs", change: own("theirs"), status: "pending" });
  const queue = new MutationQueue(first.store);
  queue.clearAll();
  await new Promise((r) => setTimeout(r, 5));
  queue.attachPersistence({ ...second.store, saveChanges: undefined });
  await new Promise((r) => setTimeout(r, 50));
  queue.add(own("new"));
  await new Promise((r) => setTimeout(r, 20));
  expect(second.stored.has("theirs")).toBe(true);
});

test("saved() returns once the caller's own changes are saved", async () => {
  const disk = scriptedStore({ 1: wait(30), 2: wait(400) });
  const queue = new MutationQueue(disk.store);
  queue.add(own("a"));
  const started = Date.now();
  const first = queue.saved();
  await new Promise((r) => setTimeout(r, 5));
  queue.add(own("b"));
  await first;
  expect(Date.now() - started).toBeLessThan(200);
});

test("a stopped queue does not retry a failed save at once over a newer queue's", async () => {
  let stored: PendingMutation[] = [];
  let writes = 0;
  const backend: MutationQueuePersistence = {
    loadAll: async () => stored,
    saveAll: async (rows) => {
      writes += 1;
      if (writes === 1) {
        await new Promise((r) => setTimeout(r, 30));
        throw new Error("disk busy");
      }
      stored = rows;
    },
  };
  const old = new MutationQueue(backend);
  old.add(own("a"));
  await new Promise((r) => setTimeout(r, 5));
  old.add(own("b"));
  old.stop();
  const fresh = new MutationQueue(backend);
  await fresh.hydrate();
  const c = fresh.add(own("c"));
  await fresh.saved();
  await old.saved();
  await new Promise((r) => setTimeout(r, 50));
  expect(stored.map((m) => m.id)).toEqual([c]);
});

test("saved() keeps waiting across a read that starts the next save", async () => {
  const disk = scriptedStore({ 2: wait(30) });
  const queue = new MutationQueue(disk.store);
  const a = queue.add(own("a"));
  await queue.saved();
  queue.add(own("b"));
  await new Promise((r) => setTimeout(r, 5));
  queue.remove(a);
  const hydration = queue.hydrate();
  await queue.saved();
  expect(disk.stored.has(a)).toBe(false);
  await hydration;
});

test("saved() waits for a wipe even when nothing is queued", async () => {
  const disk = scriptedStore({ 1: wait(30) });
  disk.stored.set("old", { id: "old", change: own("old"), status: "pending", createdAt: 1 });
  const queue = new MutationQueue(disk.store);
  queue.clearAll();
  await queue.saved();
  expect(disk.stored.size).toBe(0);
});

test("without storage, forwarded writes leave no removal records", () => {
  const queue = new MutationQueue();
  queue.holdSavesForStorage();
  queue.releaseSaves();
  for (let i = 0; i < 100; i++) {
    const id = queue.add({ ...own(`f${i}`), op_id: `mut_tab_${i}` });
    queue.markApplied(id);
  }
  queue.clear();
  expect((queue as unknown as { dirty: Map<string, number> }).dirty.size).toBe(0);
});

test("a save that fails while stopped is retried after resume", async () => {
  const disk = scriptedStore({ 1: fail(20) });
  const queue = new MutationQueue(disk.store);
  const a = queue.add(own("a"));
  queue.stop();
  await queue.saved();
  queue.resume();
  await new Promise((r) => setTimeout(r, 1_100));
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual([a]);
});

test("without storage, finished writes leave no ids behind", () => {
  const queue = new MutationQueue();
  for (let i = 0; i < 100; i++) queue.markApplied(queue.add(own(`w${i}`)));
  queue.clear();
  expect((queue as unknown as { local: Set<string> }).local.size).toBe(0);
});

test("a status change made before storage attaches is saved", async () => {
  const queue = new MutationQueue();
  const forwarded = { ...own("forwarded"), op_id: "mut_other_tab" };
  queue.add(forwarded);
  queue.markFailed("mut_other_tab", "rejected");
  const disk = scriptedStore({});
  disk.stored.set("mut_other_tab", { id: "mut_other_tab", change: forwarded, status: "pending" });
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  await queue.saved();
  expect(disk.stored.get("mut_other_tab")?.status).toBe("failed");
});

test("a write kept in memory goes before a newer one another engine stored", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  const older = queue.add({ ...own("row"), kind: "update" as const });
  // Stored later by another engine; the store returns it first.
  const later = Date.now() + 1_000;
  disk.stored.set("newer", {
    id: "newer", change: { ...change("newer"), row_id: "row" }, status: "pending",
    createdAt: later, queuedAt: later,
  });
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual([older, "newer"]);
  // The order holds after the queue is saved and read again.
  await queue.saved();
  const reloaded = new MutationQueue(disk.store);
  await reloaded.hydrate();
  expect(reloaded.pending().map((m) => m.id)).toEqual([older, "newer"]);
});

test("a retry keeps its place after a newer write when the queue is read", async () => {
  const disk = mapStore();
  const queue = new MutationQueue();
  const first = queue.add({ ...own("row"), kind: "update" as const });
  queue.markFailed(first, "rejected");
  await new Promise((r) => setTimeout(r, 5));
  // Another engine stores a newer write to the row.
  const second = "mut_other_engine";
  const at = Date.now();
  disk.stored.set(second, {
    id: second, change: { ...own("row"), kind: "update", op_id: second }, status: "pending",
    createdAt: at, queuedAt: at,
  });
  await new Promise((r) => setTimeout(r, 5));
  const retried = queue.retry(first, undefined, undefined);
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual([second, retried]);
});

test("a write made during a wipe after a failed read is saved", async () => {
  // The wipe's save is the first write.
  const disk = scriptedStore({ 1: wait(30) });
  disk.stored.set("old", { id: "old", change: own("old"), status: "pending", createdAt: 1 });
  const queue = new MutationQueue();
  queue.attachPersistence({
    ...disk.store,
    loadAll: (() => {
      let reads = 0;
      return async () => {
        reads += 1;
        if (reads === 1) throw new Error("read failed");
        return disk.store.loadAll();
      };
    })(),
  });
  await queue.hydrate();
  queue.clearAll();
  await new Promise((r) => setTimeout(r, 5));
  const id = queue.add(own("new"));
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual([id]);
});

test("entries an older client stored keep their stored order", async () => {
  const disk = mapStore();
  // An older client's retry keeps the failed write's createdAt and goes last.
  for (const [id, createdAt] of [["a", 1], ["b", 5], ["retry", 1]] as const) {
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt });
  }
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "retry"]);
});

test("an entry both stored and live keeps the stored queue time", async () => {
  const forwarded = { ...own("forwarded"), op_id: "mut_other_tab" };
  const queue = new MutationQueue();
  queue.add(forwarded);
  const disk = mapStore();
  disk.stored.set("mut_other_tab", {
    id: "mut_other_tab", change: forwarded, status: "pending", createdAt: 7, queuedAt: 7,
  });
  queue.attachPersistence(disk.store);
  await queue.hydrate();
  expect(queue.get("mut_other_tab")?.queuedAt).toBe(7);
});

test("a forwarded write keeps the queue time of the tab that made it", () => {
  const queue = new MutationQueue();
  queue.add({ ...own("f"), op_id: "mut_f" }, undefined, undefined, undefined, 3, undefined, 3);
  expect(queue.get("mut_f")?.queuedAt).toBe(3);
});

test("saved() waits for a write made during a wipe after a failed read", async () => {
  const disk = scriptedStore({ 1: wait(30), 2: wait(200) });
  const queue = new MutationQueue();
  let reads = 0;
  queue.attachPersistence({
    ...disk.store,
    loadAll: async () => {
      reads += 1;
      if (reads === 1) throw new Error("read failed");
      return disk.store.loadAll();
    },
  });
  await queue.hydrate();
  queue.clearAll();
  await new Promise((r) => setTimeout(r, 5));
  const id = queue.add(own("new"));
  await queue.saved();
  expect(disk.stored.has(id)).toBe(true);
});

test("a forwarded write goes in its place in queue order, before and after a reload", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const now = Date.now;
  Date.now = () => 2_000;
  try {
    queue.add(own("mine"));
  } finally {
    Date.now = now;
  }
  // Made in another tab before "mine", and forwarded after it.
  queue.add({ ...own("forwarded"), op_id: "mut_f" }, undefined, undefined, undefined, 1_000, undefined, 1_000);
  await queue.saved();
  expect(queue.pending().map((m) => m.change.row_id)).toEqual(["forwarded", "mine"]);
  const reloaded = new MutationQueue(disk.store);
  await reloaded.hydrate();
  expect(reloaded.pending().map((m) => m.change.row_id)).toEqual(["forwarded", "mine"]);
});

test("entries an older client stored are saved with the queue time they get", async () => {
  const disk = mapStore();
  for (const [id, createdAt] of [["a", 1], ["b", 5], ["retry", 1]] as const) {
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt });
  }
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  await queue.saved();
  expect([...disk.stored.values()].map((m) => [m.id, m.queuedAt])).toEqual([
    ["a", 1],
    ["b", 5],
    // Shares b's time: op id order keeps it after b.
    ["retry", 5],
  ]);
});

test("entries an older client stored keep their stored order", async () => {
  const disk = mapStore();
  for (const [id, createdAt] of [["z", 5], ["a", 1]] as const) {
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt });
  }
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["z", "a"]);
});

test("a forwarded write made during a wipe after a failed read is saved", async () => {
  const disk = scriptedStore({ 1: wait(30) });
  disk.stored.set("old", { id: "old", change: own("old"), status: "pending", createdAt: 1 });
  const queue = new MutationQueue();
  let reads = 0;
  queue.attachPersistence({
    ...disk.store,
    loadAll: async () => {
      reads += 1;
      if (reads === 1) throw new Error("read failed");
      return disk.store.loadAll();
    },
  });
  await queue.hydrate();
  queue.clearAll();
  await new Promise((r) => setTimeout(r, 5));
  const id = queue.add({ ...own("forwarded"), op_id: "mut_f" });
  await queue.saved();
  expect([...disk.stored.keys()]).toEqual([id]);
});

test("after another queue claims the stored queue, this one's saves are refused until it claims it back", async () => {
  const { IndexedDBMutationPersistence, IndexedDBPersistence } = await import("./persistence");
  const db = new IndexedDBPersistence(`claim-${crypto.randomUUID()}`);
  await db.open();
  const stored = async () => (await new IndexedDBMutationPersistence(db).loadAll()).map((m) => m.change.row_id);
  const firstStorage = new IndexedDBMutationPersistence(db);
  const first = new MutationQueue(firstStorage);
  await first.hydrate();
  first.add(own("a"));
  await first.saved();
  // A second tab leads for a moment.
  const second = new MutationQueue(new IndexedDBMutationPersistence(db));
  await second.hydrate();
  second.add(own("b"));
  await second.saved();
  let lost = 0;
  first.setStorageLostListener(() => {
    lost += 1;
  });
  first.add(own("c"));
  await first.saved();
  expect(lost).toBe(1);
  expect((await stored()).sort()).toEqual(["a", "b"]);
  // The first claims it back: the stored queue keeps the second's write.
  first.attachPersistence(firstStorage);
  await first.hydrate();
  await first.saved();
  expect(first.pending().map((m) => m.change.row_id)).toEqual(["a", "b", "c"]);
  expect((await stored()).sort()).toEqual(["a", "b", "c"]);
  let secondLost = 0;
  second.setStorageLostListener(() => {
    secondLost += 1;
  });
  second.add(own("d"));
  await second.saved();
  expect(secondLost).toBe(1);
  expect((await stored()).sort()).toEqual(["a", "b", "c"]);
  db.connection?.close();
});

test("a replica clear keeps the stored queue's writer", async () => {
  const { IndexedDBMutationPersistence, IndexedDBPersistence } = await import("./persistence");
  const db = new IndexedDBPersistence(`claim-clear-${crypto.randomUUID()}`);
  await db.open();
  const queue = new MutationQueue(new IndexedDBMutationPersistence(db));
  await queue.hydrate();
  await db.clear();
  let lost = 0;
  queue.setStorageLostListener(() => {
    lost += 1;
  });
  queue.add(own("a"));
  await queue.saved();
  expect(lost).toBe(0);
  expect((await new IndexedDBMutationPersistence(db).loadAll()).map((m) => m.change.row_id)).toEqual(["a"]);
  db.connection?.close();
});

test("a follower's copy of the stored queue keeps an older client's order", () => {
  const queue = new MutationQueue();
  queue.mirror(
    ([["a", 1], ["b", 5], ["retry", 1]] as const).map(([id, createdAt]) => ({
      id, change: change(id), status: "pending" as const, createdAt,
    })),
  );
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "retry"]);
});

test("storedAll waits through failed saves, and answers false when the backend is detached", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  disk.fail(1);
  const a = queue.add(own("a"));
  let stored = null as boolean | null;
  void queue.storedAll([a]).then((v) => {
    stored = v;
  });
  await queue.saved();
  expect(stored).toBeNull();
  await new Promise((r) => setTimeout(r, 1_100));
  expect(stored).toBe(true);
  disk.fail(1);
  const b = queue.add(own("b"));
  const later = queue.storedAll([b]);
  await queue.saved();
  void queue.detachPersistence();
  expect(await later).toBe(false);
});

test("a read returns the stored result of a write pending here", async () => {
  const queue = new MutationQueue();
  queue.add({ ...own("x"), op_id: "mut_x" });
  const disk = mapStore();
  disk.stored.set("mut_x", { id: "mut_x", change: { ...own("x"), op_id: "mut_x" }, status: "failed", error: "denied" });
  queue.attachPersistence(disk.store);
  const settled = await queue.hydrate();
  expect(settled.map((m) => [m.id, m.status])).toEqual([["mut_x", "failed"]]);
  expect(queue.get("mut_x")?.status).toBe("pending");
});

test("writes made while the clock stands still read back in the order they were made", async () => {
  const now = Date.now();
  const clock = spyOn(Date, "now").mockReturnValue(now);
  try {
    const disk = mapStore();
    const queue = new MutationQueue(disk.store);
    await queue.hydrate();
    const insert = queue.add({ entity: "Note", row_id: "n1", kind: "insert", data: { title: "a" } });
    const del = queue.add({ entity: "Note", row_id: "n1", kind: "delete" });
    await queue.saved();
    // A backend that returns entries in another order (IndexedDB: by key).
    const reversed = mapStore();
    for (const m of [...disk.stored.values()].reverse()) reversed.stored.set(m.id, m);
    const reloaded = new MutationQueue(reversed.store);
    await reloaded.hydrate();
    expect(reloaded.pending().map((m) => m.id)).toEqual([insert, del]);
  } finally {
    clock.mockRestore();
  }
});

test("tabs put writes with equal queue times in one order", () => {
  const now = Date.now();
  const clock = spyOn(Date, "now").mockReturnValue(now);
  try {
    const a = new MutationQueue();
    const b = new MutationQueue();
    const a1 = a.add({ entity: "Note", row_id: "n1", kind: "update", data: { title: "a1" } });
    const a2 = a.add({ entity: "Note", row_id: "n1", kind: "update", data: { title: "a2" } });
    const b1 = b.add({ entity: "Note", row_id: "n1", kind: "update", data: { title: "b1" } });
    // Each tab gets the other's writes forwarded with their queue times.
    const forward = (from: MutationQueue, to: MutationQueue, id: string) => {
      const m = from.get(id)!;
      to.add(m.change, m.prevRow, undefined, undefined, m.createdAt, undefined, m.queuedAt);
    };
    forward(b, a, b1);
    forward(a, b, a1);
    forward(a, b, a2);
    expect(a.pending().map((m) => m.id)).toEqual(b.pending().map((m) => m.id));
  } finally {
    clock.mockRestore();
  }
});

test("entries an older client stored keep their place before a timed entry at the same time", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", createdAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", createdAt: 1000 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", createdAt: 1000, queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "c"]);
});

test("a read keeps stored times and orders equal times by id", async () => {
  const disk = mapStore();
  for (const id of ["mut_b", "mut_a"]) {
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt: 1000, queuedAt: 1000 });
  }
  const queue = new MutationQueue(disk.store);
  // Queued in this tab at the same time, before the read.
  queue.add({ ...change("mut_c"), op_id: "mut_c" }, undefined, undefined, undefined, 1000, undefined, 1000);
  await queue.hydrate();
  expect(queue.pending().map((m) => [m.id, m.queuedAt])).toEqual([
    ["mut_a", 1000],
    ["mut_b", 1000],
    ["mut_c", 1000],
  ]);
});

test("an entry an older client stored keeps its creation time when it fits", async () => {
  const disk = mapStore();
  disk.stored.set("legacy", { id: "legacy", change: change("legacy"), status: "pending", createdAt: 900 });
  disk.stored.set("later", { id: "later", change: change("later"), status: "pending", createdAt: 1000, queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("live"), op_id: "live" }, undefined, undefined, undefined, 800, undefined, 800);
  await queue.hydrate();
  expect(queue.pending().map((m) => [m.id, m.queuedAt])).toEqual([
    ["live", 800],
    ["legacy", 900],
    ["later", 1000],
  ]);
});

test("entries an older client stored keep their order in a gap too small to split", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("before", { id: "before", change: change("before"), status: "pending", queuedAt: t });
  for (const id of ["z4", "y3", "x2", "w1"]) {
    disk.stored.set(id, { id, change: change(id), status: "pending" });
  }
  disk.stored.set("after", { id: "after", change: change("after"), status: "pending", queuedAt: t + 0.001 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const ids = queue.pending().map((m) => m.id);
  expect(ids.filter((id) => /^[w-z]\d$/.test(id))).toEqual(["z4", "y3", "x2", "w1"]);
  const times = queue.pending().filter((m) => /^[w-z]\d$/.test(m.id)).map((m) => m.queuedAt!);
  expect(times.every((at, i) => i === 0 || at > times[i - 1]!)).toBe(true);
});

test("a large queue an older client stored loads", async () => {
  // Past the argument limit of a spread call in JavaScriptCore and V8.
  const n = 1_000_000;
  const loaded: PendingMutation[] = Array.from({ length: n }, (_, i) => ({
    id: `m${i}`,
    change: change(`m${i}`),
    status: "pending" as const,
    createdAt: 1,
  }));
  const queue = new MutationQueue({ loadAll: async () => loaded, saveAll: async () => {} });
  await queue.hydrate();
  expect(queue.pending().length).toBe(n);
});

test("legacy entries that fit keep their creation times when later ones do not", async () => {
  const disk = mapStore();
  disk.stored.set("l900", { id: "l900", change: change("l900"), status: "pending", createdAt: 900 });
  disk.stored.set("l1000", { id: "l1000", change: change("l1000"), status: "pending", createdAt: 1000 });
  disk.stored.set("timed", { id: "timed", change: change("timed"), status: "pending", createdAt: 1000, queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("live"), op_id: "live" }, undefined, undefined, undefined, 800, undefined, 800);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["live", "l900", "l1000", "timed"]);
  expect(queue.get("l900")!.queuedAt).toBe(900);
});

test("legacy entries spread over the whole gap when the rest do not fit", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("before", { id: "before", change: change("before"), status: "pending", queuedAt: t });
  for (const id of ["l1", "l2", "l3", "l4", "l5"]) {
    disk.stored.set(id, { id, change: change(id), status: "pending" });
  }
  disk.stored.set("after", { id: "after", change: change("after"), status: "pending", queuedAt: t + 0.002 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["before", "l1", "l2", "l3", "l4", "l5", "after"]);
});

test("legacy entries keep the creation times that leave room for the rest", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("l0", { id: "l0", change: change("l0"), status: "pending", createdAt: t - 500 });
  for (const id of ["l1", "l2", "l3", "l4", "l5"]) {
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt: t });
  }
  disk.stored.set("after", { id: "after", change: change("after"), status: "pending", queuedAt: t + 0.001 });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("live"), op_id: "live" }, undefined, undefined, undefined, t - 600, undefined, t - 600);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["live", "l0", "l1", "l2", "l3", "l4", "l5", "after"]);
  expect(queue.get("l0")!.queuedAt).toBe(t - 500);
});

test("a legacy entry fitted below a timed entry stays after an earlier live write", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("legacy", { id: "legacy", change: change("legacy"), status: "pending", createdAt: t });
  disk.stored.set("timed", { id: "timed", change: change("timed"), status: "pending", queuedAt: t });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("live"), op_id: "live" }, undefined, undefined, undefined, t - 1, undefined, t - 1);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["live", "legacy", "timed"]);
});

test("a long legacy run fitted below a timed entry keeps its place", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  for (let i = 0; i < 5000; i++) {
    const id = `l${String(i).padStart(5, "0")}`;
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt: t });
  }
  disk.stored.set("timed", { id: "timed", change: change("timed"), status: "pending", queuedAt: t });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const ids = queue.pending().map((m) => m.id);
  expect(ids.at(-1)).toBe("timed");
  expect(ids.slice(0, -1)).toEqual([...ids.slice(0, -1)].sort());
});

test("a long legacy run goes just below the next timed entry, after earlier live writes", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  for (let i = 0; i < 9000; i++) {
    const id = `l${String(i).padStart(5, "0")}`;
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt: t });
  }
  disk.stored.set("timed", { id: "timed", change: change("timed"), status: "pending", queuedAt: t });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("live"), op_id: "live" }, undefined, undefined, undefined, t - 3, undefined, t - 3);
  await queue.hydrate();
  const ids = queue.pending().map((m) => m.id);
  expect(ids[0]).toBe("live");
  expect(ids.at(-1)).toBe("timed");
});

test("legacy entries stay before a stored entry timed at zero", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending" });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending" });
  disk.stored.set("zero", { id: "zero", change: change("zero"), status: "pending", queuedAt: 0 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "zero"]);
});

test("a stored time that is not a number counts as missing", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending" });
  disk.stored.set("bad", { id: "bad", change: change("bad"), status: "pending", queuedAt: Number.NaN });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "bad"]);
  expect(queue.pending().every((m) => Number.isFinite(m.queuedAt))).toBe(true);
});

test("a legacy run below a power of two stays after an earlier live write", async () => {
  const disk = mapStore();
  const next = 2 ** 41;
  for (let i = 0; i < 3000; i++) {
    const id = `l${String(i).padStart(5, "0")}`;
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt: next });
  }
  disk.stored.set("timed", { id: "timed", change: change("timed"), status: "pending", queuedAt: next });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("live"), op_id: "live" }, undefined, undefined, undefined, next - 1, undefined, next - 1);
  await queue.hydrate();
  const ids = queue.pending().map((m) => m.id);
  expect(ids[0]).toBe("live");
  expect(ids.at(-1)).toBe("timed");
});

test("legacy entries before the lowest stored time get finite times", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending" });
  disk.stored.set("low", { id: "low", change: change("low"), status: "pending", queuedAt: -Number.MAX_VALUE });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().every((m) => Number.isFinite(m.queuedAt))).toBe(true);
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "low"]);
});

test("stored queue times beyond ±2^52 ms count as missing", async () => {
  const disk = mapStore();
  const far = 1e300;
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", queuedAt: far });
  disk.stored.set("y", { id: "y", change: change("y"), status: "pending", queuedAt: far * 2 });
  disk.stored.set("x", { id: "x", change: change("x"), status: "pending", queuedAt: -far });
  disk.stored.set("w", { id: "w", change: change("w"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  queue.add({ ...change("a"), op_id: "a" });
  queue.add({ ...change("b"), op_id: "b" }, undefined, undefined, undefined, 2000, undefined, 2000);
  await queue.saved();
  // Untimed entries keep their stored place.
  const order = ["z", "y", "x", "w", "b", "a"];
  expect(queue.pending().map((m) => m.id)).toEqual(order);
  expect(disk.stored.get("w")!.queuedAt).toBe(1000);
  for (const m of disk.stored.values()) expect(Math.abs(m.queuedAt!)).toBeLessThanOrEqual(KEEP);
  // The next read keeps the order and the times.
  const times = new Map([...disk.stored.values()].map((m) => [m.id, m.queuedAt]));
  const again = new MutationQueue(disk.store);
  await again.hydrate();
  expect(again.pending().map((m) => m.id)).toEqual(order);
  for (const m of again.pending()) expect(m.queuedAt).toBe(times.get(m.id));
});

test("a legacy write fitted between stored entries stays after a live write just before the next", async () => {
  const disk = mapStore();
  disk.stored.set("s1000", { id: "s1000", change: change("s1000"), status: "pending", queuedAt: 1000 });
  disk.stored.set("legacy", { id: "legacy", change: change("legacy"), status: "pending", createdAt: 2000 });
  disk.stored.set("s2000", { id: "s2000", change: change("s2000"), status: "pending", queuedAt: 2000 });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("live"), op_id: "live" }, undefined, undefined, undefined, 1999, undefined, 1999);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["s1000", "live", "legacy", "s2000"]);
});

test("queue times advance after a very large stored time", async () => {
  const disk = mapStore();
  disk.stored.set("big", { id: "big", change: change("big"), status: "pending", queuedAt: 2 ** 45 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const added = queue.add({ ...change("next"), op_id: "a_next" });
  expect(queue.get(added)!.queuedAt!).toBeGreaterThan(2 ** 45);
  expect(queue.pending().map((m) => m.id)).toEqual(["big", added]);
});

test("queue times stay finite after the largest stored time", async () => {
  const disk = mapStore();
  disk.stored.set("huge", { id: "huge", change: change("huge"), status: "pending", queuedAt: Number.MAX_VALUE });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  queue.add({ ...change("a"), op_id: "a" });
  queue.add({ ...change("b"), op_id: "b" });
  const times = queue.pending().map((m) => m.queuedAt!);
  expect(times.every((t) => Number.isFinite(t))).toBe(true);
  expect(queue.pending().map((m) => m.id)).toEqual(["huge", "a", "b"]);
});

test("a write after a stored time near 2^53 reads back in order", async () => {
  const disk = mapStore();
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", queuedAt: Number.MAX_SAFE_INTEGER });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  queue.add({ ...change("a"), op_id: "a" });
  await queue.saved();
  // Read back by key, as IndexedDB returns them.
  const byKey = mapStore();
  for (const m of [...disk.stored.values()].sort((x, y) => (x.id < y.id ? -1 : 1))) byKey.stored.set(m.id, m);
  const reloaded = new MutationQueue(byKey.store);
  await reloaded.hydrate();
  expect(reloaded.pending().map((m) => m.id)).toEqual(["z", "a"]);
});

const KEEP = 2 ** 52;

test("an untimed entry between two far-out stored times keeps its place", async () => {
  const disk = mapStore();
  disk.stored.set("before", { id: "before", change: change("before"), status: "pending", queuedAt: KEEP + 10 });
  disk.stored.set("zlegacy", { id: "zlegacy", change: change("zlegacy"), status: "pending" });
  disk.stored.set("after", { id: "after", change: change("after"), status: "pending", queuedAt: KEEP + 20 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["before", "zlegacy", "after"]);
});

test("times given to out-of-range stored entries stay when earlier entries leave", async () => {
  const disk = mapStore();
  for (const [id, at] of [["p", KEEP + 1], ["q", KEEP + 2], ["r", KEEP + 3]] as const) {
    disk.stored.set(id, { id, change: change(id), status: "pending", queuedAt: at });
  }
  const leader = new MutationQueue(disk.store);
  await leader.hydrate();
  await leader.saved();
  const saved = disk.stored.get("r")!.queuedAt;
  disk.stored.delete("p");
  disk.stored.delete("q");
  const follower = new MutationQueue();
  follower.mirror([...disk.stored.values()]);
  expect(follower.pending().find((m) => m.id === "r")!.queuedAt).toBe(saved);
});

test("a stored time wins over a live entry's time changed by something else", async () => {
  const disk = mapStore();
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("a"), op_id: "a" }, undefined, null, true);
  queue.stampPendingOwner("user_1");
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 7 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", queuedAt: 8 });
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b"]);
});

test("stored and live writes at the same large time go in op id order", async () => {
  const disk = mapStore();
  const at = 2 ** 51 + 100;
  const z: PendingMutation = { id: "z", change: change("z"), status: "pending", queuedAt: at };
  // The stored queue holds only `z`; `a` is this run's write.
  const queue = new MutationQueue({ ...disk.store, loadAll: async () => [{ ...z }] });
  queue.add({ ...change("a"), op_id: "a" }, undefined, undefined, undefined, at, undefined, at);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "z"]);
});

test("untimed entries with the largest creation time keep their stored order", async () => {
  const disk = mapStore();
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", createdAt: Number.MAX_VALUE });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", createdAt: Number.MAX_VALUE });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["z", "a"]);
});

test("a forwarded queue time out of range gets this queue's next time", () => {
  const queue = new MutationQueue();
  const first = queue.add({ ...change("first"), op_id: "z_first" });
  queue.add({ ...change("huge"), op_id: "a_huge" }, undefined, undefined, undefined, 1, undefined, Number.MAX_VALUE);
  const next = queue.add({ ...change("next"), op_id: "a_next" });
  expect(queue.pending().map((m) => m.id)).toEqual([first, "a_huge", next]);
  expect(queue.pending().every((m) => Math.abs(m.queuedAt!) <= KEEP)).toBe(true);
});

test("writes queued at the bound go in op id order, also after a read", async () => {
  let stored: PendingMutation[] = [{ id: "x", change: change("x"), status: "pending", queuedAt: KEEP }];
  const store: MutationQueuePersistence = {
    loadAll: async () => stored.map((m) => ({ ...m })),
    saveAll: async () => {},
    saveChanges: async () => {},
  };
  const queue = new MutationQueue(store);
  await queue.hydrate();
  const b = queue.add({ ...change("b"), op_id: "z_b" });
  const c = queue.add({ ...change("c"), op_id: "a_c" });
  expect(queue.pending().map((m) => m.queuedAt)).toEqual([KEEP, KEEP, KEEP]);
  expect(queue.pending().map((m) => m.id)).toEqual([c, "x", b]);
  // `b` was saved; `c` was not.
  stored = [stored[0]!, { ...queue.get(b)! }];
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual([c, "x", b]);
});

test("a live write before stored times at the bound stays first", async () => {
  const store: MutationQueuePersistence = {
    loadAll: async () => [
      { id: "s1", change: change("s1"), status: "pending", queuedAt: KEEP },
      { id: "s2", change: change("s2"), status: "pending", queuedAt: KEEP + 1 },
    ],
    saveAll: async () => {},
    saveChanges: async () => {},
  };
  const queue = new MutationQueue(store);
  queue.add({ ...change("live"), op_id: "z_live" }, undefined, undefined, undefined, 1, undefined, KEEP - 1);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["z_live", "s1", "s2"]);
});

test("a follower takes the stored time of a write it holds, as a read does", () => {
  const follower = new MutationQueue();
  follower.add({ ...change("a"), op_id: "a" }, undefined, undefined, undefined, 1, undefined, 30);
  follower.mirror([
    { id: "a", change: { ...change("a"), op_id: "a" }, status: "pending", queuedAt: 10 },
    { id: "b", change: { ...change("b"), op_id: "b" }, status: "pending", queuedAt: 20 },
  ]);
  expect(follower.pending().map((m) => [m.id, m.queuedAt])).toEqual([
    ["a", 10],
    ["b", 20],
  ]);
  // Later writes still go last.
  const next = follower.add(change("c"));
  expect(follower.pending().at(-1)!.id).toBe(next);
});

test("a held write stored without a time takes the time every tab gives it", async () => {
  const store: MutationQueuePersistence = {
    loadAll: async () => [{ id: "retry", change: change("retry"), status: "pending", createdAt: 1 }],
    saveAll: async () => {},
    saveChanges: async () => {},
  };
  const queue = new MutationQueue(store);
  queue.add({ ...change("update"), op_id: "update" }, undefined, undefined, undefined, 1, undefined, 5);
  queue.add({ ...change("retry"), op_id: "retry" }, undefined, undefined, undefined, 1, undefined, 10);
  await queue.hydrate();
  expect(queue.pending().map((m) => [m.id, m.queuedAt])).toEqual([
    ["retry", 1],
    ["update", 5],
  ]);
});

test("an untimed write between two writes at the same time keeps its place", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending" });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "c"]);
});

test("an invalid creation time counts as missing", async () => {
  const disk = mapStore();
  disk.stored.set("s", { id: "s", change: change("s"), status: "pending", queuedAt: 5, createdAt: Number.NaN });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  await queue.saved();
  expect(queue.get("s")!.createdAt).toBeUndefined();
  expect("createdAt" in disk.stored.get("s")!).toBe(false);
  queue.add({ ...change("f"), op_id: "f" }, undefined, undefined, undefined, Number.POSITIVE_INFINITY);
  expect(Number.isFinite(queue.get("f")!.createdAt)).toBe(true);
  const follower = new MutationQueue();
  follower.mirror([{ id: "m", change: change("m"), status: "pending", queuedAt: 1, createdAt: Number.NaN }]);
  expect(follower.get("m")!.createdAt).toBeUndefined();
});

test("an untimed write stays after an earlier write when the next time is lower", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 2000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending" });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const ids = queue.pending().map((m) => m.id);
  expect(ids.indexOf("b")).toBeGreaterThan(ids.indexOf("a"));
});

test("an invalid creation time is removed from an untimed stored entry", async () => {
  const disk = mapStore();
  disk.stored.set("s", { id: "s", change: change("s"), status: "pending", createdAt: Number.NaN });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  await queue.saved();
  expect(queue.get("s")!.createdAt).toBeUndefined();
  expect("createdAt" in disk.stored.get("s")!).toBe(false);
});

test("a stored outcome is not saved over by a repair of the stored copy", async () => {
  const disk = mapStore();
  disk.stored.set("s", { id: "s", change: change("s"), status: "failed", queuedAt: 5, createdAt: Number.NaN });
  const queue = new MutationQueue(disk.store);
  queue.mirror([{ id: "s", change: change("s"), status: "pending", queuedAt: 5, createdAt: 1 }]);
  await queue.hydrate();
  await queue.saved();
  expect(disk.stored.get("s")!.status).toBe("failed");
});

test("placing untimed writes between many equal times stays fast", async () => {
  const disk = mapStore();
  // Ids increase in stored order, so every untimed entry shares the time
  // of the entries around it.
  const id = (k: number) => `e${String(k).padStart(6, "0")}`;
  for (let k = 0; k <= 40_000; k++) {
    const timed = k % 2 === 0;
    disk.stored.set(id(k), {
      id: id(k),
      change: change(id(k)),
      status: "pending",
      ...(timed ? { queuedAt: 1000 } : {}),
    });
  }
  const queue = new MutationQueue(disk.store);
  const started = performance.now();
  await queue.hydrate();
  expect(performance.now() - started).toBeLessThan(400);
  const pending = queue.pending();
  expect(pending.map((m) => m.id)).toEqual(Array.from({ length: 40_001 }, (_, k) => id(k)));
  expect(pending.every((m) => m.queuedAt === 1000)).toBe(true);
});

test("an untimed write between adjacent times can share the earlier one", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: t });
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending" });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", queuedAt: t + 2 ** -12 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "z", "b"]);
});

test("a time repair does not save a pending copy over a stored outcome", async () => {
  const disk = mapStore();
  disk.stored.set("s", { id: "s", change: change("s"), status: "failed", queuedAt: Number.NaN });
  const queue = new MutationQueue(disk.store);
  queue.mirror([{ id: "s", change: change("s"), status: "pending", queuedAt: 5 }]);
  const settled = await queue.hydrate();
  await queue.saved();
  expect(settled.map((m) => m.id)).toEqual(["s"]);
  expect(disk.stored.get("s")!.status).toBe("failed");
});

test("untimed writes share the next time before the earlier one", async () => {
  const t = 1_800_000_000_000;
  const u = 2 ** -12;
  const store: MutationQueuePersistence = {
    loadAll: async () => [
      { id: "a", change: change("a"), status: "pending", queuedAt: t - 2 * u },
      { id: "b", change: change("b"), status: "pending", createdAt: t },
      { id: "c", change: change("c"), status: "pending", createdAt: t },
      { id: "d", change: change("d"), status: "pending", queuedAt: t },
    ],
    saveAll: async () => {},
    saveChanges: async () => {},
  };
  const queue = new MutationQueue(store);
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, t, undefined, t - u);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "x", "b", "c", "d"]);
});

test("a full-snapshot save keeps a stored outcome until the engine applies it", async () => {
  let stored: PendingMutation[] = [
    { id: "s", change: change("s"), status: "failed", queuedAt: 5 },
    { id: "t", change: change("t"), status: "pending", queuedAt: 6, createdAt: 2 ** 53 },
  ];
  const store: MutationQueuePersistence = {
    loadAll: async () => stored.map((m) => ({ ...m })),
    saveAll: async (all) => {
      stored = all.map((m) => ({ ...m }));
    },
  };
  const queue = new MutationQueue(store);
  queue.mirror([{ id: "s", change: change("s"), status: "pending", queuedAt: 5 }]);
  const settled = await queue.hydrate();
  await queue.saved();
  expect(settled.map((m) => m.id)).toEqual(["s"]);
  expect(stored.find((m) => m.id === "s")!.status).toBe("failed");
});

test("untimed writes that do not fit share the next time after live writes", async () => {
  const t = 1_800_000_000_000;
  const store: MutationQueuePersistence = {
    loadAll: async () => [
      ...["a", "b", "c", "d", "e"].map((id) => ({ id, change: change(id), status: "pending" as const, createdAt: t })),
      { id: "f", change: change("f"), status: "pending" as const, queuedAt: t },
    ],
    saveAll: async () => {},
    saveChanges: async () => {},
  };
  const queue = new MutationQueue(store);
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, t, undefined, t - 0.001);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["x", "a", "b", "c", "d", "e", "f"]);
});

test("an untimed run splits between the time before it and the next one", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: t });
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending" });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending" });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: t + 2 ** -12 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "z", "b", "c"]);
});

function fixedStore(entries: PendingMutation[]): MutationQueuePersistence {
  return { loadAll: async () => entries.map((m) => ({ ...m })), saveAll: async () => {}, saveChanges: async () => {} };
}

test("untimed writes keep creation times that fit before sharing the next time", async () => {
  const queue = new MutationQueue(
    fixedStore([
      { id: "a", change: change("a"), status: "pending", createdAt: 900 },
      { id: "b", change: change("b"), status: "pending", createdAt: 1000 },
      { id: "c", change: change("c"), status: "pending", queuedAt: 1000 },
    ]),
  );
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, 950, undefined, 950);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "x", "b", "c"]);
});

test("an untimed write that cannot share the next time goes right below it", async () => {
  const queue = new MutationQueue(
    fixedStore([
      { id: "a", change: change("a"), status: "pending", queuedAt: 1000 },
      { id: "z", change: change("z"), status: "pending", createdAt: 2000 },
      { id: "b", change: change("b"), status: "pending", queuedAt: 2000 },
    ]),
  );
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, 1999, undefined, 1999);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "x", "z", "b"]);
});

test("a stored outcome from an earlier backend is not saved after a newer read", async () => {
  let stored: PendingMutation[] = [];
  const first: MutationQueuePersistence = {
    loadAll: async () => [{ id: "s", change: change("s"), status: "failed", queuedAt: 5 }],
    saveAll: async () => {},
  };
  const second: MutationQueuePersistence = {
    loadAll: async () => [{ id: "s", change: change("s"), status: "pending", queuedAt: 5 }],
    saveAll: async (all) => {
      stored = all.map((m) => ({ ...m }));
    },
  };
  const queue = new MutationQueue(first);
  queue.mirror([{ id: "s", change: change("s"), status: "pending", queuedAt: 5 }]);
  await queue.hydrate();
  await queue.detachPersistence();
  queue.attachPersistence(second);
  expect(await queue.hydrate()).toEqual([]);
  queue.add(change("next"));
  await queue.saved();
  expect(stored.find((m) => m.id === "s")!.status).toBe("pending");
});

test("the untimed writes that can share the next time stay after live writes", async () => {
  const t = 1_800_000_000_000;
  const queue = new MutationQueue(
    fixedStore([
      { id: "a", change: change("a"), status: "pending", queuedAt: t - 10 },
      ...["z", "b", "c", "d", "e", "f"].map((id) => ({ id, change: change(id), status: "pending" as const, createdAt: t })),
      { id: "g", change: change("g"), status: "pending", queuedAt: t },
    ]),
  );
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, t, undefined, t - 0.001);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "x", "z", "b", "c", "d", "e", "f", "g"]);
});

test("untimed writes use the times between their neighbours", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  const u = 2 ** -12;
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: t });
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending" });
  disk.stored.set("y", { id: "y", change: change("y"), status: "pending" });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", queuedAt: t + 2 * u });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "z", "y", "b"]);
});

test("the queue reports which entries came from the stored queue", async () => {
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  const store: MutationQueuePersistence = {
    loadAll: async () => {
      await gate;
      return [{ id: "s", change: change("s"), status: "pending", queuedAt: 1 }];
    },
    saveAll: async () => {},
    saveChanges: async () => {},
  };
  const queue = new MutationQueue(store);
  const reading = queue.hydrate();
  queue.add({ ...change("f"), op_id: "f" }, undefined, undefined, undefined, 2, undefined, 2);
  release();
  await reading;
  expect(queue.fromStoredQueue("s")).toBe(true);
  expect(queue.fromStoredQueue("f")).toBe(false);
});

test("a mirror read marks every entry it returned as from the stored queue", async () => {
  const queue = new MutationQueue(fixedStore([]));
  await queue.hydrate();
  queue.add({ ...change("s"), op_id: "s" }, undefined, undefined, undefined, 1, undefined, 1);
  await queue.detachPersistence();
  queue.mirror([{ id: "s", change: change("s"), status: "pending", queuedAt: 1 }]);
  expect(queue.fromStoredQueue("s")).toBe(true);
});

test("untimed writes with increasing ids share a time between their neighbours", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", queuedAt: t });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending" });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending" });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: t + 2 ** -11 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["z", "b", "c", "a"]);
});

test("a legacy run takes a lower free time when the highest one is taken", async () => {
  const disk = mapStore();
  const u = Number.EPSILON;
  disk.stored.set("e", { id: "e", change: change("e"), status: "pending", queuedAt: 1 });
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending" });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending" });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending" });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 1 + 3 * u });
  disk.stored.set("aa", { id: "aa", change: change("aa"), status: "pending", queuedAt: 1 + 2 * u });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const ids = queue.pending().map((m) => m.id);
  expect(ids.indexOf("z")).toBeLessThan(ids.indexOf("b"));
  expect(ids.indexOf("b")).toBeLessThan(ids.indexOf("c"));
  expect(ids.indexOf("c")).toBeLessThan(ids.indexOf("a"));
});

test("a legacy run goes before the earliest later stored time", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", createdAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", createdAt: 1000 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1001 });
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "d", "c"]);
});

test("legacy entries share a time when op id order keeps them before a later stored entry", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", createdAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", createdAt: 1000 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1001 });
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "d", "c"]);
});

test("a legacy run keeps its shared times when the rest is fitted below the next entry", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", createdAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", createdAt: 1000 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", createdAt: 2000 });
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 2000 });
  const queue = new MutationQueue(disk.store);
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, 1000, undefined, 1000);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "b", "x", "c", "d"]);
});

test("a legacy entry goes before a later stored entry with an earlier time", async () => {
  const disk = mapStore();
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", createdAt: 1000 });
  disk.stored.set("x", { id: "x", change: change("x"), status: "pending", queuedAt: 1001 });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["z", "a", "x"]);
});

test("a legacy run that cannot go before a later stored time goes before the next entry", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending" });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1500 });
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 500 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["d", "a", "b", "c"]);
});

test("legacy entries share times in a small gap instead of moving the run", async () => {
  const disk = mapStore();
  const e = Number.EPSILON;
  disk.stored.set("p", { id: "p", change: change("p"), status: "pending", queuedAt: 1 });
  for (const id of ["b", "c", "y", "z"]) {
    disk.stored.set(id, { id, change: change(id), status: "pending", createdAt: 1 });
  }
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 1 + 2 * e });
  disk.stored.set("e", { id: "e", change: change("e"), status: "pending", queuedAt: 3 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["p", "b", "c", "y", "z", "d", "e"]);
});

test("legacy placement keeps its rules on random stored queues", async () => {
  // A small seeded generator, so a failure reproduces.
  let seed = 12345;
  const random = () => {
    seed = (seed * 1103515245 + 12345) % 2 ** 31;
    return seed / 2 ** 31;
  };
  const e = Number.EPSILON;
  const times = [-3, -Number.MIN_VALUE, 0, 1, 1 + e, 1 + 2 * e, 2, 3, 3.001, 1000];
  for (let round = 0; round < 300; round++) {
    const disk = mapStore();
    const n = 2 + Math.floor(random() * 7);
    const stored: PendingMutation[] = [];
    for (let k = 0; k < n; k++) {
      const id = String.fromCharCode(97 + Math.floor(random() * 26)) + k;
      const timed = random() < 0.5;
      const at = times[Math.floor(random() * times.length)]!;
      const m: PendingMutation = timed
        ? { id, change: change(id), status: "pending", queuedAt: at }
        : { id, change: change(id), status: "pending", createdAt: at };
      stored.push(m);
      disk.stored.set(id, m);
    }
    // A tab that already holds some of the entries, with any times,
    // gives every entry the times a new tab gives it.
    const holding = new MutationQueue(fixedStore(stored.map((m) => ({ ...m }))));
    for (const m of stored) {
      if (random() >= 0.5) continue;
      const at = times[Math.floor(random() * times.length)]!;
      holding.add({ ...m.change, op_id: m.id }, undefined, undefined, undefined, at, undefined, at);
    }
    await holding.hydrate();
    const queue = new MutationQueue(disk.store);
    await queue.hydrate();
    await queue.saved();
    expect(holding.pending().map((m) => [m.id, m.queuedAt])).toEqual(queue.pending().map((m) => [m.id, m.queuedAt]));
    const placed = new Map(queue.pending().map((m) => [m.id, m.queuedAt!]));
    const position = new Map(queue.pending().map((m, i) => [m.id, i]));
    for (const [k, m] of stored.entries()) {
      const at = placed.get(m.id)!;
      expect(Number.isFinite(at)).toBe(true);
      if (m.queuedAt !== undefined) {
        expect(at).toBe(m.queuedAt);
        continue;
      }
      // An untimed entry goes after every entry stored before it, and
      // after the later entries queued before it was created.
      for (const before of stored.slice(0, k)) {
        expect(position.get(before.id)!).toBeLessThan(position.get(m.id)!);
      }
      for (const later of stored.slice(k + 1)) {
        if (later.queuedAt !== undefined && m.createdAt !== undefined && later.queuedAt < m.createdAt) {
          expect(position.get(later.id)!).toBeLessThan(position.get(m.id)!);
        }
      }
    }
    // Read again: the saved times give the same queue.
    const again = new MutationQueue(disk.store);
    await again.hydrate();
    expect(again.pending().map((m) => [m.id, m.queuedAt])).toEqual(queue.pending().map((m) => [m.id, m.queuedAt]));
  }
});

test("a legacy entry keeps a creation time just after the entry before it", async () => {
  const t = 1_800_000_000_000;
  const u = 2 ** -12;
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  const store: MutationQueuePersistence = {
    loadAll: async () => {
      await gate;
      return [
        { id: "z", change: change("z"), status: "pending", queuedAt: t - u },
        { id: "a", change: change("a"), status: "pending", createdAt: t },
      ];
    },
    saveAll: async () => {},
    saveChanges: async () => {},
  };
  const queue = new MutationQueue(store);
  const reading = queue.hydrate();
  // Made during the read: held here, not in the stored queue.
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, t + u, undefined, t + u);
  release();
  await reading;
  expect(queue.pending().map((m) => m.id)).toEqual(["z", "a", "x"]);
});

test("stored entries a legacy entry goes after at its lowest time do not bound it", async () => {
  const queue = new MutationQueue(
    fixedStore([
      { id: "b", change: change("b"), status: "pending", createdAt: 1000 },
      { id: "c", change: change("c"), status: "pending", createdAt: 10 },
      { id: "a", change: change("a"), status: "pending", queuedAt: 20 },
    ]),
  );
  const reading = queue.hydrate();
  // Made during the read: held here, not in the stored queue.
  queue.add({ ...change("x"), op_id: "x" }, undefined, undefined, undefined, 500, undefined, 500);
  await reading;
  // `b` was created after `a` was queued, so `b` and `c` go after `a`;
  // nothing then keeps them below 1000.
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "x", "b", "c"]);
});

test("a legacy entry takes its lowest time when no time up to its bound is free", async () => {
  const t = 1_800_000_000_000;
  const queue = new MutationQueue(
    fixedStore([
      { id: "p", change: change("p"), status: "pending", queuedAt: t },
      { id: "c", change: change("c"), status: "pending", createdAt: t },
      { id: "a", change: change("a"), status: "pending", queuedAt: nextUpOf(t) },
      { id: "b", change: change("b"), status: "pending", queuedAt: nextUpOf(nextUpOf(t)) },
    ]),
  );
  await queue.hydrate();
  // `c` cannot go before `a` (op id order at `a`'s time); it goes before `b`.
  expect(queue.pending().map((m) => m.id)).toEqual(["p", "a", "c", "b"]);
});

test("mirroring a long stored queue stays fast when a held entry sorts last", () => {
  const queue = new MutationQueue();
  // Held, with the highest op id at the time every stored entry has.
  queue.add({ ...change("zz"), op_id: "zz" }, undefined, undefined, undefined, 5, undefined, 5);
  const stored: PendingMutation[] = Array.from({ length: 8000 }, (_, i) => ({
    id: `m${String(i).padStart(5, "0")}`,
    change: change(`m${i}`),
    status: "pending",
    queuedAt: 5,
  }));
  const started = performance.now();
  queue.mirror(stored);
  expect(performance.now() - started).toBeLessThan(200);
  expect(queue.pending().at(-1)!.id).toBe("zz");
  expect(queue.pending()[0]!.id).toBe("m00000");
});

test("a run of legacy entries leaves room for a later run under the same bound", async () => {
  const queue = new MutationQueue(
    fixedStore([
      { id: "z", change: change("z"), status: "pending", createdAt: 1000 },
      { id: "p", change: change("p"), status: "pending", queuedAt: 900 },
      { id: "y", change: change("y"), status: "pending", createdAt: 1000 },
      { id: "b", change: change("b"), status: "pending", queuedAt: 1000 },
    ]),
  );
  await queue.hydrate();
  // `z` and `y` go after `p` (queued before they were created) and before `b`.
  expect(queue.pending().map((m) => m.id)).toEqual(["p", "z", "y", "b"]);
});

test("queue times stop at the highest valid time, and the queue reads back in its order", async () => {
  const disk = mapStore();
  disk.stored.set("zz", { id: "zz", change: change("zz"), status: "pending", queuedAt: 2 ** 52 - 2 });
  // Read back in op id order, as IndexedDB does.
  const byId: MutationQueuePersistence = {
    ...disk.store,
    loadAll: async () => [...disk.stored.values()].sort((a, b) => (a.id < b.id ? -1 : 1)).map((m) => ({ ...m })),
  };
  const queue = new MutationQueue(byId);
  await queue.hydrate();
  for (let k = 0; k < 6; k++) queue.add(change(`w${k}`));
  await queue.saved();
  for (const m of queue.pending()) expect(m.queuedAt! <= 2 ** 52).toBe(true);
  const again = new MutationQueue(byId);
  await again.hydrate();
  expect(again.pending().map((m) => m.id)).toEqual(queue.pending().map((m) => m.id));
  expect(queue.pending()[0]!.id).toBe("zz");
});

test("at the bound, writes stay in the order they were made when the clock moves back", async () => {
  const queue = new MutationQueue(fixedStore([{ id: "x", change: change("x"), status: "pending", queuedAt: KEEP - 1 }]));
  await queue.hydrate();
  // Without an op id: the queue makes one.
  const fresh = (id: string) => ({ entity: "Todo", row_id: id, kind: "update" as const, data: { id } });
  const now = Date.now();
  const clock = spyOn(Date, "now");
  try {
    clock.mockReturnValue(now);
    const first = queue.add(fresh("first"));
    const second = queue.add(fresh("second"));
    clock.mockReturnValue(now - 1);
    const third = queue.add(fresh("third"));
    expect(queue.pending().map((m) => m.queuedAt)).toEqual([KEEP - 1, KEEP - 0.5, KEEP, KEEP]);
    expect(queue.pending().map((m) => m.id)).toEqual(["x", first, second, third]);
  } finally {
    clock.mockRestore();
  }
});

test("legacy entries get no time above the bound", async () => {
  const disk = mapStore();
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", queuedAt: KEEP });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending" });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const w = queue.add({ entity: "Todo", row_id: "w", kind: "update", data: { id: "w" } });
  await queue.saved();
  // At the bound, entries go in op id order.
  expect(queue.pending().map((m) => [m.id, m.queuedAt])).toEqual([
    ["a", KEEP],
    ["b", KEEP],
    [w, KEEP],
  ]);
  disk.stored.delete("b");
  const again = new MutationQueue(disk.store);
  await again.hydrate();
  expect(again.pending().map((m) => m.id)).toEqual(["a", w]);
});

test("legacy entries that reach the bound keep the bounds of the entries before them", async () => {
  const H = 2 ** 52;
  const disk = mapStore();
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", createdAt: 1000 });
  disk.stored.set("y", { id: "y", change: change("y"), status: "pending", createdAt: H });
  disk.stored.set("x", { id: "x", change: change("x"), status: "pending" });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1000 });
  disk.stored.set("zz", { id: "zz", change: change("zz"), status: "pending", queuedAt: H - 0.5 });
  disk.stored.set("xy", { id: "xy", change: change("xy"), status: "pending", queuedAt: H });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  const ids = queue.pending().map((m) => m.id);
  // `z` goes before `c`, queued from its creation time on.
  expect(ids.indexOf("z")).toBeLessThan(ids.indexOf("c"));
  expect(queue.pending().every((m) => m.queuedAt! <= H)).toBe(true);
});

test("a tab that holds a stored entry places legacy entries as a new tab does", async () => {
  const stored = (): PendingMutation[] => [
    { id: "a", change: change("a"), status: "pending", createdAt: 12 },
    { id: "b", change: change("b"), status: "pending", queuedAt: 10 },
    { id: "c", change: change("c"), status: "pending", queuedAt: 5 },
  ];
  const fresh = new MutationQueue(fixedStore(stored()));
  await fresh.hydrate();
  const holding = new MutationQueue(fixedStore(stored()));
  holding.add({ ...change("c"), op_id: "c" }, undefined, undefined, undefined, 5, undefined, 5);
  await holding.hydrate();
  expect(holding.pending().map((m) => [m.id, m.queuedAt])).toEqual(fresh.pending().map((m) => [m.id, m.queuedAt]));
  // `a` was created after `b` and `c` were queued.
  expect(fresh.pending().map((m) => m.id)).toEqual(["c", "b", "a"]);
});

test("a legacy entry stays after a stored entry queued before it was created when a later one has an earlier bound", async () => {
  const disk = mapStore();
  disk.stored.set("p", { id: "p", change: change("p"), status: "pending", queuedAt: 6 });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", createdAt: 20 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", createdAt: 10 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 5 });
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 15 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["c", "p", "d", "a", "b"]);
});

test("a legacy entry shares its floor's time when op id order puts it after the entries there", async () => {
  const disk = mapStore();
  const t = 1_800_000_000_000;
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", createdAt: t });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", queuedAt: t });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: nextDownOf(t) });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  // `a` was queued before `z` was created; `z` stays before `b`.
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "z", "b"]);
});

test("a legacy entry takes a place inside a group of tied stored entries", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 1000 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending" });
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  // `b` sorts before `c` at 1000; `c` stays before `d`.
  expect(queue.pending().map((m) => [m.id, m.queuedAt])).toEqual([
    ["a", 1000],
    ["b", 1000],
    ["c", 1000],
    ["d", 1000],
  ]);
});

test("a legacy entry goes before a later stored entry at time zero or below", async () => {
  for (const at of [0, -5]) {
    const disk = mapStore();
    disk.stored.set("z", { id: "z", change: change("z"), status: "pending" });
    disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: at });
    const queue = new MutationQueue(disk.store);
    await queue.hydrate();
    expect(queue.pending().map((m) => m.id)).toEqual(["z", "a"]);
  }
});

test("a legacy entry above an earlier entry's floor still goes before the later entries it can", async () => {
  const disk = mapStore();
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", createdAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", createdAt: 10 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1000 });
  disk.stored.set("x", { id: "x", change: change("x"), status: "pending", queuedAt: 20 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  // `x` was queued before `z` was created; `b` shares 1000 with `c`.
  expect(queue.pending().map((m) => m.id)).toEqual(["x", "z", "b", "c"]);
});

test("a legacy entry that cannot meet its bound leaves the bounds of the entries before it", async () => {
  const disk = mapStore();
  disk.stored.set("z", { id: "z", change: change("z"), status: "pending", createdAt: 1000 });
  disk.stored.set("y", { id: "y", change: change("y"), status: "pending", createdAt: 2000 });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 2000 });
  disk.stored.set("zz", { id: "zz", change: change("zz"), status: "pending", queuedAt: nextDownOf(2000) });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1000 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["z", "c", "zz", "a", "y"]);
});

test("a tab that holds an entry stored without a time gives every entry the times a new tab does", async () => {
  const stored = (): PendingMutation[] => [
    { id: "z", change: change("z"), status: "pending", createdAt: 10 },
    { id: "b", change: change("b"), status: "pending", queuedAt: 20 },
    { id: "a", change: change("a"), status: "pending", createdAt: 9 },
  ];
  const fresh = new MutationQueue(fixedStore(stored()));
  await fresh.hydrate();
  const holding = new MutationQueue(fixedStore(stored()));
  holding.add({ ...change("a"), op_id: "a" }, undefined, undefined, undefined, 9, undefined, 10);
  await holding.hydrate();
  expect(holding.pending().map((m) => [m.id, m.queuedAt])).toEqual(fresh.pending().map((m) => [m.id, m.queuedAt]));
});

test("a legacy entry goes after later stored entries queued before it was created", async () => {
  const disk = mapStore();
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 1000 });
  disk.stored.set("b", { id: "b", change: change("b"), status: "pending", createdAt: 2000 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 1500 });
  disk.stored.set("d", { id: "d", change: change("d"), status: "pending", queuedAt: 2500 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => [m.id, m.queuedAt])).toEqual([
    ["a", 1000],
    ["c", 1500],
    ["b", 2000],
    ["d", 2500],
  ]);
});

test("legacy placement stays fast next to long runs of taken times", async () => {
  const t = 1_800_000_000_000;
  const pad = (k: number) => String(k).padStart(5, "0");
  // Untimed entries created at t, then stored entries on the doubles from t up.
  const above = mapStore();
  for (let k = 0; k < 2000; k++) above.stored.set(`z${pad(k)}`, { id: `z${pad(k)}`, change: change(`z${k}`), status: "pending", createdAt: t });
  let up = t;
  for (let k = 0; k < 2000; k++) {
    above.stored.set(`a${pad(k)}`, { id: `a${pad(k)}`, change: change(`a${k}`), status: "pending", queuedAt: up });
    up = -nextDownOf(-up);
  }
  // Untimed and timed entries alternating at t, then stored entries on the doubles below t.
  const below = mapStore();
  for (let k = 0; k < 2000; k++) {
    below.stored.set(`z${pad(k)}`, { id: `z${pad(k)}`, change: change(`z${k}`), status: "pending" });
    below.stored.set(`a${pad(k)}`, { id: `a${pad(k)}`, change: change(`a${k}`), status: "pending", queuedAt: t });
  }
  let down = t;
  for (let k = 0; k < 2000; k++) {
    down = nextDownOf(down);
    below.stored.set(`b${pad(k)}`, { id: `b${pad(k)}`, change: change(`b${k}`), status: "pending", queuedAt: down });
  }
  // Untimed entries created at t, each followed by a timed entry before
  // t, then stored entries with lower ids on the doubles from t down.
  const across = mapStore();
  for (let k = 0; k < 1000; k++) {
    across.stored.set(`z${pad(k)}`, { id: `z${pad(k)}`, change: change(`z${k}`), status: "pending", createdAt: t });
    across.stored.set(`y${pad(k)}`, { id: `y${pad(k)}`, change: change(`y${k}`), status: "pending", queuedAt: t - 1000 });
  }
  let from = t;
  for (let k = 0; k < 1000; k++) {
    across.stored.set(`a${pad(k)}`, { id: `a${pad(k)}`, change: change(`a${k}`), status: "pending", queuedAt: from });
    from = nextDownOf(from);
  }
  for (const disk of [above, below, across]) {
    const started = performance.now();
    await new MutationQueue(disk.store).hydrate();
    expect(performance.now() - started).toBeLessThan(200);
  }
});

test("a legacy entry that cannot go before an entry queued at its creation time goes before the entries after it", async () => {
  const disk = mapStore();
  // `g` cannot go before `a` (queued at its creation time) after `p`. It
  // goes before `c`, `k` and `q`, queued after it was created.
  disk.stored.set("p", { id: "p", change: change("p"), status: "pending", queuedAt: 25 });
  disk.stored.set("g", { id: "g", change: change("g"), status: "pending", createdAt: 20 });
  disk.stored.set("q", { id: "q", change: change("q"), status: "pending", queuedAt: 100 });
  disk.stored.set("a", { id: "a", change: change("a"), status: "pending", queuedAt: 20 });
  disk.stored.set("c", { id: "c", change: change("c"), status: "pending", queuedAt: 25 + 0.001 });
  disk.stored.set("k", { id: "k", change: change("k"), status: "pending", queuedAt: 40 });
  const queue = new MutationQueue(disk.store);
  await queue.hydrate();
  expect(queue.pending().map((m) => m.id)).toEqual(["a", "p", "g", "c", "k", "q"]);
});
