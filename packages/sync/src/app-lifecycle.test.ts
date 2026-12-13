// The engine closes its live connection when the app goes to the
// background, sends queued writes first, and connects again at once when
// the app comes back or the network returns. Parity with the Swift
// engine's AppLifecycleTests.

import { afterEach, expect, test } from "bun:test";
import type { ReplicaPersistence } from "./persistence";
import { createTestEnv, type TestEnv } from "./test-harness";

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

/** Every URL the engine fetches from now on. */
function recordUrls(): string[] {
  const urls: string[] = [];
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    urls.push(typeof input === "string" ? input : input instanceof URL ? input.href : input.url);
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  return urls;
}

async function started(reconnectDelay = 60_000): Promise<TestEnv> {
  // A 60s backoff: a reconnect inside a test can only come from the
  // lifecycle calls.
  env = await createTestEnv({ transport: "websocket", reconnectDelay });
  env.signIn({ userId: "u1" });
  await env.engine.start();
  await env.flush();
  return env;
}

test("background closes the socket; foreground pulls and reconnects at once", async () => {
  const e = await started();
  expect(e.transport.wsConnectCount()).toBe(1);
  expect(e.engine.connected).toBe(true);

  await e.engine.enterBackground();
  await e.flush(50);
  expect(e.engine.connected).toBe(false);
  expect(e.transport.wsConnectCount()).toBe(1);

  e.server.insert("Todo", { id: "t1", title: "changed while away" });
  await e.engine.enterForeground();
  await e.flush();
  expect(e.transport.wsConnectCount()).toBe(2);
  expect(e.engine.connected).toBe(true);
  expect(e.engine.store.get("Todo", "t1")).toBeTruthy();
});

test("a socket that drops while in the background does not reconnect", async () => {
  const e = await started(5);
  await e.engine.enterBackground();
  e.transport.closeLatestWs();
  await e.flush(200);
  expect(e.transport.wsConnectCount()).toBe(1);
});

test("background sends queued writes", async () => {
  const e = await started();
  e.server.primeNextPushOutcome({ kind: "network" });
  await e.engine.insert("Todo", { title: "buy milk" });
  await e.flush();
  // The push failed; the write waits for a retry 1s away.
  expect(e.engine.pendingCount()).toBe(1);

  await e.engine.enterBackground();
  expect(e.engine.pendingCount()).toBe(0);
});

test("the returning network reconnects without waiting out the backoff", async () => {
  const e = await started();
  e.transport.closeLatestWs();
  await e.flush();
  expect(e.engine.connected).toBe(false);
  e.engine.networkBecameAvailable();
  await e.flush();
  expect(e.transport.wsConnectCount()).toBe(2);
});

test("syncNow reports whether it caught up", async () => {
  const e = await started();
  await e.engine.enterBackground();
  expect(await e.engine.syncNow()).toBe(true);
  e.server.primeNextPullStatus(503);
  expect(await e.engine.syncNow()).toBe(false);
  expect(e.transport.wsConnectCount()).toBe(1);
});

test("syncNow on a cold start waits for startup and pulls", async () => {
  // Opening the on-disk replica takes a moment, as AsyncStorage does.
  const persistence: ReplicaPersistence = {
    open: () => new Promise((r) => setTimeout(r, 50)),
    loadSnapshot: async () => ({ entities: {}, cursor: null, hadCache: false }),
    loadIdentity: async () => undefined,
    saveIdentity: async () => true,
    saveCursor: async () => true,
    saveRow: async () => true,
    deleteRow: async () => true,
    clear: async () => true,
  };
  // With the election on, as in an app: the engine pulls only after it
  // has won.
  env = await createTestEnv({
    transport: "websocket",
    reconnectDelay: 60_000,
    persistence,
    multiTab: true,
    appName: `cold-${crypto.randomUUID()}`,
  });
  env.signIn({ userId: "u1" });
  env.server.insert("Todo", { id: "t1", title: "from the server" });
  // A background task starts the engine and calls syncNow at once.
  void env.engine.start();
  expect(await env.engine.syncNow()).toBe(true);
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
});

test("the connection status follows background and foreground", async () => {
  const e = await started();
  expect(e.engine.connectionStatus()).toBe("connected");
  await e.engine.enterBackground();
  expect(e.engine.connectionStatus()).toBe("offline");
  await e.engine.enterForeground();
  await e.flush();
  expect(e.engine.connectionStatus()).toBe("connected");
});

test("coming back after the reconcile interval reconciles", async () => {
  env = await createTestEnv({
    transport: "websocket",
    reconnectDelay: 60_000,
    autoReconcileIntervalMs: 20,
  });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Todo", [{ id: "t1" }]);
  await env.engine.start();
  await env.flush();
  const urls = recordUrls();
  await env.engine.enterBackground();
  await new Promise((r) => setTimeout(r, 40));
  await env.engine.enterForeground();
  await env.flush(50);
  expect(urls.some((u) => u.includes("/api/entities/Todo/cursor"))).toBe(true);
});

test("a repeated 410 does not retry the pull in the background", async () => {
  const e = await started();
  e.server.primeNextPullStatus(410);
  await e.engine.pull();
  e.server.primeNextPullStatus(410);
  await e.engine.pull();
  // The second 410 schedules a pull 2s away.
  const urls = recordUrls();
  await e.engine.enterBackground();
  await new Promise((r) => setTimeout(r, 2_200));
  expect(urls.filter((u) => u.includes("/api/sync/pull"))).toEqual([]);
});

test("syncNow resolves a pending session before it pushes", async () => {
  const e = await started();
  const inner = globalThis.fetch;
  let failMe = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (failMe && String(input).includes("/api/auth/me")) throw new TypeError("network down");
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  e.signIn({ userId: "u1" }); // token rotation; the refresh fails
  await e.engine.pull();
  await e.flush(20);
  await e.engine.insert("Todo", { title: "held for the session" });
  expect(e.engine.pendingCount()).toBe(1);
  await e.engine.enterBackground();
  failMe = false;
  expect(await e.engine.syncNow()).toBe(true);
  expect(e.engine.pendingCount()).toBe(0);
});

test("an engine in the background still runs timers that are not requests", async () => {
  const e = await started();
  await e.engine.enterBackground();
  let ran = false;
  (e.engine as unknown as { later(ms: number, fn: () => void): void }).later(5, () => {
    ran = true;
  });
  await new Promise((r) => setTimeout(r, 30));
  expect(ran).toBe(true);
});

test("a write the server still has in flight finishes in the background", async () => {
  const e = await started();
  await e.engine.enterBackground();
  // A background task writes; the server answers that the op is still
  // in flight, so the engine pushes again 250 ms later.
  e.server.primeNextPushOutcome({ kind: "inFlight" });
  const write = e.engine.insert("Todo", { title: "from a background task" });
  const settled = await Promise.race([
    write.then(() => "done"),
    new Promise((r) => setTimeout(() => r("waiting"), 1_000)),
  ]);
  expect(settled).toBe("done");
  expect(e.engine.pendingCount()).toBe(0);
});

test("syncNow resolves a session that never resolved at startup", async () => {
  env = await createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const inner = globalThis.fetch;
  let failMe = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (failMe && String(input).includes("/api/auth/me")) throw new TypeError("network down");
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  await env.engine.start();
  await env.flush(20);
  await env.engine.insert("Todo", { title: "held for the session" });
  expect(env.engine.pendingCount()).toBe(1);
  await env.engine.enterBackground();
  failMe = false;
  expect(await env.engine.syncNow()).toBe(true);
  expect(env.engine.pendingCount()).toBe(0);
});

test("syncNow sends a held batch once when the first session resolves", async () => {
  env = await createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const inner = globalThis.fetch;
  let failMe = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (failMe && String(input).includes("/api/auth/me")) throw new TypeError("network down");
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  await env.engine.start();
  await env.flush(20);
  void env.engine.insert("Todo", { title: "held for the session" });
  await env.flush(20);
  await env.engine.enterBackground();
  failMe = false;
  const before = env.server.pushRequestCount;
  env.server.primeNextPushOutcome({ kind: "status", status: 429 });
  await env.engine.syncNow();
  expect(env.server.pushRequestCount - before).toBe(1);
});
