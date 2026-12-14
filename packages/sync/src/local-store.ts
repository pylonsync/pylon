// ---------------------------------------------------------------------------
// In-memory replica of server state, with the local writes not yet on the
// server applied over it.
//
// Two layers:
// - server rows: what the server sent (change events, reconcile, conflict
//   snapshots). Only these are saved to disk (`_persistFn`). Tombstones and
//   row seqs describe this layer.
// - local writes: the writes not yet on the server, per row, in queue order.
//
// The rows a reader sees (`get`, `list`) are the server row with the row's
// local writes applied. Rejecting a write removes it and recomputes the row,
// so a rollback keeps every server change that arrived meanwhile.
// ---------------------------------------------------------------------------

import { advance, queueOrder } from "./queue-order";
import type { ChangeEvent, ClientChange, Row } from "./types";

/**
 * A local write applied over a row. A row's writes apply in this order:
 * - queued writes in queue order (`writeOrder`);
 * - a write outside the queue after every queued write that was applied
 *   before it (including ones that have left), and after every one
 *   restored from storage unless that puts it after a queued write made
 *   in this tab after it (see `arrange`).
 */
interface LocalWrite {
  opId: string;
  /** Queue time of a queued write (`PendingMutation.queuedAt`). For a
   *  write outside the queue, the store's clock when it was made. */
  at: number;
  /** Set when the write is first applied, and kept when it is applied
   *  again. */
  seq: number;
  /** Where a queued write came from when first applied (see
   *  `WriteSource`). */
  source: WriteSource;
  /** A queued write applied without a finite queue time: the store's
   *  clock gave `at`, and `seq` orders it among writes at the same time. */
  untimed?: boolean;
  kind: ClientChange["kind"];
  data?: Row;
  /** In the mutation queue. Other writes (a `useMutation` optimistic row)
   *  last until the row's next server change. */
  queued: boolean;
  /** The server applied the write at this seq. The write stays applied
   *  until the server row reaches the seq (its change event arrived). */
  ackedSeq?: number;
  /** A write outside the queue: the last, in queue order, of the queued
   *  writes applied before it that have left the row. It stays after the
   *  queued writes that sort before that one. */
  departed?: OrderKey;
  /** The same for stored writes that have left; this holds as the
   *  stored writes do (see `arrange`). */
  departedStored?: OrderKey;
}

/** What `writeOrder` compares. */
type OrderKey = Pick<LocalWrite, "at" | "opId" | "seq" | "untimed">;

/**
 * Where a queued write comes from:
 * - `local`: made in this tab, applied when it was made;
 * - `stored`: read from the stored queue, so made before the writes this
 *   store holds;
 * - `forwarded`: made in another tab and applied when this tab read or
 *   mirrored the queue; it can be older or newer than the writes here.
 * `true` means `stored` and `false` means `local`.
 */
export type WriteSource = "local" | "stored" | "forwarded";

function sourceOf(source: boolean | WriteSource): WriteSource {
  if (source === true) return "stored";
  if (source === false) return "local";
  return source;
}

/** A queued write, as `applyPendingWrite` takes it. */
export interface QueuedWrite {
  id: string;
  change: ClientChange;
  queuedAt?: number;
}

export class LocalStore {
  /** Server rows. */
  private server: Map<string, Map<string, Row>> = new Map();
  /** Rows as readers see them: the server row with its local writes. A row
   *  without local writes is the server row object itself. */
  private tables: Map<string, Map<string, Row>> = new Map();
  /** Local writes per row, in the order they apply. */
  private writes: Map<string, Map<string, LocalWrite[]>> = new Map();
  /** `entity\u0000id` of rows with an acknowledged write still applied. */
  private ackedRows = new Set<string>();
  private unqueuedCount = 0;
  /** Source of `LocalWrite.seq`. */
  private writeSeq = 0;
  /** The latest queue time of a queued write applied here. */
  private lastAt = 0;
  /**
   * `(entity, row_id) → deletedAt seq`. A row in this map has been
   * deleted; any insert/update event older than its tombstone seq is
   * ignored so an out-of-order replay can't resurrect it. Without
   * this, a delete followed by a reconnect-driven replay of the
   * original insert would re-materialize the row.
   */
  private tombstones: Map<string, Map<string, number>> = new Map();
  private listeners = new Map<(entity?: string) => void, string | undefined>();
  private globalListeners = new Set<() => void>();
  private versions = new Map<string, number>();
  private rowVersions = new Map<string, Map<string, number>>();
  /** Highest server seq applied to `(entity, id)` via `applyChange` or conflict convergence. */
  private rowSeqs = new Map<string, Map<string, number>>();
  /** The fetch cursor of the last reconcile that wrote each row. Kept
   *  apart from `rowSeqs` (the base for conflict checks): the cursor can
   *  be past the row's real version. */
  private reconciledAt = new Map<string, Map<string, number>>();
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

  /** The server's version of a row, without local writes. */
  serverGet(entity: string, id: string): Row | null {
    return this.server.get(entity)?.get(id) ?? null;
  }

  /**
   * Ids a reconcile of `entity` compares with the server's set: the
   * server rows, and rows shown only by a write outside the mutation
   * queue (a stale `useMutation` optimistic row goes when the server does
   * not have it).
   */
  reconcileIds(entity: string): string[] {
    const ids = new Set(this.server.get(entity)?.keys() ?? []);
    for (const [id, ws] of this.writes.get(entity) ?? []) {
      if (ws.some((w) => !w.queued)) ids.add(id);
    }
    return [...ids];
  }

  /** Snapshot of every entity name with at least one local row. Used
   *  by `SyncEngine.reconcile` to know which tables to diff against
   *  server truth. */
  entityNames(): string[] {
    const names = new Set<string>();
    for (const [name, table] of this.tables) {
      if (table.size > 0) names.add(name);
    }
    for (const [name, table] of this.server) {
      if (table.size > 0) names.add(name);
    }
    return [...names];
  }

  /** Total rows held across all entity tables — the local replica size.
   *  Read by the dev HUD's sync row. */
  size(): number {
    let n = 0;
    for (const table of this.tables.values()) n += table.size;
    return n;
  }

  // -------------------------------------------------------------------------
  // Visible rows
  // -------------------------------------------------------------------------

  /** Recompute the row readers see from the server row and the row's
   *  local writes. Does not notify. */
  private refresh(entity: string, id: string): void {
    const base = this.server.get(entity)?.get(id) ?? null;
    const ws = this.writes.get(entity)?.get(id);
    let row: Row | null = base;
    for (const w of ws ?? []) row = applyWrite(row, w, id);
    this.show(entity, id, row);
  }

  /** Set the row readers see. Does not notify. */
  private show(entity: string, id: string, row: Row | null): void {
    let table = this.tables.get(entity);
    if (row) {
      if (!table) {
        table = new Map();
        this.tables.set(entity, table);
      }
      table.set(id, row);
    } else {
      table?.delete(id);
    }
    this.touch(entity, id);
  }

  private writesOn(entity: string, id: string): LocalWrite[] | undefined {
    return this.writes.get(entity)?.get(id);
  }

  /** Replace the row's writes. An empty list removes the entry. */
  private setWrites(entity: string, id: string, ws: LocalWrite[]): void {
    let map = this.writes.get(entity);
    if (ws.length === 0) {
      map?.delete(id);
      if (map?.size === 0) this.writes.delete(entity);
      this.ackedRows.delete(`${entity}\u0000${id}`);
      return;
    }
    if (!map) {
      map = new Map();
      this.writes.set(entity, map);
    }
    map.set(id, ws);
    if (!ws.some((w) => w.ackedSeq !== undefined)) this.ackedRows.delete(`${entity}\u0000${id}`);
  }

  private addWrite(
    entity: string,
    id: string,
    write: Omit<LocalWrite, "seq" | "source">,
    source: WriteSource = "local",
  ): void {
    if (!write.queued) {
      // A write outside the queue has a new op id, no acked seq, and goes
      // last: append it in place.
      const entry: LocalWrite = { ...write, seq: ++this.writeSeq, source };
      const held = this.writesOn(entity, id);
      if (held) held.push(entry);
      else this.setWrites(entity, id, [entry]);
      this.show(entity, id, applyWrite(this.tables.get(entity)?.get(id) ?? null, entry, id));
      return;
    }
    const ws = [...(this.writesOn(entity, id) ?? [])];
    const same = ws.findIndex((w) => w.opId === write.opId);
    const entry: LocalWrite =
      same === -1
        ? { ...write, seq: ++this.writeSeq, source }
        : { ...write, seq: ws[same]!.seq, source: ws[same]!.source };
    if (same !== -1) ws.splice(same, 1);
    // A new write goes last when it is queued after every queued write
    // (held or departed) and not stored (see `arrange`).
    const sortsAfter = (w: LocalWrite) => {
      if (w.queued) return writeOrder(w, entry) > 0;
      // A forwarded write queued before a write outside the queue was made.
      if (entry.source === "forwarded" && entry.at < w.at) return true;
      if (w.departed !== undefined && writeOrder(w.departed, entry) > 0) return true;
      // A write made here later stays over the write outside the queue.
      return entry.source !== "local" && w.departedStored !== undefined && writeOrder(w.departedStored, entry) > 0;
    };
    const last = same === -1 && entry.source !== "stored" && !ws.some(sortsAfter);
    ws.push(entry);
    this.setWrites(entity, id, last ? ws : arrange(ws));
    if (last) {
      // The row readers see gets just this write.
      this.show(entity, id, applyWrite(this.tables.get(entity)?.get(id) ?? null, entry, id));
    } else {
      this.refresh(entity, id);
    }
  }

  /**
   * Show a queued write over its row, in queue order (`queuedAt`, then
   * the op id). Without a queue time it goes after every queued write so
   * far, and a write that is not stored no earlier than now.
   * Applying the same op id again replaces the earlier copy.
   * `source`: where the write comes from (`WriteSource`); it has no
   * effect on a write already applied.
   */
  applyPendingWrite(m: QueuedWrite, source: boolean | WriteSource = "local"): void {
    this.addQueued(m, sourceOf(source));
    this.notify(m.change.entity);
  }

  /**
   * `applyPendingWrite` for each write, with one notification after all
   * of them: readers never see a row with part of the queue applied.
   * `source` is for all of them, or says per write.
   */
  applyPendingWrites<W extends QueuedWrite>(
    writes: W[],
    source: boolean | WriteSource | ((m: W) => boolean | WriteSource) = "local",
  ): void {
    // Everything is worked out before the first write changes the store.
    const flags = writes.map((m) => sourceOf(typeof source === "function" ? source(m) : source));
    const entities = new Set<string>();
    const rowKey = (m: QueuedWrite) => `${m.change.entity}\u0000${m.change.row_id}`;
    // Per row: its writes with the batch's writes added (by op id, as
    // `addWrite` does) and the batch's writes in order. Times are worked
    // out in batch order, as one write at a time would.
    const rows = new Map<
      string,
      {
        entity: string;
        id: string;
        ws: LocalWrite[];
        at: Map<string, number>;
        added: Array<{ write: Omit<LocalWrite, "seq" | "source">; source: WriteSource }>;
        updatesOnly: boolean;
      }
    >();
    writes.forEach((m, i) => {
      const { entity, row_id: id } = m.change;
      entities.add(entity);
      const key = rowKey(m);
      let row = rows.get(key);
      if (!row) {
        const ws = [...(this.writesOn(entity, id) ?? [])];
        row = {
          entity,
          id,
          ws,
          at: new Map(ws.map((w, k) => [w.opId, k])),
          added: [],
          updatesOnly: ws.every((w) => w.kind === "update"),
        };
        rows.set(key, row);
      }
      const { ws, at, added } = row;
      const write = this.queuedWrite(m, flags[i]!, (opId) => {
        const k = at.get(opId);
        return k === undefined ? undefined : ws[k];
      });
      added.push({ write, source: flags[i]! });
      if (write.kind !== "update") row.updatesOnly = false;
      const same = at.get(write.opId);
      if (same === undefined) {
        at.set(write.opId, ws.length);
        ws.push({ ...write, seq: 0, source: flags[i]! });
      } else {
        ws[same] = { ...write, seq: ws[same]!.seq, source: ws[same]!.source };
      }
    });
    // A row whose writes, before and during the batch, are all updates
    // is shown or not as its server row is, whatever the order of its
    // writes: it gets its writes at once and is arranged and shown once. Other rows take their writes
    // one at a time, in batch order, so rows appear in the order one
    // write at a time gives.
    const once = new Set<string>();
    for (const [key, row] of rows) {
      if (row.added.length > 1 && row.updatesOnly) once.add(key);
    }
    writes.forEach((m) => {
      const key = rowKey(m);
      const row = rows.get(key)!;
      if (once.has(key)) return;
      const next = row.added.shift()!;
      this.addWrite(row.entity, row.id, next.write, next.source);
    });
    for (const key of once) {
      const { entity, id, added } = rows.get(key)!;
      const ws = [...(this.writesOn(entity, id) ?? [])];
      const index = new Map(ws.map((w, k) => [w.opId, k]));
      for (const { write, source } of added) {
        const same = index.get(write.opId);
        if (same === undefined) {
          index.set(write.opId, ws.length);
          ws.push({ ...write, seq: ++this.writeSeq, source });
        } else {
          // Applied again: it keeps its seq and source.
          ws[same] = { ...write, seq: ws[same]!.seq, source: ws[same]!.source };
        }
      }
      this.setWrites(entity, id, arrange(ws));
      this.refresh(entity, id);
    }
    this.notifyEntities(entities);
  }

  /** The write the store holds for `m`, if it applied `m` before. */
  private held(m: QueuedWrite, opId: string): LocalWrite | undefined {
    return this.writesOn(m.change.entity, m.change.row_id)?.find((w) => w.opId === opId);
  }

  /**
   * A write without a finite queue time is ordered by when the store first
   * applied it: it gets a time from the store's clock and goes after the
   * writes at that time (see `writeOrder`). Applied again without one, a
   * write keeps the time and place it had. The engines give every queued
   * write a time; this covers direct callers.
   */
  private addQueued(m: QueuedWrite, source: WriteSource): void {
    const { entity, row_id: id } = m.change;
    this.addWrite(entity, id, this.queuedWrite(m, source, (opId) => this.held(m, opId)), source);
  }

  /** The write for queued write `m`; `held` finds a write the row holds
   *  by op id. Moves the store's clock to its time. */
  private queuedWrite(
    m: QueuedWrite,
    source: WriteSource,
    held: (opId: string) => LocalWrite | undefined,
  ): Omit<LocalWrite, "seq" | "source"> {
    const { kind, data } = m.change;
    // Any finite time orders writes here (the ±2^52 ms bound is for the
    // stored queue).
    const queuedAt = m.queuedAt !== undefined && Number.isFinite(m.queuedAt) ? m.queuedAt : undefined;
    const before = queuedAt === undefined ? held(m.id) : undefined;
    const untimed = queuedAt === undefined && (before === undefined || before.untimed === true);
    const at =
      queuedAt ??
      before?.at ??
      (source === "stored" ? advance(this.lastAt) : Math.max(Date.now(), advance(this.lastAt)));
    this.lastAt = Math.max(this.lastAt, at);
    return {
      opId: m.id,
      at,
      kind,
      ...(data ? { data } : {}),
      queued: true,
      ...(untimed ? { untimed: true } : {}),
    };
  }


  /** Stop showing a write: the server rejected it, or it left the queue
   *  unsent. The row goes back to the server row with the other writes. */
  dropWrite(entity: string, id: string, opId: string): void {
    const ws = this.writesOn(entity, id);
    if (!ws?.some((w) => w.opId === opId)) return;
    this.setWrites(entity, id, leave(ws, (w) => w.opId === opId));
    this.refresh(entity, id);
    this.notify(entity);
  }

  /**
   * The server applied a write at `seq`. It stays applied until the
   * server row reaches `seq` (`applyChange` of its event, a reconcile at
   * or past it, or `releaseAcked`). Without a seq it goes at once.
   */
  ackWrite(entity: string, id: string, opId: string, seq?: number): void {
    const ws = this.writesOn(entity, id);
    const w = ws?.find((x) => x.opId === opId);
    if (!ws || !w) return;
    if (seq === undefined || this.serverSeq(entity, id) >= seq) {
      this.dropWrite(entity, id, opId);
      return;
    }
    w.ackedSeq = seq;
    this.ackedRows.add(`${entity}\u0000${id}`);
  }

  /** The cursor reached `cursor`: every change up to it is in the server
   *  rows, so acknowledged writes at or before it stop being applied. */
  releaseAcked(cursor: number): void {
    const changed = new Set<string>();
    for (const key of [...this.ackedRows]) {
      const sep = key.indexOf("\u0000");
      const entity = key.slice(0, sep);
      const id = key.slice(sep + 1);
      if (this.releaseRowAcked(entity, id, cursor)) changed.add(entity);
    }
    this.notifyEntities(changed);
  }

  /** Drop the row's acknowledged writes at or before `seq`. Does not
   *  notify. Returns whether any went. */
  private releaseRowAcked(entity: string, id: string, seq: number): boolean {
    const ws = this.writesOn(entity, id);
    if (!ws) return false;
    const gone = (w: LocalWrite) => w.ackedSeq !== undefined && w.ackedSeq <= seq;
    if (!ws.some(gone)) return false;
    this.setWrites(entity, id, leave(ws, gone));
    this.refresh(entity, id);
    return true;
  }

  /** Writes outside the mutation queue last until the row's next server
   *  change. Does not notify. */
  private releaseUnqueued(entity: string, id: string): void {
    const ws = this.writesOn(entity, id);
    if (!ws?.some((w) => !w.queued)) return;
    this.setWrites(entity, id, ws.filter((w) => w.queued));
  }

  /** Add a write outside the mutation queue, after every write so far. */
  private addUnqueued(entity: string, id: string, kind: ClientChange["kind"], data?: Row): void {
    this.addWrite(entity, id, {
      opId: `local_${++this.unqueuedCount}`,
      at: Math.max(Date.now(), this.lastAt),
      kind,
      ...(data ? { data } : {}),
      queued: false,
    });
    this.notify(entity);
  }

  /** Apply an optimistic insert. Returns a temporary id. */
  optimisticInsert(entity: string, data: Row): string {
    const tempId = `_pending_${Date.now()}_${Math.random().toString(36).slice(2)}`;
    this.addUnqueued(entity, tempId, "insert", { id: tempId, ...data });
    return tempId;
  }

  /**
   * Show a row that a server call is about to create, under a
   * caller-provided id.
   *
   * Used by `useMutation({ optimistic })`: the React hook generates a
   * Pylon-shaped id (40-char hex via `generateId()`), threads it
   * through the mutation args as `_optimisticId`, and the server
   * function honors it on `ctx.db.insert("Entity", { id, ... })`.
   * Because the optimistic row and the server row share the row id,
   * the server's insert replaces it in place. The optimistic row lasts
   * until that change arrives, or `rollbackOptimisticInsert`.
   */
  optimisticInsertWithId(entity: string, id: string, data: Row): void {
    this.addUnqueued(entity, id, "insert", { ...data, id });
  }

  /** Remove the optimistic rows `optimisticInsertWithId` showed for `id`.
   *  Leaves no tombstone: a later insert of the id goes in. */
  rollbackOptimisticInsert(entity: string, id: string): void {
    const ws = this.writesOn(entity, id);
    if (!ws?.some((w) => !w.queued && w.kind === "insert")) return;
    this.setWrites(entity, id, ws.filter((w) => w.queued || w.kind !== "insert"));
    this.refresh(entity, id);
    this.notify(entity);
  }

  /** Show an update outside the mutation queue. It lasts until the row's
   *  next server change. */
  optimisticUpdate(entity: string, id: string, data: Partial<Row>): void {
    if (!this.tables.get(entity)?.has(id)) return;
    this.addUnqueued(entity, id, "update", data as Row);
  }

  /** Hide a row outside the mutation queue. It stays hidden until the
   *  row's next server change. */
  optimisticDelete(entity: string, id: string): void {
    this.addUnqueued(entity, id, "delete");
  }

  // -------------------------------------------------------------------------
  // Server rows
  // -------------------------------------------------------------------------

  private setServerRow(entity: string, id: string, row: Row | null): void {
    let table = this.server.get(entity);
    if (row) {
      if (!table) {
        table = new Map();
        this.server.set(entity, table);
      }
      table.set(id, row);
    } else {
      table?.delete(id);
    }
  }

  /**
   * Remove a row whose absence was confirmed by the server-truth
   * reconciler. Records a tombstone at `tombstoneSeq` so a stale
   * insert/update replayed afterwards (e.g. a slow WS frame) can't
   * resurrect it. Callers pass the current sync cursor — any future
   * change events have higher seqs and pass the tombstone check,
   * while older replays are filtered. Also drops writes outside the
   * mutation queue on the row. Returns whether the server row or such a
   * write went.
   */
  reconcileRemove(entity: string, id: string, tombstoneSeq: number): boolean {
    const hadServerRow = this.server.get(entity)?.has(id) === true;
    const hadUnqueued = this.writesOn(entity, id)?.some((w) => !w.queued) === true;
    if (!hadServerRow && !hadUnqueued) return false;
    this.setServerRow(entity, id, null);
    if (hadServerRow) this.recordTombstone(entity, id, tombstoneSeq);
    this.releaseUnqueued(entity, id);
    this.refresh(entity, id);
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
   * Returns true if the server row or the shown row went; the
   * tombstone is recorded regardless.
   */
  revokeRow(entity: string, id: string, tombstoneSeq: number): boolean {
    const shown = this.tables.get(entity)?.has(id) === true;
    const hadServerRow = this.server.get(entity)?.has(id) === true;
    this.setServerRow(entity, id, null);
    this.recordTombstone(entity, id, tombstoneSeq);
    this.refresh(entity, id);
    return hadServerRow || (shown && !this.tables.get(entity)?.has(id));
  }

  private isTombstoned(entity: string, id: string, at_seq?: number): boolean {
    const tombSeq = this.tombstones.get(entity)?.get(id);
    if (tombSeq === undefined) return false;
    // No-seq caller means "this change has no provenance" — treat as
    // older than any tombstone (safer default than admitting it).
    if (at_seq === undefined) return true;
    return at_seq < tombSeq;
  }

  private recordTombstone(entity: string, id: string, seq: number): void {
    if (!this.tombstones.has(entity)) {
      this.tombstones.set(entity, new Map());
    }
    const existing = this.tombstones.get(entity)!.get(id);
    if (existing === undefined || seq > existing) {
      this.tombstones.get(entity)!.set(id, seq);
    }
  }

  /** Apply a change event to the server rows. Does not notify. */
  applyChange(change: ChangeEvent): void {
    const { entity, row_id: id } = change;
    // Drop insert/update events that arrive AFTER a delete for the
    // same row. The tombstone map records the seq of the delete;
    // anything strictly older is a stale resurrect.
    if (
      (change.kind === "insert" || change.kind === "update") &&
      this.isTombstoned(entity, id, change.seq)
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
          this.setServerRow(entity, id, { ...change.data, id });
        }
        break;
      case "update":
        if (change.data) {
          const existing = this.server.get(entity)?.get(id) ?? { id };
          this.setServerRow(entity, id, { ...existing, ...change.data, id });
        }
        break;
      case "delete":
        this.setServerRow(entity, id, null);
        this.recordTombstone(entity, id, change.seq);
        break;
    }
    this.recordRowSeq(entity, id, change.seq);
    if (this.writes.get(entity)?.has(id)) {
      this.releaseUnqueued(entity, id);
      this.releaseRowAcked(entity, id, this.serverSeq(entity, id));
    }
    this.refresh(entity, id);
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
        void this._persistFn(this.serverRowFor(change));
      }
    }
  }

  /**
   * Apply to memory and notify once, WITHOUT persisting. Returns each
   * change with `data` set to the full server row (deletes unchanged),
   * ready to write to disk. The engine uses it to write a whole batch in
   * one transaction (`ReplicaPersistence.saveBatch`).
   */
  applyInMemory(changes: ChangeEvent[]): ChangeEvent[] {
    for (const change of changes) {
      this.applyChange(change);
    }
    this.notifyEntities(new Set(changes.map((change) => change.entity)));
    return changes.map((c) => this.serverRowFor(c));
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
        const result = this._persistFn(this.serverRowFor(change));
        if (result instanceof Promise) {
          const durable = await result;
          if (durable === false) allDurable = false;
        }
      }
    }
    return allDurable;
  }

  /**
   * Reshape a change event so its `data` is the whole server row after
   * `applyChange` merged the patch. Persistence callers (IndexedDB) save
   * the full row. Local writes are never part of it. Deletes pass
   * through untouched.
   */
  private serverRowFor(change: ChangeEvent): ChangeEvent {
    if (change.kind === "delete") return change;
    const row = this.server.get(change.entity)?.get(change.row_id);
    if (!row) return change;
    return { ...change, data: row };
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

  /**
   * Converge the server row to a conflict's `server_row` ONLY when no
   * strictly newer live server event (`existingSeq > serverSeq`) or a
   * server tombstone at or after `serverSeq` has already landed for this
   * row. Returns `true` when the snapshot was applied. The rejected
   * write is dropped separately (`dropWrite`).
   */
  applyConflictSnapshot(
    entity: string,
    id: string,
    serverRow: Row | null,
    serverSeq?: number,
  ): boolean {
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
    this.setServerRow(entity, id, serverRow ? { ...serverRow, id } : null);
    // Acknowledged writes the snapshot already holds.
    if (serverSeq !== undefined) this.releaseRowAcked(entity, id, serverSeq);
    this.refresh(entity, id);
    this.notify(entity);
    return true;
  }

  /**
   * Apply a reconcile result to the server rows. Reconcile is "the
   * server says these are the canonical rows right now" — it does NOT
   * carry per-event seqs. Distinct from `applyChange` (which threads
   * server-issued change events through a monotonic seq guard + cursor
   * advance). Local writes stay applied over the rows.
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
    const applied: Array<{ id: string; row: Row }> = [];
    for (const row of upserts) {
      const id = (row as { id?: unknown }).id;
      if (typeof id !== "string" || id.length === 0) continue;
      // Treat the upsert as effective at `tombstoneSeq + 1`. Anything
      // tombstoned at a HIGHER seq is fresher and wins; the upsert is
      // a stale view that pre-dated the delete.
      if (this.isTombstoned(entity, id, tombstoneSeq + 1)) continue;
      const merged = { ...row, id };
      this.setServerRow(entity, id, merged);
      this.recordReconciledAt(entity, id, tombstoneSeq);
      if (this.writes.get(entity)?.has(id)) {
        this.releaseUnqueued(entity, id);
        this.releaseRowAcked(entity, id, tombstoneSeq);
      }
      this.refresh(entity, id);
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
   * Drop every row, local write and tombstone in-place, then notify.
   * Used by the sync engine's `resetReplica()` on identity flip (token
   * or tenant changed — the old replica reflects a different visible
   * set). The engine applies the queued writes it keeps again.
   */
  clearAll(): void {
    this.resetVersion = ++this.revision;
    this.versions.clear();
    this.rowVersions.clear();
    this.rowSeqs.clear();
    this.reconciledAt.clear();
    this.server.clear();
    this.tables.clear();
    this.writes.clear();
    this.lastAt = 0;
    this.ackedRows.clear();
    this.tombstones.clear();
    this.notify();
  }
}

/** The row with one local write applied. */
function applyWrite(row: Row | null, w: LocalWrite, id: string): Row | null {
  if (w.kind === "delete") return null;
  if (w.kind === "update") return row ? { ...row, ...(w.data ?? {}), id } : null;
  return { ...(row ?? {}), ...(w.data ?? {}), id };
}

/** How many of `queued` (in `writeOrder`) sort before `key`. */
/** How many of `queued` (in queue order) have a queue time before `at`. */
function queuedBefore(queued: LocalWrite[], at: number): number {
  let lo = 0;
  let hi = queued.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (queued[mid]!.at < at) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

function sortBefore(queued: LocalWrite[], key: OrderKey): number {
  let lo = 0;
  let hi = queued.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (writeOrder(queued[mid]!, key) < 0) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** How many entries of `sorted` (ascending by seq) have a seq below `seq`. */
function countBelow(sorted: Array<{ seq: number }>, seq: number): number {
  let lo = 0;
  let hi = sorted.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (sorted[mid]!.seq < seq) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/**
 * Queue order for held writes: by `at`; at the same time, writes with a
 * queue time by `opId` (as the mutation queue orders them), then untimed
 * writes in the order the store first applied them.
 */
function writeOrder(a: OrderKey, b: OrderKey): number {
  if (a.at !== b.at) return a.at - b.at;
  if (a.untimed && b.untimed) return a.seq - b.seq;
  if (a.untimed) return 1;
  if (b.untimed) return -1;
  return queueOrder(a.at, a.opId, b.at, b.opId);
}

/**
 * The row's writes (`ws`, in order) without the ones `gone` picks, in
 * order. A write outside the queue records, as `departed`, the last
 * leaving queued write applied before it and, as `departedStored`, the
 * last leaving stored write, so it keeps its place.
 */
function leave(ws: LocalWrite[], gone: (w: LocalWrite) => boolean): LocalWrite[] {
  const left: LocalWrite[] = [];
  const kept: LocalWrite[] = [];
  let outside = false;
  for (const w of ws) {
    if (!gone(w)) {
      kept.push(w);
      outside ||= !w.queued;
    } else if (w.queued) {
      left.push(w);
    }
  }
  // Without queued writes leaving, or without writes outside the queue,
  // the rest stay in order.
  if (left.length === 0 || !outside) return kept;
  // The leaving queued writes by seq, with the latest in queue order
  // among the first k. Every write applied before a write outside the
  // queue applies before it, so `departed` is the latest of the leaving
  // writes with a lower seq.
  const bySeq = left.map((w, rank) => ({ seq: w.seq, rank })).sort((a, b) => a.seq - b.seq);
  // Keys without the writes' data, so a write that left is not kept.
  const keys = left.map(({ at, opId, seq, untimed }): OrderKey => ({ at, opId, seq, untimed }));
  const latestUpTo: number[] = [];
  bySeq.forEach((q, k) => latestUpTo.push(Math.max(q.rank, k > 0 ? latestUpTo[k - 1]! : -1)));
  // Stored writes hold for every write outside the queue (see `arrange`),
  // also where a later local write kept it under them.
  let lastStored: OrderKey | undefined;
  for (let k = left.length - 1; k >= 0 && lastStored === undefined; k--) {
    if (left[k]!.source === "stored") lastStored = keys[k];
  }
  // Writes outside the queue mostly share anchors: reuse the last result.
  const departed = laterOnce();
  const departedStored = laterOnce();
  for (const w of kept) {
    if (w.queued) continue;
    // The store's writes are its own: the anchors change in place.
    const c = countBelow(bySeq, w.seq);
    w.departed = departed(w.departed, c > 0 ? keys[latestUpTo[c - 1]!] : undefined);
    w.departedStored = departedStored(w.departedStored, lastStored);
  }
  return arrange(kept);
}


/** `later`, remembering its last answer. */
function laterOnce(): (held: OrderKey | undefined, left: OrderKey | undefined) => OrderKey | undefined {
  let lastHeld: OrderKey | undefined;
  let lastLeft: OrderKey | undefined;
  let answer: OrderKey | undefined;
  let primed = false;
  return (held, left) => {
    if (!primed || held !== lastHeld || left !== lastLeft) {
      answer = later(held, left);
      lastHeld = held;
      lastLeft = left;
      primed = true;
    }
    return answer;
  };
}

/** The later of `held` and `left` in queue order. */
function later(held: OrderKey | undefined, left: OrderKey | undefined): OrderKey | undefined {
  if (left === undefined || (held !== undefined && writeOrder(left, held) < 0)) return held;
  return left;
}

/**
 * The order a row's writes apply in (see `LocalWrite`): queued writes in
 * queue order, and each write outside the queue after the earlier writes
 * outside the queue and after every queued write applied before it (those
 * existed when it was made), or sorting before one that did and has left.
 * It also goes after every stored queued write, but not past the first
 * queued write made in this tab after it (`local` and applied later).
 */
function arrange(ws: LocalWrite[]): LocalWrite[] {
  const queued = ws.filter((w) => w.queued).sort(writeOrder);
  const unqueued = ws.filter((w) => !w.queued).sort((a, b) => a.seq - b.seq);
  if (unqueued.length === 0) return queued;
  // How many queued writes go before each write outside the queue: past
  // every one applied before it; past every stored one and every
  // forwarded one queued before it was made, but not past the first one
  // made in this tab after it.
  let afterRestored = 0;
  queued.forEach((q, i) => {
    if (q.source === "stored") afterRestored = i + 1;
  });
  // Per k: the place after the last forwarded write among the first k
  // (empty without forwarded writes).
  const afterForwarded: number[] = [];
  if (queued.some((q) => q.source === "forwarded")) {
    afterForwarded.push(0);
    queued.forEach((q, i) => afterForwarded.push(q.source === "forwarded" ? i + 1 : afterForwarded[i]!));
  }
  const bySeq = queued.map((q, i) => ({ seq: q.seq, i, source: q.source })).sort((a, b) => a.seq - b.seq);
  const localLater = bySeq.filter((q) => q.source === "local");
  // Largest position among the first k queued writes by seq; smallest
  // among the local writes from k on.
  const maxUpTo: number[] = [];
  bySeq.forEach((q, k) => maxUpTo.push(Math.max(q.i, k > 0 ? maxUpTo[k - 1]! : -1)));
  const minFrom: number[] = new Array(localLater.length);
  for (let k = localLater.length - 1; k >= 0; k--) {
    minFrom[k] = Math.min(localLater[k]!.i, k + 1 < localLater.length ? minFrom[k + 1]! : queued.length);
  }
  // Writes outside the queue share anchor objects (see `leave`): one
  // search per anchor.
  const placeOf = new Map<OrderKey, number>();
  let lastKey: OrderKey | undefined;
  let lastPlace = 0;
  const sortedBefore = (key: OrderKey | undefined) => {
    if (key === undefined) return 0;
    if (key === lastKey) return lastPlace;
    let at = placeOf.get(key);
    if (at === undefined) placeOf.set(key, (at = sortBefore(queued, key)));
    lastKey = key;
    lastPlace = at;
    return at;
  };
  const before = unqueued.map((u) => {
    const applied = countBelow(bySeq, u.seq);
    const later = countBelow(localLater, u.seq);
    const appliedBefore = Math.max(applied > 0 ? maxUpTo[applied - 1]! + 1 : 0, sortedBefore(u.departed));
    const bound = later < localLater.length ? minFrom[later]! : queued.length;
    const afterStored = Math.max(
      afterRestored,
      sortedBefore(u.departedStored),
      afterForwarded.length === 0 ? 0 : afterForwarded[queuedBefore(queued, u.at)]!,
    );
    return Math.max(appliedBefore, Math.min(afterStored, bound));
  });
  const out: LocalWrite[] = [];
  let q = 0;
  let floor = 0;
  unqueued.forEach((u, k) => {
    floor = Math.max(floor, before[k]!);
    while (q < floor) out.push(queued[q++]!);
    out.push(u);
  });
  while (q < queued.length) out.push(queued[q++]!);
  return out;
}
