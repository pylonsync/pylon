// A first sync is one snapshot. Measured on the Veritas build: after a
// 12-page snapshot, the client fetched every entity a second time through
// /api/entities/<E>/cursor (28 requests, 6.5 MB), because the connect
// reconcile ran after a later delta pull reset the "started from zero"
// flag, and empty observed entities each started their own reconcile.

import { afterEach, expect, test } from "bun:test";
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

test("a cold start with a websocket makes no cursor requests after the snapshot", async () => {
  env = await createTestEnv({ transport: "websocket" });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Property", Array.from({ length: 50 }, (_, i) => ({ id: `p${i}` })));
  env.server.seed("Visit", Array.from({ length: 20 }, (_, i) => ({ id: `v${i}` })));
  const urls = recordUrls();
  // Screens observe entities before and during the first sync, including
  // ones with no rows.
  env.engine.observeEntity("Property");
  env.engine.observeEntity("Member");
  await env.engine.start();
  env.engine.observeEntity("Task");
  await env.flush();
  await env.engine.pull();
  await env.flush();

  expect(env.engine.store.list("Property").length).toBe(50);
  expect(env.engine.store.list("Visit").length).toBe(20);
  expect(urls.filter((u) => u.includes("/cursor"))).toEqual([]);
});

test("a reconnect within the interval skips the sweep; after it, the sweep runs", async () => {
  env = await createTestEnv({ transport: "websocket", autoReconcileIntervalMs: 50, reconnectDelay: 5 });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Property", [{ id: "p1" }]);
  await env.engine.start();
  await env.flush();
  const urls = recordUrls();

  env.transport.closeLatestWs();
  await env.flush();
  expect(urls.filter((u) => u.includes("/cursor"))).toEqual([]);

  await new Promise((r) => setTimeout(r, 60));
  env.transport.closeLatestWs();
  await env.flush();
  await env.flush(100);
  expect(urls.some((u) => u.includes("/api/entities/Property/cursor"))).toBe(true);
});

test("a 4410 close reads the session and sweeps after the reconnect, even within the interval", async () => {
  env = await createTestEnv({ transport: "websocket", autoReconcileIntervalMs: 60_000, reconnectDelay: 5 });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Property", [{ id: "p1" }]);
  await env.engine.start();
  await env.flush();
  const urls = recordUrls();

  // The server closed it with frames this replica did not get: a lost
  // `sync-reconcile` or `session-changed` is not in a pull.
  env.transport.closeLatestWs(4410);
  await env.flush();
  await env.flush(100);
  expect(urls.filter((u) => u.includes("/api/auth/me")).length).toBe(1);
  expect(urls.some((u) => u.includes("/api/entities/Property/cursor"))).toBe(true);

  // The next ordinary drop goes back to the interval.
  urls.length = 0;
  env.transport.closeLatestWs();
  await env.flush();
  await env.flush(100);
  expect(urls.filter((u) => u.includes("/api/auth/me"))).toEqual([]);
  expect(urls.filter((u) => u.includes("/cursor"))).toEqual([]);
});

test("a 4410 close sweeps after the reconnect even within the debounce of the last sweep", async () => {
  env = await createTestEnv({
    transport: "websocket",
    autoReconcileIntervalMs: 60_000,
    reconcileMinIntervalMs: 60_000,
    reconnectDelay: 5,
  });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Property", [{ id: "p1" }]);
  await env.engine.start();
  await env.flush();
  await env.engine.reconcile();
  const urls = recordUrls();
  env.transport.closeLatestWs(4410);
  await env.flush();
  await env.flush(100);
  expect(urls.some((u) => u.includes("/api/entities/Property/cursor"))).toBe(true);
});

test("a 4410 close recovers when the connection's pulls fail and a later pull succeeds", async () => {
  env = await createTestEnv({ transport: "websocket", autoReconcileIntervalMs: 60_000, reconnectDelay: 5 });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Property", [{ id: "p1" }]);
  await env.engine.start();
  await env.flush();
  const urls = recordUrls();
  // Both pulls the connection's fence makes fail; a later retry succeeds.
  let failPulls = 2;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/sync/pull") && failPulls > 0) {
      failPulls -= 1;
      urls.push(url);
      return Promise.resolve(new Response('{"error":{"code":"UNAVAILABLE","message":"retry"}}', { status: 503 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  env.transport.closeLatestWs(4410);
  await env.flush();
  await env.flush(1_500);
  expect(failPulls).toBe(0);
  expect(urls.filter((u) => u.includes("/api/sync/pull")).length).toBeGreaterThanOrEqual(2);
  expect(urls.filter((u) => u.includes("/api/auth/me")).length).toBe(1);
  expect(urls.some((u) => u.includes("/api/entities/Property/cursor"))).toBe(true);
});

test("after a 4410 close, an entity the snapshot found empty is fetched when first observed", async () => {
  env = await createTestEnv({ transport: "websocket", autoReconcileIntervalMs: 60_000, reconnectDelay: 5 });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Property", [{ id: "p1" }]);
  await env.engine.start();
  await env.flush();
  env.transport.closeLatestWs(4410);
  await env.flush();
  await env.flush(100);
  // A share during the disconnect made a Document readable; its hint was lost.
  env.server.seed("Document", [{ id: "d1" }]);
  env.engine.observeEntity("Document");
  await env.flush();
  await env.flush(100);
  expect(env.engine.store.get("Document", "d1")).toBeTruthy();
});

/** A minimal `document` so the engine attaches its visibility listener. */
function installDocument() {
  const target = new EventTarget() as EventTarget & { visibilityState: string };
  target.visibilityState = "visible";
  const g = globalThis as { document?: unknown };
  const previous = g.document;
  g.document = target;
  return {
    foreground() {
      target.dispatchEvent(new Event("visibilitychange"));
    },
    restore() {
      if (previous === undefined) delete g.document;
      else g.document = previous;
    },
  };
}

test("coming to the foreground does not sweep unless the app was offline", async () => {
  const doc = installDocument();
  try {
    env = await createTestEnv({ transport: "websocket", autoReconcileIntervalMs: 20, reconnectDelay: 5 });
    env.server.snapshotMode = true;
    env.signIn({ userId: "u1" });
    env.server.seed("Property", [{ id: "p1" }]);
    await env.engine.start();
    await env.flush();
    const urls = recordUrls();

    // Long past the interval, but the connection never dropped.
    await new Promise((r) => setTimeout(r, 40));
    doc.foreground();
    await env.flush();
    expect(urls.filter((u) => u.includes("/cursor"))).toEqual([]);

    // The connection drops (a phone in a pocket), then the app comes back.
    env.transport.closeLatestWs();
    await env.flush(50);
    doc.foreground();
    await env.flush(50);
    expect(urls.some((u) => u.includes("/api/entities/Property/cursor"))).toBe(true);

    // Swept: the next foreground does not sweep again.
    const swept = urls.length;
    doc.foreground();
    await env.flush();
    expect(urls.slice(swept).filter((u) => u.includes("/cursor"))).toEqual([]);
  } finally {
    doc.restore();
  }
});

test("a catch-up snapshot that could not remove deletes is followed by a sweep", async () => {
  env = await createTestEnv({ transport: "websocket", reconnectDelay: 5 });
  env.server.snapshotMode = true;
  env.signIn({ userId: "u1" });
  env.server.seed("Lead", [{ id: "a" }, { id: "b" }]);
  await env.engine.start();
  await env.flush();

  // An older server: its snapshot does not list the entities it covers.
  env.server.omitSnapshotEntities = true;
  env.server.farBehind = () => true;
  env.server.delete("Lead", "b");
  const urls = recordUrls();
  await env.engine.pull();
  // The snapshot could not drop b.
  env.transport.closeLatestWs();
  await env.flush(50);
  expect(urls.some((u) => u.includes("/api/entities/Lead/cursor"))).toBe(true);
  expect(env.engine.store.list("Lead").map((r) => r.id)).toEqual(["a"]);
});
