import type {
  Row,
  ChangeEvent,
  SyncCursor,
  MutationQueuePersistence,
  PendingMutation,
} from "./index";
import { QueueWriterChangedError } from "./mutation-queue";

// ---------------------------------------------------------------------------
// Replica persistence contract
// ---------------------------------------------------------------------------

/**
 * The engine's durable-replica backend. IndexedDBPersistence is the browser
 * implementation; non-browser hosts (React Native, Tauri) implement this
 * and pass it via `SyncEngineConfig.persistence`.
 *
 * The stored rows and cursor carry a tag: the user and tenant they were
 * read for, and a replica id. Every write names the replica id it is for,
 * and storage applies it only while the stored tag has that id, in the same
 * transaction. So rows are never stored under another session's tag, also
 * when two engines share the storage.
 */
export interface ReplicaPersistence {
  open(): Promise<void>;
  /** Rows, cursor and tag, read in ONE transaction. Rejects when storage
   *  cannot be read; the engine then runs without storage. */
  loadSnapshot(): Promise<ReplicaSnapshot>;
  /** The stored tag (`undefined` = none). Rejects when it cannot be read. */
  loadIdentity(): Promise<StoredIdentity | undefined>;
  /**
   * In one transaction: when the stored tag's replica (`replicaOf`) is
   * `expected`, store `tag`, and with `clearRows` also delete every row and
   * the cursor. Resolves `false`, with nothing changed, when the stored
   * replica is another or the transaction fails.
   */
  saveTag(tag: ReplicaTag, expected: string | null, clearRows: boolean): Promise<boolean>;
  /**
   * In one transaction: when the stored tag's replica is `replica`, write
   * the changes in order and, when given, the cursor. Resolves `false`,
   * with nothing changed, when the stored replica is another or the
   * transaction fails.
   */
  commit(replica: string, changes: ChangeEvent[], cursor: SyncCursor | null): Promise<boolean>;
  /**
   * Optional: where to store queued writes, so they survive a restart.
   * `IndexedDBPersistence` stores them in its own database instead.
   */
  mutationPersistence?(): MutationQueuePersistence;
}

export interface ReplicaSnapshot {
  entities: Record<string, Row[]>;
  cursor: SyncCursor | null;
  hadCache: boolean;
  identity: StoredIdentity | undefined;
}

/** The session the stored replica was read for. `tenantId` is `undefined`
 *  when it was not recorded, and `replica` when the tag was written by an
 *  older client. */
export interface StoredIdentity {
  userId: string | null;
  tenantId?: string | null;
  replica?: string;
}

/** A tag the engine writes. */
export interface ReplicaTag {
  userId: string | null;
  tenantId: string | null;
  replica: string;
}

/** The replica id writes compare with: `null` with no tag stored, `""`
 *  for a tag written by an older client. */
export function replicaOf(tag: StoredIdentity | undefined): string | null {
  if (tag === undefined) return null;
  return tag.replica ?? "";
}

// ---------------------------------------------------------------------------
// IndexedDB persistence layer
// ---------------------------------------------------------------------------

// Bumped DB_VERSION: version 2 adds a pendingMutations object store so the
// offline queue survives restarts. The upgrade handler below creates it on
// existing databases — users never lose their entity mirror.
const DB_NAME = "pylon_sync";
const DB_VERSION = 2;
const STORE_NAME = "entities";
const CURSOR_STORE = "cursors";
const MUTATIONS_STORE = "pendingMutations";
/** Key in CURSOR_STORE of the stored queue's writer (see `claim`). */
const QUEUE_WRITER_KEY = "queueWriter";

/**
 * IndexedDB-backed persistence for the sync store.
 * Saves entity rows and sync cursor so data survives page refresh.
 */
export class IndexedDBPersistence implements ReplicaPersistence {
  private db: IDBDatabase | null = null;
  private dbName: string;

  /** Shared connection. Exposed so sibling persistence classes (e.g. the
   *  mutation-queue backend) can reuse the same IDBDatabase — IndexedDB only
   *  permits one open handle per (origin, db) at a time while upgrades run.
   */
  get connection(): IDBDatabase | null {
    return this.db;
  }

  constructor(appName = "default") {
    this.dbName = `${DB_NAME}_${appName}`;
  }

  async open(): Promise<void> {
    return new Promise((resolve, reject) => {
      const request = indexedDB.open(this.dbName, DB_VERSION);

      request.onupgradeneeded = () => {
        const db = request.result;
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          db.createObjectStore(STORE_NAME, { keyPath: "_key" });
        }
        if (!db.objectStoreNames.contains(CURSOR_STORE)) {
          db.createObjectStore(CURSOR_STORE, { keyPath: "key" });
        }
        // v2: durable offline mutation queue.
        if (!db.objectStoreNames.contains(MUTATIONS_STORE)) {
          db.createObjectStore(MUTATIONS_STORE, { keyPath: "id" });
        }
      };

      request.onsuccess = () => {
        this.db = request.result;
        // If another tab later bumps the version, the browser fires
        // `versionchange` on this handle. Close it so the other tab's
        // upgrade can proceed — otherwise THEIR start() hangs on our
        // stale handle. Our app will see the underlying reads fail and
        // degrade to memory-only gracefully.
        this.db.onversionchange = () => {
          this.db?.close();
          this.db = null;
        };
        resolve();
      };

      // `onblocked` fires when we try to upgrade but another tab holds
      // an older-version connection open. Rejecting here (rather than
      // waiting forever) lets `start()` fall back to memory-only mode,
      // which is still functional for the current session. The next tab
      // reload after the other tab closes will pick up the new version.
      request.onblocked = () => {
        reject(new Error("IndexedDB upgrade blocked by another open connection"));
      };

      request.onerror = () => {
        reject(new Error("Failed to open IndexedDB"));
      };
    });
  }

  /** Rows, cursor and tag in one readonly transaction, so the three are a
   *  consistent snapshot even while another tab writes. Rejects when the
   *  transaction fails. */
  async loadSnapshot(): Promise<ReplicaSnapshot> {
    const db = this.db;
    if (!db) throw new Error("IndexedDB is not open");
    const tx = db.transaction([STORE_NAME, CURSOR_STORE], "readonly");
    const entitiesReq = tx.objectStore(STORE_NAME).getAll();
    const cursorReq = tx.objectStore(CURSOR_STORE).get("cursor");
    const identityReq = tx.objectStore(CURSOR_STORE).get("identity");
    await settled(tx);
    const entities: Record<string, Row[]> = {};
    for (const item of (entitiesReq.result ?? []) as { entity: string; id: string; data: Row }[]) {
      (entities[item.entity] ??= []).push({ id: item.id, ...item.data });
    }
    const cursorRec = cursorReq.result as { last_seq?: number } | undefined;
    const cursor: SyncCursor | null = cursorRec ? { last_seq: cursorRec.last_seq ?? 0 } : null;
    return {
      entities,
      cursor,
      hadCache: Object.keys(entities).length > 0 || cursor !== null,
      identity: identityOf(identityReq.result),
    };
  }

  async loadIdentity(): Promise<StoredIdentity | undefined> {
    const db = this.db;
    if (!db) throw new Error("IndexedDB is not open");
    const tx = db.transaction(CURSOR_STORE, "readonly");
    const request = tx.objectStore(CURSOR_STORE).get("identity");
    await settled(tx);
    return identityOf(request.result);
  }

  async saveTag(tag: ReplicaTag, expected: string | null, clearRows: boolean): Promise<boolean> {
    return this.ifReplica(expected, "saveTag", (tx) => {
      const cursors = tx.objectStore(CURSOR_STORE);
      if (clearRows) {
        tx.objectStore(STORE_NAME).clear();
        cursors.delete("cursor");
      }
      cursors.put({ key: "identity", ...tag });
    });
  }

  async commit(replica: string, changes: ChangeEvent[], cursor: SyncCursor | null): Promise<boolean> {
    return this.ifReplica(replica, "commit", (tx) => {
      const rows = tx.objectStore(STORE_NAME);
      for (const change of changes) {
        const key = `${change.entity}:${change.row_id}`;
        if (change.kind === "delete") rows.delete(key);
        else if (change.data) rows.put({ _key: key, entity: change.entity, id: change.row_id, data: change.data });
      }
      if (cursor) tx.objectStore(CURSOR_STORE).put({ key: "cursor", ...cursor });
    });
  }

  /** Run `write` in a readwrite transaction when the stored tag's replica
   *  is `replica`; abort it otherwise. `true` once it committed. */
  private ifReplica(
    replica: string | null,
    op: string,
    write: (tx: IDBTransaction) => void,
  ): Promise<boolean> {
    const db = this.db;
    if (!db) return Promise.resolve(false);
    let tx: IDBTransaction;
    try {
      tx = db.transaction([STORE_NAME, CURSOR_STORE], "readwrite");
    } catch {
      return Promise.resolve(false);
    }
    let otherReplica = false;
    const done = new Promise<boolean>((resolve) => {
      tx.oncomplete = () => resolve(true);
      tx.onerror = () => resolve(false);
      tx.onabort = () => {
        if (!otherReplica) {
          // eslint-disable-next-line no-console
          console.warn(`[pylon-sync] IndexedDB ${op} failed; the replica is not saved`, tx.error);
        }
        resolve(false);
      };
    });
    const stored = tx.objectStore(CURSOR_STORE).get("identity");
    stored.onsuccess = () => {
      if (replicaOf(identityOf(stored.result)) !== replica) {
        otherReplica = true;
        tx.abort();
        return;
      }
      write(tx);
    };
    return done;
  }
}

/** Resolve when a transaction commits; reject when it fails. */
function settled(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error("IndexedDB read failed"));
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB read aborted"));
  });
}

/** The stored `identity` record as a `StoredIdentity`. */
function identityOf(record: unknown): StoredIdentity | undefined {
  if (record === undefined || record === null) return undefined;
  const tag = record as { userId?: string | null; tenantId?: string | null; replica?: string };
  const identity: StoredIdentity = { userId: tag.userId ?? null };
  if ("tenantId" in tag) identity.tenantId = tag.tenantId ?? null;
  if (typeof tag.replica === "string") identity.replica = tag.replica;
  return identity;
}

// ---------------------------------------------------------------------------
// Mutation-queue persistence (the durable offline write buffer)
// ---------------------------------------------------------------------------

/**
 * IndexedDB-backed implementation of `MutationQueuePersistence`. Wires the
 * `MutationQueue` into the same database as the entity mirror so everything
 * the app needs to resume a session lives in one place.
 *
 * Incremental writes update only changed IDs. Full snapshots support initial
 * hydration and identity reset, and remain available to custom backends.
 */
export class IndexedDBMutationPersistence implements MutationQueuePersistence {
  /** This backend's writer id, recorded by `claim`. Unique across tabs. */
  private readonly writer = randomId();
  /** `saveChanges` opens its transaction before it returns, and IndexedDB
   *  runs readwrite transactions on a store in creation order. */
  readonly ordered = true;

  constructor(private readonly parent: IndexedDBPersistence) {}

  private handle(): IDBDatabase | null {
    return this.parent.connection;
  }

  /** Record this backend as the queue's writer and read the queue, in
   *  one transaction: no other tab can write between the two. */
  async claim(): Promise<PendingMutation[]> {
    const db = this.handle();
    if (!db) return [];
    const tx = db.transaction([MUTATIONS_STORE, CURSOR_STORE], "readwrite");
    tx.objectStore(CURSOR_STORE).put({ key: QUEUE_WRITER_KEY, writer: this.writer });
    const req = tx.objectStore(MUTATIONS_STORE).getAll();
    return new Promise((resolve, reject) => {
      tx.oncomplete = () => resolve((req.result as PendingMutation[]) ?? []);
      tx.onerror = () => reject(tx.error ?? new Error("mutation queue claim failed"));
      tx.onabort = () => reject(tx.error ?? new Error("mutation queue claim aborted"));
    });
  }

  /** Run `write` in a transaction that first checks this backend is
   *  still the queue's writer. When it is not (another tab claimed the
   *  queue, or a replica clear removed the claim), the transaction aborts,
   *  which undoes the writes, and the promise rejects with
   *  `QueueWriterChangedError`. */
  private writeIfWriter(write: (store: IDBObjectStore) => void): Promise<void> {
    const db = this.handle();
    if (!db) return Promise.resolve();
    const tx = db.transaction([MUTATIONS_STORE, CURSOR_STORE], "readwrite");
    let replaced = false;
    // The writes are sent in this task, with the writer check before them:
    // a page that closes before the check answers has sent its writes.
    // Requests run in order, so the check answers before any write runs. A
    // tab that is not the writer aborts, which undoes the writes.
    const check = tx.objectStore(CURSOR_STORE).get(QUEUE_WRITER_KEY);
    // A value the store cannot hold throws here. The writes sent before it
    // are undone by an abort once the check answers, and the error is
    // reported then, unless the check shows another writer: that comes
    // first, so the queue detaches instead of retrying.
    let writeError: unknown = undefined;
    let writeFailed = false;
    try {
      write(tx.objectStore(MUTATIONS_STORE));
    } catch (err) {
      writeFailed = true;
      writeError = err;
    }
    check.onsuccess = () => {
      const record = check.result as { writer?: string } | undefined;
      if (record?.writer !== this.writer) {
        replaced = true;
        tx.abort();
        return;
      }
      if (writeFailed) {
        tx.abort();
        return;
      }
      // Commit without waiting for the end of the task.
      if (typeof tx.commit === "function") tx.commit();
    };
    return new Promise((resolve, reject) => {
      tx.oncomplete = () => resolve();
      // After a failed writer check or write, the abort fails the sent
      // writes too: `onabort` reports it.
      tx.onerror = () => {
        if (!replaced && !writeFailed) reject(tx.error ?? new Error("mutation queue save failed"));
      };
      tx.onabort = () => {
        if (replaced) reject(new QueueWriterChangedError());
        else if (writeFailed) reject(writeError);
        else reject(tx.error ?? new Error("mutation queue save aborted"));
      };
    });
  }

  saveAll(mutations: PendingMutation[]): Promise<void> {
    return this.writeIfWriter((store) => {
      // Clear then re-put everything. Simpler than diffing, and correct
      // under the "save-full-snapshot on every change" contract.
      store.clear();
      for (const m of mutations) store.put(m);
    });
  }

  saveChanges(upserts: PendingMutation[], removedIds: string[]): Promise<void> {
    return this.writeIfWriter((store) => {
      for (const mutation of upserts) store.put(mutation);
      for (const id of removedIds) store.delete(id);
    });
  }

  async loadAll(): Promise<PendingMutation[]> {
    const db = this.handle();
    if (!db) return [];
    const tx = db.transaction(MUTATIONS_STORE, "readonly");
    const store = tx.objectStore(MUTATIONS_STORE);
    return new Promise((resolve, reject) => {
      const req = store.getAll();
      req.onsuccess = () => resolve((req.result as PendingMutation[]) ?? []);
      req.onerror = () => reject(req.error ?? new Error("mutation queue load failed"));
    });
  }
}

/** A random id that names a replica or a writer. It is not a secret.
 *  `crypto.randomUUID` is missing outside secure contexts, and React Native
 *  has no `crypto` without a polyfill: there the id comes from
 *  `Math.random` and the time. */
export function randomId(): string {
  const crypto = globalThis.crypto;
  if (typeof crypto?.randomUUID === "function") return crypto.randomUUID();
  if (typeof crypto?.getRandomValues === "function") {
    const bytes = new Uint8Array(16);
    crypto.getRandomValues(bytes);
    return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  }
  const part = () => Math.random().toString(36).slice(2, 10).padEnd(8, "0");
  return `${Date.now().toString(36)}-${part()}${part()}${part()}`;
}
