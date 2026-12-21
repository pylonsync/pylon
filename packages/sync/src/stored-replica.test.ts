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

class MemoryPersistence implements ReplicaPersistence {
  entities = new Map<string, Map<string, Row>>();
  cursor: SyncCursor | null = null;
  identity: StoredIdentity | undefined = undefined;
  queued: PendingMutation[] = [];
  clears = 0;

  async open(): Promise<void> {}
  async loadSnapshot() {
    const entities: Record<string, Row[]> = {};
    for (const [e, rows] of this.entities) entities[e] = [...rows.values()];
    return { entities, cursor: this.cursor, hadCache: this.entities.size > 0 || this.cursor != null };
  }
  async loadIdentity() {
    return this.identity;
  }
  async saveIdentity(userId: string | null, tenantId?: string | null) {
    this.identity = tenantId === undefined ? { userId } : { userId, tenantId };
    return true;
  }
  async saveCursor(cursor: SyncCursor) {
    this.cursor = cursor;
    return true;
  }
  async saveRow(entity: string, id: string, data: Row) {
    let m = this.entities.get(entity);
    if (!m) this.entities.set(entity, (m = new Map()));
    m.set(id, data);
    return true;
  }
  async deleteRow(entity: string, id: string) {
    this.entities.get(entity)?.delete(id);
    return true;
  }
  async clear() {
    this.clears += 1;
    this.entities.clear();
    this.cursor = null;
    return true;
  }
  mutationPersistence(): MutationQueuePersistence {
    return {
      saveAll: async (mutations) => {
        this.queued = mutations.map((m) => ({ ...m }));
      },
      loadAll: async () => this.queued.map((m) => ({ ...m })),
    };
  }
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
  expect(mem.identity).toEqual({ userId: "u2", tenantId: null });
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
  expect(mem.identity).toEqual({ userId: "u1", tenantId: "org-b" });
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
  expect(mem.identity).toEqual({ userId: "u1", tenantId: "org-a" });
});

test("an untagged replica is kept and tagged", async () => {
  const mem = stored(undefined);
  const engine = makeEngine(mem, new Server({ userId: "u2", tenantId: null }, true));
  await engine.start();
  expect(titles(engine)).toEqual(["stored"]);
  expect(mem.identity).toEqual({ userId: "u2", tenantId: null });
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
  expect(mem.identity).toEqual({ userId: "u2", tenantId: null });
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
  expect(mem.identity).toEqual({ userId: "u1", tenantId: "org-a" });
  server.session = { userId: "u1", tenantId: "org-b" };
  await engine.notifySessionChanged();
  await tick(20);
  expect(mem.identity).toEqual({ userId: "u1", tenantId: "org-b" });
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
  expect(mem.identity).toEqual({ userId: "u1", tenantId: null });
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
  const save = mem.saveIdentity.bind(mem);
  mem.saveIdentity = async (userId, tenantId) => (userId === "u2" ? false : save(userId, tenantId));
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
  expect(mem.identity?.userId).not.toBe("u2");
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

test("batch row writes also wait for a confirmed tag", async () => {
  const mem = stored({ userId: "u1", tenantId: null }) as MemoryPersistence & {
    saveBatch: (rows: { entity: string; row_id: string; kind: string; data?: Row }[], cursor: SyncCursor | null) => Promise<boolean>;
  };
  mem.saveBatch = async (rows, cursor) => {
    for (const r of rows) if (r.data) await mem.saveRow(r.entity, r.row_id, r.data);
    if (cursor) mem.cursor = cursor;
    return true;
  };
  const save = mem.saveIdentity.bind(mem);
  mem.saveIdentity = async (userId, tenantId) => (userId === "u2" ? false : save(userId, tenantId));
  const server = new Server({ userId: "u1", tenantId: null }, true);
  const serve = server.fetch;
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
    return serve(input, init);
  }) as typeof fetch;
  const engine = makeEngine(mem, server);
  await engine.start();
  server.session = { userId: "u2", tenantId: null };
  await engine.notifySessionChanged();
  await tick(50);
  expect(titles(engine)).toEqual(["u2's"]);
  expect(mem.entities.get("Note")?.has("b1") ?? false).toBe(false);
  expect(mem.cursor?.last_seq ?? 0).not.toBe(50);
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
