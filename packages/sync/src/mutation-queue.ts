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

import { advance, nextDown, queueOrder, validTime } from "./queue-order";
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
}

/** Writes not yet on the server, and writes the server rejected. */
export interface Outbox {
  pending: OutboxItem[];
  failed: OutboxItem[];
}

export function toOutboxItem(
  m: PendingMutation,
  currentOwner?: string | null,
): OutboxItem {
  const item: OutboxItem = {
    id: m.id,
    entity: m.change.entity,
    rowId: m.change.row_id,
    kind: m.change.kind,
    data: { ...(m.change.data ?? {}) },
    createdAt: m.createdAt ?? 0,
  };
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
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private saveFailures = 0;
  /** Set by `stop()`: no retries until `resume()`. Saves of changes
   *  already made still run. */
  private stopped = false;
  /** Counts `attachPersistence` calls. A save for an earlier backend does
   *  not change what the queue knows about the current one. */
  private attachment = 0;
  /** The highest change count a finished save attempt covered. */
  private attempted = 0;
  /** `saved()` callers, each released once an attempt covers its count. */
  private saveWaiters: { count: number; resolve: () => void }[] = [];
  /** `savedElsewhere()` callers, by op id. */
  private remoteSaveWaiters = new Map<string, (() => void)[]>();
  /** The last queue time this queue gave out or read. */
  private lastQueuedAt = 0;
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
    const saving = this.saving ?? Promise.resolve();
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
    this.saveFailures = 0;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.finishHydration?.();
    this.finishHydration = null;
    if (!this.saving) this.releaseWaiters(Infinity);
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
    if (!this.saving) this.releaseWaiters(Infinity);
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
      const ordered = storedOrder(loaded, (id) => live.get(id)?.queuedAt);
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
        // A stored copy with no live entry is the one kept, so its
        // creation time is checked; a live entry's was checked when added.
        const cleaned = dropInvalidCreatedAt(m) && !current;
        if (m.queuedAt !== at || cleaned) this.dirty.set(m.id, ++this.changeCount);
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
        if (!this.saving) this.releaseWaiters(Infinity);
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
    for (const { entry, at } of storedOrder(entries, (id) => this.queue.get(id)?.queuedAt)) {
      const held = this.queue.get(entry.id);
      if (held) {
        // A held entry takes the stored time, as a read does.
        if (held.queuedAt !== at) {
          held.queuedAt = at;
          moved = true;
        }
        continue;
      }
      const copy = { ...entry, queuedAt: at };
      dropInvalidCreatedAt(copy);
      this.enqueue(copy);
      this.mirrored.add(entry.id);
      added = true;
    }
    if (moved) this.reorder();
    if (added || moved) this.changed();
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
   *  order it was written, also when the clock moved back. 1 µs apart. */
  private nextQueuedAt(): number {
    this.lastQueuedAt = Math.max(Date.now(), advance(this.lastQueuedAt));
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
    for (const id of new Set(ids)) {
      const m = this.queue.get(id);
      if (m) {
        m.status = "applied";
        changed.push(m);
      }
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

  /** Stamp every write whose owner was pending with the user the first
   *  resolved session names. */
  stampPendingOwner(owner: string | null): void {
    const changed: PendingMutation[] = [];
    for (const m of this.queue.values()) {
      if (m.ownerPending) {
        m.owner = owner;
        delete m.ownerPending;
        changed.push(m);
      }
    }
    if (changed.length > 0) this.flush(changed);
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
   */
  clearAll(): void {
    const dropped = this.queue;
    this.queue = new Map();
    this.tail = null;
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
      if (count <= this.attempted || !this.saving) return;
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
    if (this.saving || !this.canSave()) return;
    this.saving = this.runSaves();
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
        const ok = await this.saveOnce(persistence, attachment);
        // A wipe's first save covers changes up to the wipe; later ones
        // go in the save after it (see `saveOnce`).
        const reached = Math.min(covered, this.coveredLimit);
        this.coveredLimit = Infinity;
        this.attempted = Math.max(this.attempted, reached);
        this.releaseWaiters(reached);
        // Changes made during a failed attempt are tried at once, unless
        // the engine stopped: a newer engine may own the storage now.
        if (!ok && (this.stopped || this.changeCount === covered)) {
          this.scheduleRetry();
          return;
        }
      }
    } finally {
      this.saving = null;
      // A pending read starts the next save; its callers keep waiting.
      // Otherwise nothing more is attempted until a change or a retry.
      if (this.storage !== "reading" && !this.finishHydration) this.releaseWaiters(Infinity);
    }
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
  private async saveOnce(persistence: MutationQueuePersistence, attachment: number): Promise<boolean> {
    const wipe = this.wipePending;
    const wipeCount = this.wipeCount;
    const generation = this.readGeneration;
    const batch = new Map(this.dirty);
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
    this.saveFailures = 0;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.releaseStored();
    return true;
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

/** A new op id. The server deduplicates pushes by it. Ids sort in the
 *  order they were made (time, then a counter), which is the order
 *  IndexedDB returns the stored queue in. */
function newOpId(): string {
  opCounter = (opCounter + 1) % 36 ** 6;
  const count = opCounter.toString(36).padStart(6, "0");
  return `mut_${Date.now()}_${count}${Math.random().toString(36).slice(2)}`;
}

/**
 * Stored entries in queue order (`queueOrder`), each with its queue time.
 * Duplicate ids keep the first copy. An entry has its stored time; one
 * stored without a time (by an older client) gets one from `legacyTimes`.
 */
function storedOrder(
  loaded: PendingMutation[],
  liveTime: (id: string) => number | undefined,
): Array<{ entry: PendingMutation; at: number }> {
  const seen = new Set<string>();
  const entries = loaded.filter((m) => !seen.has(m.id) && seen.add(m.id));
  // A valid stored time wins. An entry stored without one and also held
  // here takes the time it has here.
  const times = legacyTimes(
    entries.map((m) => ({
      id: m.id,
      at: validTime(m.queuedAt) ?? validTime(liveTime(m.id)),
      createdAt: validTime(m.createdAt),
      held: liveTime(m.id) !== undefined,
    })),
  );
  return entries
    .map((entry, i) => ({ entry, at: times[i]! }))
    .sort((x, y) => queueOrder(x.at, x.entry.id, y.at, y.entry.id));
}

/**
 * Queue times for stored entries, in stored order. An entry with a time
 * keeps it. A run of entries without one (stored by an older client)
 * gets increasing times after every entry before it: each at its
 * `createdAt`, or the time before it when op id order allows, else 1 µs
 * after it (from 0 when none). The run goes before the next entry with a
 * time and before every later stored entry this queue does not hold (an
 * entry it holds is ordered by its own time); the ones that do not fit
 * are fitted by `fitBelow`.
 * Mirrors the Swift `MutationQueue.legacyTimes`.
 */
function legacyTimes(entries: Array<{ id: string; at?: number; createdAt?: number; held?: boolean }>): number[] {
  if (entries.every((m) => m.at !== undefined)) return entries.map((m) => m.at!);
  const out: number[] = [];
  const ties = new TieIndex(entries);
  // The earliest time among the timed entries this queue does not hold,
  // from each index on.
  const earliestStored: Array<number | undefined> = new Array(entries.length + 1);
  for (let k = entries.length - 1; k >= 0; k--) {
    const { at, held } = entries[k]!;
    const after = earliestStored[k + 1];
    earliestStored[k] = at === undefined || held ? after : after === undefined ? at : Math.min(at, after);
  }
  let latest: number | undefined;
  for (let i = 0; i < entries.length; ) {
    const at = entries[i]!.at;
    if (at !== undefined) {
      out.push(at);
      ties.place(at, entries[i]!.id);
      latest = Math.max(latest ?? at, at);
      i += 1;
      continue;
    }
    let end = i;
    while (end < entries.length && entries[end]!.at === undefined) end += 1;
    const run = entries.slice(i, end);
    const later = earliestStored[end + 1];
    const first = entries[end]?.at;
    const next = first === undefined ? later : later === undefined ? first : Math.min(first, later);
    const stepped = steps(latest, run.map((m) => m.createdAt ?? 0));
    // Entries that can share the time before them (see `ties.steps`) do,
    // so a later stored entry at that time keeps its place by op id.
    const tied = ties.steps(latest, run, end);
    let times = next === undefined || tied.at(-1)! < next ? tied : stepped;
    const kept = next === undefined ? null : ties.keepTied(run, tied, end, latest, next);
    if (kept) times = kept;
    else if (next !== undefined && tied.at(-1)! >= next) {
      // No room below `next` at the creation times. The entries whose
      // creation times fit keep them; the rest share `next` (after live
      // writes queued before it) when op id order keeps the stored order
      // (equal times order by op id), or go right below `next`. Else the
      // run splits between the time before it and `next`.
      const forward = latest === undefined || next >= latest;
      const ids = run.map((m) => m.id);
      let keep = 0;
      while (stepped[keep]! < next) keep += 1;
      // The longest suffix after the fitting entries that can share `next`;
      // the entries before it go right below `next`.
      const shareFrom = forward ? ties.suffixFrom(ids, keep, end, next) : run.length;
      const below = fitBelow(stepped.slice(0, shareFrom), latest, next);
      if (shareFrom === 0 || below.at(-1)! < next) {
        times = [...below, ...ids.slice(shareFrom).map(() => next)];
      } else {
        // A longer run fits no better: split between the earlier time and
        // `next`, else keep the stepped times.
        times = (forward ? ties.share(ids, end, latest, next) : null) ?? stepped;
      }
    }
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
 * lowest op id among the stored entries with each time from any index on.
 */
class TieIndex {
  private highest = new Map<number, string>();
  /** Per time: the indexes of the entries with it, ascending, and the
   *  lowest id from each of them to the end. */
  private later = new Map<number, { index: number[]; lowest: string[] }>();

  constructor(entries: Array<{ id: string; at?: number }>) {
    entries.forEach((m, i) => {
      if (m.at === undefined) return;
      const list = this.later.get(m.at) ?? { index: [], lowest: [] };
      list.index.push(i);
      list.lowest.push(m.id);
      this.later.set(m.at, list);
    });
    for (const { lowest } of this.later.values()) {
      for (let k = lowest.length - 2; k >= 0; k--) {
        if (lowest[k + 1]! < lowest[k]!) lowest[k] = lowest[k + 1]!;
      }
    }
  }

  place(at: number, id: string): void {
    const high = this.highest.get(at);
    if (high === undefined || id > high) this.highest.set(at, id);
  }

  /**
   * Times for a legacy run whose `tied` times (from `steps`) reach `next`:
   * the entries below `next` keep their tied times, the longest suffix
   * after them that can share `next` takes it, and the entries between go
   * after the kept ones, fitted below `next` (`fitBelow`). Null when
   * `tied` is all below `next` or the entries between do not fit.
   */
  keepTied(
    run: Array<{ id: string; createdAt?: number }>,
    tied: number[],
    from: number,
    latest: number | undefined,
    next: number,
  ): number[] | null {
    if (tied.at(-1)! < next || (latest !== undefined && next < latest)) return null;
    let keep = 0;
    while (tied[keep]! < next) keep += 1;
    const ids = run.map((m) => m.id);
    const shareFrom = this.suffixFrom(ids, keep, from, next);
    const after = keep > 0 ? tied[keep - 1] : latest;
    const rest = fitBelow(
      steps(after, run.slice(keep, shareFrom).map((m) => m.createdAt ?? 0)),
      after,
      next,
    );
    if (rest.length > 0 && !(rest.at(-1)! < next)) return null;
    return [...tied.slice(0, keep), ...rest, ...ids.slice(shareFrom).map(() => next)];
  }

  /**
   * `steps` for a legacy run, where an entry takes the time before it
   * instead of 1 µs after it when it can share that time: its id sorts
   * after every entry given that time so far and before every stored
   * entry with that time from index `from` on.
   */
  steps(after: number | undefined, run: Array<{ id: string; createdAt?: number }>, from: number): number[] {
    const out: number[] = [];
    let previous = after;
    let previousId = previous === undefined ? undefined : this.highest.get(previous);
    for (const m of run) {
      const floor = m.createdAt ?? 0;
      let t: number;
      if (previous === undefined) t = Math.max(0, floor);
      else if (floor > previous) t = floor;
      else {
        const below = this.lowestFrom(previous, from);
        const shares = (previousId === undefined || m.id > previousId) && (below === undefined || m.id < below);
        t = shares ? previous : advance(previous);
      }
      previousId = t === previous && previousId !== undefined && previousId > m.id ? previousId : m.id;
      out.push(t);
      previous = t;
    }
    return out;
  }

  /**
   * The smallest index `k >= start` where `ids[k..)` can all take the time
   * `at`: each sorts after every entry given `at` so far and before every
   * stored entry with `at` from index `from` on. `ids.length` when none
   * can.
   */
  suffixFrom(ids: string[], start: number, from: number, at: number): number {
    const n = ids.length;
    const below = this.lowestFrom(at, from);
    if (n === 0 || (below !== undefined && !(ids[n - 1]! < below))) return n;
    const above = this.highest.get(at);
    let k = n;
    while (k > start && (k === n || ids[k - 1]! < ids[k]!) && (above === undefined || ids[k - 1]! > above)) {
      k -= 1;
    }
    return k;
  }

  /**
   * Times for the run `ids` that keep its stored order: the longest prefix
   * that can take `latest`, the longest suffix that can take `next`, and
   * the entries between them in the fewest runs of increasing ids, each
   * run on the highest double below the next run's time where it sorts
   * before the later stored entries with that time. Null when those
   * doubles are not all above `latest`.
   */
  share(ids: string[], from: number, latest: number | undefined, next: number): number[] | null {
    const k = this.suffixFrom(ids, 0, from, next);
    if (k === 0) return ids.map(() => next);
    const p = latest === undefined || latest === next ? 0 : this.prefixTo(ids, k, from, latest);
    // Where each run of increasing ids in ids[p..k) starts.
    const starts: number[] = [];
    for (let i = p; i < k; i++) if (i === p || !(ids[i - 1]! < ids[i]!)) starts.push(i);
    const middle: number[] = new Array(k - p);
    let t = next;
    for (let r = starts.length - 1; r >= 0; r--) {
      const end = r + 1 < starts.length ? starts[r + 1]! : k;
      // The highest free double below the last one used where the run
      // sorts before the later stored entries with that time.
      for (;;) {
        t = nextDown(t);
        if (!Number.isFinite(t) || (latest !== undefined && !(t > latest))) return null;
        const below = this.lowestFrom(t, from);
        if (below === undefined || ids[end - 1]! < below) break;
      }
      for (let i = starts[r]!; i < end; i++) middle[i - p] = t;
    }
    return [...ids.slice(0, p).map(() => latest!), ...middle, ...ids.slice(k).map(() => next)];
  }

  /** The largest `p <= limit` where `ids[0..p)` can all take the time `at`
   *  (see `suffixFrom`). */
  private prefixTo(ids: string[], limit: number, from: number, at: number): number {
    const above = this.highest.get(at);
    const below = this.lowestFrom(at, from);
    let p = 0;
    while (
      p < limit &&
      (p === 0 ? above === undefined || ids[0]! > above : ids[p - 1]! < ids[p]!) &&
      (below === undefined || ids[p]! < below)
    ) {
      p += 1;
    }
    return p;
  }

  /** The lowest id among the stored entries with time `at` from index
   *  `from` on. */
  private lowestFrom(at: number, from: number): string | undefined {
    const list = this.later.get(at);
    if (!list) return undefined;
    let lo = 0;
    let hi = list.index.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (list.index[mid]! < from) lo = mid + 1;
      else hi = mid;
    }
    return lo === list.index.length ? undefined : list.lowest[lo];
  }
}

/**
 * `stepped` (strictly increasing, after `latest`) fitted below `next`: the
 * longest prefix below it is kept, and the rest go on the doubles right
 * below `next`. When they do not fit above the prefix, the longest
 * shorter prefix that leaves room for the rest is kept; when no prefix
 * does, `stepped` is returned unchanged.
 */
function fitBelow(stepped: number[], latest: number | undefined, next: number): number[] {
  let keep = 0;
  while (keep < stepped.length && stepped[keep]! < next) keep += 1;
  if (keep === stepped.length) return stepped;
  const best = spread(stepped, keep, latest, next);
  if (best) return best;
  // The longest shorter prefix that leaves room for the rest. `lo` only
  // moves to a prefix that fits.
  if (!spread(stepped, 0, latest, next)) return stepped;
  let lo = 0;
  let hi = keep - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (spread(stepped, mid, latest, next)) lo = mid;
    else hi = mid - 1;
  }
  return spread(stepped, lo, latest, next)!;
}

/**
 * The first `keep` of `stepped`, then the rest on the doubles right below
 * `next` (`justBelow`), so they stay after writes queued before `next`;
 * null when they are not all above the prefix (or `latest`).
 */
function spread(stepped: number[], keep: number, latest: number | undefined, next: number): number[] | null {
  const rest = justBelow(stepped.length - keep, next);
  if (!rest) return null;
  const above = keep > 0 ? stepped[keep - 1]! : latest;
  if (above !== undefined && !(rest[0]! > above)) return null;
  return [...stepped.slice(0, keep), ...rest];
}

/**
 * `count` strictly increasing times just below `next`: the `count`
 * doubles right below it, the smallest gap possible. Null when they are
 * not all finite.
 */
function justBelow(count: number, next: number): number[] | null {
  if (!Number.isFinite(next)) return null;
  const out: number[] = new Array(count);
  let t = next;
  for (let j = count - 1; j >= 0; j--) {
    t = nextDown(t);
    if (!Number.isFinite(t)) return null;
    out[j] = t;
  }
  return out;
}



/** Times after `after` (none: from 0), each at least its `floor` and
 *  1 µs after the one before. */
function steps(after: number | undefined, floors: number[]): number[] {
  const out: number[] = [];
  let previous = after;
  for (const floor of floors) {
    const t = Math.max(previous === undefined ? 0 : advance(previous), floor);
    out.push(t);
    previous = t;
  }
  return out;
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
