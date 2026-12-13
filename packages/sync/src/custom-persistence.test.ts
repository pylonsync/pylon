// Pluggable replica persistence (SyncEngineConfig.persistence).
//
// Non-browser hosts (React Native, Tauri) have no IndexedDB — before this
// config existed their replica was memory-only and a cold offline launch
// rendered an empty store. These tests drive the engine with a MEMORY
// adapter and prove:
//
//   1. A cached replica hydrates the store on start() with the network
//      DOWN — the offline-gym cold start.
//   2. Applied changes flow through the adapter (saveRow), so the next
//      cold start has them.

import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  SyncEngine,
  type MutationQueuePersistence,
  type PendingMutation,
  type ReplicaPersistence,
  type Row,
  type SyncCursor,
} from "./index";

class MemoryPersistence implements ReplicaPersistence {
  entities = new Map<string, Map<string, Row>>();
  cursor: SyncCursor | null = null;
  identity: string | null | undefined = undefined;
  savedRows: Array<[string, string]> = [];

  async open(): Promise<void> {}
  async loadSnapshot() {
    const entities: Record<string, Row[]> = {};
    for (const [e, rows] of this.entities) entities[e] = [...rows.values()];
    return {
      entities,
      cursor: this.cursor,
      hadCache: this.entities.size > 0 || this.cursor != null,
    };
  }
  async loadIdentity() {
    return this.identity;
  }
  async saveIdentity(userId: string | null) {
    this.identity = userId;
    return true;
  }
  async saveCursor(cursor: SyncCursor) {
    this.cursor = cursor;
    return true;
  }
  async saveRow(entity: string, id: string, data: Row) {
    let m = this.entities.get(entity);
    if (!m) {
      m = new Map();
      this.entities.set(entity, m);
    }
    m.set(id, data);
    this.savedRows.push([entity, id]);
    return true;
  }
  async deleteRow(entity: string, id: string) {
    this.entities.get(entity)?.delete(id);
    return true;
  }
  async clear() {
    this.entities.clear();
    this.cursor = null;
    return true;
  }
}

/** An adapter that also stores queued writes. */
class MemoryPersistenceWithQueue extends MemoryPersistence {
  queued: PendingMutation[] = [];

  mutationPersistence(): MutationQueuePersistence {
    return {
      saveAll: async (mutations) => {
        this.queued = mutations.map((m) => ({ ...m }));
      },
      loadAll: async () => this.queued.map((m) => ({ ...m })),
    };
  }
}

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

function offlineFetch(): typeof fetch {
  return (() =>
    Promise.reject(new TypeError("network down"))) as unknown as typeof fetch;
}

function makeEngine(persistence: ReplicaPersistence): SyncEngine {
  return new SyncEngine({
    baseUrl: "http://sync-test.invalid",
    transport: "poll",
    persistence,
    appName: "custom-persistence-test",
  });
}

let engine: SyncEngine | null = null;
beforeEach(() => {
  engine = null;
});
afterEach(async () => {
  await engine?.stop();
});

test("cold OFFLINE start hydrates the store from a custom adapter", async () => {
  const mem = new MemoryPersistence();
  mem.identity = "user-1";
  mem.cursor = { last_seq: 42 };
  mem.entities.set(
    "Workout",
    new Map([
      ["w1", { id: "w1", title: "Cached Leg Day", ownerId: "user-1" }],
      ["w2", { id: "w2", title: "Cached Push Day", ownerId: "user-1" }],
    ]),
  );

  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();

  const rows = engine.store.list("Workout");
  expect(rows.length).toBe(2);
  expect(rows.map((r) => r.title).sort()).toEqual([
    "Cached Leg Day",
    "Cached Push Day",
  ]);
});

test("applied changes persist through the adapter", async () => {
  const mem = new MemoryPersistence();
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();

  await engine.store.applyChangesAsync([
    {
      kind: "insert",
      entity: "Workout",
      row_id: "w9",
      seq: 1,
      data: { id: "w9", title: "New Session" },
      timestamp: "",
    },
  ]);
  // Adapter writes settle on the applyChanges await (the engine passes
  // each change through persistChange → saveRow).
  expect(mem.savedRows.some(([e, id]) => e === "Workout" && id === "w9")).toBe(true);

  // ...and the NEXT engine (fresh memory) sees it on a cold offline start.
  await engine.stop();
  engine = makeEngine(mem);
  await engine.start();
  expect(engine.store.list("Workout").some((r) => r.id === "w9")).toBe(true);
});

test("queued writes survive a restart through the adapter", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  await engine.insert("Workout", { title: "Offline Session" });
  expect(engine.pendingCount()).toBe(1);
  expect(mem.queued.length).toBe(1);

  // The OS kills the app; the next launch is offline too.
  await engine.stop();
  engine = makeEngine(mem);
  await engine.start();
  expect(engine.pendingCount()).toBe(1);
  expect(engine.store.list("Workout").some((r) => r.title === "Offline Session")).toBe(true);
});

test("an offline write resolves only after the queue is on disk", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  const inner = mem.mutationPersistence();
  let saving: (() => void) | null = null;
  let slow = false;
  mem.mutationPersistence = () => ({
    loadAll: inner.loadAll,
    saveAll: async (mutations) => {
      // The disk is slow once the engine has started.
      if (slow) await new Promise<void>((r) => {
        saving = r;
      });
      await inner.saveAll(mutations);
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  slow = true;
  let resolved = false;
  const write = engine.insert("Workout", { title: "Offline Session" }).then(() => {
    resolved = true;
  });
  for (let i = 0; i < 50 && !saving; i++) await new Promise((r) => setTimeout(r, 10));
  // Long enough for the offline push to fail and settle the write.
  await new Promise((r) => setTimeout(r, 300));
  expect(resolved).toBe(false);
  expect(mem.queued.length).toBe(0);
  saving!();
  await write;
  expect(mem.queued.length).toBe(1);
});

test("a follower's write resolves only after the queue is on disk", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  const inner = mem.mutationPersistence();
  let saving: (() => void) | null = null;
  let slow = false;
  mem.mutationPersistence = () => ({
    loadAll: inner.loadAll,
    saveAll: async (mutations) => {
      if (slow) await new Promise<void>((r) => {
        saving = r;
      });
      await inner.saveAll(mutations);
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  // Another tab leads; this one forwards its writes.
  const internals = engine as unknown as {
    isMultiTabLeader: boolean;
    mutations: { pending(): PendingMutation[]; settleQueued(id: string): void };
  };
  internals.isMultiTabLeader = false;
  slow = true;
  let resolved = false;
  const write = engine.insert("Workout", { title: "From a follower" }).then(() => {
    resolved = true;
  });
  for (let i = 0; i < 50 && !saving; i++) await new Promise((r) => setTimeout(r, 10));
  // The leader reports the write as queued.
  internals.mutations.settleQueued(internals.mutations.pending()[0]!.id);
  await new Promise((r) => setTimeout(r, 50));
  expect(resolved).toBe(false);
  saving!();
  await write;
  expect(mem.queued.length).toBe(1);
});

test("a write made while the replica opens is saved", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  let opened!: () => void;
  mem.open = () => new Promise<void>((r) => {
    opened = r;
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  const starting = engine.start();
  let resolved = false;
  const write = engine.insert("Workout", { title: "Before the disk opened" }).then(() => {
    resolved = true;
  });
  await new Promise((r) => setTimeout(r, 50));
  expect(resolved).toBe(false);
  opened();
  await starting;
  await write;
  expect(mem.queued.length).toBe(1);
});

test("a restart reads the stored queue before it retries a failed save", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  const inner = mem.mutationPersistence();
  let failNext = false;
  mem.mutationPersistence = () => ({
    loadAll: inner.loadAll,
    saveAll: async (mutations) => {
      if (failNext) {
        failNext = false;
        await new Promise((r) => setTimeout(r, 30));
        throw new Error("disk busy");
      }
      await inner.saveAll(mutations);
    },
  });
  globalThis.fetch = offlineFetch();
  const first = makeEngine(mem);
  await first.start();
  failNext = true;
  const lost = first.insert("Workout", { title: "Not saved" }).catch(() => {});
  await new Promise((r) => setTimeout(r, 5));
  await first.stop();
  await lost;
  // Another engine stores a write while the first is stopped.
  engine = makeEngine(mem);
  await engine.start();
  await engine.insert("Workout", { title: "Other engine" });
  await engine.stop();
  engine = null;
  expect(mem.queued.length).toBe(1);
  // The first engine starts again.
  await first.start();
  await new Promise((r) => setTimeout(r, 50));
  await first.stop();
  expect(mem.queued.length).toBe(2);
});

test("queued writes are shown again in the order they are sent", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.entities.set("Workout", new Map([["w1", { id: "w1", title: "server" }]]));
  const update = (id: string, title: string, createdAt: number, queuedAt: number) => ({
    id,
    change: { op_id: id, entity: "Workout", row_id: "w1", kind: "update" as const, data: { title } },
    status: "pending" as const,
    createdAt,
    queuedAt,
  });
  // A retry of an older write, queued after a newer one.
  mem.queued = [update("newer", "newer", 5, 5), update("retry", "retry", 1, 10)];
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  expect(engine.store.get("Workout", "w1")?.title).toBe("retry");
});

test("a restart undoes a write another tab saw rejected", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const id = await engine.insert("Workout", { title: "Rejected" });
  await engine.stop();
  mem.queued = mem.queued.map((m) => ({ ...m, status: "failed", error: "denied" }));
  await engine.start();
  expect(engine.store.get("Workout", id)).toBeNull();
});
