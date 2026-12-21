// Offline photo uploads (`queueUpload`): the file waits on the device, is
// uploaded when there is a network, and is attached to its record with an
// ordinary queued write.

import "fake-indexeddb/auto";
import { afterEach, describe, expect, test } from "bun:test";

import {
  IndexedDBPersistence,
  IndexedDBUploadStore,
  SyncEngine,
  UploadQueueFullError,
  UploadRejectedError,
} from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";
import { seedReplica } from "./test-harness/memory-replica";

const photo = (bytes = 1024, name = "hail.jpg") =>
  new File([new Uint8Array(bytes)], name, { type: "image/jpeg" });

const target = { entity: "Photo", id: "p1", field: "fileId", urlField: "url" };

async function until(cond: () => boolean, ms = 2000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((r) => setTimeout(r, 10));
  }
}

describe("queueUpload", () => {
  let env: TestEnv | null = null;
  afterEach(async () => {
    if (env) await env.dispose();
    env = null;
  });

  async function start(opts: { maxQueuedUploadBytes?: number } = {}) {
    env = createTestEnv({ transport: "poll" });
    if (opts.maxQueuedUploadBytes !== undefined) {
      (env.engine as unknown as { uploads: { maxBytes: number } }).uploads.maxBytes =
        opts.maxQueuedUploadBytes;
    }
    env.signIn({ userId: "rep1" });
    env.server.seed("Photo", [{ id: "p1", leadId: "l1", fileId: null, url: null }]);
    await env.start();
    return env;
  }

  test("the record shows the local copy at once, then the uploaded file", async () => {
    const e = await start();
    const queued = await e.engine.queueUpload(photo(), { attach: target });
    expect(queued.ref).toBe(`local:${queued.localId}`);
    // At once, from the device.
    expect(e.engine.store.get("Photo", "p1")).toMatchObject({ fileId: queued.ref, url: queued.ref });

    const file = await queued.done;
    expect(file).toMatchObject({ id: "f_1", url: "/api/files/f_1", size: 1024 });
    await until(() => e.engine.pendingCount() === 0);
    expect(e.engine.store.get("Photo", "p1")).toMatchObject({ fileId: "f_1", url: "/api/files/f_1" });
    const [row] = await e.server.listEntityRows("Photo", e.token);
    expect(row).toMatchObject({ fileId: "f_1", url: "/api/files/f_1" });
    expect(e.server.files.stored.get("f_1")).toEqual({ filename: "hail.jpg", size: 1024, owner: "rep1", tenant: null });
    expect(e.engine.outbox()).toEqual({ pending: [], failed: [] });
  });

  test("a rejected upload stays failed and is not retried in a loop", async () => {
    const e = await start();
    e.server.files.rejectInit(415, "FILE_TYPE_NOT_ALLOWED", "image/heic is not allowed");
    const queued = await e.engine.queueUpload(photo(), { attach: target });
    await expect(queued.done).rejects.toBeInstanceOf(UploadRejectedError);
    await expect(queued.done).rejects.toMatchObject({ code: "FILE_TYPE_NOT_ALLOWED" });

    // Reconnects and later processing do not resend it.
    await e.engine.uploads.process();
    await e.engine.uploads.process();
    expect(e.server.files.initCount).toBe(1);

    const [failed] = e.engine.outbox().failed;
    expect(failed).toMatchObject({
      id: queued.localId,
      kind: "upload",
      entity: "Photo",
      rowId: "p1",
      error: "image/heic is not allowed",
      errorCode: "FILE_TYPE_NOT_ALLOWED",
      data: { field: "fileId", urlField: "url", filename: "hail.jpg", size: 1024 },
    });

    // Retry sends it again; dismiss drops it.
    e.server.files.clearRejection();
    await e.engine.retryWrite(queued.localId);
    await until(() => e.engine.outbox().failed.length === 0 && e.engine.outbox().pending.length === 0);
    expect(e.server.files.stored.size).toBe(1);

    e.server.files.rejectInit(413, "FILE_TOO_LARGE", "too large");
    const second = await e.engine.queueUpload(photo(), { attach: target });
    await second.done.catch(() => {});
    expect(e.engine.dismissWrite(second.localId)).toBe(true);
    expect(e.engine.outbox().failed).toHaveLength(0);
    expect(e.engine.uploadLocalUrl(second.localId)).toBeNull();
  });

  test("a connection dropped mid-PUT keeps the upload pending and it is sent later", async () => {
    const e = await start();
    e.server.files.dropNextPut();
    const queued = await e.engine.queueUpload(photo(), { attach: target });
    await until(() => e.server.files.putCount === 1);
    await e.flush(20);
    expect(e.engine.outbox().pending.map((p) => p.id)).toEqual([queued.localId]);
    expect(e.engine.outbox().failed).toHaveLength(0);

    // The next attempt (a reconnect, or the backoff timer).
    await e.engine.uploads.process();
    const file = await queued.done;
    expect(file.id).toBe("f_2");
    expect(e.server.files.stored.has("f_2")).toBe(true);
  });

  test("an upload queued as one user is discarded when another signs in", async () => {
    const e = await start();
    // Offline: init fails like no network.
    e.server.files.dropNextPut();
    const queued = await e.engine.queueUpload(photo(), { attach: target });
    await until(() => e.server.files.putCount === 1);

    e.signIn({ userId: "rep2" });
    await e.engine.refreshResolvedSession();
    await expect(queued.done).rejects.toMatchObject({ code: "DISCARDED" });
    expect(e.engine.outbox().pending.filter((p) => p.kind === "upload")).toHaveLength(0);
    expect(e.server.files.stored.size).toBe(0);
  });

  test("a failed upload of one user is not shown to another", async () => {
    const e = await start();
    e.server.files.rejectInit(415, "FILE_TYPE_NOT_ALLOWED", "image/heic is not allowed");
    const queued = await e.engine.queueUpload(photo(), { attach: target });
    await queued.done.catch(() => {});
    expect(e.engine.outbox().failed).toHaveLength(1);

    e.signIn({ userId: "rep2" });
    await e.engine.refreshResolvedSession();
    expect(e.engine.outbox().failed).toHaveLength(0);
  });

  test("a guest's failed upload stays visible after the guest signs in", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "guest_1" });
    env.server.seed("Photo", [{ id: "p1", leadId: "l1", fileId: null, url: null }]);
    await env.start();
    const e = env;
    e.server.files.rejectInit(415, "FILE_TYPE_NOT_ALLOWED", "image/heic is not allowed");
    const queued = await e.engine.queueUpload(photo(), { attach: target });
    await queued.done.catch(() => {});
    e.signIn({ userId: "rep1" });
    await e.engine.refreshResolvedSession();
    expect(e.engine.outbox().failed.map((f) => f.id)).toEqual([queued.localId]);
  });

  test("past the size limit queueUpload refuses with a clear error", async () => {
    const e = await start({ maxQueuedUploadBytes: 3000 });
    e.server.files.dropNextPut();
    await e.engine.queueUpload(photo(2000), { attach: target });
    let caught: unknown;
    try {
      await e.engine.queueUpload(photo(2000), { attach: target });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(UploadQueueFullError);
    expect((caught as UploadQueueFullError).code).toBe("UPLOAD_QUEUE_FULL");
  });
});

describe("queued uploads survive a reload", () => {
  const realFetch = globalThis.fetch;
  afterEach(() => {
    globalThis.fetch = realFetch;
  });

  test("the file and its owner are kept, and it uploads on the next start", async () => {
    const name = `uploads-${Math.random().toString(36).slice(2)}`;
    // Run 1, offline: queue a photo.
    globalThis.fetch = (async () => {
      throw new TypeError("Failed to fetch");
    }) as unknown as typeof fetch;
    const disk = new IndexedDBPersistence(name);
    await disk.open();
    await seedReplica(disk, { userId: "rep1", rows: { Photo: [{ id: "p1", fileId: null, url: null }] } });
    disk.connection?.close();

    const first = new SyncEngine({
      baseUrl: "http://test.invalid",
      appName: name,
      persistence: new IndexedDBPersistence(name),
      multiTab: false,
      transport: "poll",
      pollInterval: 1e9,
    });
    const started = first.start().catch(() => {});
    await until(() => first.isHydrated());
    await new Promise((r) => setTimeout(r, 20));
    const queued = await first.queueUpload(photo(4096, "roof.jpg"), { attach: target });
    first.stop();
    await started;
    (first as unknown as { persistence: IndexedDBPersistence }).persistence.connection?.close();

    const store = new IndexedDBUploadStore(name);
    const [saved] = await store.list();
    expect(saved).toMatchObject({
      localId: queued.localId,
      owner: "rep1",
      filename: "roof.jpg",
      size: 4096,
      status: "pending",
      attach: target,
    });
    expect(saved!.blob.size).toBe(4096);
    await store.close();

    // Run 2, online.
    globalThis.fetch = realFetch;
    const env = createTestEnv({ transport: "poll", appName: name });
    env.signIn({ userId: "rep1" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    const second = new SyncEngine({
      baseUrl: "http://test.invalid",
      appName: name,
      persistence: new IndexedDBPersistence(name),
      storage: (env.engine as unknown as { storage: SyncEngine["storage"] }).storage,
      multiTab: false,
      transport: "poll",
      pollInterval: 1e9,
    });
    try {
      await second.start();
      await until(() => env.server.files.stored.size === 1);
      await until(() => second.pendingCount() === 0);
      const [row] = await env.server.listEntityRows("Photo", env.token);
      expect(row).toMatchObject({ fileId: "f_1", url: "/api/files/f_1" });
      expect(await new IndexedDBUploadStore(name).list()).toEqual([]);
    } finally {
      second.stop();
      (second as unknown as { persistence: IndexedDBPersistence }).persistence.connection?.close();
      await env.dispose();
    }
  });
});

// The first session can resolve while a new upload is being saved:
// `sessionLearned` stamps it before it is in the queue's records.
describe("an upload saved while the first session resolves", () => {
  test("gets the session's user once its save finishes", async () => {
    const { MemoryUploadStore, UploadManager } = await import("./upload-queue");
    let owner: string | null | undefined = undefined;
    const manager = new UploadManager({
      transport: () => ({ baseUrl: "http://test.invalid", getToken: () => undefined }),
      currentSession: () => (owner === undefined ? undefined : { userId: owner, tenantId: null }),
      stamp: () => (owner === undefined ? undefined : { userId: owner, tenantId: null }),
      sessionChanged: () => {},
      isLeader: () => false,
      isRunning: () => true,
      update: async () => {},
      changed: () => {},
      broadcast: () => {},
      later: () => {},
    });
    const store = new MemoryUploadStore();
    let release: () => void = () => {};
    let slow = true;
    const put = store.put.bind(store);
    store.put = async (record) => {
      if (slow) {
        slow = false;
        await new Promise<void>((r) => (release = r));
      }
      return put(record);
    };
    await manager.attachStore(store);
    const queued = manager.enqueue(photo(), { attach: target });
    await new Promise((r) => setTimeout(r, 0));
    // The session resolves during the save.
    owner = "rep1";
    manager.sessionLearned({ userId: "rep1", tenantId: null });
    release();
    const { localId } = await queued;
    expect(manager.get(localId)).toMatchObject({ owner: "rep1" });
    expect(manager.get(localId)?.ownerPending).toBeUndefined();
    const [saved] = await store.list();
    expect(saved).toMatchObject({ owner: "rep1" });
    expect(saved?.ownerPending).toBeUndefined();
  });

  /** An upload manager whose store holds `put` and `claimOwner` calls the
   *  test lets go. */
  async function slowManager(owner: { current: string | null | undefined }) {
    const { MemoryUploadStore, UploadManager } = await import("./upload-queue");
    const updates: { patch: Record<string, unknown>; owner: string | null | undefined }[] = [];
    const manager = new UploadManager({
      transport: () => ({ baseUrl: "http://test.invalid", getToken: () => undefined }),
      currentSession: () => (owner.current === undefined ? undefined : { userId: owner.current, tenantId: null }),
      stamp: () => (owner.current === undefined ? undefined : { userId: owner.current, tenantId: null }),
      sessionChanged: () => {},
      isLeader: () => false,
      isRunning: () => true,
      update: async (_entity, _id, patch, stamp) => {
        updates.push({ patch, owner: stamp?.userId });
      },
      changed: () => {},
      broadcast: () => {},
      later: () => {},
    });
    const store = new MemoryUploadStore();
    await manager.attachStore(store);
    const puts: { record: unknown; release: (error?: Error) => void }[] = [];
    const put = store.put.bind(store);
    store.put = (record) =>
      new Promise<void>((resolve, reject) =>
        puts.push({
          record,
          release: (error) => (error ? reject(error) : put(record).then(resolve, reject)),
        }),
      );
    const claim = store.claimOwner.bind(store);
    store.claimOwner = (localId, claimed) =>
      new Promise((resolve, reject) =>
        puts.push({
          record: localId,
          release: (error) => (error ? reject(error) : claim(localId, claimed).then(resolve, reject)),
        }),
      );
    const nextPut = async () => {
      while (puts.length === 0) await new Promise((r) => setTimeout(r, 0));
      return puts.shift()!;
    };
    return { manager, store, nextPut, updates };
  }

  test("keeps the first session's user when the session changes before the save ends", async () => {
    const owner = { current: undefined as string | null | undefined };
    const { manager, store, nextPut, updates } = await slowManager(owner);
    const queued = manager.enqueue(photo(), { attach: target });
    const first = await nextPut();
    // The first session is rep1; then rep2 signs in, before the save ends.
    owner.current = "rep1";
    manager.sessionLearned({ userId: "rep1", tenantId: null });
    owner.current = "rep2";
    first.release();
    (await nextPut()).release();
    const { localId } = await queued;
    expect(manager.get(localId)).toMatchObject({ owner: "rep1" });
    const [saved] = await store.list();
    expect(saved).toMatchObject({ owner: "rep1" });
    expect(saved?.ownerPending).toBeUndefined();
    // The `local:` write is queued as rep1, not as the user signed in now.
    expect(updates).toEqual([
      { patch: { fileId: `local:${localId}`, url: `local:${localId}` }, owner: "rep1" },
    ]);
  });

  test("a failed save of the owner removes the stored file and rejects", async () => {
    const owner = { current: undefined as string | null | undefined };
    const { manager, store, nextPut } = await slowManager(owner);
    const queued = manager.enqueue(photo(), { attach: target });
    const first = await nextPut();
    owner.current = "rep1";
    manager.sessionLearned({ userId: "rep1", tenantId: null });
    first.release();
    (await nextPut()).release(new Error("quota"));
    await expect(queued).rejects.toThrow("quota");
    expect(await store.list()).toEqual([]);
    expect(manager.list()).toEqual([]);
  });
});
