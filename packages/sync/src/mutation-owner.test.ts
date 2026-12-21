// Every queued write carries the user it was made as, and push only sends
// it as that user. Found in the second review of the identity-reset fix:
// a follower tab could forward user A's write for the leader to push as
// user B, a token change whose /api/auth/me failed held every write
// forever, and a reload while signed out pushed the held writes as the
// anonymous caller.

import "fake-indexeddb/auto";
import { afterEach, describe, expect, test } from "bun:test";

import { IndexedDBPersistence, SyncEngine, type ChangeEvent } from "./index";
import type { PendingMutation } from "./mutation-queue";
import { createTestEnv, type TestEnv } from "./test-harness";
import { seedReplica } from "./test-harness/memory-replica";

const session = (userId: string | null) => ({
  userId,
  tenantId: null,
  isAdmin: false,
  roles: [],
  avatarUrl: null,
});

describe("mutation owner", () => {
  let env: TestEnv | null = null;
  const realFetch = globalThis.fetch;
  afterEach(async () => {
    if (env) await env.dispose();
    env = null;
    globalThis.fetch = realFetch;
  });

  test("a write is tagged with the user who made it", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    await env.start();
    env.server.primeNextPushOutcome({ kind: "network" });
    await env.engine.insert("Note", { title: "x" });
    expect(env.engine.mutations.pending()[0]!.owner).toBe("u1");
  });

  test("the leader discards a forwarded write of another user; the follower drops it", async () => {
    // Leader, signed in as B.
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uB" });
    await env.start();
    const leaderSent: unknown[] = [];
    (env.engine as unknown as { broadcastToTabs: (p: unknown) => void }).broadcastToTabs = (p) =>
      leaderSent.push(p);
    const forwarded: PendingMutation = {
      id: "op-a",
      change: { entity: "Note", row_id: "n-a", kind: "insert", data: { id: "n-a" }, op_id: "op-a" },
      status: "pending",
      owner: "uA",
    };
    (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    })
      .multiTabHooks()
      .onMutationsForwarded([forwarded]);
    await env.flush(20);
    expect(env.server.receivedPushKeys).not.toContain("Note/n-a");
    expect(env.engine.pendingCount()).toBe(0);
    expect(leaderSent).toContainEqual({
      type: "mutations-failed",
      ops: [{ opId: "op-a", error: "discarded: another user is signed in", code: "DISCARDED" }],
    });

    // Follower that made the write: it drops the op without restoring rows.
    const follower = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const f = follower as unknown as {
      isMultiTabLeader: boolean;
      broadcastToTabs: (p: unknown) => void;
      multiTabHooks: () => {
        onMutationsFailed: (ops: { opId: string; error: string; code?: string }[]) => void;
      };
    };
    f.isMultiTabLeader = false;
    f.broadcastToTabs = () => {};
    follower.store.applyChange({ seq: 1, entity: "Note", row_id: "n0", kind: "insert", data: { id: "n0", title: "A's row" }, timestamp: "" });
    const p = follower.update("Note", "n0", { title: "A edit" });
    await new Promise((r) => setTimeout(r, 0));
    // The leader's reset for B already wiped this tab's rows.
    follower.store.clearAll();
    const opId = follower.mutations.pending()[0]!.id;
    f.multiTabHooks().onMutationsFailed([{ opId, error: "discarded", code: "DISCARDED" }]);
    await expect(p).rejects.toMatchObject({ code: "DISCARDED" });
    expect(follower.pendingCount()).toBe(0);
    expect(follower.store.get("Note", "n0")).toBeNull();
  });

  test("a token change whose session refresh fails retries until the writes push", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    await env.start();
    const inner = globalThis.fetch;
    let failMe = true;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (failMe && String(input).includes("/api/auth/me")) throw new TypeError("network down");
      return inner(input, init);
    }) as typeof fetch;
    env.signIn({ userId: "u1" }); // token rotation
    await env.engine.pull();
    await env.flush(20);
    const id = await env.engine.insert("Note", { title: "after rotation" });
    expect(env.engine.pendingCount()).toBe(1);
    failMe = false;
    for (let i = 0; i < 60 && env.engine.pendingCount() > 0; i++) {
      await new Promise((r) => setTimeout(r, 50));
    }
    expect(env.engine.pendingCount()).toBe(0);
    expect(env.server.receivedPushKeys).toContain(`Note/${id}`);
  }, 10_000);

  test("after a reload while signed out, the previous user's queued writes are not pushed", async () => {
    let pushCalls = 0;
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/api/sync/push")) {
        pushCalls += 1;
        throw new Error("must not push");
      }
      const body = url.includes("/api/sync/pull")
        ? { changes: [], cursor: { last_seq: 0 }, has_more: false }
        : url.includes("/api/auth/me")
          ? { user_id: null }
          : {};
      return new Response(JSON.stringify(body), { status: 200 });
    }) as typeof fetch;
    const name = `owner-${Math.random().toString(36).slice(2)}`;
    // What the previous run left on disk: the replica tagged anonymous
    // (u1's session expired) and u1's queued write.
    const disk = new IndexedDBPersistence(name);
    await disk.open();
    await seedReplica(disk, { userId: null, cursor: { last_seq: 1 } });
    const { IndexedDBMutationPersistence } = await import("./persistence");
    const seed = new IndexedDBMutationPersistence(disk);
    await seed.claim();
    await seed.saveAll([
      {
        id: "op-1",
        change: { entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1" }, op_id: "op-1" },
        status: "pending",
        owner: "u1",
      },
    ]);
    disk.connection?.close();

    const reopened = new IndexedDBPersistence(name);
    const engine = new SyncEngine({
      baseUrl: "http://test.invalid",
      persistence: reopened,
      multiTab: false,
      transport: "poll",
      pollInterval: 1e9,
    });
    await engine.start();
    await engine.push();
    expect(pushCalls).toBe(0);
    expect(engine.pendingCount()).toBe(1);
    expect(engine.mutations.pending()[0]!.owner).toBe("u1");
    engine.stop();
    reopened.connection?.close();
  });

  test("a follower's reset leaves the shared storage to the leader and applies the leader's rows", async () => {
    const persistence = new IndexedDBPersistence(`fence-${Math.random().toString(36).slice(2)}`);
    await persistence.open();
    const engine = new SyncEngine({ baseUrl: "http://test.invalid", persistence, multiTab: false });
    const internals = engine as unknown as {
      persistence: IndexedDBPersistence;
      isMultiTabLeader: boolean;
      broadcastToTabs: (p: unknown) => void;
      multiTabHooks: () => {
        onResetReceived: (wipe: boolean) => void;
        onAppliedReceived: (c: ChangeEvent[], t?: { last_seq: number }) => void;
      };
    };
    internals.persistence = persistence;
    internals.isMultiTabLeader = false;
    internals.broadcastToTabs = () => {};
    const hooks = internals.multiTabHooks();
    let clears = 0;
    const saveTag = persistence.saveTag.bind(persistence);
    persistence.saveTag = async (tag, expected, clearRows) => {
      if (clearRows) clears += 1;
      return saveTag(tag, expected, clearRows);
    };
    hooks.onResetReceived(false);
    hooks.onAppliedReceived(
      [{ seq: 3, entity: "Deal", row_id: "d1", kind: "insert", data: { id: "d1" }, timestamp: "" }],
      { last_seq: 3 },
    );
    await new Promise((r) => setTimeout(r, 50));
    // The leader clears and re-tags the shared replica; a follower that
    // cleared it too could remove the tag the leader saved.
    expect(clears).toBe(0);
    expect(engine.store.list("Deal")).toHaveLength(1);
    expect(engine.getCursor().last_seq).toBe(3);
    engine.stop();
    persistence.connection?.close();
  });

  test("a leader whose session is known pushes a follower's write made before that tab knew the user", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uB" });
    await env.start();
    (env.engine as unknown as { broadcastToTabs: (p: unknown) => void }).broadcastToTabs = () => {};
    const forwarded: PendingMutation = {
      id: "op-p",
      change: { entity: "Note", row_id: "n-p", kind: "insert", data: { id: "n-p" }, op_id: "op-p" },
      status: "pending",
      ownerPending: true,
    };
    (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    })
      .multiTabHooks()
      .onMutationsForwarded([forwarded]);
    await env.flush(20);
    expect(env.server.receivedPushKeys).toContain("Note/n-p");
    expect(env.engine.pendingCount()).toBe(0);
  });

  test("a leader whose token changed does not give a follower's write to the previous user", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uA" });
    await env.start();
    const sent: { type?: string; owners?: unknown }[] = [];
    (env.engine as unknown as { broadcastToTabs: (p: unknown) => void }).broadcastToTabs = (p) =>
      sent.push(p as { type?: string });
    // uB signs in (in another tab); this tab has not read the session yet.
    env.signIn({ userId: "uB" });
    const forwarded: PendingMutation = {
      id: "op-p",
      change: { entity: "Note", row_id: "n-p", kind: "insert", data: { id: "n-p" }, op_id: "op-p" },
      status: "pending",
      ownerPending: true,
    };
    (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    })
      .multiTabHooks()
      .onMutationsForwarded([forwarded]);
    await env.flush(1_500);
    // The refresh named uB: the write is uB's and is pushed.
    expect(env.server.receivedPushKeys).toContain("Note/n-p");
    expect(sent).toContainEqual({ type: "mutations-owned", owners: [["op-p", "uB", null]] });
    expect(sent).not.toContainEqual({ type: "mutations-owned", owners: [["op-p", "uA", null]] });
  });

  test("the leader tells the follower the owner it gave a forwarded write", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uB" });
    await env.start();
    const sent: unknown[] = [];
    (env.engine as unknown as { broadcastToTabs: (p: unknown) => void }).broadcastToTabs = (p) =>
      sent.push(p);
    const forwarded: PendingMutation = {
      id: "op-p",
      change: { entity: "Note", row_id: "n-p", kind: "insert", data: { id: "n-p" }, op_id: "op-p" },
      status: "pending",
      ownerPending: true,
    };
    (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    })
      .multiTabHooks()
      .onMutationsForwarded([forwarded]);
    const owned = sent.findIndex((p) => (p as { type?: string }).type === "mutations-owned");
    // With the tenant of the leader's session (none selected here).
    expect(sent[owned]).toEqual({ type: "mutations-owned", owners: [["op-p", "uB", null]] });

    // The follower that made it takes the owner, so it can retry the write
    // after a failure.
    const follower = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const f = follower as unknown as {
      isMultiTabLeader: boolean;
      broadcastToTabs: (p: unknown) => void;
      multiTabHooks: () => {
        onMutationsOwned: (owners: [string, string | null][]) => void;
        onMutationsFailed: (ops: { opId: string; error: string }[]) => void;
        onSessionReceived: (s: unknown) => void;
      };
      sessionChain: Promise<void>;
    };
    f.isMultiTabLeader = false;
    f.broadcastToTabs = () => {};
    // The leader rejects it below.
    follower.insert("Note", { title: "draft" }).catch(() => {});
    await new Promise((r) => setTimeout(r, 0));
    const [mine] = follower.mutations.pending();
    expect(mine!.ownerPending).toBe(true);
    f.multiTabHooks().onMutationsOwned([[mine!.id, "uB"]]);
    f.multiTabHooks().onSessionReceived(session("uB"));
    await f.sessionChain;
    f.multiTabHooks().onMutationsFailed([{ opId: mine!.id, error: "bad" }]);
    expect(follower.mutations.get(mine!.id)).toMatchObject({ owner: "uB", status: "failed" });
    // The retry is not refused (OWNER_UNKNOWN); it waits for a leader.
    let refused: unknown = null;
    follower.retryWrite(mine!.id).catch((e) => (refused = e));
    await new Promise((r) => setTimeout(r, 20));
    expect(refused).toBeNull();
    follower.stop();
  });

  test("an update from a follower tab keeps its session owner when forwarded", async () => {
    const engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const internals = engine as unknown as {
      isMultiTabLeader: boolean;
      broadcastToTabs: (p: unknown) => void;
      multiTabHooks: () => { onSessionReceived: (s: unknown) => void };
      sessionChain: Promise<void>;
    };
    internals.isMultiTabLeader = false;
    const sent: { type?: string; ops?: PendingMutation[] }[] = [];
    internals.broadcastToTabs = (p) => sent.push(p as { type?: string });
    internals.multiTabHooks().onSessionReceived(session("uA"));
    await internals.sessionChain;
    void engine.insert("Note", { title: "draft" });
    await new Promise((r) => setTimeout(r, 0));
    const fwd = sent.find((m) => m.type === "mutations");
    expect(fwd?.ops?.[0]?.owner).toBe("uA");
  });
});
