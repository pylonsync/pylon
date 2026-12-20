// ---------------------------------------------------------------------------
// Offline-safe write queue.
//
// Memory-only by default. When a persistence backend is attached
// (`attachPersistence`), every state transition writes through to
// disk and `hydrate()` restores pending/failed mutations on startup.
//
// The mutation id is reused as the server-side `op_id` for idempotent
// replay — a retry carrying the same id short-circuits on the server
// instead of re-applying.
// ---------------------------------------------------------------------------

import { advance, HIGHEST_TIME, LOWEST_TIME, nextDown, nextUp, queueOrder, validTime } from "./queue-order";
import type { ClientChange, Row } from "./types";

/**
 * Thrown by `SyncEngine.insert` / `update` / `delete` when the server
 * rejects the write (policy denial, validation, conflict). The optimistic
 * change is rolled back before the promise rejects.
 *
 * `code` is the server's error code when it sent one (`POLICY_DENIED`,
 * `VALIDATION_FAILED`, ...). `DISCARDED` means the write never reached the
 * server: an identity change dropped it from the queue.
 */
export class MutationRejectedError extends Error {
  readonly code: string;
  readonly opId: string;
  readonly entity: string;
  readonly rowId: string;
  readonly kind: "insert" | "update" | "delete";
  /** Authoritative server sequence on a `CONFLICT` rejection, when provided. */
  readonly serverSeq?: number;
  /** Authoritative projected server row on a `CONFLICT` rejection, when visible. */
  readonly serverRow?: Row | null;
  /** `true` when history could not be verified and a replica resync is required. */
  readonly resyncRequired?: boolean;

  constructor(
    message: string,
    opts: {
      code?: string;
      opId: string;
      entity: string;
      rowId: string;
      kind: "insert" | "update" | "delete";
      serverSeq?: number;
      serverRow?: Row | null;
      resyncRequired?: boolean;
    },
  ) {
    super(message);
    this.name = "MutationRejectedError";
    this.code = opts.code ?? "REJECTED";
    this.opId = opts.opId;
    this.entity = opts.entity;
    this.rowId = opts.rowId;
    this.kind = opts.kind;
    if (opts.serverSeq !== undefined) this.serverSeq = opts.serverSeq;
    if (opts.serverRow !== undefined) this.serverRow = opts.serverRow;
    if (opts.resyncRequired !== undefined) this.resyncRequired = opts.resyncRequired;
  }
}

export interface PendingMutation {
  id: string;
  change: ClientChange;
  status: "pending" | "applied" | "failed";
  error?: string;
  /** Server error code for a failed mutation, when the server sent one. */
  errorCode?: string;
  /** Authoritative server sequence on a `CONFLICT` rejection, when provided. */
  serverSeq?: number;
  /** Authoritative projected server row on a `CONFLICT` rejection, when visible. */
  serverRow?: Row | null;
  /** `true` when `CONFLICT` indicates history unavailable / resync needed. */
  resyncRequired?: boolean;
  /** `true` when `change.base_seq` was stamped automatically by `conflictDetection`
   *  (as opposed to an explicit per-call `opts.baseSeq`), so a predecessor op
   *  for the same row can advance it across consecutive push requests. */
  autoBaseSeq?: boolean;
  /** When the write was made, in ms since the epoch. Missing on writes
   *  queued by an older client; those sort first. */
  createdAt?: number;
  /** When the entry entered the queue, in ms since the epoch. A retry
   *  enters it again (its `createdAt` stays). The queue is kept in this
   *  order, in memory and when the stored queue is read; a write
   *  forwarded from another tab keeps the time it was queued there. */
  queuedAt?: number;
  /** User id the write was made as (`null` = anonymous). Persisted with
   *  the queue so a write is only ever pushed as the user who made it.
   *  `undefined` = unknown (queued by an older client). */
  owner?: string | null;
  /** The write was made before this run knew who is signed in (no
   *  resolved session and no saved identity). It is held until the first
   *  session resolves, which stamps `owner`. */
  ownerPending?: boolean;
  /** The row as this tab showed it before the write, for `update`/
   *  `delete`. Passed to `onConflict`. `null` = the row didn't exist
   *  before the mutation; `undefined` = not captured (inserts). */
  prevRow?: Row | null;
  /** The order in which the write reached the queue that stores it
   *  (see `MutationQueue.replacements`). Persisted with the queue. A
   *  follower's own numbers are local: the leader numbers a forwarded
   *  write again when it arrives. */
  writeOrder?: number;
  /** The fields of this update that later writes of the same row, made
   *  by the same owner, set when the server applied them while this write
   *  was queued. Persisted with the queue, so it holds after the later
   *  writes leave the queue. Writes still queued are not recorded here. */
  replacedFields?: string[];
  /** Op id of the applied later write that completed `replacedFields`
   *  (or a later insert or delete that replaces all of this write; see
   *  `OutboxItem.replacedBy`). Persisted with the queue. */
  replacedBy?: string;
}

/** One write as the outbox shows it. */
export interface OutboxItem {
  /** Op id. Pass it to `retryWrite` / `dismissWrite`. */
  id: string;
  entity: string;
  rowId: string;
  /** `"upload"` is a file from `queueUpload`; `entity`/`rowId` is the
   *  record it attaches to. */
  kind: "insert" | "update" | "delete" | "upload";
  /** The fields the write sets. Empty for a delete. For an upload:
   *  `field`, `urlField`, `filename`, `contentType`, `size`. */
  data: Row;
  /** When the write was made, in ms since the epoch (0 when unknown). */
  createdAt: number;
  /** The server's message, for a failed write. */
  error?: string;
  /** The server's error code (`POLICY_DENIED`, `VALIDATION_FAILED`, ...),
   *  for a failed write. */
  errorCode?: string;
  /** Authoritative server sequence on a `CONFLICT` failure, when provided. */
  serverSeq?: number;
  /** Authoritative server row on a `CONFLICT` failure, when visible to the current owner. */
  serverRow?: Row | null;
  /** `true` when `CONFLICT` requires a replica resync before retrying. */
  resyncRequired?: boolean;
  /**
   * Op id of a later write of the same row that replaces this write: a
   * retry of a replaced write would undo the later write. Only writes of
   * the same owner count, and only while they are queued or after the
   * server applied them:
   *
   * - A later update replaces an earlier update once later updates set
   *   every field the earlier one sends (in one write or in several).
   * - A later delete replaces every earlier write of the row.
   * - A later insert replaces an earlier insert or delete, not an update.
   * - An update never replaces an insert or a delete.
   *
   * "Later" is the order in which writes reach the queue that stores them
   * (the leader tab), not the device clock. A retried write is a new
   * write, later than the queued writes. A write that is discarded,
   * dismissed or wiped stops replacing at once. Every tab and every
   * reload computes the same value from the stored queue. Never set on
   * uploads.
   */
  replacedBy?: string;
}

/** Writes not yet on the server, and writes the server rejected. */
export interface Outbox {
  pending: OutboxItem[];
  failed: OutboxItem[];
}

export function toOutboxItem(
  m: PendingMutation,
  currentOwner?: string | null,
  replacements?: ReadonlyMap<string, string>,
): OutboxItem {
  const item: OutboxItem = {
    id: m.id,
    entity: m.change.entity,
    rowId: m.change.row_id,
    kind: m.change.kind,
    data: { ...(m.change.data ?? {}) },
    createdAt: m.createdAt ?? 0,
  };
  const replacedBy = replacements?.get(m.id);
  if (replacedBy !== undefined) item.replacedBy = replacedBy;
  if (m.status === "failed") {
    if (m.error !== undefined) item.error = m.error;
    if (m.errorCode !== undefined) item.errorCode = m.errorCode;
    if (m.serverSeq !== undefined) item.serverSeq = m.serverSeq;
    if (m.resyncRequired !== undefined) item.resyncRequired = m.resyncRequired;
    // SECURITY (CWE-200): only expose a conflict's authoritative `serverRow`
    // snapshot to the account that owned the failed write. If the user switches
    // accounts while failed entries remain in the queue, another account must
    // never read the prior account's row snapshot via `outbox()`.
    if (
      m.serverRow !== undefined &&
      m.owner !== undefined &&
      currentOwner !== undefined &&
      m.owner === currentOwner
    ) {
      item.serverRow = m.serverRow;
    }
  }
  return item;
}

/**
 * Optional persistence backend. The default IndexedDB persistence
 * layer supports incremental writes with `saveChanges`. Custom backends
 * can keep the full-snapshot `saveAll` contract.
 */
export interface MutationQueuePersistence {
  saveAll(mutations: PendingMutation[]): Promise<void>;
  loadAll(): Promise<PendingMutation[]>;
  /** Optional ordered, atomic delta write. Unchanged entries stay on disk. */
  saveChanges?(upserts: PendingMutation[], removedIds: string[]): Promise<void>;
  /**
   * True when `saveChanges` starts its write before it returns, and writes
   * land in the order the calls were made (IndexedDB: a readwrite
   * transaction opens in the calling task, and transactions on one store
   * run in creation order). The queue then saves each change at once, also
   * while an earlier save runs, so a page that closes during a save still
   * stores its latest writes. Without it, saves run one at a time.
   */
  readonly ordered?: boolean;
  /**
   * Optional, for storage that several tabs or processes share. Records
   * this backend as the stored queue's only writer and returns the stored
   * queue, in one atomic step. After another backend claims the queue,
   * `saveAll` and `saveChanges` must fail with `QueueWriterChangedError`
   * and write nothing. A backend without `claim` must have one writer.
   */
  claim?(): Promise<PendingMutation[]>;
}

/** A queue save found that another tab writes the stored queue now
 *  (see `MutationQueuePersistence.claim`). Nothing was written. */
export class QueueWriterChangedError extends Error {
  constructor() {
    super("Another tab writes the stored write queue now.");
    this.name = "QueueWriterChangedError";
  }
}

interface OutcomeWaiter {
  resolve: () => void;
  reject: (err: MutationRejectedError) => void;
}

export class MutationQueue {
  private queue = new Map<string, PendingMutation>();
  private persistence?: MutationQueuePersistence;
  /** Callers waiting for a mutation's outcome, by op id. Memory-only:
   *  a promise cannot outlive the page that created it. */
  private waiters = new Map<string, OutcomeWaiter[]>();
  /** Called after every change to what the queue holds or to a write's
   *  status. The engine turns it into a store notification so the outbox
   *  re-renders. */
  private changeListener: (() => void) | null = null;
  /** Bumped on every change; lets readers cache a snapshot. */
  private _version = 0;
  /** Called when a save finds that another tab writes the stored queue. */
  private storageLostListener: (() => void) | null = null;

  /**
   * The backend's stored queue: "unread" until `hydrate()` has read it,
   * "reading" during the read, "read" after. Saves run only once it is
   * "read" (a save before could replace stored entries this queue has not
   * seen), except a wipe's save, which reads the backend itself.
   */
  private storage: "unread" | "reading" | "read" = "unread";
  /** Ids whose stored copy may differ from memory: an upsert while the id
   *  is queued, a removal after. The value is the change count when the
   *  id was last marked. */
  private dirty = new Map<string, number>();
  private changeCount = 0;
  /** Ids this queue made while it wrote the stored queue that no save has
   *  written yet. Only this queue writes the stored queue, so storage
   *  cannot hold them, and removing one needs no record. */
  private local = new Set<string>();
  /** A wipe was asked for: the next save deletes every stored entry
   *  that is not queued. */
  private wipePending = false;
  /** Ids the last read or mirror of the stored queue returned. */
  private lastRead = new Set<string>();
  /** Outcomes another writer stored for writes pending here, keyed by
   *  the live entry, until the engine applies them: a save writes these
   *  in place of the pending copy, so storage keeps the outcome. An entry
   *  removed and queued again is a new object and gets none. */
  private storedOutcomes = new WeakMap<PendingMutation, PendingMutation>();
  /** The change count of the last wipe. */
  private wipeCount = 0;
  /** Set by a save that found more to write: the highest change count
   *  that save covered. */
  private coveredLimit = Infinity;
  /** Settles when the stored queue has been read and merged (or the read
   *  failed, or no storage came). `saved()` waits for it. */
  private hydrated: Promise<void> = Promise.resolve();
  private finishHydration: (() => void) | null = null;
  /** The running save loop. Saves run one at a time; changes made during
   *  one go in the next. */
  private saving: Promise<void> | null = null;
  /** Saves started at once on an ordered backend (`saveAtOnce`) that have
   *  not finished. */
  private savesAtOnce = new Set<Promise<void>>();
  /** Per dirty entry, the change count an unfinished save writes. A save
   *  started at once skips an entry an earlier one writes at the same
   *  count, so a burst of changes writes each entry once. */
  private writing = new Map<string, number>();
  /** A save at once is queued for the end of this task (see `scheduleSave`). */
  private atOnceQueued = false;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private saveFailures = 0;
  /** Set by `stop()`: no retries until `resume()`. Saves of changes
   *  already made still run. */
  private stopped = false;
  /** Counts `attachPersistence` calls. A save for an earlier backend does
   *  not change what the queue knows about the current one. */
  private attachment = 0;
  /** The highest change count covered by a finished save attempt that
   *  every earlier attempt finished before. */
  private attempted = 0;
  /** Save attempts in the order they started, until each one and every
   *  attempt before it has finished. Overlapping saves on an ordered
   *  backend can finish out of order: a later one that fails at once
   *  must not confirm the writes of an earlier one still running. */
  private attempts: Array<{ covered: number; done: boolean }> = [];
  /** `saved()` callers, each released once an attempt covers its count. */
  private saveWaiters: { count: number; resolve: () => void }[] = [];
  /** `savedElsewhere()` callers, by op id. */
  private remoteSaveWaiters = new Map<string, (() => void)[]>();
  /** The last queue time this queue gave out or read. */
  private lastQueuedAt = 0;
  /** The highest `writeOrder` this queue gave out or read. */
  private lastWriteOrder = 0;
  /** The last entry's place in queue order (`queueOrder`), or null: an
   *  entry after it is appended without a search. */
  private tail: QueuePlace | null = null;
  /** Ids `mirror()` added: entries another tab stored. A follower does
   *  not forward them (see `forwardable`). */
  private mirrored = new Set<string>();
  /** Copies the last read dropped because they were no longer stored
   *  (see `takeDroppedCopies`). */
  private droppedCopies: PendingMutation[] = [];
  /** A read of the stored queue failed this run. Later reads are skipped
   *  until a wipe saves (see `hydrate`). */
  private readFailed = false;
  /** Bumped when the engine starts again: a read from an earlier run
   *  does not count. Saves are not affected. */
  private readGeneration = 0;
  /** `storedAll()` callers. */
  private storedWaiters: { ids: string[]; resolve: (stored: boolean) => void }[] = [];

  /** Call `hydrate()` once at startup, before adding writes: with a
   *  backend that only takes full snapshots, a save before the read
   *  replaces what is stored. */
  constructor(persistence?: MutationQueuePersistence) {
    this.persistence = persistence;
    // The caller owns the order: writes before `hydrate()` save at once.
    if (persistence) this.storage = "read";
  }

  /** Set the one listener called after each queue change. */
  setChangeListener(listener: (() => void) | null): void {
    this.changeListener = listener;
  }

  /** Set the one listener called when a save finds that another tab
   *  writes the stored queue. The queue has detached its backend by then
   *  and keeps its entries in memory. */
  setStorageLostListener(listener: (() => void) | null): void {
    this.storageLostListener = listener;
  }

  /** Changes so far. Equal versions mean the same contents. */
  version(): number {
    return this._version;
  }

  private changed(): void {
    this._version += 1;
    this.changeListener?.();
  }

  /**
   * Attach a persistence backend after construction. The SyncEngine
   * swaps in IndexedDB-backed persistence once the DB has opened.
   * Public so it doesn't need a `// @ts-expect-error` to reach in
   * from the same package.
   */
  attachPersistence(persistence: MutationQueuePersistence): void {
    this.persistence = persistence;
    this.attachment += 1;
    this.holdSavesForStorage();
  }

  /**
   * Stop using the backend: another tab writes the stored queue now. The
   * queue keeps its entries in memory. Unsaved changes count as a failed
   * save (`saved()` callers are released). Resolves when a save already
   * running has finished.
   */
  detachPersistence(): Promise<void> {
    const saving = Promise.all([this.saving, ...this.savesAtOnce]).then(() => {});
    if (!this.persistence) return saving;
    this.persistence = undefined;
    this.attachment += 1;
    this.storage = "read";
    this.wipePending = false;
    // Outcomes from this backend's read; the next read finds its own.
    this.storedOutcomes = new WeakMap();
    this.lastRead = new Set();
    // The next writer may store any of these.
    this.local.clear();
    this.writing.clear();
    this.saveFailures = 0;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.finishHydration?.();
    this.finishHydration = null;
    if (!this.saving && this.savesAtOnce.size === 0) this.releaseWaiters(Infinity);
    this.resolveStored(false);
    return saving;
  }

  /**
   * Resolves `true` once the stored queue holds each of these entries as
   * queued here (or the entry left the queue and its removal is saved),
   * and any wipe asked for is done. Failed saves do not resolve it; the
   * retries do. Resolves `false` if the backend is detached first, or
   * the stored queue cannot be read.
   */
  storedAll(ids: string[]): Promise<boolean> {
    if (this.holdsStored(ids)) return Promise.resolve(true);
    if (!this.persistence) return Promise.resolve(false);
    // Unread, only a wipe saves.
    if (this.storage === "unread" && !this.wipePending) return Promise.resolve(false);
    return new Promise((resolve) => this.storedWaiters.push({ ids, resolve }));
  }

  /** A backend is attached and its stored queue has been read. */
  storageRead(): boolean {
    return this.persistence !== undefined && this.storage === "read";
  }

  /** A read of the stored queue failed this run and no wipe has saved
   *  since. The queue is kept in memory only. */
  storageUnreadable(): boolean {
    return this.readFailed;
  }

  /** The engine started again: the stored queue may be read. A read
   *  still running from the earlier run no longer counts. */
  resetReadFailure(): void {
    this.readFailed = false;
    this.readGeneration += 1;
  }

  private holdsStored(ids: string[]): boolean {
    if (!this.persistence || this.storage !== "read" || this.wipePending) return false;
    return ids.every((id) => !this.dirty.has(id));
  }

  private resolveStored(stored: boolean): void {
    const waiting = this.storedWaiters;
    this.storedWaiters = [];
    for (const w of waiting) w.resolve(stored);
  }

  private releaseStored(): void {
    const waiting = this.storedWaiters;
    this.storedWaiters = [];
    for (const w of waiting) {
      if (this.holdsStored(w.ids)) w.resolve(true);
      else this.storedWaiters.push(w);
    }
  }

  /**
   * Hold saves until the stored queue is read. The engine calls it at the
   * start of `start()`: a write made while the replica opens is saved
   * after `hydrate()`, and confirmed only then (`saved()`).
   */
  holdSavesForStorage(): void {
    if (this.storage !== "reading") this.storage = "unread";
    if (this.finishHydration) return;
    this.hydrated = new Promise((resolve) => {
      this.finishHydration = resolve;
    });
  }

  /** No storage came after `holdSavesForStorage()`: writes waiting on
   *  `saved()` are released. Saves stay held until a read succeeds. */
  releaseSaves(): void {
    this.finishHydration?.();
    this.finishHydration = null;
    // No storage: nothing will ever need these.
    if (!this.persistence) {
      this.dirty.clear();
      this.storedOutcomes = new WeakMap();
      this.wipePending = false;
    }
    if (!this.saving && this.savesAtOnce.size === 0) this.releaseWaiters(Infinity);
  }

  /**
   * Save the changes not on disk now, without waiting for a retry. The
   * engine calls it when the page hides or the app goes to the background:
   * the process can end before the retry.
   */
  saveNow(): void {
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.scheduleSave();
  }

  /** The engine stopped: cancel a pending retry and schedule none. */
  stop(): void {
    this.stopped = true;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
  }

  /** The engine started again: failed saves are retried. */
  resume(): void {
    this.stopped = false;
    // A save that failed while stopped is tried now.
    if (this.saveFailures > 0) this.scheduleSave();
  }

  /**
   * Load persisted queue state. Call once at startup, and when this queue
   * starts writing the stored queue. Returns the stored copies of entries
   * pending here that the stored queue records as applied or failed (the
   * tab that wrote it got the server's answer first). The entries here
   * stay pending; the caller settles them.
   */
  async hydrate(): Promise<PendingMutation[]> {
    const settled: PendingMutation[] = [];
    const persistence = this.persistence;
    if (!persistence) return settled;
    const attachment = this.attachment;
    const generation = this.readGeneration;
    this.droppedCopies = [];
    // This read is still the current one: same backend, same run.
    const current = () => this.attachment === attachment && this.readGeneration === generation;
    this.holdSavesForStorage();
    this.storage = "reading";
    try {
      // A restart reads what this queue's earlier saves wrote.
      if (this.saving) await this.saving;
      if (this.savesAtOnce.size > 0) await Promise.all(this.savesAtOnce);
      let loaded: PendingMutation[];
      try {
        // After a failed read, writes went out without the stored ones:
        // reading them now would send them after newer writes.
        if (this.readFailed) throw new Error("an earlier read of the stored queue failed");
        loaded = await (persistence.claim ? persistence.claim() : persistence.loadAll());
      } catch (err) {
        if (!this.readFailed) {
          console.warn("[sync] mutation-queue hydrate failed; queued writes stay in memory:", err);
        }
        if (current()) {
          this.readFailed = true;
          this.storage = "unread";
          // Unread, the stored queue takes only a wipe.
          if (!this.wipePending) this.resolveStored(false);
        }
        // A wipe's save reads the backend itself.
        this.scheduleSave();
        return settled;
      }
      // Detached during the read (another tab writes the stored queue),
      // or the engine started again.
      if (!current()) return settled;
      // The merged queue is in queue order (`queuedAt`), whatever order
      // the backend returns entries in. An entry stored without one (by
      // an older client) keeps its place after the stored entries before
      // it, and is saved with the time it gets. On equal times, stored
      // entries go first. An entry also queued here keeps its live
      // object: this queue's state is the newer one.
      const live = this.queue;
      const ordered = storedOrder(loaded);
      this.storedOutcomes = new WeakMap();
      const storedIds = new Set(ordered.map(({ entry }) => entry.id));
      this.lastRead = storedIds;
      const merged: Array<{ entry: PendingMutation; at: number }> = [];
      let latest = 0;
      for (const { entry: m, at } of ordered) {
        latest = Math.max(latest, at);
        const current = live.get(m.id);
        // Removed here while saves were held, or dropped by a wipe: the
        // next save deletes it.
        if (!current && (this.dirty.has(m.id) || this.wipePending)) continue;
        // Only another writer can have settled a write pending here.
        if (current?.status === "pending" && m.status !== "pending") {
          settled.push(m);
          this.storedOutcomes.set(current, m);
        }
        const entry = current ?? m;
        // The stored copy carries the storing tab's write order and the
        // applies it recorded; a live copy takes them.
        const joined = current !== undefined && joinStored(current, m);
        // A stored copy with no live entry is the one kept, so its
        // creation time is checked; a live entry's was checked when added.
        const cleaned = dropInvalidCreatedAt(m) && !current;
        if (m.queuedAt !== at || cleaned || joined) this.dirty.set(m.id, ++this.changeCount);
        entry.queuedAt = at;
        merged.push({ entry, at });
      }
      for (const [id, m] of live) {
        if (storedIds.has(id)) continue;
        // A copy of a stored entry that is gone: it was sent or wiped.
        if (this.mirrored.has(id)) {
          this.droppedCopies.push(m);
          continue;
        }
        merged.push({ entry: m, at: queueTime(m) });
        // Added before storage attached, or during the read.
        this.dirty.set(id, ++this.changeCount);
      }
      merged.sort((x, y) => queueOrder(x.at, x.entry.id, y.at, y.entry.id));
      this.queue = new Map(merged.map(({ entry }) => [entry.id, entry]));
      // This queue stores the queue now: entries without a stored write
      // order (an older client's, and this tab's own unstored writes) get
      // theirs.
      for (const m of this.numberWrites(storedIds)) {
        this.dirty.set(m.id, ++this.changeCount);
      }
      this.lastQueuedAt = Math.max(this.lastQueuedAt, latest);
      const last = merged.at(-1);
      this.tail = last ? { at: last.at, id: last.entry.id } : null;
      // Copies of stored entries are this queue's own entries now.
      this.mirrored.clear();
      this.storage = "read";
      this.scheduleSave();
      this.releaseStored();
      this.changed();
      return settled;
    } finally {
      if (current()) {
        this.finishHydration?.();
        this.finishHydration = null;
        // No save follows the read: release callers waiting for one.
        this.releaseWhenIdle();
      }
    }
  }

  /** Add a pending mutation. Returns the op_id used for server
   *  idempotency. If the change ALREADY carries an op_id (e.g., it
   *  was forwarded from another tab via multi-tab broadcast), reuse
   *  that id so the leader and follower agree on the identifier the
   *  server will dedupe against. Likewise we skip the add when an
   *  entry with the same op_id is already queued — a follower
   *  retrying its forward of the same op shouldn't double-queue on
   *  the leader. A forwarded write passes the `queuedAt` it got in its
   *  tab and goes in its place in queue order. */
  add(
    change: ClientChange,
    prevRow?: Row | null,
    owner?: string | null,
    ownerPending?: boolean,
    createdAt?: number,
    autoBaseSeq?: boolean,
    queuedAt?: number,
  ): string {
    const id =
      typeof change.op_id === "string" && change.op_id.length > 0
        ? change.op_id
        : newOpId();
    if (this.queue.has(id)) return id;
    const changeWithOp: ClientChange = { ...change, op_id: id };
    const entry: PendingMutation = {
      id,
      change: changeWithOp,
      status: "pending",
      prevRow,
      createdAt: validTime(createdAt) ?? Date.now(),
      queuedAt: validTime(queuedAt) ?? this.nextQueuedAt(),
      // A forwarded write is numbered here, on arrival.
      writeOrder: ++this.lastWriteOrder,
    };
    if (owner !== undefined) entry.owner = owner;
    if (ownerPending) entry.ownerPending = true;
    if (autoBaseSeq) entry.autoBaseSeq = true;
    this.enqueue(entry);
    if (this.persistence && id !== change.op_id) this.local.add(id);
    // Before the stored queue is read, an add needs no record: the read
    // saves the entries storage lacks. The change still counts, so
    // `saved()` waits for the save after the read.
    if (this.storage === "read") this.flush([entry]);
    else this.changeCount += 1;
    this.changed();
    return id;
  }

  /**
   * Hold entries another tab stored, without saving them: a follower
   * reads the stored queue once at start to show its writes. Entries this
   * queue holds keep their state.
   */
  mirror(entries: PendingMutation[]): void {
    this.lastRead = new Set(entries.map((m) => m.id));
    let added = false;
    let moved = false;
    for (const { entry, at } of storedOrder(entries)) {
      const held = this.queue.get(entry.id);
      if (held) {
        // A held entry takes the stored time, write order and recorded
        // applies, as a read does.
        if (held.queuedAt !== at) {
          held.queuedAt = at;
          moved = true;
        }
        const order = held.writeOrder;
        joinStored(held, entry);
        if (held.writeOrder !== order) moved = true;
        continue;
      }
      const copy = { ...entry, queuedAt: at };
      dropInvalidCreatedAt(copy);
      dropLegacyReplacements(copy);
      // Sorted once below, as a read does.
      this.queue.set(copy.id, copy);
      this.mirrored.add(entry.id);
      added = true;
    }
    if (added || moved) this.reorder();
    // In memory only: a follower does not save another tab's entries, and
    // its own entries are numbered again by the tab that stores them.
    const renumbered = this.numberWrites(this.lastRead).length > 0;
    if (added || moved || renumbered) this.changed();
  }

  /**
   * Give write orders to the entries that need one, the same way in every
   * tab that reads the same stored queue:
   *
   * - A stored entry without one (an older client's) goes before every
   *   numbered entry, in queue order.
   * - An entry that is not stored (`stored` lacks it: this tab's own
   *   write) goes after every stored entry, in queue order.
   *
   * Returns the entries it changed.
   */
  private numberWrites(stored: ReadonlySet<string>): PendingMutation[] {
    const entries = [...this.queue.values()];
    const storedEntries = entries.filter((m) => stored.has(m.id));
    const legacy = storedEntries.filter((m) => m.writeOrder === undefined);
    let lowest = 1;
    let high = 0;
    for (const m of storedEntries) {
      if (m.writeOrder === undefined) continue;
      lowest = Math.min(lowest, m.writeOrder);
      high = Math.max(high, m.writeOrder);
    }
    const changed: PendingMutation[] = [];
    let low = lowest - legacy.length;
    for (const m of legacy) {
      dropLegacyReplacements(m);
      m.writeOrder = low++;
      changed.push(m);
    }
    for (const m of entries) {
      if (stored.has(m.id)) continue;
      if (m.writeOrder === undefined || m.writeOrder <= high) {
        m.writeOrder = high + 1;
        changed.push(m);
      }
      high = m.writeOrder;
    }
    this.lastWriteOrder = Math.max(this.lastWriteOrder, high);
    return changed;
  }

  /**
   * For each queued write that is not applied and that a later write
   * replaces, the op id of that write (see `OutboxItem.replacedBy` for
   * the rule). Computed from the queue, one row at a time.
   */
  replacements(): Map<string, string> {
    const result = new Map<string, string>();
    for (const list of rowsOf(this.queue.values()).values()) {
      if (list.length < 2 && list[0]?.replacedBy === undefined) continue;
      list.sort(byWriteOrder);
      for (let i = 0; i < list.length; i++) {
        const by = replacedIn(list, i);
        if (by !== undefined) result.set(list[i]!.id, by);
      }
    }
    return result;
  }

  /** Sort the queue again after entries' queue times changed. */
  private reorder(): void {
    const entries = [...this.queue.values()].sort((a, b) => queueOrder(queueTime(a), a.id, queueTime(b), b.id));
    this.queue = new Map(entries.map((m) => [m.id, m]));
    const last = entries.at(-1);
    this.tail = last ? { at: queueTime(last), id: last.id } : null;
    if (last) this.lastQueuedAt = Math.max(this.lastQueuedAt, queueTime(last));
  }

  /** Put an entry in its place in queue order (`queueOrder`). */
  private enqueue(entry: PendingMutation): void {
    const at = queueTime(entry);
    this.lastQueuedAt = Math.max(this.lastQueuedAt, at);
    const tail = this.tail;
    const index =
      tail === null || queueOrder(at, entry.id, tail.at, tail.id) > 0
        ? -1
        : [...this.queue.values()].findIndex((m) => queueOrder(queueTime(m), m.id, at, entry.id) > 0);
    if (index === -1) {
      this.queue.set(entry.id, entry);
      this.tail = { at, id: entry.id };
      return;
    }
    const entries = [...this.queue.values()];
    entries.splice(index, 0, entry);
    this.queue = new Map(entries.map((m) => [m.id, m]));
  }

  /** Queue time for an entry added here: later than every queue time
   *  this queue gave out or read, so the stored queue reads back in the
   *  order it was written, also when the clock moved back. 1 µs apart.
   *  No higher than the highest valid time, which a read keeps: entries
   *  that reach it go in op id order. */
  private nextQueuedAt(): number {
    this.lastQueuedAt = Math.min(Math.max(Date.now(), advance(this.lastQueuedAt)), HIGHEST_TIME);
    return this.lastQueuedAt;
  }



  /** Pending entries a follower forwards to the leader: those it made,
   *  not the ones it copied from the stored queue, which the leader reads
   *  itself (or, when it cannot read them, leaves for the next run). */
  forwardable(entries: PendingMutation[] = this.pending()): PendingMutation[] {
    return entries.filter((m) => !this.mirrored.has(m.id));
  }

  /** The copies the last read dropped because another tab had sent or
   *  wiped them. Each call returns them once. */
  takeDroppedCopies(): PendingMutation[] {
    const dropped = this.droppedCopies;
    this.droppedCopies = [];
    return dropped;
  }

  /** `mirror()` added this entry: another tab stored it. */
  /** The entry came from the stored queue: the last read or mirror
   *  returned it, or it is a mirrored copy. */
  fromStoredQueue(id: string): boolean {
    return this.lastRead.has(id) || this.mirrored.has(id);
  }

    isMirrored(id: string): boolean {
    return this.mirrored.has(id);
  }

  pending(): PendingMutation[] {
    const pending: PendingMutation[] = [];
    for (const mutation of this.queue.values()) {
      if (mutation.status === "pending") pending.push(mutation);
    }
    return pending;
  }

  /** Writes the server rejected, oldest first. They stay until the user
   *  retries or dismisses them. */
  failed(): PendingMutation[] {
    return byCreatedAt(Array.from(this.queue.values()).filter((m) => m.status === "failed"));
  }

  /**
   * Queue a failed write again under a new op id, with `data` (when
   * given) merged over the original change's fields. The failed entry is
   * removed in the same persistence write, so a reload never sees both.
   * The new write keeps the original's owner and `createdAt`. `prevRow`
   * is the row before the caller re-applied the write locally, passed to
   * `onConflict` if the server rejects it again. Returns the new op id.
   *
   * The server forgets a rejected op id (it never applied it), so the new
   * id cannot be applied alongside the old one.
   */
  retry(
    id: string,
    data: Row | undefined,
    prevRow: Row | null | undefined,
    baseSeq?: number | null,
    baseEpoch?: string | null,
    autoBaseSeq?: boolean,
    owner?: string | null,
  ): string {
    const m = this.queue.get(id);
    if (!m || m.status !== "failed") {
      throw new Error(`no failed write with id ${id}`);
    }
    const newId = newOpId();
    const change: ClientChange = { ...m.change, op_id: newId };
    if (baseSeq === null) {
      delete change.base_seq;
      delete change.base_epoch;
    } else if (baseSeq !== undefined) {
      change.base_seq = baseSeq;
      if (baseEpoch === null) {
        delete change.base_epoch;
      } else if (baseEpoch !== undefined) {
        change.base_epoch = baseEpoch;
      }
    }
    if (data !== undefined && m.change.kind !== "delete") {
      change.data = { ...(m.change.data ?? {}), ...data };
      if (m.change.kind === "insert") change.data.id = m.change.row_id;
    }
    const entry: PendingMutation = {
      id: newId,
      change,
      status: "pending",
      prevRow,
      createdAt: m.createdAt,
      queuedAt: this.nextQueuedAt(),
      writeOrder: ++this.lastWriteOrder,
    };
    // The replacement is the signed-in user's write (a guest's write
    // retried after sign-in becomes the account's).
    const nextOwner = owner !== undefined ? owner : m.owner;
    if (nextOwner !== undefined) entry.owner = nextOwner;
    if (autoBaseSeq) entry.autoBaseSeq = true;
    this.queue.delete(id);
    this.enqueue(entry);
    if (this.persistence) this.local.add(newId);
    this.flush([entry], [id]);
    this.changed();
    return newId;
  }

  /**
   * Advance automatically-stamped `base_seq` watermarks on still-pending
   * same-row edits when a predecessor op (or composed chain of dependent ops)
   * for the same `(entity, row_id)` just committed in an earlier push request.
   * Explicit per-call `baseSeq` ops (`!autoBaseSeq`) are never modified.
   */
  advanceAutoBaseSeq(
    entity: string,
    rowId: string,
    predecessorOrigBases: number | ReadonlySet<number> | undefined,
    appliedSeq: number,
    predecessorWasInsert: boolean,
    skipOpIds?: ReadonlySet<string>,
  ): void {
    const updated: PendingMutation[] = [];
    for (const m of this.queue.values()) {
      if (m.status !== "pending" || !m.autoBaseSeq) continue;
      if (skipOpIds && skipOpIds.has(m.id)) continue;
      // A copy held from an unread stored queue keeps the base it was made on.
      if (this.mirrored.has(m.id)) continue;
      if (m.change.entity !== entity || m.change.row_id !== rowId) continue;
      if (m.change.kind === "insert") continue;
      const curBase = m.change.base_seq;
      if (curBase === undefined || appliedSeq <= curBase) continue;
      const matchesPredecessor =
        predecessorWasInsert ||
        (typeof predecessorOrigBases === "number"
          ? curBase === predecessorOrigBases
          : predecessorOrigBases !== undefined && predecessorOrigBases.has(curBase));
      if (!matchesPredecessor) continue;
      m.change = { ...m.change, base_seq: appliedSeq };
      updated.push(m);
    }
    if (updated.length > 0) {
      this.flush(updated);
      this.changed();
    }
  }

  /** Drop a failed write after the user has seen it. Returns false when
   *  there is no failed write with that id (pending writes cannot be
   *  dismissed: they may already be on the server). */
  dismiss(id: string): boolean {
    const m = this.queue.get(id);
    if (!m || m.status !== "failed") return false;
    this.queue.delete(id);
    this.flush([], [id]);
    this.changed();
    return true;
  }

  /** Look up a queued mutation by op id (any status). */
  get(id: string): PendingMutation | undefined {
    return this.queue.get(id);
  }

  /**
   * Resolve once the server applies the mutation or the mutation is
   * queued behind a transient failure (`settleQueued`); reject with a
   * `MutationRejectedError` once the server rejects it. Settles at once
   * when the mutation already reached a terminal state.
   */
  waitForOutcome(id: string): Promise<void> {
    const m = this.get(id);
    if (m?.status === "applied") return Promise.resolve();
    if (m?.status === "failed") return Promise.reject(rejectionFor(m));
    return new Promise<void>((resolve, reject) => {
      const list = this.waiters.get(id) ?? [];
      list.push({ resolve, reject });
      this.waiters.set(id, list);
    });
  }

  /** Resolve the waiters of a mutation that stays queued after a
   *  transient push failure (offline, 5xx). The mutation stays pending
   *  and is retried; a later rejection shows up as `status: "failed"`. */
  settleQueued(id: string): void {
    this.resolveWaiters(id);
  }

  markApplied(id: string): void {
    this.markAppliedMany([id]);
  }

  /** Persist one response batch once, then settle each caller. */
  markAppliedMany(ids: string[]): void {
    const changed: PendingMutation[] = [];
    const applied: PendingMutation[] = [];
    for (const id of new Set(ids)) {
      const m = this.queue.get(id);
      if (m && m.status !== "applied") {
        m.status = "applied";
        changed.push(m);
        applied.push(m);
      }
    }
    // What an applied write replaces of the earlier writes of its row is
    // saved with the apply: it holds after the write leaves the queue.
    if (applied.length > 0) {
      const rows = rowsOf(this.queue.values());
      const touched = new Set<PendingMutation>();
      for (const later of applied) {
        for (const earlier of rows.get(rowKey(later)) ?? []) {
          if (earlier.status === "applied" || byWriteOrder(earlier, later) >= 0) continue;
          if (recordApplied(earlier, later)) touched.add(earlier);
        }
      }
      changed.push(...touched);
    }
    if (changed.length > 0) {
      this.flush(changed);
      this.changed();
    }
    for (const id of ids) this.resolveWaiters(id);
    this.confirmSaved(ids);
  }

  markFailed(
    id: string,
    error: string,
    errorCode?: string,
    meta?: { serverSeq?: number; serverRow?: Row | null; resyncRequired?: boolean },
  ): void {
    const m = this.queue.get(id);
    if (m) {
      m.status = "failed";
      m.error = error;
      if (errorCode) m.errorCode = errorCode;
      if (meta?.serverSeq !== undefined) m.serverSeq = meta.serverSeq;
      if (meta?.serverRow !== undefined) m.serverRow = meta.serverRow;
      if (meta?.resyncRequired !== undefined) m.resyncRequired = meta.resyncRequired;
    }
    if (m) {
      this.flush([m]);
      this.changed();
    }
    this.confirmSaved([id]);
    const waiters = this.waiters.get(id);
    if (!waiters) return;
    this.waiters.delete(id);
    const err = m
      ? rejectionFor(m)
      : new MutationRejectedError(error, {
          code: errorCode,
          opId: id,
          entity: "",
          rowId: "",
          kind: "insert",
          serverSeq: meta?.serverSeq,
          serverRow: meta?.serverRow,
          resyncRequired: meta?.resyncRequired,
        });
    for (const w of waiters) w.reject(err);
  }

  private resolveWaiters(id: string): void {
    const waiters = this.waiters.get(id);
    if (!waiters) return;
    this.waiters.delete(id);
    for (const w of waiters) w.resolve();
  }

  /**
   * For a tab whose writes another tab saves (a multi-tab follower):
   * resolves once that tab confirms it saved the write
   * (`confirmSaved`), or once the write is no longer pending here.
   */
  savedElsewhere(id: string): Promise<void> {
    if (this.queue.get(id)?.status !== "pending") return Promise.resolve();
    return new Promise((resolve) => {
      const list = this.remoteSaveWaiters.get(id) ?? [];
      list.push(resolve);
      this.remoteSaveWaiters.set(id, list);
    });
  }

  /** Release `savedElsewhere` callers for these ids. */
  confirmSaved(ids: Iterable<string>): void {
    for (const id of ids) {
      const waiters = this.remoteSaveWaiters.get(id);
      if (!waiters) continue;
      this.remoteSaveWaiters.delete(id);
      for (const resolve of waiters) resolve();
    }
  }


  /**
   * Prune applied mutations. Failed mutations are KEPT so the UI can
   * surface them to the user and so retries are possible.
   */
  clear(): void {
    const removedIds: string[] = [];
    for (const [id, m] of this.queue) {
      if (m.status === "applied") {
        this.queue.delete(id);
            removedIds.push(id);
      }
    }
    if (removedIds.length > 0) {
      this.flush([], removedIds);
      this.changed();
    }
  }

  /** Stamp every write whose owner was pending with the user the resolved
   *  session names. Returns the ids of the writes it stamped. */
  stampPendingOwner(owner: string | null): string[] {
    return this.adoptOwners(
      [...this.queue.values()].filter((m) => m.ownerPending).map((m) => [m.id, owner]),
    );
  }

  /** Give each write in `owners` whose owner is pending that owner. The
   *  leader tab sends these for writes this tab forwarded. Returns the ids
   *  of the writes it changed. */
  adoptOwners(owners: Iterable<[string, string | null]>): string[] {
    const changed: PendingMutation[] = [];
    for (const [id, owner] of owners) {
      const m = this.queue.get(id);
      if (!m?.ownerPending) continue;
      m.owner = owner;
      delete m.ownerPending;
      changed.push(m);
    }
    if (changed.length > 0) {
      this.flush(changed);
      // Owners decide which writes replace which (`replacements`).
      this.changed();
    }
    return changed.map((m) => m.id);
  }

  /** Drop one mutation that must never be pushed (it belongs to another
   *  identity) and reject its waiters with code `DISCARDED`. Does not
   *  touch the local store. */
  discard(id: string): void {
    const m = this.get(id);
    this.queue.delete(id);
    this.flush([], [id]);
    if (m) this.changed();
    this.confirmSaved([id]);
    const waiters = this.waiters.get(id);
    if (!waiters) return;
    this.waiters.delete(id);
    const err = new MutationRejectedError(
      "The write was discarded because the signed-in identity changed.",
      {
        code: "DISCARDED",
        opId: id,
        entity: m?.change.entity ?? "",
        rowId: m?.change.row_id ?? "",
        kind: m?.change.kind ?? "insert",
      },
    );
    for (const w of waiters) w.reject(err);
  }

  /** Remove a specific mutation by id. Used by the UI after user
   *  ack of failures. */
  remove(id: string): void {
    if (!this.queue.delete(id)) return;
    this.flush([], [id]);
    this.changed();
    this.confirmSaved([id]);
  }

  /**
   * Drop EVERY mutation — pending, failed, and applied — then flush the
   * empty queue to disk. Used by the engine's identity-flip reset
   * (`resetReplica({ wipeMutations: true })`): the queued offline writes
   * belong to the OUTGOING identity, and replaying them under the new
   * session would attribute one user's writes to another (or get
   * policy-rejected on the server). Distinct from `clear()`, which only
   * prunes already-applied entries and deliberately PRESERVES pending +
   * failed writes — the 410-RESYNC same-user path relies on that so
   * offline writes survive a snapshot refresh.
   *
   * `keep`: op ids of this queue's own entries that stay (a tenant change
   * keeps the writes made for the new tenant). Stored entries this queue
   * never read go in any case.
   */
  clearAll(keep: ReadonlySet<string> = new Set()): void {
    const dropped = new Map<string, PendingMutation>();
    const kept: PendingMutation[] = [];
    for (const m of this.queue.values()) {
      if (keep.has(m.id) && !this.mirrored.has(m.id)) kept.push(m);
      else dropped.set(m.id, m);
    }
    this.queue = new Map(kept.map((m) => [m.id, m]));
    const last = kept.at(-1);
    this.tail = last ? { at: queueTime(last), id: last.id } : null;
    this.mirrored.clear();
    // Stored entries go too, including ones this queue never read. A
    // write made after the wipe is queued, and a wipe keeps queued
    // entries. Without storage, and none coming, there is nothing to
    // wipe: another tab writes the stored queue.
    if (this.persistence || this.finishHydration) this.wipePending = true;
    this.markDirty(dropped.keys());
    // Its own change, so `saved()` waits for the wipe's save.
    this.wipeCount = ++this.changeCount;
    this.scheduleSave();
    if (dropped.size > 0) this.changed();
    // Nobody will push these writes any more. Reject their waiters so a
    // caller awaiting the outcome does not hang.
    this.confirmSaved(dropped.keys());
    for (const m of dropped.values()) {
      const waiters = this.waiters.get(m.id);
      if (!waiters) continue;
      this.waiters.delete(m.id);
      const err = new MutationRejectedError(
        "The write was discarded because the signed-in identity changed.",
        {
          code: "DISCARDED",
          opId: m.id,
          entity: m.change.entity,
          rowId: m.change.row_id,
          kind: m.change.kind,
        },
      );
      for (const w of waiters) w.reject(err);
    }
  }

  /**
   * Resolves once the changes made so far are saved, or a save of them
   * failed (the writes stay queued in memory and the save is retried).
   * Waits for the stored queue's read first. The engine awaits it before
   * it confirms a write.
   */
  saved(): Promise<void> {
    return this.hydrated.then(() => {
      const count = this.changeCount;
      if (count <= this.attempted) return;
      // A read started since `saved()` was called (`hydrate`) saves these
      // changes after it: wait for that save.
      const reading = this.finishHydration !== null;
      if (!reading && !this.saving && this.savesAtOnce.size === 0 && !this.atOnceQueued) return;
      return new Promise<void>((resolve) => this.saveWaiters.push({ count, resolve }));
    });
  }

  /** Record changed and removed entries, and save them. */
  private flush(upserts: PendingMutation[] = [], removedIds: string[] = []): void {
    this.markDirty(upserts.map((m) => m.id));
    this.markDirty(removedIds);
    this.scheduleSave();
  }

  private markDirty(ids: Iterable<string>): void {
    // No storage, and none coming (`holdSavesForStorage` waits for one).
    const noStorage = !this.persistence && !this.finishHydration;
    for (const id of ids) {
      const queued = this.queue.has(id);
      if (!queued && this.local.delete(id)) this.dirty.delete(id);
      // Without storage a removal needs no record. A change to a queued
      // entry keeps one, for a backend attached later.
      else if (!queued && noStorage) this.dirty.delete(id);
      else this.dirty.set(id, ++this.changeCount);
    }
  }

  private canSave(): boolean {
    if (!this.persistence) return false;
    if (this.storage === "read") return this.dirty.size > 0 || this.wipePending;
    return this.storage === "unread" && this.wipePending;
  }

  private scheduleSave(): void {
    if (!this.canSave()) {
      // Nothing left to write (an entry left the queue before its save
      // started): release the callers this makes whole.
      this.releaseStored();
      this.releaseWhenIdle();
      return;
    }
    if (this.canSaveAtOnce()) {
      // The changes made in one task (a loop of adds, one event handler)
      // share a save. The microtask runs before the task ends, also in a
      // `pagehide` handler, so the write opens before the page can close.
      if (this.atOnceQueued) return;
      this.atOnceQueued = true;
      queueMicrotask(() => {
        this.atOnceQueued = false;
        if (this.canSave() && this.canSaveAtOnce()) this.saveAtOnce();
        else this.scheduleSave();
      });
      return;
    }
    if (this.saving) return;
    this.saving = this.runSaves();
  }

  /** An ordered backend, a read queue and no wipe: a change needs no
   *  earlier save to finish (see `MutationQueuePersistence.ordered`). A
   *  wipe reads the backend first, so it and the changes after it run
   *  one at a time in `runSaves`. */
  private canSaveAtOnce(): boolean {
    const p = this.persistence;
    return !!p?.ordered && !!p.saveChanges && this.storage === "read" && !this.wipePending && !this.saving;
  }

  /** Start one save of every dirty entry now. Its write opens before this
   *  returns, so it is ordered after every earlier save's write. */
  private saveAtOnce(): void {
    const persistence = this.persistence!;
    const attachment = this.attachment;
    const covered = this.changeCount;
    const batch = new Map<string, number>();
    for (const [id, count] of this.dirty) {
      if (this.writing.get(id) !== count) batch.set(id, count);
    }
    // Every dirty entry is in an unfinished save at its current count.
    if (batch.size === 0) return;
    for (const [id, count] of batch) this.writing.set(id, count);
    const attempt = this.startAttempt();
    const save: Promise<void> = this.saveOnce(persistence, attachment, batch).then((ok) => {
      this.savesAtOnce.delete(save);
      // Done with these entries. After a failure they stay dirty, and the
      // next save writes them again.
      for (const [id, count] of batch) {
        if (this.writing.get(id) === count) this.writing.delete(id);
      }
      this.finishAttempt(attempt, covered);
      // A failed save leaves its entries dirty. A later change saves them
      // with it; the retry covers the case with no later change.
      if (!ok) this.scheduleRetry();
      this.releaseWhenIdle();
    });
    this.savesAtOnce.add(save);
  }

  /** Save until nothing is left or the backend changes. After a failure,
   *  changes made during the failed attempt are tried at once; the rest
   *  wait for the retry. */
  private async runSaves(): Promise<void> {
    const persistence = this.persistence!;
    const attachment = this.attachment;
    try {
      while (this.attachment === attachment && this.canSave()) {
        const covered = this.changeCount;
        const attempt = this.startAttempt();
        const ok = await this.saveOnce(persistence, attachment);
        // A wipe's first save covers changes up to the wipe; later ones
        // go in the save after it (see `saveOnce`).
        const reached = Math.min(covered, this.coveredLimit);
        this.coveredLimit = Infinity;
        this.finishAttempt(attempt, reached);
        // Changes made during a failed attempt are tried at once, unless
        // the engine stopped: a newer engine may own the storage now.
        if (!ok && (this.stopped || this.changeCount === covered)) {
          this.scheduleRetry();
          return;
        }
      }
    } finally {
      this.saving = null;
      this.releaseWhenIdle();
    }
  }

  /** No save runs or is queued: release every `saved()` caller. A pending
   *  read starts the next save, so its callers keep waiting. Otherwise
   *  nothing more is attempted until a change or a retry. */
  private releaseWhenIdle(): void {
    if (this.saving || this.savesAtOnce.size > 0 || this.atOnceQueued) return;
    if (this.storage !== "reading" && !this.finishHydration) this.releaseWaiters(Infinity);
  }

  private startAttempt(): { covered: number; done: boolean } {
    const attempt = { covered: 0, done: false };
    this.attempts.push(attempt);
    return attempt;
  }

  /** An attempt finished. `attempted` moves past it once every attempt
   *  that started before it has finished too. */
  private finishAttempt(attempt: { covered: number; done: boolean }, covered: number): void {
    attempt.covered = covered;
    attempt.done = true;
    while (this.attempts[0]?.done) {
      this.attempted = Math.max(this.attempted, this.attempts.shift()!.covered);
    }
    this.releaseWaiters(this.attempted);
  }

  private releaseWaiters(covered: number): void {
    const waiting = this.saveWaiters;
    this.saveWaiters = [];
    for (const w of waiting) {
      if (w.count <= covered) w.resolve();
      else this.saveWaiters.push(w);
    }
  }

  /** One save of the dirty entries (and a pending wipe). */
  private async saveOnce(
    persistence: MutationQueuePersistence,
    attachment: number,
    batch: Map<string, number> = new Map(this.dirty),
  ): Promise<boolean> {
    const wipe = this.wipePending;
    const wipeCount = this.wipeCount;
    const generation = this.readGeneration;
    try {
      // Unread, the read that claims the queue failed: this save claims it.
      const claimed =
        wipe && this.storage === "unread" && persistence.claim ? await persistence.claim() : null;
      if (persistence.saveChanges) {
        const removed = new Set<string>();
        if (wipe) {
          for (const m of claimed ?? (await persistence.loadAll())) {
            if (!this.queue.has(m.id)) removed.add(m.id);
          }
        }
        // Copy mutable status/owner fields before handing data to an async backend.
        const upserts: PendingMutation[] = [];
        for (const id of batch.keys()) {
          const m = this.queue.get(id);
          if (m) upserts.push(this.forSave(m));
          else removed.add(id);
        }
        for (const m of upserts) this.local.delete(m.id);
        await persistence.saveChanges(upserts, [...removed]);
      } else {
        const snapshot = Array.from(this.queue.values(), (m) => this.forSave(m));
        for (const m of snapshot) this.local.delete(m.id);
        await persistence.saveAll(snapshot);
      }
    } catch (err) {
      if (err instanceof QueueWriterChangedError) {
        if (this.attachment === attachment) {
          void this.detachPersistence();
          this.storageLostListener?.();
        }
        return true;
      }
      console.warn("[sync] mutation-queue persist failed; retrying:", err);
      return false;
    }
    // A save for a backend that was replaced meanwhile says nothing
    // about the current one.
    if (this.attachment !== attachment) return true;
    // The wipe is done, unless another was asked for during the save.
    if (wipe && this.wipeCount === wipeCount) this.wipePending = false;
    // A wipe's save read the backend: storage now holds only the queued
    // entries it held before. Every queued entry is saved next, which
    // covers the ones made while the stored queue was unread.
    // Not when the engine started again during the save: that run's read
    // has not happened, and its saves stay held until it does.
    if (wipe && this.storage === "unread" && this.readGeneration === generation) {
      this.storage = "read";
      this.readFailed = false;
      this.coveredLimit = wipeCount;
      for (const id of this.queue.keys()) {
        if (!this.dirty.has(id)) this.dirty.set(id, ++this.changeCount);
      }
    }
    for (const [id, count] of batch) {
      if (this.dirty.get(id) === count) this.dirty.delete(id);
    }
    // An overlapping save that failed left entries that no running save
    // writes: its retry stays.
    if (!this.failedEntriesLeft()) {
      this.saveFailures = 0;
      if (this.retryTimer) clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    this.releaseStored();
    return true;
  }

  /** A save failed, and a dirty entry is in no running save at its
   *  current count. */
  private failedEntriesLeft(): boolean {
    if (this.saveFailures === 0) return false;
    for (const [id, count] of this.dirty) {
      if (this.writing.get(id) !== count) return true;
    }
    return false;
  }

  /**
   * The copy of `m` to save: the stored outcome while another writer's
   * outcome for it waits for the engine (see `storedOutcomes`), else `m`.
   */
  private forSave(m: PendingMutation): PendingMutation {
    const outcome = this.storedOutcomes.get(m);
    if (outcome && m.status === "pending") return { ...outcome, queuedAt: m.queuedAt };
    if (outcome) this.storedOutcomes.delete(m);
    return { ...m };
  }

  /** Retry after 1 s, doubling to 30 s. The entries stay queued in memory
   *  meanwhile, and a change before then saves them too. */
  private scheduleRetry(): void {
    // Counted even while stopped, so `resume()` retries.
    const delay = Math.min(30_000, 1_000 * 2 ** Math.min(this.saveFailures, 5));
    this.saveFailures += 1;
    if (this.retryTimer || this.stopped) return;
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null;
      this.scheduleSave();
    }, delay);
  }
}

let opCounter = 0;
/** The time in the last op id: it does not go back with the clock. */
let opTime = 0;

/** A new op id. The server deduplicates pushes by it. Ids sort in the
 *  order they were made (time, then a counter), also when the clock
 *  moves back, which is the order IndexedDB returns the stored queue in
 *  and the order of writes that share a queue time. */
function newOpId(): string {
  opCounter = (opCounter + 1) % 36 ** 6;
  opTime = Math.max(opTime, Date.now());
  const count = opCounter.toString(36).padStart(6, "0");
  return `mut_${opTime}_${count}${Math.random().toString(36).slice(2)}`;
}

/**
 * Stored entries in queue order (`queueOrder`), each with its queue time.
 * Duplicate ids keep the first copy. An entry has its stored time; one
 * stored without a valid time (by an older client) gets one from
 * `legacyTimes`. The times come from the stored entries alone, so every
 * tab that reads the same stored queue gives the same ones, also to the
 * entries it holds.
 */
function storedOrder(loaded: PendingMutation[]): Array<{ entry: PendingMutation; at: number }> {
  const seen = new Set<string>();
  const entries = loaded.filter((m) => !seen.has(m.id) && seen.add(m.id));
  const times = legacyTimes(
    entries.map((m) => ({ id: m.id, at: validTime(m.queuedAt), createdAt: validTime(m.createdAt) })),
  );
  return entries
    .map((entry, i) => ({ entry, at: times[i]! }))
    .sort((x, y) => queueOrder(x.at, x.entry.id, y.at, y.entry.id));
}

/**
 * Queue times for stored entries, in stored order. An entry with a time
 * keeps it. A run of entries without one (stored by an older client)
 * goes after every entry before it, in its stored order (`placeRun`).
 * Each entry goes after the later entries queued before its creation
 * time: they were queued before it existed. It also goes before as many
 * of the other later entries (all of them when it has no creation time)
 * as those limits allow. The times depend only on the stored entries, so
 * every tab that reads the same stored queue gives the same ones.
 * Mirrors the Swift `MutationQueue.legacyTimes`.
 */
function legacyTimes(entries: Array<{ id: string; at?: number; createdAt?: number }>): number[] {
  if (entries.every((m) => m.at !== undefined)) return entries.map((m) => m.at!);
  type Run = {
    start: number;
    end: number;
    run: Array<{ id: string; createdAt?: number }>;
    floors: Array<number | undefined>;
    lowest: number[] | null;
    bounds: Array<number | undefined>;
    highest: Array<number | undefined>;
  };
  const runs: Run[] = [];
  // Pass 1, in stored order: each run's floors, lowest times, and bounds.
  // The lowest times take each run's lowest times as placed.
  const scratch = new TieIndex(entries);
  // The times of the timed entries not passed yet: after the run being
  // looked at.
  const after = new TimeSet(entries.flatMap((m) => (m.at === undefined ? [] : [m.at])));
  let latest: number | undefined;
  for (let i = 0; i < entries.length; ) {
    const at = entries[i]!.at;
    if (at !== undefined) {
      scratch.place(at, entries[i]!.id);
      after.remove(at);
      latest = Math.max(latest ?? at, at);
      i += 1;
      continue;
    }
    let end = i;
    while (end < entries.length && entries[end]!.at === undefined) end += 1;
    const run = entries.slice(i, end);
    // Each entry goes after the later entries queued before its creation
    // time, and so do the entries after it in the run.
    const floors: Array<number | undefined> = [];
    run.forEach((m, k) => {
      const own = m.createdAt === undefined ? undefined : after.below(m.createdAt);
      const before = k > 0 ? floors[k - 1] : undefined;
      floors.push(own === undefined || (before !== undefined && before > own) ? before : own);
    });
    scratch.moveTo(end);
    const lowest = scratch.lowestTimes(run, latest, floors);
    // An entry goes before the later entries queued from its creation
    // time on, from the first one not below its lowest time. At its
    // lowest time it goes after the stored entries there with lower op
    // ids: when that is all of them, they do not bound it.
    const bounds = run.map((m, k) => {
      if (lowest === null) return undefined;
      const from = scratch.goesAfterAll(lowest[k]!, m.id) ? nextUp(lowest[k]!) : lowest[k]!;
      return after.atLeast(Math.max(m.createdAt ?? -Infinity, from));
    });
    if (lowest !== null) {
      run.forEach((m, k) => scratch.place(lowest[k]!, m.id));
      latest = Math.max(latest ?? lowest.at(-1)!, lowest.at(-1)!);
    }
    runs.push({ start: i, end, run, floors, lowest, bounds, highest: [] });
    i = end;
  }
  // Pass 2, back to front: the highest time each entry can take with
  // every later entry without a time still below its bound. The first
  // entry of a run limits the last entry of the run before it.
  let cap: { at: number; id: string } | undefined;
  for (let r = runs.length - 1; r >= 0; r--) {
    const run = runs[r]!;
    scratch.moveTo(run.end);
    const highest = run.lowest === null ? null : scratch.highestTimes(run.run, run.lowest, run.bounds, cap);
    run.highest = highest ?? run.run.map(() => undefined);
    cap = highest?.[0] === undefined ? undefined : { at: highest[0], id: run.run[0]!.id };
  }
  // Pass 3, in stored order: the times.
  const out: number[] = [];
  const ties = scratch;
  ties.clearPlaced();
  latest = undefined;
  let r = 0;
  for (let i = 0; i < entries.length; ) {
    const at = entries[i]!.at;
    if (at !== undefined) {
      out.push(at);
      ties.place(at, entries[i]!.id);
      latest = Math.max(latest ?? at, at);
      i += 1;
      continue;
    }
    const { run, end, floors, highest } = runs[r++]!;
    const times =
      ties.placeRun(run, latest, floors, highest, end) ??
      ties.placeRun(
        run,
        latest,
        floors,
        run.map(() => undefined),
        end,
      )!;
    run.forEach((m, k) => {
      out.push(times[k]!);
      ties.place(times[k]!, m.id);
    });
    latest = Math.max(latest ?? times.at(-1)!, times.at(-1)!);
    i = end;
  }
  return out;
}

/**
 * For `legacyTimes`: the highest op id given each time so far, and the
 * lowest op id among the stored entries with each time from any index
 * on. Equal times order by op id (`queueOrder`).
 */
class TieIndex {
  private highest = new Map<number, string>();
  /** Per time: the indexes of the entries with it, ascending, and the
   *  lowest and highest id from each of them to the end. */
  private later = new Map<number, { index: number[]; lowest: string[]; highest: string[] }>();
  /** The stored times, ascending and distinct, and where each one's
   *  run of consecutive doubles starts. */
  private readonly times: number[];
  private readonly runStart: number[];
  private readonly at: Array<number | undefined>;
  /** `lowestFrom(times[j], from)` for each j (null for none), and
   *  their maximum per node, null counting as the highest. */
  private readonly tree: Array<string | null>;
  private readonly size: number;
  private from = 0;

  constructor(entries: Array<{ id: string; at?: number }>) {
    this.at = entries.map((m) => m.at);
    entries.forEach((m, i) => {
      if (m.at === undefined) return;
      const list = this.later.get(m.at) ?? { index: [], lowest: [], highest: [] };
      list.index.push(i);
      list.lowest.push(m.id);
      list.highest.push(m.id);
      this.later.set(m.at, list);
    });
    for (const { lowest, highest } of this.later.values()) {
      for (let k = lowest.length - 2; k >= 0; k--) {
        if (lowest[k + 1]! < lowest[k]!) lowest[k] = lowest[k + 1]!;
        if (highest[k + 1]! > highest[k]!) highest[k] = highest[k + 1]!;
      }
    }
    this.times = [...this.later.keys()].sort((x, y) => x - y);
    this.runStart = this.times.map((_, j) => j);
    for (let j = 1; j < this.times.length; j++) {
      if (nextDown(this.times[j]!) === this.times[j - 1]) this.runStart[j] = this.runStart[j - 1]!;
    }
    let size = 1;
    while (size < this.times.length) size *= 2;
    this.size = size;
    this.tree = new Array(2 * size).fill(null);
    this.times.forEach((t, j) => (this.tree[size + j] = this.later.get(t)!.lowest[0]!));
    for (let n = size - 1; n >= 1; n--) this.tree[n] = higher(this.tree[2 * n]!, this.tree[2 * n + 1]!);
  }

  place(at: number, id: string): void {
    const high = this.highest.get(at);
    if (high === undefined || id > high) this.highest.set(at, id);
  }

  /** Forget the times given so far (`place`). */
  clearPlaced(): void {
    this.highest.clear();
  }

  /**
   * The lowest time each entry of a run without times can take, in
   * stored order: after the entries given times so far (the latest at
   * `latest`), each above its floor in `floors` (if any), from the lowest
   * valid time, the next double apart where op id order does not let it
   * share the time before it. Null if the run does not fit.
   */
  lowestTimes(
    run: Array<{ id: string }>,
    latest: number | undefined,
    floors: Array<number | undefined>,
  ): number[] | null {
    const out: number[] = new Array(run.length);
    let previous = latest;
    let previousId = latest === undefined ? undefined : this.highest.get(latest);
    for (let k = 0; k < run.length; k++) {
      const t = this.next(previous, previousId, run[k]!.id, undefined, floors[k], undefined, nextUp, LOWEST_TIME, this.from, false);
      if (t === null) return null;
      out[k] = t;
      previous = t;
      previousId = run[k]!.id;
    }
    return out;
  }

  /** True when an entry with `id` at time `at` goes after every stored
   *  entry from `from` on with that time (by op id). */
  goesAfterAll(at: number, id: string): boolean {
    const high = this.highestFrom(at, this.from);
    return high !== undefined && !(id < high);
  }

  /**
   * The highest time each entry of a run can take with the rest, and the
   * entry after the run (`cap`, if any), still below their bounds: its
   * own bound, or the time of the entry after it when op id order allows,
   * else the double below. Undefined for no limit. At that time the entry
   * goes after the stored entries from `from` on with lower op ids; it
   * takes the highest time below it where it goes before all of them,
   * else its lowest time (where it goes after only the entries it cannot
   * go before). Below its creation time, the stored entries were queued
   * before it existed and it goes after them (its floor), so any time
   * there will do. Null if the run does not fit under them.
   */
  highestTimes(
    run: Array<{ id: string; createdAt?: number }>,
    lowest: number[],
    bounds: Array<number | undefined>,
    cap: { at: number; id: string } | undefined,
  ): Array<number | undefined> | null {
    const n = run.length;
    const out: Array<number | undefined> = new Array(n);
    let t = cap?.at;
    for (let k = n - 1; k >= 0; k--) {
      const nextId = k < n - 1 ? run[k + 1]!.id : cap?.id;
      if (t !== undefined && nextId !== undefined && !(run[k]!.id < nextId)) t = nextDown(t);
      const own = bounds[k];
      if (own !== undefined && (t === undefined || own < t)) t = own;
      if (t === undefined) continue;
      // The lowest times meet every bound.
      if (t < lowest[k]!) return null;
      const created = run[k]!.createdAt;
      if (created === undefined || t >= created) {
        let free = this.freeAtOrBelow(t, run[k]!.id);
        if (created !== undefined && free < created) free = Math.max(free, nextDown(created));
        t = free >= lowest[k]! ? free : lowest[k]!;
      }
      out[k] = t;
    }
    return out;
  }

  /**
   * Times for a run of entries without one, in stored order: after the
   * entries given times so far (the latest at `latest`), each entry
   * above its floor in `floors` (if any), no more than its time in
   * `highest` (if any), and before the stored entries from index `from`
   * on at equal times. Each entry takes its `createdAt` when that is
   * after the entry before it, else the time before it when op id order
   * allows, else 1 µs after it. Null if the run does not fit. It reads
   * no free times, so it does not need `moveTo`.
   */
  placeRun(
    run: Array<{ id: string; createdAt?: number }>,
    latest: number | undefined,
    floors: Array<number | undefined>,
    highest: Array<number | undefined>,
    from: number,
  ): number[] | null {
    const out: number[] = new Array(run.length);
    let previous = latest;
    let previousId = latest === undefined ? undefined : this.highest.get(latest);
    for (let k = 0; k < run.length; k++) {
      const at = this.next(previous, previousId, run[k]!.id, run[k]!.createdAt, floors[k], highest[k], advance, 0, from, true);
      if (at === null) return null;
      out[k] = at;
      previous = at;
      previousId = run[k]!.id;
    }
    return out;
  }

  /**
   * The time for entry `id` after `previous` (held by `previousId`): its
   * `created` time when after `previous`, else `previous` when op id
   * order allows, else `step(previous)`; without `previous`, its
   * `created` time or `start`, whichever is later. Then above `floor`
   * and no more than `cap` (it leaves room for the rest), and when
   * `limited` no more than the highest valid time. Null when that is not
   * after `previous`. Stored entries from index `from` on at the
   * same time go before or after it by op id.
   */
  private next(
    previous: number | undefined,
    previousId: string | undefined,
    id: string,
    created: number | undefined,
    floor: number | undefined,
    cap: number | undefined,
    step: (x: number) => number,
    start: number,
    from: number,
    limited: boolean,
  ): number | null {
    const shares = previous !== undefined && (previousId === undefined || id > previousId);
    let t: number;
    if (previous === undefined) t = Math.max(start, created ?? start);
    else if (created !== undefined && created > previous) t = created;
    else t = shares ? previous : step(previous);
    // At the floor's time it goes after the stored entries from `from` on
    // with that time, by op id.
    if (floor !== undefined && t <= floor) {
      const above = this.highestFrom(floor, from);
      t = above === undefined || id > above ? floor : nextUp(floor);
    }
    if (cap !== undefined && t > cap) t = cap;
    // A time given out is no higher than the highest valid one, which a
    // read keeps: entries that reach it share it and go in op id order,
    // as the queue's own writes do (`nextQueuedAt`). The lowest times
    // (`lowestTimes`) are not limited, so they still meet the bounds.
    if (limited && t > HIGHEST_TIME) return HIGHEST_TIME;
    if (previous !== undefined && (t < previous || (t === previous && !shares))) return null;
    return t;
  }

  /** The highest time at or below `t` where an entry with `id` goes
   *  before the stored entries from `from` on with that time. A run of
   *  taken consecutive doubles is skipped with one search. */
  private freeAtOrBelow(t: number, id: string): number {
    let lo = 0;
    let hi = this.times.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (this.times[mid]! <= t) lo = mid + 1;
      else hi = mid;
    }
    const j = lo - 1;
    // No stored entry has time `t`: it is free.
    if (j < 0 || this.times[j] !== t) return t;
    const start = this.runStart[j]!;
    const found = this.lastFree(start, j, id);
    return found === -1 ? nextDown(this.times[start]!) : this.times[found]!;
  }

  /** The last index in [lo, hi] whose time is free for `id`, or -1. */
  private lastFree(lo: number, hi: number, id: string): number {
    const visit = (node: number, l: number, r: number): number => {
      if (r < lo || l > hi) return -1;
      const v = this.tree[node]!;
      if (v !== null && !(id < v)) return -1;
      if (l === r) return l;
      const mid = (l + r) >> 1;
      const right = visit(2 * node + 1, mid + 1, r);
      return right !== -1 ? right : visit(2 * node, l, mid);
    };
    return visit(1, 0, this.size - 1);
  }

  /** Take the stored entries from index `from` on as the ones after the
   *  run being placed. `from` may move either way. */
  moveTo(from: number): void {
    const lo = Math.min(from, this.from);
    const hi = Math.max(from, this.from);
    this.from = from;
    for (let i = lo; i < hi; i++) {
      const at = this.at[i];
      if (at === undefined) continue;
      // Binary search for the time's leaf.
      let l = 0;
      let h = this.times.length;
      while (l < h) {
        const mid = (l + h) >> 1;
        if (this.times[mid]! < at) l = mid + 1;
        else h = mid;
      }
      let node = this.size + l;
      this.tree[node] = this.lowestFrom(at, from) ?? null;
      for (node >>= 1; node >= 1; node >>= 1) this.tree[node] = higher(this.tree[2 * node]!, this.tree[2 * node + 1]!);
    }
  }

    /** The lowest id among the stored entries with time `at` from index
   *  `from` on. */
  private lowestFrom(at: number, from: number): string | undefined {
    return this.idFrom(at, from, "lowest");
  }

  /** The highest id among the stored entries with time `at` from index
   *  `from` on. */
  private highestFrom(at: number, from: number): string | undefined {
    return this.idFrom(at, from, "highest");
  }

  private idFrom(at: number, from: number, which: "lowest" | "highest"): string | undefined {
    const list = this.later.get(at);
    if (!list) return undefined;
    let lo = 0;
    let hi = list.index.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (list.index[mid]! < from) lo = mid + 1;
      else hi = mid;
    }
    return lo === list.index.length ? undefined : list[which][lo];
  }
}

/** The higher of two `TieIndex` tree values; null is higher than any id. */
function higher(a: string | null, b: string | null): string | null {
  if (a === null || b === null) return null;
  return a > b ? a : b;
}

/** For `legacyTimes`: a set of times, taken out one at a time, that
 *  finds the lowest one not below a time and the highest one below it.
 *  A Fenwick tree over the sorted times. */
class TimeSet {
  private readonly sorted: number[];
  private readonly counts: number[];
  private total = 0;

  /** A set holding `times`. */
  constructor(times: number[]) {
    this.sorted = [...new Set(times)].sort((a, b) => a - b);
    this.counts = new Array(this.sorted.length + 1).fill(0);
    for (const at of times) this.add(at);
  }

  add(at: number): void {
    this.change(at, 1);
  }

  remove(at: number): void {
    this.change(at, -1);
  }

  private change(at: number, by: number): void {
    this.total += by;
    // Its 1-based position in the sorted times.
    for (let i = this.rank(at, true); i < this.counts.length; i += i & -i) this.counts[i]! += by;
  }

  /** The lowest time in the set that is not below `at`. */
  atLeast(at: number): number | undefined {
    const k = this.countBelow(at) + 1;
    return k <= this.total ? this.kth(k) : undefined;
  }

  /** The highest time in the set below `at`. */
  below(at: number): number | undefined {
    const k = this.countBelow(at);
    return k > 0 ? this.kth(k) : undefined;
  }

  /** How many added times are below `at`. */
  private countBelow(at: number): number {
    let below = 0;
    for (let i = this.rank(at, false); i > 0; i -= i & -i) below += this.counts[i]!;
    return below;
  }

  /** The k-th lowest added time (1-based). */
  private kth(k: number): number {
    let pos = 0;
    let left = k;
    for (let step = 1 << Math.floor(Math.log2(this.counts.length || 1)); step > 0; step >>= 1) {
      if (pos + step < this.counts.length && this.counts[pos + step]! < left) {
        pos += step;
        left -= this.counts[pos]!;
      }
    }
    return this.sorted[pos]!;
  }

  /** How many of the sorted times are below `at`, or not above it when
   *  `inclusive`. */
  private rank(at: number, inclusive: boolean): number {
    let lo = 0;
    let hi = this.sorted.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (this.sorted[mid]! < at || (inclusive && this.sorted[mid] === at)) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }
}

/** An entry's place in queue order. */
interface QueuePlace {
  at: number;
  id: string;
}

/** Remove a `createdAt` that is not a valid time (`validTime`), so the
 *  fallbacks for a missing one apply. Returns whether it removed one. */
function dropInvalidCreatedAt(m: PendingMutation): boolean {
  if (m.createdAt === undefined || validTime(m.createdAt) !== undefined) return false;
  delete m.createdAt;
  return true;
}

function rowKey(m: PendingMutation): string {
  return `${m.change.entity}\u0000${m.change.row_id}`;
}

/** The entries of each row, in the order given. */
function rowsOf(entries: Iterable<PendingMutation>): Map<string, PendingMutation[]> {
  const rows = new Map<string, PendingMutation[]>();
  for (const m of entries) {
    const key = rowKey(m);
    const list = rows.get(key);
    if (list) list.push(m);
    else rows.set(key, [m]);
  }
  return rows;
}

/** Write order (`writeOrder`), then op id. */
function byWriteOrder(a: PendingMutation, b: PendingMutation): number {
  const x = a.writeOrder ?? 0;
  const y = b.writeOrder ?? 0;
  if (x !== y) return x < y ? -1 : 1;
  return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

/** The fields an update sends: `JSON.stringify` drops `undefined` ones. */
function sentFields(m: PendingMutation): string[] {
  const data = m.change.data ?? {};
  return Object.keys(data).filter((field) => data[field] !== undefined);
}

/** Both writes go to the server as the same user. A write whose owner is
 *  not known yet goes as nobody known. */
function sameOwner(a: PendingMutation, b: PendingMutation): boolean {
  return !a.ownerPending && !b.ownerPending && a.owner === b.owner;
}

/**
 * What `later`, a later write of the same row, replaces of `earlier`:
 * all of it, some fields of it, or nothing (see `OutboxItem.replacedBy`).
 */
function covers(earlier: PendingMutation, later: PendingMutation): "all" | string[] | null {
  if (!sameOwner(earlier, later)) return null;
  const kind = later.change.kind;
  if (kind === "delete") return "all";
  if (kind === "insert") return earlier.change.kind === "update" ? null : "all";
  return earlier.change.kind === "update" ? sentFields(later) : null;
}

/**
 * INVARIANT: an unapplied write is replaced iff what applied later writes
 * covered of it when they were applied (`replacedFields`, `replacedBy`)
 * together with what each later unapplied write of its row covers
 * (`covers`) is all of it. Returns
 * the op id that completed the cover, or undefined. `list` is one row's
 * entries in write order.
 */
function replacedIn(list: PendingMutation[], i: number): string | undefined {
  const earlier = list[i]!;
  if (earlier.status === "applied") return undefined;
  if (earlier.replacedBy !== undefined) return earlier.replacedBy;
  const own = earlier.change.kind === "update" ? sentFields(earlier) : null;
  const covered = new Set(earlier.replacedFields ?? []);
  for (let j = i + 1; j < list.length; j++) {
    // An applied write counts through what its apply recorded only, so
    // the mark does not change when it leaves the queue.
    if (list[j]!.status === "applied") continue;
    const cover = covers(earlier, list[j]!);
    if (cover === null) continue;
    if (cover === "all") return list[j]!.id;
    if (own === null) continue;
    for (const field of cover) covered.add(field);
    if (own.length > 0 && own.every((field) => covered.has(field))) return list[j]!.id;
  }
  return undefined;
}

/**
 * Record on `earlier` what `later`, a later write of its row that the
 * server applied, replaces of it. Returns whether `earlier` changed.
 */
function recordApplied(earlier: PendingMutation, later: PendingMutation): boolean {
  if (earlier.replacedBy !== undefined) return false;
  const cover = covers(earlier, later);
  if (cover === null) return false;
  if (cover === "all") {
    earlier.replacedBy = later.id;
    return true;
  }
  const own = sentFields(earlier);
  const known = earlier.replacedFields ?? [];
  const added = cover.filter((field) => own.includes(field) && !known.includes(field));
  if (added.length === 0) return false;
  const fields = [...known, ...added];
  earlier.replacedFields = fields;
  if (own.every((field) => fields.includes(field))) earlier.replacedBy = later.id;
  return true;
}

/**
 * Give `live` the stored copy's write order and recorded applies: the
 * tab that stores the queue set them. Returns whether `live` changed
 * from what is stored.
 */
function joinStored(live: PendingMutation, stored: PendingMutation): boolean {
  if (stored.writeOrder === undefined) {
    // Stored by an older client: numbered as one (`numberWrites`).
    const had = live.writeOrder !== undefined;
    delete live.writeOrder;
    return had;
  }
  live.writeOrder = stored.writeOrder;
  const fields = [...(stored.replacedFields ?? [])];
  for (const field of live.replacedFields ?? []) if (!fields.includes(field)) fields.push(field);
  const by = stored.replacedBy ?? live.replacedBy;
  const changed = fields.length !== (stored.replacedFields ?? []).length || by !== stored.replacedBy;
  if (fields.length > 0) live.replacedFields = fields;
  else delete live.replacedFields;
  if (by !== undefined) live.replacedBy = by;
  else delete live.replacedBy;
  return changed;
}

/** An entry stored without a write order was stored by a client that
 *  recorded replacements by other rules: they are dropped. */
function dropLegacyReplacements(m: PendingMutation): void {
  if (m.writeOrder !== undefined) return;
  delete m.replacedFields;
  delete m.replacedBy;
}

/** When an entry entered the queue (see `queuedAt`). */
function queueTime(m: PendingMutation): number {
  return m.queuedAt ?? m.createdAt ?? 0;
}

/** Oldest first; writes without `createdAt` (older clients) first of all. */
export function byCreatedAt(list: PendingMutation[]): PendingMutation[] {
  return list.sort((a, b) => (a.createdAt ?? 0) - (b.createdAt ?? 0));
}

function rejectionFor(m: PendingMutation): MutationRejectedError {
  return new MutationRejectedError(m.error ?? "The server rejected the write.", {
    code: m.errorCode,
    opId: m.id,
    entity: m.change.entity,
    rowId: m.change.row_id,
    kind: m.change.kind,
    serverSeq: m.serverSeq,
    serverRow: m.serverRow,
    resyncRequired: m.resyncRequired,
  });
}
