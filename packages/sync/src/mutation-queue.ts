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
   *  enters it again (its `createdAt` stays). Reading the stored queue
   *  orders entries by it, falling back to `createdAt`. */
  queuedAt?: number;
  /** User id the write was made as (`null` = anonymous). Persisted with
   *  the queue so a write is only ever pushed as the user who made it.
   *  `undefined` = unknown (queued by an older client). */
  owner?: string | null;
  /** The write was made before this run knew who is signed in (no
   *  resolved session and no saved identity). It is held until the first
   *  session resolves, which stamps `owner`. */
  ownerPending?: boolean;
  /** Pre-mutation snapshot of the affected row, captured at optimistic-
   *  apply time for `update`/`delete`. On a server rejection,
   *  `failPushedMutation` restores this so the local replica reverts to
   *  the value the server actually holds. `null` = the row didn't exist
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

  /**
   * The backend's stored queue: "unread" until `hydrate()` has read it,
   * "reading" during the read, "read" after. Saves run only once it is
   * "read" (a save before could replace stored entries this queue has not
   * seen), except a wipe's save, which reads the backend itself.
   */
  private storage: "unread" | "reading" | "read" = "unread";
  /** Ids whose stored copy may differ from memory: an upsert while the id
   *  is queued, a removal after. The value is the change count when the
   *  id was last marked. Map order is the order ids were first marked,
   *  which keeps new entries in queue order. */
  private dirty = new Map<string, number>();
  private changeCount = 0;
  /** Ids this queue made that no save has started writing: storage
   *  cannot hold them, so removing one needs no write. A write forwarded
   *  from another tab is not one: that tab may have stored it. */
  private local = new Set<string>();
  /** A wipe was asked for at this time: the next save deletes stored
   *  entries made at or before it that are not queued. */
  private wipeBefore: number | null = null;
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
    if (!this.persistence) this.dirty.clear();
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

  /** Load persisted queue state. Call once at startup. */
  async hydrate(): Promise<PendingMutation[]> {
    const persistence = this.persistence;
    if (!persistence) return [];
    this.holdSavesForStorage();
    const rejected: PendingMutation[] = [];
    this.storage = "reading";
    try {
      // A restart reads what this queue's earlier saves wrote.
      if (this.saving) await this.saving;
      let loaded: PendingMutation[];
      try {
        loaded = await persistence.loadAll();
      } catch (err) {
        console.warn("[sync] mutation-queue hydrate failed; queued writes stay in memory:", err);
        this.storage = "unread";
        // A wipe's save reads the backend itself.
        this.scheduleSave();
        return rejected;
      }
      // The queue sends in order, so the merged queue is in the order
      // entries were queued (`queuedAt`), whatever order the backend
      // returns them in. An entry stored without one (by an older
      // client) keeps its place after the stored entries before it, and
      // is stamped so later reads agree. On equal times, stored entries
      // go first. An entry in both keeps its live object, with the
      // stored queue time.
      const live = this.queue;
      const storedIds = new Set(loaded.map((m) => m.id));
      const merged: Array<{ entry: PendingMutation; at: number }> = [];
      const seen = new Set<string>();
      let previous = 0;
      for (const m of loaded) {
        if (seen.has(m.id)) continue;
        seen.add(m.id);
        const at = m.queuedAt ?? Math.max(previous, m.createdAt ?? 0);
        previous = Math.max(previous, at);
        const current = live.get(m.id);
        // Removed here while saves were held, or dropped by a wipe: the
        // next save deletes it.
        if (!current && (this.dirty.has(m.id) || this.wipes(m))) continue;
        const entry = current ?? m;
        entry.queuedAt = at;
        // Pending here with no unsaved change, and settled in storage:
        // another tab recorded the server's answer.
        if (current?.status === "pending" && m.status !== "pending" && !this.dirty.has(m.id)) {
          adoptStatus(current, m);
          if (m.status === "failed") rejected.push(current);
          this.settleWaiters(current);
        }
        merged.push({ entry, at });
      }
      for (const [id, m] of live) {
        if (storedIds.has(id)) continue;
        merged.push({ entry: m, at: queueTime(m) });
        // Added before storage attached, or during the read.
        this.dirty.set(id, ++this.changeCount);
      }
      merged.sort((x, y) => x.at - y.at);
      this.queue = new Map(merged.map(({ entry }) => [entry.id, entry]));
      // Removals first, then upserts in queue order: a backend that keeps
      // insertion order reloads the queue in order.
      const ordered = new Map<string, number>();
      for (const [id, count] of this.dirty) {
        if (!this.queue.has(id)) ordered.set(id, count);
      }
      for (const id of this.queue.keys()) {
        const count = this.dirty.get(id);
        if (count !== undefined) ordered.set(id, count);
      }
      this.dirty = ordered;
      this.storage = "read";
      this.scheduleSave();
      this.changed();
      return rejected;
    } finally {
      this.finishHydration?.();
      this.finishHydration = null;
      // No save follows the read: release callers waiting for one.
      if (!this.saving) this.releaseWaiters(Infinity);
    }
  }

  /** A pending wipe deletes this stored entry. */
  private wipes(m: PendingMutation): boolean {
    return this.wipeBefore !== null && (m.createdAt ?? 0) <= this.wipeBefore;
  }

  /** Add a pending mutation. Returns the op_id used for server
   *  idempotency. If the change ALREADY carries an op_id (e.g., it
   *  was forwarded from another tab via multi-tab broadcast), reuse
   *  that id so the leader and follower agree on the identifier the
   *  server will dedupe against. Likewise we skip the add when an
   *  entry with the same op_id is already queued — a follower
   *  retrying its forward of the same op shouldn't double-queue on
   *  the leader. */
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
      createdAt: createdAt ?? Date.now(),
      queuedAt: queuedAt ?? Date.now(),
    };
    if (owner !== undefined) entry.owner = owner;
    if (ownerPending) entry.ownerPending = true;
    if (autoBaseSeq) entry.autoBaseSeq = true;
    this.queue.set(id, entry);
    if (id !== change.op_id) this.local.add(id);
    // Before the stored queue is read, an add needs no record: the read
    // saves the entries storage lacks, and keeps what it holds for one
    // (another tab may have stored this write with a later status).
    // The change still counts, so `saved()` waits for the save after
    // the read.
    if (this.storage === "read") this.flush([entry]);
    else this.changeCount += 1;
    this.changed();
    return id;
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
   * is the row before the caller re-applied the write locally, for the
   * rollback if the server rejects it again. Returns the new op id.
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
      queuedAt: Date.now(),
    };
    if (m.owner !== undefined) entry.owner = m.owner;
    if (autoBaseSeq) entry.autoBaseSeq = true;
    this.queue.delete(id);
    this.queue.set(newId, entry);
    this.local.add(newId);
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

  /** Look up a queued mutation by op id (any status). Used by the
   *  follower's mutations-failed handler to reach the captured
   *  `prevRow` for rollback. */
  get(id: string): PendingMutation | undefined {
    return this.queue.get(id);
  }

  /**
   * Set of `${entity}/${row_id}` keys for every mutation currently
   * in Pending or Failed state. Used by reconcile() to skip rows
   * whose canonical state on the server hasn't caught up with the
   * local optimistic ghost yet — otherwise reconcile would tombstone
   * the row (it's not yet on the server) and the still-pending push
   * would later re-apply against the tombstone, fighting the local
   * replica.
   *
   * Failed mutations are included too: a user-visible failure is
   * recoverable, and sweeping the row would discard the local edit
   * the user is still trying to push.
   */
  pendingRowKeys(): Set<string> {
    const out = new Set<string>();
    for (const m of this.queue.values()) {
      if (m.status === "pending" || m.status === "failed") {
        out.add(`${m.change.entity}/${m.change.row_id}`);
      }
    }
    return out;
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

  /** Settle the callers of an entry whose stored status was adopted. */
  private settleWaiters(m: PendingMutation): void {
    if (m.status === "applied") {
      this.resolveWaiters(m.id);
      return;
    }
    const waiters = this.waiters.get(m.id);
    if (!waiters) return;
    this.waiters.delete(m.id);
    for (const w of waiters) w.reject(rejectionFor(m));
  }

  private resolveWaiters(id: string): void {
    const waiters = this.waiters.get(id);
    if (!waiters) return;
    this.waiters.delete(id);
    for (const w of waiters) w.resolve();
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
    // Stored entries made up to now go too, including ones this queue
    // never read and ones another tab stored. A write another tab makes
    // in the same millisecond is concurrent with the wipe and goes with
    // it. A write made here after the wipe is queued, and a wipe keeps
    // queued entries.
    this.wipeBefore = Date.now();
    this.markDirty(dropped.keys());
    // Its own change, so `saved()` waits for the wipe's save.
    this.wipeCount = ++this.changeCount;
    this.scheduleSave();
    if (dropped.size > 0) this.changed();
    // Nobody will push these writes any more. Reject their waiters so a
    // caller awaiting the outcome does not hang.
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
    if (this.storage === "read") return this.dirty.size > 0 || this.wipeBefore !== null;
    return this.storage === "unread" && this.wipeBefore !== null;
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
    const wipe = this.wipeBefore;
    const batch = new Map(this.dirty);
    try {
      if (persistence.saveChanges) {
        const removed = new Set<string>();
        if (wipe !== null) {
          for (const m of await persistence.loadAll()) {
            if (!this.queue.has(m.id) && (m.createdAt ?? 0) <= wipe) removed.add(m.id);
          }
        }
        // Copy mutable status/owner fields before handing data to an async backend.
        const upserts: PendingMutation[] = [];
        for (const id of batch.keys()) {
          const m = this.queue.get(id);
          if (m) upserts.push({ ...m });
          else removed.add(id);
        }
        for (const m of upserts) this.local.delete(m.id);
        await persistence.saveChanges(upserts, [...removed]);
      } else {
        const snapshot = Array.from(this.queue.values(), (m) => ({ ...m }));
        for (const m of snapshot) this.local.delete(m.id);
        await persistence.saveAll(snapshot);
      }
    } catch (err) {
      console.warn("[sync] mutation-queue persist failed; retrying:", err);
      return false;
    }
    // The wipe is done (on the backend it was asked for).
    if (this.wipeBefore === wipe) this.wipeBefore = null;
    // A save for a backend that was replaced meanwhile says nothing
    // about the current one.
    if (this.attachment !== attachment) return true;
    // A wipe's save read the backend: its contents are known now. The
    // queue holds only writes made after the wipe, which storage lacks.
    // Writes this queue made since are not stored yet; a forwarded
    // write may be, by the tab that made it.
    if (wipe !== null && this.storage === "unread") {
      this.storage = "read";
      this.coveredLimit = this.wipeCount;
      for (const id of this.queue.keys()) {
        if (this.local.has(id) && !this.dirty.has(id)) this.dirty.set(id, ++this.changeCount);
      }
    }
    for (const [id, count] of batch) {
      if (this.dirty.get(id) === count) this.dirty.delete(id);
    }
    this.saveFailures = 0;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    return true;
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

/** When an entry entered the queue (see `queuedAt`). */
function queueTime(m: PendingMutation): number {
  return m.queuedAt ?? m.createdAt ?? 0;
}

/** Copy the server outcome fields of a stored entry onto the live one. */
function adoptStatus(live: PendingMutation, stored: PendingMutation): void {
  live.status = stored.status;
  live.error = stored.error;
  live.errorCode = stored.errorCode;
  live.serverSeq = stored.serverSeq;
  live.serverRow = stored.serverRow;
  live.resyncRequired = stored.resyncRequired;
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
