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

  test("the follower gets rows the leader applied before the follower opened", async () => {
    const appName = `follower-sync-now-${Math.random()}`;
    env = createTestEnv({ transport: "poll", multiTab: true, appName });
    env.signIn({ userId: "u1" });
    env.server.seed("Company", [{ id: "c1", name: "Acme" }]);
    await env.start();
    expect(env.engine.store.get("Company", "c1")).not.toBeNull();
    const follower = openTab(env, appName);
    tabs.push(follower);
    await follower.start();
    expect(follower.store.get("Company", "c1")).toBeNull();
    // The follower shows companies and deals.
    follower.observeEntity("Company");
    follower.observeEntity("Deal");
    env.server.insert("Deal", { id: "d1", title: "Renewal" });

    expect(await follower.syncNow()).toBe(true);
    expect(follower.store.get("Deal", "d1")).not.toBeNull();
    expect(follower.store.get("Company", "c1")).not.toBeNull();
  });

  test("resolves false when the leader does not accept the request", async () => {
    const { env, follower } = await twoTabs();
    // A leader that runs an older client does not know `sync-request`.
    const hooks = (env.engine as unknown as { orchestrator: { hooks: { onSyncRequested: unknown } } })
      .orchestrator.hooks;
    hooks.onSyncRequested = () => {};
    const statics = SyncEngine as unknown as { SYNC_ACCEPT_TIMEOUT_MS: number };
    const accept = statics.SYNC_ACCEPT_TIMEOUT_MS;
    statics.SYNC_ACCEPT_TIMEOUT_MS = 100;
    try {
      expect(await follower.syncNow()).toBe(false);
      expect((follower as unknown as { syncRequests: Map<string, unknown> }).syncRequests.size).toBe(0);
    } finally {
      statics.SYNC_ACCEPT_TIMEOUT_MS = accept;
    }
  });

  test("a promoted follower runs its call after it reads the stored queue", async () => {
    const { env, follower } = await twoTabs();
    const f = follower as unknown as {
      takeQueueStorage: (...args: unknown[]) => Promise<unknown>;
      syncNowAsLeader: () => Promise<boolean>;
    };
    let claimed = false;
    const claim = f.takeQueueStorage.bind(follower);
    f.takeQueueStorage = async (...args) => {
      await new Promise((r) => setTimeout(r, 100));
      const result = await claim(...args);
      claimed = true;
      return result;
    };
    let claimedAtSync = null as boolean | null;
    const sync = f.syncNowAsLeader.bind(follower);
    f.syncNowAsLeader = () => {
      claimedAtSync ??= claimed;
      return sync();
    };
    const call = follower.syncNow();
    env.engine.stop();
    expect(await call).toBe(true);
    expect(claimedAtSync).toBe(true);
  });

  test("a leader that lost the lead during the pull does not answer", async () => {
    const { env } = await twoTabs();
    const leader = env.engine as unknown as {
      isMultiTabLeader: boolean;
      broadcastToTabs: (p: unknown) => void;
      orchestrator: { handleMessage: (msg: unknown, from: string) => void };
    };
    const sent: { type?: string }[] = [];
    leader.broadcastToTabs = (p) => sent.push(p as { type?: string });
    leader.orchestrator.handleMessage({ type: "sync-request", request: "r1" }, "follower-tab");
    // Another tab takes the lead while the pull runs.
    leader.isMultiTabLeader = false;
    await env.flush(200);
    expect(sent.map((m) => m.type)).toContain("sync-accepted");
    expect(sent.map((m) => m.type)).not.toContain("sync-answer");
  });

  test("resolves false when the follower's replica resets before the answer applies", async () => {
    const { follower } = await twoTabs();
    const f = follower as unknown as {
      broadcastToTabs: (p: unknown) => void;
      resetReplicaInner: (opts: { wipeMutations: boolean; fromLeader: boolean }) => Promise<void>;
      multiTabHooks: () => {
        onSyncAccepted: (request: string) => void;
        onSyncAnswered: (request: string, ok: boolean) => void;
      };
    };
    const sent: { type?: string; request?: string }[] = [];
    f.broadcastToTabs = (p) => sent.push(p as { type?: string });
    const call = follower.syncNow();
    for (let i = 0; i < 10 && sent.length === 0; i++) await Promise.resolve();
    const request = sent.find((m) => m.type === "sync-request")!.request!;
    f.multiTabHooks().onSyncAccepted(request);
    // The leader reset the replica (another account signed in).
    await f.resetReplicaInner({ wipeMutations: false, fromLeader: true });
    f.multiTabHooks().onSyncAnswered(request, true);
    expect(await call).toBe(false);
  });

  test("request ids do not depend on the tab's clock and counter", async () => {
    const { follower } = await twoTabs();
    const f = follower as unknown as { broadcastToTabs: (p: unknown) => void };
    const sent: { type?: string; request?: string }[] = [];
    f.broadcastToTabs = (p) => sent.push(p as { type?: string });
    void follower.syncNow();
    for (let i = 0; i < 10 && sent.length === 0; i++) await Promise.resolve();
    const request = sent.find((m) => m.type === "sync-request")!.request!;
    // A random UUID, not a time and a per-tab counter that another tab can
    // repeat in the same millisecond.
    expect(request).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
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
