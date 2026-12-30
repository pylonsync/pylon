// Rows, queued writes and files stay with the user they belong to when
// another person uses the same device.

import "fake-indexeddb/auto";
import { afterEach, describe, expect, test } from "bun:test";

import {
  SyncEngine, createWriteThroughStorage, generateId,
  type ReplicaPersistence, type Row, type SyncCursor, type SyncEngineConfig,
} from "./index";
import type { MutationQueuePersistence, PendingMutation } from "./mutation-queue";
import { fingerprint } from "./storage";
import { SseTransport } from "./transports";
import type { TransportHost } from "./transports";
import { uploadBytes } from "./upload";
import {
  MemoryUploadStore,
  UploadManager,
  UploadRejectedError,
  type QueuedUpload,
  type UploadManagerHost,
} from "./upload-queue";

class Disk implements ReplicaPersistence {
  entities = new Map<string, Map<string, Row>>();
  cursor: SyncCursor | null = null;
  identity: string | null | undefined = undefined;
  queued: PendingMutation[] = [];
  /** Every call that changes the stored replica, in order. */
  calls: string[] = [];
  failIdentity = false;
  failClear = false;
  async open() {}
  async loadSnapshot() {
    const entities: Record<string, Row[]> = {};
    for (const [name, rows] of this.entities) entities[name] = [...rows.values()];
    return { entities, cursor: this.cursor, hadCache: this.entities.size > 0 || this.cursor !== null };
  }
  async loadIdentity() {
    return this.identity;
  }
  async saveIdentity(userId: string | null) {
    if (this.failIdentity) return false;
    this.calls.push(`identity ${userId}`);
    this.identity = userId;
    return true;
  }
  async saveCursor(cursor: SyncCursor) {
    this.cursor = cursor;
    return true;
  }
  async saveRow(entity: string, id: string, data: Row) {
    this.calls.push(`row ${id}`);
    this.seed(entity, { ...data, id });
    return true;
  }
  async deleteRow(entity: string, id: string) {
    this.calls.push(`delete ${id}`);
    this.entities.get(entity)?.delete(id);
    return true;
  }
  async clear() {
    if (this.failClear) return false;
    this.calls.push("clear");
    this.entities.clear();
    this.cursor = null;
    this.identity = undefined;
    return true;
  }
  mutationPersistence(): MutationQueuePersistence {
    return {
      saveAll: async (all) => {
        this.queued = structuredClone(all);
      },
      loadAll: async () => structuredClone(this.queued),
    };
  }
  seed(entity: string, row: Row) {
    if (!this.entities.has(entity)) this.entities.set(entity, new Map());
    this.entities.get(entity)!.set(row.id as string, row);
  }
  ids(entity: string): string[] {
    return [...(this.entities.get(entity)?.keys() ?? [])];
  }
}

type Push = { changes: { row_id: string }[]; expected_user?: string | null };

/** A server for one signed-in user at a time. */
class Server {
  me: Record<string, unknown> | null = { user_id: "uA" };
  rows: Row[] = [];
  seq = 10;
  pulls = 0;
  meReads = 0;
  pushes: Push[] = [];
  /** The user the server resolves requests to, when `me` is behind. */
  caller: string | null | undefined = undefined;
  fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const json = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (url.includes("/api/auth/me")) {
      this.meReads += 1;
      return this.me ? json(this.me) : json({}, 503);
    }
    if (url.includes("/api/sync/pull")) {
      this.pulls += 1;
      const since = Number(new URL(url).searchParams.get("since"));
      const changes =
        since === 0
          ? this.rows.map((data) => ({
              seq: 0, entity: "Note", row_id: data.id, kind: "insert", data, timestamp: "",
            }))
          : [];
      return json({
        changes, cursor: { last_seq: this.seq }, has_more: false,
        ...(since === 0 ? { snapshot: true, snapshot_entities: ["Note"] } : {}),
      });
    }
    if (url.includes("/api/sync/push")) {
      const body = JSON.parse(String(init?.body)) as Push;
      this.pushes.push(body);
      const caller = this.caller === undefined ? this.me?.user_id : this.caller;
      if (body.expected_user !== undefined && body.expected_user !== caller) {
        return json({ error: { code: "SESSION_CHANGED", message: "Another user is signed in." } }, 409);
      }
      return json({
        applied: body.changes.length,
        errors: [],
        results: body.changes.map((c) => ({
          op_id: (c as { op_id?: string }).op_id, row_id: c.row_id, status: "applied", seq: this.seq,
        })),
        cursor: { last_seq: this.seq },
      });
    }
    return json([]);
  }) as unknown as typeof fetch;
  pushed(): string[] {
    return this.pushes.flatMap((p) => p.changes.map((c) => c.row_id));
  }
}

const realFetch = globalThis.fetch;
const engines: SyncEngine[] = [];
afterEach(() => {
  for (const engine of engines.splice(0)) engine.stop();
  globalThis.fetch = realFetch;
});

function open(server: Server, disk?: Disk, extra: Partial<SyncEngineConfig> = {}): SyncEngine {
  globalThis.fetch = server.fetch;
  const engine = new SyncEngine({
    baseUrl: "http://account-switch.invalid",
    ...(disk ? { persistence: disk } : { persist: false }),
    multiTab: false,
    transport: "poll",
    pollInterval: 1e9,
    ...extra,
  });
  engines.push(engine);
  return engine;
}

type Internals = {
  isMultiTabLeader: boolean;
  broadcastToTabs(p: unknown): void;
  multiTabHooks(): {
    onSessionReceived(s: unknown): void;
    onRowRevokedReceived(entity: string, id: string, seq: number): void;
    onMutationsForwarded(ops: PendingMutation[]): void;
    onDemote(): void;
    onLatePromote(): void;
  };
  handleRowRevocation(entity: string, id: string, seq: number): void;
  sessionChain: Promise<void>;
  enqueueApply(changes: unknown[], cursor?: SyncCursor, opts?: object): Promise<void>;
};
const inside = (engine: SyncEngine) => engine as unknown as Internals;

const settle = (ms = 20) => new Promise((r) => setTimeout(r, ms));
async function until(cond: () => boolean, ms = 3000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error("timed out");
    await settle(5);
  }
}

const noteIds = (engine: SyncEngine) => engine.store.list("Note").map((r) => r.id).sort();
const session = (userId: string | null, extra: object = {}) => ({
  userId, tenantId: null, isAdmin: false, roles: [], ...extra,
});
function write(rowId: string, fields: Partial<PendingMutation>): PendingMutation {
  const id = `op-${rowId}`;
  return {
    id,
    change: { op_id: id, entity: "Note", row_id: rowId, kind: "insert", data: { id: rowId, text: "secret" } },
    status: "pending",
    createdAt: 1,
    queuedAt: 1,
    ...fields,
  };
}

describe("the stored replica", () => {
  test("is tagged with its user before the first row is stored", async () => {
    const server = new Server();
    server.rows = [{ id: "a1" }];
    const disk = new Disk();
    await open(server, disk).start();
    await until(() => disk.ids("Note").length === 1);
    expect(disk.calls.indexOf("identity uA")).toBeLessThan(disk.calls.indexOf("row a1"));
    expect(disk.identity).toBe("uA");
  });

  test("without a tag it is dropped once the session is known", async () => {
    const server = new Server();
    server.me = { user_id: "uB" };
    server.rows = [{ id: "b1" }];
    const disk = new Disk();
    disk.seed("Note", { id: "a1" });
    disk.cursor = { last_seq: 5 };
    const engine = open(server, disk);
    await engine.start();
    expect(noteIds(engine)).toEqual(["b1"]);
    await until(() => disk.ids("Note").join() === "b1");
    expect(disk.identity).toBe("uB");
    expect(server.pulls).toBe(1);
  });

  test("a first session answer after startup drops another user's rows", async () => {
    const server = new Server();
    server.me = null;
    const disk = new Disk();
    disk.identity = "uA";
    disk.seed("Note", { id: "a1" });
    disk.cursor = { last_seq: 5 };
    const engine = open(server, disk);
    await engine.start();
    // The session cannot be read: the rows stay, as when offline.
    expect(noteIds(engine)).toEqual(["a1"]);
    server.me = { user_id: "uB" };
    server.rows = [{ id: "b1" }];
    await engine.refreshResolvedSession();
    expect(noteIds(engine)).toEqual(["b1"]);
    await until(() => disk.ids("Note").join() === "b1");
    expect(disk.identity).toBe("uB");
  });

  test("a session answer before the storage is read keeps another user's rows out", async () => {
    const server = new Server();
    server.me = { user_id: "uB" };
    const disk = new Disk();
    disk.identity = "uA";
    disk.seed("Note", { id: "a1" });
    disk.cursor = { last_seq: 5 };
    let opened!: () => void;
    disk.open = () => new Promise<void>((r) => (opened = r));
    const engine = open(server, disk);
    const seen = new Set<string>();
    engine.store.subscribe(() => noteIds(engine).forEach((id) => seen.add(id as string)));
    const starting = engine.start();
    await engine.refreshResolvedSession();
    opened();
    await starting;
    expect([...seen]).toEqual([]);
    await until(() => disk.identity === "uB");
    expect(disk.ids("Note")).toEqual([]);
  });

  test("rows pulled while nobody is known are stored only once the user is", async () => {
    const server = new Server();
    server.me = null;
    server.rows = [{ id: "a1" }];
    const disk = new Disk();
    const engine = open(server, disk);
    await engine.start();
    expect(noteIds(engine)).toEqual(["a1"]);
    expect(disk.calls).toEqual([]);
    expect(disk.cursor).toBeNull();
    server.me = { user_id: "uA" };
    await engine.refreshResolvedSession();
    await until(() => disk.ids("Note").join() === "a1" && disk.cursor?.last_seq === 10);
    expect(disk.identity).toBe("uA");
  });

  test("rows pulled as an unknown user are replaced, also when the stored tag names the next one", async () => {
    const server = new Server();
    // The cookie is B's during the pull, and A's when the session is read.
    server.me = null;
    server.rows = [{ id: "b1" }];
    const disk = new Disk();
    disk.identity = "uA";
    const engine = open(server, disk);
    await engine.start();
    expect(noteIds(engine)).toEqual(["b1"]);
    server.me = { user_id: "uA" };
    server.rows = [{ id: "a1" }];
    await engine.refreshResolvedSession();
    await until(() => noteIds(engine).join() === "a1" && disk.ids("Note").join() === "a1");
    expect(disk.calls).not.toContain("row b1");
    expect(disk.identity).toBe("uA");
  });

  test("no row is stored while the tag cannot be saved", async () => {
    const server = new Server();
    server.rows = [{ id: "a1" }];
    const disk = new Disk();
    disk.failIdentity = true;
    const engine = open(server, disk);
    await engine.start();
    await settle();
    expect(disk.ids("Note")).toEqual([]);
    expect(disk.cursor).toBeNull();
    // The storage works again: the next change stores the whole replica.
    disk.failIdentity = false;
    await inside(engine).enqueueApply([
      { seq: 11, entity: "Note", row_id: "a2", kind: "insert", data: { id: "a2" }, timestamp: "" },
    ]);
    expect(disk.ids("Note").sort()).toEqual(["a1", "a2"]);
    expect(disk.cursor!.last_seq).toBe(11);
  });

  test("another user's rows that cannot be cleared are never tagged as this user's", async () => {
    const server = new Server();
    server.me = { user_id: "uB" };
    server.rows = [{ id: "b1" }];
    const disk = new Disk();
    disk.identity = "uA";
    disk.seed("Note", { id: "a1" });
    disk.cursor = { last_seq: 5 };
    disk.failClear = true;
    const engine = open(server, disk);
    await engine.start();
    await settle();
    expect(noteIds(engine)).toEqual(["b1"]);
    expect(disk.identity).toBe("uA");
    expect(disk.ids("Note")).toEqual(["a1"]);
    disk.failClear = false;
    await inside(engine).enqueueApply([
      { seq: 11, entity: "Note", row_id: "b2", kind: "insert", data: { id: "b2" }, timestamp: "" },
    ]);
    expect(disk.identity).toBe("uB");
    expect(disk.ids("Note").sort()).toEqual(["b1", "b2"]);
  });

  test("the same user keeps the stored rows and pulls only what changed", async () => {
    const server = new Server();
    const disk = new Disk();
    disk.identity = "uA";
    disk.seed("Note", { id: "a1" });
    disk.cursor = { last_seq: 5 };
    const engine = open(server, disk);
    await engine.start();
    expect(noteIds(engine)).toEqual(["a1"]);
    expect(disk.calls).not.toContain("clear");
  });
});

describe("the first rows on screen", () => {
  const disk = () => {
    const d = new Disk();
    d.identity = "uA";
    d.seed("Note", { id: "a1" });
    d.cursor = { last_seq: 5 };
    d.queued = [write("mine", { owner: "uA" })];
    return d;
  };
  /** The ids shown before the session answers, and after. */
  async function shown(user: string | null, stored: Disk, extra: Partial<SyncEngineConfig> = {}) {
    const server = new Server();
    const engine = open(server, stored, extra);
    let answer!: () => void;
    const asked = new Promise<void>((r) => (answer = r));
    const fetchNow = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/api/auth/me")) await asked;
      return fetchNow(input, init);
    }) as typeof fetch;
    server.me = { user_id: user };
    const starting = engine.start();
    await settle();
    const before = noteIds(engine);
    answer();
    await starting;
    return { before, after: noteIds(engine), engine, server };
  }
  const page = (user_id: string | null) => {
    (globalThis as { document?: unknown }).document = {
      getElementById: () => ({ textContent: JSON.stringify({ props: { auth: { user_id } } }) }),
    };
  };
  afterEach(() => {
    delete (globalThis as { document?: unknown }).document;
  });

  test("are the stored ones when nothing says who is signed in", async () => {
    expect((await shown("uA", disk())).before).toEqual(["a1", "mine"]);
    page(null);
    expect((await shown("uA", disk())).before).toEqual(["a1", "mine"]);
  });

  test("are not another user's when the page names the user", async () => {
    page("uB");
    const stored = disk();
    const b = await shown("uB", stored);
    expect(b.before).toEqual([]);
    expect(b.after).toEqual([]);
    expect(b.engine.outbox().pending).toEqual([]);
    await until(() => stored.identity === "uB" && stored.ids("Note").length === 0);
  });

  test("come back when the page was wrong about the user", async () => {
    page("uB");
    const stored = disk();
    const a = await shown("uA", stored);
    expect(a.before).toEqual([]);
    expect(a.after).toContain("a1");
    expect(a.server.pushed()).toEqual(["mine"]);
    expect(stored.calls).not.toContain("clear");
    expect(a.engine.getCursor().last_seq).toBeGreaterThanOrEqual(5);
  });

  test("follow the user that the server last named for the token", async () => {
    const values: Record<string, string> = { pylon_token: "tB" };
    const storage = createWriteThroughStorage(values, (k, v) => {
      if (v === null) delete values[k];
      else values[k] = v;
    });
    expect((await shown("uB", disk(), { storage })).before).toEqual(["a1", "mine"]);
    expect(Object.values(values).filter((v) => v.includes("tB"))).toEqual(["tB"]);
    expect((await shown("uB", disk(), { storage })).before).toEqual([]);
    storage.set("pylon_token", "tA");
    expect((await shown("uA", disk(), { storage })).before).toEqual(["a1", "mine"]);
  });
});

describe("a session that changes", () => {
  /** A snapshot of three rows, one per page. Only the user who started it
   *  can read on. */
  function paged(server: Server) {
    const inner = server.fetch;
    const answers: number[] = [];
    let refuse = 0;
    server.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      if (!url.pathname.endsWith("/api/sync/pull") || url.searchParams.get("since") !== "0") {
        return inner(input, init);
      }
      const user = String(server.caller === undefined ? server.me?.user_id : server.caller);
      const [owner = user, at = "0"] = (url.searchParams.get("snapshot_after") ?? "").split(".").filter(Boolean);
      if (owner !== user || (at !== "0" && refuse-- > 0)) {
        answers.push(410);
        return Response.json({ error: { code: "RESYNC_REQUIRED", message: "" } }, { status: 410 });
      }
      answers.push(200);
      const n = Number(at);
      const last = n === 2;
      return Response.json({
        changes: [{ seq: 0, entity: "Note", row_id: `${user}${n}`, kind: "insert", data: { id: `${user}${n}` }, timestamp: "" }],
        cursor: { last_seq: last ? 10 : 0 }, has_more: false, snapshot: true, snapshot_entities: ["Note"],
        ...(last ? {} : { snapshot_after: `${user}.${n + 1}` }),
      });
    }) as unknown as typeof fetch;
    return {
      answers,
      refuseNext: (n: number) => {
        refuse = n;
      },
    };
  }

  test("during a snapshot stores the new user's rows under the new user", async () => {
    const server = new Server();
    paged(server);
    const disk = new Disk();
    const tags = new Map<string, string | null | undefined>();
    const save = disk.saveRow.bind(disk);
    disk.saveRow = async (entity, id, data) => {
      tags.set(id, disk.identity);
      return save(entity, id, data);
    };
    const engine = open(server, disk);
    const fetchNow = globalThis.fetch;
    let pulls = 0;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      // Another tab signs in as B after the first page.
      if (String(input).includes("/api/sync/pull") && ++pulls === 2) server.me = { user_id: "uB" };
      return fetchNow(input, init);
    }) as typeof fetch;
    let dropped = 0;
    engine.createInfiniteQuery("Note").subscribe(() => {
      dropped += 1;
    });
    await engine.start();
    await until(() => noteIds(engine).join() === "uB0,uB1,uB2" && engine.isSynced());
    await until(() => disk.ids("Note").length === 3);
    expect(engine.resolvedSession().userId).toBe("uB");
    expect(disk.identity).toBe("uB");
    expect(dropped).toBeGreaterThan(0);
    for (const [id, tag] of tags) expect(id.startsWith(tag!)).toBe(true);
  });

  test("a snapshot that another server refuses to continue completes later", async () => {
    const server = new Server();
    const { answers, refuseNext } = paged(server);
    refuseNext(1);
    const engine = open(server);
    await engine.start();
    await until(() => noteIds(engine).join() === "uA0,uA1,uA2" && engine.isSynced());
    expect(answers.filter((s) => s === 410)).toHaveLength(1);
  });

  test("a same-user reset keeps a queued insert on screen", async () => {
    const server = new Server();
    const engine = open(server);
    await engine.start();
    const inner = globalThis.fetch;
    let gone = true;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/api/sync/push")) return new Response("{}", { status: 503 });
      if (String(input).includes("/api/sync/pull") && gone) {
        gone = false;
        return Response.json({ error: { code: "RESYNC_REQUIRED", message: "" } }, { status: 410 });
      }
      return inner(input, init);
    }) as typeof fetch;
    const id = await engine.insert("Note", { text: "offline" });
    server.rows = [{ id: "a1" }];
    await engine.pull();
    expect(engine.pendingCount()).toBe(1);
    expect(engine.store.list("Note").map((r) => r.text ?? r.id).sort()).toEqual(["a1", "offline"]);
    expect(id).toBeDefined();
  });

  test("sessionReplaced keeps queued writes: a merged guest's are sent, another account's are not", async () => {
    for (const [next, sent] of [
      [{ user_id: "uA", merged_guest_id: "guest_1" }, ["n1"]],
      [{ user_id: "uA", merged_guest_id: null }, []],
      [{ user_id: "guest_1" }, ["n1"]],
    ] as const) {
      const values: Record<string, string> = { pylon_token: "t1" };
      const storage = createWriteThroughStorage(values, () => {});
      const server = new Server();
      server.me = { user_id: "guest_1" };
      const engine = open(server, undefined, { storage });
      await engine.start();
      engine.mutations.add(write("n1", {}).change, undefined, "guest_1");
      server.rows = [{ id: "a1" }];
      server.me = { ...next };
      storage.set("pylon_token", "t2");
      await engine.sessionReplaced();
      await until(() => engine.isSynced() && noteIds(engine).includes("a1"));
      await settle();
      expect(server.pushed()).toEqual([...sent]);
      // Without a merge the guest's write waits for the guest.
      expect(engine.mutations.pending().map((m) => m.owner)).toEqual(sent.length ? [] : ["guest_1"]);
    }
  });

  test("a guest that the server did not merge keeps its writes", async () => {
    const server = new Server();
    server.me = { user_id: "guest_1", merged_guest_id: null };
    const engine = open(server);
    await engine.start();
    engine.mutations.add(write("n1", {}).change, undefined, "guest_1");
    server.me = { user_id: "uB", merged_guest_id: null };
    await engine.refreshResolvedSession();
    await settle();
    expect(server.pushes).toEqual([]);
    expect(engine.mutations.pending().map((m) => m.owner)).toEqual(["guest_1"]);
  });

  test("an infinite query drops the earlier user's rows and answers", async () => {
    const server = new Server();
    const engine = open(server);
    await engine.start();
    const inner = globalThis.fetch;
    let hold: Promise<void> | null = null;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      if (!url.pathname.endsWith("/cursor")) return inner(input, init);
      const user = String(server.me?.user_id);
      const after = url.searchParams.get("after");
      if (hold) await hold;
      if (after && !after.startsWith(user)) return Response.json({ error: { code: "RESYNC_REQUIRED" } }, { status: 410 });
      const n = after ? Number(after.slice(user.length)) + 1 : 1;
      return Response.json({ data: [{ id: `${user}${n}` }], has_more: true, next_cursor: `${user}${n}` });
    }) as typeof fetch;
    const query = engine.createInfiniteQuery("Note", { pageSize: 1 });
    const ids = () => query.data.map((r) => r.id);
    let changes = 0;
    query.subscribe(() => (changes += 1));
    await query.loadMore();
    expect(ids()).toEqual(["uA1"]);

    // A's answer that arrives after B signed in is not kept.
    let release!: () => void;
    hold = new Promise((r) => (release = r));
    const late = query.loadMore();
    await settle();
    server.me = { user_id: "uB" };
    await engine.refreshResolvedSession();
    expect(ids()).toEqual([]);
    expect(changes).toBe(2);
    hold = null;
    release();
    await late;
    expect(ids()).toEqual([]);
    await query.loadMore();
    await query.loadMore();
    expect(ids()).toEqual(["uB1", "uB2"]);

    // A cookie change that this client has not heard of yet.
    server.me = { user_id: "uC" };
    await query.loadMore();
    await until(() => engine.resolvedSession().userId === "uC");
    expect(ids().filter((id) => !String(id).startsWith("uC"))).toEqual([]);
    await query.loadMore();
    expect(ids().at(-1)).toStartWith("uC");
  });
});

describe("a follower tab", () => {
  async function follower(disk: Disk) {
    const server = new Server();
    server.me = null;
    const engine = open(server, disk);
    await engine.start();
    const tab = inside(engine);
    const sent: { type: string }[] = [];
    tab.broadcastToTabs = (p) => sent.push(p as { type: string });
    const hooks = tab.multiTabHooks();
    hooks.onDemote();
    return { server, engine, tab, hooks, sent };
  }

  test("drops another user's rows when the leader names the user, and reads the leader's", async () => {
    const disk = new Disk();
    disk.identity = "uA";
    disk.seed("Note", { id: "a1" });
    disk.cursor = { last_seq: 5 };
    const { engine, tab, hooks } = await follower(disk);
    expect(noteIds(engine)).toEqual(["a1"]);
    // The leader replaced the stored replica before this tab could hear it.
    disk.entities.clear();
    disk.seed("Note", { id: "b1" });
    disk.identity = "uB";
    disk.cursor = { last_seq: 20 };
    disk.calls = [];
    hooks.onSessionReceived(session("uB"));
    await tab.sessionChain;
    expect(noteIds(engine)).not.toContain("a1");
    await until(() => noteIds(engine).join() === "b1");
    expect(engine.getCursor().last_seq).toBe(20);
    expect(disk.calls).toEqual([]);
  });

  test("drops an infinite query's rows when the leader changes the organization", async () => {
    const { engine, tab, hooks } = await follower(new Disk());
    hooks.onSessionReceived(session("uA", { tenantId: "orgX" }));
    await tab.sessionChain;
    globalThis.fetch = (async () =>
      Response.json({ data: [{ id: "x1" }], has_more: false, next_cursor: null })) as unknown as typeof fetch;
    const query = engine.createInfiniteQuery("Note");
    await query.loadMore();
    expect(query.data).toHaveLength(1);
    hooks.onSessionReceived(session("uA", { tenantId: "orgY" }));
    await tab.sessionChain;
    expect(query.data).toEqual([]);
    expect(query.hasMore).toBe(true);
  });

  test("gives a write made after a new token to that token's user", async () => {
    const { engine, tab, hooks } = await follower(new Disk());
    let current = "a";
    (engine as unknown as { tokenMark(): string | null }).tokenMark = () => current;
    const received = hooks.onSessionReceived as (s: unknown, token?: string | null) => void;
    received(session("uA"), "a");
    await tab.sessionChain;
    current = "b";
    void engine.insert("Note", { text: "of b" });
    expect(engine.mutations.pending()).toMatchObject([{ ownerPending: true, ownerToken: "b" }]);
    received(session("uB"), "b");
    await tab.sessionChain;
    expect(engine.mutations.pending().map((m) => m.owner)).toEqual(["uB"]);
  });

  test("gives a write to a 0.22.110 leader again once its owner is known", async () => {
    const { server: live, engine, tab, hooks, sent } = await follower(new Disk());
    const token = (value: string) =>
      Object.assign(engine, { currentToken: () => value, tokenMark: () => fingerprint(value) });
    token("a");
    live.me = { user_id: "uA" };
    hooks.onSessionReceived(session("uA"));
    await until(() => engine.owner() === "uA");
    token("b");
    live.me = { user_id: "uB" };
    void engine.insert("Note", { text: "of b" });
    await until(() => sent.some((m) => m.type === "mutations"));
    type Ops = { ops: PendingMutation[]; opIds: string[]; type: string };
    const [first] = sent.filter((m) => m.type === "mutations") as Ops[];
    const [op] = first!.ops;
    // That leader stores the change as it is, and none of the write's new fields.
    const stored: PendingMutation = { ...op!, ownerToken: undefined };
    sent.length = 0;
    // The session that leader read before the sign-in names nobody for this token.
    for (const stale of [session(null), session("uA")]) {
      const reads = live.meReads;
      hooks.onSessionReceived(stale);
      await until(() => live.meReads > reads);
      await new Promise((r) => setTimeout(r, 20));
      expect(engine.mutations.pending()).toMatchObject([{ ownerPending: true }]);
      expect(engine.owner()).toBeUndefined();
    }
    // The leader is asked once to read its session again.
    expect(sent.map((m) => m.type)).toEqual(["session-check"]);
    sent.length = 0;
    hooks.onSessionReceived(session("uB"));
    await until(() => sent.length > 1);
    await tab.sessionChain;
    const again = (sent as Ops[]).filter((m) => m.type.startsWith("mutations"));
    expect(again.map((m) => m.type)).toEqual(["mutations-acked", "mutations"]);
    expect(again[0]!.opIds).toEqual([op!.id]);
    expect(again[1]!.ops).toMatchObject([{ id: op!.id, owner: "uB" }]);

    // Both tabs closed before the answer: the stored copy tells its token.
    const disk = new Disk();
    disk.queued = [stored];
    const server = new Server();
    server.me = { user_id: "uB" };
    const next = open(server, disk);
    (next as unknown as { tokenMark(): string | null }).tokenMark = () => fingerprint("b");
    await next.start();
    await next.refreshResolvedSession();
    const queued = next.mutations.pending();
    expect([...server.pushed(), ...queued.map((m) => m.change.row_id)]).toEqual([op!.change.row_id]);
    expect(queued.every((m) => m.ownerToken === fingerprint("b"))).toBe(true);
    expect(JSON.stringify([server.pushes, queued.map((m) => m.change)])).not.toContain("owner_token");
  });

  for (const [leader, mark] of [["a current", null], ["a 0.22.110", undefined]] as const) {
    test(`a write right after a cookie sign-in is the new user's, with ${leader} leader`, async () => {
      const { server, engine, hooks, sent } = await follower(new Disk());
      type Forward = { type: string; ops: PendingMutation[] };
      const forwards = () => (sent as Forward[]).filter((m) => m.type === "mutations").flatMap((m) => m.ops);
      const hear = (user: string) => (hooks.onSessionReceived as (s: unknown, m?: null) => void)(session(user), mark);
      server.me = { user_id: "uA" };
      hear("uA");
      await until(() => engine.owner() === "uA");
      server.me = { user_id: "uB" };
      void engine.notifySessionChanged();
      void engine.insert("Note", { text: "of b" });
      // The leader answers with the session it read before the sign-in.
      hear("uA");
      await new Promise((r) => setTimeout(r, 30));
      expect(engine.mutations.pending()).toMatchObject([{ ownerPending: true }]);
      // A 0.22.110 leader would give it to the user it knows.
      expect(forwards().filter((m) => mark === undefined || !m.ownerPending)).toEqual([]);
      hear("uB");
      await until(() => forwards().some((m) => m.owner === "uB"));
      expect(engine.mutations.pending()).toMatchObject([{ owner: "uB" }]);
    });
  }

  test("with another token of the leader's user settles its writes by the user", async () => {
    const { server, engine, hooks, sent } = await follower(new Disk());
    Object.assign(engine, { currentToken: () => "b", tokenMark: () => fingerprint("b") });
    server.me = { user_id: "uA" };
    void engine.insert("Note", { text: "first" });
    const hear = () =>
      (hooks.onSessionReceived as (s: unknown, m: string) => void)(session("uA"), fingerprint("a"));
    hear();
    await until(() => engine.mutations.pending()[0]?.owner === "uA");
    const last = sent.filter((m) => m.type === "mutations").at(-1) as unknown as { ops: PendingMutation[] };
    expect(last.ops).toMatchObject([{ owner: "uA" }]);
    // Later answers for the leader's token change nothing.
    hear();
    void engine.insert("Note", { text: "second" });
    await until(() => engine.mutations.pending().length === 2);
    expect(engine.mutations.pending().map((m) => m.owner)).toEqual(["uA", "uA"]);
  });

  test("the leader reads the session again before it settles or drops a write of another tab", async () => {
    for (const fields of [{ ownerPending: true, ownerToken: null }, { ownerPending: true }, { owner: "uB" }]) {
      const server = new Server();
      const engine = open(server);
      await engine.start();
      await until(() => engine.owner() === "uA");
      // The other tab signed in as B; this one has not heard of it.
      server.me = { user_id: "uB" };
      inside(engine).multiTabHooks().onMutationsForwarded([write("n1", fields)]);
      await until(() => server.pushes.length > 0);
      expect(server.pushes.map((p) => p.expected_user)).toEqual(["uB"]);
      expect(engine.mutations.pending()).toEqual([]);
      engine.stop();
    }
  });

  test("the leader's own write right after a cookie sign-in is the new user's", async () => {
    const server = new Server();
    const engine = open(server);
    await engine.start();
    await until(() => engine.owner() === "uA");
    server.me = { user_id: "uB" };
    void engine.notifySessionChanged();
    await engine.insert("Note", { text: "of b" });
    await until(() => server.pushes.length > 0);
    expect(server.pushes.map((p) => p.expected_user)).toEqual(["uB"]);
  });

  test("does not write the stored replica", async () => {
    const disk = new Disk();
    disk.identity = "uA";
    const { engine, tab } = await follower(disk);
    disk.calls = [];
    await tab.enqueueApply(
      [{ seq: 30, entity: "Note", row_id: "a3", kind: "insert", data: { id: "a3" }, timestamp: "" }],
      undefined,
      { fromBroadcast: true },
    );
    expect(noteIds(engine)).toEqual(["a3"]);
    expect(disk.calls).toEqual([]);
  });

  test("that takes over replaces a stored replica of another user", async () => {
    const disk = new Disk();
    disk.identity = "uA";
    disk.seed("Note", { id: "a1" });
    disk.cursor = { last_seq: 5 };
    const { server, engine, hooks } = await follower(disk);
    server.me = { user_id: "uB" };
    server.rows = [{ id: "b1" }];
    hooks.onLatePromote();
    await until(() => noteIds(engine).join() === "b1");
    await until(() => disk.ids("Note").join() === "b1" && disk.identity === "uB");
  });

  test("a revoked row leaves every tab", async () => {
    const leader = open(new Server());
    const sent: Record<string, unknown>[] = [];
    inside(leader).broadcastToTabs = (p) => sent.push(p as Record<string, unknown>);
    inside(leader).handleRowRevocation("Note", "n1", 7);
    expect(sent).toContainEqual({ type: "row-revoked", entity: "Note", rowId: "n1", seq: 7 });

    const { engine, tab, hooks, sent: echoed } = await follower(new Disk());
    await tab.enqueueApply(
      [{ seq: 3, entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" }, timestamp: "" }],
      undefined,
      { fromBroadcast: true },
    );
    const evicted: string[] = [];
    engine.addRowEvictionListener((entity, id) => evicted.push(`${entity}/${id}`));
    echoed.length = 0;
    hooks.onRowRevokedReceived("Note", "n1", 7);
    await settle();
    expect(noteIds(engine)).toEqual([]);
    expect(evicted).toEqual(["Note/n1"]);
    expect(echoed.filter((m) => m.type === "row-revoked")).toEqual([]);
  });
});

describe("queued writes", () => {
  test("a stored write of an unknown user stays stored, hidden and not sent", async () => {
    // Version 0.22.110 stored these without a token mark.
    const disk = new Disk();
    disk.queued = [write("n1", { ownerPending: true }), write("n2", { ownerPending: true, ownerToken: null })];
    for (const user of ["uB", "uA", null, "uA"]) {
      const server = new Server();
      server.me = { user_id: user };
      const engine = open(server, disk);
      await engine.start();
      await settle();
      expect(server.pushes).toEqual([]);
      expect(noteIds(engine)).toEqual([]);
      expect(engine.outbox()).toEqual({ pending: [], failed: [] });
      expect(engine.pendingCount()).toBe(0);
      engine.stop();
      expect(disk.queued.map((m) => m.change.data?.text)).toEqual(["secret", "secret"]);
    }
  });

  test("a change of organization keeps a stored write of an unknown user", async () => {
    const server = new Server();
    server.me = { user_id: "uA", tenant_id: "orgX" };
    const disk = new Disk();
    disk.identity = "uA";
    disk.queued = [write("n1", { ownerPending: true })];
    const engine = open(server, disk);
    await engine.start();
    engine.mutations.add(write("mine", {}).change, undefined, "guest_1");
    server.me = { user_id: "uA", tenant_id: "orgY" };
    await engine.refreshResolvedSession();
    await until(() => disk.queued.length === 1);
    expect(disk.queued[0]).toMatchObject({ id: "op-n1", change: { data: { text: "secret" } } });
  });

  test("a stored write without an owner belongs to the stored replica's user", async () => {
    for (const [user, sent] of [["uA", ["n1"]], ["uB", []]] as const) {
      const server = new Server();
      server.me = { user_id: user };
      const disk = new Disk();
      disk.identity = "uA";
      disk.queued = [write("n1", {})];
      await open(server, disk).start();
      await settle();
      expect(server.pushed()).toEqual([...sent]);
    }
  });

  test("a write made before the first answer is sent as the user it names", async () => {
    const server = new Server();
    const disk = new Disk();
    const engine = open(server, disk);
    const starting = engine.start();
    void engine.insert("Note", { text: "early" });
    await starting;
    await until(() => server.pushes.length === 1);
    expect(server.pushes[0]!.expected_user).toBe("uA");
  });

  test("only the stored replica's user sees stored writes before the session answers", async () => {
    const server = new Server();
    server.me = null;
    const disk = new Disk();
    disk.identity = "uA";
    disk.queued = [write("a1", { owner: "uA" }), write("b1", { owner: "uB" })];
    const engine = open(server, disk);
    await engine.start();
    expect(noteIds(engine)).toEqual(["a1"]);
  });

  test("signing out hides a user's writes, and signing in again shows and sends them", async () => {
    const server = new Server();
    server.me = { user_id: null };
    const disk = new Disk();
    disk.identity = null;
    disk.queued = [write("a1", { owner: "uA" })];
    const engine = open(server, disk);
    await engine.start();
    expect(noteIds(engine)).toEqual([]);
    expect(engine.outbox().pending).toEqual([]);
    server.me = { user_id: "uA" };
    await engine.refreshResolvedSession();
    await until(() => server.pushed().includes("a1"));
    expect(server.pushes[0]!.expected_user).toBe("uA");
  });

  test("another account leaves no rejected write or row copy of the earlier user", async () => {
    const server = new Server();
    server.me = { user_id: null };
    const disk = new Disk();
    disk.identity = null;
    disk.queued = [
      write("p1", { owner: "uA", prevRow: { id: "p1", text: "before" } }),
      write("f1", {
        owner: "uA", status: "failed", errorCode: "CONFLICT", serverRow: { id: "f1", text: "server copy" },
      }),
    ];
    const engine = open(server, disk);
    await engine.start();
    // Signed out: the writes wait, without copies of the rows.
    await until(() => !JSON.stringify(disk.queued).includes("server copy"));
    expect(JSON.stringify(disk.queued)).not.toContain("before");
    expect(disk.queued.map((m) => m.id).sort()).toEqual(["op-f1", "op-p1"]);
    server.me = { user_id: "uB" };
    await engine.refreshResolvedSession();
    await until(() => disk.queued.length === 0);
    expect(server.pushes).toEqual([]);
  });

  test("a guest's writes are sent only as the account that guest was merged into", async () => {
    for (const [merged, sent] of [["guest_1", ["n1"]], ["guest_2", []], [undefined, []]] as const) {
      const server = new Server();
      server.me = { user_id: "uA", ...(merged ? { merged_guest_id: merged } : {}) };
      const disk = new Disk();
      disk.identity = "guest_1";
      disk.queued = [write("n1", { owner: "guest_1" })];
      const engine = open(server, disk);
      await engine.start();
      await settle();
      expect(server.pushed()).toEqual([...sent]);
      expect(engine.outbox().pending).toEqual([]);
      if (sent.length > 0) expect(server.pushes[0]!.expected_user).toBe("uA");
      else expect(disk.queued.map((m) => m.owner)).toEqual(["guest_1"]);
    }
  });

  test("a guest session this engine saw become an account's counts as merged", async () => {
    const server = new Server();
    server.me = { user_id: "guest_1" };
    const engine = open(server);
    await engine.start();
    engine.mutations.add(write("n1", {}).change, undefined, "guest_1");
    server.me = { user_id: "uA" };
    await engine.refreshResolvedSession();
    await until(() => server.pushed().includes("n1"));
  });

  test("a push for another user than the server's is held, and sent once the session is read", async () => {
    const server = new Server();
    const engine = open(server);
    await engine.start();
    server.caller = "uB";
    await engine.insert("Note", { text: "x" });
    await settle(150);
    // Refused writes are neither failed nor sent again in a loop.
    expect(engine.outbox().failed).toEqual([]);
    expect(engine.pendingCount()).toBe(1);
    expect(server.pushes.length).toBeLessThanOrEqual(2);
    expect(server.meReads).toBeGreaterThanOrEqual(2);
    server.caller = undefined;
    await until(() => engine.pendingCount() === 0);
    expect(engine.outbox().failed).toEqual([]);
  });

  test("a push refused because the session changed becomes nobody else's", async () => {
    const server = new Server();
    const engine = open(server);
    await engine.start();
    server.me = { user_id: "uB" };
    await engine.insert("Note", { id: "n1" }).catch(() => {});
    await until(() => engine.session.resolved().userId === "uB");
    await settle();
    expect(server.pushes.map((p) => p.expected_user)).toEqual(["uA"]);
    expect(engine.pendingCount()).toBe(0);
  });
});

describe("work done right after a new token is stored", () => {
  /** A server that names a user by the request's token, and an engine whose
   *  token the test sets. */
  async function signedIn(token: string | null, disk?: Disk) {
    const users: Record<string, Record<string, unknown>> = {
      tA: { user_id: "uA" }, tA2: { user_id: "uA" }, tB: { user_id: "uB" },
    };
    const values: Record<string, string> = token ? { pylon_token: token } : {};
    const storage = createWriteThroughStorage(values, () => {});
    const server = new Server();
    const inner = server.fetch;
    const sent: (string | null)[] = [];
    let slow: Promise<void> | null = null;
    server.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = new URL(String(input)).pathname;
      const by = new Headers(init?.headers).get("authorization")?.slice(7) ?? null;
      if (path === "/api/auth/me" && slow) await slow;
      server.me = (by && users[by]) || { user_id: null };
      if (path.startsWith("/api/files/")) {
        sent.push(by);
        if (path.endsWith("/init")) return Response.json({ uploadUrl: "/api/files/put/f1", assetId: "f1" });
        if (path.endsWith("/confirm")) return Response.json({ id: "f1", url: "/f1", size: 5 });
        return new Response("");
      }
      return inner(input, init);
    }) as unknown as typeof fetch;
    const engine = open(server, disk, { storage });
    await engine.start();
    return {
      server, engine, sent, storage,
      /** Session reads wait until the returned function is called. */
      holdSession() {
        let release!: () => void;
        slow = new Promise((r) => (release = r));
        return () => {
          slow = null;
          release();
        };
      },
    };
  }

  for (const from of [null, "tA"]) {
    for (const api of ["sessionReplaced", "notifySessionChanged"] as const) {
      test(`belongs to the new user (${api}, before: ${from ?? "signed out"})`, async () => {
        const { server, engine, sent, storage, holdSession } = await signedIn(from);
        const release = holdSession();
        storage.set("pylon_token", "tB");
        const told = engine[api]();
        if (api === "sessionReplaced") await told;
        void engine.insert("Note", { text: "mine" });
        const upload = await engine.queueUpload(new Blob(["bytes"]), {
          attach: { entity: "Note", id: "n9", field: "file" },
        });
        // Shown at once, sent when the server has named the user.
        expect(engine.store.list("Note").map((r) => r.text)).toContain("mine");
        expect(upload.localUrl).toStartWith("blob:");
        expect(server.pushes).toEqual([]);
        release();
        await told;
        await upload.done;
        await until(() => engine.pendingCount() === 0);
        expect(new Set(server.pushes.map((p) => p.expected_user))).toEqual(new Set(["uB"]));
        expect(server.pushed().length).toBeGreaterThanOrEqual(2);
        expect(engine.outbox().failed).toEqual([]);
        expect(new Set(sent)).toEqual(new Set(["tB"]));
      });
    }
  }

  test("does not go to the user of a later token", async () => {
    const { server, engine, storage, holdSession } = await signedIn("tA", new Disk());
    const release = holdSession();
    storage.set("pylon_token", "tB");
    await engine.sessionReplaced();
    void engine.insert("Note", { text: "of b" });
    storage.set("pylon_token", "tA2");
    await engine.sessionReplaced();
    expect(noteIds(engine)).toEqual([]);
    release();
    await until(() => engine.resolvedSession().userId === "uA" && engine.isSynced());
    await settle(50);
    expect(server.pushes).toEqual([]);
    expect(noteIds(engine)).toEqual([]);
    // B signs in again with the same token.
    storage.set("pylon_token", "tB");
    await engine.sessionReplaced();
    await until(() => server.pushes.length === 1);
    expect(server.pushes[0]!.expected_user).toBe("uB");
  });

  test("survives a restart before the server names the user", async () => {
    const disk = new Disk();
    const { engine, storage, holdSession } = await signedIn("tA", disk);
    holdSession();
    storage.set("pylon_token", "tB");
    await engine.sessionReplaced();
    void engine.insert("Note", { text: "mine" });
    await until(() => disk.queued.length === 1);
    engine.stop();
    const again = await signedIn("tB", disk);
    await until(() => again.server.pushes.length === 1);
    expect(again.server.pushes[0]!.expected_user).toBe("uB");
  });
});

describe("requests that the server cannot answer yet", () => {
  /** An engine whose pulls after the first snapshot are refused while
   *  `gone` is set. */
  async function refused() {
    const server = new Server();
    server.rows = [{ id: "a1" }];
    const state = { gone: false, deltas: 0, snapshots: 0 };
    const inner = server.fetch;
    server.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      if (url.pathname.endsWith("/api/sync/pull")) {
        if (url.searchParams.get("since") === "0") state.snapshots += 1;
        else {
          state.deltas += 1;
          if (state.gone) {
            return Response.json({ error: { code: "RESYNC_REQUIRED", message: "" } }, { status: 410 });
          }
        }
      }
      return inner(input, init);
    }) as unknown as typeof fetch;
    const engine = open(server);
    await engine.start();
    return { engine, state };
  }

  test("a cursor refused right after a snapshot is replaced by one later snapshot", async () => {
    const { engine, state } = await refused();
    state.gone = true;
    await engine.pull();
    expect(state.snapshots).toBe(2);
    // Refused again: one snapshot waits, however often the engine pulls.
    await engine.pull();
    await engine.pull();
    expect(state.snapshots).toBe(2);
    await until(() => state.snapshots === 3, 5000);
    await settle(2500);
    expect(state.snapshots).toBe(3);
    state.gone = false;
    const { deltas } = state;
    await engine.pull();
    expect(state.deltas).toBe(deltas + 1);
    expect(noteIds(engine)).toEqual(["a1"]);
  }, 10_000);

  test("a pull that succeeds cancels the waiting snapshot", async () => {
    const { engine, state } = await refused();
    state.gone = true;
    await engine.pull();
    await engine.pull();
    state.gone = false;
    await engine.pull();
    const { deltas } = state;
    await settle(2500);
    expect(state).toEqual({ gone: false, deltas, snapshots: 2 });
  }, 10_000);

  test("a write the server asks to send later releases its caller and is sent once after each wait", async () => {
    const server = new Server();
    const inner = server.fetch;
    const at: number[] = [];
    const bases: (number | undefined)[] = [];
    server.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/api/sync/push")) {
        const { changes } = JSON.parse(String(init?.body)) as {
          changes: { op_id: string; row_id: string; base_seq?: number }[];
        };
        at.push(Date.now());
        bases.push(changes[0]!.base_seq);
        if (at.length <= 2) {
          return Response.json({
            applied: 0, errors: [], cursor: { last_seq: 10 },
            results: changes.map((c) => ({
              op_id: c.op_id, row_id: c.row_id, status: "pending", retry_after_ms: 1000,
              base_seq: at.length === 1 ? 14 : 12,
            })),
          });
        }
      }
      return inner(input, init);
    }) as unknown as typeof fetch;
    server.rows = [{ id: "a1" }];
    const engine = open(server, undefined, { conflictDetection: true });
    await engine.start();
    await engine.update("Note", "a1", { text: "x" });
    expect(at).toHaveLength(1);
    expect(engine.pendingCount()).toBe(1);
    expect(engine.outbox().failed).toEqual([]);
    await until(() => engine.pendingCount() === 0, 8000);
    expect(at).toHaveLength(3);
    expect(at[1]! - at[0]!).toBeGreaterThanOrEqual(990);
    expect(at[2]! - at[1]!).toBeGreaterThanOrEqual(1990);
    // The server checked the write up to 14: it is not checked against
    // those changes again, and a lower number changes nothing.
    expect(bases).toEqual([10, 14, 14]);
  }, 12_000);

  test("a failed page of an infinite query loses no row", async () => {
    // A row that moved is in two pages, so the second load needs two requests.
    const all = ["r1", "r2", "r2", "r3", "r4", "r5"].map((id) => ({ id }));
    for (const order of [undefined, { id: "asc" as const }]) {
      const server = new Server();
      const engine = open(server);
      await engine.start();
      let call = 0;
      const failAt = 3;
      globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input));
        call += 1;
        if (call === failAt) return Response.json({}, { status: 400 });
        if (url.pathname.endsWith("/cursor")) {
          const from = Number(url.searchParams.get("after") ?? 0);
          const to = from + Number(url.searchParams.get("limit"));
          return Response.json({ data: all.slice(from, to), has_more: to < all.length, next_cursor: String(to) });
        }
        const q = JSON.parse(String(init?.body)) as { $limit: number; $offset?: number };
        const from = q.$offset ?? 0;
        return Response.json(all.slice(from, from + q.$limit));
      }) as typeof fetch;
      const query = engine.createInfiniteQuery("Note", { pageSize: 2, order });
      await query.loadMore();
      await expect(query.loadMore()).rejects.toBeDefined();
      while (query.hasMore) await query.loadMore();
      expect(query.data.map((r) => r.id)).toEqual(["r1", "r2", "r3", "r4", "r5"]);
    }
  });

  test("an infinite query with a page size below one asks for one row", async () => {
    for (const pageSize of [0, -3, Number.NaN]) {
      const engine = open(new Server());
      await engine.start();
      const limits: number[] = [];
      globalThis.fetch = (async (input: RequestInfo | URL) => {
        limits.push(Number(new URL(String(input)).searchParams.get("limit")));
        return Response.json({ data: [{ id: "r1" }], has_more: false, next_cursor: null });
      }) as typeof fetch;
      const query = engine.createInfiniteQuery("Note", { pageSize });
      await query.loadMore();
      expect(limits).toEqual([Number.isNaN(pageSize) ? 20 : 1]);
      expect(query.data).toHaveLength(1);
    }
  });

  test("an engine without storage asks for the session again after a failed start", async () => {
    const server = new Server();
    server.me = null;
    const engine = open(server);
    await engine.start();
    server.me = { user_id: "uA" };
    const { meReads } = server;
    await until(() => engine.resolvedSession().userId === "uA", 5000);
    expect(server.meReads).toBeGreaterThan(meReads);
    expect(engine.sender()).toBe("uA");
  }, 10_000);
});

describe("queued uploads", () => {
  const blob = new Blob(["bytes"], { type: "text/plain" });
  const record = (id: string, fields: Partial<QueuedUpload>): QueuedUpload => ({
    localId: id, blob, filename: `${id}.txt`, contentType: "text/plain", size: 5, visibility: "private",
    owner: "uA", attach: { entity: "Note", id: "n1", field: "file" }, createdAt: 1, status: "pending",
    ...fields,
  });

  function manager(user: string | null | undefined, leader = true) {
    const state = {
      user, token: "tA", tenant: null as string | null, sessionChanged: 0, updates: [] as string[],
    };
    const host: UploadManagerHost = {
      transport: () => {
        const token = state.token;
        return { baseUrl: "http://files.invalid", getToken: () => token };
      },
      currentOwner: () => state.user,
      ownerForNewUpload: () => state.user,
      shownOwner: () => state.user,
      tokenMark: () => state.token,
      tenant: () => state.tenant,
      sessionChanged: () => {
        state.sessionChanged += 1;
        state.user = undefined;
      },
      arrived: () => {},
      readSince: () => true,
      isLeader: () => leader,
      isRunning: () => true,
      update: (_entity, _id, patch) => state.updates.push(JSON.stringify(patch)),
      changed: () => {},
      broadcast: () => {},
      later: () => {},
    };
    return { state, host, uploads: new UploadManager(host) };
  }

  type Req = { path: string; expected: string | null; token: string | null; body: Record<string, unknown> };
  function fileServer(on: (req: Req) => Response | void = () => {}) {
    const requests: Req[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      const path = url.pathname;
      const req: Req = {
        path,
        expected: url.searchParams.get("expected_user"),
        token: new Headers(init?.headers).get("authorization"),
        body: typeof init?.body === "string" ? JSON.parse(init.body) : {},
      };
      requests.push(req);
      const answer = on(req);
      if (answer) return answer;
      if (path.endsWith("/init")) return Response.json({ uploadUrl: "/api/files/put/f1?expected_user=uA", assetId: "f1" });
      if (path.endsWith("/confirm")) return Response.json({ id: "f1", url: "/f1", size: 5 });
      return new Response("");
    }) as typeof fetch;
    return requests;
  }

  test("another user gets no address of a file, and an earlier one stops working", async () => {
    const { state, uploads } = manager("uA");
    const store = new MemoryUploadStore();
    await store.put(record("u1", { status: "failed" }));
    await uploads.attachStore(store);
    const url = uploads.localUrl("u1")!;
    expect(url).toStartWith("blob:");
    state.user = "uB";
    expect(uploads.localUrl("u1")).toBeNull();
    await uploads.settleOwners("uB");
    await expect(realFetch(url)).rejects.toThrow();
    // The failed upload leaves the device too.
    fileServer();
    await uploads.process();
    expect(await store.list()).toEqual([]);
  });

  test("the leader reads the session again before it drops an upload of another tab", async () => {
    const { state, uploads, host } = manager("uA");
    const store = new MemoryUploadStore();
    await uploads.attachStore(store);
    let since = false;
    const arrived: string[] = [];
    Object.assign(host, { arrived: (id: string) => arrived.push(id), readSince: () => since });
    await store.put(record("u9", { owner: "uB" }));
    await uploads.reload();
    await uploads.process();
    expect(arrived).toEqual(["u9"]);
    expect(await store.list()).toHaveLength(1);
    since = true;
    state.user = "uC";
    await uploads.process();
    expect(await store.list()).toEqual([]);
  });

  test("an upload uses one user's credentials from start to end", async () => {
    const { state, uploads } = manager("uA");
    await uploads.attachStore(new MemoryUploadStore());
    const requests = fileServer((req) => {
      if (req.path.endsWith("/init")) {
        // Another user signs in while the file is sent.
        state.token = "tB";
        state.user = "uB";
        // The engine goes through the queue after each session answer.
        void uploads.process();
      }
    });
    const handle = await uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    await expect(handle.done).rejects.toBeInstanceOf(UploadRejectedError);
    expect(requests.map((r) => r.token)).toEqual(["Bearer tA", "Bearer tA", "Bearer tA"]);
    expect(requests.filter((r) => r.path !== "/api/files/put/f1").map((r) => r.body.expected_user))
      .toEqual(["uA", "uA"]);
    // Only the local reference was set on the record, never the file.
    expect(state.updates.filter((u) => /\bf1\b/.test(u))).toEqual([]);
    expect(uploads.list()).toEqual([]);
  });

  test("the server's other-user answer holds the upload and asks for the session once", async () => {
    const { state, uploads } = manager("uA");
    const requests = fileServer(() =>
      Response.json({ error: { code: "SESSION_CHANGED", message: "" } }, { status: 409 }));
    await uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    await settle();
    await uploads.process();
    expect(requests).toHaveLength(1);
    expect(state.sessionChanged).toBe(1);
    expect(uploads.list()).toMatchObject([{ status: "pending" }]);
  });

  test("a file refused because the user changed before it was sent stays queued", async () => {
    const { state, uploads } = manager("uA");
    const requests = fileServer((req) => {
      if (req.path === "/api/files/put/f1") {
        return Response.json({ error: { code: "SESSION_CHANGED", message: "" } }, { status: 409 });
      }
    });
    await uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    await settle();
    expect(requests.map((r) => r.path)).toEqual(["/api/files/init", "/api/files/put/f1"]);
    expect(requests[1].expected).toBe("uA");
    expect(state.sessionChanged).toBe(1);
    expect(uploads.list()).toMatchObject([{ status: "pending" }]);
  });

  test("a stored upload of an unknown user stays stored, hidden and not sent", async () => {
    const { state, uploads } = manager(undefined);
    const store = new MemoryUploadStore();
    await store.put(record("old", { owner: null, ownerPending: true, size: 1e12 }));
    await store.put(record("noToken", { owner: null, ownerPending: true, ownerToken: null }));
    await store.put(record("otherToken", { owner: null, ownerPending: true, ownerToken: "tB" }));
    await uploads.attachStore(store);
    const requests = fileServer();
    state.user = "uA";
    await uploads.settleOwners("uA", undefined, "tA");
    await uploads.process();
    expect(requests).toEqual([]);
    for (const id of ["old", "noToken", "otherToken"]) {
      expect(uploads.localUrl(id)).toBeNull();
      expect(uploads.visible(uploads.get(id)!)).toBe(false);
    }
    // It takes no room from the uploads of the person at the device.
    expect(uploads.queuedBytes()).toBe(0);
    expect(await store.list()).toHaveLength(3);
    // The other token's user signs in again.
    state.token = "tB";
    state.user = "uB";
    await uploads.settleOwners("uB", undefined, "tB", false);
    await uploads.process();
    expect(requests).toHaveLength(3);
    expect((await store.list()).map((r) => r.localId).sort()).toEqual(["noToken", "old"]);
  });

  test("an upload queued right after a sign-in is sent after a restart with the same token", async () => {
    const store = new MemoryUploadStore();
    const before = manager(undefined);
    await before.uploads.attachStore(store);
    await before.uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    // The session answers before or after the storage is read.
    for (const known of [false, true]) {
      const copy = new MemoryUploadStore();
      for (const r of await store.list()) await copy.put(r);
      const { state, uploads } = manager(known ? "uA" : undefined);
      const requests = fileServer();
      await uploads.attachStore(copy);
      if (!known) {
        state.user = "uA";
        await uploads.settleOwners("uA", undefined, "tA");
      }
      await uploads.process();
      expect(requests.map((r) => r.body.expected_user ?? r.expected)).toEqual(["uA", "uA", "uA"]);
      expect(await copy.list()).toEqual([]);
    }
  });

  test("a follower does not store an upload again that the leader sent", async () => {
    const { state, uploads } = manager(undefined, false);
    const store = new MemoryUploadStore();
    await uploads.attachStore(store);
    const { localId } = await uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    await store.delete(localId);
    state.user = "uA";
    await uploads.settleOwners("uA", undefined, "tA");
    expect(await store.list()).toEqual([]);
  });

  test("an upload made without an organization waits while one is active", async () => {
    const { state, uploads } = manager("uA");
    const store = new MemoryUploadStore();
    await store.put(record("personal", { tenant: null }));
    await store.put(record("older", {}));
    state.tenant = "orgX";
    await uploads.attachStore(store);
    const requests = fileServer();
    await uploads.process();
    expect((await store.list()).map((r) => r.localId)).toEqual(["personal"]);
    state.tenant = null;
    await uploads.process();
    expect(requests.filter((r) => r.path.endsWith("/init")).map((r) => r.body.expected_tenant)).toEqual(["orgX", null]);
  });

  test("the session answering during the write to the device names the owner", async () => {
    const { state, uploads } = manager(undefined);
    const store = new MemoryUploadStore();
    const put = store.put.bind(store);
    store.put = async (r) => {
      await put(r);
      state.user = "uA";
    };
    await uploads.attachStore(store);
    fileServer(() => new Response("", { status: 503 }));
    await uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    const [stored] = await store.list();
    expect(stored!.owner).toBe("uA");
    expect(stored!.ownerPending).toBeUndefined();
  });

  test("an upload is sent only while its organization is active", async () => {
    const { state, uploads } = manager("uA");
    state.tenant = "orgX";
    const store = new MemoryUploadStore();
    const put = store.put.bind(store);
    store.put = async (r) => {
      await put(r);
      // The user switches organizations while the file is stored.
      if (!r.uploaded) state.tenant = "orgY";
    };
    await uploads.attachStore(store);
    const requests = fileServer();
    await uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    await settle();
    await uploads.process();
    expect(requests).toEqual([]);
    expect(uploads.list()).toMatchObject([{ status: "pending", tenant: "orgX" }]);
    state.tenant = "orgX";
    await uploads.process();
    expect(requests.map((r) => r.path)).toEqual(["/api/files/init", "/api/files/put/f1", "/api/files/confirm"]);
    expect([requests[0]!, requests[2]!].map((r) => r.body.expected_tenant)).toEqual(["orgX", "orgX"]);
    expect(uploads.list()).toEqual([]);
  });

  test("the queue keeps no id of an upload whose owner is known or that was not stored", async () => {
    const { state, uploads } = manager(undefined);
    const store = new MemoryUploadStore();
    await uploads.attachStore(store);
    const own = (uploads as unknown as { own: Set<string> }).own;
    fileServer();
    await uploads.enqueue(blob, { attach: { entity: "Note", id: "n1", field: "file" } });
    expect(own.size).toBe(1);
    state.user = "uA";
    await uploads.settleOwners("uA");
    expect(own.size).toBe(0);
    await uploads.enqueue(blob, { attach: { entity: "Note", id: "n2", field: "file" } });
    expect(own.size).toBe(0);
    await settle();
    state.user = undefined;
    store.put = async () => {
      throw new Error("full");
    };
    await expect(uploads.enqueue(blob, { attach: { entity: "Note", id: "n3", field: "file" } })).rejects.toThrow();
    expect(own.size).toBe(0);
  });

  test("a server that does not know the field is sent it and works", async () => {
    const requests = fileServer();
    await uploadBytes({ baseUrl: "http://files.invalid" }, blob, {});
    expect(requests.every((r) => !("expected_user" in r.body))).toBe(true);
  });
});

describe("ids", () => {
  const near = (count: number) => Array.from({ length: count }, () => generateId());

  test("are 40 hex digits and rise in the order they are made", () => {
    const realNow = Date.now;
    try {
      const at = realNow();
      Date.now = () => at;
      const ids = near(70_000);
      Date.now = () => at - 5_000;
      ids.push(...near(10));
      expect(ids.every((id) => /^[0-9a-f]{40}$/.test(id))).toBe(true);
      expect(ids.every((id, i) => i === 0 || id > ids[i - 1]!)).toBe(true);
    } finally {
      Date.now = realNow;
    }
  });

  test("do not tell the next id, with and without Web Crypto", () => {
    const webCrypto = Object.getOwnPropertyDescriptor(globalThis, "crypto")!;
    try {
      for (const value of [globalThis.crypto, undefined]) {
        Object.defineProperty(globalThis, "crypto", { value, configurable: true });
        const steps = near(50).map((id) => parseInt(id.slice(32), 16));
        const distances = new Set(steps.slice(1).map((n, i) => n - steps[i]!));
        expect(distances.size).toBeGreaterThan(40);
      }
    } finally {
      Object.defineProperty(globalThis, "crypto", webCrypto);
    }
  });
});

describe("the SSE address", () => {
  function connect(baseUrl: string, sseUrl?: string): string {
    const realEventSource = (globalThis as { EventSource?: unknown }).EventSource;
    let opened = "";
    (globalThis as { EventSource?: unknown }).EventSource = class {
      constructor(url: string) {
        opened = url;
      }
      close() {}
    };
    try {
      const host = { baseUrl, sseUrl, isRunning: () => true, isLeader: () => true };
      new SseTransport(host as unknown as TransportHost).start();
      return opened;
    } finally {
      (globalThis as { EventSource?: unknown }).EventSource = realEventSource;
    }
  }

  test("keeps the base URL's scheme, and an explicit URL wins", () => {
    expect(connect("http://localhost:4321")).toBe("http://localhost:4323/events");
    expect(connect("https://api.example.com")).toBe("https://api.example.com/events");
    expect(connect("https://api.example.com:8443")).toBe("https://api.example.com:8445/events");
    expect(connect("https://api.example.com", "https://live.example.com/events"))
      .toBe("https://live.example.com/events");
  });
});

describe("loadPage", () => {
  test("a server that starts over at a cursor adds no row twice", async () => {
    const all = ["a", "b", "c", "d"].map((id) => ({ id }));
    let calls = 0;
    const realFetch = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      const url = new URL(String(input));
      calls += 1;
      if (calls === 1) return Response.json({ data: [{ id: "a" }], has_more: true, next_cursor: "-sealed" });
      const after = url.searchParams.get("after")!;
      const limit = Number(url.searchParams.get("limit"));
      const rows = all.filter((r) => r.id > after).slice(0, limit);
      const last = rows.at(-1)?.id ?? null;
      return Response.json({ data: rows, has_more: last !== null && last !== "d", next_cursor: last });
    }) as typeof fetch;
    try {
      const engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false });
      const query = engine.createInfiniteQuery("Note", { pageSize: 1 });
      while (query.hasMore) await query.loadMore();
      expect(query.data.map((r) => r.id)).toEqual(["a", "b", "c", "d"]);
      calls = 0;
      const page = await engine.loadPage("Note", { after: null, limit: 3 });
      expect(page.data.map((r) => r.id)).toEqual(["a", "b", "c"]);
    } finally {
      globalThis.fetch = realFetch;
    }
  });

  test("reads past short and empty cursor pages", async () => {
    const pages: Record<string, unknown> = {
      "": { data: [], has_more: true, next_cursor: "p1" },
      p1: { data: [{ id: "a" }], has_more: true, next_cursor: "p2" },
      p2: { data: [{ id: "b" }], has_more: true, next_cursor: "p3" },
      p3: { data: [], has_more: false, next_cursor: null },
    };
    const realFetch = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      const url = new URL(String(input));
      expect(url.pathname).toBe("/api/entities/Note/cursor");
      return Response.json(pages[url.searchParams.get("after") ?? ""]);
    }) as typeof fetch;
    try {
      const engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false });
      const query = engine.createInfiniteQuery("Note", { pageSize: 2 });
      await query.loadMore();
      expect(query.data.map((r) => r.id)).toEqual(["a", "b"]);
      expect(query.hasMore).toBe(true);
      await query.loadMore();
      expect(query.data).toHaveLength(2);
      expect(query.hasMore).toBe(false);
    } finally {
      globalThis.fetch = realFetch;
    }
  });
});
