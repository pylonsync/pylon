// A tab opened after the leader has started drops its own /api/auth/me
// answer and waits for the leader's session. The leader sends it when the
// tab asks for its status; without it `sessionResolved()` stays false and
// an auth gate in that tab shows a loading state forever.

import { afterEach, expect, test } from "bun:test";
import { SyncEngine } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";

let env: TestEnv | null = null;
let late: SyncEngine | null = null;

afterEach(async () => {
  late?.stop();
  late = null;
  if (env) {
    await env.dispose();
    env = null;
  }
});

function openTab(env: TestEnv, appName: string): SyncEngine {
  return new SyncEngine({
    baseUrl: "http://test.invalid",
    appName,
    persist: false,
    storage: (env.engine as unknown as { storage: never }).storage,
    transport: "poll",
    multiTab: true,
  });
}

async function resolvedUser(engine: SyncEngine): Promise<string | null | undefined> {
  const deadline = Date.now() + 3000;
  while (!engine.sessionResolved() && Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 25));
  }
  return engine.sessionResolved() ? engine.resolvedSession().userId : undefined;
}

test("a tab opened after the leader started gets the resolved session", async () => {
  env = createTestEnv({ transport: "poll", multiTab: true, appName: "late-tab" });
  env.signIn({ userId: "u1" });
  await env.start();
  expect(env.engine.sessionResolved()).toBe(true);

  late = openTab(env, "late-tab");
  await late.start();
  expect(await resolvedUser(late)).toBe("u1");
});

test("a tab opened right after a sign-in gets the new identity, not the cached one", async () => {
  env = createTestEnv({ transport: "poll", multiTab: true, appName: "late-tab-2" });
  await env.start();
  expect(env.engine.resolvedSession().userId).toBeNull();
  // The token changes in storage; the leader has not refreshed yet.
  env.signIn({ userId: "u2" });

  late = openTab(env, "late-tab-2");
  await late.start();
  expect(await resolvedUser(late)).toBe("u2");
});

test("a tab opened after the leader's session fetch failed still gets the new identity", async () => {
  env = createTestEnv({ transport: "poll", multiTab: true, appName: "late-tab-3" });
  await env.start();
  const serve = globalThis.fetch;
  let failures = 1;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me") && failures > 0) {
      failures -= 1;
      return new Response("", { status: 503 });
    }
    return serve(input, init);
  }) as typeof fetch;

  // The leader's next pull sees the new token; its session fetch fails.
  env.signIn({ userId: "u3" });
  await env.engine.pull();
  await env.flush(100);
  expect(failures).toBe(0);
  expect(env.engine.resolvedSession().userId).not.toBe("u3");

  late = openTab(env, "late-tab-3");
  await late.start();
  expect(await resolvedUser(late)).toBe("u3");
});

test("a session answer for a token that changed since is not applied", async () => {
  env = createTestEnv({ transport: "poll", multiTab: true, appName: "late-tab-4" });
  await env.start();
  const serve = globalThis.fetch;
  let releaseA: () => void = () => {};
  const heldA = new Promise<void>((r) => (releaseA = r));
  let holdNext = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me") && holdNext) {
      holdNext = false;
      // Answer as the token was when the request went out, but late.
      const answer = await serve(input, init);
      await heldA;
      return answer;
    }
    return serve(input, init);
  }) as typeof fetch;

  // The app signs in as A and asks for the new session at once.
  env.signIn({ userId: "ua" });
  const refreshA = env.engine.notifySessionChanged();
  await env.flush(50);
  // A second sign-in while user A's answer is still in flight.
  env.signIn({ userId: "ub" });
  releaseA();
  await refreshA;
  await env.flush(100);
  await env.engine.pull();
  await env.flush(200);
  expect(env.engine.resolvedSession().userId).toBe("ub");
});

test("a retried session fetch rebuilds the replica again, with the current rows", async () => {
  env = createTestEnv({ transport: "poll", multiTab: true, appName: "late-tab-5" });
  await env.start();
  const serve = globalThis.fetch;
  let failures = 1;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me") && failures > 0) {
      failures -= 1;
      return new Response("", { status: 503 });
    }
    return serve(input, init);
  }) as typeof fetch;

  const token = env.signIn({ userId: "u5" });
  env.server.insert("Todo", { id: "t1", title: "kept", ownerId: "u5" });
  await env.engine.pull();
  await env.flush(100);
  expect(failures).toBe(0);
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();

  // Nothing says which org or user the rebuilt rows belong to, so the
  // retried read resets the replica and pulls it again.
  let pullsAfter = 0;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).includes("/api/sync/pull")) pullsAfter += 1;
    return serve(input, init);
  }) as typeof fetch;

  late = openTab(env, "late-tab-5");
  await late.start();
  expect(await resolvedUser(late)).toBe("u5");
  await env.flush(200);
  expect(pullsAfter).toBeGreaterThan(0);
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(token).toBeTruthy();
});

// A follower's own bootstrap read is a fallback for a leader session that
// has not arrived. Once the tab is promoted, its promotion read is newer.
type FallbackInternals = {
  isMultiTabLeader: boolean;
  sessionReadSeq: number;
  applyFollowerFallbackSession(read: { session: unknown; token: string | null; seq: number }): Promise<boolean>;
  applySessionTransition(session: unknown, broadcast: boolean, opts: { token?: string | null; readSeq?: number }): Promise<boolean>;
};

const sessionOf = (userId: string) => ({ userId, tenantId: null, isAdmin: false, roles: [] });

function unstartedTab(appName: string): SyncEngine {
  late = new SyncEngine({ baseUrl: "http://test.invalid", appName, persist: false, transport: "poll", multiTab: false });
  return late;
}

test("a tab promoted to leader does not apply its follower fallback", async () => {
  const tab = unstartedTab("fallback-1");
  const internals = tab as unknown as FallbackInternals;
  internals.isMultiTabLeader = true;
  const applied = await internals.applyFollowerFallbackSession({ session: sessionOf("old"), token: null, seq: 1 });
  expect(applied).toBe(false);
  expect(tab.sessionResolved()).toBe(false);
});

test("the follower fallback does not make a later read stale", async () => {
  const tab = unstartedTab("fallback-2");
  const internals = tab as unknown as FallbackInternals;
  internals.isMultiTabLeader = false;
  // Read 1 is the bootstrap read; read 2 went out after it.
  internals.sessionReadSeq = 2;
  await internals.applyFollowerFallbackSession({ session: sessionOf("old"), token: null, seq: 1 });
  await internals.applySessionTransition(sessionOf("new"), false, { token: null, readSeq: 2 });
  expect(tab.resolvedSession().userId).toBe("new");
});
