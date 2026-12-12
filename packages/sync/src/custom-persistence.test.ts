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

test("a failed snapshot deletion keeps the last durable cursor for restart", async () => {
  const mem = new MemoryPersistence();
  mem.identity = "user-1";
  mem.cursor = { last_seq: 4 };
  await mem.saveRow("Workout", "old", { id: "old" });
  const remove = mem.deleteRow.bind(mem);
  mem.deleteRow = async () => false;
  const pulls: string[] = [];
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = new URL(String(input));
    if (url.pathname === "/api/auth/me") return Response.json({ user_id: "user-1" });
    if (url.pathname !== "/api/sync/pull") return Response.json({});
    const since = url.searchParams.get("since")!;
    pulls.push(since);
    return Response.json({
      changes: [],
      cursor: { last_seq: 9 },
      has_more: false,
      ...(since === "4" && { snapshot: true, snapshot_entities: ["Workout"] }),
    });
  }) as typeof fetch;

  engine = makeEngine(mem);
  await engine.start();
  expect(engine.store.get("Workout", "old")).toBeNull();
  expect(engine.getCursor().last_seq).toBe(9);
  expect(mem.entities.get("Workout")?.has("old")).toBe(true);
  expect(mem.cursor.last_seq).toBe(4);
  engine.stop();

  mem.deleteRow = remove;
  engine = makeEngine(mem);
  await engine.start();
  expect(pulls).toEqual(["4", "4"]);
  expect(mem.entities.get("Workout")?.has("old")).toBe(false);
  expect(mem.cursor.last_seq).toBe(9);
});

test("a successful queue delta cannot hide a prior failed save", async () => {
  const written: string[] = [];
  const mem = Object.assign(new MemoryPersistence(), {
    mutationQueue: {
      async loadAll() { return []; },
      async saveAll() {},
      async saveChanges(entries: PendingMutation[]) {
        if (entries[0].change.data?.title === "a") throw new Error("write a failed");
        written.push(String(entries[0].change.data?.title));
      },
    },
  });
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const path = new URL(String(input)).pathname;
    if (path === "/api/auth/me") return Response.json({ user_id: "u1" });
    if (path === "/api/sync/push") throw new TypeError("offline");
    return Response.json({ changes: [], cursor: { last_seq: 1 }, has_more: false });
  }) as typeof fetch;
  engine = new SyncEngine({ persistence: mem, transport: "poll", multiTab: false, baseUrl: "http://test.invalid" });
  await engine.start();
  const results = await Promise.allSettled([
    engine.insert("Note", { title: "a" }),
    engine.insert("Note", { title: "b" }),
  ]);
  expect(written).toEqual(["b"]);
  expect(results[0]).toMatchObject({ status: "rejected", reason: new Error("write a failed") });
  expect(results[1].status).toBe("fulfilled");
});
