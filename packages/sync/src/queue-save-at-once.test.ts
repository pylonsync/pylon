import "fake-indexeddb/auto";
// A write is stored as early as possible. On an ordered backend
// (IndexedDB), a change starts its save at the end of the task that made
// it, also while an earlier save runs: a page that closes during that save
// still stores the change. A hidden page and an app that goes to the
// background store the queue at once, without waiting for a save retry.

import { afterEach, expect, test } from "bun:test";
import { MutationQueue, QueueWriterChangedError, type MutationQueuePersistence, type PendingMutation } from "./mutation-queue";
import { IndexedDBMutationPersistence, IndexedDBPersistence } from "./persistence";
import { createTestEnv, type TestEnv } from "./test-harness";

function change(id: string) {
  return { op_id: id, entity: "A", row_id: id, kind: "delete" as const };
}

/** The end of the current task's microtasks. */
const endOfTask = () => new Promise<void>((resolve) => queueMicrotask(() => queueMicrotask(resolve)));
const nextTask = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

/** A backend whose saves wait until the test ends them. */
function heldStore(ordered: boolean) {
  const calls: string[][] = [];
  const finish: Array<() => void> = [];
  const store: MutationQueuePersistence = {
    ordered,
    loadAll: async () => [],
    saveAll: async () => {},
    saveChanges: (upserts) => {
      calls.push(upserts.map((m) => m.id));
      return new Promise<void>((resolve) => finish.push(resolve));
    },
  };
  return { store, calls, finish };
}

test("on an ordered backend a change is saved while an earlier save runs", async () => {
  const { store, calls, finish } = heldStore(true);
  const queue = new MutationQueue(store);
  await queue.hydrate();
  queue.add(change("a"));
  await nextTask();
  expect(calls).toEqual([["a"]]);
  // The first save still runs. The page could close now.
  queue.add(change("b"));
  await endOfTask();
  // "a" is in the save that runs at the same count; only "b" is new.
  expect(calls).toEqual([["a"], ["b"]]);
  let saved = false;
  void queue.saved().then(() => (saved = true));
  finish[0]();
  await nextTask();
  expect(saved).toBe(false);
  finish[1]();
  await nextTask();
  expect(saved).toBe(true);
});

test("the changes of one task share a save", async () => {
  const { store, calls } = heldStore(true);
  const queue = new MutationQueue(store);
  await queue.hydrate();
  for (const id of ["a", "b", "c"]) queue.add(change(id));
  await endOfTask();
  expect(calls).toEqual([["a", "b", "c"]]);
});

test("a backend that does not order its writes still saves one at a time", async () => {
  const { store, calls, finish } = heldStore(false);
  const queue = new MutationQueue(store);
  await queue.hydrate();
  queue.add(change("a"));
  await nextTask();
  queue.add(change("b"));
  await nextTask();
  expect(calls).toEqual([["a"]]);
  finish[0]();
  await nextTask();
  expect(calls).toEqual([["a"], ["b"]]);
});

test("IndexedDB keeps the newest state when saves overlap", async () => {
  const replica = new IndexedDBPersistence(`save-at-once-${crypto.randomUUID()}`);
  await replica.open();
  const persistence = new IndexedDBMutationPersistence(replica);
  const queue = new MutationQueue(persistence);
  await queue.hydrate();
  const id = queue.add({ entity: "A", row_id: "1", kind: "delete" });
  await endOfTask();
  // The first save is open; the write is applied in a later task.
  queue.markApplied(id);
  await queue.saved();
  const stored = await persistence.loadAll();
  expect(stored.map((m) => m.status)).toEqual(["applied"]);
});

function entry(id: string): PendingMutation {
  return { id, change: change(id), status: "pending" };
}

/** Counts the puts and deletes sent to any object store. */
function countWrites() {
  const proto = globalThis.IDBObjectStore.prototype;
  const put = proto.put;
  const del = proto.delete;
  const sent = { puts: 0, deletes: 0 };
  proto.put = function (...args: Parameters<typeof put>) {
    if (this.name === "pendingMutations") sent.puts++;
    return put.apply(this, args);
  };
  proto.delete = function (...args: Parameters<typeof del>) {
    if (this.name === "pendingMutations") sent.deletes++;
    return del.apply(this, args);
  };
  return { sent, restore: () => ((proto.put = put), (proto.delete = del)) };
}

async function openDisk() {
  const replica = new IndexedDBPersistence(`writer-${crypto.randomUUID()}`);
  await replica.open();
  return replica;
}

test("IndexedDB sends a save's writes in the call's task, before the writer check answers", async () => {
  const persistence = new IndexedDBMutationPersistence(await openDisk());
  await persistence.claim();
  await persistence.saveChanges([entry("old")], []);
  const writes = countWrites();
  try {
    const save = persistence.saveChanges([entry("a"), entry("b")], ["old"]);
    // No event ran yet: the writes were sent with the check.
    expect(writes.sent).toEqual({ puts: 2, deletes: 1 });
    await save;
  } finally {
    writes.restore();
  }
  expect((await persistence.loadAll()).map((m) => m.id).sort()).toEqual(["a", "b"]);
});

test("a save from a tab that is no longer the writer changes nothing on disk", async () => {
  const disk = await openDisk();
  const first = new IndexedDBMutationPersistence(disk);
  await first.claim();
  await first.saveChanges([entry("a")], []);
  // Another tab takes the queue.
  await new IndexedDBMutationPersistence(disk).claim();
  const writes = countWrites();
  let error: unknown;
  try {
    await first.saveChanges([entry("late"), entry("a")], ["a"]).catch((e) => (error = e));
    // The writes were sent; the abort undid them.
    expect(writes.sent.puts).toBe(2);
  } finally {
    writes.restore();
  }
  expect(error).toBeInstanceOf(QueueWriterChangedError);
  expect((await first.loadAll()).map((m) => m.id)).toEqual(["a"]);
  expect((await first.loadAll())[0].status).toBe("pending");
});

test("saveNow retries a failed save at once", async () => {
  let fail = true;
  const calls: number[] = [];
  const queue = new MutationQueue({
    ordered: true,
    loadAll: async () => [],
    saveAll: async () => {},
    saveChanges: async () => {
      calls.push(Date.now());
      if (fail) {
        fail = false;
        throw new Error("disk busy");
      }
    },
  });
  await queue.hydrate();
  queue.add(change("a"));
  await queue.saved();
  expect(calls).toHaveLength(1);
  // The retry waits 1 s. The page hides now.
  queue.saveNow();
  await queue.saved();
  expect(calls).toHaveLength(2);
});

let env: TestEnv | null = null;
afterEach(async () => {
  if (env) await env.dispose();
  env = null;
});

test("enterBackground stores the write queue at once", async () => {
  env = await createTestEnv({ transport: "websocket" });
  env.signIn({ userId: "u1" });
  await env.engine.start();
  await env.flush();
  const mutations = (env.engine as unknown as { mutations: MutationQueue }).mutations;
  let saves = 0;
  const original = mutations.saveNow.bind(mutations);
  mutations.saveNow = () => {
    saves++;
    original();
  };
  await env.engine.enterBackground();
  expect(saves).toBe(1);
});

/** A backend whose saves wait until the test ends each one, with success
 *  or with an error. */
function settledStore() {
  const calls: string[][] = [];
  const settle: Array<(error?: Error) => void> = [];
  const store: MutationQueuePersistence = {
    ordered: true,
    loadAll: async () => [],
    saveAll: async () => {},
    saveChanges: (upserts, removed) => {
      calls.push([...upserts.map((m) => m.id), ...removed]);
      return new Promise<void>((resolve, reject) => settle.push((e) => (e ? reject(e) : resolve())));
    },
  };
  return { store, calls, settle };
}

test("a failed save is retried when a later overlapping save succeeds", async () => {
  const { store, calls, settle } = settledStore();
  const queue = new MutationQueue(store);
  await queue.hydrate();
  queue.add(change("a"));
  await nextTask();
  queue.add(change("b"));
  await nextTask();
  expect(calls).toEqual([["a"], ["b"]]);
  const stored = queue.storedAll(["a", "b"]);
  // The first save fails, then the second succeeds.
  settle[0](new Error("disk busy"));
  await nextTask();
  settle[1]();
  await nextTask();
  // The retry after 1 s saves "a" again.
  await new Promise((r) => setTimeout(r, 1100));
  expect(calls).toEqual([["a"], ["b"], ["a"]]);
  settle[2]();
  expect(await stored).toBe(true);
});

test("saved() waits for an earlier save when a later one fails first", async () => {
  const { store, settle } = settledStore();
  const queue = new MutationQueue(store);
  await queue.hydrate();
  queue.add(change("a"));
  await endOfTask();
  let saved = false;
  void queue.saved().then(() => (saved = true));
  await endOfTask();
  queue.add(change("b"));
  await endOfTask();
  expect(settle).toHaveLength(2);
  // The later save fails first. The earlier one has not finished.
  settle[1](new Error("DataCloneError"));
  await nextTask();
  expect(saved).toBe(false);
  settle[0]();
  await nextTask();
  expect(saved).toBe(true);
});

test("saved() waits for the save after a read that starts in the same task", async () => {
  const calls: string[][] = [];
  let finishRead!: () => void;
  const read = new Promise<void>((r) => (finishRead = r));
  const queue = new MutationQueue({
    ordered: true,
    loadAll: async () => {
      await read;
      return [];
    },
    saveAll: async () => {},
    saveChanges: async (upserts) => {
      calls.push(upserts.map((m) => m.id));
    },
  });
  queue.add(change("a"));
  let saved = false;
  void queue.saved().then(() => (saved = true));
  void queue.hydrate();
  await nextTask();
  expect(saved).toBe(false);
  finishRead();
  await nextTask();
  await nextTask();
  expect(calls).toEqual([["a"]]);
  expect(saved).toBe(true);
});

test("storedAll resolves when the entry leaves before its save starts", async () => {
  const { store, calls } = heldStore(true);
  const queue = new MutationQueue(store);
  await queue.hydrate();
  const id = queue.add({ entity: "A", row_id: "1", kind: "delete" });
  const stored = queue.storedAll([id]);
  queue.remove(id);
  await nextTask();
  // Never written, so nothing to save or delete.
  expect(calls).toEqual([]);
  expect(await stored).toBe(true);
});

test("a save that cannot be cloned from a tab that is no longer the writer reports the writer change", async () => {
  const disk = await openDisk();
  const first = new IndexedDBMutationPersistence(disk);
  await first.claim();
  await first.saveChanges([entry("a")], []);
  await new IndexedDBMutationPersistence(disk).claim();
  const bad = { ...entry("b"), change: { ...change("b"), data: { f: () => 1 } } } as unknown as PendingMutation;
  let error: unknown;
  await first.saveChanges([entry("c"), bad], []).catch((e) => (error = e));
  expect(error).toBeInstanceOf(QueueWriterChangedError);
  expect((await first.loadAll()).map((m) => m.id)).toEqual(["a"]);
});
