// Regression tests for HTTP request timeouts and transient pull retry:
//  - pylonFetch aborts hung requests after timeoutMs (and honors outer signal)
//  - pylonFetchRaw stays unbounded by default (for SSE streams) unless timeoutMs is set
//  - SyncEngine aborts a hung /api/sync/pull after requestTimeoutMs, unblocks
//    OpQueue + pullHold, clears pulling progress, and retries until synced
//  - SyncEngine aborts a hung /api/auth/me after requestTimeoutMs
//  - SyncEngine.stop() aborts in-flight fetches and suppresses pull retries

import { afterEach, describe, expect, test } from "bun:test";
import { SyncEngine } from "./index";
import { pylonFetch, pylonFetchRaw } from "./transport";

const realFetch = globalThis.fetch;
const realWebSocket = (globalThis as { WebSocket?: unknown }).WebSocket;

/** Build a fetch stub that hangs until its AbortSignal fires. */
function hangingFetch(onSignal?: (signal: AbortSignal | undefined) => void): typeof fetch {
  return ((_input: RequestInfo | URL, init?: RequestInit) => {
    const signal = init?.signal ?? undefined;
    onSignal?.(signal);
    return new Promise<Response>((_resolve, reject) => {
      if (signal?.aborted) {
        reject(signal.reason ?? new Error("aborted"));
        return;
      }
      signal?.addEventListener(
        "abort",
        () => reject(signal.reason ?? new Error("aborted")),
        { once: true },
      );
    });
  }) as typeof fetch;
}

class QuietWebSocket {
  static readonly OPEN = 1;
  readyState = 1;
  binaryType = "arraybuffer";
  onopen: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  constructor(_url: string, _proto?: string | string[]) {
    queueMicrotask(() => {
      this.onopen?.(new Event("open"));
      this.onmessage?.({ data: '{"type":"sync-ready"}' } as MessageEvent);
    });
  }
  send(_data: string): void {}
  close(): void {
    this.readyState = 3;
  }
}

describe("request timeouts and pull retry", () => {
  const engines: SyncEngine[] = [];

  afterEach(() => {
    for (const e of engines.splice(0)) e.stop();
    globalThis.fetch = realFetch;
    (globalThis as { WebSocket?: unknown }).WebSocket = realWebSocket;
  });

  test("pylonFetch aborts a hung request after timeoutMs", async () => {
    let sawSignal = false;
    globalThis.fetch = hangingFetch((s) => {
      sawSignal = s !== undefined;
    });

    let caught: Error | null = null;
    try {
      await pylonFetch(
        { baseUrl: "http://stub.invalid" },
        "/api/fn/slow",
        { timeoutMs: 25 },
      );
    } catch (err) {
      caught = err as Error;
    }
    expect(sawSignal).toBe(true);
    expect(caught).not.toBeNull();
    expect(caught?.name).toBe("TimeoutError");
  });

  test("pylonFetch honors an outer AbortSignal before timeoutMs expires", async () => {
    globalThis.fetch = hangingFetch();
    const outer = new AbortController();
    setTimeout(() => outer.abort(new Error("caller-cancelled")), 15);

    let caught: Error | null = null;
    try {
      await pylonFetch(
        { baseUrl: "http://stub.invalid" },
        "/api/fn/slow",
        { timeoutMs: 5_000, signal: outer.signal },
      );
    } catch (err) {
      caught = err as Error;
    }
    expect(caught?.message).toBe("caller-cancelled");
  });

  test("pylonFetchRaw only times out when timeoutMs is explicitly set", async () => {
    let observedSignal: AbortSignal | undefined;
    globalThis.fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
      observedSignal = init?.signal ?? undefined;
      return new Response("ok", { status: 200 });
    }) as typeof fetch;

    const res = await pylonFetchRaw(
      { baseUrl: "http://stub.invalid" },
      "/api/fn/stream",
    );
    expect(res.ok).toBe(true);
    expect(observedSignal).toBeUndefined();

    // With explicit timeoutMs, a hung raw request aborts.
    globalThis.fetch = hangingFetch();
    let caught: Error | null = null;
    try {
      await pylonFetchRaw(
        { baseUrl: "http://stub.invalid" },
        "/api/files/upload",
        { method: "PUT", timeoutMs: 25 },
      );
    } catch (err) {
      caught = err as Error;
    }
    expect(caught?.name).toBe("TimeoutError");
  });

  test("SyncEngine aborts a hung pull, clears pulling state, and retries to synced", async () => {
    (globalThis as { WebSocket?: unknown }).WebSocket = QuietWebSocket;

    let pullAttempts = 0;
    globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
      const url = input.toString();
      if (url.includes("/api/auth/me")) {
        return Promise.resolve(
          new Response(JSON.stringify({ user_id: "u1", tenant_id: null }), {
            status: 200,
            headers: { "content-type": "application/json" },
          }),
        );
      }
      if (url.includes("/api/sync/pull")) {
        pullAttempts += 1;
        if (pullAttempts === 1) {
          // First pull hangs on a half-open mobile socket.
          return hangingFetch()(input, init);
        }
        return Promise.resolve(
          new Response(
            JSON.stringify({
              changes: [
                {
                  seq: 1,
                  entity: "Todo",
                  row_id: "t1",
                  kind: "insert",
                  data: { id: "t1", title: "recovered" },
                  timestamp: "",
                },
              ],
              cursor: { last_seq: 1 },
              has_more: false,
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          ),
        );
      }
      return Promise.resolve(new Response("{}", { status: 200 }));
    }) as typeof fetch;

    const engine = new SyncEngine({
      baseUrl: "http://stub.invalid",
      persist: false,
      multiTab: false,
      requestTimeoutMs: 30,
      reconnectDelay: 20,
      pingIntervalMs: 60_000,
    });
    engines.push(engine);

    await engine.start();
    // Wait for first pull to time out (30ms) + retry backoff (20ms) + second pull.
    await new Promise((r) => setTimeout(r, 150));

    expect(pullAttempts).toBeGreaterThanOrEqual(2);
    expect(engine.isSynced()).toBe(true);
    expect(engine.syncProgress().pulling).toBe(false);
    const rows = engine.store.list("Todo");
    expect(rows.length).toBe(1);
    expect(rows[0].title).toBe("recovered");
  });

  test("SyncEngine aborts hung /api/auth/me and stop() aborts in-flight pulls", async () => {
    (globalThis as { WebSocket?: unknown }).WebSocket = QuietWebSocket;

    let meAborted = false;
    let pullAborted = false;
    let pullAttempts = 0;

    globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
      const url = input.toString();
      if (url.includes("/api/auth/me")) {
        return hangingFetch((s) => {
          s?.addEventListener("abort", () => {
            meAborted = true;
          });
        })(input, init);
      }
      if (url.includes("/api/sync/pull")) {
        pullAttempts += 1;
        return hangingFetch((s) => {
          s?.addEventListener("abort", () => {
            pullAborted = true;
          });
        })(input, init);
      }
      return Promise.resolve(new Response("{}", { status: 200 }));
    }) as typeof fetch;

    const engine = new SyncEngine({
      baseUrl: "http://stub.invalid",
      persist: false,
      multiTab: false,
      requestTimeoutMs: 40,
      reconnectDelay: 30,
      pingIntervalMs: 60_000,
    });
    engines.push(engine);

    const startPromise = engine.start();
    // Let /api/auth/me time out on its own (40ms).
    await new Promise((r) => setTimeout(r, 65));
    expect(meAborted).toBe(true);
    await startPromise;

    // Now stop() while the pull is in flight — must abort immediately
    // and suppress any retry.
    await new Promise((r) => setTimeout(r, 10));
    const attemptsBeforeStop = pullAttempts;
    engine.stop();
    expect(pullAborted).toBe(true);

    await new Promise((r) => setTimeout(r, 80));
    expect(pullAttempts).toBe(attemptsBeforeStop);
  });
});
