// `sessionResolved()` tells readers whether `/api/auth/me` has answered.
// Before it does, `resolvedSession()` is the empty placeholder — a route
// guard that reads `userId == null` as "signed out" sends a returning
// user to the sign-in screen on every cold launch. The flag flips on the
// first answer, anonymous or not, and notifies store subscribers.

import { afterEach, expect, test } from "bun:test";
import { SyncEngine } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";

let env: TestEnv | null = null;

afterEach(async () => {
  if (env) {
    await env.dispose();
    env = null;
  }
});

test("unresolved before start; resolved after /api/auth/me answers anonymous", async () => {
  env = await createTestEnv({ transport: "poll" });
  const { engine } = env;
  expect(engine.sessionResolved()).toBe(false);
  let notified = 0;
  engine.store.subscribe(() => {
    notified++;
  });
  await engine.start();
  expect(engine.sessionResolved()).toBe(true);
  expect(engine.resolvedSession().userId).toBeNull();
  // The placeholder and the anonymous answer are identical, so only the
  // resolved flag changed — subscribers must still hear about it.
  expect(notified).toBeGreaterThan(0);
});

test("resolved with the signed-in identity", async () => {
  env = await createTestEnv({ transport: "poll" });
  env.signIn({ userId: "u1" });
  await env.engine.start();
  expect(env.engine.sessionResolved()).toBe(true);
  expect(env.engine.resolvedSession().userId).toBe("u1");
});

test("an offline start leaves the session unresolved instead of reporting anonymous", async () => {
  // A cold launch with no network: /api/auth/me never answers, so the
  // engine cannot know who the user is. `sessionResolved()` must stay
  // false. A mobile route guard that read the placeholder `userId: null`
  // as "signed out" would send a signed-in user to the sign-in screen
  // every time they open the app on a plane.
  const original = globalThis.fetch;
  globalThis.fetch = (async () => {
    throw new Error("simulated network failure (offline)");
  }) as unknown as typeof fetch;
  const engine = new SyncEngine({
    baseUrl: "http://stub.invalid",
    persist: false,
    multiTab: false,
  });
  try {
    await engine.start();
    expect(engine.sessionResolved()).toBe(false);
    expect(engine.resolvedSession().userId).toBeNull();
  } finally {
    engine.stop();
    globalThis.fetch = original;
  }
});

test("a follower tab joining an already-started leader resolves its session", async () => {
  env = await createTestEnv({ transport: "poll" });
  const shared = new Map<string, string>();
  const storage = {
    get: (k: string) => shared.get(k) ?? null,
    set: (k: string, v: string) => {
      shared.set(k, v);
    },
    remove: (k: string) => {
      shared.delete(k);
    },
  };
  const appName = `mt-session-${Math.random().toString(36).slice(2)}`;
  const tokenKey = `pylon:${appName}:token`;
  storage.set(tokenKey, env.server.signIn({ userId: "u1" }));

  const leader = new SyncEngine({
    baseUrl: "http://test.local",
    appName,
    persist: false,
    multiTab: true,
    transport: "poll",
    pollInterval: 60_000,
    storage,
  });
  let follower: SyncEngine | null = null;
  try {
    await leader.start();
    expect(leader.sessionResolved()).toBe(true);
    expect(leader.resolvedSession().userId).toBe("u1");

    // Open a second tab after the leader has already finished its initial
    // session broadcast. Block /api/auth/me on the follower so it can ONLY
    // learn the session from the leader's `sync-status-request` reply.
    await new Promise((r) => setTimeout(r, 20));
    const origFetch = globalThis.fetch;
    globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/api/auth/me")) {
        return Promise.reject(new Error("blocked on follower"));
      }
      return origFetch(input, init);
    }) as typeof fetch;
    try {
      follower = new SyncEngine({
        baseUrl: "http://test.local",
        appName,
        persist: false,
        multiTab: true,
        transport: "poll",
        pollInterval: 60_000,
        storage,
      });
      await follower.start();

      const deadline = Date.now() + 2_000;
      while (!follower.sessionResolved() && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 20));
      }
      expect(follower.sessionResolved()).toBe(true);
      expect(follower.resolvedSession().userId).toBe("u1");
    } finally {
      globalThis.fetch = origFetch;
    }

    // Sign in as a new user in shared storage and trigger notifySessionChanged()
    // from the follower — the leader must refresh and broadcast to both tabs.
    storage.set(tokenKey, env.server.signIn({ userId: "u2" }));
    await follower.notifySessionChanged();
    const deadline2 = Date.now() + 2_000;
    while (follower.resolvedSession().userId !== "u2" && Date.now() < deadline2) {
      await new Promise((r) => setTimeout(r, 20));
    }
    expect(leader.resolvedSession().userId).toBe("u2");
    expect(follower.resolvedSession().userId).toBe("u2");
  } finally {
    follower?.stop();
    leader.stop();
  }
});
