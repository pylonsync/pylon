// The stored replica is shown only for the session it was stored for.
//
// Rows, cursor and queued writes read from storage stay off the screen
// until the user and tenant they were stored for are checked against a
// session: the server-rendered page's (custom-persistence.test.ts), or the
// first `/api/auth/me` answer. A mismatch drops them. With no answer
// (offline) the engine shows them as before.

import { afterEach, expect, test } from "bun:test";
import {
  SyncEngine,
  type MutationQueuePersistence,
  type PendingMutation,
  type ReplicaPersistence,
  type Row,
  type StoredIdentity,
  type SyncCursor,
  type SyncEngineConfig,
} from "./index";
import { randomId } from "./persistence";
import { MemoryReplica } from "./test-harness/memory-replica";

class MemoryPersistence extends MemoryReplica {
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

/** The stored tag's user and tenant. */
function owner(mem: MemoryReplica): StoredIdentity | undefined {
  const tag = mem.tag;
  return tag && { userId: tag.userId, tenantId: tag.tenantId };
}

/** A replica of `identity` with one stored note, `n1`, at cursor 42. */
function stored(identity: StoredIdentity | undefined): MemoryPersistence {
  const mem = new MemoryPersistence();
  mem.identity = identity;
  mem.cursor = { last_seq: 42 };
  mem.entities.set("Note", new Map([["n1", { id: "n1", title: "stored" }]]));
  return mem;
}

/** A server whose `/api/auth/me` answers `session` once `answer()` is
 *  called (at once with `open: true`), and `null` for `session` means no
 *  answer (offline). Pulls return nothing new; pushes apply. */
class Server {
  session: { userId: string | null; tenantId: string | null } | null;
  private gate: Promise<void>;
  private open!: () => void;
  meReads = 0;
  pushed: string[] = [];

  constructor(session: { userId: string | null; tenantId: string | null } | null, open = false) {
    this.session = session;
    this.gate = new Promise((r) => (this.open = r));
    if (open) this.open();
  }
  answer(): void {
    this.open();
  }
  fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/api/auth/me")) {
      this.meReads += 1;
      await this.gate;
      if (this.session === null) throw new TypeError("network down");
      const { userId, tenantId } = this.session;
      return new Response(JSON.stringify({ user_id: userId, tenant_id: tenantId, is_admin: false, roles: [] }), {
        status: 200,
      });
    }
    if (this.session === null) throw new TypeError("network down");
    if (url.includes("/api/sync/push")) {
      const req = JSON.parse(String(init?.body ?? "{}")) as { changes: { op_id?: string; row_id: string }[] };
      this.pushed.push(...req.changes.map((c) => c.row_id));
      const results = req.changes.map((c, i) => ({ op_id: c.op_id, status: "applied", seq: 100 + i }));
      return new Response(
        JSON.stringify({ applied: results.length, errors: [], results, cursor: { last_seq: 42 } }),
        { status: 200 },
      );
    }
    if (url.includes("/api/sync/pull")) {
      return new Response(JSON.stringify({ changes: [], cursor: { last_seq: 42 }, has_more: false }), {
        status: 200,
      });
    }
    return new Response("{}", { status: 200 });
  }) as typeof fetch;
}

const realFetch = globalThis.fetch;
const engines: SyncEngine[] = [];
afterEach(() => {
  for (const e of engines.splice(0)) e.stop();
  globalThis.fetch = realFetch;
});

function makeEngine(mem: MemoryPersistence, server: Server, extra: Partial<SyncEngineConfig> = {}): SyncEngine {
  globalThis.fetch = server.fetch;
  const engine = new SyncEngine({
    baseUrl: "http://stored-replica.invalid",
    transport: "poll",
    pollInterval: 1e9,
    persistence: mem,
    multiTab: false,
    reconcileOnVisibility: false,
    ...extra,
  });
  engines.push(engine);
  return engine;
}

const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));
const titles = (e: SyncEngine) => e.store.list("Note").map((r) => r.title);

/** Start `engine` and wait until it has asked the server for the session. */
async function startUntilSessionRead(engine: SyncEngine, server: Server): Promise<{ started: Promise<void> }> {
  const started = engine.start();
  for (let i = 0; i < 200 && server.meReads === 0; i++) await tick(2);
  await tick(10);
  return { started };
}

test("rows stored for one user are not shown before the session answers, and another user never sees them", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  const server = new Server({ userId: "u2", tenantId: null });
  const engine = makeEngine(mem, server);
  const { started } = await startUntilSessionRead(engine, server);
  expect(titles(engine)).toEqual([]);
  server.answer();
  await started;
  expect(titles(engine)).toEqual([]);
  // The stored replica was wiped and tagged with the new user.
  expect(mem.clears).toBeGreaterThan(0);
  expect(mem.entities.get("Note")?.size ?? 0).toBe(0);
  expect(owner(mem)).toEqual({ userId: "u2", tenantId: null });
});

test("rows stored for the session's user and tenant show once it answers", async () => {
  const mem = stored({ userId: "u1", tenantId: "org-a" });
  const server = new Server({ userId: "u1", tenantId: "org-a" });
  const engine = makeEngine(mem, server);
  const { started } = await startUntilSessionRead(engine, server);
  expect(titles(engine)).toEqual([]);
  server.answer();
  await started;
  expect(titles(engine)).toEqual(["stored"]);
  // The pull went on from the stored cursor.
  expect(engine.getCursor().last_seq).toBe(42);
  expect(mem.clears).toBe(0);
});

test("rows stored in another tenant of the same user are dropped", async () => {
  const mem = stored({ userId: "u1", tenantId: "org-a" });
  const engine = makeEngine(mem, new Server({ userId: "u1", tenantId: "org-b" }, true));
  await engine.start();
  expect(titles(engine)).toEqual([]);
  expect(owner(mem)).toEqual({ userId: "u1", tenantId: "org-b" });
});

test("with membership-scoped reads, rows stored in another tenant of the same user are kept", async () => {
  const mem = stored({ userId: "u1", tenantId: "org-a" });
  const engine = makeEngine(mem, new Server({ userId: "u1", tenantId: "org-b" }, true), {
    resetOnTenantFlip: false,
  });
  await engine.start();
  expect(titles(engine)).toEqual(["stored"]);
});

test("a tag with no tenant (an older client) is checked by its user only", async () => {
  const mem = stored({ userId: "u1" });
  const engine = makeEngine(mem, new Server({ userId: "u1", tenantId: "org-a" }, true));
  await engine.start();
  expect(titles(engine)).toEqual(["stored"]);
  expect(owner(mem)).toEqual({ userId: "u1", tenantId: "org-a" });
});

test("an untagged replica is shown to no session and deleted", async () => {
  const mem = stored(undefined);
  const engine = makeEngine(mem, new Server({ userId: "u2", tenantId: null }, true));
  await engine.start();
  expect(titles(engine)).toEqual([]);
  expect(mem.rows("Note")).toEqual([]);
  expect(owner(mem)).toEqual({ userId: "u2", tenantId: null });
});

test("offline, an untagged replica is not shown", async () => {
  const mem = stored(undefined);
  const engine = makeEngine(mem, new Server(null, true));
  await engine.start();
  expect(titles(engine)).toEqual([]);
});

test("offline, the stored rows show; the first answer for another user then removes them", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  const server = new Server(null, true);
  const engine = makeEngine(mem, server);
  await engine.start();
  expect(titles(engine)).toEqual(["stored"]);
  server.session = { userId: "u2", tenantId: null };
  await engine.notifySessionChanged();
  await tick(20);
  expect(titles(engine)).toEqual([]);
  expect(owner(mem)).toEqual({ userId: "u2", tenantId: null });
});

test("a queued write of the stored user is not shown to another user, and is not sent as that user", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  mem.queued = [
    {
      id: "op-1",
      change: { entity: "Note", row_id: "n2", kind: "insert", data: { id: "n2", title: "u1's draft" }, op_id: "op-1" },
      status: "pending",
      owner: "u1",
      tenant: null,
    },
  ];
  const server = new Server({ userId: "u2", tenantId: null });
  const engine = makeEngine(mem, server);
  const { started } = await startUntilSessionRead(engine, server);
  expect(titles(engine)).toEqual([]);
  expect(engine.outbox().pending).toEqual([]);
  server.answer();
  await started;
  await tick(20);
  expect(titles(engine)).toEqual([]);
  expect(server.pushed).toEqual([]);
});

test("a change that arrives before the check is applied after the stored rows", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  const server = new Server({ userId: "u1", tenantId: null });
  const engine = makeEngine(mem, server);
  const { started } = await startUntilSessionRead(engine, server);
  // A delete of the stored row reaches the engine first (another tab's
  // broadcast). It must not be undone by the stored row.
  const applied = (engine as unknown as {
    enqueueApply: (c: unknown[], cursor: undefined, opts: { fromBroadcast: boolean }) => Promise<void>;
  }).enqueueApply(
    [{ seq: 43, entity: "Note", row_id: "n1", kind: "delete", timestamp: "" }],
    undefined,
    { fromBroadcast: true },
  );
  server.answer();
  await started;
  await applied;
  expect(titles(engine)).toEqual([]);
});

test("an org switch tags the stored replica with the new tenant", async () => {
  const mem = new MemoryPersistence();
  const server = new Server({ userId: "u1", tenantId: "org-a" }, true);
  const engine = makeEngine(mem, server);
  await engine.start();
  expect(owner(mem)).toEqual({ userId: "u1", tenantId: "org-a" });
  server.session = { userId: "u1", tenantId: "org-b" };
  await engine.notifySessionChanged();
  await tick(20);
  expect(owner(mem)).toEqual({ userId: "u1", tenantId: "org-b" });
});

test("a follower tab shows the stored rows only once the leader's session confirms them", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  const server = new Server({ userId: "u1", tenantId: null }, true);
  const appName = `stored-follower-${Math.random().toString(36).slice(2)}`;
  const leader = makeEngine(mem, server, { multiTab: true, appName });
  await leader.start();
  expect(titles(leader)).toEqual(["stored"]);
  const follower = makeEngine(mem, server, { multiTab: true, appName });
  const started = follower.start();
  // Until the follower has a session, it shows none of the stored rows.
  let shownEarly = false;
  for (let i = 0; i < 500 && !follower.sessionResolved(); i++) {
    if (titles(follower).length > 0) shownEarly = true;
    await tick(1);
  }
  await started;
  expect((follower as unknown as { isMultiTabLeader: boolean }).isMultiTabLeader).toBe(false);
  expect(shownEarly).toBe(false);
  expect(follower.sessionResolved()).toBe(true);
  expect(titles(follower)).toEqual(["stored"]);
});

test("a session answer that arrives while storage loads waits for the stored rows", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  let loaded!: () => void;
  const slow = new Promise<void>((r) => (loaded = r));
  const load = mem.loadSnapshot.bind(mem);
  mem.loadSnapshot = async () => {
    await slow;
    return load();
  };
  const server = new Server({ userId: "u1", tenantId: null }, true);
  const engine = makeEngine(mem, server);
  const started = engine.start();
  await tick(5);
  // The app asks for the session while the snapshot is still loading.
  const read = engine.refreshSessionIfStale();
  await tick(20);
  loaded();
  await Promise.race([Promise.all([started, read]), tick(2000).then(() => Promise.reject(new Error("start stalled")))]);
  expect(titles(engine)).toEqual(["stored"]);
  expect(owner(mem)).toEqual({ userId: "u1", tenantId: null });
});

test("a write made before the first answer takes the stored identity, and is not sent as another user", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  const server = new Server({ userId: "u2", tenantId: null });
  const engine = makeEngine(mem, server);
  const { started } = await startUntilSessionRead(engine, server);
  void engine.insert("Note", { title: "early" }).catch(() => {});
  const early = engine.mutations.pending().find((m) => m.change.data?.title === "early");
  // Stamped as the stored user, not left for the next answer to claim.
  expect(early).toMatchObject({ owner: "u1", tenant: null });
  expect(early?.ownerPending).toBeUndefined();
  // Not shown before the answer.
  expect(titles(engine)).toEqual([]);
  server.answer();
  await started;
  await tick(20);
  expect(server.pushed).not.toContain(early!.change.row_id);
  expect(titles(engine)).toEqual([]);
});

test("rows are not saved under a tag the storage did not confirm", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  // The tag save for u2 fails.
  const save = mem.saveTag.bind(mem);
  mem.saveTag = async (tag, expected, clear) => (tag.userId === "u2" ? false : save(tag, expected, clear));
  const server = new Server({ userId: "u1", tenantId: null }, true);
  const pull = server.fetch;
  server.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).includes("/api/sync/pull") && server.session?.userId === "u2") {
      return new Response(
        JSON.stringify({
          changes: [{ seq: 50, entity: "Note", row_id: "b1", kind: "insert", data: { id: "b1", title: "u2's" } }],
          cursor: { last_seq: 50 },
          has_more: false,
        }),
        { status: 200 },
      );
    }
    return pull(input, init);
  }) as typeof fetch;
  const engine = makeEngine(mem, server);
  await engine.start();
  server.session = { userId: "u2", tenantId: null };
  await engine.notifySessionChanged();
  await tick(50);
  expect(titles(engine)).toEqual(["u2's"]);
  // Storage holds no u2 row, so no later run shows it under another tag.
  expect(mem.entities.get("Note")?.has("b1") ?? false).toBe(false);
  expect(mem.tag?.userId).not.toBe("u2");
});

test("a stored replica of another user reconnects a socket opened with an earlier token", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  const server = new Server(null, true);
  const engine = makeEngine(mem, server);
  await engine.start();
  // Offline start: the replica shows as u1. Then u2 signs in.
  const cycles: number[] = [];
  const e = engine as unknown as { cycleTransport: () => void };
  const cycle = e.cycleTransport.bind(engine);
  e.cycleTransport = () => {
    cycles.push(1);
    cycle();
  };
  const key = (engine as unknown as { tokenStorageKey: () => string }).tokenStorageKey();
  engine.storage.set(key, "tok-u2");
  server.session = { userId: "u2", tenantId: null };
  await engine.notifySessionChanged();
  await tick(20);
  expect(titles(engine)).toEqual([]);
  expect(cycles.length).toBeGreaterThan(0);
});

test("a stop and start while storage loads do not leave a session answer waiting", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  let loaded!: () => void;
  const slow = new Promise<void>((r) => (loaded = r));
  const load = mem.loadSnapshot.bind(mem);
  let first = true;
  mem.loadSnapshot = async () => {
    if (first) {
      first = false;
      await slow;
    }
    return load();
  };
  const server = new Server({ userId: "u1", tenantId: null }, true);
  const engine = makeEngine(mem, server);
  const firstStart = engine.start().catch(() => {});
  await tick(5);
  const read = engine.refreshSessionIfStale();
  await tick(5);
  engine.stop();
  const second = engine.start();
  loaded();
  const state = { a: false, b: false, r: false };
  void firstStart.then(() => (state.a = true));
  void second.then(() => (state.b = true));
  void read.then(() => (state.r = true));
  await tick(1500);
  expect(state).toEqual({ a: true, b: true, r: true });
  expect(await Promise.race([engine.notifySessionChanged().then(() => "done"), tick(2000).then(() => "stalled")])).toBe(
    "done",
  );
});

// ---------------------------------------------------------------------------
// The tag rule: rows and the cursor are stored only under the tag of the
// session they were read for, and a tag write that names another session
// deletes the stored rows in the same transaction.
// ---------------------------------------------------------------------------

/** Rows of another user are never stored under `userId`'s tag. */
function rowsMatchTag(mem: MemoryPersistence): boolean {
  const tag = mem.tag;
  if (mem.entities.size === 0 || [...mem.entities.values()].every((m) => m.size === 0)) return true;
  if (tag === undefined) return false;
  return mem.rows("Note").every((r) => r.owner === undefined || r.owner === tag.userId);
}

/** A replica of u1 whose row says who it belongs to. */
function storedForU1(): MemoryPersistence {
  const mem = new MemoryPersistence();
  mem.identity = { userId: "u1", tenantId: null };
  mem.cursor = { last_seq: 42 };
  mem.entities.set("Note", new Map([["n1", { id: "n1", title: "stored", owner: "u1" }]]));
  return mem;
}

type Hooks = { onDemote(): void; onLatePromote(): void; onResetReceived(wipe: boolean): void };
const hooksOf = (e: SyncEngine) => (e as unknown as { multiTabHooks(): Hooks }).multiTabHooks();

test("a stop while storage loads does not store another user's tag over the stored rows", async () => {
  const mem = storedForU1();
  let release!: () => void;
  const slow = new Promise<void>((r) => (release = r));
  const load = mem.loadSnapshot.bind(mem);
  mem.loadSnapshot = async () => {
    await slow;
    return load();
  };
  // u2's answer arrives while the stored replica is still being read.
  const server = new Server({ userId: "u2", tenantId: null }, true);
  const engine = makeEngine(mem, server);
  const started = engine.start().catch(() => {});
  await tick(5);
  // A session read made meanwhile waits for the stored replica.
  const read = engine.notifySessionChanged();
  await tick(10);
  engine.stop();
  await read;
  await tick(20);
  release();
  await started;
  await tick(50);
  expect(rowsMatchTag(mem)).toBe(true);
  // A later run as u2 does not show u1's rows.
  const next = makeEngine(mem, new Server({ userId: "u2", tenantId: null }, true));
  await next.start();
  expect(titles(next)).toEqual([]);
});

test("a batch queued right before a reset is not stored after the reset deletes the rows", async () => {
  const mem = storedForU1();
  const engine = makeEngine(mem, new Server({ userId: "u1", tenantId: null }, true));
  await engine.start();
  await tick(20);
  const internals = engine as unknown as {
    enqueueApply(changes: unknown[], cursor: { last_seq: number }): Promise<void>;
  };
  const applied = internals.enqueueApply(
    [{ seq: 50, entity: "Note", row_id: "late", kind: "insert", data: { id: "late", title: "late", owner: "u1" }, timestamp: "" }],
    { last_seq: 50 },
  );
  const reset = engine.resetReplica();
  await applied;
  await reset;
  await tick(20);
  expect(engine.store.get("Note", "late")).toBeNull();
  expect(mem.entities.get("Note")?.has("late") ?? false).toBe(false);
  expect(mem.cursor?.last_seq ?? 0).not.toBe(50);
});

test("a demoted leader's tag write does not replace the new leader's tag", async () => {
  const mem = storedForU1();
  const server = new Server({ userId: "u1", tenantId: null }, true);
  const first = makeEngine(mem, server);
  await first.start();
  await tick(20);
  // The first engine's next tag write waits inside storage.
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  let reached = false;
  const saveTag = mem.saveTag.bind(mem);
  mem.saveTag = async (tag, expected, clear) => {
    if (!reached && tag.userId === "u1" && tag.tenantId === "org-x") {
      reached = true;
      await gate;
    }
    return saveTag(tag, expected, clear);
  };
  server.session = { userId: "u1", tenantId: "org-x" };
  const changed = first.notifySessionChanged();
  for (let i = 0; i < 100 && !reached; i++) await tick(2);
  expect(reached).toBe(true);
  // Another tab leads now, for u2.
  hooksOf(first).onDemote();
  const second = makeEngine(mem, new Server({ userId: "u2", tenantId: null }, true));
  await second.start();
  await tick(20);
  expect(mem.tag?.userId).toBe("u2");
  release();
  await changed;
  await tick(20);
  expect(mem.tag?.userId).toBe("u2");
  expect(rowsMatchTag(mem)).toBe(true);
});

test("a promoted follower checks the stored tag before it stores rows", async () => {
  const mem = storedForU1();
  const server = new Server({ userId: "u1", tenantId: null }, true);
  const engine = makeEngine(mem, server);
  await engine.start();
  await tick(20);
  hooksOf(engine).onDemote();
  // The leader resets: storage is emptied and its tag removed.
  mem.entities.clear();
  mem.cursor = null;
  mem.identity = undefined;
  hooksOf(engine).onResetReceived(false);
  // This tab leads again and pulls a row.
  const serve = server.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).includes("/api/sync/pull")) {
      return Response.json({
        changes: [{ seq: 60, entity: "Note", row_id: "p1", kind: "insert", data: { id: "p1", title: "pulled", owner: "u1" }, timestamp: "" }],
        cursor: { last_seq: 60 },
        has_more: false,
      });
    }
    return serve(input, init);
  }) as typeof fetch;
  hooksOf(engine).onLatePromote();
  await tick(100);
  // Rows are never stored without a tag.
  expect(mem.rows("Note").length === 0 || mem.tag !== undefined).toBe(true);
  expect(rowsMatchTag(mem)).toBe(true);
});

test("a failed storage read of a stopped run does not let the next run's session answer skip its stored rows", async () => {
  const mem = storedForU1();
  let failFirst!: () => void;
  const firstRead = new Promise<void>((r) => (failFirst = r));
  let releaseSecond!: () => void;
  const secondRead = new Promise<void>((r) => (releaseSecond = r));
  const load = mem.loadSnapshot.bind(mem);
  let reads = 0;
  mem.loadSnapshot = async () => {
    reads += 1;
    if (reads === 1) {
      await firstRead;
      throw new Error("read failed");
    }
    await secondRead;
    return load();
  };
  const server = new Server({ userId: "u2", tenantId: null }, true);
  const engine = makeEngine(mem, server);
  const firstStart = engine.start().catch(() => {});
  await tick(5);
  engine.stop();
  const secondStart = engine.start();
  await tick(5);
  failFirst();
  await firstStart;
  await tick(20);
  releaseSecond();
  const result = await Promise.race([secondStart.then(() => "started"), tick(2000).then(() => "stalled")]);
  expect(result).toBe("started");
  await tick(20);
  expect(titles(engine)).toEqual([]);
  expect(rowsMatchTag(mem)).toBe(true);
});

test("a snapshot that cannot be read shows nothing and stores nothing this run", async () => {
  const mem = storedForU1();
  mem.loadSnapshot = async () => {
    throw new Error("read failed");
  };
  const engine = makeEngine(mem, new Server({ userId: "u2", tenantId: null }, true));
  await engine.start();
  await tick(20);
  expect(titles(engine)).toEqual([]);
  expect(mem.tag?.userId).toBe("u1");
  expect(mem.rows("Note").map((r) => r.id)).toEqual(["n1"]);
});

test("offline with the stored identity assumed, pulled rows are not stored until a session answer", async () => {
  const mem = storedForU1();
  const server = new Server({ userId: "u2", tenantId: null }, true);
  // The session read fails; the pull works and returns u2's row.
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/api/auth/me")) throw new TypeError("network down");
    if (url.includes("/api/sync/pull")) {
      return Response.json({
        changes: [{ seq: 50, entity: "Note", row_id: "b1", kind: "insert", data: { id: "b1", title: "u2's", owner: "u2" }, timestamp: "" }],
        cursor: { last_seq: 50 },
        has_more: false,
      });
    }
    return server.fetch(input, init);
  }) as typeof fetch;
  const engine = new SyncEngine({
    baseUrl: "http://stored-replica.invalid",
    transport: "poll",
    pollInterval: 1e9,
    persistence: mem,
    multiTab: false,
    reconcileOnVisibility: false,
  });
  engines.push(engine);
  await engine.start();
  await tick(50);
  expect(mem.entities.get("Note")?.has("b1") ?? false).toBe(false);
  expect(mem.cursor?.last_seq).toBe(42);
});

test("the first tenant of the same user keeps the stored rows", async () => {
  const mem = stored({ userId: "u1", tenantId: null });
  const engine = makeEngine(mem, new Server({ userId: "u1", tenantId: "org-a" }, true));
  await engine.start();
  await tick(20);
  expect(titles(engine)).toEqual(["stored"]);
  expect(mem.clears).toBe(0);
  expect(owner(mem)).toEqual({ userId: "u1", tenantId: "org-a" });
});

/** A note row from the server, with the tenant it was read in. */
const serverNote = (seq: number, id: string, owner: string, tenant: string | null = null) => ({
  seq,
  entity: "Note",
  row_id: id,
  kind: "insert",
  data: { id, title: id, owner, tenant },
  timestamp: "",
});

test("two engines that tag one replica with different first tenants do not store both tenants' rows under one tag", async () => {
  const mem = storedForU1();
  mem.identity = { userId: "u1", tenantId: null, replica: "r1" };
  // Both engines read the tag before either one writes it.
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  let reads = 0;
  const loadIdentity = mem.loadIdentity.bind(mem);
  mem.loadIdentity = async () => {
    const tag = await loadIdentity();
    reads += 1;
    if (reads <= 2) await gate;
    return tag;
  };
  const tenants: Record<string, string> = { "a.invalid": "org-a", "b.invalid": "org-b" };
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = new URL(String(input));
    const tenant = tenants[url.host];
    if (url.pathname.includes("/api/auth/me")) {
      return Response.json({ user_id: "u1", tenant_id: tenant, is_admin: false, roles: [] });
    }
    if (url.pathname.includes("/api/sync/pull")) {
      return Response.json({ changes: [serverNote(50, `${tenant}-row`, "u1", tenant)], cursor: { last_seq: 50 }, has_more: false });
    }
    return new Response("{}", { status: 200 });
  }) as typeof fetch;
  const make = (host: string) => {
    const engine = new SyncEngine({
      baseUrl: `http://${host}`,
      transport: "poll",
      pollInterval: 1e9,
      persistence: mem,
      multiTab: false,
      reconcileOnVisibility: false,
    });
    engines.push(engine);
    return engine;
  };
  const a = make("a.invalid").start();
  const b = make("b.invalid").start();
  for (let i = 0; i < 200 && reads < 2; i++) await tick(2);
  expect(reads).toBe(2);
  release();
  await Promise.all([a, b]);
  await tick(50);
  const tag = mem.tag;
  const tenantsStored = mem.rows("Note").flatMap((r) => (r.tenant == null ? [] : [r.tenant]));
  expect(tenantsStored.every((t) => t === tag?.tenantId)).toBe(true);
});

test("a reset with no session answer deletes the stored rows", async () => {
  const mem = storedForU1();
  const engine = makeEngine(mem, new Server(null, true));
  await engine.start();
  await tick(20);
  expect(titles(engine)).toEqual(["stored"]);
  await engine.resetReplica({ wipeMutations: true });
  expect(mem.rows("Note")).toEqual([]);
  engine.stop();
  const next = makeEngine(mem, new Server(null, true));
  await next.start();
  await tick(20);
  expect(titles(next)).toEqual([]);
});

test("a replica another engine replaced after this run read it is not advanced from the old snapshot", async () => {
  const mem = storedForU1();
  const server = new Server({ userId: "u1", tenantId: null });
  const serve = server.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).includes("/api/sync/pull")) {
      return Response.json({ changes: [], cursor: { last_seq: 50 }, has_more: false });
    }
    return serve(input, init);
  }) as typeof fetch;
  const engine = new SyncEngine({
    baseUrl: "http://stored-replica.invalid",
    transport: "poll",
    pollInterval: 1e9,
    persistence: mem,
    multiTab: false,
    reconcileOnVisibility: false,
  });
  engines.push(engine);
  const started = engine.start();
  for (let i = 0; i < 200 && server.meReads === 0; i++) await tick(2);
  // Another engine of the same user resets the stored replica.
  expect(await mem.saveTag({ userId: "u1", tenantId: null, replica: "r2" }, "", true)).toBe(true);
  server.answer();
  await started;
  await tick(50);
  // Storage never holds a cursor with none of the rows below it.
  expect(mem.cursor === null || mem.rows("Note").length > 0).toBe(true);
});

test("an earlier start's storage read that ends late does not change what the current start read", async () => {
  const mem = new MemoryPersistence();
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  const load = mem.loadSnapshot.bind(mem);
  let reads = 0;
  mem.loadSnapshot = async () => {
    const snapshot = await load();
    reads += 1;
    if (reads === 1) await gate;
    return snapshot;
  };
  const server = new Server({ userId: "u1", tenantId: null });
  const engine = makeEngine(mem, server);
  const stale = engine.start().catch(() => {});
  await tick(5);
  engine.stop();
  // Rows with no tag appear in storage before the next start.
  mem.cursor = { last_seq: 7 };
  mem.entities.set("Note", new Map([["old", { id: "old", title: "untagged" }]]));
  const current = engine.start();
  for (let i = 0; i < 200 && server.meReads === 0; i++) await tick(2);
  release();
  await stale;
  server.answer();
  await current;
  await tick(20);
  expect(titles(engine)).toEqual([]);
});

test("a settle still running when the engine stops does not change another engine's replica", async () => {
  const mem = storedForU1();
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  let reached = false;
  const loadIdentity = mem.loadIdentity.bind(mem);
  mem.loadIdentity = async () => {
    if (!reached) {
      reached = true;
      await gate;
    }
    return loadIdentity();
  };
  const engine = makeEngine(mem, new Server({ userId: "u1", tenantId: null }, true));
  const started = engine.start();
  for (let i = 0; i < 200 && !reached; i++) await tick(2);
  expect(reached).toBe(true);
  engine.stop();
  // Another engine stores u2's replica.
  expect(await mem.saveTag({ userId: "u2", tenantId: null, replica: "r9" }, "", true)).toBe(true);
  expect(await mem.commit("r9", [serverNote(60, "b1", "u2") as never], { last_seq: 60 })).toBe(true);
  release();
  await started;
  await tick(50);
  expect(mem.tag?.userId).toBe("u2");
  expect(mem.rows("Note").map((r) => r.id)).toEqual(["b1"]);
});

test("a stored replica that cannot be read leaves the stored write queue working", async () => {
  const mem = storedForU1();
  mem.loadSnapshot = async () => {
    throw new Error("read failed");
  };
  const engine = makeEngine(mem, new Server(null, true));
  await engine.start();
  void engine.insert("Note", { title: "offline" }).catch(() => {});
  await tick(50);
  expect(mem.queued.map((m) => m.change.data?.title)).toEqual(["offline"]);
});

test("replica ids are made without Web Crypto (React Native with no polyfill)", () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  Object.defineProperty(globalThis, "crypto", { value: undefined, configurable: true });
  try {
    const ids = new Set(Array.from({ length: 50 }, () => randomId()));
    expect(ids.size).toBe(50);
  } finally {
    if (original) Object.defineProperty(globalThis, "crypto", original);
  }
});
