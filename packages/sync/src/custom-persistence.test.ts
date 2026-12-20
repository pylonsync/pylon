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
  OUTBOX_CHANNEL,
  SyncEngine,
  createSyncEngine,
  type MutationQueuePersistence,
  type PendingMutation,
  type ReplicaPersistence,
  type Row,
  type SyncCursor,
  type SyncEngineConfig,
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

function makeEngine(persistence: ReplicaPersistence, extra: Partial<SyncEngineConfig> = {}): SyncEngine {
  return new SyncEngine({
    baseUrl: "http://sync-test.invalid",
    transport: "poll",
    persistence,
    appName: "custom-persistence-test",
    ...extra,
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

// A server-rendered page records the signed-in user it was rendered for
// (setServerSession in the SSR client runtime). The page can render signed in
// before the engine asks the server, so the stored rows of another user must
// not reach the store.
const SERVER_USER = Symbol.for("@pylonsync/sync.serverUserId");

function cachedWorkouts(identity: string): MemoryPersistence {
  const mem = new MemoryPersistence();
  mem.identity = identity;
  mem.cursor = { last_seq: 42 };
  mem.entities.set("Workout", new Map([["w1", { id: "w1", title: "Cached", ownerId: identity }]]));
  return mem;
}

test("rows stored for another user stay hidden on a page rendered for a signed-in user", async () => {
  (globalThis as Record<symbol, unknown>)[SERVER_USER] = "user-2";
  try {
    globalThis.fetch = offlineFetch();
    engine = makeEngine(cachedWorkouts("user-1"), { pageSession: true });
    await engine.start();
    expect(engine.store.list("Workout")).toEqual([]);
    // The first pull starts from 0, not from the other user's cursor.
    expect(engine.getCursor()).toEqual({ last_seq: 0 });
  } finally {
    delete (globalThis as Record<symbol, unknown>)[SERVER_USER];
  }
});

test("rows stored for the page's user hydrate as before", async () => {
  (globalThis as Record<symbol, unknown>)[SERVER_USER] = "user-1";
  try {
    globalThis.fetch = offlineFetch();
    engine = makeEngine(cachedWorkouts("user-1"), { pageSession: true });
    await engine.start();
    expect(engine.store.list("Workout").map((r) => r.id)).toEqual(["w1"]);
  } finally {
    delete (globalThis as Record<symbol, unknown>)[SERVER_USER];
  }
});

/** A stored replica and queue of user-1, with one offline insert of user-1. */
async function storedWriteOfUser1(): Promise<MemoryPersistenceWithQueue> {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = "user-1";
  mem.cursor = { last_seq: 42 };
  mem.entities.set("Workout", new Map([["w1", { id: "w1", title: "Cached", ownerId: "user-1" }]]));
  globalThis.fetch = offlineFetch();
  const first = makeEngine(mem);
  await first.start();
  await first.insert("Workout", { title: "User 1 offline" });
  await first.stop();
  expect(mem.queued.map((m) => m.owner)).toEqual(["user-1"]);
  return mem;
}

/** A server that answers `/api/auth/me` for `userId` and nothing else. */
function sessionOnlyFetch(userId: string): typeof fetch {
  return (async (input: RequestInfo | URL) => {
    if (String(input).includes("/api/auth/me")) {
      return new Response(
        JSON.stringify({ user_id: userId, tenant_id: null, is_admin: false, roles: [] }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }
    throw new TypeError("network down");
  }) as typeof fetch;
}

const titles = (e: SyncEngine) => e.store.list("Workout").map((r) => r.title);

test("another user's queued writes stay stored but hidden on a page rendered for a signed-in user", async () => {
  const mem = await storedWriteOfUser1();
  (globalThis as Record<symbol, unknown>)[SERVER_USER] = "user-2";
  try {
    globalThis.fetch = offlineFetch();
    engine = makeEngine(mem, { pageSession: true });
    await engine.start();
    expect(titles(engine)).toEqual([]);
    expect(engine.outbox().pending).toEqual([]);
    // The write stays queued until the session says whose it is.
    expect(engine.pendingCount()).toBe(1);
    expect(mem.queued.map((m) => m.owner)).toEqual(["user-1"]);
  } finally {
    delete (globalThis as Record<symbol, unknown>)[SERVER_USER];
  }
});

/** Run an offline engine on a page rendered for `pageUser`. */
async function offlineRunOnPage(mem: MemoryPersistenceWithQueue, pageUser: string, write?: string) {
  (globalThis as Record<symbol, unknown>)[SERVER_USER] = pageUser;
  try {
    globalThis.fetch = offlineFetch();
    const run = makeEngine(mem, { pageSession: true });
    await run.start();
    if (write) await run.insert("Workout", { title: write });
    return run;
  } finally {
    delete (globalThis as Record<symbol, unknown>)[SERVER_USER];
  }
}

test("a new write on such a page belongs to the page's user, also in a later run for another user", async () => {
  const mem = await storedWriteOfUser1();
  const second = await offlineRunOnPage(mem, "user-2", "User 2 offline");
  expect(titles(second)).toEqual(["User 2 offline"]);
  const added = mem.queued.find((m) => m.change.data?.title === "User 2 offline");
  expect(added?.owner).toBe("user-2");
  expect(added?.ownerPending).toBeUndefined();
  await second.stop();

  // Before user 2's session ever resolved, user 3 opens the app.
  engine = await offlineRunOnPage(mem, "user-3");
  expect(titles(engine)).toEqual([]);
  expect(engine.outbox().pending).toEqual([]);
  expect(mem.queued.map((m) => m.owner)).toEqual(["user-1", "user-2"]);
});

test("on a new install, a write on a page for a signed-in user belongs to that user", async () => {
  const mem = new MemoryPersistenceWithQueue();
  engine = await offlineRunOnPage(mem, "user-2", "User 2 offline");
  expect(mem.queued.map((m) => [m.owner, m.ownerPending])).toEqual([["user-2", undefined]]);
});

test("a page for the replica's user does not show another user's queued write", async () => {
  const mem = await storedWriteOfUser1();
  await (await offlineRunOnPage(mem, "user-2", "User 2 offline")).stop();
  expect(mem.identity).toBe("user-1");
  engine = await offlineRunOnPage(mem, "user-1");
  expect(titles(engine).sort()).toEqual(["Cached", "User 1 offline"]);
  expect(engine.outbox().pending.length).toBe(1);
});

test("when the session confirms the page's user, that user's queued writes stay on screen after the replica reset", async () => {
  const mem = await storedWriteOfUser1();
  await (await offlineRunOnPage(mem, "user-2", "User 2 offline")).stop();
  (globalThis as Record<symbol, unknown>)[SERVER_USER] = "user-2";
  try {
    globalThis.fetch = sessionOnlyFetch("user-2");
    engine = makeEngine(mem, { pageSession: true });
    await engine.start();
    for (let i = 0; i < 50 && !engine.sessionResolved(); i++) await new Promise((r) => setTimeout(r, 5));
    await new Promise((r) => setTimeout(r, 50));
    expect(engine.sessionResolved()).toBe(true);
    // user 1's stored row and write are gone; user 2's write still shows.
    expect(titles(engine)).toEqual(["User 2 offline"]);
  } finally {
    delete (globalThis as Record<symbol, unknown>)[SERVER_USER];
  }
});

test("when the session names the stored replica's user, that user's queued writes show again", async () => {
  const mem = await storedWriteOfUser1();
  (globalThis as Record<symbol, unknown>)[SERVER_USER] = "user-2";
  try {
    globalThis.fetch = sessionOnlyFetch("user-1");
    engine = makeEngine(mem, { pageSession: true });
    await engine.start();
    for (let i = 0; i < 50 && !engine.sessionResolved(); i++) await new Promise((r) => setTimeout(r, 5));
    expect(engine.sessionResolved()).toBe(true);
    expect(titles(engine)).toContain("User 1 offline");
    expect(engine.outbox().pending.length).toBe(1);
  } finally {
    delete (globalThis as Record<symbol, unknown>)[SERVER_USER];
  }
});

// An engine for another server (its own baseUrl) or with its own token
// has its own user. The page's user says nothing about its rows.
test("an engine that does not use the page's session ignores the page's user", async () => {
  (globalThis as Record<symbol, unknown>)[SERVER_USER] = "user-2";
  try {
    globalThis.fetch = offlineFetch();
    engine = makeEngine(cachedWorkouts("user-1"), { pageSession: true, token: "other-token" });
    expect(engine.usesPageSession()).toBe(false);
    await engine.start();
    expect(engine.store.list("Workout").map((r) => r.id)).toEqual(["w1"]);
    expect(engine.getCursor()).toEqual({ last_seq: 42 });
  } finally {
    delete (globalThis as Record<symbol, unknown>)[SERVER_USER];
  }
});

test("createSyncEngine uses the page's session only without a baseUrl and a token", () => {
  expect(createSyncEngine().usesPageSession()).toBe(true);
  expect(createSyncEngine("").usesPageSession()).toBe(true);
  expect(createSyncEngine("https://api.other.test").usesPageSession()).toBe(false);
  expect(createSyncEngine(undefined, { token: "t" }).usesPageSession()).toBe(false);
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
  onMutationsAcked(opIds: string[], seqs?: Record<string, number>): void;
  onLatePromote(): void;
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
      add(change: PendingMutation["change"], prevRow?: Row | null): string;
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

test("a follower that leads and cannot read the stored queue keeps showing its copies and does not send them", async () => {
  const { leader, followerMem, ctl } = await followerOverStoredQueue();
  engine = makeEngine(followerMem);
  try {
    await engine.start();
    const tab = tabInternals(engine);
    ctl.failReads = true;
    const pushed: string[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const json = (body: unknown) =>
        new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
      if (url.includes("/api/auth/me")) return json({ user_id: null, tenant_id: null, is_admin: false, roles: [] });
      if (url.includes("/api/sync/pull")) return json({ changes: [], cursor: { last_seq: 0 }, has_more: false });
      if (url.includes("/api/sync/push")) {
        pushed.push(String(init?.body ?? ""));
        return Promise.reject(new TypeError("network down"));
      }
      return json({});
    }) as typeof fetch;
    // The old leader stops first, as it does when its tab closes; otherwise
    // it would send its own copy of `op-offline`.
    leader.stop();
    tab.hooks.onLatePromote();
    await until(() => ctl.reads > 1);
    await new Promise((r) => setTimeout(r, 50));
    await engine.insert("Workout", { title: "Mine" });
    await until(() => pushed.some((body) => body.includes("Mine")));
    expect(pushed.some((body) => body.includes("Mine"))).toBe(true);
    expect(pushed.some((body) => body.includes("op-offline"))).toBe(false);
    expect(engine.store.get("Workout", "w-off")).toMatchObject({ title: "Offline" });
    expect(engine.outbox().pending.map((m) => m.id)).toContain("op-offline");
  } finally {
    leader.stop();
  }
});

test("a failed read keeps a server change that arrived under a copy it shows", async () => {
  const { leader, followerMem, ctl, mem } = await followerOverStoredQueue();
  mem.queued = [
    {
      id: "op-edit",
      change: { entity: "Workout", row_id: "w-srv", kind: "update", data: { title: "Old local" }, op_id: "op-edit" },
      status: "pending",
      owner: null,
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
    expect(engine.store.get("Workout", "w-srv")).toMatchObject({ title: "Old local" });
    engine.store.applyChange({
      seq: 3, entity: "Workout", row_id: "w-srv", kind: "update",
      data: { id: "w-srv", title: "Newer on server" }, timestamp: "2026-01-01T00:00:01Z",
    });
    ctl.failReads = true;
    await tabInternals(engine).takeQueueStorage();
    expect(engine.store.get("Workout", "w-srv")).toMatchObject({ title: "Old local" });
    expect(engine.store.serverGet("Workout", "w-srv")).toMatchObject({ title: "Newer on server" });
    engine.store.dropWrite("Workout", "w-srv", "op-edit");
    expect(engine.store.get("Workout", "w-srv")).toMatchObject({ title: "Newer on server" });
  } finally {
    leader.stop();
  }
});

test("a copy of a delete that another tab sent no longer blocks the server's row", async () => {
  const { leader, followerMem, mem } = await followerOverStoredQueue();
  mem.queued = [
    {
      id: "op-del",
      change: { entity: "Workout", row_id: "w-x", kind: "delete", op_id: "op-del" },
      status: "pending",
      owner: null,
      createdAt: 2,
      queuedAt: 2,
    },
  ];
  engine = makeEngine(followerMem);
  try {
    engine.store.applyChange({
      seq: 1, entity: "Workout", row_id: "w-x", kind: "insert",
      data: { id: "w-x", title: "Kept" }, timestamp: "2026-01-01T00:00:00Z",
    });
    await engine.start();
    expect(engine.store.get("Workout", "w-x")).toBeFalsy();
    // The leader sent the delete and the server rejected it; the stored
    // queue no longer holds it when this tab claims the queue.
    mem.queued = [];
    await tabInternals(engine).takeQueueStorage();
    engine.store.applyChange({
      seq: 2, entity: "Workout", row_id: "w-x", kind: "update",
      data: { id: "w-x", title: "Server" }, timestamp: "2026-01-01T00:00:01Z",
    });
    expect(engine.store.get("Workout", "w-x")).toMatchObject({ title: "Server" });
    expect(engine.outbox().pending).toEqual([]);
  } finally {
    leader.stop();
  }
});

test("after a restart whose queue read fails, this engine's own edits stay on screen", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  const inner = mem.mutationPersistence();
  let failReads = false;
  mem.mutationPersistence = () => ({
    saveAll: inner.saveAll,
    loadAll: async () => {
      if (failReads) throw new Error("read failed");
      return inner.loadAll();
    },
  });
  mem.entities.set("Workout", new Map([["w1", { id: "w1", title: "Cached" }]]));
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  await engine.update("Workout", "w1", { title: "Edited offline" }).catch(() => {});
  expect(engine.store.get("Workout", "w1")).toMatchObject({ title: "Edited offline" });
  await engine.stop();
  mem.entities.set("Workout", new Map([["w1", { id: "w1", title: "Cached" }]]));
  failReads = true;
  await engine.start();
  expect(engine.outbox().pending).toHaveLength(1);
  expect(engine.store.get("Workout", "w1")).toMatchObject({ title: "Edited offline" });
});

test("a promotion whose queue read fails does not apply this tab's writes again", async () => {
  const { leader, followerMem, ctl } = await followerOverStoredQueue();
  engine = makeEngine(followerMem);
  try {
    engine.store.applyChange({
      seq: 1, entity: "Workout", row_id: "w-x", kind: "insert",
      data: { id: "w-x", title: "Row" }, timestamp: "2026-01-01T00:00:00Z",
    });
    await engine.start();
    const tab = tabInternals(engine);
    const opId = tab.mutations.add({ entity: "Workout", row_id: "w-x", kind: "update", data: { title: "Mine" } });
    engine.store.applyPendingWrite(tab.mutations.get(opId)!);
    ctl.failReads = true;
    await tab.takeQueueStorage();
    expect(engine.store.get("Workout", "w-x")).toMatchObject({ title: "Mine" });
    // Shown once: dropping the write shows the server row.
    engine.store.dropWrite("Workout", "w-x", opId);
    expect(engine.store.get("Workout", "w-x")).toMatchObject({ title: "Row" });
  } finally {
    leader.stop();
  }
});

test("a follower restarted with a failed queue read keeps its own edits on screen, and so does its promotion", async () => {
  const { leader, followerMem, ctl } = await followerOverStoredQueue();
  followerMem.entities = new Map([["Workout", new Map([["w1", { id: "w1", title: "Cached" }]])]]);
  engine = makeEngine(followerMem);
  try {
    await engine.start();
    const tab = tabInternals(engine);
    tab.mutations.add({ entity: "Workout", row_id: "w1", kind: "update", data: { title: "Edited offline" } });
    engine.store.optimisticUpdate("Workout", "w1", { title: "Edited offline" });
    await engine.stop();
    followerMem.entities = new Map([["Workout", new Map([["w1", { id: "w1", title: "Cached" }]])]]);
    ctl.failReads = true;
    await engine.start();
    expect(engine.store.get("Workout", "w1")).toMatchObject({ title: "Edited offline" });
    await tabInternals(engine).takeQueueStorage();
    expect(engine.store.get("Workout", "w1")).toMatchObject({ title: "Edited offline" });
  } finally {
    leader.stop();
  }
});

test("a follower whose delete the leader reports confirmed takes a later insert of the id", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onDemote();
  engine.store.applyChange({
    seq: 1, entity: "Workout", row_id: "w-x", kind: "insert", data: { id: "w-x" }, timestamp: "",
  });
  const id = tab.mutations.add({ entity: "Workout", row_id: "w-x", kind: "delete" });
  engine.store.applyPendingWrite(tab.mutations.get(id)!);
  tab.hooks.onMutationsAcked([id], { [id]: 5 });
  engine.store.applyChange({
    seq: 6, entity: "Workout", row_id: "w-x", kind: "insert", data: { id: "w-x", title: "again" }, timestamp: "",
  });
  expect(engine.store.get("Workout", "w-x")).toMatchObject({ title: "again" });
});

test("a follower keeps its own delete shown when another tab's write is acknowledged", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onDemote();
  engine.store.applyChange({
    seq: 1, entity: "Workout", row_id: "w-x", kind: "insert", data: { id: "w-x" }, timestamp: "",
  });
  const own = tab.mutations.add({ entity: "Workout", row_id: "w-x", kind: "delete" });
  engine.store.applyPendingWrite(tab.mutations.get(own)!);
  tab.hooks.onMutationsAcked(["mut_other_tab"], { mut_other_tab: 5 });
  engine.store.applyChange({
    seq: 6, entity: "Workout", row_id: "w-x", kind: "update", data: { id: "w-x", title: "edited" }, timestamp: "",
  });
  expect(engine.store.get("Workout", "w-x")).toBeFalsy();
});

test("a row another tab's delete removed stays removed when this tab's own delete is rejected", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onDemote();
  engine.store.applyChange({
    seq: 1, entity: "Workout", row_id: "w-x", kind: "insert", data: { id: "w-x" }, timestamp: "",
  });
  const own = tab.mutations.add({ entity: "Workout", row_id: "w-x", kind: "delete" }, { id: "w-x" });
  engine.store.applyPendingWrite(tab.mutations.get(own)!);
  tab.hooks.onMutationsAcked(["mut_other_tab"], { mut_other_tab: 5 });
  engine.store.applyChange({ seq: 5, entity: "Workout", row_id: "w-x", kind: "delete", timestamp: "" });
  tab.hooks.onMutationsFailed([{ opId: own, error: "denied", code: "FORBIDDEN" }]);
  expect(engine.store.get("Workout", "w-x")).toBeFalsy();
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

test("a write forwarded during a failed queue read keeps its origin", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  let reading!: () => void;
  const started = new Promise<void>((resolve) => (reading = resolve));
  mem.mutationPersistence = () => ({
    saveAll: async () => {},
    loadAll: async () => {
      reading();
      await gate;
      throw new Error("disk busy");
    },
  });
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  const start = engine.start();
  await started;
  const tab = tabInternals(engine);
  engine.store.applyChange({ seq: 1, entity: "Workout", row_id: "w1", kind: "insert", data: { id: "w1", title: "server" }, timestamp: "2026-01-01T00:00:00Z" });
  engine.store.optimisticUpdate("Workout", "w1", { title: "optimistic" });
  const older = Date.now() - 10_000;
  tab.hooks.onMutationsForwarded([
    {
      id: "mut_f",
      change: { entity: "Workout", row_id: "w1", kind: "update", data: { title: "older", flag: true }, op_id: "mut_f" },
      status: "pending",
      createdAt: older,
      queuedAt: older,
    },
  ]);
  release();
  await start;
  for (let i = 0; i < 20; i++) await new Promise((resolve) => setTimeout(resolve, 0));
  expect(engine.store.get("Workout", "w1")).toEqual({ id: "w1", title: "optimistic", flag: true });
});

test("an outbox listener's optimistic edit goes over the write it hears of", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  const e = makeEngine(mem);
  engine = e;
  await e.start();
  e.store.applyChange({ seq: 1, entity: "Workout", row_id: "w1", kind: "insert", data: { id: "w1", title: "server" }, timestamp: "2026-01-01T00:00:00Z" });
  let edited = false;
  e.store.subscribe(() => {
    if (edited) return;
    edited = true;
    e.store.optimisticUpdate("Workout", "w1", { title: "listener" });
  }, OUTBOX_CHANNEL);
  void e.update("Workout", "w1", { title: "queued" }).catch(() => {});
  expect(e.store.get("Workout", "w1")?.title).toBe("listener");
});

test("a leader tells the store which writes are stored, forwarded, or its own", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  mem.queued = [
    {
      id: "mut_stored",
      change: { entity: "Workout", row_id: "w0", kind: "insert", data: { id: "w0" }, op_id: "mut_stored" },
      status: "pending",
      createdAt: 1,
      queuedAt: 1,
    },
  ];
  globalThis.fetch = offlineFetch();
  engine = makeEngine(mem);
  await engine.start();
  const tab = tabInternals(engine);
  tab.hooks.onMutationsForwarded([
    {
      id: "mut_follower",
      change: { entity: "Workout", row_id: "w1", kind: "insert", data: { id: "w1" }, op_id: "mut_follower" },
      status: "pending",
      createdAt: 2,
      queuedAt: 2,
    },
  ]);
  const own = tab.mutations.add({ entity: "Workout", row_id: "w2", kind: "insert", data: { id: "w2" } });
  const source = (id: string) =>
    (engine as unknown as { writeSource(m: PendingMutation): string }).writeSource(tab.mutations.get(id)!);
  expect(source("mut_stored")).toBe("stored");
  expect(source("mut_follower")).toBe("forwarded");
  expect(source(own)).toBe("local");
  // Saved and read back: still a write from another tab, with its time.
  (tab.mutations as unknown as { mirror(entries: PendingMutation[]): void }).mirror([
    ...mem.queued,
    tab.mutations.get("mut_follower")!,
  ]);
  expect(source("mut_follower")).toBe("forwarded");
});

test("a write that another tab queued later stays marked as replaced after that tab closes", async () => {
  const mem = new MemoryPersistenceWithQueue();
  mem.identity = null;
  globalThis.fetch = offlineFetch();
  const leader = makeEngine(mem);
  await leader.start();
  const followerMem = Object.assign(Object.create(Object.getPrototypeOf(mem)), mem) as MemoryPersistenceWithQueue;
  // One stored queue for both tabs.
  followerMem.mutationPersistence = () => mem.mutationPersistence();
  engine = makeEngine(followerMem);
  const follower = engine;
  const leads = (e: SyncEngine) => (e as unknown as { isMultiTabLeader: boolean }).isMultiTabLeader;
  const until = async (done: () => boolean) => {
    for (let i = 0; i < 200 && !done(); i++) await new Promise((r) => setTimeout(r, 10));
    expect(done()).toBe(true);
  };
  try {
    await follower.start();
    expect(leads(follower)).toBe(false);
    // Offline: the leader's rename, then the follower's later rename.
    await leader.update("Note", "n1", { title: "Leader" });
    const first = leader.outbox().pending[0]!.id;
    await follower.update("Note", "n1", { title: "Follower" });
    await until(() => leader.outbox().pending.length === 2);
    const later = leader.outbox().pending[1]!.id;
    expect(leader.outbox().pending[0]).toMatchObject({ id: first, replacedBy: later });
  } finally {
    await leader.stop();
  }
  // The follower leads now and reads the stored queue, with the leader's
  // write that it never saw.
  await until(() => leads(follower) && follower.outbox().pending.length === 2);
  const [a, b] = follower.outbox().pending;
  expect(a!.replacedBy).toBe(b!.id);
  expect(b!.replacedBy).toBeUndefined();
});
