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
   * True from `attachPersistence()` or the start of `hydrate()` until the
   * stored queue has been read: a save could replace stored entries this
   * queue has not seen. `hydrate()` saves what changed in the meantime. After a failed read it stays true and the
   * queue lives in memory only, leaving the stored entries for the next
   * launch, until a wipe replaces them (`clearAll`).
   */
  private savesBlocked = false;
  /** Ids added, changed or removed while a read was pending. */
  private unsaved = new Set<string>();
  /** Ids a failed save did not store (upserts or removals). The retry,
   *  or the next save, writes them again. */
  private retryIds = new Set<string>();
  /** A full snapshot failed; the retry, or the next save, is a full
   *  snapshot. */
  private fullSaveNeeded = false;
  private saveRetryTimer: ReturnType<typeof setTimeout> | null = null;
  private saveFailures = 0;
  /** The stored queue has been read at least once. */
  private storageRead = false;
  /** `clearAll` ran while saves were blocked: the stored entries go too. */
  private wipePending = false;
  /** Ids the pending wipe drops from memory. */
  private wipedWhileBlocked = new Set<string>();
  /** Settles when the stored queue has been read and merged (or the read
   *  failed). `saved()` waits for it. */
  private hydrated: Promise<void> = Promise.resolve();
  private finishHydration: (() => void) | null = null;
  /** The newest save. See `saved()`. */
  private lastSave: Promise<void> = Promise.resolve();
  /** Saves started and not yet settled. */
  private savesInFlight = 0;

  /** Call `hydrate()` once at startup, before adding writes: with a
   *  backend that only takes full snapshots, a save before the read
   *  replaces what is stored. */
  constructor(persistence?: MutationQueuePersistence) {
    this.persistence = persistence;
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
    this.blockSavesUntilHydrated();
  }

  /**
   * Hold saves until storage is attached and read. The engine calls it
   * at the start of `start()`: a write made while the replica opens is
   * saved by `hydrate()`, and confirmed only then (`saved()`).
   */
  holdSavesForStorage(): void {
    this.blockSavesUntilHydrated();
  }

  /** No storage came after `holdSavesForStorage()`: the queue lives in
   *  memory, and writes waiting on `saved()` are released. Saves stay
   *  blocked if a backend from an earlier start was never read. */
  releaseSaves(): void {
    if (!this.finishHydration) return;
    this.unsaved.clear();
    this.wipePending = false;
    this.wipedWhileBlocked.clear();
    this.savesBlocked = this.persistence !== undefined && !this.storageRead;
    this.finishHydration();
    this.finishHydration = null;
  }

  private blockSavesUntilHydrated(): void {
    this.savesBlocked = true;
    if (this.finishHydration) return;
    this.hydrated = new Promise((resolve) => {
      this.finishHydration = resolve;
    });
  }

  /** Load persisted queue state. Call once at startup. */
  async hydrate(): Promise<void> {
    if (!this.persistence) return;
    this.blockSavesUntilHydrated();
    try {
      // A restart reads what this queue's earlier saves wrote.
      if (this.savesInFlight > 0) await this.lastSave;
      let loaded: PendingMutation[];
      try {
        loaded = await this.persistence.loadAll();
      } catch (err) {
        console.warn("[sync] mutation-queue hydrate failed; queued writes stay in memory:", err);
        this.unsaved.clear();
        // A wipe asked for during the read still has to reach the disk.
        // What is stored is unknown, so it replaces everything.
        if (this.wipePending) this.saveWipe(null);
        return;
      }
      this.storageRead = true;
      if (this.wipePending) {
        this.saveWipe([...loaded.map((m) => m.id), ...this.wipedWhileBlocked]);
        return;
      }
      // Stored entries go first: they were queued before anything this
      // session added while the read was out, and the queue sends in
      // order. An entry in both keeps its live object.
      const live = this.queue;
      const stored = new Set(loaded.map((m) => m.id));
      // A live entry missing from disk was added before storage attached
      // or during the read.
      for (const id of live.keys()) {
        if (!stored.has(id)) this.unsaved.add(id);
      }
      this.queue = new Map();
      for (const m of loaded) {
        if (this.queue.has(m.id)) continue;
        const current = live.get(m.id);
        // Removed while saves were held: the delta below deletes it.
        if (!current && this.unsaved.has(m.id)) continue;
        this.queue.set(m.id, current ?? m);
      }
      for (const [id, m] of live) {
        if (!this.queue.has(id)) this.queue.set(id, m);
      }
      this.savesBlocked = false;
      // Save what changed during the read. As a delta where the backend
      // takes one, so entries another tab stored meanwhile stay.
      const ids = [...this.unsaved];
      this.unsaved.clear();
      const upserts = ids.flatMap((id) => {
        const m = this.queue.get(id);
        return m ? [m] : [];
      });
      const removed = ids.filter((id) => !this.queue.has(id));
      const retryDue = this.retryIds.size > 0 || this.fullSaveNeeded;
      if (upserts.length > 0 || removed.length > 0 || retryDue) {
        if (this.persistence.saveChanges) this.flush(upserts, removed);
        else this.flush();
      }
      this.changed();
    } finally {
      this.finishHydration?.();
      this.finishHydration = null;
    }
  }

  /** Replace the stored queue with this one (empty after a wipe). Needs
   *  no read: nothing stored is kept. Saves are unblocked after it.
   *  `wiped` names the stored entries the wipe removes (null: unknown). */
  private saveWipe(wiped: string[] | null): void {
    this.wipePending = false;
    this.wipedWhileBlocked.clear();
    this.unsaved.clear();
    this.savesBlocked = false;
    this.flush(undefined, [], wiped);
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
    };
    if (owner !== undefined) entry.owner = owner;
    if (ownerPending) entry.ownerPending = true;
    if (autoBaseSeq) entry.autoBaseSeq = true;
    this.queue.set(id, entry);
    this.flush([entry]);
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
    };
    if (m.owner !== undefined) entry.owner = m.owner;
    if (autoBaseSeq) entry.autoBaseSeq = true;
    this.queue.delete(id);
    this.queue.set(newId, entry);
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
    if (this.savesBlocked) {
      // Before or during the read, the wipe lands when the read settles.
      // After a failed read, nothing is pending: write it now.
      if (this.finishHydration) {
        this.wipePending = true;
        for (const id of dropped.keys()) this.wipedWhileBlocked.add(id);
      } else {
        this.saveWipe(null);
      }
    } else {
      this.flush(undefined, [], [...dropped.keys()]);
    }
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
   * Resolves once every save started so far has finished (a failed save
   * is logged, and the write stays queued in memory). The engine awaits
   * it before it confirms a write.
   */
  saved(): Promise<void> {
    // A write queued during the read is saved when the read settles.
    return this.hydrated.then(() => this.lastSave);
  }

  /** Start a persistence write: a delta (`upserts`, `removedIds`), or a
   *  full snapshot when `upserts` is undefined. A backend with
   *  `saveChanges` applies writes in the order they start; for one
   *  without it, each full snapshot starts after the previous one
   *  settles, so an older snapshot cannot land last. See `saved()`.
   *  `wiped` names the stored entries a wipe snapshot removes. */
  private flush(
    upserts?: PendingMutation[],
    removedIds: string[] = [],
    wiped: string[] | null = null,
  ): void {
    if (this.savesBlocked) {
      // Only a pending read saves these later. After a failed read the
      // queue is memory-only and nothing is recorded.
      if (this.finishHydration) {
        for (const m of upserts ?? []) this.unsaved.add(m.id);
        for (const id of removedIds) this.unsaved.add(id);
      }
      return;
    }
    const persistence = this.persistence;
    if (!persistence) return;
    const { delta, removed } = this.withEarlierFailures(upserts, removedIds);
    if (delta && delta.length === 0 && removed.length === 0) return;
    const onFailure = (err: unknown) => {
      console.warn("[sync] mutation-queue persist failed; retrying:", err);
      this.noteFailedSave(delta, removed, wiped);
    };
    const onSuccess = () => {
      this.saveFailures = 0;
    };
    this.savesInFlight += 1;
    const settle = () => {
      this.savesInFlight -= 1;
    };
    if (persistence.saveChanges) {
      // Copy mutable status/owner fields before handing data to an async backend.
      const write = delta
        ? persistence.saveChanges(delta.map((m) => ({ ...m })), removed)
        : persistence.saveAll(Array.from(this.queue.values(), (m) => ({ ...m })));
      const settled = write.then(onSuccess, onFailure).finally(settle);
      this.lastSave = Promise.all([this.lastSave, settled]).then(() => {});
      return;
    }
    // Copy now: the write starts after later changes to the queue.
    const snapshot = Array.from(this.queue.values(), (m) => ({ ...m }));
    this.lastSave = this.lastSave
      .then(() => persistence.saveAll(snapshot))
      .then(onSuccess, onFailure)
      .finally(settle);
  }

  /** Record what a failed save did not store, and schedule its retry. The
   *  entries stay queued in memory meanwhile. */
  private noteFailedSave(
    delta: PendingMutation[] | undefined,
    removed: string[],
    wiped: string[] | null,
  ): void {
    const incremental = this.persistence?.saveChanges !== undefined;
    if (incremental && delta) {
      for (const m of delta) this.retryIds.add(m.id);
      for (const id of removed) this.retryIds.add(id);
    } else if (incremental && wiped) {
      // Retry the wipe as removals of what it dropped (and upserts of
      // what is queued now), so a write another tab stored since stays.
      for (const id of wiped) this.retryIds.add(id);
      for (const id of this.queue.keys()) this.retryIds.add(id);
    } else {
      this.fullSaveNeeded = true;
    }
    if (this.saveRetryTimer) return;
    const delay = Math.min(30_000, 1_000 * 2 ** Math.min(this.saveFailures, 5));
    this.saveFailures += 1;
    this.saveRetryTimer = setTimeout(() => {
      this.saveRetryTimer = null;
      this.flush([], []);
    }, delay);
  }

  /** Add what earlier failed saves did not store, in queue order. After
   *  a failed full snapshot the next save is a full snapshot (`delta`
   *  undefined). */
  private withEarlierFailures(
    upserts: PendingMutation[] | undefined,
    removedIds: string[],
  ): { delta: PendingMutation[] | undefined; removed: string[] } {
    if (this.fullSaveNeeded) {
      this.fullSaveNeeded = false;
      this.retryIds.clear();
      return { delta: undefined, removed: removedIds };
    }
    if (!upserts || this.retryIds.size === 0) return { delta: upserts, removed: removedIds };
    const ids = new Set(this.retryIds);
    this.retryIds.clear();
    for (const m of upserts) ids.add(m.id);
    for (const id of removedIds) ids.add(id);
    const delta: PendingMutation[] = [];
    for (const m of this.queue.values()) {
      if (ids.has(m.id)) delta.push(m);
    }
    const removed = [...ids].filter((id) => !this.queue.has(id));
    return { delta, removed };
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
