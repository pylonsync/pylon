// What a sign-in on a phone does to work done right after it, with the real
// sync engine.

import { afterEach, expect, mock, test } from "bun:test";

import { createWriteThroughStorage, SyncEngine } from "@pylonsync/sync";

const values: Record<string, string> = {};
const storage = createWriteThroughStorage(values, () => {});
let engine: SyncEngine;

mock.module("@pylonsync/react", () => ({
  db: {
    get sync() {
      return engine;
    },
  },
  getBaseUrl: () => "http://phone.invalid",
  getReactStorage: () => storage,
  storageKey: (key: string) => `pylon_${key}`,
}));

const { clearSession, persistSession } = await import("./auth");

async function sent(): Promise<void> {
  for (let i = 0; i < 200 && engine.pendingCount() > 0; i++) await new Promise((resolve) => setTimeout(resolve, 10));
}

const realFetch = globalThis.fetch;
afterEach(() => {
  engine.stop();
  globalThis.fetch = realFetch;
});

test("a write right after a sign-in reaches the server as the new user", async () => {
  const users: Record<string, string> = { ta: "uA", tb: "uB" };
  const pushes: { user: string | null; ids: string[] }[] = [];
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = new URL(String(input)).pathname;
    const token = new Headers(init?.headers).get("authorization")?.slice(7) ?? "";
    const user = users[token] ?? null;
    if (path === "/api/auth/me") {
      await new Promise((resolve) => setTimeout(resolve, 20));
      return Response.json({ user_id: user, merged_guest_id: null });
    }
    if (path === "/api/sync/push") {
      const body = JSON.parse(String(init?.body));
      if (body.expected_user !== user) {
        return Response.json({ error: { code: "SESSION_CHANGED" } }, { status: 409 });
      }
      const changes = body.changes as { op_id: string; row_id: string }[];
      pushes.push({ user, ids: changes.map((c) => c.row_id) });
      return Response.json({
        applied: changes.length, errors: [], cursor: { last_seq: 9 },
        results: changes.map((c) => ({ op_id: c.op_id, status: "applied", seq: 9 })),
      });
    }
    return Response.json({ changes: [], cursor: { last_seq: 9 }, has_more: false, snapshot: true, snapshot_entities: [] });
  }) as typeof fetch;
  engine = new SyncEngine({
    baseUrl: "http://phone.invalid", persist: false, multiTab: false, transport: "poll", pollInterval: 1e9, storage,
  });
  await engine.start();
  expect(engine.resolvedSession().userId).toBeNull();

  persistSession({ token: "ta", user_id: "uA" });
  const first = await engine.insert("Note", { text: "of a" });
  await sent();
  expect(pushes).toEqual([{ user: "uA", ids: [first] }]);

  // Straight to another account, without a sign-out.
  persistSession({ token: "tb", user_id: "uB" });
  const second = await engine.insert("Note", { text: "of b" });
  await sent();
  expect(pushes.slice(1)).toEqual([{ user: "uB", ids: [second] }]);

  clearSession();
  const third = await engine.insert("Note", { text: "of nobody" });
  await sent();
  expect(pushes.slice(2)).toEqual([{ user: null, ids: [third] }]);
  expect(engine.outbox()).toMatchObject({ pending: [], failed: [] });
});
