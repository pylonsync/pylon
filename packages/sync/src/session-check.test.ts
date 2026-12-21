// The session stamp on queued writes and uploads, and the server's
// `409 SESSION_CHANGED` answer to a request made in another session.
//
// Each write and upload records the user and tenant of the session it was
// made in. A push or `/api/files/init` names that session in `expect`, and
// the server (the test harness does what crates/router does) refuses it
// when its session for the request is another one. The engine then reads
// the session and holds what was made in another tenant until a switch
// back.

import "fake-indexeddb/auto";
import { afterEach, describe, expect, test } from "bun:test";

import { MutationRejectedError, SyncEngine, type PendingMutation } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";
import { MemoryUploadStore, UploadManager, sessionVerdict, type UploadStore } from "./upload-queue";

const photo = () => new File([new Uint8Array(64)], "roof.jpg", { type: "image/jpeg" });
const target = { entity: "Photo", id: "p1", field: "fileId", urlField: "url" };

async function until(cond: () => boolean, ms = 3000): Promise<void> {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((r) => setTimeout(r, 10));
  }
}

type Uploads = { uploads: { attachStore(store: UploadStore): Promise<void> } };
const useStore = (engine: SyncEngine, store: UploadStore) =>
  (engine as unknown as Uploads).uploads.attachStore(store);

describe("session stamp", () => {
  let env: TestEnv | null = null;
  afterEach(async () => {
    if (env) await env.dispose();
    env = null;
  });

  test("a write records the user and tenant of the session it was made in", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await env.start();
    env.server.primeNextPushOutcome({ kind: "network" });
    await env.engine.insert("Note", { title: "x" });
    const [m] = env.engine.mutations.pending();
    expect(m).toMatchObject({ owner: "u1", tenant: "org-a" });
  });

  test("a write made before the first session answer takes that session's tenant", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1", tenantId: "org-a" });
    // Pushes wait, so the write is still queued when it is checked.
    let release: () => void = () => {};
    env.server.pushGate = new Promise<void>((r) => (release = r));
    // No session read yet: owner and tenant are not known.
    void env.engine.insert("Note", { title: "early" }).catch(() => {});
    const [early] = env.engine.mutations.pending();
    expect(early).toMatchObject({ ownerPending: true });
    expect(early?.tenant).toBeUndefined();
    const started = env.start();
    await until(() => env!.engine.mutations.get(early!.id)?.owner === "u1");
    expect(env.engine.mutations.get(early!.id)).toMatchObject({ owner: "u1", tenant: "org-a" });
    release();
    env.server.pushGate = null;
    await started;
  });

  test("retrying a failed write made in another org is refused with TENANT_MISMATCH", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await env.start();
    env.server.primeNextPushOutcome({ kind: "status", status: 422 });
    const opId = await env.engine
      .insert("Note", { title: "bad" })
      .then(() => null)
      .catch((e: MutationRejectedError) => e.opId);
    expect(opId).toBeTruthy();
    env.selectOrg("org-b");
    await env.engine.notifySessionChanged();
    // Not shown in org B's outbox, and not sent from there.
    expect(env.engine.outbox().failed).toEqual([]);
    await expect(env.engine.retryWrite(opId!)).rejects.toMatchObject({ code: "TENANT_MISMATCH" });
    env.selectOrg("org-a");
    await env.engine.notifySessionChanged();
    expect(env.engine.outbox().failed.map((f) => f.id)).toEqual([opId!]);
  });

  test("a follower takes the tenant the leader gives its write with the owner", async () => {
    const follower = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const f = follower as unknown as {
      isMultiTabLeader: boolean;
      broadcastToTabs: (p: unknown) => void;
      multiTabHooks: () => { onMutationsOwned: (owners: [string, string | null, string | null][]) => void };
    };
    f.isMultiTabLeader = false;
    f.broadcastToTabs = () => {};
    follower.insert("Note", { title: "draft" }).catch(() => {});
    await new Promise((r) => setTimeout(r, 0));
    const [mine] = follower.mutations.pending() as PendingMutation[];
    expect(mine!.ownerPending).toBe(true);
    f.multiTabHooks().onMutationsOwned([[mine!.id, "u1", "org-b"]]);
    expect(follower.mutations.get(mine!.id)).toMatchObject({ owner: "u1", tenant: "org-b" });
    follower.stop();
  });
  test("a stored identity with no tenant checks the user only", () => {
    expect(sessionVerdict("u1", null, { userId: "u1" })).toBe("send");
    expect(sessionVerdict("u1", "org-a", { userId: "u1" })).toBe("send");
    expect(sessionVerdict("u1", "org-a", { userId: "u1", tenantId: "org-b" })).toBe("hold");
    expect(sessionVerdict("u1", null, { userId: "u2" })).toBe("discard");
  });

  test("a leader whose session came from another tab does not stamp a forwarded write with it", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uA", tenantId: "org-a" });
    await env.start();
    // A promoted follower: the session it holds was broadcast, not read
    // with its token.
    const engine = env.engine as unknown as {
      sessionToken: string | null | undefined;
      refreshSessionIfStale: () => Promise<void>;
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    };
    engine.sessionToken = undefined;
    let reads = 0;
    engine.refreshSessionIfStale = async () => {
      reads += 1;
    };
    engine.multiTabHooks().onMutationsForwarded([
      {
        id: "op-f",
        change: { entity: "Note", row_id: "n-f", kind: "insert", data: { id: "n-f" }, op_id: "op-f" },
        status: "pending",
        ownerPending: true,
        createdAt: Date.now(),
        queuedAt: Date.now(),
      } as PendingMutation,
    ]);
    expect(env.engine.mutations.get("op-f")).toMatchObject({ ownerPending: true });
    expect(reads).toBe(1);
  });
});

describe("uploads and the session check", () => {
  let env: TestEnv | null = null;
  afterEach(async () => {
    if (env) await env.dispose();
    env = null;
  });

  test("an upload queued in org A is refused after a switch nobody reported, held in org B, and sent back in org A", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await useStore(env.engine, new MemoryUploadStore());
    await env.start();
    const e = env;
    // Another tab switches the session to org B. This engine has not read
    // it, so it still shows org A and queues the upload there.
    e.selectOrg("org-b");
    const handle = await e.engine.queueUpload(photo(), { attach: target });
    // `/api/files/init` names org A in `expect`; the server refuses it and
    // the engine reads the session.
    await until(() => e.server.refusedUploads > 0);
    await until(() => e.engine.resolvedSession().tenantId === "org-b");
    await e.flush(100);
    // Nothing stored under org B, and the upload is neither failed nor
    // discarded: it waits for org A.
    expect([...e.server.files.stored.values()].filter((f) => f.tenant === "org-b")).toEqual([]);
    expect(e.engine.outbox().failed).toEqual([]);

    e.selectOrg("org-a");
    await e.engine.notifySessionChanged();
    await e.engine.syncNow();
    const file = await handle.done;
    expect(file.id).toBeTruthy();
    await until(() => e.server.receivedPushKeys.filter((k) => k === "Photo/p1").length >= 2);
    const [row] = await e.server.listEntityRows("Photo", e.token);
    expect(row).toMatchObject({ fileId: file.id });
  });

  test("an upload the server keeps refusing with SESSION_CHANGED is tried again with backoff", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await useStore(env.engine, new MemoryUploadStore());
    await env.start();
    // The session read agrees with the engine, and the server refuses.
    env.server.files.rejectInit(409, "SESSION_CHANGED", "The session changed.");
    await env.engine.queueUpload(photo(), { attach: target });
    await new Promise((r) => setTimeout(r, 600));
    // The first refusal reads the session and tries again once; the next
    // one waits a second.
    expect(env.server.files.initCount).toBeGreaterThanOrEqual(2);
    expect(env.server.files.initCount).toBeLessThanOrEqual(3);
  });

  /** A queued upload made in a tab that did not know the session yet. */
  const pendingPhoto = () => ({
    localId: "up1",
    blob: photo(),
    filename: "roof.jpg",
    contentType: "image/jpeg",
    size: 64,
    visibility: "private" as const,
    owner: null,
    ownerPending: true,
    attach: target,
    createdAt: Date.now(),
    status: "pending" as const,
  });
  type Uploading = { uploads: { reload(): Promise<void>; process(): Promise<void> } };

  test("the leader stamps a follower's pending upload with its session and sends it", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const store = new MemoryUploadStore();
    await useStore(env.engine, store);
    await env.start();
    // A follower saved it before it knew the session, then told the
    // leader to reload the queue.
    await store.put(pendingPhoto());
    const uploads = (env.engine as unknown as Uploading).uploads;
    await uploads.reload();
    await uploads.process();
    const e = env;
    await until(() => e.server.files.stored.size === 1);
    expect([...e.server.files.stored.values()][0]).toMatchObject({ owner: "u1", tenant: "org-a" });
    await until(() => e.server.receivedPushes.some((p) => p.rowId === "p1" && p.data?.fileId !== undefined));
    expect(await store.list()).toEqual([]);
  });

  test("a pending upload from an earlier run is stamped by the first session and sent", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const store = new MemoryUploadStore();
    await store.put(pendingPhoto());
    await useStore(env.engine, store);
    await env.start();
    const e = env;
    await until(() => e.server.files.stored.size === 1);
    expect([...e.server.files.stored.values()][0]).toMatchObject({ owner: "u1", tenant: "org-a" });
    const end = Date.now() + 3000;
    while ((await store.list()).length > 0 && Date.now() < end) await new Promise((r) => setTimeout(r, 10));
    expect(await store.list()).toEqual([]);
  });

  test("a pending upload waits while the session read with the current token is not known", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const store = new MemoryUploadStore();
    await useStore(env.engine, store);
    await env.start();
    // Another tab signed in as u2; this leader has not read the session.
    env.signIn({ userId: "u2", tenantId: "org-b" });
    await store.put(pendingPhoto());
    const uploads = (env.engine as unknown as Uploading).uploads;
    await uploads.reload();
    await uploads.process();
    // Not given to u1, the session read with the previous token.
    expect(env.server.files.initCount).toBe(0);
    expect((await store.list())[0]).toMatchObject({ ownerPending: true });
    await env.engine.notifySessionChanged();
    const e = env;
    await until(() => e.server.files.stored.size === 1);
    expect([...e.server.files.stored.values()][0]).toMatchObject({ owner: "u2", tenant: "org-b" });
  });
  test("a pending upload whose stamp save fails is stamped again later and sent", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    let failures = 1;
    class FlakyStore extends MemoryUploadStore {
      override async claimOwner(localId: string, stamp: { userId: string | null; tenantId?: string | null }) {
        if (failures > 0) {
          failures -= 1;
          throw new Error("store busy");
        }
        return super.claimOwner(localId, stamp);
      }
    }
    const store = new FlakyStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put(pendingPhoto());
    const uploads = (env.engine as unknown as Uploading).uploads;
    await uploads.reload();
    await uploads.process();
    expect(env.server.files.stored.size).toBe(0);
    const e = env;
    await until(() => e.server.files.stored.size === 1, 4000);
    expect([...e.server.files.stored.values()][0]).toMatchObject({ owner: "u1", tenant: "org-a" });
  });

  test("an upload another tab stamped during its save is attached with that stamp", async () => {
    const store = new MemoryUploadStore();
    const updates: ({ userId: string | null; tenantId?: string | null } | undefined)[] = [];
    const manager = new UploadManager({
      transport: () => ({ baseUrl: "http://test.invalid", getToken: () => undefined }),
      currentSession: () => undefined,
      stamp: () => undefined,
      sessionChanged: () => {},
      isLeader: () => false,
      isRunning: () => true,
      update: async (_entity, _id, _patch, stamp) => {
        updates.push(stamp);
      },
      changed: () => {},
      broadcast: () => {},
      later: () => {},
    });
    await manager.attachStore(store);
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    const put = store.put.bind(store);
    store.put = async (record) => {
      // IndexedDB copies the record when `put` is called.
      const copy = { ...record };
      await gate;
      await put(copy);
      // The leader stamped it first, in org B.
      await store.claimOwner(record.localId, { userId: "u1", tenantId: "org-b" });
    };
    const queued = manager.enqueue(photo(), { attach: target });
    await new Promise((r) => setTimeout(r, 0));
    manager.sessionLearned({ userId: "u1", tenantId: "org-a" });
    release();
    const { localId } = await queued;
    expect(updates).toEqual([{ userId: "u1", tenantId: "org-b" }]);
    expect(manager.get(localId)).toMatchObject({ owner: "u1", tenant: "org-b" });
  });
  test("a write made during a token change that signs the user out comes off the screen", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uA", tenantId: null });
    await env.start();
    let answer: () => void = () => {};
    const held = new Promise<void>((r) => (answer = r));
    let reads = 0;
    const serve = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).endsWith("/api/auth/me")) {
        reads += 1;
        await held;
      }
      return serve(input, init);
    }) as typeof fetch;
    try {
      env.signOut();
      void env.engine.pull();
      const e = env;
      await until(() => reads > 0);
      e.engine.insert("Note", { title: "draft" }).catch(() => {});
      expect(e.engine.store.list("Note").map((r) => r.title)).toContain("draft");
      answer();
      await until(() => e.engine.resolvedSession().userId === null && e.engine.sessionResolved());
      await e.flush(100);
      expect(e.engine.store.list("Note").map((r) => r.title)).not.toContain("draft");
      expect(e.server.receivedPushes.filter((p) => p.data?.title === "draft")).toEqual([]);
    } finally {
      globalThis.fetch = serve;
    }
  });

  test("a follower retries a failed upload with the session it knows", async () => {
    const store = new MemoryUploadStore();
    const manager = new UploadManager({
      transport: () => ({ baseUrl: "http://test.invalid", getToken: () => undefined }),
      // A follower has no session read with its own token.
      currentSession: () => undefined,
      stamp: () => ({ userId: "u1", tenantId: "org-a" }),
      sessionChanged: () => {},
      isLeader: () => false,
      isRunning: () => true,
      update: async () => {},
      changed: () => {},
      broadcast: () => {},
      later: () => {},
    });
    await store.put({ ...pendingPhoto(), owner: "u1", ownerPending: undefined, tenant: "org-a", status: "failed", error: "x" });
    await manager.attachStore(store);
    await manager.retry("up1");
    expect(manager.get("up1")?.status).toBe("pending");
  });
});

describe("the stamp of a write made during a token change", () => {
  let env: TestEnv | null = null;
  afterEach(async () => {
    if (env) await env.dispose();
    env = null;
  });

  test("a write made during a token change is stamped with the session before it and never sent as the new user", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uA", tenantId: "org-a" });
    await env.start();
    let answer: () => void = () => {};
    const held = new Promise<void>((r) => (answer = r));
    let reads = 0;
    const serve = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).endsWith("/api/auth/me")) {
        reads += 1;
        await held;
      }
      return serve(input, init);
    }) as typeof fetch;
    try {
      // Another tab signed in as B. The pull rebuilds the replica for B's
      // token and reads the session.
      env.signIn({ userId: "uB", tenantId: "org-b" });
      void env.engine.pull();
      const e = env;
      await until(() => reads > 0);
      const done = e.engine.insert("Note", { title: "window" }).then(
        () => "ok",
        (err: MutationRejectedError) => err.code,
      );
      const m = e.engine.mutations.pending().find((p) => p.change.data?.title === "window");
      expect(m).toMatchObject({ owner: "uA", tenant: "org-a" });
      answer();
      await until(() => e.engine.resolvedSession().userId === "uB");
      await e.flush(100);
      expect(e.server.receivedPushes.filter((p) => p.data?.title === "window")).toEqual([]);
      expect(e.engine.pendingCount()).toBe(0);
      expect(["ok", "DISCARDED"]).toContain(await done);
    } finally {
      globalThis.fetch = serve;
    }
  });

  test("a write made before the token change keeps its stamp and is not sent as the new user", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "uA", tenantId: "org-a" });
    await env.start();
    env.server.primeNextPushOutcome({ kind: "network" });
    await env.engine.insert("Note", { title: "A's note" });
    env.signIn({ userId: "uB", tenantId: "org-b" });
    await env.engine.notifySessionChanged();
    await env.flush(50);
    expect(env.server.receivedPushes.filter((p) => p.data?.title === "A's note" && p.userId === "uB")).toEqual([]);
    expect(env.engine.pendingCount()).toBe(0);
  });
});
