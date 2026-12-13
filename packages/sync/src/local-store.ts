// ---------------------------------------------------------------------------
// In-memory replica of server state.
//
// Tracks tables (entity → id → row), tombstones (delete seqs that
// fence out late-arriving stale inserts), and optimistic tombstones
// (pending client deletes that block incoming inserts until the
// server's authoritative delete arrives). Persistence backends
// (IndexedDB) wire through `_persistFn`.
// ---------------------------------------------------------------------------

import type { ChangeEvent, ClientChange, Row } from "./types";

export class LocalStore {
  private tables: Map<string, Map<string, Row>> = new Map();
  /**
   * `(entity, row_id) → deletedAt seq`. A row in this map has been
   * deleted; any insert/update event older than its tombstone seq is
   * ignored so an out-of-order replay can't resurrect it. Without
   * this, a delete followed by a reconnect-driven replay of the
   * original insert would re-materialize the row.
   *
   * Real server-issued tombstones use the event's own seq. Optimistic
   * client tombstones live in `optimisticTombstones` instead.
   */
  private tombstones: Map<string, Map<string, number>> = new Map();
  /**
   * Pending optimistic deletes — `(entity, row_id)` pairs the client
   * has dropped but the server hasn't yet confirmed. Stored
   * separately from `tombstones` so the real server-issued delete
   * (with its real, smaller seq) can supersede the optimistic entry
   * without being max-merged out.
   *
   * Invariant: a future legitimate re-create of the same id must
   * succeed once the server's authoritative delete arrives. Test:
   * `optimistic_delete_releases_id_when_server_confirms`.
   */
  private optimisticTombstones: Map<string, Set<string>> = new Map();
  private listeners = new Map<(entity?: string) => void, string | undefined>();
  private globalListeners = new Set<() => void>();
  private versions = new Map<string, number>();
  private rowVersions = new Map<string, Map<string, number>>();
  /** Highest server seq applied to `(entity, id)` via `applyChange` or conflict convergence. */
  private rowSeqs = new Map<string, Map<string, number>>();
  private revision = 0;
  private resetVersion = 0;

  /** Changes only when this entity changes or the replica is cleared. */
  version(entity: string): number {
    return this.versions.get(entity) ?? this.resetVersion;
  }

  /** Changes only when this row changes or the replica is cleared. */
  rowVersion(entity: string, id: string): number {
    return this.rowVersions.get(entity)?.get(id) ?? this.resetVersion;
  }

  private touch(entity: string, id: string): void {
    const revision = ++this.revision;
    this.versions.set(entity, revision);
    if (this.tables.get(entity)?.has(id)) {
      let versions = this.rowVersions.get(entity);
      if (!versions) {
        versions = new Map();
        this.rowVersions.set(entity, versions);
      }
      versions.set(id, revision);
    } else {
      this.rowVersions.get(entity)?.delete(id);
    }
  }

  /** Highest server seq observed for `(entity, id)`, if any. */
  rowSeq(entity: string, id: string): number | undefined {
    return this.rowSeqs.get(entity)?.get(id);
  }

  /**
   * The server's version of each row that has a local write on it (`null`
   * = the server has no such row). Set by the first optimistic write to a
   * row; server changes to the row update it, even while a pending
   * delete hides the row. A rejected write rebuilds the row from it
   * (`rebaseRow`). Dropped once no write on the row is pending.
   */
  private serverRows = new Map<string, Map<string, Row | null>>();

  private keepServerRow(entity: string, id: string): void {
    let map = this.serverRows.get(entity);
    if (!map) {
      map = new Map();
      this.serverRows.set(entity, map);
    }
    if (map.has(id)) return;
    const row = this.tables.get(entity)?.get(id);
    map.set(id, row ? { ...row } : null);
  }

  private setServerRow(entity: string, id: string, row: Row | null): void {
    const map = this.serverRows.get(entity);
    if (map?.has(id)) map.set(id, row ? { ...row, id } : null);
  }

  /**
   * Rebuild a row after the server rejected a write on it: the server's
   * version of the row, then `pending` (the writes on the row still
   * waiting, in queue order). Returns false when the store has no server
   * version of the row; the caller then uses the write's `prevRow`.
   */
  rebaseRow(entity: string, id: string, pending: ClientChange[]): boolean {
    const map = this.serverRows.get(entity);
    if (!map?.has(id)) return false;
    const base = map.get(id) ?? null;
    let row: Row | null = base ? { ...base } : null;
    let deleting = false;
    for (const c of pending) {
      if (c.kind === "delete") {
        row = null;
        deleting = true;
      } else if (c.kind === "update") {
        if (row) row = { ...row, ...(c.data ?? {}), id };
      } else if (!row) {
        row = { ...(c.data ?? {}), id };
        deleting = false;
      }
    }
    if (deleting) {
      if (!this.optimisticTombstones.has(entity)) this.optimisticTombstones.set(entity, new Set());
      this.optimisticTombstones.get(entity)!.add(id);
    } else {
      this.optimisticTombstones.get(entity)?.delete(id);
    }
    if (pending.length === 0) map.delete(id);
    this.putRow(entity, id, row);
    return true;
  }

  /** No write on the row is pending: stop keeping its server version. */
  settleRow(entity: string, id: string): void {
    this.serverRows.get(entity)?.delete(id);
  }

  /** The fetch cursor of the last reconcile that wrote each row. Kept
   *  apart from `rowSeqs` (the base for conflict checks): the cursor can
   *  be past the row's real version. */
  private reconciledAt = new Map<string, Map<string, number>>();

  private recordReconciledAt(entity: string, id: string, cursor: number): void {
    let map = this.reconciledAt.get(entity);
    if (!map) {
      map = new Map();
      this.reconciledAt.set(entity, map);
    }
    if ((map.get(id) ?? -1) < cursor) map.set(id, cursor);
  }

  /** The latest log position at which this client saw the server's
   *  version of the row: a change event or a reconcile fetch. 0 = none. */
  serverSeq(entity: string, id: string): number {
    return Math.max(
      this.rowSeqs.get(entity)?.get(id) ?? 0,
      this.reconciledAt.get(entity)?.get(id) ?? 0,
    );
  }

  private recordRowSeq(entity: string, id: string, seq: number): void {
    let map = this.rowSeqs.get(entity);
    if (!map) {
      map = new Map();
      this.rowSeqs.set(entity, map);
    }
    const existing = map.get(id);
    if (existing === undefined || seq > existing) {
      map.set(id, seq);
    }
  }

  /** Get all rows for an entity. */
  list(entity: string): Row[] {
    const table = this.tables.get(entity);
    if (!table) return [];
    return Array.from(table.values());
  }

  /** Iterate current rows without copying the table. Consume synchronously. */
  rows(entity: string): IterableIterator<Row> {
    return this.tables.get(entity)?.values() ?? [][Symbol.iterator]();
  }

  /** Get a row by ID. */
  get(entity: string, id: string): Row | null {
    return this.tables.get(entity)?.get(id) ?? null;
  }

  /** Snapshot of every entity name with at least one local row. Used
   *  by `SyncEngine.reconcile` to know which tables to diff against
   *  server truth. */
  entityNames(): string[] {
    const names: string[] = [];
    for (const [name, table] of this.tables) {
      if (table.size > 0) names.push(name);
    }
    return names;
  }

  /** Total rows held across all entity tables — the local replica size.
   *  Read by the dev HUD's sync row. */
  size(): number {
    let n = 0;
    for (const table of this.tables.values()) n += table.size;
    return n;
  }

  /**
   * Remove a row whose absence was confirmed by the server-truth
   * reconciler. Records a tombstone at `tombstoneSeq` so a stale
   * insert/update replayed afterwards (e.g. a slow WS frame) can't
   * resurrect it. Callers pass the current sync cursor — any future
   * change events have higher seqs and pass the tombstone check,
   * while older replays are filtered.
   *
   * Differs from `optimisticDelete`: this is "the server says this
   * row is gone right now"; that one is "the client wants this row
   * gone before the server has confirmed."
   */
  reconcileRemove(entity: string, id: string, tombstoneSeq: number): boolean {
    const table = this.tables.get(entity);
    if (!table || !table.has(id)) return false;
    table.delete(id);
    this.touch(entity, id);
    this.recordTombstone(entity, id, tombstoneSeq);
    this.setServerRow(entity, id, null);
    return true;
  }

  /**
   * Per-subscriber row revocation: the server signaled that the
   * current client lost read access to a specific row. ALWAYS
   * records the tombstone (even when the row isn't in memory), so
   * a stale insert/update event that arrives after the revocation
   * can't resurrect the row.
   *
   * `reconcileRemove` returns early when the row is absent — that's
   * the right behavior for "did anything change?" reconcile passes,
   * but wrong here: a CRDT-only consumer using `useLoroDoc` without
   * a JSON row never had the row in `tables` to begin with, and
   * without the tombstone any future server-issued insert
   * (legitimate re-grant or a slow stale frame) would land.
   *
   * Returns true if the row was present + removed; the tombstone
   * is recorded regardless.
   */
  revokeRow(entity: string, id: string, tombstoneSeq: number): boolean {
    const removed = this.tables.get(entity)?.delete(id) ?? false;
    if (removed) this.touch(entity, id);
    this.recordTombstone(entity, id, tombstoneSeq);
    this.setServerRow(entity, id, null);
    return removed;
  }

  /** The server confirmed a delete of this row at `seq`. Records the
   *  server tombstone, so events older than the delete stay out. Removes
   *  the row unless the server wrote it after the delete. Clears the
   *  delete's guard unless `keepGuard` (another delete of the row is still
   *  queued). */
  confirmDelete(entity: string, id: string, seq: number, opts: { keepGuard?: boolean } = {}): void {
    const guarded = this.optimisticTombstones.get(entity)?.has(id) === true;
    const current = this.serverSeq(entity, id) <= seq;
    if (current) this.setServerRow(entity, id, null);
    const removed = current && this.tables.get(entity)?.delete(id) === true;
    this.recordTombstone(entity, id, seq);
    if (opts.keepGuard && guarded) {
      if (!this.optimisticTombstones.has(entity)) this.optimisticTombstones.set(entity, new Set());
      this.optimisticTombstones.get(entity)!.add(id);
    }
    if (removed) {
      this.touch(entity, id);
      this.notify(entity);
    }
  }

  /** The server's last word on this row is a delete: a tombstone no older
   *  than the row's last server write. A row the server wrote again after
   *  a delete is live. */
  private deletedByServer(entity: string, id: string): boolean {
    const tombSeq = this.tombstones.get(entity)?.get(id);
    return tombSeq !== undefined && this.serverSeq(entity, id) <= tombSeq;
  }

  private isTombstoned(entity: string, id: string, at_seq?: number): boolean {
    if (this.optimisticTombstones.get(entity)?.has(id)) return true;
    const tombSeq = this.tombstones.get(entity)?.get(id);
    if (tombSeq === undefined) return false;
    // No-seq caller means "this change has no provenance" — treat as
    // older than any tombstone (safer default than admitting it).
    if (at_seq === undefined) return true;
    return at_seq < tombSeq;
  }

  private recordTombstone(entity: string, id: string, seq: number): void {
    // A real (server-issued) tombstone supersedes any pending
    // optimistic entry for this id. Drop the optimistic guard so a
    // future legitimate re-create of the same id isn't blocked.
    this.optimisticTombstones.get(entity)?.delete(id);
    if (!this.tombstones.has(entity)) {
      this.tombstones.set(entity, new Map());
    }
    const existing = this.tombstones.get(entity)!.get(id);
    if (existing === undefined || seq > existing) {
      this.tombstones.get(entity)!.set(id, seq);
    }
  }

  /** Apply a change event to the local store. */
  applyChange(change: ChangeEvent): void {
    if (!this.tables.has(change.entity)) {
      this.tables.set(change.entity, new Map());
    }
    const table = this.tables.get(change.entity)!;

    this.applyToServerRow(change);
    // Drop insert/update events that arrive AFTER a delete for the
    // same row. The tombstone map records the seq of the delete;
    // anything strictly older is a stale resurrect.
    if (
      (change.kind === "insert" || change.kind === "update") &&
      this.isTombstoned(change.entity, change.row_id, change.seq)
    ) {
      return;
    }

    switch (change.kind) {
      case "insert":
        if (change.data) {
          // Spread data FIRST, then force `id = change.row_id` —
          // otherwise an `id` field in `data` could shadow the
          // authoritative row_id and corrupt the replica's primary key
          // on reload.
          table.set(change.row_id, {
            ...change.data,
            id: change.row_id,
          });
        }
        break;
      case "update":
        if (change.data) {
          const existing = table.get(change.row_id) ?? { id: change.row_id };
          table.set(change.row_id, {
            ...existing,
            ...change.data,
            id: change.row_id,
          });
        }
        break;
      case "delete":
        table.delete(change.row_id);
        this.recordTombstone(change.entity, change.row_id, change.seq);
        break;
    }
    this.recordRowSeq(change.entity, change.row_id, change.seq);
    this.touch(change.entity, change.row_id);
  }

  /** Apply a change to the kept server version of the row, if any. A
   *  pending delete's guard does not apply: the server row moves on. */
  private applyToServerRow(change: ChangeEvent): void {
    const map = this.serverRows.get(change.entity);
    if (!map?.has(change.row_id)) return;
    const tombSeq = this.tombstones.get(change.entity)?.get(change.row_id);
    if (change.kind === "delete") {
      map.set(change.row_id, null);
    } else if (tombSeq === undefined || change.seq >= tombSeq) {
      if (!change.data) return;
      const base = change.kind === "update" ? (map.get(change.row_id) ?? { id: change.row_id }) : {};
      map.set(change.row_id, { ...base, ...change.data, id: change.row_id });
    }
  }

  /** Apply multiple changes synchronously. Persistence runs fire-
   *  and-forget. Prefer `applyChangesAsync` when you plan to advance
   *  a cursor after — otherwise a crash can save the cursor before
   *  rows hit disk, causing permanent missed changes on restart. */
  applyChanges(changes: ChangeEvent[]): void {
    for (const change of changes) {
      this.applyChange(change);
    }
    this.notifyEntities(new Set(changes.map((change) => change.entity)));

    if (this._persistFn) {
      for (const change of changes) {
        const merged = this.hydrateFromMemory(change);
        void this._persistFn(merged);
      }
    }
  }

  /**
   * Apply to memory and notify once, WITHOUT persisting. Returns each
   * change with `data` set to the full merged row (deletes unchanged),
   * ready to write to disk. The engine uses it to write a whole batch in
   * one transaction (`ReplicaPersistence.saveBatch`).
   */
  applyInMemory(changes: ChangeEvent[]): ChangeEvent[] {
    for (const change of changes) {
      this.applyChange(change);
    }
    this.notifyEntities(new Set(changes.map((change) => change.entity)));
    return changes.map((c) => this.hydrateFromMemory(c));
  }

  /**
   * Apply + persist, awaiting disk writes before returning. Callers
   * that are about to advance a cursor based on `changes` MUST use
   * this path — otherwise cursor durability is broken: a crash
   * between the memory apply and the eventual disk write can persist
   * a cursor that's ahead of the replica, skipping those rows
   * forever on restart.
   *
   * Returns `true` when every persist write reached disk durably,
   * `false` when at least one degraded (quota / abort). The engine
   * uses the result to hold the PERSISTED cursor back: a row that
   * didn't reach disk must not be skipped by an advanced on-disk
   * cursor on the next cold start. The in-memory replica always
   * reflects the change regardless.
   */
  async applyChangesAsync(changes: ChangeEvent[]): Promise<boolean> {
    for (const change of changes) {
      this.applyChange(change);
    }
    this.notifyEntities(new Set(changes.map((change) => change.entity)));
    let allDurable = true;
    if (this._persistFn) {
      // Sequential await — concurrent IDB writes can resolve out of
      // order, racing an update behind its own delete on disk. The
      // engine's `applyQueue` sequences events into here; we
      // preserve that order down to the disk layer.
      for (const change of changes) {
        const result = this._persistFn(this.hydrateFromMemory(change));
        if (result instanceof Promise) {
          const durable = await result;
          if (durable === false) allDurable = false;
        }
      }
    }
    return allDurable;
  }

  /**
   * Reshape a change event so its `data` field matches the row as it
   * now exists in memory after `applyChange` merged the patch.
   * Persistence callers (IndexedDB) save the full row, which only
   * works if they receive the full row. Deletes pass through
   * untouched.
   */
  private hydrateFromMemory(change: ChangeEvent): ChangeEvent {
    if (change.kind === "delete") return change;
    const merged = this.tables.get(change.entity)?.get(change.row_id);
    if (!merged) return change;
    return { ...change, data: merged };
  }

  /** Persistence callback for auto-saving changes. Returns
   *  `Promise<boolean>` (true = durable, false = degraded) so
   *  `applyChangesAsync` can gate the on-disk cursor on durability.
   *  Void-returning callbacks are accepted for backwards compatibility
   *  (treated as durable / fire-and-forget). */
  _persistFn: ((change: ChangeEvent) => void | Promise<boolean>) | null = null;

  /** Subscribe globally or to one entity. Global status/reset signals reach both. */
  subscribe(listener: (entity?: string) => void, entity?: string): () => void {
    this.listeners.set(listener, entity);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** Subscribe only to global status/reset notifications (`notify()` / `clearAll()`).
   *  Per-entity row writes do not wake these listeners. */
  subscribeGlobal(listener: () => void): () => void {
    this.globalListeners.add(listener);
    return () => {
      this.globalListeners.delete(listener);
    };
  }

  /** No entity means a global status or reset signal. */
  notify(entity?: string): void {
    this.notifyEntities(entity === undefined ? undefined : new Set([entity]));
  }

  private notifyEntities(entities?: ReadonlySet<string>): void {
    if (entities?.size === 0) return;
    const changedEntity =
      entities?.size === 1 ? entities.values().next().value : undefined;
    for (const [listener, entity] of this.listeners) {
      if (!entities || entity === undefined || entities.has(entity)) listener(changedEntity);
    }
    if (!entities) {
      for (const listener of this.globalListeners) {
        listener();
      }
    }
  }

  /** Apply an optimistic insert. Returns a temporary id. */
  optimisticInsert(entity: string, data: Row): string {
    const tempId = `_pending_${Date.now()}_${Math.random().toString(36).slice(2)}`;
    if (!this.tables.has(entity)) {
      this.tables.set(entity, new Map());
    }
    this.tables.get(entity)!.set(tempId, { id: tempId, ...data });
    this.touch(entity, tempId);
    this.notify(entity);
    return tempId;
  }

  /**
   * Apply an optimistic insert with a caller-provided id.
   *
   * Used by `useMutation({ optimistic })`: the React hook generates a
   * Pylon-shaped id (40-char hex via `generateId()`), threads it
   * through the mutation args as `_optimisticId`, and the server
   * function honors it on `ctx.db.insert("Entity", { id, ... })`.
   * Because the optimistic ghost and the canonical row share the
   * same row_id, the WS broadcast that follows lands as a field-
   * level merge on top of the optimistic — no delete-then-replace
   * flash, no temp-row swap.
   */
  optimisticInsertWithId(entity: string, id: string, data: Row): void {
    if (!this.tables.has(entity)) {
      this.tables.set(entity, new Map());
    }
    this.keepServerRow(entity, id);
    this.tables.get(entity)!.set(id, { ...data, id });
    this.touch(entity, id);
    this.notify(entity);
  }

  /**
   * Roll back an optimistic insert without leaving a tombstone.
   *
   * Counterpart to `optimisticInsertWithId`. On rejection the ghost
   * row must go away, but we MUST NOT leave a tombstone — a future
   * legitimate insert with the same id (user retries, workflow
   * eventually creates the row) must not be blocked.
   * `optimisticDelete` records a MAX_SAFE_INTEGER tombstone, which is
   * the wrong semantic here; this is a plain remove.
   */
  rollbackOptimisticInsert(entity: string, id: string): void {
    const removed = this.tables.get(entity)?.delete(id);
    if (removed) {
      this.touch(entity, id);
      this.notify(entity);
    }
  }

  /** Apply an optimistic update. */
  optimisticUpdate(entity: string, id: string, data: Partial<Row>): void {
    const table = this.tables.get(entity);
    if (!table) return;
    const existing = table.get(id);
    if (existing) {
      this.keepServerRow(entity, id);
      table.set(id, { ...existing, ...data });
      this.touch(entity, id);
      this.notify(entity);
    }
  }

  /**
   * Undo a rejected optimistic update/delete by restoring the row to its
   * captured pre-mutation value and clearing any optimistic tombstone
   * for it. `failPushedMutation` calls this when the server rejects an
   * update (restore the prior field values) or a delete (bring the row
   * back AND un-fence it so the row — and any future server insert of
   * the id — isn't blocked by the lingering optimistic tombstone).
   *
   * `prev === null` means the row didn't exist before the mutation
   * (e.g. an update on a row that was itself an un-acked insert) — in
   * that case we just remove it + clear the fence.
   *
   * A REAL (server-issued) tombstone wins over the restore: if an
   * authoritative delete/revocation for this id landed on the applyQueue
   * while the rejected push was in flight (the opQueue and applyQueue run
   * independently), resurrecting `prev` here would briefly un-delete a row
   * the server says is gone — healed only at the next reconcile. So when a
   * server tombstone is present we drop the row and let the canonical
   * state stand; the failed mutation's own optimistic fence is cleared
   * regardless so a later legitimate re-create of the id isn't blocked.
   *
   * `prevSeq` is the row's `serverSeq` when `prev` was captured. When the
   * server wrote the row after that, `prev` is older than the server's
   * row, and the current row stays. Without `prevSeq` (a write from an
   * older client), a row re-created after a server delete stays.
   */
  restoreRow(entity: string, id: string, prev: Row | null, prevSeq?: number): void {
    // The failed mutation's own optimistic fence always clears.
    this.optimisticTombstones.get(entity)?.delete(id);
    if (this.deletedByServer(entity, id)) {
      // Server authoritatively removed this row mid-flight — its
      // deletion outranks our local rollback.
      this.tables.get(entity)?.delete(id);
      this.touch(entity, id);
      this.notify(entity);
      return;
    }
    const writtenSince =
      prevSeq !== undefined
        ? this.serverSeq(entity, id) > prevSeq
        : this.tombstones.get(entity)?.has(id) === true;
    if (writtenSince) {
      this.notify(entity);
      return;
    }
    this.putRow(entity, id, prev);
  }

  /** Set the row (or remove it, for `null`) and notify. */
  private putRow(entity: string, id: string, row: Row | null): void {
    if (row) {
      if (!this.tables.has(entity)) this.tables.set(entity, new Map());
      this.tables.get(entity)!.set(id, row);
    } else {
      this.tables.get(entity)?.delete(id);
    }
    this.touch(entity, id);
    this.notify(entity);
  }

  /**
   * Converge a row to a conflict's `server_row` ONLY when no strictly newer
   * live server event (`existingSeq > serverSeq`) or server tombstone has
   * already landed for this row. Always clears the rejected op's optimistic
   * delete fence. Returns `true` when the snapshot was applied.
   */
  applyConflictSnapshot(
    entity: string,
    id: string,
    serverRow: Row | null,
    serverSeq?: number,
  ): boolean {
    this.optimisticTombstones.get(entity)?.delete(id);
    const existingSeq = this.rowSeqs.get(entity)?.get(id);
    if (
      serverSeq !== undefined &&
      existingSeq !== undefined &&
      existingSeq > serverSeq
    ) {
      return false;
    }
    // A server delete at or after the snapshot's seq wins.
    const tombSeq = this.tombstones.get(entity)?.get(id);
    if (tombSeq !== undefined && (serverSeq === undefined || serverSeq <= tombSeq)) {
      return false;
    }
    // Recorded first: a subscriber that writes to the row on notify
    // captures this seq.
    if (serverSeq !== undefined) {
      this.recordRowSeq(entity, id, serverSeq);
    }
    this.setServerRow(entity, id, serverRow);
    this.putRow(entity, id, serverRow);
    return true;
  }

  /** Drop the guard an optimistic delete set, when that delete leaves the
   *  queue unsent. The row is not touched. */
  clearOptimisticDelete(entity: string, id: string): void {
    this.optimisticTombstones.get(entity)?.delete(id);
  }

  /** Apply an optimistic delete. Block any incoming insert/update
   *  for this id until the server's authoritative delete arrives. */
  optimisticDelete(entity: string, id: string): void {
    this.keepServerRow(entity, id);
    this.tables.get(entity)?.delete(id);
    if (!this.optimisticTombstones.has(entity)) {
      this.optimisticTombstones.set(entity, new Set());
    }
    this.optimisticTombstones.get(entity)!.add(id);
    this.touch(entity, id);
    this.notify(entity);
  }

  /**
   * Apply a reconcile result against the local replica. Reconcile is
   * "the server says these are the canonical rows right now" — it does
   * NOT carry per-event seqs. Distinct from `applyChange` (which
   * threads server-issued change events through a monotonic seq
   * guard + cursor advance).
   *
   * `tombstoneSeq` is the cursor at the start of the reconcile fetch.
   * - Upserts skip rows whose tombstone is fresher (would be stale
   *   resurrections of a later delete).
   * - Removals tombstone at `tombstoneSeq` so a later legitimate
   *   re-create (with a strictly greater seq) flows through.
   *
   * Cursor is NOT advanced — reconcile fabricates no real seqs, so
   * the engine's cursor stays pinned to the change-log position the
   * reconcile started from.
   */
  applyReconcileInMemory(
    entity: string,
    upserts: Row[],
    removalIds: string[],
    tombstoneSeq: number,
  ): ChangeEvent[] {
    if (!this.tables.has(entity)) this.tables.set(entity, new Map());
    const table = this.tables.get(entity)!;
    const applied: Array<{ id: string; row: Row }> = [];
    for (const row of upserts) {
      const id = (row as { id?: unknown }).id;
      if (typeof id !== "string" || id.length === 0) continue;
      // Treat the upsert as effective at `tombstoneSeq + 1`. Anything
      // tombstoned at a HIGHER seq is fresher and wins; the upsert is
      // a stale view that pre-dated the delete.
      if (this.isTombstoned(entity, id, tombstoneSeq + 1)) continue;
      const merged = { ...row, id };
      table.set(id, merged);
      this.setServerRow(entity, id, merged);
      this.recordReconciledAt(entity, id, tombstoneSeq);
      this.touch(entity, id);
      applied.push({ id, row: merged });
    }
    const removed: string[] = [];
    for (const id of removalIds) {
      if (this.reconcileRemove(entity, id, tombstoneSeq)) {
        removed.push(id);
      }
    }
    if (applied.length > 0 || removed.length > 0) this.notify(entity);
    return [
      ...applied.map(({ id, row }): ChangeEvent => ({
        seq: tombstoneSeq + 1,
        entity,
        row_id: id,
        kind: "insert",
        data: row,
        timestamp: "",
      })),
      ...removed.map((id): ChangeEvent => ({
        seq: tombstoneSeq,
        entity,
        row_id: id,
        kind: "delete",
        timestamp: "",
      })),
    ];
  }

  /** Apply and persist with the single-row fallback for standalone stores. */
  async applyReconcileBatch(
    entity: string,
    upserts: Row[],
    removalIds: string[],
    tombstoneSeq: number,
  ): Promise<void> {
    const changes = this.applyReconcileInMemory(
      entity, upserts, removalIds, tombstoneSeq,
    );
    if (this._persistFn) {
      for (const change of changes) await this._persistFn(change);
    }
  }


  /**
   * Drop every table + tombstone in-place, then notify. Used by the
   * sync engine's `resetReplica()` on identity flip (token or tenant
   * changed — the old replica reflects a different visible set).
   */
  clearAll(): void {
    this.resetVersion = ++this.revision;
    this.versions.clear();
    this.rowVersions.clear();
    this.rowSeqs.clear();
    this.reconciledAt.clear();
    this.serverRows.clear();
    this.tables.clear();
    this.tombstones.clear();
    this.optimisticTombstones.clear();
    this.notify();
  }
}
