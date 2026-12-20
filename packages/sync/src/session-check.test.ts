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

import { MutationQueue, MutationRejectedError, SyncEngine, type PendingMutation } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";
import { MemoryUploadStore, UploadManager, type UploadStore } from "./upload-queue";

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

  test("stampTenant gives a tenant only to writes of a known owner that have none", () => {
    const q = new MutationQueue();
    const change = (id: string) => ({ entity: "Note", row_id: id, kind: "insert" as const, data: { id } });
    const known = q.add(change("a"), undefined, "u1");
    const older = q.add(change("b"));
    const pending = q.add(change("c"), undefined, undefined, true);
    const stamped = q.add(change("d"), undefined, "u1", false, undefined, undefined, undefined, "org-x");
    expect(q.stampTenant("org-a")).toEqual([known]);
    expect(q.get(known)?.tenant).toBe("org-a");
    // An older client's write (no owner) and an owner-pending write are
    // not stamped here; a stamped write keeps its tenant.
    expect(q.get(older)?.tenant).toBeUndefined();
    expect(q.get(pending)?.tenant).toBeUndefined();
    expect(q.get(stamped)?.tenant).toBe("org-x");
    expect(q.stampPendingOwner("u1", "org-a")).toEqual([pending]);
    expect(q.get(pending)).toMatchObject({ owner: "u1", tenant: "org-a" });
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

  /** An upload manager on the test server's transport, with the host's
   *  session and the upload's `local:` write set by the test. */
  function manager(e: TestEnv, store: UploadStore) {
    const host = {
      tenant: undefined as string | null | undefined,
      writeTenant: undefined as string | null | undefined,
      updates: [] as { tenant: string | null | undefined }[],
    };
    const m = new UploadManager({
      transport: () => ({ baseUrl: "http://test.invalid", getToken: () => e.token }),
      currentOwner: () => "u1",
      currentTenant: () => host.tenant,
      ownerForNewUpload: () => "u1",
      tenantForNewUpload: () => host.tenant,
      tenantOfUploadWrite: () => host.writeTenant,
      ownerForPendingUpload: () => undefined,
      isLeader: () => true,
      isRunning: () => true,
      update: async (_entity, _id, _patch, _owner, tenant) => {
        host.updates.push({ tenant });
      },
      changed: () => {},
      broadcast: () => {},
      later: () => {},
    });
    // `process` runs one pass at a time (a call during a pass runs another
    // after it): let the passes end before checking.
    const pass = async () => {
      await new Promise((r) => setTimeout(r, 20));
      await m.process();
      await new Promise((r) => setTimeout(r, 20));
    };
    return { m, host, pass };
  }

  test("an upload queued with the saved user before the first session read takes its write's tenant", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const e = env;
    const store = new MemoryUploadStore();
    const { m, host, pass } = manager(e, store);
    await m.attachStore(store);
    const handle = await m.enqueue(photo(), { attach: target });
    await pass();
    expect(e.server.files.initCount).toBe(0);

    // The first read finds org A and stamps the `local:` write with it;
    // then the session moves to org B.
    m.stampFirstTenant("org-a");
    host.writeTenant = "org-a";
    e.selectOrg("org-b");
    host.tenant = "org-b";
    await pass();
    expect(e.server.files.initCount).toBe(0);
    expect((await store.list())[0]?.tenant).toBe("org-a");

    e.selectOrg("org-a");
    host.tenant = "org-a";
    await pass();
    const file = await handle.done;
    expect(e.server.files.stored.get(file.id)?.tenant).toBe("org-a");
  });

  test("an upload with no tenant takes the tenant of its write, not the first session's", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1", tenantId: "org-b" });
    const e = env;
    const store = new MemoryUploadStore();
    const { m, host, pass } = manager(e, store);
    await m.attachStore(store);
    // This tab's first session was org A; the write (forwarded by a tab
    // opened in org B) has org B.
    const handle = await m.enqueue(photo(), { attach: target });
    m.stampFirstTenant("org-a");
    host.writeTenant = "org-b";
    host.tenant = "org-b";
    await pass();
    await handle.done;
    expect([...e.server.files.stored.values()].map((f) => f.tenant)).toEqual(["org-b"]);
  });

  test("an upload whose first save spans the first session read gives its write that session's tenant", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const e = env;
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => (release = r));
    const store = new MemoryUploadStore();
    const put = store.put.bind(store);
    let first = true;
    store.put = async (record) => {
      if (first) {
        first = false;
        await gate;
      }
      return put(record);
    };
    const { m, host } = manager(e, store);
    await m.attachStore(store);
    const queued = m.enqueue(photo(), { attach: target });
    // During the save: the first read finds org A, then a switch to B.
    m.stampFirstTenant("org-a");
    host.tenant = "org-b";
    release();
    await queued;
    expect(host.updates[0]?.tenant).toBe("org-a");
    expect((await store.list())[0]?.tenant).toBe("org-a");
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

  test("the leader saves the tenant it gives a forwarded upload write with the upload", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const store = new MemoryUploadStore();
    await useStore(env.engine, store);
    await env.start();
    // A follower queued the upload with the saved user before it read the
    // session: owner known, tenant not.
    await store.put({
      localId: "up1",
      blob: photo(),
      filename: "roof.jpg",
      contentType: "image/jpeg",
      size: 64,
      visibility: "private",
      owner: "u1",
      attach: target,
      createdAt: Date.now(),
      status: "pending",
    });
    const hooks = (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    }).multiTabHooks();
    hooks.onMutationsForwarded([
      {
        id: "op-up1",
        change: {
          entity: "Photo",
          row_id: "p1",
          kind: "update",
          data: { fileId: "local:up1", url: "local:up1" },
          op_id: "op-up1",
        },
        status: "pending",
        owner: "u1",
        createdAt: Date.now(),
        queuedAt: Date.now(),
      } as PendingMutation,
    ]);
    const stored = async () => (await store.list()).find((r) => r.localId === "up1");
    const end = Date.now() + 2000;
    while ((await stored())?.tenant === undefined && Date.now() < end) {
      await new Promise((r) => setTimeout(r, 10));
    }
    expect((await stored())?.tenant).toBe("org-a");
  });

  test("an upload whose tenant claim fails after the save is removed from the store", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1", tenantId: "org-a" });
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => (release = r));
    const store = new MemoryUploadStore();
    const put = store.put.bind(store);
    store.put = async (record) => {
      await gate;
      return put(record);
    };
    store.claimOwner = async () => {
      throw new Error("disk full");
    };
    const { m } = manager(env, store);
    await m.attachStore(store);
    const queued = m.enqueue(photo(), { attach: target });
    m.stampFirstTenant("org-a");
    release();
    await expect(queued).rejects.toThrow("disk full");
    expect(await store.list()).toEqual([]);
  });

  test("a write on another row that copies an upload's reference does not claim the upload", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [
      { id: "p1", fileId: null, url: null },
      { id: "p2", fileId: null, url: null },
    ]);
    env.signIn({ userId: "u1", tenantId: "org-b" });
    const store = new MemoryUploadStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put({
      localId: "up1",
      blob: photo(),
      filename: "roof.jpg",
      contentType: "image/jpeg",
      size: 64,
      visibility: "private",
      owner: "u1",
      attach: target,
      createdAt: Date.now(),
      status: "pending",
    });
    const hooks = (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    }).multiTabHooks();
    // The edit is on p2; the upload attaches to p1.
    hooks.onMutationsForwarded([
      {
        id: "op-copy",
        change: { entity: "Photo", row_id: "p2", kind: "update", data: { fileId: "local:up1" }, op_id: "op-copy" },
        status: "pending",
        owner: "u1",
        createdAt: Date.now(),
        queuedAt: Date.now(),
      } as PendingMutation,
    ]);
    await new Promise((r) => setTimeout(r, 200));
    const record = (await store.list()).find((r) => r.localId === "up1");
    expect(record?.tenant).toBeUndefined();
  });

  test("the leader claims the upload of a write the follower already stamped", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const store = new MemoryUploadStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put({
      localId: "up1",
      blob: photo(),
      filename: "roof.jpg",
      contentType: "image/jpeg",
      size: 64,
      visibility: "private",
      owner: "u1",
      attach: target,
      createdAt: Date.now(),
      status: "pending",
    });
    const hooks = (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    }).multiTabHooks();
    hooks.onMutationsForwarded([
      {
        id: "op-stamped",
        change: { entity: "Photo", row_id: "p1", kind: "update", data: { fileId: "local:up1" }, op_id: "op-stamped" },
        status: "pending",
        owner: "u1",
        tenant: "org-a",
        createdAt: Date.now(),
        queuedAt: Date.now(),
      } as PendingMutation,
    ]);
    await new Promise((r) => setTimeout(r, 200));
    const record = (await store.list()).find((r) => r.localId === "up1");
    expect(record?.tenant).toBe("org-a");
  });

  test("a forwarded write is pushed only after its upload saves the tenant", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    // The tenant save waits until the test lets it go.
    let releaseClaim: () => void = () => {};
    const claimGate = new Promise<void>((r) => (releaseClaim = r));
    class SlowClaimStore extends MemoryUploadStore {
      override async claimOwner(localId: string, owner: string | null, tenant?: string | null) {
        await claimGate;
        return super.claimOwner(localId, owner, tenant);
      }
    }
    const store = new SlowClaimStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put({
      localId: "up1",
      blob: photo(),
      filename: "roof.jpg",
      contentType: "image/jpeg",
      size: 64,
      visibility: "private",
      owner: "u1",
      attach: target,
      createdAt: Date.now(),
      status: "pending",
    });
    const hooks = (env.engine as unknown as {
      multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    }).multiTabHooks();
    const pushesBefore = env.server.receivedPushes.length;
    hooks.onMutationsForwarded([
      {
        id: "op-slow",
        change: { entity: "Photo", row_id: "p1", kind: "update", data: { fileId: "local:up1" }, op_id: "op-slow" },
        status: "pending",
        owner: "u1",
        tenant: "org-a",
        createdAt: Date.now(),
        queuedAt: Date.now(),
      } as PendingMutation,
    ]);
    await new Promise((r) => setTimeout(r, 200));
    expect(env.server.receivedPushes.length).toBe(pushesBefore);
    expect(env.engine.mutations.get("op-slow")?.status).toBe("pending");
    releaseClaim();
    await until(() => env!.server.receivedPushes.length > pushesBefore);
    const record = (await store.list()).find((r) => r.localId === "up1");
    expect(record?.tenant).toBe("org-a");
  });

  type ClaimHooks = {
    multiTabHooks: () => { onMutationsForwarded: (ops: PendingMutation[]) => void };
    claimUploadsOf: (opIds: readonly string[]) => void;
  };
  const forwardedPhotoWrite = (id: string, tenant?: string): PendingMutation =>
    ({
      id,
      change: { entity: "Photo", row_id: "p1", kind: "update", data: { fileId: "local:up1" }, op_id: id },
      status: "pending",
      owner: "u1",
      ...(tenant === undefined ? {} : { tenant }),
      createdAt: Date.now(),
      queuedAt: Date.now(),
    }) as PendingMutation;
  const queuedPhoto = () => ({
    localId: "up1",
    blob: photo(),
    filename: "roof.jpg",
    contentType: "image/jpeg",
    size: 64,
    visibility: "private" as const,
    owner: "u1",
    attach: target,
    createdAt: Date.now(),
    status: "pending" as const,
  });

  test("a write whose upload tenant cannot be saved is held and claims again", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    // The forwarding tab's claim and the first push's claim fail.
    let failures = 2;
    class FailingStore extends MemoryUploadStore {
      override async claimOwner(localId: string, owner: string | null, tenant?: string | null) {
        if (failures > 0) {
          failures -= 1;
          throw new Error("store unavailable");
        }
        return super.claimOwner(localId, owner, tenant);
      }
    }
    const store = new FailingStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put(queuedPhoto());
    const engine = env.engine as unknown as ClaimHooks;
    const pushesBefore = env.server.receivedPushes.length;
    engine.multiTabHooks().onMutationsForwarded([forwardedPhotoWrite("op-fail", "org-a")]);
    await new Promise((r) => setTimeout(r, 300));
    expect(env.server.receivedPushes.length).toBe(pushesBefore);
    expect(env.engine.mutations.get("op-fail")?.status).toBe("pending");
    // The retry claims again, then sends the write.
    await until(() => env!.server.receivedPushes.length > pushesBefore, 5000);
    const record = (await store.list()).find((r) => r.localId === "up1");
    expect(record?.tenant).toBe("org-a");
  });

  test("a later write to a row waits with a write whose upload claim failed", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    let failures = 2;
    class FailingStore extends MemoryUploadStore {
      override async claimOwner(localId: string, owner: string | null, tenant?: string | null) {
        if (failures > 0) {
          failures -= 1;
          throw new Error("store unavailable");
        }
        return super.claimOwner(localId, owner, tenant);
      }
    }
    const store = new FailingStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put(queuedPhoto());
    const engine = env.engine as unknown as ClaimHooks;
    const later = {
      ...forwardedPhotoWrite("op-later", "org-a"),
      change: { entity: "Photo", row_id: "p1", kind: "update", data: { fileId: "f-remote" }, op_id: "op-later" },
    } as PendingMutation;
    engine.multiTabHooks().onMutationsForwarded([forwardedPhotoWrite("op-first", "org-a"), later]);
    await new Promise((r) => setTimeout(r, 300));
    expect(env.server.receivedPushes.filter((p) => p.rowId === "p1")).toHaveLength(0);
    await until(() => env!.server.receivedPushes.filter((p) => p.rowId === "p1").length >= 2, 5000);
    const order = env.server.receivedPushes.filter((p) => p.rowId === "p1").map((p) => p.data?.fileId);
    expect(order.indexOf("f-remote")).toBe(order.length - 1);
  });

  test("a write already stamped is sent only once a push saved its upload tenant", async () => {
    // A queue read back after a restart has writes with owner and tenant
    // and no claim in flight: every push claims again before it sends.
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    class BrokenStore extends MemoryUploadStore {
      override async claimOwner(): Promise<never> {
        throw new Error("store unavailable");
      }
    }
    const store = new BrokenStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put(queuedPhoto());
    const change = forwardedPhotoWrite("op-stored", "org-a").change;
    env.engine.mutations.add(change, null, "u1", false, Date.now(), false, Date.now(), "org-a");
    void env.engine.push();
    await new Promise((r) => setTimeout(r, 2600));
    expect(env.server.receivedPushes.filter((p) => p.rowId === "p1")).toHaveLength(0);
    expect(env.engine.mutations.get("op-stored")?.status).toBe("pending");
  });

  test("a write stamped during its upload claim is claimed again with the tenant", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    let releaseFirst: () => void = () => {};
    const firstGate = new Promise<void>((r) => (releaseFirst = r));
    let calls = 0;
    class GatedStore extends MemoryUploadStore {
      override async claimOwner(localId: string, owner: string | null, tenant?: string | null) {
        calls += 1;
        if (calls === 1) await firstGate;
        return super.claimOwner(localId, owner, tenant);
      }
    }
    const store = new GatedStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put(queuedPhoto());
    // A write whose tenant is not known yet.
    const change = forwardedPhotoWrite("op-unstamped").change;
    env.engine.mutations.add(change, null, "u1", false, Date.now(), false, Date.now());
    void env.engine.push();
    await until(() => calls === 1);
    env.engine.mutations.stampTenant("org-a");
    releaseFirst();
    await until(() => env!.server.receivedPushes.some((p) => p.rowId === "p1"));
    const record = (await store.list()).find((r) => r.localId === "up1");
    expect(record?.tenant).toBe("org-a");
  });

  test("another user's write is not discarded before its upload saves the owner", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    class BrokenStore extends MemoryUploadStore {
      override async claimOwner(): Promise<never> {
        throw new Error("store unavailable");
      }
    }
    const store = new BrokenStore();
    await useStore(env.engine, store);
    await env.start();
    // The upload's owner is still pending: the write is the only record
    // that it belongs to u0.
    await store.put({ ...queuedPhoto(), owner: null, ownerPending: true });
    const change = forwardedPhotoWrite("op-u0").change;
    env.engine.mutations.add(change, null, "u0", false, Date.now(), false, Date.now(), "org-a");
    void env.engine.push();
    await new Promise((r) => setTimeout(r, 300));
    expect(env.engine.mutations.get("op-u0")?.status).toBe("pending");
    expect(env.server.receivedPushes.filter((p) => p.rowId === "p1")).toHaveLength(0);
  });

  test("a delta push in a backoff does not discard a write that names an upload", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    const store = new MemoryUploadStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put({ ...queuedPhoto(), owner: null, ownerPending: true });
    // A failed push starts a backoff.
    env.server.primeNextPushOutcome({ kind: "network" });
    await env.engine.insert("Note", { title: "first" }).catch(() => {});
    const engine = env.engine as unknown as ClaimHooks & { pushRetryTimer: unknown };
    await until(() => engine.pushRetryTimer !== null);
    const previousUsers = { ...forwardedPhotoWrite("op-u0", "org-a"), owner: "u0" };
    engine.multiTabHooks().onMutationsForwarded([previousUsers]);
    await new Promise((r) => setTimeout(r, 100));
    expect(env.engine.mutations.get("op-u0")?.status).toBe("pending");
  });

  test("a held write of another user does not keep this user's edit to the row back", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    class BrokenStore extends MemoryUploadStore {
      override async claimOwner(): Promise<never> {
        throw new Error("store unavailable");
      }
    }
    const store = new BrokenStore();
    await useStore(env.engine, store);
    await env.start();
    await store.put({ ...queuedPhoto(), owner: null, ownerPending: true });
    const change = forwardedPhotoWrite("op-u0").change;
    env.engine.mutations.add(change, null, "u0", false, Date.now(), false, Date.now(), "org-a");
    const mine = { entity: "Photo", row_id: "p1", kind: "update" as const, data: { fileId: "f-mine" }, op_id: "op-u1" };
    env.engine.mutations.add(mine, null, "u1", false, Date.now(), false, Date.now(), "org-a");
    void env.engine.push();
    await until(() => env!.server.receivedPushes.some((p) => p.data?.fileId === "f-mine"));
    expect(env.engine.mutations.get("op-u0")?.status).toBe("pending");
  });
});
