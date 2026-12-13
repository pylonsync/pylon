// A server that does not use a sync relay for the app answers
// `GET /api/sync/relay-token` with 404. An engine with `relay: true` then
// syncs over the server's own socket for the rest of its life. Any other
// failure is retried against the relay.

import { afterEach, describe, expect, test } from "bun:test";

import { SyncEngine } from "./index";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

function engine(): SyncEngine {
  return new SyncEngine({
    baseUrl: "http://t.invalid",
    appName: "relay-fallback",
    persist: false,
    multiTab: false,
    relay: true,
  });
}

/** Answers relay-token requests with `status`, counting them. */
function stubRelayToken(status: number): { calls: number } {
  const seen = { calls: 0 };
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    if (String(input).includes("/api/sync/relay-token")) seen.calls += 1;
    const body =
      status === 200 ? { token: "blob", url: "wss://relay.invalid/sync/ws?app=a" } : {};
    return new Response(JSON.stringify(body), {
      status,
      headers: { "content-type": "application/json" },
    });
  }) as typeof fetch;
  return seen;
}

type Resolver = { fetchRelayTarget(): Promise<unknown> };

describe("relay fallback", () => {
  test("a 404 selects the server socket, and later attempts skip the relay", async () => {
    const seen = stubRelayToken(404);
    const e = engine() as unknown as Resolver;
    expect(await e.fetchRelayTarget()).toBe("origin");
    expect(await e.fetchRelayTarget()).toBe("origin");
    expect(seen.calls).toBe(1);
  });

  test("other failures retry the relay", async () => {
    for (const status of [401, 500, 503]) {
      const seen = stubRelayToken(status);
      const e = engine() as unknown as Resolver;
      expect(await e.fetchRelayTarget()).toBeNull();
      expect(await e.fetchRelayTarget()).toBeNull();
      expect(seen.calls).toBe(2);
    }
  });

  test("a minted token selects the relay", async () => {
    stubRelayToken(200);
    const e = engine() as unknown as Resolver;
    expect(await e.fetchRelayTarget()).toEqual({
      url: "wss://relay.invalid/sync/ws?app=a&since=0",
      blob: "blob",
    });
  });
});
