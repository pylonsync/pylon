// The owner rule for queued uploads and their writes, across tabs and
// restarts:
//
// 1. Every queued upload and write has one owner, or is owner-pending.
// 2. An owner is set once, from the tab's known owner when the item is
//    made, or from a session read with the current token.
// 3. An upload and the writes that attach it have the same owner.
// 4. Nothing is pushed or uploaded under a user other than its owner.
//
// `OwnerLog` checks 1 and 2 on the store the tabs share; `assertPushOwners`
// checks 3 and 4 on what reached the server.

import "fake-indexeddb/auto";
import { afterEach, describe, expect, test } from "bun:test";

import { IndexedDBPersistence, IndexedDBUploadStore, SyncEngine } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";
import { MemoryUploadStore, type QueuedUpload, type UploadStore } from "./upload-queue";

const photo = () => new File([new Uint8Array(512)], "roof.jpg", { type: "image/jpeg" });
const target = { entity: "Photo", id: "p1", field: "fileId", urlField: "url" };

async function until(cond: () => boolean, ms = 3000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((r) => setTimeout(r, 10));
  }
}

/** Records every owner the store saves for each upload, and fails the test
 *  when a set owner changes. `hold()` makes the next `put` wait for
 *  `release()`. */
class OwnerLog {
  readonly owners = new Map<string, string | null>();
  readonly violations: string[] = [];
  private gate: { wait: Promise<void>; release: () => void } | null = null;
  private held = 0;

  wrap<S extends UploadStore>(store: S): S {
    const put = store.put.bind(store);
    store.put = async (record) => {
      this.record(record);
      if (this.gate) {
        const gate = this.gate;
        this.gate = null;
        this.held += 1;
        await gate.wait;
      }
      return put(record);
    };
    const claim = store.claimOwner.bind(store);
    store.claimOwner = async (localId, owner, tenant) => {
      const stored = await claim(localId, owner, tenant);
      if (stored) this.record(stored);
      return stored;
    };
    return store;
  }

  private record(r: QueuedUpload): void {
    if (r.ownerPending) {
      if (this.owners.has(r.localId)) this.violations.push(`${r.localId} went back to pending`);
      return;
    }
    const before = this.owners.get(r.localId);
    if (before !== undefined && before !== r.owner) {
      this.violations.push(`${r.localId}: ${before} then ${r.owner}`);
    }
    this.owners.set(r.localId, r.owner);
  }

  hold(): () => void {
    let release!: () => void;
    const wait = new Promise<void>((r) => (release = r));
    this.gate = { wait, release };
    return release;
  }

  heldCount(): number {
    return this.held;
  }
}

/** Every pushed `local:` value went up as its upload's owner, and every
 *  pushed file id as the user that uploaded the file. */
function assertPushOwners(env: TestEnv, log: OwnerLog): void {
  for (const push of env.server.receivedPushes) {
    for (const value of Object.values(push.data ?? {})) {
      if (typeof value !== "string") continue;
      if (value.startsWith("local:")) {
        const localId = value.slice("local:".length);
        expect({ value, by: push.userId }).toEqual({ value, by: log.owners.get(localId) ?? "<none>" });
      }
      const file = env.server.files.stored.get(value);
      if (file) expect({ value, by: push.userId }).toEqual({ value, by: file.owner });
    }
  }
  expect(log.violations).toEqual([]);
}

type Uploads = { uploads: { attachStore(store: UploadStore): Promise<void> } };
const useStore = (engine: SyncEngine, store: UploadStore) =>
  (engine as unknown as Uploads).uploads.attachStore(store);

/** A second tab of the app in `env`: same storage, same channel. */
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

describe("upload owners in one tab", () => {
  let env: TestEnv | null = null;
  afterEach(async () => {
    if (env) await env.dispose();
    env = null;
  });

  test("an upload whose user signs out during its first save is not attached as the next user", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "rep1" });
    const log = new OwnerLog();
    const store = log.wrap(new MemoryUploadStore());
    await useStore(env.engine, store);
    // Made before any session is known: the first save waits.
    const release = log.hold();
    const queued = env.engine.queueUpload(photo(), { attach: target });
    await env.start();
    // rep1's session resolved during the save; rep2 signs in before it ends.
    env.signIn({ userId: "rep2" });
    await env.engine.refreshResolvedSession();
    release();
    const handle = await queued;
    await expect(handle.done).rejects.toMatchObject({ code: "DISCARDED" });
    await new Promise((r) => setTimeout(r, 50));

    expect(log.owners.get(handle.localId)).toBe("rep1");
    expect(env.server.receivedPushes.filter((p) => p.userId === "rep2" && p.entity === "Photo")).toEqual([]);
    const [row] = await env.server.listEntityRows("Photo", env.token);
    expect(row).toMatchObject({ fileId: null });
    assertPushOwners(env, log);
  });

  test("a file uploaded while the user changes is not attached", async () => {
    env = createTestEnv({ transport: "poll" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "rep1" });
    const log = new OwnerLog();
    await useStore(env.engine, log.wrap(new MemoryUploadStore()));
    await env.start();
    const e = env;
    // rep2 signs in right after the server confirmed rep1's file.
    const confirm = e.server.files.confirm.bind(e.server.files);
    e.server.files.confirm = (token, id) => {
      const answer = confirm(token, id);
      e.signIn({ userId: "rep2" });
      return answer;
    };
    const handle = await e.engine.queueUpload(photo(), { attach: target });
    await until(() => e.server.files.stored.size === 1);
    await e.engine.refreshResolvedSession();
    await expect(handle.done).rejects.toMatchObject({ code: "DISCARDED" });

    const [row] = await e.server.listEntityRows("Photo", e.token);
    expect(row?.fileId === null || String(row?.fileId).startsWith("local:")).toBe(true);
    assertPushOwners(e, log);
  });
});

describe("upload owners across tabs", () => {
  let env: TestEnv | null = null;
  const tabs: SyncEngine[] = [];
  afterEach(async () => {
    for (const tab of tabs) tab.stop();
    tabs.length = 0;
    if (env) await env.dispose();
    env = null;
  });

  async function leaderWithStore(log: OwnerLog, store: UploadStore) {
    const appName = `upload-owner-${Math.random()}`;
    env = createTestEnv({ transport: "poll", multiTab: true, appName });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    env.signIn({ userId: "rep1" });
    await useStore(env.engine, store);
    await env.start();
    const follower = openTab(env, appName);
    tabs.push(follower);
    await useStore(follower, store);
    return { env, follower, log };
  }

  test("a follower that gets its first session during the save uploads as that user", async () => {
    const log = new OwnerLog();
    const store = log.wrap(new MemoryUploadStore());
    const { env, follower } = await leaderWithStore(log, store);
    const release = log.hold();
    // No session in the follower yet: the upload's owner is pending.
    const queued = follower.queueUpload(photo(), { attach: target });
    await until(() => log.heldCount() === 1);
    await follower.start();
    await until(() => follower.sessionResolved());
    release();
    const handle = await queued;

    await until(() => env.server.files.stored.size === 1);
    await until(() => String(env.engine.store.get("Photo", "p1")?.fileId ?? "").startsWith("f_"));
    expect(log.owners.get(handle.localId)).toBe("rep1");
    expect((await store.list()).length).toBe(0);
    assertPushOwners(env, log);
  });

  test("a follower's upload with no owner takes the owner the leader gives its write", async () => {
    const log = new OwnerLog();
    const store = log.wrap(new MemoryUploadStore());
    const { env, follower } = await leaderWithStore(log, store);
    // The follower does not take in the session the leader sends.
    (follower as unknown as { applySessionTransition: () => Promise<boolean> }).applySessionTransition =
      async () => true;
    await follower.start();
    expect(follower.sessionResolved()).toBe(false);

    const handle = await follower.queueUpload(photo(), { attach: target });
    expect((await store.list())[0]?.ownerPending === true || log.owners.get(handle.localId) === "rep1").toBe(true);

    await until(() => env.server.files.stored.size === 1);
    await until(() => String(env.engine.store.get("Photo", "p1")?.fileId ?? "").startsWith("f_"));
    expect(log.owners.get(handle.localId)).toBe("rep1");
    assertPushOwners(env, log);
  });
});

describe("upload owners across a restart", () => {
  const realFetch = globalThis.fetch;
  afterEach(() => {
    globalThis.fetch = realFetch;
  });

  test("an upload queued before any session goes up as the next run's user", async () => {
    const name = `upload-owner-restart-${Math.random().toString(36).slice(2)}`;
    // Run 1: a new install, offline, so no session and no stored identity.
    globalThis.fetch = (async () => {
      throw new TypeError("Failed to fetch");
    }) as unknown as typeof fetch;
    const disk = new IndexedDBPersistence(name);
    await disk.open();
    await disk.saveRow("Photo", "p1", { id: "p1", fileId: null, url: null });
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
    const queued = await first.queueUpload(photo(), { attach: target });
    first.stop();
    await started;
    (first as unknown as { persistence: IndexedDBPersistence }).persistence.connection?.close();
    const uploads = new IndexedDBUploadStore(name);
    const [saved] = await uploads.list();
    expect(saved).toMatchObject({ localId: queued.localId, ownerPending: true });
    await uploads.close();

    // Run 2: online as rep1.
    globalThis.fetch = realFetch;
    const env = createTestEnv({ transport: "poll", appName: name });
    env.signIn({ userId: "rep1" });
    env.server.seed("Photo", [{ id: "p1", fileId: null, url: null }]);
    const log = new OwnerLog();
    const second = new SyncEngine({
      baseUrl: "http://test.invalid",
      appName: name,
      persistence: new IndexedDBPersistence(name),
      storage: (env.engine as unknown as { storage: SyncEngine["storage"] }).storage,
      multiTab: false,
      transport: "poll",
      pollInterval: 1e9,
    });
    const s = second as unknown as { uploads: { attachStore(store: UploadStore): Promise<void> } };
    const attach = s.uploads.attachStore.bind(s.uploads);
    s.uploads.attachStore = (store) => attach(log.wrap(store));
    try {
      await second.start();
      await until(() => env.server.files.stored.size === 1);
      await until(() => second.pendingCount() === 0);
      const [row] = await env.server.listEntityRows("Photo", env.token);
      expect(row).toMatchObject({ fileId: "f_1" });
      expect(log.owners.get(queued.localId)).toBe("rep1");
      assertPushOwners(env, log);
    } finally {
      second.stop();
      (second as unknown as { persistence: IndexedDBPersistence }).persistence.connection?.close();
      await env.dispose();
    }
  });
});
