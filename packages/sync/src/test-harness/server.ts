// In-memory "server" for the sync test harness. Holds the canonical
// row set + session state and produces the JSON responses the engine
// expects from /api/auth/me, /api/sync/pull, /api/entities/<E>/cursor,
// and /api/sync/push.
//
// Intentionally tiny — every interesting case is expressed in test
// code (`server.insert(...)`, `server.setTenant(...)`) rather than
// behind layers of stubs. The cost: no policy DSL, no SQL query
// language. We model "this row is visible to this caller" as
// `visibleRows(entity, auth)` — the test seeds rows and decides what
// the caller can see for each scenario.

import type { ChangeEvent, Row, SyncCursor } from "../types";

export interface ServerSession {
  token: string;
  userId: string | null;
  tenantId: string | null;
  isAdmin: boolean;
  roles: string[];
}

export interface AuthContext {
  userId: string | null;
  tenantId: string | null;
  isAdmin: boolean;
  roles: string[];
}

export interface VisibilityFilter {
  /** Return the subset of `rows` the given auth context can see for
   *  this entity. Default: every row, so tests that don't care about
   *  policy just pass. Tests that DO care can pass a custom filter to
   *  exercise the "session changed mid-fetch" path. */
  (entity: string, rows: Row[], auth: AuthContext): Row[];
}

export const defaultVisibilityFilter: VisibilityFilter = (_e, rows) => rows;

/** Hook fired right before `/api/entities/<E>/cursor` serializes its
 *  response. Lets a scenario flip server state (e.g., `setTenant`) so
 *  the engine sees a different session signature on apply than on
 *  fetch — the canonical race the reconcile session-guard pins.
 *  Receives the same auth context the visibility filter uses.
 *  Returning a Promise makes the fetch await — useful for landing a
 *  session refresh in flight before the response serializes. */
export type BeforeListEntityHook = (
  entity: string,
  auth: AuthContext,
) => void | Promise<void>;

/** Hook fired right before `/api/sync/pull` serializes its response.
 *  Same role as `beforeListEntityRows` but on the pull path. */
export type BeforePullHook = (
  auth: AuthContext,
  since: number,
) => void | Promise<void>;

/** Field projector — strips fields from a row before it leaves the
 *  server. Models the `serverOnly` projection in production: the
 *  field exists in the canonical row but is never wired to a client. */
export type FieldProjector = (entity: string, row: Row) => Row;

export const identityProjector: FieldProjector = (_e, row) => row;

export interface TestServerOptions {
  /** Override visibility per-entity (tenant scoping, RLS, etc.). */
  visible?: VisibilityFilter;
  /** Mid-fetch hook for the entity-cursor path. */
  beforeListEntityRows?: BeforeListEntityHook;
  /** Mid-fetch hook for the sync-pull path. */
  beforePull?: BeforePullHook;
  /** Strip fields from rows on the way to the wire (mimics serverOnly). */
  projectRow?: FieldProjector;
}

/** Subscribers attached to WS connections — receive every change
 *  event we append to the log, plus session-changed envelopes. */
/** Gets each frame for a socket: an object, or raw text for a frame the
 *  server sends corrupted (`corruptNextBroadcast`). */
export type ServerSubscriber = (msg: Record<string, unknown> | string) => void;

export class TestServer {
  private sessions = new Map<string, ServerSession>();
  private rows = new Map<string, Map<string, Row>>(); // entity → id → row
  private log: ChangeEvent[] = [];
  private subscribers = new Map<string, Set<ServerSubscriber>>(); // userId → subs
  private visible: VisibilityFilter;
  private beforeListEntityHook?: BeforeListEntityHook;
  private beforePullHook?: BeforePullHook;
  private project: FieldProjector;
  private nextSeq = 0;
  /** When set, the next pull() returns this status instead of normal.
   *  Used to simulate 410 RESYNC_REQUIRED and similar transient errors. */
  private nextPullStatus: number | null = null;
  /** When true, every DELTA pull (since > 0) 410s, but a snapshot pull
   *  (since = 0) succeeds. Simulates a horizontally-scaled deployment
   *  where a client bounces between instances whose in-memory change
   *  logs diverge (no shared persistent log) — every cursor is "stale"
   *  on the instance it lands on. This is the condition that drove the
   *  280GB egress storm; the test asserts the client backs off instead
   *  of re-snapshotting forever. */
  force410OnDelta = false;
  /** Count of snapshot pulls served (since = 0). The egress storm was a
   *  runaway count here; the regression test bounds it. */
  snapshotPullCount = 0;
  /** When set, delta pulls (since > 0) page their response to this many
   *  events per request with a real per-page cursor + has_more — models
   *  the production DELTA_BATCH_LIMIT so catch-up pagination and
   *  fetch/apply pipelining can be exercised. */
  deltaPageSize: number | null = null;
  /** Count of /api/sync/push requests received. Lets a test assert the
   *  engine actually shipped a batch (e.g. hydrated offline writes that
   *  must drain once leader-elected), independent of the no-op push
   *  response the harness returns. */
  pushRequestCount = 0;
  /** `${entity}/${row_id}` of every op in a push the session check
   *  refused (`409 SESSION_CHANGED`): its `expect` named another user or
   *  tenant than the token's session. Not in `receivedPushKeys`. */
  readonly refusedPushKeys: string[] = [];
  /** Uploads `/api/files/init` refused with `409 SESSION_CHANGED`. */
  refusedUploads = 0;

  /** The server's session check (`expect` on a push or an upload): null
   *  when the request may go on, else the 409 answer. */
  sessionCheck(
    token: string | undefined,
    expect: unknown,
  ): { status: number; body: unknown } | null {
    if (expect === undefined || expect === null || typeof expect !== "object") return null;
    const e = expect as { user_id?: string | null; tenant_id?: string | null };
    const ctx = this.authContextFor(token);
    if ((e.user_id ?? null) === ctx.userId && (e.tenant_id ?? null) === ctx.tenantId) return null;
    return {
      status: 409,
      body: { error: { code: "SESSION_CHANGED", message: "The session changed." } },
    };
  }

  /** `${entity}/${row_id}` of every op the engine pushed, across all
   *  push requests. Lets a test assert a SPECIFIC mutation reached the
   *  server — robust against a stray retry from an unrelated engine
   *  whose pending timer fires against the globally-installed fetch
   *  mock (that pushes ITS ops, never this test's row). */
  readonly receivedPushKeys: string[] = [];
  /** Every op the engine pushed, with its fields and the user whose token
   *  sent it. */
  readonly receivedPushes: Array<{
    entity: string;
    rowId: string;
    data: Record<string, unknown> | undefined;
    userId: string | null;
  }> = [];
  /** Captured outbound WS messages from clients — tests assert against
   *  this to verify `reactive-subscribe`, `crdt-subscribe`, etc., were
   *  actually sent over the wire. */
  readonly receivedWsMessages: Array<{ userId: string | null; msg: unknown }> = [];

  constructor(opts: TestServerOptions = {}) {
    this.visible = opts.visible ?? defaultVisibilityFilter;
    this.beforeListEntityHook = opts.beforeListEntityRows;
    this.beforePullHook = opts.beforePull;
    this.project = opts.projectRow ?? identityProjector;
  }

  // ---- Session management -------------------------------------------------

  /** Mint a session and return its bearer token. */
  signIn(input: {
    userId: string | null;
    tenantId?: string | null;
    isAdmin?: boolean;
    roles?: string[];
  }): string {
    const token = `tok_${Math.random().toString(36).slice(2, 10)}`;
    this.sessions.set(token, {
      token,
      userId: input.userId,
      tenantId: input.tenantId ?? null,
      isAdmin: input.isAdmin ?? false,
      roles: input.roles ?? [],
    });
    return token;
  }

  /** Re-stamp the tenant on an existing token (analogue of
   *  /api/auth/select-org). Fires session-changed to subscribers so
   *  the client can refresh its resolved session. */
  setTenant(token: string, tenantId: string | null): void {
    const s = this.sessions.get(token);
    if (!s) return;
    s.tenantId = tenantId;
    // Mirror real Pylon: server pushes session-changed to every
    // subscriber for this user_id so each tab learns.
    if (s.userId) {
      this.broadcastToUser(s.userId, { type: "session-changed" });
    }
  }

  /** Mutate fields on an existing session in place. Used by scenarios
   *  that need to change the sessionSignature without triggering the
   *  engine's tenant-flip resetReplica (e.g., role changes). */
  mutateSession(
    token: string,
    patch: Partial<Omit<ServerSession, "token">>,
  ): void {
    const s = this.sessions.get(token);
    if (!s) return;
    Object.assign(s, patch);
    if (s.userId) {
      this.broadcastToUser(s.userId, { type: "session-changed" });
    }
  }

  /** Revoke a session (drop the token from the map). Used by signOut
   *  scenarios — subsequent /api/auth/me returns anonymous. */
  revoke(token: string): void {
    const s = this.sessions.get(token);
    this.sessions.delete(token);
    if (s?.userId) {
      this.broadcastToUser(s.userId, { type: "session-changed" });
    }
  }

  /** What /api/auth/me returns for a given token. */
  authContextFor(token: string | undefined): AuthContext {
    const s = token ? this.sessions.get(token) : undefined;
    if (!s) return { userId: null, tenantId: null, isAdmin: false, roles: [] };
    return {
      userId: s.userId,
      tenantId: s.tenantId,
      isAdmin: s.isAdmin,
      roles: s.roles,
    };
  }

  /** Inject a 410 into the next pull. Engine should resetReplica and
   *  re-pull from seq=0; the second pull responds normally. */
  primeNextPullStatus(status: number): void {
    this.nextPullStatus = status;
  }
  consumeNextPullStatus(): number | null {
    const s = this.nextPullStatus;
    this.nextPullStatus = null;
    return s;
  }

  /** Inject a one-shot outcome for the NEXT push: a `network` failure
   *  (the fetch rejects with no status — simulating offline / connection
   *  reset) or an HTTP `status` (e.g. 403 permanent rejection, 503
   *  transient). Lets tests exercise the transient-vs-permanent
   *  classification in pushInner. */
  /** When set, `/api/sync/push` waits for this promise before it
   *  answers. Lets a test queue a write while a push is in flight. */
  pushGate: Promise<void> | null = null;

  /** The file endpoints (`/api/files/init`, PUT, `/api/files/confirm`). */
  readonly files = new TestFileServer(this);

  /** Entities whose pushed writes are rejected per op, like a write
   *  policy denial on the real server (HTTP 200 with a per-op error). */
  private deniedWrites = new Map<string, { code: string; message: string }>();
  denyWrites(entity: string, code = "POLICY_DENIED", message = "write denied by policy"): void {
    this.deniedWrites.set(entity, { code, message });
  }

  /** Reject a pushed insert/update of `entity` whose fields match
   *  `predicate`, like a write policy that checks a field value. */
  private conditionalDenials: Array<{
    entity: string;
    predicate: (data: Row) => boolean;
    error: { code: string; message: string };
  }> = [];
  rejectWritesWhere(
    entity: string,
    predicate: (data: Row) => boolean,
    code = "POLICY_DENIED",
    message = "write denied by policy",
  ): void {
    this.conditionalDenials.push({ entity, predicate, error: { code, message } });
  }

  private nextPushOutcome:
    | { kind: "network" }
    | { kind: "status"; status: number }
    | { kind: "inFlight" }
    | null = null;
  primeNextPushOutcome(
    o: { kind: "network" } | { kind: "status"; status: number } | { kind: "inFlight" },
  ): void {
    this.nextPushOutcome = o;
  }
  consumeNextPushOutcome():
    | { kind: "network" }
    | { kind: "status"; status: number }
    | { kind: "inFlight" }
    | null {
    const o = this.nextPushOutcome;
    this.nextPushOutcome = null;
    return o;
  }

  /** Make the NEXT delta pull report `has_more: true` once, exercising
   *  the change-log tail-pull recursion in pullInner (the path that
   *  self-deadlocked before the pullInner() fix). */
  private nextPullHasMore = false;
  primeNextPullHasMore(): void {
    this.nextPullHasMore = true;
  }
  consumeNextPullHasMore(): boolean {
    const v = this.nextPullHasMore;
    this.nextPullHasMore = false;
    return v;
  }

  /** Every `/api/sync/pull` URL the engine requested, in order. Lets a test
   *  assert how the engine encodes query params (e.g. that `snapshot_after` is
   *  not double-URL-encoded — the bug that caused an infinite re-snapshot loop). */
  pullUrls: string[] = [];

  /** One-shot: make the next from-0 snapshot pull return this `snapshot_after`
   *  token (a continuation cursor), so a test can drive the engine's snapshot
   *  pagination + assert the resume request echoes the token verbatim. The token
   *  is what the real server returns: already URL-encoded JSON. */
  private nextSnapshotAfter: string | null = null;
  primeSnapshotAfter(token: string): void {
    this.nextSnapshotAfter = token;
  }
  consumeSnapshotAfter(): string | null {
    const v = this.nextSnapshotAfter;
    this.nextSnapshotAfter = null;
    return v;
  }

  // ---- Entity data --------------------------------------------------------

  /** Bulk-seed rows for an entity AND emit insert events into the
   *  change log so the engine discovers them via /api/sync/pull at
   *  since=0 — same shape production clients see when they boot
   *  against a populated server. Without logging, the rows would only
   *  be discoverable via reconcile, which doesn't fire on start. */
  seed(entity: string, rows: Row[]): void {
    let map = this.rows.get(entity);
    if (!map) {
      map = new Map();
      this.rows.set(entity, map);
    }
    for (const r of rows) {
      const id = (r as { id?: string }).id;
      if (typeof id !== "string") continue;
      map.set(id, r);
      this.log.push({
        seq: this.bumpSeq(),
        entity,
        row_id: id,
        kind: "insert",
        data: r,
        timestamp: new Date().toISOString(),
      });
    }
  }

  insert(entity: string, row: Row): void {
    const id = (row as { id?: string }).id;
    if (typeof id !== "string") throw new Error("insert needs row.id");
    let map = this.rows.get(entity);
    if (!map) {
      map = new Map();
      this.rows.set(entity, map);
    }
    map.set(id, row);
    this.appendLog({
      seq: this.bumpSeq(),
      entity,
      row_id: id,
      kind: "insert",
      data: row,
      timestamp: new Date().toISOString(),
    });
  }

  update(entity: string, id: string, patch: Partial<Row>): void {
    const map = this.rows.get(entity);
    if (!map) return;
    const prev = map.get(id);
    if (!prev) return;
    const next = { ...prev, ...patch } as Row;
    map.set(id, next);
    this.appendLog({
      seq: this.bumpSeq(),
      entity,
      row_id: id,
      kind: "update",
      data: next,
      timestamp: new Date().toISOString(),
    });
  }

  delete(entity: string, id: string): void {
    const map = this.rows.get(entity);
    if (!map) return;
    const prev = map.get(id);
    if (!prev) return;
    map.delete(id);
    this.appendLog(
      {
        seq: this.bumpSeq(),
        entity,
        row_id: id,
        kind: "delete",
        data: { id } as Row,
        timestamp: new Date().toISOString(),
      },
      prev,
    );
  }

  /** Raw seq bump for tests that want to inject events directly. */
  nextSeqValue(): number {
    return this.bumpSeq();
  }

  /** The most recently issued seq (0 before any change). */
  currentSeq(): number {
    return this.nextSeq;
  }

  /**
   * Apply one op from `/api/sync/push` the way the real server does:
   * write the row, append a change-log entry at the next seq, and fan
   * it out to subscribers. Returns the per-op result the server puts in
   * `results[]`. An update/delete of a row that does not exist is
   * rejected, not silently applied.
   */
  applyPushedChange(change: {
    entity: string;
    row_id: string;
    kind: "insert" | "update" | "delete";
    data?: Row;
    op_id?: string;
  }): { op_id?: string; status: "applied" | "error"; seq?: number; error?: { code: string; message: string } } {
    const { entity, row_id, kind, op_id } = change;
    const denied = this.deniedWrites.get(entity);
    if (denied) {
      return { op_id, status: "error", error: denied };
    }
    if (kind !== "delete") {
      const merged = { ...(this.rows.get(entity)?.get(row_id) ?? {}), ...(change.data ?? {}) } as Row;
      const rule = this.conditionalDenials.find((d) => d.entity === entity && d.predicate(merged));
      if (rule) return { op_id, status: "error", error: rule.error };
    }
    const exists = this.rows.get(entity)?.has(row_id) ?? false;
    if (kind === "insert") {
      this.insert(entity, { ...(change.data ?? {}), id: row_id } as Row);
      return { op_id, status: "applied", seq: this.nextSeq };
    }
    if (!exists) {
      return {
        op_id,
        status: "error",
        error: { code: "NOT_FOUND", message: `${entity}/${row_id} does not exist` },
      };
    }
    if (kind === "update") {
      this.update(entity, row_id, change.data ?? {});
    } else {
      this.delete(entity, row_id);
    }
    return { op_id, status: "applied", seq: this.nextSeq };
  }

  // ---- Read paths the engine calls ----------------------------------------

  /** /api/entities/<entity>/cursor — policy-filtered list.
   *  Async so the `beforeListEntityRows` hook can await state changes
   *  (e.g., land a session refresh mid-fetch). Auth is re-read AFTER
   *  the hook so a hook that flips roles / tenant takes effect on
   *  the response the engine sees, matching what a real server does
   *  when the session mutates mid-request. */
  async listEntityRows(entity: string, token: string | undefined): Promise<Row[]> {
    if (this.beforeListEntityHook) {
      const earlyAuth = this.authContextFor(token);
      await this.beforeListEntityHook(entity, earlyAuth);
    }
    const auth = this.authContextFor(token);
    const all = Array.from(this.rows.get(entity)?.values() ?? []);
    return this.visible(entity, all, auth).map((r) => this.project(entity, r));
  }

  /** When true, /api/sync/pull answers like the real server's snapshot
   *  path: a pull from 0 (or a delta pull with `snapshot_ok=1` and a cursor
   *  `farBehind` accepts) gets the current visible rows as insert events,
   *  paged by `limit`, flagged `snapshot`, with `snapshot_entities` on the
   *  last page. Off by default: older tests expect the log replay. */
  snapshotMode = false;
  /** In `snapshotMode`: delta cursors answered with a snapshot. */
  farBehind: (since: number) => boolean = () => false;
  /** In `snapshotMode`: leave `snapshot_entities` off the last page, like a
   *  server from before it was added. */
  omitSnapshotEntities = false;

  /** One snapshot page for `snapshotMode`. `offset` is the continuation. */
  snapshotPage(
    token: string | undefined,
    offset: number,
    limit: number,
  ): {
    changes: ChangeEvent[];
    cursor: SyncCursor;
    has_more: boolean;
    snapshot: true;
    snapshot_after: string | null;
    snapshot_entities?: string[];
  } {
    if (offset === 0) this.snapshotPullCount += 1;
    const auth = this.authContextFor(token);
    const entities = [...this.rows.keys()].sort();
    const all: ChangeEvent[] = [];
    for (const entity of entities) {
      const rows = this.visible(entity, Array.from(this.rows.get(entity)?.values() ?? []), auth);
      for (const row of rows) {
        all.push({
          seq: this.nextSeq,
          entity,
          row_id: (row as { id: string }).id,
          kind: "insert",
          data: this.project(entity, row),
          timestamp: "",
        } as ChangeEvent);
      }
    }
    const page = all.slice(offset, offset + limit);
    const done = offset + limit >= all.length;
    return {
      changes: page,
      cursor: { last_seq: done ? this.nextSeq : 0 },
      has_more: !done,
      snapshot: true,
      snapshot_after: done ? null : String(offset + limit),
      ...(done && !this.omitSnapshotEntities ? { snapshot_entities: entities } : {}),
    };
  }

  /** /api/sync/pull — every visible change since `since`. */
  async pull(token: string | undefined, since: number): Promise<{
    changes: ChangeEvent[];
    cursor: SyncCursor;
    has_more: boolean;
  }> {
    const auth = this.authContextFor(token);
    if (this.beforePullHook) await this.beforePullHook(auth, since);
    if (since === 0) this.snapshotPullCount += 1;
    const visibleSet = (entity: string) => {
      const filtered = this.visible(
        entity,
        Array.from(this.rows.get(entity)?.values() ?? []),
        auth,
      );
      return new Set(
        filtered.map((r) => (r as { id?: string }).id).filter(Boolean) as string[],
      );
    };
    const changes: ChangeEvent[] = [];
    for (const ev of this.log) {
      if (ev.seq <= since) continue;
      const visibleIds = visibleSet(ev.entity);
      // For inserts / updates, only deliver if the row is currently
      // visible. For deletes, deliver the tombstone only when the
      // caller could see the row before deletion — otherwise we leak
      // existence of rows the caller never had access to.
      if (ev.kind === "delete") {
        // Re-evaluate visibility against the pre-delete data, captured
        // on the ChangeEvent at append time. The current `rows` map
        // no longer has the row, so we can't recompute from there.
        const prev = (ev as ChangeEvent & { prev_data?: Row }).prev_data;
        if (prev) {
          const visiblePrev = this.visible(ev.entity, [prev], auth);
          if (visiblePrev.length === 0) continue;
        }
        changes.push(ev);
      } else {
        if (!visibleIds.has(ev.row_id)) continue;
        // Project the row on the way out so serverOnly-style fields
        // never reach the wire. Same path the WS broadcast applies.
        changes.push({
          ...ev,
          data: this.project(ev.entity, ev.data as Row),
        });
      }
    }
    return {
      changes,
      cursor: { last_seq: this.nextSeq },
      has_more: false,
    };
  }

  // ---- WS push ------------------------------------------------------------

  /** Runs after a pull's answer is read and before it is sent. */
  afterPull: (() => void | Promise<void>) | null = null;

  /** Send the next change broadcast as cut-off text. */
  corruptNextBroadcast = false;
  /** Delta pulls report more pages without moving the cursor. */
  stuckPulls = false;

  /** Replace the hook that runs before `/api/sync/pull` answers. */
  setBeforePull(hook: BeforePullHook | undefined): void {
    this.beforePullHook = hook;
  }

  /** Send `sync-ready` once a socket is registered. Older servers do
   *  not. */
  sendsSyncReady = true;
  /** `sync-ready` carries `ordered: 1`. Older servers and relays send
   *  the frame without it. */
  syncReadyOrdered = true;
  /** The next logged change reaches no socket, as if lost on the way.
   *  A pull still returns it. */
  dropNextBroadcast = false;
  /** While set, a new socket opens but is not registered for fan-out
   *  (and gets no `sync-ready`) until the promise resolves. */
  registrationGate: Promise<void> | null = null;

  subscribe(userId: string, sub: ServerSubscriber): () => void {
    let set = this.subscribers.get(userId);
    if (!set) {
      set = new Set();
      this.subscribers.set(userId, set);
    }
    set.add(sub);
    return () => {
      set?.delete(sub);
    };
  }

  /** Push an arbitrary envelope to every subscriber for a user — used
   *  for `reactive-result`, `row-revoked`, `session-changed` etc. */
  pushToUser(userId: string, msg: Record<string, unknown>): void {
    this.broadcastToUser(userId, msg);
  }

  /** Record an outbound WS message from a client (subscribe / unsub /
   *  ping). Tests can assert against `receivedWsMessages` to verify
   *  the engine actually sent something over the wire. */
  recordClientWsMessage(token: string | undefined, msg: unknown): void {
    const auth = this.authContextFor(token);
    this.receivedWsMessages.push({ userId: auth.userId, msg });
  }

  private broadcastToUser(userId: string, msg: Record<string, unknown>): void {
    const subs = this.subscribers.get(userId);
    if (!subs) return;
    for (const sub of subs) sub(msg);
  }

  // ---- Internals ----------------------------------------------------------

  private bumpSeq(): number {
    this.nextSeq += 1;
    return this.nextSeq;
  }

  private appendLog(ev: ChangeEvent, prevForDelete?: Row): void {
    // Stash the pre-delete row on the event so pull() and WS broadcast
    // can evaluate visibility against the data the caller used to see.
    if (ev.kind === "delete" && prevForDelete) {
      (ev as ChangeEvent & { prev_data?: Row }).prev_data = prevForDelete;
    }
    this.log.push(ev);
    // Per-user fanout: each subscribed user gets the event ONLY when
    // their auth context can see the affected row. Inserts/updates use
    // the row's current data; deletes use prev_data (the row the user
    // used to see). Matches the real broadcast layer in pylon-cloud
    // which strips invisible deletes so a tenant boundary can't leak
    // "row X was deleted" to a user that never saw row X.
    const prev = (ev as ChangeEvent & { prev_data?: Row }).prev_data;
    const dataForVisibility = (ev.kind === "delete" ? prev : ev.data) as
      | Row
      | undefined;
    if (!dataForVisibility) return;
    if (this.dropNextBroadcast) {
      this.dropNextBroadcast = false;
      return;
    }
    for (const [userId, subs] of this.subscribers) {
      const session = Array.from(this.sessions.values()).find(
        (s) => s.userId === userId,
      );
      const auth = session
        ? {
            userId: session.userId,
            tenantId: session.tenantId,
            isAdmin: session.isAdmin,
            roles: session.roles,
          }
        : { userId: null, tenantId: null, isAdmin: false, roles: [] };
      const filtered = this.visible(ev.entity, [dataForVisibility], auth);
      if (filtered.length === 0) continue;
      // Engine expects a flat ChangeEvent on WS — it sniffs
      // `msg.seq && msg.entity && msg.kind` to route. Forward the
      // event verbatim, but strip serverOnly fields the same way the
      // wire path would.
      const projected =
        ev.kind === "delete"
          ? ev
          : ({ ...ev, data: this.project(ev.entity, ev.data as Row) } as ChangeEvent);
      const corrupt = this.corruptNextBroadcast;
      this.corruptNextBroadcast = false;
      for (const sub of subs) {
        if (corrupt) sub(JSON.stringify(projected).slice(0, 12));
        else sub(projected as unknown as Record<string, unknown>);
      }
    }
  }
}

/**
 * In-memory stand-in for the runtime's file routes. Records every request
 * so a test can count uploads, and lets a test refuse a file (`rejectInit`)
 * or drop the connection during the next PUT (`dropNextPut`).
 */
export class TestFileServer {
  private nextId = 1;
  private slots = new Map<
    string,
    { owner: string | null; tenant: string | null; filename: string; size: number; bytes?: number }
  >();
  readonly stored = new Map<
    string,
    { filename: string; size: number; owner: string | null; tenant: string | null }
  >();
  initCount = 0;
  putCount = 0;
  private rejection: { status: number; code: string; message: string } | null = null;
  private dropPut = false;

  constructor(private readonly server: TestServer) {}

  /** Refuse every init with this status, like a type or size check. */
  rejectInit(status: number, code: string, message: string): void {
    this.rejection = { status, code, message };
  }
  clearRejection(): void {
    this.rejection = null;
  }
  /** When set, every PUT waits for it before it answers. */
  putGate: Promise<void> | null = null;
  /** The next PUT fails like a dropped connection (no status). */
  dropNextPut(): void {
    this.dropPut = true;
  }

  init(token: string | undefined, body: { filename?: string; size?: number }) {
    this.initCount += 1;
    if (this.rejection) {
      const r = this.rejection;
      return { status: r.status, body: { error: { code: r.code, message: r.message } } };
    }
    const id = `f_${this.nextId++}`;
    const { userId: owner, tenantId: tenant } = this.server.authContextFor(token);
    this.slots.set(id, { owner, tenant, filename: body.filename ?? "upload", size: body.size ?? 0 });
    return { status: 200, body: { uploadUrl: `/api/files/local-put/${id}`, assetId: id } };
  }

  put(id: string, bytes: unknown) {
    this.putCount += 1;
    if (this.dropPut) {
      this.dropPut = false;
      throw new TypeError("simulated dropped connection during upload");
    }
    const slot = this.slots.get(id);
    if (!slot) return { status: 404, body: { error: { code: "NOT_FOUND" } } };
    slot.bytes = bytes instanceof ArrayBuffer ? bytes.byteLength : slot.size;
    return { status: 200, body: null };
  }

  confirm(token: string | undefined, id: string) {
    const slot = this.slots.get(id);
    if (!slot || slot.bytes === undefined) {
      return { status: 400, body: { error: { code: "NOT_UPLOADED" } } };
    }
    if (slot.owner !== this.server.authContextFor(token).userId) {
      return { status: 403, body: { error: { code: "FORBIDDEN" } } };
    }
    this.stored.set(id, { filename: slot.filename, size: slot.bytes, owner: slot.owner, tenant: slot.tenant });
    return { status: 200, body: { id, url: `/api/files/${id}`, size: slot.bytes } };
  }
}
