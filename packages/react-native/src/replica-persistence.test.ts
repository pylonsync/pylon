import { afterEach, expect, mock, test } from "bun:test";
import { SyncEngine } from "@pylonsync/sync";

let full = false;
let rejectDiscard = false;
const disk = new Map<string, string>();
mock.module("@react-native-async-storage/async-storage", () => ({
  default: {
    getAllKeys: async () => [...disk.keys()],
    getItem: async (key: string) => disk.get(key) ?? null,
    setItem: async (key: string, value: string) => {
      if (rejectDiscard && key.endsWith(":discard")) throw new Error("discard failed");
      if (full && key.endsWith(":mutations")) throw new Error("storage full");
      await Bun.sleep(5);
      disk.set(key, value);
    },
    removeItem: async (key: string) => {
      if (full && key.endsWith(":mutations")) throw new Error("remove failed");
      disk.delete(key);
    },
  },
}));
const { AsyncStorageReplicaPersistence } = await import("./replica-persistence");

const original = globalThis.fetch;
let engine: SyncEngine;
afterEach(() => {
  engine?.stop();
  globalThis.fetch = original;
  full = false;
  rejectDiscard = false;
  disk.clear();
});

async function start(user: string, online = false) {
  const pushes: string[] = [];
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const path = new URL(String(input)).pathname;
    if (path === "/api/auth/me") return Response.json({ user_id: user });
    if (path === "/api/sync/push") {
      pushes.push(user);
      if (!online) throw new TypeError("offline");
      return Response.json({ results: [{ status: "applied", seq: 2 }], cursor: { last_seq: 2 } });
    }
    return Response.json({ changes: [], cursor: { last_seq: 1 }, has_more: false });
  }) as typeof fetch;
  engine = new SyncEngine({
    baseUrl: "http://test.invalid",
    persistence: new AsyncStorageReplicaPersistence("notes"),
    multiTab: false,
    transport: "poll",
    pollInterval: 1e9,
  });
  await engine.start();
  return pushes;
}

test("a queued offline insert keeps its owner, op id and row after restart", async () => {
  await start("u1");
  const id = await engine.insert("Note", { title: "Draft" });
  const op = engine.outbox().pending[0]!.id;
  engine.stop();

  await start("u1");
  expect(engine.mutations.pending()).toMatchObject([{ id: op, owner: "u1" }]);
  expect(engine.store.get("Note", id)).toMatchObject({ title: "Draft" });
});

test("a different account cannot send a restored write", async () => {
  await start("u1");
  const id = await engine.insert("Note", { title: "Draft" });
  engine.stop();
  const pushes = await start("u2");
  await engine.push();
  expect(pushes).toEqual([]);
  expect(engine.store.get("Note", id)).toBeNull();
  expect(engine.outbox().pending).toEqual([]);
});

test("a cache reset keeps failed writes but an account reset removes them", async () => {
  await start("u1");
  await engine.insert("Note", { title: "Draft" });
  const id = engine.outbox().pending[0]!.id;
  engine.mutations.markFailed(id, "invalid");
  await engine.mutations.whenSaved();
  await engine.resetReplica({ wipeMutations: false });
  engine.stop();
  await start("u1");
  expect(engine.outbox().failed).toMatchObject([{ id, error: "invalid" }]);
  await engine.resetReplica({ wipeMutations: true });
  engine.stop();
  await start("u1");
  expect(engine.outbox().failed).toEqual([]);
});

test("a queue without ownership data cannot be replayed or overwritten", async () => {
  const queue = new AsyncStorageReplicaPersistence("notes").mutationQueue;
  const corrupt = JSON.stringify([{
    id: "unknown", status: "pending",
    change: { entity: "Note", row_id: "1", kind: "delete", op_id: "unknown" },
  }]);
  disk.set("pylon:notes:mutations", corrupt);
  await expect(queue.loadAll()).rejects.toThrow("Invalid mutation queue");
  await expect(queue.saveAll([])).rejects.toThrow("unread mutation queue");
  expect(disk.get("pylon:notes:mutations")).toBe(corrupt);
});

test("an offline save error reaches the caller and the next save recovers", async () => {
  await start("u1");
  full = true;
  await expect(engine.insert("Note", { title: "First" })).rejects.toThrow("storage full");
  expect(engine.outbox().pending).toHaveLength(1);
  full = false;
  await engine.insert("Note", { title: "Second" });
  engine.stop();
  await start("u1");
  expect(engine.outbox().pending.map((m) => m.data.title)).toEqual(["First", "Second"]);
});

test("an acknowledged write leaves no pending copy on restart", async () => {
  const sent = await start("u1", true);
  await engine.insert("Note", { title: "Online" });
  expect(sent).toEqual(["u1"]);
  engine.stop();

  const replayed = await start("u1");
  expect(replayed).toEqual([]);
  expect(engine.outbox().pending).toEqual([]);
});

test("an account reset records a discard if queue deletion fails", async () => {
  await start("u1");
  await engine.insert("Note", { title: "discard" });
  full = true;
  await engine.resetReplica({ wipeMutations: true });
  engine.stop();
  full = false;
  const pushes = await start("u1");
  await engine.push();
  expect(pushes).toEqual([]);
  expect(engine.outbox().pending).toEqual([]);
});

test("a reset reports failure if storage cannot delete or record the discard", async () => {
  await start("u1");
  const id = await engine.insert("Note", { title: "discard" });
  full = true;
  rejectDiscard = true;
  await expect(engine.resetReplica({ wipeMutations: true })).rejects.toThrow("discard failed");
  expect(engine.store.get("Note", id)).toBeNull();
  full = false;
  rejectDiscard = false;
  await engine.resetReplica({ wipeMutations: true });
  engine.stop();
  const pushes = await start("u1");
  expect(pushes).toEqual([]);
  expect(engine.outbox().pending).toEqual([]);
});
