// A connection whose `sync-ready` carries `ordered: 1` sends changes in
// number order, so a live change that skips numbers skipped other users'
// changes. On a connection without it, a skipped number may be a lost
// change: the engine catches up with one pull. A periodic pull while
// connected catches a lost change that has no later change after it.

import { afterEach, expect, test } from "bun:test";
import { SyncEngine } from "./index";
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

/** Hold the engine's operation queue until the returned function runs. */
function blockQueue(e: TestEnv): () => void {
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  const queue = (e.engine as unknown as { opQueue: { enqueue(key: string, fn: () => Promise<unknown>): Promise<unknown> } })
    .opQueue;
  void queue.enqueue(`test-block:${Math.random()}`, () => gate);
  return release;
}

test("a reconcile whose response does not parse is not retried", async () => {
  env = await connected({ ordered: true });
  let reads = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Doc/cursor")) {
      reads += 1;
      return Promise.resolve(new Response("not json", { status: 200 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  await env.engine.reconcile(["Doc"]);
  await env.flush(1_400);
  expect(reads).toBe(1);
});

test("a 400 clears a pending retry, and a sweep with a 400 does not match the server", async () => {
  env = await connected({ ordered: true });
  const internals = env.engine as unknown as { matchedServerAt: number };
  // 503, then 400 from the explicit reconcile: the retry of the 503 does
  // not run.
  const reads = failListReads("Note", 503, 1);
  await env.engine.reconcile(["Note"]);
  restoreFetch?.();
  const after400 = failListReads("Note", 400, 5);
  await env.engine.reconcile(["Note"]);
  await env.flush(1_400);
  expect(reads()).toBe(1);
  expect(after400()).toBe(1);
  // A Note row, so the full sweep reads Note (and gets a 400).
  env.server.insert("Note", { id: "n1", ownerId: "u1" });
  await env.flush(50);
  expect(env.engine.store.get("Note", "n1")).toBeTruthy();
  const matchedBefore = internals.matchedServerAt;
  await env.engine.reconcile();
  expect(after400()).toBe(2);
  expect(internals.matchedServerAt).toBe(matchedBefore);
});

test("a reconcile retry that waited in the queue does not run in the background", async () => {
  env = await connected({ ordered: true });
  const reads = failListReads("Doc", 503, 1);
  await env.engine.reconcile(["Doc"]);
  const release = blockQueue(env);
  // The retry (250 ms) queues behind the block.
  await env.flush(400);
  const background = env.engine.enterBackground();
  release();
  await background;
  await env.flush(600);
  expect(reads()).toBe(1);
  await env.engine.enterForeground();
  await env.flush(600);
  expect(reads()).toBe(2);
});

test("a periodic pull that waited in the queue does not run after stop", async () => {
  env = await connected({ ordered: true, liveCatchUpIntervalMs: 30 });
  const pulls = countPulls();
  const release = blockQueue(env);
  await env.flush(80);
  env.engine.stop();
  release();
  await env.flush(100);
  expect(pulls()).toBe(0);
});

test("an interval of 0 turns the periodic pull off", async () => {
  env = await connected({ ordered: true, liveCatchUpIntervalMs: 0 });
  const pulls = countPulls();
  await env.flush(150);
  expect(pulls()).toBe(0);
});

test("a retry queued behind a reconcile that fails with a 400 does not run", async () => {
  env = await connected({ ordered: true });
  let reads = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Doc/cursor")) {
      reads += 1;
      if (reads === 1) return new Response('{"error":{"code":"DOWN","message":"no"}}', { status: 503 });
      // The explicit reconcile's 400 lands after the retry came due.
      await new Promise((r) => setTimeout(r, 400));
      return new Response('{"error":{"code":"BAD","message":"no"}}', { status: 400 });
    }
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  await env.engine.reconcile(["Doc"]);
  await env.engine.reconcile(["Doc"]);
  await env.flush(1_400);
  expect(reads).toBe(2);
});

test("a periodic pull that rebuilt the replica settles the initial sync", async () => {
  env = await connected({ ordered: true, liveCatchUpIntervalMs: 60 });
  expect(env.engine.isInitialSyncSettled()).toBe(true);
  env.server.primeNextPullStatus(410);
  await env.flush(400);
  expect(env.engine.isSynced()).toBe(true);
  expect(env.engine.isInitialSyncSettled()).toBe(true);
});

test("two hinted retries queued behind a long operation make one fetch each", async () => {
  env = await connected({ ordered: true });
  const counts = new Map<string, number>();
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    const m = url.match(/\/api\/entities\/(\w+)\/cursor/);
    if (m && (m[1] === "Alpha" || m[1] === "Beta")) {
      counts.set(m[1], (counts.get(m[1]) ?? 0) + 1);
      return Promise.resolve(new Response('{"error":{"code":"DOWN","message":"no"}}', { status: 503 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  const release = blockQueue(env);
  engine.queuePendingReconcile(["Alpha"]);
  // Past the one-second spacing, so the second hint schedules its own flush.
  await env.flush(1_200);
  engine.queuePendingReconcile(["Beta"]);
  await env.flush(300);
  release();
  // Inside the first retry delay (250 ms).
  await env.flush(150);
  expect(counts.get("Alpha")).toBe(1);
  expect(counts.get("Beta")).toBe(1);
});

test("a periodic pull whose rebuild failed leaves the initial sync unsettled", async () => {
  env = await connected({ ordered: true, liveCatchUpIntervalMs: 60_000 });
  let armed = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/sync/pull") && armed < 2) {
      armed += 1;
      const status = armed === 1 ? 410 : 503;
      return Promise.resolve(new Response('{"error":{"code":"X","message":"no"}}', { status }));
    }
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  // Fire the periodic pull now.
  const internals = env.engine as unknown as {
    config: { liveCatchUpIntervalMs?: number };
    connectionGeneration: number;
    scheduleLiveCatchUp(generation: number): void;
  };
  internals.config.liveCatchUpIntervalMs = 1;
  internals.scheduleLiveCatchUp(internals.connectionGeneration);
  internals.config.liveCatchUpIntervalMs = 60_000;
  await env.flush(100);
  expect(armed).toBe(2);
  expect(env.engine.isInitialSyncSettled()).toBe(false);
});

/** Shorter retry timing for one test: 10 ms base and 10 ms spacing. */
function fastRetries(): () => void {
  const statics = SyncEngine as unknown as Record<string, number>;
  const saved = {
    base: statics.PENDING_RECONCILE_RETRY_BASE_MS,
    interval: statics.PENDING_RECONCILE_MIN_INTERVAL_MS,
  };
  statics.PENDING_RECONCILE_RETRY_BASE_MS = 10;
  statics.PENDING_RECONCILE_MIN_INTERVAL_MS = 10;
  return () => {
    statics.PENDING_RECONCILE_RETRY_BASE_MS = saved.base;
    statics.PENDING_RECONCILE_MIN_INTERVAL_MS = saved.interval;
  };
}

/** Alpha's reads always fail with 503; Beta's succeed. Alpha's read
 *  number `gateAt` waits for the returned release. */
function failAlpha(gateAt: number): { reads: Map<string, number>; release: () => void; gated: () => boolean } {
  const reads = new Map<string, number>();
  let open: (() => void) | null = null;
  let waiting = false;
  const gate = new Promise<void>((r) => {
    open = r;
  });
  const inner = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    const m = url.match(/\/api\/entities\/(\w+)\/cursor/);
    if (m && (m[1] === "Alpha" || m[1] === "Beta")) {
      const n = (reads.get(m[1]) ?? 0) + 1;
      reads.set(m[1], n);
      if (m[1] === "Beta") return new Response('{"data":[],"next_cursor":null,"has_more":false}', { status: 200 });
      if (n === gateAt) {
        waiting = true;
        await gate;
      }
      return new Response('{"error":{"code":"DOWN","message":"no"}}', { status: 503 });
    }
    return inner(input, init);
  }) as typeof fetch;
  const restoreTiming = fastRetries();
  restoreFetch = () => {
    globalThis.fetch = inner;
    restoreTiming();
  };
  return { reads, release: () => open?.(), gated: () => waiting };
}

async function until(check: () => boolean, ms = 3_000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out");
    await new Promise((r) => setTimeout(r, 5));
  }
}

test("a hint during a failing fetch does not wait for that entity's backoff", async () => {
  env = await connected({ ordered: true });
  const alpha = failAlpha(7);
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  engine.queuePendingReconcile(["Alpha"]);
  // Six failures: Alpha's next delay is 10 ms * 2^6 = 640 ms.
  await until(alpha.gated);
  engine.queuePendingReconcile(["Beta"]);
  alpha.release();
  const releasedAt = Date.now();
  await until(() => (alpha.reads.get("Beta") ?? 0) === 1, 2_000);
  expect(Date.now() - releasedAt).toBeLessThan(300);
  expect(alpha.reads.get("Alpha")).toBe(7);
});

test("a hint does not wait for another entity's retry timer", async () => {
  env = await connected({ ordered: true });
  const alpha = failAlpha(Number.POSITIVE_INFINITY);
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  engine.queuePendingReconcile(["Alpha"]);
  await until(() => (alpha.reads.get("Alpha") ?? 0) === 7);
  // Alpha's eighth read is 1.28 s away.
  await env.flush(20);
  const hintedAt = Date.now();
  engine.queuePendingReconcile(["Beta"]);
  await until(() => (alpha.reads.get("Beta") ?? 0) === 1, 2_000);
  expect(Date.now() - hintedAt).toBeLessThan(400);
  expect(alpha.reads.get("Alpha")).toBe(7);
});

test("hints that keep coming do not hold back the reconcile", async () => {
  env = await connected({ ordered: true });
  let reads = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Gamma/cursor")) {
      reads += 1;
      return Promise.resolve(new Response('{"data":[],"next_cursor":null,"has_more":false}', { status: 200 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  // A hint every 50 ms, inside the 100 ms debounce each time.
  for (let i = 0; i < 12; i++) {
    engine.queuePendingReconcile(["Gamma"]);
    await env.flush(50);
  }
  expect(reads).toBeGreaterThanOrEqual(1);
});

test("a hint during a failed retry keeps the entity's backoff", async () => {
  env = await connected({ ordered: true });
  const alpha = failAlpha(4);
  const engine = env.engine as unknown as {
    queuePendingReconcile(entities: string[]): void;
    pendingReconcile: Map<string, { attempts: number }>;
    pendingReconcileQueued: boolean;
  };
  engine.queuePendingReconcile(["Alpha"]);
  await until(alpha.gated);
  engine.queuePendingReconcile(["Alpha"]);
  alpha.release();
  // The fourth failure's flush ends; the next waits 80 ms.
  await until(() => !engine.pendingReconcileQueued);
  expect(alpha.reads.get("Alpha")).toBe(4);
  expect(engine.pendingReconcile.get("Alpha")?.attempts).toBe(4);
});

test("a retry runs on time after the device clock moves back", async () => {
  env = await connected({ ordered: true });
  const alpha = failAlpha(Number.POSITIVE_INFINITY);
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  engine.queuePendingReconcile(["Alpha"]);
  await until(() => (alpha.reads.get("Alpha") ?? 0) === 1);
  const realNow = Date.now;
  Date.now = () => realNow() - 3_600_000;
  try {
    // The retry is due 10 ms after the failure.
    await until(() => (alpha.reads.get("Alpha") ?? 0) >= 2, 1_000);
  } finally {
    Date.now = realNow;
  }
});

test("a timer that fires early does not hold the fetch back a second", async () => {
  env = await connected({ ordered: true });
  let reads = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Gamma/cursor")) {
      reads += 1;
      return Promise.resolve(new Response('{"data":[],"next_cursor":null,"has_more":false}', { status: 200 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  const realSetTimeout = globalThis.setTimeout;
  // Every timer fires 2 ms before its delay.
  globalThis.setTimeout = ((fn: () => void, ms?: number) =>
    realSetTimeout(fn, Math.max(0, (ms ?? 0) - 2))) as unknown as typeof setTimeout;
  restoreFetch = () => {
    globalThis.fetch = inner;
    globalThis.setTimeout = realSetTimeout;
  };
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  const hintedAt = Date.now();
  engine.queuePendingReconcile(["Gamma"]);
  await until(() => reads === 1, 2_000);
  expect(Date.now() - hintedAt).toBeLessThan(500);
});

test("time the device slept counts toward a retry's delay", async () => {
  env = await connected({ ordered: true });
  let reads = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Alpha/cursor")) {
      reads += 1;
      return Promise.resolve(new Response('{"error":{"code":"DOWN","message":"no"}}', { status: 503 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  const realNow = Date.now;
  restoreFetch = () => {
    globalThis.fetch = inner;
    Date.now = realNow;
  };
  const engine = env.engine as unknown as {
    queuePendingReconcile(entities: string[]): void;
    schedulePendingReconcile(): void;
  };
  engine.queuePendingReconcile(["Alpha"]);
  await until(() => reads === 1);
  // An hour of sleep in which performance.now() did not advance; the app
  // comes back and schedules its retries.
  Date.now = () => realNow() + 3_600_000;
  engine.schedulePendingReconcile();
  const wokeAt = realNow();
  await until(() => reads === 2, 2_000);
  expect(realNow() - wokeAt).toBeLessThan(300);
});

test("a device time set forward and back does not stop the retries", async () => {
  env = await connected({ ordered: true });
  let reads = 0;
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Gamma/cursor")) {
      reads += 1;
      return Promise.resolve(new Response('{"data":[],"next_cursor":null,"has_more":false}', { status: 200 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  const realNow = Date.now;
  restoreFetch = () => {
    globalThis.fetch = inner;
    Date.now = realNow;
  };
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  // The hint reads the clock while the device's time is an hour ahead.
  Date.now = () => realNow() + 3_600_000;
  engine.queuePendingReconcile(["Gamma"]);
  Date.now = realNow;
  await until(() => reads === 1, 2_000);
});

test("hints every 2 ms keep the fetches a second apart", async () => {
  env = await connected({ ordered: true });
  const fetchedAt: number[] = [];
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Gamma/cursor")) {
      fetchedAt.push(performance.now());
      return Promise.resolve(new Response('{"data":[],"next_cursor":null,"has_more":false}', { status: 200 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  restoreFetch = () => {
    globalThis.fetch = inner;
  };
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  const started = performance.now();
  while (performance.now() - started < 2_400) {
    engine.queuePendingReconcile(["Gamma"]);
    await new Promise((r) => setTimeout(r, 2));
  }
  expect(fetchedAt.length).toBeGreaterThanOrEqual(2);
  for (let i = 1; i < fetchedAt.length; i++) {
    expect(fetchedAt[i]! - fetchedAt[i - 1]!).toBeGreaterThanOrEqual(995);
  }
});

test("a device time set back during a retry delay does not lengthen it", async () => {
  env = await connected({ ordered: true });
  const readAt: number[] = [];
  const inner = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/entities/Alpha/cursor")) {
      readAt.push(performance.now());
      return Promise.resolve(new Response('{"error":{"code":"DOWN","message":"no"}}', { status: 503 }));
    }
    return inner(input, init);
  }) as typeof fetch;
  const realNow = Date.now;
  restoreFetch = () => {
    globalThis.fetch = inner;
    Date.now = realNow;
  };
  const engine = env.engine as unknown as { queuePendingReconcile(entities: string[]): void };
  engine.queuePendingReconcile(["Alpha"]);
  await until(() => readAt.length === 1);
  // The retry comes a second after the first read (the spacing).
  Date.now = () => realNow() - 3_600_000;
  await until(() => readAt.length === 2, 3_000);
  expect(readAt[1]! - readAt[0]!).toBeLessThan(1_300);
});
