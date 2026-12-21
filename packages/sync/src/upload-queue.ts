// Offline upload queue.
//
// `SyncEngine.queueUpload(file, { attach })` stores the file's bytes on the
// device and returns at once. The engine's leader tab uploads queued files
// one at a time when it has a network (`uploadBytes`: init, PUT, confirm),
// then sets the file id on the record the upload belongs to with an
// ordinary queued update, so policies and owner rules apply as for any
// write.
//
// Storage: an IndexedDB database of its own (`pylon_uploads_<app>`), so the
// bytes never sit in the replica database, whose wipe on an identity change
// would take them without saying so. Without IndexedDB (tests, React
// Native) the queue lives in memory.

import type { OutboxItem } from "./mutation-queue";
import type { TransportConfig } from "./transport";
import { uploadBytes, type FileVisibility, type UploadedFile } from "./upload";

/** Where an upload is attached when it finishes: `entity`/`id` gets
 *  `field` = the file id, and `urlField` (when set) = the file URL. */
export interface UploadAttachTarget {
  entity: string;
  id: string;
  field: string;
  urlField?: string;
}

/** One queued upload, as stored. */
export interface QueuedUpload {
  /** `upl_...`. The record's field holds `local:<localId>` until the
   *  upload finishes. */
  localId: string;
  blob: Blob;
  filename: string;
  contentType: string;
  size: number;
  visibility: FileVisibility;
  /** User id the upload was made as (`null` = anonymous). */
  owner: string | null;
  /** Tenant of the session the upload was queued in (`null` = none
   *  selected). The file is uploaded and attached only while the session
   *  has this tenant. `undefined` = stored by an older client, or made
   *  offline under a stored identity saved without a tenant. */
  tenant?: string | null;
  /** Made before the tab that made it knew who is signed in. The leader
   *  stamps it with the session it knows (`UploadManager.process`). */
  ownerPending?: boolean;
  attach: UploadAttachTarget;
  createdAt: number;
  status: "pending" | "failed";
  error?: string;
  errorCode?: string;
  /** Set once the server confirmed the file, before the attach update is
   *  queued. A restart in between attaches without uploading again. */
  uploaded?: UploadedFile;
}

/** Persistence for queued uploads. */
export interface UploadStore {
  put(record: QueuedUpload): Promise<void>;
  delete(localId: string): Promise<void>;
  list(): Promise<QueuedUpload[]>;
  /** Give the stored upload `localId` the owner and tenant of `stamp` if
   *  its owner is still pending, in one step, so a record another tab
   *  changed or removed meanwhile is not written back. Resolves with the
   *  stored record after the step (whose owner another tab may have set
   *  first), or null when no upload has that id. */
  claimOwner(localId: string, stamp: SessionStamp): Promise<QueuedUpload | null>;
}

/** `record` with the owner and tenant of `stamp` if its owner is pending. */
function withClaimedOwner(record: QueuedUpload, stamp: SessionStamp): QueuedUpload {
  if (!record.ownerPending) return record;
  const claimed = { ...record, owner: stamp.userId };
  if (stamp.tenantId !== undefined) claimed.tenant = stamp.tenantId;
  delete claimed.ownerPending;
  return claimed;
}

/** The prefix of a field value that names a queued upload. */
export const LOCAL_FILE_PREFIX = "local:";

/** `local:<localId>` → `<localId>`; null for any other value. */
export function localUploadId(ref: unknown): string | null {
  return typeof ref === "string" && ref.startsWith(LOCAL_FILE_PREFIX)
    ? ref.slice(LOCAL_FILE_PREFIX.length)
    : null;
}

/** Default cap on the bytes waiting in the queue: 200 MB. */
export const DEFAULT_MAX_QUEUED_UPLOAD_BYTES = 200 * 1024 * 1024;

/** Thrown by `queueUpload` when the file would take the queue past its
 *  size limit. Past the limit the browser may evict the app's storage,
 *  which would lose every queued file, so the queue refuses instead. */
export class UploadQueueFullError extends Error {
  readonly code = "UPLOAD_QUEUE_FULL";
  readonly limitBytes: number;
  readonly queuedBytes: number;
  constructor(limitBytes: number, queuedBytes: number, fileBytes: number) {
    super(
      `The upload queue holds ${formatBytes(queuedBytes)}; this file (${formatBytes(fileBytes)}) ` +
        `would pass the ${formatBytes(limitBytes)} limit. Connect to send the queued files first.`,
    );
    this.name = "UploadQueueFullError";
    this.limitBytes = limitBytes;
    this.queuedBytes = queuedBytes;
  }
}

function formatBytes(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${n} B`;
}

export class MemoryUploadStore implements UploadStore {
  private rows = new Map<string, QueuedUpload>();
  async put(record: QueuedUpload): Promise<void> {
    this.rows.set(record.localId, { ...record });
  }
  async delete(localId: string): Promise<void> {
    this.rows.delete(localId);
  }
  async list(): Promise<QueuedUpload[]> {
    return Array.from(this.rows.values(), (r) => ({ ...r }));
  }
  async claimOwner(localId: string, stamp: SessionStamp): Promise<QueuedUpload | null> {
    const row = this.rows.get(localId);
    if (!row) return null;
    const claimed = withClaimedOwner(row, stamp);
    this.rows.set(localId, claimed);
    return { ...claimed };
  }
}

const UPLOAD_STORE = "uploads";

/** Queued uploads in IndexedDB database `pylon_uploads_<appName>`. */
export class IndexedDBUploadStore implements UploadStore {
  private db: Promise<IDBDatabase> | null = null;
  constructor(private readonly appName = "default") {}

  private open(): Promise<IDBDatabase> {
    if (!this.db) {
      this.db = new Promise((resolve, reject) => {
        const req = indexedDB.open(`pylon_uploads_${this.appName}`, 1);
        req.onupgradeneeded = () => {
          const db = req.result;
          if (!db.objectStoreNames.contains(UPLOAD_STORE)) {
            db.createObjectStore(UPLOAD_STORE, { keyPath: "localId" });
          }
        };
        req.onsuccess = () => {
          const db = req.result;
          // Another tab deleting or upgrading the database: let it.
          db.onversionchange = () => {
            db.close();
            this.db = null;
          };
          resolve(db);
        };
        req.onerror = () => reject(req.error);
      });
      this.db.catch(() => {
        this.db = null;
      });
    }
    return this.db;
  }

  private async run<T>(
    mode: IDBTransactionMode,
    fn: (store: IDBObjectStore) => IDBRequest<T> | void,
  ): Promise<T | undefined> {
    const db = await this.open();
    return new Promise((resolve, reject) => {
      const tx = db.transaction(UPLOAD_STORE, mode);
      const req = fn(tx.objectStore(UPLOAD_STORE));
      tx.oncomplete = () => resolve(req ? (req.result as T) : undefined);
      tx.onerror = () => reject(tx.error);
      tx.onabort = () => reject(tx.error ?? new Error("upload store transaction aborted"));
    });
  }

  async put(record: QueuedUpload): Promise<void> {
    await this.run("readwrite", (s) => s.put(record));
  }
  async delete(localId: string): Promise<void> {
    await this.run("readwrite", (s) => s.delete(localId));
  }
  async list(): Promise<QueuedUpload[]> {
    return ((await this.run<QueuedUpload[]>("readonly", (s) => s.getAll())) ?? []).slice();
  }
  async claimOwner(localId: string, stamp: SessionStamp): Promise<QueuedUpload | null> {
    const db = await this.open();
    return new Promise((resolve, reject) => {
      // One readwrite transaction: IndexedDB runs it alone against the
      // store, also across tabs, so the read and the write are one step.
      const tx = db.transaction(UPLOAD_STORE, "readwrite");
      const store = tx.objectStore(UPLOAD_STORE);
      let result: QueuedUpload | null = null;
      const get = store.get(localId);
      get.onsuccess = () => {
        const row = get.result as QueuedUpload | undefined;
        if (!row) return;
        result = withClaimedOwner(row, stamp);
        if (result !== row) store.put(result);
      };
      tx.oncomplete = () => resolve(result);
      tx.onerror = () => reject(tx.error);
      tx.onabort = () => reject(tx.error ?? new Error("upload store transaction aborted"));
    });
  }
  /** Close the connection (tests; a deleteDatabase waits for it). */
  async close(): Promise<void> {
    if (!this.db) return;
    const db = await this.db.catch(() => null);
    db?.close();
    this.db = null;
  }
}

/** What to do with a queued upload or write, by its owner and who is
 *  signed in. */
export type OwnerVerdict = "send" | "hold" | "discard";

/**
 * The owner rule for queued uploads, and for retrying and listing queued
 * writes: send when the owner is signed in (or it was a guest's and that
 * guest signed in to an account), hold while nobody or nobody known is
 * signed in, discard when another user is signed in.
 */
export function ownerVerdict(
  owner: string | null,
  current: string | null | undefined,
): OwnerVerdict {
  if (current === undefined) return "hold";
  if (owner === current) return "send";
  if (current === null) return "hold";
  if (typeof owner === "string" && owner.startsWith("guest_") && !current.startsWith("guest_")) {
    return "send";
  }
  return "discard";
}

/** The session a queued write or upload is checked against. `tenantId`
 *  is `undefined` only for an identity stored by an older client, which
 *  recorded no tenant. */
export interface SessionStamp {
  userId: string | null;
  tenantId?: string | null;
}

/**
 * The owner and tenant rule for queued writes and uploads. The owner rule
 * (`ownerVerdict`) first. A write of the signed-in user is sent only in
 * the tenant it was made in; in another tenant it is held, so it is sent
 * after a switch back. A guest's write after that guest signed in goes to
 * the account's session, whatever its tenant. `tenant` undefined (not
 * known) passes, and so does any tenant when `current` has none (a stored
 * identity saved without one). `current` undefined: the session is not
 * known.
 */
export function sessionVerdict(
  owner: string | null,
  tenant: string | null | undefined,
  current: SessionStamp | undefined,
): OwnerVerdict {
  const verdict = ownerVerdict(owner, current?.userId);
  if (verdict !== "send" || current === undefined || owner !== current.userId) return verdict;
  // A stored identity saved without a tenant names the user only.
  if (current.tenantId === undefined) return "send";
  return tenant === undefined || tenant === current.tenantId ? "send" : "hold";
}

/** The error code the server answers with when a request's `expect`
 *  names another session than the request's. */
export const SESSION_CHANGED = "SESSION_CHANGED";

/** Whether `err` is the server's `409 SESSION_CHANGED`. */
export function isSessionChanged(err: unknown): boolean {
  const e = err as { status?: unknown; code?: unknown } | null;
  return e?.status === 409 && e.code === SESSION_CHANGED;
}

/** Whether an upload error is worth trying again later: no network, a
 *  server error, a timeout, or a rate limit. Anything else (the type or
 *  size was refused, a policy) is the server's answer. */
export function isTransientUploadError(err: unknown): boolean {
  const status = (err as { status?: unknown })?.status;
  if (typeof status !== "number") return true;
  // 401: the session lapsed; the upload waits for the next sign-in.
  return status >= 500 || status === 401 || status === 408 || status === 429;
}

/** One queued upload as the outbox shows it. */
export function uploadOutboxItem(r: QueuedUpload): OutboxItem {
  const data: Record<string, unknown> = {
    field: r.attach.field,
    filename: r.filename,
    contentType: r.contentType,
    size: r.size,
  };
  if (r.attach.urlField) data.urlField = r.attach.urlField;
  const item: OutboxItem = {
    id: r.localId,
    entity: r.attach.entity,
    rowId: r.attach.id,
    kind: "upload",
    data,
    createdAt: r.createdAt,
  };
  if (r.status === "failed") {
    if (r.error !== undefined) item.error = r.error;
    if (r.errorCode !== undefined) item.errorCode = r.errorCode;
  }
  return item;
}

export function newUploadId(): string {
  return `upl_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
}

/** What `queueUpload` returns. */
export interface QueuedUploadHandle {
  localId: string;
  /** `local:<localId>`: the value the record's field holds until the
   *  upload finishes. */
  ref: string;
  /** An object URL of the file, to show it at once. Null where the
   *  platform has no `URL.createObjectURL`. */
  localUrl: string | null;
  /** Resolves with the uploaded file once it is attached; rejects with an
   *  `UploadRejectedError` when the server refuses it or another user is
   *  signed in. A page that reloads loses this promise, not the upload. */
  done: Promise<UploadedFile>;
}

/** Why a queued upload was not sent. `code` is the server's error code
 *  (`FILE_TOO_LARGE`, `POLICY_DENIED`, ...), or `DISCARDED` when another
 *  user is signed in. */
export class UploadRejectedError extends Error {
  readonly code: string;
  readonly localId: string;
  constructor(message: string, code: string, localId: string) {
    super(message);
    this.name = "UploadRejectedError";
    this.code = code;
    this.localId = localId;
  }
}

/** What the upload manager needs from the sync engine. */
export interface UploadManagerHost {
  transport(): TransportConfig;
  /** The session read from the server with the current token, or
   *  `undefined` while it is not known (no answer yet this run, or a token
   *  change in flight). Uploads are sent and attached only in it. */
  currentSession(): SessionStamp | undefined;
  /** The session a new upload is stamped with (the engine's write
   *  stamp); `undefined` = not known yet. */
  stamp(): SessionStamp | undefined;
  /** The server answered `409 SESSION_CHANGED`: read the session again.
   *  The upload is tried again with the session the read finds. */
  sessionChanged(): void;
  /** Only the leader tab uploads. */
  isLeader(): boolean;
  isRunning(): boolean;
  /** Queue an ordinary write that sets fields on a record, with the
   *  upload's stamp (`undefined`: pending, stamped like any write made
   *  before the session was known).
   *  Resolves once the write is in the queue the leader pushes from (a
   *  follower forwards it), not when it is pushed. */
  update(
    entity: string,
    id: string,
    patch: Record<string, unknown>,
    stamp: SessionStamp | undefined,
  ): Promise<void>;
  /** The outbox changed. */
  changed(): void;
  /** Tell other tabs to reload the queue. */
  broadcast(): void;
  /** Run `fn` after `ms` unless the engine stops. */
  later(ms: number, fn: () => void): void;
}

/**
 * The offline upload queue: storage, the one-at-a-time upload loop, the
 * owner and tenant rule, the size limit, and the outbox entries.
 */
export class UploadManager {
  private store: UploadStore = new MemoryUploadStore();
  private records = new Map<string, QueuedUpload>();
  private objectUrls = new Map<string, string>();
  private waiters = new Map<
    string,
    Array<{ resolve: (f: UploadedFile) => void; reject: (e: UploadRejectedError) => void }>
  >();
  private running = false;
  /** `process` was called while a pass ran: run another after it. */
  private processAgain = false;
  private failureCount = 0;
  private retryScheduled = false;
  /** `409 SESSION_CHANGED` answers in a row (`onSessionChanged`). */
  private sessionRefusals = 0;
  /** Until this time (ms) uploads wait out the backoff after repeated
   *  refusals. A time, not a flag: a stopped engine drops the timer. */
  private sessionBackoffUntil = 0;
  private _version = 0;
  /** Uploads made before this tab knew the session, during their first
   *  save. `sessionLearned` stamps them. */
  private saving = new Set<QueuedUpload>();

  constructor(
    private readonly host: UploadManagerHost,
    private readonly maxBytes: number = DEFAULT_MAX_QUEUED_UPLOAD_BYTES,
  ) {}

  /** Bumped on every change to the queue. */
  version(): number {
    return this._version;
  }

  private changed(): void {
    this._version += 1;
    this.host.changed();
  }

  /** Swap in persistent storage and load what it holds. */
  async attachStore(store: UploadStore): Promise<void> {
    this.store = store;
    await this.reload();
  }

  /** Re-read the queue from storage (another tab changed it). */
  async reload(): Promise<void> {
    let rows: QueuedUpload[];
    try {
      rows = await this.store.list();
    } catch (err) {
      console.warn("[sync] upload queue load failed:", err);
      return;
    }
    const next = new Map(rows.map((r) => [r.localId, r]));
    for (const id of this.records.keys()) {
      if (!next.has(id)) this.revoke(id);
    }
    this.records = next;
    this.changed();
  }

  /** Queued uploads, oldest first. */
  list(): QueuedUpload[] {
    return Array.from(this.records.values()).sort((a, b) => a.createdAt - b.createdAt);
  }

  get(localId: string): QueuedUpload | undefined {
    return this.records.get(localId);
  }

  /** Bytes waiting on the device. */
  queuedBytes(): number {
    let total = 0;
    for (const r of this.records.values()) total += r.size;
    return total;
  }

  async enqueue(
    blob: Blob,
    opts: {
      attach: UploadAttachTarget;
      filename?: string;
      contentType?: string;
      visibility?: FileVisibility;
    },
  ): Promise<QueuedUploadHandle> {
    const { attach } = opts;
    if (!attach || !attach.entity || !attach.id || !attach.field) {
      throw new Error("queueUpload: attach needs entity, id and field");
    }
    const queued = this.queuedBytes();
    if (queued + blob.size > this.maxBytes) {
      throw new UploadQueueFullError(this.maxBytes, queued, blob.size);
    }
    const stamp = this.host.stamp();
    const localId = newUploadId();
    const name =
      opts.filename ??
      (typeof File !== "undefined" && blob instanceof File ? blob.name : undefined) ??
      "upload";
    const record: QueuedUpload = {
      localId,
      blob,
      filename: name,
      contentType: opts.contentType ?? (blob.type || "application/octet-stream"),
      size: blob.size,
      visibility: opts.visibility ?? "private",
      owner: stamp?.userId ?? null,
      ...(stamp?.tenantId !== undefined ? { tenant: stamp.tenantId } : {}),
      attach: { ...attach },
      createdAt: Date.now(),
      status: "pending",
    };
    if (stamp === undefined) record.ownerPending = true;
    // Stored before the call returns: a page closed right after this keeps
    // the file.
    if (record.ownerPending) this.saving.add(record);
    try {
      await this.store.put(record);
      // The tab learned its first session during the save, and the
      // upload took it: store the stamp.
      if (record.ownerPending !== true && stamp === undefined) {
        const stored = await this.store.claimOwner(localId, {
          userId: record.owner,
          tenantId: record.tenant,
        });
        if (!stored) throw new Error("queueUpload: the upload was removed during its save");
        // Another tab can have stamped it first: the write takes the
        // stored stamp.
        if (stored.ownerPending) record.ownerPending = true;
        else {
          record.owner = stored.owner;
          if (stored.tenant !== undefined) record.tenant = stored.tenant;
          else delete record.tenant;
        }      }
    } catch (err) {
      await this.store.delete(localId).catch(() => {});
      throw err;
    } finally {
      this.saving.delete(record);
    }
    this.records.set(localId, record);
    const done = new Promise<UploadedFile>((resolve, reject) => {
      const list = this.waiters.get(localId) ?? [];
      list.push({ resolve, reject });
      this.waiters.set(localId, list);
    });
    // The caller may not await it; a rejection is still reported through
    // the outbox.
    done.catch(() => {});
    const ref = LOCAL_FILE_PREFIX + localId;
    const patch: Record<string, unknown> = { [attach.field]: ref };
    if (attach.urlField) patch[attach.urlField] = ref;
    // The `local:` write has the upload's stamp. The leader hears of the
    // upload after it has the write, so the write with the file id goes
    // after it.
    await this.host.update(attach.entity, attach.id, patch, this.stampOf(record));
    this.changed();
    this.host.broadcast();
    void this.process();
    return { localId, ref, localUrl: this.localUrl(localId), done };
  }

  /** This tab learned its first session. The uploads it made before
   *  then and is still saving were made in it. (Uploads already saved are
   *  stamped by the leader, in `process`.) */
  sessionLearned(stamp: SessionStamp): void {
    for (const record of this.saving) {
      if (!record.ownerPending) continue;
      record.owner = stamp.userId;
      if (stamp.tenantId !== undefined) record.tenant = stamp.tenantId;
      delete record.ownerPending;
    }
  }

  /** The stamp of `record`, or `undefined` while its owner is pending. */
  private stampOf(record: QueuedUpload): SessionStamp | undefined {
    if (record.ownerPending) return undefined;
    return { userId: record.owner, tenantId: record.tenant };
  }

  /** An object URL for a queued file, or null. */
  localUrl(localId: string): string | null {
    const cached = this.objectUrls.get(localId);
    if (cached) return cached;
    const record = this.records.get(localId);
    if (!record || typeof URL === "undefined" || typeof URL.createObjectURL !== "function") {
      return null;
    }
    const url = URL.createObjectURL(record.blob);
    this.objectUrls.set(localId, url);
    return url;
  }

  private revoke(localId: string): void {
    const url = this.objectUrls.get(localId);
    if (!url) return;
    this.objectUrls.delete(localId);
    // A page may still show the local copy until the record's real URL
    // renders; give it time.
    this.host.later(30_000, () => URL.revokeObjectURL(url));
  }

  private settle(localId: string, result: { file?: UploadedFile; error?: UploadRejectedError }): void {
    const list = this.waiters.get(localId);
    if (!list) return;
    this.waiters.delete(localId);
    for (const w of list) {
      if (result.file) w.resolve(result.file);
      else if (result.error) w.reject(result.error);
    }
  }

  private async remove(localId: string): Promise<void> {
    this.records.delete(localId);
    this.revoke(localId);
    await this.store.delete(localId);
  }

  /** Stamp the uploads whose owner is pending (made in a tab that did not
   *  know the session yet, in this run or an earlier one) with `stamp`, in
   *  the store. True when a record changed. */
  private async stampPending(stamp: SessionStamp): Promise<boolean> {
    let changed = false;
    for (const record of [...this.records.values()]) {
      if (!record.ownerPending) continue;
      let stored: QueuedUpload | null;
      try {
        stored = await this.store.claimOwner(record.localId, stamp);
      } catch (err) {
        // Tried again with backoff; the upload waits until then.
        console.warn("[sync] upload owner save failed:", err);
        this.scheduleRetry();
        continue;
      }
      if (!stored) {
        this.records.delete(record.localId);
        this.revoke(record.localId);
        changed = true;
        continue;
      }
      if (stored.ownerPending) continue;
      record.owner = stored.owner;
      if (stored.tenant !== undefined) record.tenant = stored.tenant;
      delete record.ownerPending;
      changed = true;
    }
    return changed;
  }

  /**
   * Upload every queued file the signed-in user made in the current
   * tenant, oldest first, one at a time. Stops at the first error that
   * says the network is down and tries again later (and on the next
   * reconnect). A file the server refuses is marked failed and not tried
   * again until `retry`.
   */
  async process(): Promise<void> {
    if (this.running) {
      this.processAgain = true;
      return;
    }
    if (!this.host.isLeader() || !this.host.isRunning()) return;
    this.running = true;
    let changed = false;
    try {
      // Pending uploads were made in a tab that did not know the session
      // yet. The tabs share the token, so they belong to the session read
      // with it.
      const stamp = this.host.currentSession();
      if (stamp !== undefined) changed = await this.stampPending(stamp);
      for (const record of this.list()) {
        if (!this.records.has(record.localId) || record.status !== "pending") continue;
        if (record.ownerPending) continue;
        const session = this.host.currentSession();
        const verdict = sessionVerdict(record.owner, record.tenant, session);
        if (verdict === "hold") continue;
        if (verdict === "discard") {
          await this.discard(record);
          changed = true;
          continue;
        }
        if (!record.uploaded) {
          if (Date.now() < this.sessionBackoffUntil) break;
          try {
            record.uploaded = await uploadBytes(this.host.transport(), record.blob, {
              filename: record.filename,
              contentType: record.contentType,
              visibility: record.visibility,
              // The server refuses the upload if its session for the
              // request is not this one.
              expect: { user_id: session!.userId, tenant_id: session!.tenantId ?? null },
            });
          } catch (err) {
            // The server's session is not the one this tab knows: read it
            // again, then decide by the upload's owner and tenant.
            if (isSessionChanged(err)) {
              this.onSessionChanged();
              break;
            }
            if (isTransientUploadError(err)) {
              this.scheduleRetry();
              break;
            }
            const code = (err as { code?: string }).code ?? "UPLOAD_REJECTED";
            const message = err instanceof Error ? err.message : String(err);
            record.status = "failed";
            record.error = message;
            record.errorCode = code;
            await this.store.put(record);
            changed = true;
            this.settle(record.localId, {
              error: new UploadRejectedError(message, code, record.localId),
            });
            continue;
          }
          this.failureCount = 0;
          this.sessionRefusals = 0;
          // Remember the confirmed file before attaching, so a restart
          // here attaches instead of uploading a second copy.
          await this.store.put(record);
        }
        // The session can change during the upload. The file id is
        // attached only in the upload's session, and with its stamp.
        const after = sessionVerdict(record.owner, record.tenant, this.host.currentSession());
        if (after === "hold") continue;
        if (after === "discard") {
          await this.discard(record);
          changed = true;
          continue;
        }
        const file = record.uploaded;
        const patch: Record<string, unknown> = { [record.attach.field]: file.id };
        if (record.attach.urlField) patch[record.attach.urlField] = file.url;
        void this.host.update(record.attach.entity, record.attach.id, patch, this.stampOf(record));
        await this.remove(record.localId);
        changed = true;
        this.settle(record.localId, { file });
      }
    } finally {
      this.running = false;
      if (changed) {
        this.changed();
        this.host.broadcast();
      }
      if (this.processAgain) {
        this.processAgain = false;
        void this.process();
      }
    }
  }

  /** Drop an upload of a user who is not signed in. */
  private async discard(record: QueuedUpload): Promise<void> {
    await this.remove(record.localId);
    const error = new UploadRejectedError(
      "The upload was discarded because the signed-in user changed.",
      "DISCARDED",
      record.localId,
    );
    console.warn(`[sync] ${error.message} (${record.filename})`);
    this.settle(record.localId, { error });
  }

  /** The server refused an upload with `409 SESSION_CHANGED`. The first
   *  refusal reads the session at once, and the answer runs `process`
   *  again. After a second refusal in a row uploads wait with backoff
   *  (1 s, 2 s, ... 30 s) before the session is read again, so a session
   *  read that keeps disagreeing with the server does not loop. */
  private onSessionChanged(): void {
    const attempt = this.sessionRefusals;
    this.sessionRefusals += 1;
    if (attempt === 0) {
      this.host.sessionChanged();
      this.scheduleRetry();
      return;
    }
    if (Date.now() < this.sessionBackoffUntil) return;
    const delay = Math.min(30_000, 1000 * 2 ** Math.min(attempt - 1, 5));
    this.sessionBackoffUntil = Date.now() + delay;
    this.host.later(delay, () => {
      this.host.sessionChanged();
      void this.process();
    });
  }

  private scheduleRetry(): void {
    if (this.retryScheduled) return;
    this.retryScheduled = true;
    const attempt = this.failureCount;
    this.failureCount += 1;
    const delay = Math.min(30_000, 1000 * 2 ** Math.min(attempt, 5));
    this.host.later(delay, () => {
      this.retryScheduled = false;
      void this.process();
    });
  }

  /** Queue a failed upload again. Throws `UploadRejectedError` with code
   *  `OWNER_MISMATCH` / `OWNER_UNKNOWN` as `retryWrite` does. */
  async retry(localId: string): Promise<void> {
    const record = this.records.get(localId);
    if (!record || record.status !== "failed") {
      throw new Error(`retryWrite: no failed upload with id ${localId}`);
    }
    // The session this tab knows: a follower has no token record. The
    // leader checks the session read with the current token before it
    // sends the upload.
    const current = this.host.stamp();
    if (current === undefined || record.ownerPending) {
      throw new UploadRejectedError(
        "This upload cannot be sent again: it is not known who is signed in.",
        "OWNER_UNKNOWN",
        localId,
      );
    }
    if (ownerVerdict(record.owner, current.userId) !== "send") {
      throw new UploadRejectedError(
        "This upload was made by another user and cannot be sent as the signed-in user.",
        "OWNER_MISMATCH",
        localId,
      );
    }
    if (sessionVerdict(record.owner, record.tenant, current) !== "send") {
      throw new UploadRejectedError(
        "This upload was made in another organization. Switch back to it to send the upload again.",
        "TENANT_MISMATCH",
        localId,
      );
    }
    record.status = "pending";
    delete record.error;
    delete record.errorCode;
    await this.store.put(record);
    this.changed();
    this.host.broadcast();
    await this.process();
  }

  /** Drop a failed upload and its bytes. False when there is no failed
   *  upload with that id. The record keeps its `local:` value. */
  dismiss(localId: string): boolean {
    const record = this.records.get(localId);
    if (!record || record.status !== "failed") return false;
    this.remove(localId)
      .catch((err) => console.warn("[sync] upload queue delete failed:", err))
      .finally(() => this.host.broadcast());
    this.changed();
    return true;
  }
}
