// The engine closes its live connection when the app goes to the
// background, sends queued writes first, and connects again at once when
// the app comes back or the network returns. Parity with the Swift
// engine's AppLifecycleTests.

import { afterEach, expect, test } from "bun:test";
import { createTestEnv, type TestEnv } from "./test-harness";

let env: TestEnv | null = null;
afterEach(async () => {
  if (env) {
    await env.dispose();
    env = null;
  }
});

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
