// ---------------------------------------------------------------------------
// Wire + public types for the sync package. Pure type-only file —
// no runtime imports.
// ---------------------------------------------------------------------------

export interface ChangeEvent {
  seq: number;
  entity: string;
  row_id: string;
  kind: "insert" | "update" | "delete";
  data?: Record<string, unknown>;
  timestamp: string;
}

export interface SyncCursor {
  last_seq: number;
}

export interface PullResponse {
  changes: ChangeEvent[];
  cursor: SyncCursor;
  has_more: boolean;
  /** Set on every page of a snapshot (current rows, not the log): a pull
   *  from 0, or a far-behind catch-up the client accepted with
   *  `snapshot_ok=1`. */
  snapshot?: boolean;
  /** Continuation of a snapshot that spans pages. Opaque; send it back
   *  verbatim. */
  snapshot_after?: string | null;
  /** On a snapshot's last page: the entities it holds every visible row
   *  of. Rows of these entities that it did not send are gone. */
  snapshot_entities?: string[];
  /** Generation token for non-persistent in-memory server change logs.
   *  Echoed back on guarded pushes as `base_epoch` so watermarks from a
   *  prior server restart cannot match a freshly-restarted counter. */
  log_epoch?: string;
}

/**
 * Server-resolved auth/session state. Shape mirrors what `/api/auth/me`
 * returns (which is `AuthContext` from the Rust side, with camelCase
 * normalization on the way out).
 *
 * `userId=null` means anonymous. `tenantId=null` means the user hasn't
 * selected an org yet (or the backend is single-tenant).
 */
export interface ResolvedSession {
  userId: string | null;
  tenantId: string | null;
  isAdmin: boolean;
  roles: string[];
  /** Provider profile picture (OAuth `picture` claim), refreshed each
   *  login. `null` for password/magic-link users — render an initials
   *  fallback. Absent on servers older than 0.4.2. */
  avatarUrl?: string | null;
  /** The guest user this session's sign-in merged into `userId`. Queued
   *  writes and uploads of that guest are sent as `userId`. `null` when
   *  the sign-in merged no guest; absent on servers that do not report it. */
  mergedGuestId?: string | null;
}

/**
 * Per-op result on /api/sync/push. Formal shape:
 *
 *   { op_id, row_id, entity, kind, status, seq?, error? }
 *
 * Status semantics:
 *   - `applied`   — first-time write committed at `seq`.
 *   - `replayed`  — same op_id arrived again after a confirmed apply;
 *                   `seq` is the cached value of the original write so
 *                   the client can adopt it on its optimistic ghost
 *                   without waiting for the WS rebroadcast.
 *   - `pending`   — a concurrent push carrying this op_id is still
 *                   in flight on the server. No `seq` yet; the
 *                   client should retry after a short backoff.
 *   - `error`     — the write was attempted and rejected; `error`
 *                   carries the server's code + message.
 *
 * Legacy `deduped` is treated as `replayed` for compatibility — older
 * servers (≤ 0.3.190) returned `deduped` for both InFlight and
 * Replayed cases.
 */
export interface PushOpResult {
  op_id?: string | null;
  entity?: string;
  row_id?: string;
  kind?: "insert" | "update" | "delete";
  status: "applied" | "replayed" | "pending" | "error" | "deduped";
  seq?: number;
  /** With `pending`: a temporary server failure stopped the write. Send it
   *  again after this many milliseconds. Without it, send it again at once:
   *  another request with the same op id is still running, or the push had
   *  too many writes. */
  retry_after_ms?: number;
  /** With `pending`: the server found no conflict for this write up to this
   *  sequence. The next push uses it when it is above the write's own
   *  `base_seq`. */
  base_seq?: number;
  error?: { code: string; message: string } | string;
  /**
   * Server sequence reported on a `CONFLICT` error. When `resync_required` is
   * falsy, this is the sequence that superseded `base_seq` for this row. When
   * `resync_required` is `true`, history between `base_seq` and the current
   * log could not be verified (evicted retention or non-persistent server
   * restart) — `server_seq` is the server's current tip (which may be lower
   * than `base_seq`), and the client must resync before retrying.
   */
  server_seq?: number;
  /** Policy-checked, replication-projected server row returned on `CONFLICT` when visible. */
  server_row?: Row | null;
  /**
   * `true` when `CONFLICT` means the server could not verify history since
   * `base_seq` (evicted log or restarted non-persistent log epoch) rather than
   * proving a newer row modification in the same log lifetime. Callers must
   * resync the replica before deriving a new `base_seq`.
   */
  resync_required?: boolean;
}

/**
 * Conflict detail delivered to `SyncEngineConfig.onConflict` (and attached
 * to `MutationRejectedError`) when an update/delete carrying `base_seq`
 * collides with a newer server change or cannot verify history.
 */
export interface SyncConflict {
  opId: string;
  entity: string;
  rowId: string;
  kind: "update" | "delete";
  /** Local patch that was attempted (`undefined` for deletes). */
  localData?: Row;
  /** Local row snapshot captured before the optimistic mutation, if any. */
  prevRow?: Row | null;
  /** Client's optimistic-concurrency watermark (`base_seq`). */
  baseSeq?: number;
  /**
   * Server sequence associated with this conflict. When `resyncRequired` is
   * falsy, this is the sequence that superseded `baseSeq`. When
   * `resyncRequired` is `true`, this is the server's current sequence (which
   * may be lower than `baseSeq` after a non-persistent restart) and does not
   * prove a newer row version in the same log lifetime.
   */
  serverSeq?: number;
  /** Current server row (projected) when visible to the caller. */
  serverRow?: Row | null;
  /** `true` when history could not be established and the replica must resync. */
  resyncRequired?: boolean;
  /** Server error message. */
  message: string;
}

export interface PushResponse {
  applied: number;
  deduped: number;
  errors: string[];
  results?: PushOpResult[];
  cursor: SyncCursor;
}

export interface ClientChange {
  entity: string;
  row_id: string;
  kind: "insert" | "update" | "delete";
  data?: Record<string, unknown>;
  /**
   * Client-minted idempotency key. The server tracks recently-seen op_ids
   * and returns a no-op success for replays. Supply this on every retry of
   * the same logical mutation — the `MutationQueue` does so automatically.
   */
  op_id?: string;
  /**
   * Optional optimistic-concurrency watermark. When supplied on `update` or
   * `delete`, the server rejects the op with `CONFLICT` (plus `server_seq`,
   * visible `server_row`, and `resync_required` if history could not be
   * verified) if the row changed after `base_seq` or history is unavailable.
   */
  base_seq?: number;
  /**
   * Optional change-log lifetime token echoed from `PullResponse.log_epoch`.
   * Rejects stale watermarks across non-persistent server restarts even when
   * the restarted counter reaches `base_seq`.
   */
  base_epoch?: string;
}

/**
 * Reactive subscription spec — what the server needs to replay a
 * subscription if the client reconnects. Cached client-side so the
 * `ws.onopen` reconnect sweep can re-register every active sub
 * without the React hooks having to know about reconnect lifecycle.
 */
export interface ReactiveSpec {
  fn_name: string;
  args: unknown;
}

/**
 * Push message routed to a reactive subscription handler. `result`
 * fires on initial run + every time the server's re-run produces a
 * value whose hash differs from the last push. `error` fires when
 * the server can't execute the handler (function not registered,
 * reactive runtime unavailable, runtime error in user code).
 */
export type ReactiveMessage =
  | { kind: "result"; result: unknown }
  | { kind: "error"; code: string; message: string };

export type Row = Record<string, unknown>;

export type TransportType = "websocket" | "sse" | "poll";

/**
 * Coarse connection state for UI consumers.
 *
 * - `connecting`   — engine is starting up; first WS handshake hasn't
 *                    completed yet. Apps typically render their initial
 *                    skeleton during this state.
 * - `connected`    — WS is open and we've stayed open long enough to
 *                    consider it stable (5s on the wire). Live queries
 *                    are receiving real-time updates.
 * - `reconnecting` — WS dropped (network blip, autostop) and the
 *                    engine is backing off + retrying.
 * - `offline`      — engine has been stopped via `engine.stop()` or
 *                    was never started. No retries pending.
 */
export type SyncConnectionStatus =
  | "connecting"
  | "connected"
  | "reconnecting"
  | "offline";
