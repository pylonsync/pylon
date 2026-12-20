// `syncNow()` in a follower tab. Only the leader talks to the server, so the
// follower asks the leader to run it, and resolves with the leader's result
// after the rows of the leader's pull are in this tab.

import { afterEach, describe, expect, test } from "bun:test";

import { SyncEngine } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";

type Internal = { isMultiTabLeader: boolean };

/** A second tab of the app in `env`: same storage, same channel. */
function openTab(env: TestEnv, appName: string): SyncEngine {
  return new SyncEngine({
    baseUrl: "http://test.invalid",
    appName,
    persist: false,
    storage: (env.engine as unknown as { storage: never }).storage,
    transport: "poll",
    reconcileMinIntervalMs: 0,
    multiTab: true,
  });
}

const isLeader = (engine: SyncEngine) => (engine as unknown as Internal).isMultiTabLeader;

describe("syncNow in a follower tab", () => {
  let env: TestEnv | null = null;
  const tabs: SyncEngine[] = [];
  afterEach(async () => {
    for (const tab of tabs) tab.stop();
    tabs.length = 0;
    if (env) await env.dispose();
    env = null;
  });

  async function twoTabs(): Promise<{ env: TestEnv; follower: SyncEngine }> {
    const appName = `follower-sync-now-${Math.random()}`;
    env = createTestEnv({ transport: "poll", multiTab: true, appName });
    env.signIn({ userId: "u1" });
    await env.start();
    const follower = openTab(env, appName);
    tabs.push(follower);
    await follower.start();
    expect(isLeader(env.engine)).toBe(true);
    expect(isLeader(follower)).toBe(false);
    return { env, follower };
  }

  test("resolves true after the rows of the leader's pull are in the follower", async () => {
    const { env, follower } = await twoTabs();
    // Written on the server with no change event to the leader, as a
    // server function does.
    env.server.insert("Company", { id: "c1", name: "Acme" });
    env.server.insert("Deal", { id: "d1", title: "Renewal" });

    const ok = await follower.syncNow();

    expect(ok).toBe(true);
    expect(follower.store.get("Company", "c1")).not.toBeNull();
    expect(follower.store.get("Deal", "d1")).not.toBeNull();
  });

  test("a follower runs its call itself when the leader closes before it answers", async () => {
    const { env, follower } = await twoTabs();
    env.server.insert("Company", { id: "c1", name: "Acme" });

    const call = follower.syncNow();
    env.engine.stop();

    expect(await call).toBe(true);
    expect(isLeader(follower)).toBe(true);
    expect(follower.store.get("Company", "c1")).not.toBeNull();
  });

  test("stop() resolves a call that no leader answered as false", async () => {
    const { follower } = await twoTabs();
    const waiting = (follower as unknown as { syncRequests: Map<string, unknown> }).syncRequests;
    const call = follower.syncNow();
    // Microtasks only: the leader gets no chance to answer.
    for (let i = 0; i < 10 && waiting.size === 0; i++) await Promise.resolve();
    // The request is out, and this tab stops before an answer comes.
    expect(waiting.size).toBe(1);
    follower.stop();
    expect(await call).toBe(false);
  });
});
