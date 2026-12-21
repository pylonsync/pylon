// A pull that sees a new token resets the replica. When its session read
// fails, only a retry of that read may skip a second reset. These cases
// check that no other session change skips a reset it needs, so one
// identity's rows never stay in another identity's replica.

import { afterEach, expect, test } from "bun:test";
import type { ReplicaPersistence } from "./persistence";
import { createTestEnv, type TestEnv } from "./test-harness";

type Row = Record<string, unknown>;

let env: TestEnv | null = null;
const realFetch = globalThis.fetch;

afterEach(async () => {
  if (env) {
    await env.dispose();
    env = null;
  }
  globalThis.fetch = realFetch;
});

/** Fail the next `count` /api/auth/me requests with a 503. */
function failSessionReads(count: number): () => number {
  const serve = globalThis.fetch;
  let left = count;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me") && left > 0) {
      left -= 1;
      return new Response("", { status: 503 });
    }
    return serve(input, init);
  }) as typeof fetch;
  return () => left;
}

const byOrg = (_e: string, rows: Row[], auth: { tenantId: string | null }) =>
  rows.filter((r) => r.orgId === auth.tenantId);
const byOwner = (_e: string, rows: Row[], auth: { userId: string | null }) =>
  rows.filter((r) => r.ownerId === auth.userId);

test("an org switch after a failed session read still resets the replica", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();
  expect(env.engine.store.get("Doc", "a1")).toBeTruthy();

  // A new token for the same user and org: the pull rebuilds the replica,
  // and its session read fails.
  const left = failSessionReads(1);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.engine.pull();
  await env.flush(100);
  expect(left()).toBe(0);

  // The user switches to org B with the same token.
  env.selectOrg("org-b");
  await env.engine.notifySessionChanged();
  await env.flush(200);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.store.get("Doc", "b1")).toBeTruthy();
});

test("a sign-out after a later sign-in still resets the replica", async () => {
  env = createTestEnv({ transport: "poll", visible: byOwner });
  env.server.seed("Note", [
    { id: "n1", ownerId: "u1" },
    { id: "n2", ownerId: "u2" },
  ]);
  env.signIn({ userId: "u1" });
  await env.start();
  expect(env.engine.store.get("Note", "n1")).toBeTruthy();

  // Sign-out: the pull resets the replica and its session read fails.
  const left = failSessionReads(1);
  env.signOut();
  await env.engine.pull();
  await env.flush(100);
  expect(left()).toBe(0);

  // Another user signs in, then signs out. The app reports both changes.
  env.signIn({ userId: "u2" });
  await env.engine.notifySessionChanged();
  await env.flush(200);
  expect(env.engine.store.get("Note", "n2")).toBeTruthy();

  env.signOut();
  await env.engine.notifySessionChanged();
  await env.flush(200);
  expect(env.engine.resolvedSession().userId).toBeNull();
  expect(env.engine.store.get("Note", "n2")).toBeNull();
});

/** A replica on disk that belongs to `identity`. */
class CachedReplica implements ReplicaPersistence {
  entities = new Map<string, Map<string, Row>>();
  constructor(
    public identity: string | null,
    rows: Record<string, Row[]>,
  ) {
    for (const [entity, list] of Object.entries(rows)) {
      this.entities.set(entity, new Map(list.map((r) => [String(r.id), r])));
    }
  }
  async open(): Promise<void> {}
  async loadSnapshot() {
    const entities: Record<string, Row[]> = {};
    for (const [e, rows] of this.entities) entities[e] = [...rows.values()];
    return { entities, cursor: { last_seq: 1 }, hadCache: true };
  }
  async loadIdentity() {
    return this.identity;
  }
  async saveIdentity(userId: string | null) {
    this.identity = userId;
    return true;
  }
  async saveCursor() {
    return true;
  }
  async saveRow(entity: string, id: string, data: Row) {
    if (!this.entities.has(entity)) this.entities.set(entity, new Map());
    this.entities.get(entity)!.set(id, data);
    return true;
  }
  async deleteRow(entity: string, id: string) {
    this.entities.get(entity)?.delete(id);
    return true;
  }
  async clear() {
    this.entities.clear();
    return true;
  }
}

test("a sign-in during startup does not keep the previous user's cached rows", async () => {
  const cached = new CachedReplica("ua", { Note: [{ id: "n-a", ownerId: "ua" }] });
  env = createTestEnv({ transport: "poll", visible: byOwner, persistence: cached });
  env.signIn({ userId: "ua" });
  const serve = globalThis.fetch;
  let switched = false;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me") && !switched) {
      // Answer as user A, then sign in as B before the answer arrives.
      const answer = await serve(input, init);
      switched = true;
      env!.signIn({ userId: "ub" });
      return answer;
    }
    return serve(input, init);
  }) as typeof fetch;

  await env.start();
  await env.flush(200);
  expect(env.engine.resolvedSession().userId).toBe("ub");
  expect(env.engine.store.get("Note", "n-a")).toBeNull();
});

test("a retry after a failed org-switch read still resets the replica", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  // A new token: the pull rebuilds the replica and its session read fails.
  // The org switch read that follows fails too.
  const left = failSessionReads(2);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.engine.pull();
  await env.flush(100);
  env.selectOrg("org-b");
  await env.engine.notifySessionChanged();
  expect(left()).toBe(0);

  // A sync retries the read, which now answers with org B.
  await env.engine.syncNow();
  await env.flush(200);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.store.get("Doc", "b1")).toBeTruthy();
});

test("a retry in flight during a failed org switch still resets the replica", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  const left = failSessionReads(1);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.engine.pull();
  await env.flush(100);
  expect(left()).toBe(0);

  // A retry starts, and its answer is held until the org switch is done.
  const serve = globalThis.fetch;
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  let holdNext = true;
  let failNext = false;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me")) {
      if (holdNext) {
        holdNext = false;
        await held;
        return serve(input, init);
      }
      if (failNext) {
        failNext = false;
        return new Response("", { status: 503 });
      }
    }
    return serve(input, init);
  }) as typeof fetch;
  const retry = env.engine.syncNow();
  await env.flush(50);

  // The user switches to org B, and that read fails.
  env.selectOrg("org-b");
  failNext = true;
  await env.engine.notifySessionChanged();

  release();
  await retry;
  await env.flush(200);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.store.get("Doc", "b1")).toBeTruthy();
});

test("a session answer overtaken by an org switch is dropped", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [{ id: "a1", orgId: "org-a" }]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  // A new token: the pull resets the replica and reads the session. That
  // answer (org A) is held until after the switch below.
  const serve = globalThis.fetch;
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  let holdNext = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me") && holdNext) {
      holdNext = false;
      const answer = await serve(input, init);
      await held;
      return answer;
    }
    return serve(input, init);
  }) as typeof fetch;
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.engine.pull();
  await env.flush(50);

  // The user switches to org B and writes a row that cannot be pushed yet.
  env.selectOrg("org-b");
  await env.engine.notifySessionChanged();
  await env.flush(100);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  env.server.primeNextPushOutcome({ kind: "network" });
  await env.engine.insert("Doc", { orgId: "org-b", title: "queued" });
  await env.flush(50);
  expect(env.engine.pendingCount()).toBe(1);

  // The held org A answer arrives last.
  release();
  await env.flush(300);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.pendingCount()).toBe(1);
});

test("a startup session answer that arrives after an org switch is dropped", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });

  // The startup read answers org A, and the answer is held until after the
  // switch below.
  const serve = globalThis.fetch;
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  let holdNext = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me") && holdNext) {
      holdNext = false;
      const answer = await serve(input, init);
      await held;
      return answer;
    }
    return serve(input, init);
  }) as typeof fetch;
  const started = env.start();
  await env.flush(50);

  // The user switches to org B and writes a row that cannot be pushed yet.
  env.selectOrg("org-b");
  await env.engine.notifySessionChanged();
  await env.flush(100);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  env.server.primeNextPushOutcome({ kind: "network" });
  const queued = await env.engine.insert("Doc", { orgId: "org-b", title: "queued" });
  await env.flush(50);
  expect(env.engine.pendingCount()).toBe(1);

  // Startup goes on and pushes the queued write. A replica reset for org A
  // would have deleted it instead.
  release();
  await started;
  await env.flush(300);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", String(queued))).toBeTruthy();
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
});

test("an org switch whose read fails after an older read landed is read again", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  // Read 1 answers org A and is held. Read 2 is sent after the switch,
  // waits, and fails.
  const serve = globalThis.fetch;
  let releaseFirst!: () => void;
  let releaseSecond!: () => void;
  const first = new Promise<void>((r) => (releaseFirst = r));
  const second = new Promise<void>((r) => (releaseSecond = r));
  let reads = 0;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me")) {
      reads += 1;
      if (reads === 1) {
        const answer = await serve(input, init);
        await first;
        return answer;
      }
      if (reads === 2) {
        await second;
        return new Response("", { status: 503 });
      }
    }
    return serve(input, init);
  }) as typeof fetch;
  env.signIn({ userId: "u1", tenantId: "org-a" });
  void env.engine.pull();
  await env.flush(50);
  expect(reads).toBe(1);

  env.selectOrg("org-b");
  const switched = env.engine.notifySessionChanged();
  await env.flush(20);
  expect(reads).toBe(2);

  // The older answer lands first, then the newer read fails.
  releaseFirst();
  await env.flush(100);
  releaseSecond();
  await switched;
  await env.flush(50);

  await env.engine.syncNow();
  await env.flush(200);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.store.get("Doc", "b1")).toBeTruthy();
});

test("a sign-in whose session read fails is read again with no queued writes", async () => {
  env = createTestEnv({ transport: "poll", visible: byOwner });
  env.server.seed("Note", [{ id: "n2", ownerId: "u2" }]);
  env.signIn({ userId: "u1" });
  await env.start();

  const left = failSessionReads(1);
  env.signIn({ userId: "u2" });
  await env.engine.pull();
  await env.flush(100);
  expect(left()).toBe(0);
  // The first retry runs about 1 s after the failed read.
  await env.flush(1600);
  expect(env.engine.resolvedSession().userId).toBe("u2");
});

test("an automatic retry after an org switch nobody reported resets the replica", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  // A new token: the pull rebuilds the replica with org A's rows, and its
  // session read fails.
  const left = failSessionReads(1);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.engine.pull();
  await env.flush(100);
  expect(left()).toBe(0);
  expect(env.engine.store.get("Doc", "a1")).toBeTruthy();

  // The server moves the session to org B. Nothing reports it.
  env.selectOrg("org-b");
  // The automatic retry (after 1 s) reads org B.
  await env.flush(1500);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.store.get("Doc", "b1")).toBeTruthy();
});

test("a token-flip pull's own read that answers after a reported org switch resets the replica", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  // Hold the pull's read, then the switch's read.
  const serve = globalThis.fetch;
  const gates: Array<() => void> = [];
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me")) {
      await new Promise<void>((r) => gates.push(r));
    }
    return serve(input, init);
  }) as typeof fetch;
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.engine.pull();
  await env.flush(50);
  expect(env.engine.store.get("Doc", "a1")).toBeTruthy();

  env.selectOrg("org-b");
  const switched = env.engine.notifySessionChanged();
  await env.flush(20);
  expect(gates).toHaveLength(2);
  // The pull's read answers first, with org B.
  gates[0]();
  await env.flush(200);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.store.get("Doc", "b1")).toBeTruthy();
  gates[1]();
  await switched;
});

test("a late session broadcast from another tab does not drop the leader's own newer read", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();
  const orgA = env.engine.resolvedSession();
  expect(orgA.tenantId).toBe("org-a");

  // The user switches to org B; the read is held.
  const serve = globalThis.fetch;
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me")) await held;
    return serve(input, init);
  }) as typeof fetch;
  env.selectOrg("org-b");
  const switched = env.engine.notifySessionChanged();
  await env.flush(20);

  // A former leader's org A broadcast arrives late.
  const hooks = (env.engine as unknown as {
    multiTabHooks(): { onSessionReceived(resolved: typeof orgA): void };
  }).multiTabHooks();
  hooks.onSessionReceived(orgA);
  await env.flush(20);

  release();
  await switched;
  await env.flush(200);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.store.get("Doc", "b1")).toBeTruthy();
});

test("an answer whose token changed while it waited behind another answer is not applied", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  // An org switch holds the session chain while its pull waits.
  const serve = globalThis.fetch;
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  let holdPull = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).includes("/api/sync/pull") && holdPull) {
      holdPull = false;
      await held;
    }
    return serve(input, init);
  }) as typeof fetch;
  env.selectOrg("org-b");
  const switching = env.engine.notifySessionChanged();
  await env.flush(50);
  // A read for the same token is answered and waits behind it.
  const waiting = env.engine.refreshResolvedSession();
  await env.flush(50);
  // Another user signs in before that answer is applied.
  env.signIn({ userId: "u2", tenantId: null });
  release();
  await switching;
  await waiting;
  await env.flush(200);
  expect(env.engine.resolvedSession().userId).toBe("u2");
});

test("a token-flip pull's read that answers after a later rebuild resets the replica", async () => {
  env = createTestEnv({ transport: "poll", visible: byOwner });
  env.server.seed("Note", [
    { id: "n1", ownerId: "u1" },
    { id: "n2", ownerId: "u2" },
  ]);
  env.signIn({ userId: "u1" });
  await env.start();

  // Sign-out: the pull rebuilds the replica, and its read is held.
  const serve = globalThis.fetch;
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  let reads = 0;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/api/auth/me")) {
      reads += 1;
      if (reads === 1) {
        const answer = await serve(input, init);
        await held;
        return answer;
      }
      if (reads === 2) return new Response("", { status: 503 });
    }
    return serve(input, init);
  }) as typeof fetch;
  env.signOut();
  await env.engine.pull();
  await env.flush(50);

  // Another user signs in: the pull rebuilds the replica with their rows,
  // and its read fails.
  env.signIn({ userId: "u2" });
  await env.engine.pull();
  await env.flush(50);
  expect(reads).toBe(2);
  expect(env.engine.store.get("Note", "n2")).toBeTruthy();

  // They sign out before the first read answers. That answer (signed out)
  // matches the token again, but the replica holds the second user's rows.
  env.signOut();
  release();
  await env.flush(300);
  expect(env.engine.resolvedSession().userId).toBeNull();
  expect(env.engine.store.get("Note", "n2")).toBeNull();
});

test("a write queued after a token-flip rebuild is not sent to a tenant nobody vouched for, and is sent after a switch back", async () => {
  env = createTestEnv({ transport: "poll", visible: byOrg });
  env.server.seed("Doc", [
    { id: "a1", orgId: "org-a" },
    { id: "b1", orgId: "org-b" },
  ]);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.start();

  // A new token, still for org A: the pull rebuilds the replica with org
  // A's rows, and its session read fails.
  const left = failSessionReads(1);
  env.signIn({ userId: "u1", tenantId: "org-a" });
  await env.engine.pull();
  await env.flush(100);
  expect(left()).toBe(0);
  expect(env.engine.store.get("Doc", "a1")).toBeTruthy();

  // A write made against org A's rows. It waits for the session.
  const queued = await env.engine.insert("Doc", { orgId: "org-a", title: "for org a" });
  await env.flush(50);

  // The server moves the session to org B. Nothing reports it. The
  // retried read answers org B. The write was made in org A's session, so
  // it is held, not sent under org B, and kept.
  env.selectOrg("org-b");
  await env.engine.syncNow();
  await env.flush(1500);
  expect(env.engine.resolvedSession().tenantId).toBe("org-b");
  expect(env.server.receivedPushKeys).not.toContain(`Doc/${queued}`);
  expect(env.engine.store.get("Doc", "a1")).toBeNull();
  expect(env.engine.pendingCount()).toBe(1);

  // Back in org A, it is sent.
  env.selectOrg("org-a");
  await env.engine.notifySessionChanged();
  await env.engine.syncNow();
  await env.flush(300);
  expect(env.engine.resolvedSession().tenantId).toBe("org-a");
  expect(env.server.receivedPushKeys).toContain(`Doc/${queued}`);
  expect(env.server.refusedPushKeys).not.toContain(`Doc/${queued}`);
});
