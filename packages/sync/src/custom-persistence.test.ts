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

type Hooks = {
  onDemote(): void;
  onMutationsQueued(opIds: string[]): void;
  onMutationsStored(opIds: string[]): void;
  onMutationsForwarded(ops: PendingMutation[]): void;
  onSessionCheckRequested(): void;
  onMutationsFailed(ops: { opId: string; error: string; code?: string; serverSeq?: number }[]): void;
};

function tabInternals(e: SyncEngine) {
  const internals = e as unknown as {
    multiTabHooks(): Hooks;
    broadcastToTabs(payload: unknown): void;
    takeQueueStorage(): Promise<void>;
    mutations: {
      add(change: PendingMutation["change"]): string;
      get(id: string): PendingMutation | undefined;
      markFailed(id: string, error: string, code?: string): void;
      pending(): PendingMutation[];
    };
  };
  const sent: Array<{ type: string; [key: string]: unknown }> = [];
  internals.broadcastToTabs = (payload) => {
    sent.push(payload as { type: string });
  };
  return {
    hooks: internals.multiTabHooks(),
    mutations: internals.mutations,
    sent,
    takeQueueStorage: () => internals.takeQueueStorage(),
  };
}

test("a follower's write resolves once the leader says it saved it", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  // Another tab leads now: it writes the stored queue.
  tab.hooks.onDemote();
  let resolved = false;
  const write = engine.insert("Workout", { title: "From a follower" }).then(() => {
    resolved = true;
  });
  for (let i = 0; i < 50 && !tab.sent.some((m) => m.type === "mutations"); i++) {
    await new Promise((r) => setTimeout(r, 10));
  }
  const id = tab.mutations.pending()[0]!.id;
  // The leader could not reach the server: the write stays queued.
  tab.hooks.onMutationsQueued([id]);
  await new Promise((r) => setTimeout(r, 50));
  expect(resolved).toBe(false);
  // A follower does not write the stored queue.
  expect(mem.queued).toHaveLength(0);
  tab.hooks.onMutationsStored([id]);
  await write;
  expect(mem.queued).toHaveLength(0);
});

test("a leader answers a forwarded write it holds as failed with the failure", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  const id = tab.mutations.add({ entity: "Workout", row_id: "w1", kind: "insert", data: { id: "w1" } });
  tab.mutations.markFailed(id, "denied", "POLICY_DENIED");
  // A follower that missed the failure sends the write again.
  tab.hooks.onMutationsForwarded([{ ...tab.mutations.get(id)!, status: "pending" }]);
  expect(tab.sent).toContainEqual({
    type: "mutations-failed",
    ops: [expect.objectContaining({ opId: id, error: "denied", code: "POLICY_DENIED" })],
  });
  expect(tab.mutations.get(id)?.status).toBe("failed");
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


test("a follower shows the writes waiting in the stored queue without saving them", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.queued = [
    {
      id: "op-offline",
      change: { entity: "Workout", row_id: "w-off", kind: "insert", data: { id: "w-off", title: "Offline" }, op_id: "op-offline" },
      status: "pending",
      owner: null,
      createdAt: 1,
      queuedAt: 1,
    },
  ];
  globalThis.fetch = offlineFetch();
  const leader = makeEngine(mem);
  await leader.start();
  let saves = 0;
  const inner = mem.mutationPersistence();
  const followerMem = Object.assign(Object.create(Object.getPrototypeOf(mem)), mem) as MemoryPersistenceWithQueue;
  followerMem.mutationPersistence = () => ({
    loadAll: () => inner.loadAll(),
    saveAll: async (rows) => {
      saves += 1;
      await inner.saveAll(rows);
    },
  });
  engine = makeEngine(followerMem);
  try {
    await engine.start();
    expect((engine as unknown as { isMultiTabLeader: boolean }).isMultiTabLeader).toBe(false);
    expect(engine.store.get("Workout", "w-off")).toMatchObject({ title: "Offline" });
    expect(engine.outbox().pending.map((m) => m.id)).toEqual(["op-offline"]);
    expect(saves).toBe(0);
  } finally {
    leader.stop();
  }
});

test("a follower does not forward the writes it copied from the stored queue", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.queued = [
    {
      id: "op-offline",
      change: { entity: "Workout", row_id: "w-off", kind: "insert", data: { id: "w-off" }, op_id: "op-offline" },
      status: "pending",
      owner: null,
      createdAt: 1,
      queuedAt: 1,
    },
  ];
  globalThis.fetch = offlineFetch();
  const leader = makeEngine(mem);
  await leader.start();
  const followerMem = Object.assign(Object.create(Object.getPrototypeOf(mem)), mem) as MemoryPersistenceWithQueue;
  engine = makeEngine(followerMem);
  try {
    await engine.start();
    const tab = tabInternals(engine);
    const mine = tab.mutations.add({ entity: "Workout", row_id: "w2", kind: "insert", data: { id: "w2" } });
    (tab.hooks as unknown as { onReplayForwardedMutations(): void }).onReplayForwardedMutations();
    await engine.push().catch(() => {});
    const forwarded = tab.sent
      .filter((m) => m.type === "mutations")
      .flatMap((m) => (m.ops as PendingMutation[]).map((op) => op.id));
    expect(forwarded).toContain(mine);
    expect(forwarded).not.toContain("op-offline");
  } finally {
    leader.stop();
  }
});

test("a leader that cannot read the stored queue still wipes it", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.queued = [
    {
      id: "op-old",
      change: { entity: "Workout", row_id: "w-old", kind: "insert", data: { id: "w-old" }, op_id: "op-old" },
      status: "pending",
      owner: null,
    },
  ];
  const inner = mem.mutationPersistence();
  let reads = 0;
  mem.mutationPersistence = () => ({
    saveAll: inner.saveAll,
    loadAll: async () => {
      reads += 1;
      if (reads === 1) throw new Error("read failed");
      return inner.loadAll();
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  await engine.resetReplica({ wipeMutations: true });
  await until(() => mem.queued.length === 0);
  expect(mem.queued).toEqual([]);
});

test("a read of the stored queue superseded by a later one does not turn off its storage", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  const inner = mem.mutationPersistence();
  const releases: Array<() => void> = [];
  (engine as unknown as { queueStorage: MutationQueuePersistence }).queueStorage = {
    saveAll: inner.saveAll,
    loadAll: async () => {
      await new Promise<void>((r) => releases.push(r));
      return inner.loadAll();
    },
  };
  // Two claims overlap, as a demotion and promotion in a row can.
  const first = tab.takeQueueStorage();
  await until(() => releases.length === 1);
  const second = tab.takeQueueStorage();
  await until(() => releases.length === 2);
  releases[0]!();
  await first;
  releases[1]!();
  await second;
  await engine.insert("Workout", { title: "Kept" });
  await until(() => mem.queued.length === 1);
  expect(mem.queued.map((m) => m.change.data?.title)).toEqual(["Kept"]);
});

/** A leader and a follower over one stored queue that holds `op-offline`.
 *  The follower's reads fail once `failReads` is set; a read waits while
 *  `gate` is set. */
async function followerOverStoredQueue() {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.queued = [STORED];
  globalThis.fetch = offlineFetch();
  const leader = makeEngine(mem);
  await leader.start();
  const inner = mem.mutationPersistence();
  const ctl = { failReads: false, reads: 0, gate: null as Promise<void> | null };
  const followerMem = Object.assign(Object.create(Object.getPrototypeOf(mem)), mem) as MemoryPersistenceWithQueue;
  followerMem.mutationPersistence = () => ({
    saveAll: inner.saveAll,
    loadAll: async () => {
      ctl.reads += 1;
      if (ctl.gate) await ctl.gate;
      if (ctl.failReads) throw new Error("read failed");
      return inner.loadAll();
    },
  });
  return { mem, leader, followerMem, ctl };
}

const STORED: PendingMutation = {
      id: "op-offline",
      change: { entity: "Workout", row_id: "w-off", kind: "insert", data: { id: "w-off", title: "Offline" }, op_id: "op-offline" },
      status: "pending",
      owner: null,
      createdAt: 1,
      queuedAt: 1,
    };

test("a follower that leads and cannot read the stored queue removes the rows it showed from it", async () => {
  const { leader, followerMem, ctl } = await followerOverStoredQueue();
  engine = makeEngine(followerMem);
  try {
    await engine.start();
    expect(engine.store.get("Workout", "w-off")).toMatchObject({ title: "Offline" });
    ctl.failReads = true;
    await tabInternals(engine).takeQueueStorage();
    expect(engine.store.get("Workout", "w-off")).toBeFalsy();
    expect(engine.outbox().pending).toEqual([]);
  } finally {
    leader.stop();
  }
});

test("rolling back copies from the stored queue keeps rows the server sent", async () => {
  const { leader, followerMem, ctl, mem } = await followerOverStoredQueue();
  // A stored update next to the stored insert.
  mem.queued = [
    STORED,
    {
      id: "op-update",
      change: { entity: "Workout", row_id: "w-srv", kind: "update", data: { title: "Old local" }, op_id: "op-update" },
      status: "pending",
      owner: null,
      prevRow: { id: "w-srv", title: "Before" },
      createdAt: 2,
      queuedAt: 2,
    },
  ];
  engine = makeEngine(followerMem);
  try {
    // The server row for w-off exists before the follower shows the copy.
    engine.store.applyChange({
      seq: 1, entity: "Workout", row_id: "w-off", kind: "insert",
      data: { id: "w-off", title: "From server" }, timestamp: "2026-01-01T00:00:00Z",
    });
    engine.store.applyChange({
      seq: 2, entity: "Workout", row_id: "w-srv", kind: "insert",
      data: { id: "w-srv", title: "Before" }, timestamp: "2026-01-01T00:00:00Z",
    });
    await engine.start();
    expect(engine.store.get("Workout", "w-srv")).toMatchObject({ title: "Old local" });
    // A newer server change for w-srv arrives after the copy is shown.
    engine.store.applyChange({
      seq: 3, entity: "Workout", row_id: "w-srv", kind: "update",
      data: { id: "w-srv", title: "Newer on server" }, timestamp: "2026-01-01T00:00:01Z",
    });
    ctl.failReads = true;
    await tabInternals(engine).takeQueueStorage();
    expect(engine.store.get("Workout", "w-off")).toMatchObject({ id: "w-off" });
    expect(engine.store.get("Workout", "w-srv")).toMatchObject({ title: "Newer on server" });
  } finally {
    leader.stop();
  }
});

test("rolling back an insert and an update copied onto a server row restores the server row", async () => {
  const { leader, followerMem, ctl, mem } = await followerOverStoredQueue();
  mem.queued = [
    STORED,
    {
      id: "op-edit",
      change: { entity: "Workout", row_id: "w-off", kind: "update", data: { title: "Edited" }, op_id: "op-edit" },
      status: "pending",
      owner: null,
      prevRow: { id: "w-off", title: "Offline" },
      createdAt: 2,
      queuedAt: 2,
    },
  ];
  engine = makeEngine(followerMem);
  try {
    engine.store.applyChange({
      seq: 1, entity: "Workout", row_id: "w-off", kind: "insert",
      data: { id: "w-off", title: "From server" }, timestamp: "2026-01-01T00:00:00Z",
    });
    await engine.start();
    expect(engine.store.get("Workout", "w-off")).toMatchObject({ title: "Edited" });
    ctl.failReads = true;
    await tabInternals(engine).takeQueueStorage();
    expect(engine.store.get("Workout", "w-off")).toMatchObject({ title: "From server" });
  } finally {
    leader.stop();
  }
});

test("a follower started again records its rows again before rolling back", async () => {
  const { leader, followerMem, ctl, mem } = await followerOverStoredQueue();
  mem.queued = [
    {
      id: "op-edit",
      change: { entity: "Workout", row_id: "w-srv", kind: "update", data: { title: "Old local" }, op_id: "op-edit" },
      status: "pending",
      owner: null,
      prevRow: { id: "w-srv", title: "Before" },
      createdAt: 2,
      queuedAt: 2,
    },
  ];
  engine = makeEngine(followerMem);
  try {
    engine.store.applyChange({
      seq: 1, entity: "Workout", row_id: "w-srv", kind: "insert",
      data: { id: "w-srv", title: "Before" }, timestamp: "2026-01-01T00:00:00Z",
    });
    await engine.start();
    await engine.stop();
    engine.store.applyChange({
      seq: 5, entity: "Workout", row_id: "w-srv", kind: "update",
      data: { id: "w-srv", title: "Server new" }, timestamp: "2026-01-01T00:00:01Z",
    });
    await engine.start();
    expect(engine.store.get("Workout", "w-srv")).toMatchObject({ title: "Old local" });
    ctl.failReads = true;
    await tabInternals(engine).takeQueueStorage();
    expect(engine.store.get("Workout", "w-srv")).toMatchObject({ title: "Server new" });
  } finally {
    leader.stop();
  }
});

test("a read of the stored queue cut off by a demotion keeps the copies a follower shows", async () => {
  const { leader, followerMem, ctl } = await followerOverStoredQueue();
  engine = makeEngine(followerMem);
  try {
    await engine.start();
    const tab = tabInternals(engine);
    let open!: () => void;
    ctl.gate = new Promise<void>((r) => (open = r));
    const reads = ctl.reads;
    const claim = tab.takeQueueStorage();
    await until(() => ctl.reads > reads);
    tab.hooks.onDemote();
    open();
    await claim;
    expect(tab.mutations.pending().map((m) => m.id)).toEqual(["op-offline"]);
  } finally {
    leader.stop();
  }
});

test("a follower does not run onConflict for a write it only shows from the stored queue", async () => {
  const { leader, followerMem } = await followerOverStoredQueue();
  const conflicts: string[] = [];
  engine = new SyncEngine({
    baseUrl: "http://sync-test.invalid",
    transport: "poll",
    persistence: followerMem,
    appName: "custom-persistence-test",
    onConflict: (c) => conflicts.push(c.opId),
  });
  try {
    await engine.start();
    const tab = tabInternals(engine);
    tab.mutations.add({ entity: "Workout", row_id: "w-off", kind: "update", data: { title: "Mine" } });
    const stored = tab.mutations.pending().find((m) => m.id === "op-offline")!;
    stored.change = { ...stored.change, kind: "update", data: { title: "Old" } };
    tab.hooks.onMutationsFailed([{ opId: "op-offline", error: "conflict", code: "CONFLICT", serverSeq: 3 }]);
    expect(conflicts).toEqual([]);
  } finally {
    leader.stop();
  }
});

test("after a failed read a later claim in the same run does not read the stored queue", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.queued = [STORED];
  const inner = mem.mutationPersistence();
  let reads = 0;
  mem.mutationPersistence = () => ({
    saveAll: inner.saveAll,
    loadAll: async () => {
      reads += 1;
      if (reads === 1) throw new Error("read failed");
      return inner.loadAll();
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onDemote();
  await tab.takeQueueStorage();
  expect(reads).toBe(1);
  expect(tab.mutations.pending()).toEqual([]);
});

test("a follower's write forwarded during a wipe after a failed read is confirmed only once saved", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.queued = [STORED];
  const inner = mem.mutationPersistence();
  let saveGate: Promise<void> | null = null;
  let saving = false;
  mem.mutationPersistence = () => ({
    saveAll: async (rows) => {
      saving = true;
      if (saveGate) await saveGate;
      await inner.saveAll(rows);
    },
    loadAll: async () => {
      throw new Error("read failed");
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  let open!: () => void;
  saveGate = new Promise<void>((r) => (open = r));
  void engine.resetReplica({ wipeMutations: true });
  await until(() => saving);
  tab.hooks.onMutationsForwarded([
    {
      id: "mut_follower",
      change: { entity: "Workout", row_id: "w2", kind: "insert", data: { id: "w2" }, op_id: "mut_follower" },
      status: "pending",
    },
  ]);
  await new Promise((r) => setTimeout(r, 50));
  expect(tab.sent.some((m) => m.type === "mutations-stored")).toBe(false);
  open();
  await until(() => tab.sent.some((m) => m.type === "mutations-stored"));
  expect(mem.queued.map((m) => m.id)).toContain("mut_follower");
});

async function until(check: () => boolean): Promise<void> {
  for (let i = 0; i < 300 && !check(); i++) await new Promise((r) => setTimeout(r, 10));
}

test("a follower's write resolves when the leader reports the save before the push result", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onDemote();
  let resolved = false;
  const write = engine.insert("Workout", { title: "Early" }).then(() => {
    resolved = true;
  });
  await until(() => tab.sent.some((m) => m.type === "mutations"));
  const id = tab.mutations.pending()[0]!.id;
  tab.hooks.onMutationsStored([id]);
  tab.hooks.onMutationsQueued([id]);
  await until(() => resolved);
  expect(resolved).toBe(true);
  await write;
});

test("a leader reports a forwarded write saved only after a save that succeeded", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  const inner = mem.mutationPersistence();
  let failing = false;
  mem.mutationPersistence = () => ({
    loadAll: inner.loadAll,
    saveAll: async (rows) => {
      if (failing) throw new Error("disk busy");
      await inner.saveAll(rows);
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  failing = true;
  tab.hooks.onMutationsForwarded([
    {
      id: "mut_follower",
      change: { entity: "Workout", row_id: "w1", kind: "insert", data: { id: "w1" }, op_id: "mut_follower" },
      status: "pending",
      createdAt: 1,
      queuedAt: 1,
    },
  ]);
  await new Promise((r) => setTimeout(r, 100));
  expect(tab.sent.some((m) => m.type === "mutations-stored")).toBe(false);
  failing = false;
  // The retry after 1 second saves it.
  await until(() => tab.sent.some((m) => m.type === "mutations-stored"));
  expect(tab.sent).toContainEqual({ type: "mutations-stored", opIds: ["mut_follower"] });
  expect(mem.queued.map((m) => m.id)).toContain("mut_follower");
}, 10_000);

test("a follower whose identity changes asks the leader to read the session, and does not wait", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onDemote();
  tab.mutations.add({ entity: "Workout", row_id: "w1", kind: "insert", data: { id: "w1" } });
  await engine.resetReplica({ wipeMutations: true });
  expect(tab.sent).toContainEqual({ type: "session-check" });
  expect(tab.mutations.pending()).toEqual([]);
});

test("a leader reads the session when a follower asks", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  let sessionReads = 0;
  globalThis.fetch = ((input: RequestInfo | URL) => {
    if (String(input).includes("/api/auth/me")) sessionReads += 1;
    return Promise.reject(new TypeError("network down"));
  }) as typeof fetch;
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  const before = sessionReads;
  tab.hooks.onSessionCheckRequested();
  await until(() => sessionReads > before);
  expect(sessionReads).toBe(before + 1);
});

test("a leader that cannot read the stored queue keeps writes in memory and leaves the stored ones alone", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  const old: PendingMutation = {
    id: "op-old",
    change: { entity: "Workout", row_id: "w-old", kind: "insert", data: { id: "w-old" }, op_id: "op-old" },
    status: "pending",
    owner: null,
  };
  mem.queued = [old];
  const inner = mem.mutationPersistence();
  let saves = 0;
  mem.mutationPersistence = () => ({
    saveAll: async (rows) => {
      saves += 1;
      await inner.saveAll(rows);
    },
    loadAll: async () => {
      throw new Error("read failed");
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  await engine.insert("Workout", { title: "Now" });
  // A follower's forwarded write is confirmed, since nothing will store it.
  tab.hooks.onMutationsForwarded([
    {
      id: "mut_follower",
      change: { entity: "Workout", row_id: "w2", kind: "insert", data: { id: "w2" }, op_id: "mut_follower" },
      status: "pending",
    },
  ]);
  await until(() => tab.sent.some((m) => m.type === "mutations-stored"));
  expect(tab.sent).toContainEqual({ type: "mutations-stored", opIds: ["mut_follower"] });
  expect(saves).toBe(0);
  expect(mem.queued).toEqual([old]);
});

test("a tab that takes over the stored queue settles writes the earlier leader saw rejected", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onDemote();
  // As a follower: an insert, then an update of the same row.
  const insert = engine.insert("Workout", { title: "A" });
  insert.catch(() => {});
  await until(() => tab.mutations.pending().length === 1);
  const rowId = tab.mutations.pending()[0]!.change.row_id;
  const update = engine.update("Workout", rowId, { title: "B" });
  update.catch(() => {});
  await until(() => tab.mutations.pending().length === 2);
  // The leader saved both as rejected, then closed before telling this tab.
  mem.queued = tab.mutations.pending().map((m) => ({
    ...m, status: "failed" as const, error: "denied", errorCode: "CONFLICT", serverSeq: 7,
  }));
  await tab.takeQueueStorage();
  expect(engine.store.get("Workout", rowId)).toBeNull();
  expect(tab.mutations.pending()).toEqual([]);
  await expect(insert).rejects.toThrow("denied");
  await expect(update).rejects.toThrow("denied");
  const failure = tab.sent.find((m) => m.type === "mutations-failed") as { ops: unknown[] } | undefined;
  expect(failure?.ops).toContainEqual(expect.objectContaining({ code: "CONFLICT", serverSeq: 7 }));
});
