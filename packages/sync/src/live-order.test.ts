// A connection whose `sync-ready` carries `ordered: 1` sends changes in
// number order, so a live change that skips numbers skipped other users'
// changes. On a connection without it, a skipped number may be a lost
// change: the engine catches up with one pull. A periodic pull while
// connected catches a lost change that has no later change after it.

import { afterEach, expect, test } from "bun:test";
import { createTestEnv, type TestEnv } from "./test-harness";
import type { Row } from "./types";

let env: TestEnv | null = null;
let restoreFetch: (() => void) | null = null;
afterEach(async () => {
  restoreFetch?.();
  restoreFetch = null;
  if (env) {
    await env.dispose();
    env = null;
  }
});

function countPulls(): () => number {
  let pulls = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/sync/pull")) pulls += 1;
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  return () => pulls;
}

/** u1 sees only its own notes. */
const ownNotes = (_entity: string, rows: Row[], auth: { userId: string | null }) =>
  rows.filter((r) => r.ownerId === auth.userId);

async function connected(opts: {
  ordered: boolean;
  liveCatchUpIntervalMs?: number;
  autoReconcileIntervalMs?: number;
}): Promise<TestEnv> {
  const e = await createTestEnv({
    transport: "websocket",
    visible: ownNotes,
    reconnectDelay: 5,
    liveCatchUpIntervalMs: opts.liveCatchUpIntervalMs,
    autoReconcileIntervalMs: opts.autoReconcileIntervalMs,
  });
  e.server.syncReadyOrdered = opts.ordered;
  e.signIn({ userId: "u1" });
  await e.engine.start();
  await e.flush();
  return e;
}

/** 1 for u1, 98 for someone else, then 100 for u1. */
function writeAroundOthers(e: TestEnv): void {
  e.server.insert("Note", { id: "mine-1", ownerId: "u1" });
  for (let i = 0; i < 98; i++) e.server.insert("Note", { id: `theirs-${i}`, ownerId: "u2" });
  e.server.insert("Note", { id: "mine-100", ownerId: "u1" });
}

test("an ordered connection applies a change that skips other users' numbers without a pull", async () => {
  env = await connected({ ordered: true });
  const pulls = countPulls();
  writeAroundOthers(env);
  await env.flush(100);
  expect(env.engine.store.get("Note", "mine-100")).toBeTruthy();
  expect(env.engine.getCursor().last_seq).toBe(100);
  expect(pulls()).toBe(0);
});

test("a connection without the order catches up with one pull when a number is skipped", async () => {
  env = await connected({ ordered: false });
  const pulls = countPulls();
  writeAroundOthers(env);
  // A second jump before that pull starts shares it.
  for (let i = 0; i < 5; i++) env.server.insert("Note", { id: `theirs-more-${i}`, ownerId: "u2" });
  env.server.insert("Note", { id: "mine-106", ownerId: "u1" });
  await env.flush(100);
  expect(env.engine.store.get("Note", "mine-100")).toBeTruthy();
  expect(env.engine.store.get("Note", "mine-106")).toBeTruthy();
  expect(env.engine.getCursor().last_seq).toBe(106);
  expect(pulls()).toBe(1);
});

test("a lost last change with no change after it arrives through the periodic pull", async () => {
  env = await connected({ ordered: true, liveCatchUpIntervalMs: 50 });
  env.server.dropNextBroadcast = true;
  env.server.insert("Note", { id: "lost", ownerId: "u1" });
  await env.flush(20);
  expect(env.engine.store.get("Note", "lost")).toBeNull();
  await env.flush(150);
  expect(env.engine.store.get("Note", "lost")).toBeTruthy();
});

test("the order is read again on each connection", async () => {
  env = await connected({ ordered: true });
  // The client reconnects to an older server, which sends no `sync-ready`.
  env.server.sendsSyncReady = false;
  env.transport.closeLatestWs();
  await env.flush(2_300);
  const pulls = countPulls();
  writeAroundOthers(env);
  await env.flush(100);
  expect(env.engine.store.get("Note", "mine-100")).toBeTruthy();
  expect(pulls()).toBe(1);
});

test("a stopped engine's periodic pull does not run", async () => {
  env = await connected({ ordered: true, liveCatchUpIntervalMs: 30 });
  const pulls = countPulls();
  env.engine.stop();
  await env.flush(120);
  expect(pulls()).toBe(0);
});

/** Fail the next `times` reconcile reads of `entity` with `status`. Returns
 *  the count of those reads. */
function failListReads(entity: string, status: number, times: number): () => number {
  let reads = 0;
  let left = times;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes(`/api/entities/${entity}/cursor`)) {
      reads += 1;
      if (left > 0) {
        left -= 1;
        return Promise.resolve(new Response('{"error":{"code":"FAILED","message":"no"}}', { status }));
      }
    }
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  return () => reads;
}

test("a reconcile that fails with a 400 is not retried", async () => {
  env = await connected({ ordered: true });
  const reads = failListReads("Note", 400, 1);
  await env.engine.reconcile(["Note"]);
  await env.flush(1_400);
  expect(reads()).toBe(1);
});

test("a reconcile that failed waits in the background and retries in the foreground", async () => {
  env = await createTestEnv({ transport: "websocket", reconnectDelay: 5, autoReconcileIntervalMs: 60_000 });
  // A complete snapshot: the foreground starts no sweep of its own.
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  await env.engine.start();
  await env.flush();
  // A hint named Doc, which has no local rows and no observer, so only
  // the retry reads it again.
  const reads = failListReads("Doc", 503, 1);
  await env.engine.reconcile(["Doc"]);
  await env.engine.enterBackground();
  await env.flush(1_400);
  expect(reads()).toBe(1);
  env.server.seed("Doc", [{ id: "d1", ownerId: "u1" }]);
  await env.engine.enterForeground();
  await env.flush(1_400);
  expect(reads()).toBe(2);
  expect(env.engine.store.get("Doc", "d1")).toBeTruthy();
});
