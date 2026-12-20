// ---------------------------------------------------------------------------
// pylon sync client
//
// JSON live-query sync with optimistic mutations and an offline write queue.
// CRDT-mode rows travel through the same WebSocket as binary Loro frames,
// but this package intentionally keeps binary payloads opaque and routes
// them to consumers such as @pylonsync/loro. See https://docs.pylonsync.com/clients/sync
// for the projection + convergence model.
// ---------------------------------------------------------------------------

import {
  bearerRejected,
  clearRejectedToken,
  pylonFetch,
  PylonHttpError,
  type TransportConfig,
} from "./transport";
import { LocalStore, type WriteSource } from "./local-store";
import {
  byCreatedAt,
  MutationQueue,
  MutationRejectedError,
  toOutboxItem,
  type Outbox,
  type OutboxItem,
  type MutationQueuePersistence,
  type PendingMutation,
} from "./mutation-queue";
import { MultiTabOrchestrator, type ReconciledFull } from "./multi-tab-orchestrator";
import {
  IndexedDBUploadStore,
  LOCAL_FILE_PREFIX as UPLOAD_REF_PREFIX,
  UploadManager,
  localUploadId as uploadIdOfRef,
  uploadOutboxItem,
  ownerVerdict,
  type QueuedUpload,
  type QueuedUploadHandle,
  type UploadAttachTarget,
} from "./upload-queue";
import type { FileVisibility } from "./upload";
import { OpQueue } from "./op-queue";
import {
  RoomSubscriptions,
  type RoomError,
  type RoomErrorCode,
  type RoomMember,
  type RoomSubscriber,
} from "./room-subscriptions";
import { ServerSubscriptions } from "./server-subscriptions";
import { SessionResolver } from "./session-resolver";
import { SubscriptionCoordinator } from "./subscription-coordinator";
import {
  createTransport,
  type Transport,
  type TransportHost,
  type TransportKind,
} from "./transports";
import { generateClientId, generateId, newRequestId } from "./ids";
export {
  RoomSubscriptions,
  rowRoom,
  type RoomError,
  type RoomErrorCode,
  type RoomMember,
  type RoomMessage,
  type RoomMessageSubscriber,
  type RoomSubscriber,
} from "./room-subscriptions";
export { IndexedDBPersistence, persistChange } from "./persistence";
// Static, not `import()`: every browser start opens the replica before it
// can show cached rows, so a dynamic import put one more round trip (a
// separate chunk the page could not modulepreload) in front of first render.
import { IndexedDBPersistence, persistChange } from "./persistence";
export type { ReplicaPersistence } from "./persistence";
export {
  BEARER_REJECTED_HEADER,
  bearerRejected,
  buildRequest,
  clearRejectedToken,
  pylonFetch,
  pylonFetchRaw,
  PylonHttpError,
  resolveBaseUrl,
} from "./transport";
export type { PylonRequestInit, TransportConfig } from "./transport";
export { LocalStore, type WriteSource } from "./local-store";
export {
  MutationQueue,
  MutationRejectedError,
  type MutationQueuePersistence,
  QueueWriterChangedError,
  type Outbox,
  type OutboxItem,
  type PendingMutation,
} from "./mutation-queue";

/** The store channel the outbox notifies on. `store.subscribe(cb,
 *  OUTBOX_CHANNEL)` hears outbox changes and no entity changes. */
export const OUTBOX_CHANNEL = "$outbox";

/** The store channel `syncProgress()` changes notify on. */
export const SYNC_PROGRESS_CHANNEL = "$sync-progress";

/** The direction of one sort field. */
export type OrderDirection = "asc" | "desc";

/**
 * A query's `$order`: one field, `{ createdAt: "desc" }`, or several fields
 * in priority order, `[{ startsAt: "asc" }, { id: "asc" }]`. The server
 * rejects an object with more than one field (it does not keep an object's
 * key order), so use the array form for two or more fields.
 */
export type OrderSpec = Record<string, OrderDirection> | Array<Record<string, OrderDirection>>;

/** How far the current pull has got. See `SyncEngine.syncProgress()`. */
export interface SyncProgress {
  /** A pull is running. */
  pulling: boolean;
  /** The pull is a snapshot of current rows (first sync, or a far-behind
   *  catch-up) rather than the change log. */
  snapshot: boolean;
  /** Rows received by this pull so far. */
  rows: number;
  /** Pages received by this pull so far. */
  pages: number;
  /** A pull has completed against the server since the last replica
   *  reset (`isSynced()`). */
  synced: boolean;
}
export { generateId } from "./ids";
export {
  uploadBytes,
  type FileVisibility,
  type UploadBytesOptions,
  type UploadedFile,
} from "./upload";
export {
  DEFAULT_MAX_QUEUED_UPLOAD_BYTES,
  IndexedDBUploadStore,
  LOCAL_FILE_PREFIX,
  localUploadId,
  MemoryUploadStore,
  UploadQueueFullError,
  UploadRejectedError,
  type QueuedUpload,
  type QueuedUploadHandle,
  type UploadAttachTarget,
  type UploadStore,
} from "./upload-queue";
export type {
  ChangeEvent,
  ClientChange,
  PullResponse,
  PushOpResult,
  PushResponse,
  ReactiveMessage,
  ReactiveSpec,
  ResolvedSession,
  Row,
  SyncConflict,
  SyncConnectionStatus,
  SyncCursor,
  TransportType,
} from "./types";
export {
  defaultStorage,
  createWriteThroughStorage,
  type Storage,
} from "./storage";

import { defaultStorage } from "./storage";

// Type-only imports for the SyncEngine implementation that follows.
// Public exports of these types live at the top of this file (re-
// exported from `./types`).
import type {
  ChangeEvent,
  ClientChange,
  PullResponse,
  PushOpResult,
  PushResponse,
  ReactiveMessage,
  ReactiveSpec,
  ResolvedSession,
  Row,
  SyncConflict,
  SyncConnectionStatus,
  SyncCursor,
  TransportType,
} from "./types";


// ---------------------------------------------------------------------------
// Sync engine — coordinates pull, push, local store, mutation queue
// ---------------------------------------------------------------------------

export interface SyncEngineConfig {
  baseUrl: string;
  /** Transport type. Default: "websocket". Falls back to polling if connection fails. */
  transport?: TransportType;
  /** WebSocket URL. Default: derived from baseUrl (ws://). */
  wsUrl?: string;
  /** Connect the live-event socket through the Durable Object sync
   *  relay instead of the machine's own WS. The engine fetches a
   *  signed connect target from `GET /api/sync/relay-token` before
   *  each connect (fresh token every reconnect), so revoked sessions
   *  converge on the token TTL. Pull/push/mutations still go to
   *  `baseUrl` — the relay carries change events only; room, CRDT,
   *  and reactive subscriptions require the direct machine WS. */
  relay?: boolean;
  /** Poll interval in ms (only used when transport is "poll"). Default 1000. */
  pollInterval?: number;
  /** Reconnect delay in ms. Default 1000. */
  reconnectDelay?: number;
  /** Auth token for requests. */
  token?: string;
  /**
   * The engine talks to the server that rendered the page, as the page's
   * user. A server-rendered page then names that user before the engine's
   * own `/api/auth/me` answers: `useSession` shows it, and rows stored on
   * the device for another user stay hidden. `createSyncEngine` sets it
   * when it gets no `baseUrl` (the page origin) and no `token`. Default:
   * false. An explicit `token` turns it off.
   */
  pageSession?: boolean;
  /** Enable IndexedDB persistence. Data survives page refresh. Default: true in browser. */
  persist?: boolean;
  /**
   * Replica persistence backend. Default: IndexedDB where available
   * (browsers). Non-browser hosts (React Native, Tauri) inject an adapter
   * here — without one their replica is memory-only and a cold offline
   * launch shows an empty store. `persist: false` still disables entirely.
   */
  persistence?: import("./persistence").ReplicaPersistence;
  /** App name for IndexedDB database naming. Default: "default". */
  appName?: string;
  /**
   * Sync key-value adapter for hot-path state (auth token, client_id).
   * Default: localStorage on the web, in-memory no-op elsewhere. Non-browser
   * hosts (RN, Tauri, Workers) inject an adapter to persist these values.
   */
  storage?: import("./storage").Storage;
  /**
   * Debounce window (ms) between `reconcile()` calls. Reconcile triggers
   * fire on connect, WS reconnect, and visibility-change; the debounce
   * prevents the back-to-back triggers from re-fetching every entity
   * twice within seconds. Default 2000ms.
   */
  reconcileMinIntervalMs?: number;
  /**
   * Opt out of the automatic visibility-change reconcile. The reconcile
   * pass runs on connect/reconnect regardless; this only disables the
   * tab-refocus trigger. Default: enabled (reconcile fires when the tab
   * becomes visible).
   */
  reconcileOnVisibility?: boolean;
  /**
   * The automatic sweep (on connect and when the tab becomes visible)
   * downloads every replicated row to catch changes the change log does not
   * carry. It runs only when the app was offline (the connection dropped,
   * or it started from a cached replica) and the replica last matched the
   * server (a complete snapshot, or a full sweep) at least this long ago;
   * or after a snapshot that could not remove deleted rows itself. It
   * never runs right after a complete snapshot or merely because the tab
   * came to the foreground. Server hints (`sync-reconcile`) reconcile at
   * once, and an explicit `reconcile()` call always runs. Default 300000
   * (5 minutes).
   */
  autoReconcileIntervalMs?: number;
  /**
   * While a WebSocket or SSE connection is open, the leader pulls once
   * every interval to 1.5 times the interval (random). A pull catches a
   * change that never reached the connection and had no later change
   * after it. Default 60000 (60 to 90 seconds). 0, a negative number or
   * `Infinity` turns it off; values above about 16 days are capped.
   */
  liveCatchUpIntervalMs?: number;
  /**
   * Keep the local replica across ORG switches (same user). Default
   * `true`: a tenant flip wipes the replica and re-bootstraps, because
   * tenant-scoped read policies (`auth.tenantId == data.orgId`) mean
   * the visible set genuinely changed.
   *
   * Set `false` ONLY when every synced entity's read policy is
   * MEMBERSHIP-scoped (`exists(OrgMember where orgId == data.orgId and
   * userId == auth.userId)`) — then the replica is valid across all the
   * user's orgs at once, the wipe is pure waste, and an org switch
   * becomes instant: components filter by the live `tenantId` while the
   * engine runs a pull + reconcile in the background (which is what
   * brings in rows of an org the user only just joined). With
   * tenant-scoped policies this flag KEEPS STALE ROWS across switches —
   * don't set it unless the policies match.
   *
   * USER flips (login/logout/account switch) always wipe regardless.
   */
  resetOnTenantFlip?: boolean;
  /**
   * Client → server keepalive interval (ms). The Pylon dev server's
   * dedicated :port+1 WS listener uses a dual-thread design where the
   * writer thread wakes on every broadcast — pings are pure liveness,
   * 25_000 (25s) is the right default. The HTTP-multiplexed
   * `/api/sync/ws` fallback path uses a single-thread design where
   * the reader's mutex unlocks only between reads; on THAT path,
   * broadcast latency is bounded by this interval, so set it lower
   * (e.g. 200) to trade traffic for delivery latency. Most production
   * deployments should leave this at the default and configure their
   * edge proxy to forward to the dual-thread listener instead.
   */
  pingIntervalMs?: number;
  /**
   * Liveness watchdog deadline (ms) after sending a keepalive ping.
   * If no inbound frame (pong or any other server message) arrives
   * before this expires, the WebSocket is treated as half-open, torn
   * down immediately, and reconnected via a catch-up pull. Default 10_000.
   */
  pongTimeoutMs?: number;
  /**
   * Maximum time (ms) a WebSocket may stay in CONNECTING before being
   * torn down and retried. Default 15_000.
   */
  connectTimeoutMs?: number;
  /**
   * Per-request timeout (ms) for SyncEngine HTTP calls (`/api/sync/pull`,
   * `/api/sync/push`, `/api/auth/me`, `/api/sync/relay-token`, reconcile).
   * Prevents a half-open mobile/proxy socket from wedging `OpQueue` and
   * freezing live WebSocket updates under `pullHold`. Default 15_000;
   * pass `0` to disable.
   */
  requestTimeoutMs?: number;
  /**
   * Multi-tab coordination via BroadcastChannel. When multiple tabs of
   * the same origin run the engine, one is elected leader and owns
   * the WebSocket, pull/push/reconcile, and IndexedDB writes;
   * follower tabs mirror state via cross-tab broadcasts. Default
   * `true` in browsers. Set `false` to force every tab to behave as
   * its own leader (the pre-multi-tab semantics).
   */
  multiTab?: boolean;
  /** Cap on the bytes `queueUpload` keeps on the device. Default 200 MB.
   *  Past it `queueUpload` throws `UploadQueueFullError`. */
  maxQueuedUploadBytes?: number;
  /**
   * Enable optimistic-concurrency conflict detection on `update()` and
   * `delete()` writes. When `true` and the client has synced past seq 0,
   * queued updates/deletes carry `base_seq: cursor.last_seq`. If another
   * writer modified the row at a higher seq before the push lands, the server
   * rejects that op with `CONFLICT` instead of silently overwriting it.
   * Default `false` (last-write-wins).
   */
  conflictDetection?: boolean;
  /**
   * Callback fired whenever a pushed update/delete is rejected with `CONFLICT`
   * (whether `conflictDetection` is enabled globally or `{ baseSeq }` was
   * passed on a single call).
   */
  onConflict?: (conflict: SyncConflict) => void;
}

/**
 * Generate a stable client_id. Prefers a persisted id from `storage`
 * (so a reload keeps the same identifier) and falls back to a fresh UUID.
 */
/**
 * Generate a Pylon-shaped row id (40-char lowercase hex).
 *
 * Mirrors the runtime's `generate_id` shape: 32 hex of milliseconds
 * since epoch (extended to nanos so it lex-sorts alongside server-
 * generated ids) + 8 hex of a per-tab counter. Lex-sortable, monotonic
 * within a tab, statistically unique across tabs (the timestamp
 * disambiguates almost every cross-tab collision; the counter handles
 * the rest within a single tick).
 *
 * Used by `useMutation({ optimistic })` to mint client-side ids that
 * the runtime will accept verbatim — so the optimistic ghost and the
 * canonical row share the same `row_id` and the WS broadcast is an
 * idempotent merge instead of a delete-then-replace flash.
 *
 * Apps can call this directly when they need a stable id earlier than
 * the mutation (e.g. to reference the row from another optimistic
 * insert in the same gesture).
 */

/** What a reconcile pass did per entity. */
/** An `/api/auth/me` answer, the token it was read with, and the number of
 *  the request (`sessionReadSeq`). */
interface SessionRead {
  session: ResolvedSession;
  token: string | null;
  seq: number;
}

interface ReconcileOutcome {
  /** Reconciled: the replica matches the server for these. */
  done: string[];
  /** Not reconciled, and retried: the fetch failed with no response, 408,
   *  429 or a 5xx, or a newer change raced it. */
  skipped: string[];
  /** Not reconciled, and not retried: the fetch failed in a way it would
   *  fail again (a 400, a response that does not parse). */
  failed: string[];
  /** The pending-request sequence when the pass began fetching. Callers
   *  that share the pass clear only requests at or below it. */
  startedAt: number;
  /** Reconciled from a fetch that stopped at the row cap: rows past the
   *  cap may be missing. Also in `done`. */
  truncated: string[];
}

/** The largest delay `setTimeout` takes, divided by the 1.5 jitter factor. */
const LIVE_CATCH_UP_MAX_MS = Math.floor(2_147_483_647 / 1.5);

/** `liveCatchUpIntervalMs`, defaulted and capped. `null`: off (zero, a
 *  negative number, or not a finite number). */
function liveCatchUpBaseMs(configured: number | undefined): number | null {
  const base = configured ?? 60_000;
  if (!Number.isFinite(base) || base <= 0) return null;
  return Math.min(base, LIVE_CATCH_UP_MAX_MS);
}

/** No response, 408, 429 or a 5xx. A response that does not parse is not
 *  retried. Parity with the Swift engine. */
function isRetryableFetchError(err: unknown): boolean {
  if (err instanceof SyntaxError) return false;
  const status = (err as { status?: number } | null)?.status;
  return status === undefined || status === 408 || status === 429 || status >= 500;
}

/** An entity waiting for a reconcile (see `queuePendingReconcile`). */
interface PendingReconcile {
  /** Orders requests, so a pass clears only the ones made before it. */
  seq: number;
  /** Failed fetches in a row. */
  attempts: number;
  /** When the next fetch may run, on the `monotonicMs` clock. */
  dueAt: number;
  /** Follower requests (`reconcile-request`) waiting for this entity. The
   *  reconcile that answers them sends every fetched row to the tabs. */
  requests: string[];
}

/** One follower request for one entity. */
function reconcileRequestKey(entity: string, request: string): string {
  return `${entity}\n${request}`;
}

function perfNow(): number {
  return typeof performance !== "undefined" && typeof performance.now === "function" ? performance.now() : Date.now();
}

/** The `monotonicMs` clock: elapsed time is read from these reference
 *  readings, so rounding does not add up across calls. */
const retryClock = { base: 0, wall0: Date.now(), perf0: perfNow(), last: 0, lastPerf: perfNow() };

/** Milliseconds on a clock that only moves forward. It counts the larger
 *  elapsed time of `Date.now()` and `performance.now()` since its
 *  reference readings: the first counts time the device slept (some
 *  browsers pause the second). When the device's time is set back by more
 *  than a second (below the other clock, or below this clock's last
 *  reading after a jump forward), it adds the time performance.now()
 *  measured since its last reading and starts again from new readings. */
function monotonicMs(): number {
  const wall = Date.now();
  const perf = perfNow();
  const wallElapsed = wall - retryClock.wall0;
  const perfElapsed = perf - retryClock.perf0;
  const value = retryClock.base + Math.max(wallElapsed, perfElapsed);
  if (wallElapsed < perfElapsed - 1_000 || value < retryClock.last - 1_000) {
    // performance.now() still measured the time since the last reading.
    retryClock.last += Math.max(perf - retryClock.lastPerf, 0);
    retryClock.lastPerf = perf;
    retryClock.base = retryClock.last;
    retryClock.wall0 = wall;
    retryClock.perf0 = perf;
    return retryClock.last;
  }
  retryClock.last = Math.max(retryClock.last, value);
  retryClock.lastPerf = perf;
  return retryClock.last;
}

/**
 * The signed-in user a server-rendered page was rendered for, as the SSR
 * client runtime records it (`setServerSession` in @pylonsync/functions), or
 * undefined. Undefined also for an anonymous or guest page: those name no
 * user to check the stored rows against.
 */
function serverUserIdHint(): string | undefined {
  const value = (globalThis as Record<symbol, unknown>)[Symbol.for("@pylonsync/sync.serverUserId")];
  return typeof value === "string" && value !== "" ? value : undefined;
}

/** Whether `viewer` sees a queued write: a write of unknown owner, one whose
 *  owner waits for the session, or one push would send as `viewer` (the
 *  outbox's rule). */
function writeShownTo(
  m: { owner?: string | null; ownerPending?: boolean },
  viewer: string | null,
): boolean {
  return m.owner === undefined || m.ownerPending === true || ownerVerdict(m.owner, viewer) === "send";
}

export class SyncEngine {
  private config: SyncEngineConfig;
  private cursor: SyncCursor = { last_seq: 0 };
  /** Lifetime token echoed by non-persistent in-memory server logs on pull. */
  private logEpoch: string | null = null;
  /** Monotonic counter bumped whenever a full from-zero replica rebuild
   *  completes (on the leader when `pullInner` finishes from seq 0, or on a
   *  follower when `synced` lands after a broadcast `reset`). Used to gate
   *  `retryWrite` after a `resyncRequired` conflict on both leader and
   *  follower tabs. */
  private recoveryGeneration = 0;
  /** True on a follower tab from `onResetReceived` until the matching
   *  `onSyncedReceived` finishes draining `applyQueue`. */
  private followerResetPendingSync = false;
  /** Per-failed-op recovery generation at the moment `resyncRequired` was
   *  recorded. A later `retryWrite` is unblocked once `recoveryGeneration`
   *  advances past the recorded value and `_synced` is true. */
  private resyncRequiredAtGen = new Map<string, number>();
  /** Server log epoch active when an ordinary CONFLICT was recorded, so a
   *  later `retryWrite` does not attach a NEW epoch to a stale `serverSeq`
   *  from an older lifetime. */
  private conflictEpochByOp = new Map<string, string | null>();
  /** Op IDs received from follower tabs via `onMutationsForwarded`. The leader
   *  pushes them and broadcasts `mutations-failed`, but suppresses its own
   *  `onConflict` callback so only the originating tab runs `onConflict` once. */
  private forwardedOpIds = new Set<string>();
  /** Outbox notifications wait while a write is queued and shown
   *  (`queueAndShow`). */
  private outboxHeld = 0;
  private outboxPending = false;
  private running = false;
  /** Real-time transport — owns its own socket / timers / backoff.
   *  The engine just calls start/stop/send and consumes inbound events
   *  via the TransportHost callbacks (set up below in `transportHost`).
   *  Constructed in start() because followers don't open a transport
   *  at all and SSR-only consumers never reach start(). */
  private transport: Transport | null = null;
  private _connectionStatus: SyncConnectionStatus = "offline";
  private persistence: import("./persistence").ReplicaPersistence | null = null;

  /**
   * Flips true once `start()` has either:
   *   - drained IndexedDB into the in-memory store (data path), OR
   *   - decided the engine has no persistence layer (test / SSR / explicit opt-out).
   *
   * `useQuery`'s `loading` flag consumes this so apps don't render a
   * "Loading…" flash on every page refresh when the disk replica
   * already has the data. Without it, even returning visits show the
   * spinner for the 50–200ms gap between component mount and IndexedDB
   * `loadAllEntities()` resolving — visually identical to a true
   * cold-start fetch.
   */
  private _hydrated = false;
  isHydrated(): boolean {
    return this._hydrated;
  }

  /**
   * True once the engine has a *server-confirmed* initial view: the first
   * pull (snapshot) settled, OR the IndexedDB cache already held rows, OR a
   * fallback deadline elapsed so we never pin forever. This is what
   * `useQuery`'s `loading` waits on — NOT `isHydrated()`. The distinction
   * matters: `isHydrated()` flips true the instant the local cache loads,
   * which on a cold/empty cache (first visit, or right after an org switch
   * wipes the replica) is immediate and EMPTY — so a `loading` gated on it
   * drops to false while the projects/rows are still en route from the
   * server, and the UI flashes its empty state for the ~seconds until the
   * pull lands. Gating on this signal keeps `loading` true through that
   * window so callers can show a skeleton instead.
   */
  private _initialSyncSettled = false;
  isInitialSyncSettled(): boolean {
    return this._initialSyncSettled;
  }

  private _initialSyncFallback: ReturnType<typeof setTimeout> | null = null;

  /**
   * True once a pull completed against the server in this run since the
   * last replica reset. Unlike `isInitialSyncSettled()`, a warm cache does
   * not set it and there is no fallback deadline: it stays false while the
   * replica holds only what IndexedDB had (possibly stale or partial) and
   * while the server is unreachable. A replica reset (identity or org
   * switch, 410 resync) clears it until the re-pull lands. Follower tabs
   * take it from the leader.
   */
  private _synced = false;
  isSynced(): boolean {
    return this._synced;
  }

  private _progress: SyncProgress = {
    pulling: false,
    snapshot: false,
    rows: 0,
    pages: 0,
    synced: false,
  };

  /**
   * How far the current pull has got: whether one is running, whether it
   * is a snapshot, and the rows and pages received. Apps render from the
   * session as soon as it resolves and show this while the replica fills.
   * A new object on every change, so it works as a `useSyncExternalStore`
   * snapshot. Follower tabs report `pulling: false` (the leader pulls).
   */
  syncProgress(): SyncProgress {
    return this._progress;
  }

  private setProgress(patch: Partial<SyncProgress>): void {
    const next = { ...this._progress, ...patch, synced: this._synced };
    const prev = this._progress;
    if (
      next.pulling === prev.pulling &&
      next.snapshot === prev.snapshot &&
      next.rows === prev.rows &&
      next.pages === prev.pages &&
      next.synced === prev.synced
    ) {
      return;
    }
    this._progress = next;
    this.store.notify(SYNC_PROGRESS_CHANNEL);
  }

  /** Flip `_synced` true (idempotent), notify, and tell follower tabs. */
  private markSynced(): void {
    if (this._synced) return;
    this._synced = true;
    this.setProgress({});
    this.store.notify();
    if (this.isMultiTabLeader) this.broadcastToTabs({ type: "synced" });
  }

  /** Flip `_initialSyncSettled` true (idempotent) + notify so `useQuery`
   *  re-reads and drops its loading state. */
  private markInitialSyncSettled(): void {
    if (this._initialSyncFallback !== null) {
      clearTimeout(this._initialSyncFallback);
      this._initialSyncFallback = null;
    }
    if (this._initialSyncSettled) return;
    this._initialSyncSettled = true;
    this.store.notify();
  }

  /** Safety net so `loading` never pins: settle after a deadline even if no
   *  pull lands (offline, or a multi-tab follower of an empty entity that
   *  never receives a broadcast). The real pull settles it far sooner in the
   *  normal case. Re-armable — a replica wipe (org switch / token flip) resets
   *  the signal and re-arms this. */
  private armInitialSyncFallback(): void {
    if (this._initialSyncFallback !== null) clearTimeout(this._initialSyncFallback);
    this._initialSyncFallback = setTimeout(() => {
      this._initialSyncFallback = null;
      this.markInitialSyncSettled();
    }, 12_000);
  }

  /**
   * True when the engine drained at least one row OR a saved cursor
   * out of IndexedDB during `start()`. Distinguishes a returning user
   * (cached replica may contain rows the server has since deleted) from
   * a true first-time user (cache empty, pull-from-0 IS canonical
   * truth).
   *
   * Used by the WS `onConnected` fast-path: `lastPullStartedFromZero`
   * only fires the reconcile-skip when this flag is ALSO false. A
   * returning user whose IDB cursor somehow rolled back to 0 (rare:
   * partial wipe, corrupt write) must still get the reconcile pass —
   * otherwise rows deleted on the server while the tab was closed
   * survive forever.
   *
   * Read-only after start() observes the IDB load.
   */
  private _hadCachedReplica = false;

  /**
   * Which identity (resolved `userId`, or `null` when logged out) the
   * currently-hydrated replica belongs to. Loaded from disk on cold start
   * and re-tagged after every (re)sync. `undefined` means "unknown" — a
   * pre-tag replica or a fresh engine; the guard must NOT treat that as a
   * mismatch. Used to wipe the replica when a different user signs in on
   * the same browser across a page reload — the leak `observeToken` can't
   * see, because a fresh engine has no prior token to compare against.
   */
  private _replicaIdentity: string | null | undefined = undefined;

  /**
   * The signed-in user a server-rendered page names (see `startInner`). Set
   * until the session resolves. While it is set, a new write or upload
   * belongs to this user, and the stored writes of another user are kept in
   * the queue but not shown. The stored replica's identity does not change
   * this: a queue can hold writes of a user other than the replica's.
   */
  private pageOwner: string | undefined = undefined;

  /**
   * Sticky flag: a persisted row/cursor write degraded (IDB quota /
   * abort), so the on-disk replica is known to be behind the in-memory
   * cursor. Once set, `enqueueApply` STOPS advancing the persisted
   * cursor — persisting a cursor ahead of the durable rows would make
   * the next cold start skip them forever (cursor-ahead-of-replica). The
   * in-memory replica stays authoritative for the live session; on
   * restart the lagging on-disk cursor simply re-pulls the gap. Resets to
   * false only on `resetReplicaInner` (full wipe + resync, disk is clean
   * again). A storage-pressured tab thus degrades to "re-pull on restart"
   * — like a memory-only client — instead of silently losing rows.
   */
  private persistDegraded = false;
  /** Set when `/api/sync/relay-token` answers 404: the server does not use
   *  a relay for this app, so this engine syncs over the server's socket. */
  private relayUnavailable = false;

  readonly store: LocalStore;
  readonly mutations: MutationQueue;
  /** Files queued with `queueUpload`, sent when there is a network. */
  readonly uploads: UploadManager;

  /**
   * Stable per-client identifier. Minted on first construction, not
   * necessarily persisted (depends on what the host provides).
   * Included on every PushRequest so the server can correlate retries and
   * track per-client diagnostics. Not auth — do not trust this to identify
   * a user.
   */
  readonly clientId: string;

  /** Presence state for this client. */
  private presenceData: Record<string, unknown> = {};

  /**
   * Token observed on the last pull. When the token changes (anonymous →
   * signed in, or user A → user B), the set of rows the server will expose
   * changes — so the cursor from the previous identity is meaningless.
   * Compared on every pull; a mismatch triggers an automatic resync.
   *
   * Owns the resolved session, the last-seen token, the last-seen
   * tenant, and the null→X / X→Y / token-flip verdicts that used to
   * be inlined across pull / refresh / reconcile. The engine acts on
   * the verdicts (reset, pull, notify); the resolver decides nothing
   * on its own. See session-resolver.ts.
   *
   * Exposed (read-only) so tests and plugins can inspect or simulate
   * identity transitions without re-implementing the comparison.
   */
  readonly session: SessionResolver = new SessionResolver();

  /**
   * Multi-tab orchestrator — owns the cross-tab protocol: broker
   * lifecycle, election, inbound message dispatch, outbound broadcasts.
   * Engine receives inbound events via hooks (see `multiTabHooks()`).
   *
   * Constructed lazily in `start()` because SSR-only consumers that
   * never reach start() shouldn't pay for the broker. */
  private orchestrator: MultiTabOrchestrator | null = null;
  /** Mirror of `orchestrator.isLeader()` kept on the engine for the
   *  many `if (this.isMultiTabLeader)` gates throughout the codebase.
   *  Updated via the orchestrator's onInitialLeader / onLatePromote /
   *  onDemote hooks. Defaults to false so a tab joining an existing
   *  election stays a passive follower until the orchestrator
   *  explicitly promotes us — a `true` default would let a late
   *  joiner whose orchestrator never fires onPromote (because it was
   *  never leader) silently run as a leader. */
  private isMultiTabLeader = false;
  /** Number of the last `/api/auth/me` request sent. Each request takes
   *  the next number. */
  private sessionReadSeq = 0;
  /** Number of the newest request whose answer was applied. An answer to
   *  an older request is dropped: it can describe the session before a
   *  change, such as an org switch, and applying it would undo the change
   *  and wipe the writes queued under it. An answer that comes from
   *  another tab takes a new number when it is applied. */
  private sessionAppliedSeq = 0;
  /** `sessionReadSeq` when a session change was last reported
   *  (`notifySessionChanged`). Until the answer to a later request is
   *  applied, the session is owed: `syncNow` and `refreshSessionIfStale`
   *  read it again, and a failed read is retried with backoff. */
  private sessionChangeSeq = -1;
  /** One-shot guard for the cross-app keyspace-collision warning. */
  private warnedForeignToken = false;

  /**
   * Serialized apply queue. Every change-event apply — from WS onmessage,
   * pull(), or session-changed catchup — chains onto this promise so
   * applies execute in arrival order. Without this, two WS messages or
   * two concurrent pull()s race: seq 3's persistence can land before
   * seq 2's, leaving the row at the older value AND the cursor briefly
   * regressing if writes complete out of order. The queue also gates
   * the cursor advance so `last_seq` only moves forward.
   */
  private applyQueue: Promise<void> = Promise.resolve();

  /**
   * Live-event hold buffer, active while ANY pull is in flight.
   *
   * From-zero snapshot: a snapshot is full state as-of `snapshot_seq` S; its
   * rows arrive tagged `seq = S`. If a live WS frame (or a tab broadcast) at
   * `seq = S+k` applies FIRST — during the snapshot's (possibly multi-page)
   * HTTP fetch — it advances the cursor past S, and then EVERY snapshot row
   * (seq ≤ S) is dropped by the monotonic filter in enqueueApply, leaving a
   * near-empty replica with the cursor persisted ahead (no 410, no heal until
   * a reconcile happens to fire).
   *
   * Delta catch-up has the SAME leapfrog: a live frame at seq S+k landing
   * mid-catch-up advances the cursor past the not-yet-pulled gap (cursor, S+k),
   * and when the pull then delivers those gap events the monotonic filter
   * drops them — silently missing rows until the next reconcile sweeps them.
   *
   * The store has no per-row seq guard, so we can't just apply out-of-order —
   * an older row would clobber a newer live update. So we ORDER them: hold
   * live/broadcast applies here while pulling, then replay them (seq-filtered)
   * AFTER the pull lands. On a failed pull the buffer is DISCARDED — the
   * cursor didn't reach the held seqs, so the next pull re-fetches those
   * events from the log. null = no pull in flight → normal apply.
   */
  private pullHold: ChangeEvent[] | null = null;

  /**
   * A pull failed, so the cursor is behind events the log holds. Until a
   * pull succeeds, live frames are not applied: one would move the cursor
   * past the events the pull could not read, and they would never apply.
   * The next pull delivers the live events from the log.
   */
  private catchUpRequired = false;
  /** The server ended the last connection because it could not deliver
   *  to it (see `TransportHost.onDisconnected`). The next connection's
   *  pull is followed by a session refresh and a full reconcile. */
  private resyncAfterReconnect = false;
  /** Only a pull with a start number above this lifts `catchUpRequired`.
   *  A pull that started before an unreadable frame may not hold the
   *  change that frame carried. See `requireCatchUp`. */
  private catchUpAfter = 0;
  /** A connection's first pull failed; its reconcile runs after the
   *  catch-up pull (generation of that connection). */
  private reconcileAfterCatchUp: number | null = null;

  /**
   * Live frames from the current socket, held from the moment it opens
   * until a pull that started after the server's `sync-ready` frame has
   * landed. The server sends `sync-ready` once the socket gets every
   * later change; a pull started before that can miss a change committed
   * in between, and a held frame applied after such a pull would move
   * the cursor past it. `null` when no connection is being set up.
   */
  private connectionHold: {
    generation: number;
    events: ChangeEvent[];
    bytes: number;
    /** The hold passed its limit and dropped frames: catch up instead. */
    overflowed: boolean;
  } | null = null;
  /** Numbers live connections; a fence belongs to one of them. */
  private connectionGeneration = 0;
  /** A connection is open (between `openConnection` and
   *  `closeConnection`). */
  private connectionOpen = false;
  /** The open connection's `sync-ready` frame carried `ordered: 1`: the
   *  server sends its changes in number order and ends the connection
   *  when it cannot. A live change may then skip numbers (another user's
   *  rows). Without it, a skipped number may be a lost change. */
  private connectionOrdered = false;
  /** The periodic pull of the open connection (`liveCatchUpIntervalMs`). */
  private liveCatchUpTimer: ReturnType<typeof setTimeout> | null = null;
  /** `pullStarts` when the open connection's `sync-ready` arrived; null
   *  before it does. A pull numbered above it started after the server
   *  registered the connection. */
  private connectionReadyAt: number | null = null;
  /** Resolves the current connection's wait for `sync-ready`. */
  private syncReadyWaiter: (() => void) | null = null;
  /** Pulls started (leader only). See `pullStartedAfter`. */
  private pullStarts = 0;
  /** Start number of the newest pull that succeeded. */
  private lastSucceededPullStart = 0;
  /** Start number of the pull that finished last, failed or not. */
  private lastFinishedPullStart = 0;

  /**
   * Between `enterBackground()` and `enterForeground()`: the live
   * connection is closed and does not reconnect.
   */
  private suspended = false;

  /**
   * Serialized channel for outbound network ops (pull, push, reconcile,
   * refresh, resetReplica). Replaces the per-op `inFlightX` mutexes +
   * the fire-and-forget `void refreshResolvedSession()` calls that used
   * to race against in-flight pulls and reconciles. Apply stays
   * separate (see `applyQueue` above) so WS events don't block on a
   * pull's HTTP round-trip.
   */
  private opQueue: OpQueue = new OpQueue();

  /**
   * Serialized chain for session-transition application. Multiple
   * concurrent triggers (`refreshResolvedSession` from app code +
   * a `session-changed` envelope landing over WS + a multi-tab
   * `session` broadcast) all enqueue here. Without it, two
   * inspect-then-commit pairs interleave on the microtask queue
   * and the older session can commit AFTER the newer, leaving the
   * engine pinned to a stale tenant.
   */
  private sessionChain: Promise<void> = Promise.resolve();

  /**
   * Registered consumers for binary WebSocket frames. SyncEngine itself
   * doesn't decode binary — it just owns the WS connection and routes
   * frames to whoever signed up via [`onBinaryFrame`]. The first
   * consumer is `@pylonsync/loro` for CRDT snapshots / updates;
   * future binary use cases (file streaming, etc.) register the same
   * way so this layer stays use-case-agnostic.
   *
   * Set rather than Array so a hot-reload re-registration of the same
   * handler doesn't double-invoke. Caller-provided handler identity
   * is the dedup key.
   */
  private binaryHandlers: Set<(bytes: Uint8Array) => void> = new Set();

  /**
   * Server-side ephemeral subscriptions (CRDT row subs, reactive query
   * subs, future kinds). Owns the WS replay bookkeeping — each kind
   * registers the message that re-creates its server-side state, and
   * `ws.onopen` replays the bundle on reconnect. Kind-specific concerns
   * (CRDT refcount, reactive handler routing) stay below as their own
   * maps. See server-subscriptions.ts.
   */
  private serverSubs!: ServerSubscriptions;

  /** Coordinator for every "this tab wants live updates" subscription —
   *  CRDT row subs + reactive query subs, leader bookkeeping + follower
   *  forwarding. The engine delegates `subscribeCrdt` / `unsubscribeCrdt`
   *  / `subscribeReactive` / `unsubscribeReactive` to it, and routes
   *  inbound multi-tab `sub-register` / `sub-unregister` / `reactive-msg`
   *  envelopes through it. Constructed lazily in start() because
   *  serverSubs isn't built until then. */
  private subscriptions!: SubscriptionCoordinator;

  /** Room presence subscriptions. Replaces the per-component
   *  setInterval(GET /api/rooms/<room>, 5s) polling loop the `useRoom`
   *  hook used to run for every channel. New server protocol
   *  (v0.3.214+): the client sends `room-subscribe` / `room-unsubscribe`
   *  over the existing WS, and the server pushes `room-snapshot` /
   *  `room-update` whenever membership changes.
   *
   *  This engine field is leader-only (followers forward register /
   *  unregister calls over the multi-tab channel — the leader's
   *  registry is the single source of truth on the wire). Constructed
   *  lazily in start() so SSR-only callers don't pay for it. */
  private rooms!: RoomSubscriptions;

  /** Per-room set of follower tabIds that have forwarded a
   *  `room-sub-register`. Leader-only. Mirrors `crdtForwarders` in the
   *  SubscriptionCoordinator — the WS room sub stays alive until both
   *  the local refcount AND this set are empty. A separate map on the
   *  engine (instead of inside RoomSubscriptions) because the registry
   *  is leader-local and forwarder bookkeeping is multi-tab specific. */
  private roomForwarders: Map<string, Set<string>> = new Map();

  /**
   * Listeners notified when the server signals a per-subscriber row
   * revocation (`row-revoked` envelope). Used by `@pylonsync/loro`
   * to evict the LoroDoc registry entry for a row whose policy was
   * revoked mid-session. Plain Set so identity is the dedup key.
   */
  private rowEvictionListeners: Set<(entity: string, rowId: string) => void> =
    new Set();

  /**
   * Register a binary-frame handler. Returns an unsubscribe fn that
   * pulls the handler back out — call on hook unmount / module
   * teardown so handlers don't leak.
   *
   * Multiple handlers can register concurrently; each gets called for
   * every binary frame the WS receives. Handlers should be cheap and
   * non-throwing — exceptions are caught and logged but the message
   * is otherwise dropped for that handler.
   */
  onBinaryFrame(handler: (bytes: Uint8Array) => void): () => void {
    this.binaryHandlers.add(handler);
    return () => {
      this.binaryHandlers.delete(handler);
    };
  }

  /**
   * True when the server session of a server-rendered page is this
   * engine's session too: see `SyncEngineConfig.pageSession`.
   */
  usesPageSession(): boolean {
    return this.config.pageSession === true && this.config.token === undefined;
  }

  /** Read the cached resolved session. Null user = anonymous. */
  resolvedSession(): ResolvedSession {
    return this.session.resolved();
  }

  /**
   * Whether `/api/auth/me` has answered during this run. Before that,
   * `resolvedSession()` returns the empty placeholder, which readers must
   * not mistake for a signed-out user. Notified through the same store
   * channel as the session itself.
   */
  sessionResolved(): boolean {
    return this.session.hasObserved();
  }

  /**
   * Coarse connection state (see `SyncConnectionStatus`). Updated as
   * the WS opens/closes and reconnect attempts run; subscribers re-
   * render via the same store notify channel as live queries, so
   * `useSyncStatus` is just a thin reader.
   */
  connectionStatus(): SyncConnectionStatus {
    return this._connectionStatus;
  }

  /**
   * Count of optimistic writes still queued locally (not yet acked by the
   * server) — i.e. the offline outbox depth. 0 when fully synced. Read by the
   * dev HUD's sync row; also handy for a "saving…" indicator.
   */
  pendingCount(): number {
    return this.mutations.pending().length;
  }

  private outboxCache: {
    version: number;
    uploadVersion: number;
    owner: string | null | undefined;
    value: Outbox;
  } | null = null;

  /**
   * Writes made here that the server has not applied yet (`pending`:
   * offline, or waiting for a sign-in), and writes the server rejected
   * (`failed`, with its error). Oldest first. The same object is
   * returned until the queue changes, so it can back
   * `useSyncExternalStore`. Changes notify store subscribers on
   * `OUTBOX_CHANNEL`.
   */
  outbox(): Outbox {
    const version = this.mutations.version();
    const uploadVersion = this.uploads.version();
    const owner = this.currentOwner();
    if (
      this.outboxCache &&
      this.outboxCache.version === version &&
      this.outboxCache.uploadVersion === uploadVersion &&
      this.outboxCache.owner === owner
    ) {
      return this.outboxCache.value;
    }
    const uploads = this.uploads.list();
    const byTime = (a: OutboxItem, b: OutboxItem) => a.createdAt - b.createdAt;
    // Another user's queued writes stay queued (push drops or holds them)
    // but are not shown.
    const visible = (m: { owner?: string | null; ownerPending?: boolean }) =>
      m.owner === undefined || m.ownerPending === true || ownerVerdict(m.owner, owner) === "send";
    const replacements = this.mutations.replacements();
    const value: Outbox = {
      pending: [
        ...byCreatedAt(this.mutations.pending().filter(visible)).map((m) => toOutboxItem(m, owner, replacements)),
        ...uploads.filter((u) => u.status === "pending" && visible(u)).map(uploadOutboxItem),
      ].sort(byTime),
      failed: [
        ...this.mutations.failed().filter(visible).map((m) => toOutboxItem(m, owner, replacements)),
        ...uploads.filter((u) => u.status === "failed" && visible(u)).map(uploadOutboxItem),
      ].sort(byTime),
    };
    this.outboxCache = { version, uploadVersion, owner, value };
    return value;
  }

  /**
   * Send a failed write again, with `data` (when given) merged over the
   * fields it set. The write is applied locally again at once (the
   * rejection rolled it back) and queued under a new op id. Settles like
   * `insert`: resolves with the new op id once the server applies it or
   * it is queued offline, and rejects with a `MutationRejectedError` when
   * the server rejects it again (it is then failed again, with the new
   * error).
   *
   * A write is only ever sent as the user who made it. Throws
   * `MutationRejectedError` with code `OWNER_MISMATCH` when someone else
   * is signed in, and `OWNER_UNKNOWN` when it is not yet known who is
   * signed in (or the write predates owner tracking). Dismiss those.
   */
  async retryWrite(
    id: string,
    data?: Row,
    opts?: { baseSeq?: number },
  ): Promise<string> {
    if (this.uploads.get(id)) {
      // An upload is sent as it was queued; `data` does not apply.
      await this.uploads.retry(id);
      return id;
    }
    const m = this.mutations.get(id);
    if (!m || m.status !== "failed") {
      throw new Error(`retryWrite: no failed write with id ${id}`);
    }
    const reject = (code: string, message: string) =>
      new MutationRejectedError(message, {
        code,
        opId: id,
        entity: m.change.entity,
        rowId: m.change.row_id,
        kind: m.change.kind,
      });
    const current = this.currentOwner();
    if (current === undefined || m.owner === undefined || m.ownerPending) {
      throw reject(
        "OWNER_UNKNOWN",
        "This write cannot be sent again: it is not known who made it or who is signed in.",
      );
    }
    // The push's rule: the owner, or a guest who has since signed in.
    if (ownerVerdict(m.owner, current) !== "send") {
      throw reject(
        "OWNER_MISMATCH",
        "This write was made by another user and cannot be sent as the signed-in user.",
      );
    }
    const { entity, row_id: rowId, kind } = m.change;
    // Refresh `base_seq` (and `base_epoch`) on retry when conflict detection is
    // active or the original op used `base_seq`:
    // - When `resyncRequired` is true (or `serverSeq < original base_seq` after
    //   a non-persistent server restart), require a confirmed from-zero replica
    //   recovery BEFORE capturing the rollback row or replacing the failed
    //   write (unless the caller explicitly opted out with `baseSeq: null`).
    const needsLifetimeReset =
      m.resyncRequired === true ||
      (m.serverSeq !== undefined &&
        m.change.base_seq !== undefined &&
        m.serverSeq < m.change.base_seq);
    if (needsLifetimeReset && opts?.baseSeq !== null) {
      const recordedGen = this.resyncRequiredAtGen.get(id);
      const alreadyRecovered =
        recordedGen !== undefined &&
        this.recoveryGeneration > recordedGen &&
        this._synced;
      if (!alreadyRecovered) {
        if (!this.isMultiTabLeader) {
          throw reject(
            "RESYNC_REQUIRED",
            "Wait for the active tab to finish resyncing before retrying this write.",
          );
        }
        const rebuilt = await this.resyncReplicaForRecovery();
        if (!rebuilt) {
          throw reject(
            "RESYNC_FAILED",
            "Could not resync replica with server before retrying this write.",
          );
        }
      }
    }
    this.resyncRequiredAtGen.delete(id);
    const conflictEpoch = this.conflictEpochByOp.get(id);
    // If an ordinary conflict was captured under an older log epoch and the
    // replica has since moved to a different epoch, refuse to pair the old
    // epoch's `serverSeq` with the new epoch unless the caller passed an
    // explicit `baseSeq` (or `null` to opt out).
    if (
      !needsLifetimeReset &&
      opts?.baseSeq === undefined &&
      m.errorCode === "CONFLICT" &&
      conflictEpoch !== undefined &&
      conflictEpoch !== this.logEpoch
    ) {
      throw reject(
        "RESYNC_REQUIRED",
        "The server log epoch changed after this conflict was recorded; re-read the row and pass an explicit baseSeq or dismiss and re-apply.",
      );
    }
    this.conflictEpochByOp.delete(id);
    // Capture rollback snapshot AFTER any resync so a subsequent rejection
    // restores the refreshed row rather than stale pre-resync data.
    const before = this.store.get(entity, rowId);
    const prev = before ? { ...before } : null;
    let refreshedBaseSeq: number | null | undefined;
    let refreshedBaseEpoch: string | null | undefined;
    let isAutoBase = false;
    if (kind !== "insert") {
      if (opts?.baseSeq !== undefined) {
        refreshedBaseSeq = opts.baseSeq;
        refreshedBaseEpoch = opts.baseSeq === null ? null : this.logEpoch;
      } else if (this.config.conflictDetection || m.change.base_seq !== undefined) {
        if (needsLifetimeReset) {
          // A recovered cursor of 0 is still a valid guarded watermark paired
          // with the new `logEpoch`; reserve `null` for intentional opt-out.
          refreshedBaseSeq = this.cursor.last_seq;
        } else if (m.errorCode === "CONFLICT" && m.serverSeq !== undefined) {
          // Default to the exact conflicting version the user/handler resolved
          // against (`m.serverSeq`) when the server returned `server_row` so
          // a concurrent live edit during resolution is not silently
          // overwritten. When the server withheld `server_row` (policy/scope),
          // fall back to the local row's observed seq instead of assuming an
          // unseen server revision as the base.
          refreshedBaseSeq =
            m.serverRow !== undefined
              ? m.serverSeq
              : this.store.serverSeq(entity, rowId) ||
                (m.change.base_seq ?? this.cursor.last_seq);
        } else {
          // The latest server version of the row this tab saw, from a
          // change event or a reconcile (0 = none seen).
          refreshedBaseSeq =
            this.store.serverSeq(entity, rowId) || this.cursor.last_seq;
        }
        refreshedBaseEpoch = this.logEpoch;
        isAutoBase = Boolean(this.config.conflictDetection);
      }
    }
    const newId = this.queueAndShow(() =>
      this.mutations.retry(
        id,
        data,
        kind === "insert" ? undefined : prev,
        refreshedBaseSeq,
        refreshedBaseEpoch,
        isAutoBase,
        current,
      ),
    );
    this.broadcastToTabs({ type: "mutations-removed", opIds: [id] });
    await this.sendAndAwait(newId);
    return newId;
  }

  /** Drop a failed write after the user has seen it. Its local change
   *  was already rolled back. Returns false when there is no failed write
   *  with that id; a pending write cannot be dismissed. */
  dismissWrite(id: string): boolean {
    if (this.uploads.get(id)) return this.uploads.dismiss(id);
    if (!this.mutations.dismiss(id)) return false;
    this.resyncRequiredAtGen.delete(id);
    this.conflictEpochByOp.delete(id);
    this.broadcastToTabs({ type: "mutations-removed", opIds: [id] });
    return true;
  }

  /**
   * Keep a file on the device and upload it when there is a network, then
   * set it on the record it belongs to. Returns at once.
   *
   * At once, `attach.entity`/`attach.id` gets `attach.field` (and
   * `attach.urlField`, when given) = `local:<localId>` as a queued write,
   * so the record shows the file from the device (`uploadLocalUrl`). When
   * the upload finishes, a second queued write sets the file's id (and
   * URL). Both are ordinary writes: policies and owner rules apply.
   *
   * The file is sent only as the user who queued it. Throws
   * `UploadQueueFullError` past `maxQueuedUploadBytes`. Pending and failed
   * uploads show in `outbox()` with kind `"upload"`; retry and dismiss them
   * with `retryWrite` / `dismissWrite`.
   */
  queueUpload(
    file: Blob,
    opts: {
      attach: UploadAttachTarget;
      filename?: string;
      contentType?: string;
      visibility?: FileVisibility;
    },
  ): Promise<QueuedUploadHandle> {
    return this.uploads.enqueue(file, opts);
  }

  /** An object URL for a queued file (`local:<localId>` without the
   *  prefix), or null when no queued upload has that id. */
  uploadLocalUrl(localId: string): string | null {
    return this.uploads.localUrl(localId);
  }

  /** Apply the queued writes to the replica again after a reload. An
   *  optimistic change lives only in memory, so without this a row
   *  written offline vanished from the screen on reload (it was still
   *  queued and still reached the server later). Oldest first, so an
   *  update of a row inserted offline finds the row. */
  /**
   * Writes the server applied: each stays shown until its change event
   * reaches the store (`LocalStore.ackWrite`). `seqs` maps an op id to the
   * seq it committed at; an op without one stops being shown at once.
   */
  /** Writes the server applied stay shown until their change events
   *  reach the store; one at or below the cursor already has. */
  private ackWrites(opIds: string[], seqs: Record<string, number>): void {
    for (const id of opIds) {
      const m = this.mutations.get(id);
      if (!m) continue;
      const seq = seqs[id];
      const pendingSeq = seq !== undefined && seq > this.cursor.last_seq ? seq : undefined;
      this.store.ackWrite(m.change.entity, m.change.row_id, id, pendingSeq);
    }
  }

  /** Show a write made in this tab over its row, at its place in the
   *  queue. */
  private showQueued(m: PendingMutation): void {
    this.store.applyPendingWrite(m, "local");
  }

  /** Queue a write made in this tab (`add` returns its op id) and show
   *  it. Outbox listeners hear of it after it is shown, so an optimistic
   *  edit they make goes over it. */
  private queueAndShow(add: () => string): string {
    this.outboxHeld += 1;
    try {
      const opId = add();
      this.recordWriteEpoch(opId);
      this.showQueued(this.mutations.get(opId)!);
      return opId;
    } finally {
      this.outboxHeld -= 1;
      if (this.outboxHeld === 0 && this.outboxPending) {
        this.outboxPending = false;
        this.store.notify(OUTBOX_CHANNEL);
      }
    }
  }

  /** Record the tenant number a write was made under (`writeEpochs`). A
   *  follower that has not heard the leader's number records none. */
  private recordWriteEpoch(opId: string): void {
    if (this.isMultiTabLeader || this.tenantEpochKnown) this.writeEpochs.set(opId, this.tenantEpoch);
  }

  /** Send queued writes to the leader with the tenant number each was
   *  made under. */
  private forwardWrites(ops: PendingMutation[]): void {
    const epochs: Record<string, number> = {};
    for (const op of ops) {
      const epoch = this.writeEpochs.get(op.id);
      if (epoch !== undefined) epochs[op.id] = epoch;
    }
    this.broadcastToTabs({ type: "mutations", ops, epochs });
  }

  /** Drop the queued writes made under an earlier tenant number, and
   *  those with no number. Leader only. */
  private dropWritesOfEarlierTenants(): void {
    const keep = new Set<string>();
    const dropped: PendingMutation[] = [];
    for (const m of [...this.mutations.pending(), ...this.mutations.failed()]) {
      if (this.writeEpochs.get(m.id) === this.tenantEpoch) keep.add(m.id);
      else dropped.push(m);
    }
    for (const m of dropped) this.store.dropWrite(m.change.entity, m.change.row_id, m.id);
    this.mutations.clearAll(keep);
    for (const id of [...this.writeEpochs.keys()]) if (!keep.has(id)) this.writeEpochs.delete(id);
    const forwarded = dropped.filter((m) => this.forwardedOpIds.has(m.id));
    if (forwarded.length > 0) {
      this.broadcastToTabs({
        type: "mutations-failed",
        ops: forwarded.map((m) => ({
          opId: m.id,
          error: "discarded: the tenant changed",
          code: "DISCARDED",
        })),
      });
    }
  }

  /** Apply the writes in one batch (see `LocalStore.applyPendingWrites`),
   *  each from where it comes from (`writeSource`). */
  private reapplyPendingWrites(pending: PendingMutation[] = this.mutations.pending()): void {
    const viewer = this.session.hasObserved() ? undefined : this.pageOwner;
    const shown = viewer === undefined ? pending : pending.filter((m) => writeShownTo(m, viewer));
    this.store.applyPendingWrites(shown, (m) => this.writeSource(m));
  }

  /** Where a queued write comes from, after a read or mirror of the
   *  stored queue (`WriteSource`). */
  private writeSource(m: PendingMutation): WriteSource {
    // A write known to come from another tab keeps that origin and its
    // queue time, also when it is read back from the stored queue.
    if (this.forwardedOpIds.has(m.id)) return "forwarded";
    return this.mutations.fromStoredQueue(m.id) ? "stored" : "local";
  }

  /**
   * Mutate connection status + notify subscribers. Idempotent — same-
   * status calls are a no-op so the WS onopen → connected transition
   * doesn't spam re-renders during a stable connection.
   */
  private setConnectionStatus(next: SyncConnectionStatus): void {
    if (this._connectionStatus === next) return;
    this._connectionStatus = next;
    this.store.notify();
    // Back online: send the files queued while offline.
    if (next === "connected") void this.uploads.process();
  }

  /** Sync key-value adapter for hot-path state (token, client_id). */
  readonly storage: import("./storage").Storage;

  constructor(config: SyncEngineConfig) {
    this.config = config;
    this.store = new LocalStore();
    this.mutations = new MutationQueue();
    this.mutations.setChangeListener(() => {
      if (this.outboxHeld > 0) this.outboxPending = true;
      else this.store.notify(OUTBOX_CHANNEL);
    });
    this.mutations.setStorageLostListener(() => this.onQueueStorageLost());
    this.uploads = new UploadManager(
      {
        transport: () => ({
          baseUrl: this.config.baseUrl,
          getToken: () => this.currentToken() ?? undefined,
        }),
        currentOwner: () => this.uploadSessionOwner(),
        ownerForNewUpload: () => this.currentOwner(),
        ownerForPendingUpload: (record, fromEarlierRun) =>
          this.ownerForPendingUpload(record, fromEarlierRun),
        isLeader: () => this.isMultiTabLeader,
        isRunning: () => this.running,
        update: (entity, id, patch, owner) =>
          new Promise<void>((queued) => {
            // An ordinary queued write: its outcome shows in the outbox.
            this.updateAs(owner, entity, id, patch, undefined, queued)
              .catch(() => {})
              .finally(queued);
            // The leader pushes from its own queue, in order.
            if (this.isMultiTabLeader) queued();
          }),
        changed: () => this.store.notify(OUTBOX_CHANNEL),
        broadcast: () => this.broadcastToTabs({ type: "uploads-changed" }),
        later: (ms, fn) => this.later(ms, fn),
      },
      config.maxQueuedUploadBytes,
    );
    this.storage = config.storage ?? defaultStorage();
    this.clientId = generateClientId(this.storage);
    // ServerSubscriptions defers sending until the WS is open (the
    // sendWs helper short-circuits otherwise) so registering before
    // start() is safe — the spec gets replayed on `ws.onopen`.
    this.serverSubs = new ServerSubscriptions((msg) => this.sendWs(msg));
    this.subscriptions = new SubscriptionCoordinator(this.serverSubs, {
      isLeader: () => this.isMultiTabLeader,
      broadcastToTabs: (payload) => this.broadcastToTabs(payload),
    });
    this.rooms = new RoomSubscriptions((msg) => {
      // Leader: send over the WS. Followers don't open a transport;
      // the leader-side WS is the only path to the server.
      if (!this.isMultiTabLeader) return false;
      if (this.transport?.isOpen()) {
        this.transport.send(msg);
        return true;
      }
      return false;
    });
    // When multi-tab coordination is explicitly disabled, this engine
    // is always its own sole leader — even before start(). Tests that
    // construct an engine and call reconcile()/pull() directly without
    // start() rely on this. The dynamic election paths (broker-driven
    // promote/demote) only matter when multiTab is enabled.
    if (this.config.multiTab === false) {
      this.isMultiTabLeader = true;
      this.queueWriter = true;
    }
    // Dev HUD hook: in dev (the server injects `__PYLON_DEV__` into the page),
    // publish a tiny read-only status probe the floating dev overlay polls for
    // the sync row (connection + offline-outbox depth). Gated on the dev marker
    // so it's never present in production. Defensive — never let it break init.
    try {
      const g = globalThis as Record<string, unknown>;
      if (typeof window !== "undefined" && g.__PYLON_DEV__) {
        g.__pylonDevSync = {
          status: () => this.connectionStatus(),
          pending: () => this.pendingCount(),
          rows: () => this.store.size(),
        };
      }
    } catch {
      // ignore — the HUD just won't show a sync row
    }
  }

  /**
   * Hydrate the local store with server-rendered data.
   * Call this before start() to avoid a redundant initial pull.
   * Typically used for SSR: server fetches data + cursor, passes to client.
   */
  hydrate(data: HydrationData): void {
    for (const [entity, rows] of Object.entries(data.entities)) {
      for (const row of rows) {
        const id = (row as Record<string, unknown>).id as string;
        if (id) {
          this.store.applyChange({
            seq: 0,
            entity,
            row_id: id,
            kind: "insert",
            data: row as Record<string, unknown>,
            timestamp: "",
          });
        }
      }
    }
    if (data.cursor) {
      this.cursor = data.cursor;
    }
  }

  /** Start the sync engine. Loads persisted data, pulls updates, then connects for real-time. */
  start(): Promise<void> {
    if (this.running) return this.starting ?? Promise.resolve();
    this.starting = this.startInner();
    return this.starting;
  }

  /** The startup run by the last `start()`, for callers that need it done. */
  private starting: Promise<void> | null = null;
  

  private async startInner(): Promise<void> {
    this.running = true;
    this.setConnectionStatus("connecting");
    warnIfMisconfigured(this.config.baseUrl);
    // Arm the loading-settle safety net before any async work, so a multi-tab
    // follower (which never pulls) or an offline start can't pin loading.
    this.armInitialSyncFallback();

    // Load persisted data if available.
    const shouldPersist =
      this.config.persist !== false &&
      (this.config.persistence != null || typeof indexedDB !== "undefined");
    // A write made before the queue's storage is read is saved by its
    // hydrate, and confirmed only then.
    // Hold first: a failed save is tried again only after the stored
    // queue is read, so it cannot replace what another engine stored.
    this.mutations.holdSavesForStorage();
    this.mutations.resetReadFailure();
    this.mutations.resume();
    this.queueStorage = null;
    if (shouldPersist) {
      try {
        if (this.config.persistence) {
          this.persistence = this.config.persistence;
        } else {
          this.persistence = new IndexedDBPersistence(this.config.appName);
        }
        await this.persistence.open();

        // Warm-load entities + cursor in ONE readonly transaction so
        // the hydrated rows and the cursor we'll advance from are a
        // consistent snapshot. Separate reads could (in a multi-tab
        // race) interleave a mid-load save and read (rows@C, cursor@C+1)
        // — the pull would then skip seqs we never applied. The
        // post-load timing log surfaces cold-IDB pages so a regression
        // (50MB cache, slow disk) is observable.
        const idbLoadStart =
          typeof performance !== "undefined" ? performance.now() : Date.now();
        const { entities: cached, cursor: cachedCursor, hadCache } =
          await this.persistence.loadSnapshot();
        const idbLoadMs =
          (typeof performance !== "undefined" ? performance.now() : Date.now()) -
          idbLoadStart;
        if (idbLoadMs > 100) {
          console.warn(
            `[persistence] cold IDB load took ${idbLoadMs.toFixed(0)}ms (${
              Object.keys(cached).length
            } entities)`,
          );
        }
        // Record whether IDB had a prior session's state. The cold-load
        // fast-path in onConnected (skip post-pull reconcile when the
        // pull was a full snapshot from cursor=0) is only safe when
        // there was no cached replica to begin with — a returning user
        // whose pull-from-cursor misses an offline server-side delete
        // depends on that reconcile pass to catch the ghost row.
        this._hadCachedReplica = hadCache;
        // Rows from an earlier run: the server may have changed them while
        // this app was closed, which counts as offline.
        if (hadCache) this.offlineSinceMatch = true;
        // Which identity the hydrated rows belong to. Compared against the
        // resolved session in `guardReplicaIdentity` before the first pull
        // so a reload-time account switch drops the prior user's rows.
        this._replicaIdentity = await this.persistence.loadIdentity();
        // A server-rendered page names the signed-in user, for an engine
        // that uses the page's session. Rows stored for another user stay
        // out of the store: the page may already render
        // signed in, before `guardReplicaIdentity` drops them from disk.
        // Their cursor stays out too, so the first pull starts from 0.
        const serverUserId = this.usesPageSession() ? serverUserIdHint() : undefined;
        const foreign =
          serverUserId !== undefined &&
          this._replicaIdentity !== undefined &&
          this._replicaIdentity !== serverUserId;
        this.pageOwner = serverUserId;
        let hydrated = false;
        for (const [entity, rows] of foreign ? [] : Object.entries(cached)) {
          for (const row of rows) {
            const id = (row as Record<string, unknown>).id as string;
            if (id) {
              this.store.applyChange({ seq: 0, entity, row_id: id, kind: "insert", data: row, timestamp: "" });
              hydrated = true;
            }
          }
        }
        // applyChange() doesn't notify — it's the low-level primitive.
        // Fire one notify after the hydration loop so useSyncExternalStore
        // subscribers re-read. Without this, if the subsequent pull returns
        // no changes (replica already at cursor), subscribers stay stuck on
        // their initial empty snapshot until the first WS event arrives.
        this._hydrated = true;
        if (hydrated) {
          this.store.notify();
          // Cache already held rows: we have a usable view now, so settle the
          // initial-sync signal immediately — a returning user sees data on
          // frame one; the pull below just refreshes it. (An EMPTY cache does
          // NOT settle here — loading stays true until the pull confirms,
          // which is the whole point: no empty-state flash before first sync.)
          this.markInitialSyncSettled();
        } else {
          this.store.notify();
        }

        // Apply the cached cursor BEFORE pull so the first pull is a
        // delta against where we left off, not a full re-snapshot.
        // Already part of the single loadAll() tx above — assigning
        // here can't race a concurrent save because pull/push haven't
        // started yet (initMultiTab is still ahead).
        if (cachedCursor && !foreign) {
          this.cursor = cachedCursor;
        }

        // Auto-save changes to IndexedDB. Returns a Promise<boolean>
        // (true = durable) so the async apply path (applyChangesAsync)
        // can both await the write before the cursor advances AND hold
        // the persisted cursor back when a write degraded — the fix for
        // "cursor ahead of replica" on crash AND on quota/abort.
        const persistence = this.persistence;
        this.store._persistFn = async (change: ChangeEvent) => {
          if (!persistence) return true;
          return persistChange(persistence, change);
        };

        // The mutation queue's backend. The leader reads it after the
        // election (`takeQueueStorage`): offline writes queued before the
        // tab was closed come back as pending, and are pushed before the
        // first pull, so reconcile cannot sweep their optimistic rows.
        try {
          const { IndexedDBMutationPersistence, IndexedDBPersistence } = await import(
            "./persistence"
          );
          // The queue is stored with the IndexedDB replica, or by the
          // adapter's own `mutationPersistence()`. An adapter without one
          // keeps queued writes in memory only.
          const mqPersistence =
            persistence instanceof IndexedDBPersistence
              ? new IndexedDBMutationPersistence(persistence)
              : (persistence.mutationPersistence?.() ?? null);
          // Read and written after the election, by the leader only.
          this.queueStorage = mqPersistence;
          if (persistence instanceof IndexedDBPersistence) {
            // Queued files live in their own database (see upload-queue.ts).
            await this.uploads.attachStore(new IndexedDBUploadStore(this.config.appName));
          }
        } catch {
          // Queue persistence optional — memory-only still works.
        }
      } catch {
        // IndexedDB not available — continue without persistence.
      }
    }
    // Always flip `_hydrated` true by this point — even when persist
    // was off or IndexedDB threw. useQuery's loading semantics depend
    // on it; leaving false would pin every app with persist:false
    // into a permanent "Loading…" state.
    this._hydrated = true;

    // Multi-tab coordination: elect a leader before deciding whether
    // to open the WS / pull / poll. Followers stay passive and mirror
    // applied changes broadcast by the leader. The election settles
    // in ~250ms; if the broker is unavailable (no BroadcastChannel)
    // every tab is implicitly its own leader.
    //
    // Bootstrap parallelization: the election (~250ms) and
    // /api/auth/me (~60ms) are independent — kick both off, then
    // await election first. If we lose the election we discard the
    // session result and let the leader broadcast its session over
    // the multi-tab channel; the "leader-only network writes"
    // invariant is preserved because no peers have observed our
    // pending /api/auth/me request and no apply has happened yet.
    const electionPromise = this.initMultiTab();
    const sessionPromise = this.fetchSessionBootstrap().catch(() => null);
    await electionPromise;

    if (!this.isMultiTabLeader) {
      // The leader writes the stored queue; this tab's writes stay in
      // memory until the leader confirms it saved them.
      this.queueWriter = false;
      void this.mutations.detachPersistence();
      this.mutations.releaseSaves();
      // Show the writes waiting in the stored queue, as the leader does.
      // They go to the leader with this tab's own writes below.
      let shown = false;
      if (this.queueStorage) {
        try {
          this.mutations.mirror(await this.queueStorage.loadAll());
          this.reapplyPendingWrites(this.mutations.pending());
          shown = true;
        } catch {
          // The stored writes show once the leader's pushes apply.
        }
      }
      // This tab's own writes go back over the rows just loaded from the
      // replica.
      if (!shown) this.reapplyPendingWrites(this.mutations.forwardable());
      // Follower path: rely on the leader's broadcasts for session +
      // applied changes. The broker is wired to forward inbound
      // messages into the engine. The sessionPromise we kicked off
      // above resolves into the void; the leader's broadcast will
      // deliver the authoritative view. Swallow any pending error so
      // it doesn't surface as an unhandled rejection.
      void sessionPromise.then(
        () => {},
        () => {},
      );
      // Replay every subscription made BEFORE the election settled.
      // Those calls took the follower branch and broadcast to a
      // not-yet-constructed orchestrator — a silent no-op — so the
      // leader never learned this tab wants anything. The leader-side
      // mirror of this is seedServerSubsFromLocalInterest below; the
      // follower side was missing, which left a second tab opening a
      // CRDT doc the leader already held rendering EMPTY forever (no
      // crdt-subscribe ever reached the leader, so neither the server
      // catch-up nor the cached-snapshot replay fired). Rooms,
      // observed entities, and hydrated offline mutations strand the
      // same way — replay the full bundle, mirroring what
      // request-sub-replay does after a leader flip.
      this.subscriptions.replayForwardedSubs();
      for (const roomId of this.rooms.roomIds()) {
        this.broadcastToTabs({ type: "room-sub-register", room: roomId });
      }
      for (const entity of this.observedEntities) {
        this.broadcastToTabs({ type: "entity-observe", entity });
      }
      this.forwardReconcileRequests();
      const pendingOps = this.mutations.forwardable();
      if (pendingOps.length > 0) {
        this.forwardWrites(pendingOps);
      }
      // Ask the leader whether it has synced; it answers with `synced`.
      this.broadcastToTabs({ type: "sync-status-request" });
      return;
    }

    // Leader path. Read the stored queue: offline writes from an earlier
    // run show again, and are pushed below.
    await this.takeQueueStorage({ replicaLoaded: true });

    // If any subscribeCrdt / subscribeReactive call came
    // in before start() (or before initMultiTab settled), it took the
    // default-follower branch and tried to broadcast to a not-yet-
    // running broker. Now that we know we ARE the leader, populate
    // serverSubs from local interest so the WS subscribe frames go
    // out on the next connect. Idempotent w.r.t. subscribe calls that
    // happen later through the normal leader branch.
    this.seedServerSubsFromLocalInterest();

    // Seed the server-resolved session before the first pull so
    // `useSession` subscribers see the right tenant from frame one,
    // and the resolver's lastSeenTenant is populated before any
    // subsequent flip can race with it. We pre-fired the HTTP fetch
    // above (in parallel with election); apply its result now.
    // Falls through to a normal refresh on network/parse error so
    // we don't get stuck without a session.
    let bootstrapSession = await sessionPromise;
    // A sign-in during startup changes the token while the first answer is
    // in flight. The identity guard below must compare the replica with the
    // session of the current token, so read it again. A failed read falls
    // through to the refresh below.
    for (let i = 0; i < 3 && bootstrapSession !== null; i++) {
      if (bootstrapSession.token === this.currentToken()) break;
      bootstrapSession = await this.fetchSessionBootstrap();
    }
    if (bootstrapSession !== null && bootstrapSession.token === this.currentToken()) {
      await this.applySessionTransition(bootstrapSession.session, /* broadcast */ true, {
        token: bootstrapSession.token,
        readSeq: bootstrapSession.seq,
      });
    } else {
      await this.refreshResolvedSession();
    }

    // Identity-tag guard. If the hydrated replica belongs to a DIFFERENT
    // user than the one we just resolved — a shared browser / account
    // switch across a page reload — wipe it before the pull below layers
    // the new identity's deltas on top of the old user's rows. The live
    // `observeToken` reset can't catch this: a fresh engine's
    // `lastSeenToken` starts undefined, so its first observation reports
    // no change and it would otherwise adopt the prior user's replica.
    await this.guardReplicaIdentity();

    // Drain hydrated offline writes now that we ARE the leader. The
    // startup hydrate (in the persist block above) ran pre-election,
    // when a push() would have taken the follower branch and broadcast
    // into a not-yet-running orchestrator — a no-op that stranded the
    // writes. We own the network now, so the follower gate in pushInner
    // passes and the batch actually reaches /api/sync/push. Fire-and-
    // forget (op_ids dedupe against the broadcasts) and ahead of pull()
    // so the server has the writes before the cold-load snapshot lands —
    // the snapshot then returns them as canonical instead of leaving the
    // reconcile backstop to recover the optimistic ghosts.
    if (this.mutations.pending().length > 0) {
      void this.push();
    }

    // Pull from server, then connect real-time transport. `pull()` settles the
    // initial-sync signal on completion (leader path), so useQuery's loading
    // drops here on the normal fast path and the start() fallback is cancelled.
    await this.pull();

    // Files queued in an earlier run (or by a tab that closed).
    void this.uploads.process();

    // Save cursor after pull. Fire-and-forget on bootstrap — the
    // enqueueApply path already persists per-batch as pull lands rows,
    // so this final save is belt-and-braces. Awaiting it adds 5-30ms
    // of IDB tail latency to the critical path before transport.start
    // runs; the apply path's idempotent op_id-keyed merge handles the
    // worst case (one re-applied batch on next cold pull if the tab
    // crashes between this line and the saveCursor task completing).
    if (this.persistence && !this.persistDegraded) {
      void this.persistence.saveCursor(this.cursor);
    }

    // Tag the freshly-synced replica with the identity that owns it, so the
    // next cold start can detect an account switch (see guardReplicaIdentity).
    this.persistReplicaIdentity();

    // First-load reconciliation pass — closes the "phantom row" gap when
    // the local IndexedDB has rows the server doesn't (deletes made by
    // another surface while this tab was closed, or events that fell
    // off the in-memory ChangeLog before this tab's cursor caught up).
    //
    // Deliberately NOT fired here anymore. Apps that select-org from
    // a bootstrap effect race against this reconcile pass: the engine
    // resolves /api/auth/me before selectOrg lands, tenant=null, the
    // entity fetch returns 0 rows, every cached row gets tombstoned,
    // and the user sees a "rows render then flash away" gap until
    // selectOrg fires the session-changed envelope and the engine
    // re-pulls. The visibility-change + WS-reconnect reconcile triggers
    // below STILL run, so deletes made while the tab was closed
    // converge on the next focus / reconnect — just not in the narrow
    // window where the session might still be unresolved. Net effect:
    // identical safety, no flash.
    //
    // The session-flip guard in reconcileInner is the second line of
    // defense; this is the first. Belt + braces.

    // Wire the visibility-change reconcile so a tab that returns from
    // the background (laptop wakes, tab unhidden) catches up against
    // server truth without waiting for a WS event. Closes the "Stripe
    // webhook on a sibling Fly machine" / "missed WS event" gap.
    this.attachVisibilityListener();
    this.attachOnlineListener();

    this.transport = createTransport(this.transportKind(), this.transportHost());
    this.transport.start();
  }

  /**
   * Multi-tab election. Brings up the orchestrator and runs the
   * initial election. Sets `isMultiTabLeader` via the orchestrator's
   * hooks (onInitialLeader / onLatePromote / onDemote).
   *
   * On platforms without BroadcastChannel (Node, jsdom, very old
   * Safari) the orchestrator declares self leader and returns
   * immediately.
   */
  private async initMultiTab(): Promise<void> {
    this.orchestrator = new MultiTabOrchestrator(
      {
        enabled: this.config.multiTab !== false,
        appName: this.config.appName,
      },
      this.subscriptions,
      this.multiTabHooks(),
    );
    await this.orchestrator.init();
  }

  /** Hooks the orchestrator calls back into for inbound multi-tab
   *  events that need engine state. Cases that only touch
   *  subscriptions are dispatched directly by the orchestrator. */
  private multiTabHooks() {
    return {
      onInitialLeader: () => {
        this.isMultiTabLeader = true;
        this.leaderTerm += 1;
        this.takeOwnReconcileRequests();
        this.armSyncRequestTimers(SyncEngine.SYNC_ANSWER_TIMEOUT_MS);
        this.takeOwnSyncRequests();
      },
      onLatePromote: () => {
        this.isMultiTabLeader = true;
        this.leaderTerm += 1;
        this.takeOwnReconcileRequests();
        // The `syncNow()` calls run after the stored queue is read: a write
        // the previous leader stored is in the queue they report on. This
        // tab runs them, so they get the answer time from now.
        this.armSyncRequestTimers(SyncEngine.SYNC_ANSWER_TIMEOUT_MS);
        void this.onMultiTabPromoted().then(() => this.takeOwnSyncRequests());
      },
      onDemote: () => {
        this.isMultiTabLeader = false;
        this.onMultiTabDemoted();
      },
      onAppliedReceived: (
        changes: ChangeEvent[],
        targetCursor: SyncCursor | undefined,
        logEpoch?: string | null,
      ) => {
        // Route through `enqueueApply` so `logEpoch`, rows, and `cursor` commit
        // atomically in queue order on the follower (never adopting a new epoch
        // before its rows and cursor have applied). `fromBroadcast: true`
        // suppresses re-broadcast in case a promotion lands mid-apply.
        if (changes.length > 0 || targetCursor || logEpoch !== undefined) {
          const isZeroSnapshot =
            this.cursor.last_seq === 0 &&
            changes.length > 0 &&
            changes.every((c) => c.seq === 0);
          void this.enqueueApply(changes, targetCursor, {
            fromBroadcast: true,
            logEpoch,
            isSnapshot: isZeroSnapshot,
          });
        }
      },
      onReconciledReceived: (
        entity: string,
        upserts: Row[],
        removalIds: string[],
        tombstoneSeq: number,
      ) => {
        void this.enqueueReconcile(entity, upserts, removalIds, tombstoneSeq, {
          fromBroadcast: true,
        });
      },
      onReconciledFullReceived: (full: ReconciledFull) => {
        if (this.isMultiTabLeader) return;
        // This tab may lack rows the leader already has, so it compares
        // the fetched rows with its own replica.
        const touched = new Set(full.touched);
        void this.enqueueReconcilePlan(
          full.entity,
          full.tombstoneSeq,
          () => this.planEntityReconcile(full.entity, full.rows, full.truncated, touched),
          { fromBroadcast: true },
        );
        this.completeReconcileRequests(full.entity, full.requests, full.truncated);
      },
      onReconcileFailedReceived: (entity: string, requests: string[]) => {
        // The leader's fetch failed in a way a retry would repeat.
        if (this.isMultiTabLeader) return;
        this.completeReconcileRequests(entity, requests, true);
      },
      onResetReceived: (wipeMutations: boolean) => {
        this.followerResetPendingSync = true;
        // The leader wiped the stored queue itself.
        void this.resetReplicaInner({ wipeMutations, fromLeader: true });
      },
      onSyncedReceived: () => {
        if (this.isMultiTabLeader) return;
        // Capture `replicaEpoch` when `synced` arrives: if a newer `reset`
        // lands while `applyQueue` is draining, the newer reset owns recovery
        // and its own `synced` will complete it.
        const epochAtSync = this.replicaEpoch;
        void this.applyQueue.then(() => {
          if (this.replicaEpoch !== epochAtSync) return;
          if (this.followerResetPendingSync) {
            this.followerResetPendingSync = false;
            this.recoveryGeneration += 1;
          }
          this.markSynced();
        });
      },
      onSyncRequested: (request: string) => {
        if (!this.isMultiTabLeader) return;
        this.broadcastToTabs({ type: "sync-accepted", request });
        // Answer only while this tab is still the leader of the same term:
        // a tab that lost the lead during the pull may not have sent its
        // rows. The requester sends the request to the new leader.
        const term = this.leaderTerm;
        void this.syncNow().then((ok) => {
          if (this.isMultiTabLeader && this.leaderTerm === term) {
            this.broadcastToTabs({ type: "sync-answer", request, ok });
          }
        });
      },
      onSyncAccepted: (request: string) => {
        const waiting = this.syncRequests.get(request);
        if (!waiting) return;
        this.armSyncRequestTimer(request, SyncEngine.SYNC_ANSWER_TIMEOUT_MS);
      },
      onSyncAnswered: (request: string, ok: boolean) => {
        const waiting = this.syncRequests.get(request);
        if (!waiting) return;
        this.dropSyncRequest(request);
        // The leader sent the rows of its pull before the answer. Resolve
        // once they are applied here.
        void this.chainApply(async () => {}).then(() => waiting.resolve(ok));
      },
      onReplaySyncRequests: () => {
        // Follower path: the previous leader closed before it answered
        // these.
        if (this.isMultiTabLeader) return;
        this.forwardSyncRequests();
      },
      onSyncStatusRequested: () => {
        if (!this.isMultiTabLeader) return;
        if (this._synced) this.broadcastToTabs({ type: "synced" });
        // A tab that opens after startup drops its own /api/auth/me
        // answer and waits for the leader's session, so send it. After a
        // sign-in or sign-out the cached session belongs to the previous
        // token; then fetch the session for the current token, which
        // broadcasts it when it resolves. A failed fetch is tried again on
        // the next request from a tab.
        if (this.session.hasObserved() && this.sessionToken === this.currentToken()) {
          this.broadcastToTabs({
            type: "session",
            resolved: this.resolvedSession(),
            epoch: this.tenantEpoch,
          });
        } else {
          this.refreshSessionIfStale().catch(() => {});
        }
      },
      onSessionReceived: (resolved: ResolvedSession, epoch?: number) => {
        // Funnel through the shared session chain so concurrent triggers
        // (broadcast + local notifySessionChanged) commit in arrival
        // order. Without that the older tenant could win and pin the
        // engine to a stale session.
        void this.applySessionTransition(resolved, /* broadcast */ false, { fromTab: true, epoch });
      },
      onMutationsForwarded: (ops: PendingMutation[], epochs?: Record<string, number>) => {
        const settled = this.answerSettledForwards(ops);
        ops = ops.filter((op) => !settled.has(op.id));
        // A write the follower made under an earlier tenant number was
        // dropped with that tenant's writes: it is never sent.
        const stale = ops.filter((op) => {
          const epoch = epochs?.[op.id];
          return epoch !== undefined && epoch < this.tenantEpoch && !this.mutations.get(op.id);
        });
        if (stale.length > 0) {
          const staleIds = new Set(stale.map((op) => op.id));
          ops = ops.filter((op) => !staleIds.has(op.id));
          this.broadcastToTabs({
            type: "mutations-failed",
            ops: stale.map((op) => ({
              opId: op.id,
              error: "discarded: the tenant changed",
              code: "DISCARDED",
            })),
          });
        }
        // A follower made these before it knew who is signed in. The tabs
        // share the token, so when this tab's session was read with the
        // current token, the writes belong to its user. Otherwise they wait
        // for the session refresh, which stamps them (`stampPendingOwner`).
        const known =
          this.session.hasObserved() &&
          !this.identityPending &&
          this.sessionToken === this.currentToken()
            ? { owner: this.session.resolved().userId }
            : null;
        const owners: [string, string | null][] = [];
        for (const op of ops) {
          const adopted = op.ownerPending === true && known !== null ? known : null;
          if (adopted) owners.push([op.id, adopted.owner]);
          // Track that this op originated on a follower tab so the leader
          // delegates `onConflict` firing to the originating tab instead of
          // firing `onConflict` on both tabs (which would double-retry).
          this.forwardedOpIds.add(op.id);
          if (!this.mutations.get(op.id)) {
            const epoch = epochs?.[op.id];
            this.writeEpochs.set(
              op.id,
              epoch === undefined || epoch > this.tenantEpoch ? this.tenantEpoch : epoch,
            );
          }
          // The follower's `prevRow` goes to its `onConflict`.
          this.mutations.add(
            op.change,
            op.prevRow,
            adopted ? adopted.owner : op.owner,
            adopted ? false : op.ownerPending,
            op.createdAt,
            op.autoBaseSeq,
            op.queuedAt,
          );
        }
        // The tab that made them takes the owner before it gets their result.
        this.sendForwardedOwners(owners);
        this.claimUploadsOf(owners.map(([id]) => id));
        // The token changed since the session was read: owned writes wait
        // for a refresh that says whose it is, as in `pushable`.
        if (
          known === null &&
          this.session.hasObserved() &&
          !this.identityPending &&
          ops.some((op) => op.ownerPending === true)
        ) {
          this.identityPending = true;
          this.refreshSessionIfStale().catch(() => {});
        }
        const opIds = ops.map((op) => op.id);
        // The tab that made these writes confirms them once they are
        // saved. A tab that lost the stored queue meanwhile confirms
        // them when it claims the queue back (`takeQueueStorage`).
        void this.whenStored(opIds).then((stored) => {
          if (stored && this.queueWriter) this.broadcastToTabs({ type: "mutations-stored", opIds });
        });
        void this.pushNew(opIds);
      },
      onMutationsStored: (opIds: string[]) => {
        this.mutations.confirmSaved(opIds);
      },
      onMutationsOwned: (owners: [string, string | null][]) => {
        if (this.isMultiTabLeader) return;
        this.mutations.adoptOwners(owners);
      },
      onSessionCheckRequested: () => {
        void this.refreshResolvedSession();
      },
      onMutationsAcked: (opIds: string[], seqs: Record<string, number> = {}) => {
        this.mutations.markAppliedMany(opIds);
        this.ackWrites(opIds, seqs);
        this.mutations.clear();
      },
      onMutationsQueued: (opIds: string[]) => {
        // The leader's push failed transiently; the writes stay queued
        // and the leader retries them. Release this tab's callers.
        for (const id of opIds) this.mutations.settleQueued(id);
      },
      onUploadsChanged: () => {
        void this.uploads.reload().then(() => {
          if (this.isMultiTabLeader) return this.uploads.process();
        });
      },
      onMutationsRemoved: (opIds: string[]) => {
        // Another tab retried (under a new op id) or dismissed these
        // failed writes. Drop this tab's copy so neither tab shows or
        // resends the old one.
        for (const id of opIds) {
          if (this.mutations.get(id)?.status === "failed") this.mutations.remove(id);
        }
      },
      onMutationsFailed: (
        ops: {
          opId: string;
          error: string;
          code?: string;
          serverSeq?: number;
          serverRow?: Row | null;
          resyncRequired?: boolean;
        }[],
      ) => {
        // The leader pushed this follower's forwarded mutation and the
        // server rejected it. failPushedMutation stops showing the write
        // in this tab (applying serverRow on CONFLICT), then marks it
        // failed.
        for (const op of ops) {
          const m = this.mutations.get(op.opId);
          const meta =
            op.serverSeq !== undefined ||
            op.serverRow !== undefined ||
            op.resyncRequired !== undefined
              ? {
                  serverSeq: op.serverSeq,
                  serverRow: op.serverRow,
                  resyncRequired: op.resyncRequired,
                }
              : undefined;
          if (op.code === "DISCARDED") {
            // Another user is signed in: drop it.
            if (m) this.store.dropWrite(m.change.entity, m.change.row_id, m.id);
            this.mutations.discard(op.opId);
          } else if (m) {
            this.failPushedMutation(m, op.error, op.code, meta);
          } else {
            this.mutations.markFailed(op.opId, op.error, op.code, meta);
          }
        }
      },
      onBinaryReceived: (bytes: Uint8Array) => {
        for (const h of this.binaryHandlers) {
          try {
            h(bytes);
          } catch (err) {
            console.warn("[sync] binary handler threw:", err);
          }
        }
      },
      onPeerLeft: (tabId: string) => {
        // Orchestrator already scrubbed CRDT / reactive sub state for
        // the departed tab. Engine cleans up room forwarder sets —
        // a follower that crashed without sending `room-sub-unregister`
        // would otherwise keep the leader's hold (and therefore the WS
        // sub) alive for a room nobody actually wants.
        if (!this.isMultiTabLeader) return;
        for (const [room, set] of [...this.roomForwarders]) {
          if (!set.delete(tabId)) continue;
          if (set.size === 0) {
            this.roomForwarders.delete(room);
            const release = this.leaderForwarderHolds.get(room);
            if (release) {
              this.leaderForwarderHolds.delete(room);
              release();
            }
          }
        }
      },
      onRoomSubRegister: (roomId: string, fromTabId: string) => {
        let set = this.roomForwarders.get(roomId);
        if (!set) {
          set = new Set();
          this.roomForwarders.set(roomId, set);
        }
        const wasFirst = set.size === 0;
        set.add(fromTabId);
        // First forwarder for this room: acquire a leader-internal
        // hold on the registry so the WS sub stays alive as long as
        // any tab (leader or follower) still cares. The hold is a
        // refcount increment with a noop callback — it doesn't fire
        // on snapshots / updates (the leader's own subscribers, if
        // any, get the pulse; the forwarded tab gets the snapshot via
        // the `room-fanout-*` channel). Without this hold, a leader
        // with no local subscribers would never enter the registry
        // and inbound `room-snapshot` for forwarded rooms would drop
        // on the floor.
        if (wasFirst) {
          const noop: RoomSubscriber = () => {};
          const release = this.rooms.register(roomId, noop);
          this.leaderForwarderHolds.set(roomId, release);
        }
      },
      onRoomSubUnregister: (roomId: string, fromTabId: string) => {
        const set = this.roomForwarders.get(roomId);
        if (!set) return;
        set.delete(fromTabId);
        if (set.size > 0) return;
        this.roomForwarders.delete(roomId);
        // Release the leader-internal hold IF no local subscriber on
        // this tab cares either. The registry's refcount will then
        // drop to zero and `room-unsubscribe` ships.
        const release = this.leaderForwarderHolds.get(roomId);
        if (release) {
          this.leaderForwarderHolds.delete(roomId);
          release();
        }
      },
      onRoomSubResubscribe: (roomId: string) => {
        if (!this.isMultiTabLeader) return;
        this.rooms.resubscribe(roomId);
      },
      onRoomFanoutSnapshot: (roomId: string, members: unknown) => {
        if (Array.isArray(members)) {
          this.rooms.applySnapshot(roomId, members as RoomMember[]);
        }
      },
      onRoomFanoutUpdate: (
        roomId: string,
        action: "join" | "leave" | "presence" | "broadcast",
        member: unknown,
        data: unknown,
      ) => {
        this.rooms.applyUpdate(
          roomId,
          action,
          (member ?? undefined) as RoomMember | undefined,
          data,
        );
      },
      onRoomFanoutError: (roomId: string, error: unknown) => {
        const err = (error ?? { code: "UNKNOWN" }) as RoomError;
        this.rooms.applyError(roomId, err);
      },
      onReplayRoomSubs: () => {
        // Follower path: re-broadcast `room-sub-register` for every
        // room we still care about. New leader rebuilds its forwarder
        // set and resends `room-subscribe` on its WS.
        if (this.isMultiTabLeader) return;
        for (const roomId of this.rooms.roomIds()) {
          this.broadcastToTabs({
            type: "room-sub-register",
            room: roomId,
          });
        }
      },
      onEntityObserve: (entity: string) => {
        // Leader path: a follower's useQuery observed this entity. Add
        // it to our reconcile sweep and fetch it now if we have no local
        // rows — the resulting `reconciled` batch is broadcast to every
        // tab, so the follower's view populates. Same shape as the
        // leader half of observeEntity; the `has` guard dedupes against
        // our own interest.
        if (!this.isMultiTabLeader) return;
        if (this.observedEntities.has(entity)) return;
        this.observedEntities.add(entity);
        if (this.isHydrated() && this.store.list(entity).length === 0 && this.emptyMayBeStale()) {
          void this.reconcile([entity]);
        }
      },
      onReconcileRequest: (entities: string[], _fromTabId: string, request?: string) => {
        // Leader path: a follower called `reconcile(entities)`. Pending
        // reconciles retry a failed fetch until it lands.
        if (!this.isMultiTabLeader) return;
        if (request === undefined) {
          this.queuePendingReconcile(entities);
          return;
        }
        // A tab sends its open requests again after an election. One this
        // tab is fetching, or has answered, is not fetched again.
        for (const entity of entities) {
          const key = reconcileRequestKey(entity, request);
          if (this.reconcileRequestsInFlight.has(key) || this.answeredReconcileRequests.has(key)) continue;
          this.queuePendingReconcile([entity], request);
        }
      },
      onReplayReconcileRequests: () => {
        // Follower path: the previous leader closed before it answered
        // these.
        if (this.isMultiTabLeader) return;
        this.forwardReconcileRequests();
      },
      onReplayObservedEntities: () => {
        // Follower path: re-declare every observed entity to the new
        // leader so its reconcile sweep covers them after a leader flip.
        if (this.isMultiTabLeader) return;
        for (const entity of this.observedEntities) {
          this.broadcastToTabs({ type: "entity-observe", entity });
        }
      },
      onReplayForwardedMutations: () => {
        // Follower path: re-forward our pending batch to the new leader.
        // If we'd forwarded an op to the previous (now-dead) leader, it
        // died before acking, so the op is still pending here as an
        // optimistic ghost with nothing pushing it. The new leader only
        // drains its OWN queue on promotion, so without this re-forward the
        // op is silently lost until our next local write. The leader's
        // `onMutationsForwarded` re-adds by op_id (idempotent) and pushes.
        if (this.isMultiTabLeader) return;
        const pending = this.mutations.forwardable();
        if (pending.length > 0) {
          this.forwardWrites(pending);
        }
      },
    };
  }

  /** Leader-side hold tokens for room subs forwarded by followers. The
   *  leader subscribes via its own registry with a no-op callback so
   *  the registry's first-add gate ships `room-subscribe` exactly
   *  once; the release tokens here let us undo that hold when the
   *  last follower stops caring. */
  private leaderForwarderHolds: Map<string, () => void> = new Map();

  /** Seed serverSubs with every subscription this tab currently wants.
   *  Called from both the initial-leader path (subscribes that
   *  happened before start() took the follower branch and broadcast
   *  to a not-yet-running broker, so the registers were lost) and the
   *  late-promotion path (the previous leader owned the subs and we
   *  need to claim them). */
  private seedServerSubsFromLocalInterest(): void {
    this.subscriptions.seedFromLocalInterest();
  }

  /**
   * A follower forwards its pending writes again after a leader change.
   * For writes this tab already has an outcome for (the earlier leader
   * saved it, then closed before it told the follower), send the outcome
   * instead of queueing the write. Returns their ids.
   */
  private answerSettledForwards(ops: PendingMutation[]): Set<string> {
    const settled = new Set<string>();
    const acked: string[] = [];
    const failed: WriteFailure[] = [];
    for (const op of ops) {
      const m = this.mutations.get(op.id);
      if (m?.status === "applied") {
        acked.push(m.id);
      } else if (m?.status === "failed") {
        failed.push({
          opId: m.id,
          error: m.error ?? "The server rejected the write.",
          code: m.errorCode,
          serverSeq: m.serverSeq,
          serverRow: m.serverRow,
          resyncRequired: m.resyncRequired,
        });
      } else {
        continue;
      }
      settled.add(op.id);
    }
    if (acked.length > 0) this.broadcastToTabs({ type: "mutations-acked", opIds: acked });
    if (failed.length > 0) this.broadcastToTabs({ type: "mutations-failed", ops: failed });
    return settled;
  }

  /** The queue backend, when the replica has one. Only the leader reads
   *  and writes it (see `takeQueueStorage`). */
  private queueStorage: MutationQueuePersistence | null = null;
  /** This tab writes the stored queue. A follower's writes are saved by
   *  the leader. */
  private queueWriter = false;
  /** Reads of the stored queue started; tells a superseded read apart. */
  private queueReads = 0;

  /**
   * This tab writes the stored queue now (it leads, or runs alone): claim
   * it, read it, and show its pending writes. Once the queue is saved,
   * every write in it is confirmed, here and in the tabs that made them.
   */
  /** `replicaLoaded`: the replica was just loaded from storage (startup),
   *  so this tab's own queued writes are not on screen yet. */
  private async takeQueueStorage(opts: { replicaLoaded?: boolean } = {}): Promise<void> {
    this.queueWriter = true;
    const storage = this.queueStorage;
    if (storage) {
      this.mutations.attachPersistence(storage);
      await this.readStoredQueue(opts.replicaLoaded === true);
    } else {
      this.mutations.releaseSaves();
    }
    const opIds = this.mutations.pending().map((m) => m.id);
    void this.whenStored(opIds).then((stored) => {
      if (!stored || !this.queueWriter) return;
      this.mutations.confirmSaved(opIds);
      if (opIds.length > 0) this.broadcastToTabs({ type: "mutations-stored", opIds });
    });
  }

  /**
   * Read the stored queue and settle and show what it holds. When the read
   * fails, this run keeps the queue in memory only, as with an adapter
   * that stores no queue: the stored entries stay as they are for the
   * next run, and nothing read later can reorder the writes sent since.
   * A wipe still clears the stored queue (it claims the queue itself), and
   * the queue is saved from then on. The copies this tab showed as a
   * follower stay shown and queued, and are not sent (see `pushable`):
   * the next run sends them from the stored queue.
   */
  private async readStoredQueue(replicaLoaded: boolean): Promise<void> {
    const read = ++this.queueReads;
    const settled = await this.mutations.hydrate();
    // A later claim reads the queue itself; a demotion hands it over.
    if (read !== this.queueReads || !this.queueWriter) return;
    this.settleStoredOutcomes(settled);
    if (this.mutations.storageRead()) {
      this.releaseDroppedCopies(this.mutations.takeDroppedCopies());
      // Writes forwarded or made during the read are not stored ones.
      this.reapplyPendingWrites(this.mutations.pending());
    } else if (replicaLoaded) {
      // A failed read added nothing. This tab's own writes go back over
      // the rows just loaded from the replica; the held copies are not
      // applied again over server changes that arrived since they were
      // shown. On a promotion the rows on screen already hold them.
      this.reapplyPendingWrites(this.mutations.forwardable());
    }
  }

  /** Copies of stored writes that another tab sent or wiped while this
   *  tab showed them. They stop being shown, and a reconcile brings the
   *  server's rows for their entities. */
  private releaseDroppedCopies(dropped: PendingMutation[]): void {
    if (dropped.length === 0) return;
    const entities = new Set<string>();
    for (const m of dropped) {
      entities.add(m.change.entity);
      this.store.dropWrite(m.change.entity, m.change.row_id, m.id);
    }
    void this.reconcile([...entities]);
  }

  /** Resolves `true` once the stored queue holds these writes, `false`
   *  if this tab stops writing it first. Without a backend there is
   *  nothing to wait for. */
  private whenStored(opIds: string[]): Promise<boolean> {
    if (!this.queueStorage) return Promise.resolve(true);
    // After a failed read the queue is kept in memory: nothing more to wait for.
    return this.mutations
      .storedAll(opIds)
      .then((stored) => stored || (this.queueWriter && this.mutations.storageUnreadable()));
  }

  /**
   * Writes pending here that the stored queue records as applied or
   * rejected: the earlier leader got the server's answer and closed before
   * this tab heard it. Rejected ones are rolled back newest first, so each
   * restores the row as it was before that write.
   */
  private settleStoredOutcomes(stored: PendingMutation[]): void {
    const acked: string[] = [];
    const failed: WriteFailure[] = [];
    for (const s of [...stored].reverse()) {
      const m = this.mutations.get(s.id);
      if (m?.status !== "pending") continue;
      if (s.status === "applied") {
        acked.push(s.id);
        continue;
      }
      const error = s.error ?? "The server rejected the write.";
      const meta = { serverSeq: s.serverSeq, serverRow: s.serverRow, resyncRequired: s.resyncRequired };
      this.failPushedMutation(m, error, s.errorCode, meta);
      failed.push({ opId: s.id, error, code: s.errorCode, ...meta });
    }
    if (acked.length > 0) {
      this.mutations.markAppliedMany(acked);
      this.ackWrites(acked, {});
      this.mutations.clear();
      this.broadcastToTabs({ type: "mutations-acked", opIds: acked });
    }
    if (failed.length > 0) this.broadcastToTabs({ type: "mutations-failed", ops: failed });
  }

  /** Another tab claimed the stored queue (two tabs led for a moment). A
   *  leader claims it back after a second, by when the election has
   *  settled; a follower sends its pending writes to the leader. */
  private onQueueStorageLost(): void {
    this.queueWriter = false;
    if (!this.isMultiTabLeader) {
      const pending = this.mutations.forwardable();
      if (pending.length > 0) this.forwardWrites(pending);
      return;
    }
    this.later(QUEUE_RECLAIM_MS, () => {
      if (this.isMultiTabLeader && !this.queueWriter) void this.takeQueueStorage();
    });
  }

  /** Resolves once the stored queue holds a write: this tab's save when
   *  it writes the queue, otherwise `confirmed`, the leader's report. */
  private async writeSaved(confirmed: Promise<void>): Promise<void> {
    if (this.queueWriter) {
      await this.mutations.saved();
      if (this.queueWriter) return;
    }
    await confirmed;
  }

  /** Late promotion: the previous leader dropped while we were
   *  running as a follower. Take over network ops now AND drain any
   *  pending mutations through push() — a mutation we'd forwarded to
   *  the previous leader may have died with it before the server
   *  acked, and we need to ship it ourselves. op_id makes the
   *  server-side retry idempotent: a previously-applied op returns
   *  `replayed` and we just mark it applied locally. */
  private async onMultiTabPromoted(): Promise<void> {
    if (!this.running) return;
    try {
      // The stored queue is this tab's to write now. Read it before the
      // push below, which sends what it holds.
      await this.takeQueueStorage();
      // Re-register every locally-wanted server subscription with our
      // own serverSubs. Previous leader had these; now we own the WS,
      // so we need to send the subscribe frames on the next connect.
      this.seedServerSubsFromLocalInterest();
      // Ask the rest of the tabs to re-forward their subs so we can
      // serve them from our new WS. They'll respond via `sub-register`.
      this.broadcastToTabs({ type: "request-sub-replay" });

      await this.refreshResolvedSession();
      await this.pull();
      // Drain the queue — replay every pending op that was either
      // forwarded to a now-dead leader or queued locally while we
      // were a follower. The server's op_id dedupe absorbs duplicates.
      if (this.mutations.pending().length > 0) {
        void this.push();
      }
      this.attachVisibilityListener();
      // Late promotion: build a transport (if one doesn't exist yet — a
      // tab might have spent its whole life as follower with no
      // transport at all) and start it.
      if (!this.transport) {
        this.transport = createTransport(this.transportKind(), this.transportHost());
      }
      this.transport.start();
    } catch {
      /* best-effort — next reconnect cycle catches up */
    }
  }

  /** Demotion: another tab took over as leader. Tear down our
   *  transport (WS socket, ping timer, reconnect timer, poll timer —
   *  whichever applies) and stop driving network ops; the new leader
   *  will broadcast applied changes that our followers-mirror path
   *  picks up. */
  private onMultiTabDemoted(): void {
    if (this.transport) {
      this.transport.stop();
      this.transport = null;
    }
    // The new leader writes the stored queue. This tab's pending writes
    // go to it below.
    this.queueWriter = false;
    void this.mutations.detachPersistence();
    // Re-forward everything this tab wanted while it still believed it
    // was the leader. Before the election settles every tab defaults to
    // leader, so components that mounted in that window registered
    // their subscriptions against OUR transport — which we just
    // stopped. Without the re-forward the real leader never learns
    // about them: a second tab opening a CRDT doc the leader already
    // holds rendered EMPTY forever (no crdt-subscribe reached the
    // leader, so neither the server catch-up nor the leader's cached-
    // snapshot replay ever fired). Same stranding applied to rooms
    // (presence), observed entities, and pending mutations — mirror
    // the request-sub-replay bundle.
    this.subscriptions.replayForwardedSubs();
    for (const roomId of this.rooms.roomIds()) {
      this.broadcastToTabs({ type: "room-sub-register", room: roomId });
    }
    for (const entity of this.observedEntities) {
      this.broadcastToTabs({ type: "entity-observe", entity });
    }
    // Requests this tab took over as leader and had not answered yet.
    this.forwardReconcileRequests();
    const pending = this.mutations.forwardable();
    if (pending.length > 0) {
      this.forwardWrites(pending);
    }
  }

  /** Close and reopen the live transport so the next connect binds the
   *  current token. Leader-only (followers hold no transport). */
  private cycleTransport(): void {
    if (!this.transport || !this.isMultiTabLeader || !this.running) return;
    this.transport.stop();
    this.transport.start();
  }

  /** Broadcast a payload to other tabs in this origin. Delegates to
   *  the orchestrator; no-op when the orchestrator isn't running
   *  (SSR-only consumers that never reach `start()`). */
  private broadcastToTabs(payload: unknown): void {
    this.orchestrator?.broadcastRaw(payload);
  }

  private visibilityHandler: (() => void) | null = null;
  private attachVisibilityListener(): void {
    if (
      typeof document === "undefined" ||
      typeof document.addEventListener !== "function"
    ) {
      return;
    }
    if (this.visibilityHandler) return;
    this.visibilityHandler = () => {
      // A hidden page can be closed or frozen with no further event: store
      // the write queue now, without waiting for a save retry.
      if (document.visibilityState === "hidden") {
        this.mutations.saveNow();
        return;
      }
      if (document.visibilityState !== "visible") return;
      if (!this.running) return;
      // Actively probe the WebSocket on foreground so a half-open
      // mobile/proxy socket is torn down within pongTimeoutMs instead
      // of sitting silent until the next 25s ping tick.
      this.transport?.probe?.();
      if (this.config.reconcileOnVisibility === false) return;
      // Reconcile fires only on tab-becomes-visible; the debounce in
      // reconcile() collapses bursts from rapid background/foreground
      // flips. Pull is enqueued FIRST so the opQueue runs it before
      // reconcile — that way reconcile sees the fresh cursor and
      // doesn't duplicate the cursor-catch-up work pull is already
      // doing. They're serial via the queue, not concurrent.
      void this.pull();
      if (this.autoReconcileDue()) void this.reconcile();
    };
    document.addEventListener("visibilitychange", this.visibilityHandler);
    if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
      this.pageHideHandler = () => this.mutations.saveNow();
      window.addEventListener("pagehide", this.pageHideHandler);
    }
  }

  private pageHideHandler: (() => void) | null = null;

  private onlineHandler: (() => void) | null = null;
  private attachOnlineListener(): void {
    if (
      typeof window === "undefined" ||
      typeof window.addEventListener !== "function"
    ) {
      return;
    }
    if (this.onlineHandler) return;
    this.onlineHandler = () => this.networkBecameAvailable();
    window.addEventListener("online", this.onlineHandler);
  }

  /**
   * Serialize a batch of change applies behind any in-flight applies, and
   * advance the cursor monotonically when the batch lands. Both the WS
   * onmessage path and pull() funnel through here so seq 3's persistence
   * can't race ahead of seq 2's. The returned promise resolves after
   * THIS batch is applied (not after later batches), so a caller awaiting
   * pull() still completes deterministically.
   *
   * Per-event monotonic filter: re-applies of an already-seen seq are
   * skipped before touching the store. Without that, a retransmit
   * (WS + pull window overlap) would have us run applyChange twice
   * against the local store.
   */
  private enqueueApply(
    changes: ChangeEvent[],
    targetCursor?: SyncCursor,
    opts: {
      fromBroadcast?: boolean;
      isPull?: boolean;
      logEpoch?: string | null;
      isSnapshot?: boolean;
    } = {},
  ): Promise<void> {
    // Pull fence: while any pull is in flight, hold live WS frames + tab
    // broadcasts so they can't advance the cursor past rows the pull hasn't
    // delivered yet and get them filtered out (see `pullHold`). The pull's
    // own applies (`isPull`) are exempt — they ARE the pull. Held events are
    // replayed in arrival (≈seq) order once the pull lands. Synchronous +
    // before the queue chain so held events never interleave into the
    // applyQueue.
    // Connection fence (see `connectionHold`). A follower's broadcasts
    // come from the leader, which applied them behind its own fences.
    const hold = this.connectionHold;
    if (hold !== null && !opts.isPull && !opts.fromBroadcast) {
      if (!hold.overflowed) {
        for (const change of changes) {
          hold.events.push(change);
          hold.bytes += approximateBytes(change);
        }
        if (
          hold.events.length > SyncEngine.CONNECTION_HOLD_MAX_EVENTS ||
          hold.bytes > SyncEngine.CONNECTION_HOLD_MAX_BYTES
        ) {
          hold.overflowed = true;
          hold.events = [];
          hold.bytes = 0;
        }
      }
      return Promise.resolve();
    }
    if (this.pullHold !== null && !opts.isPull) {
      this.pullHold.push(...changes);
      return Promise.resolve();
    }
    // Catch-up fence (see `catchUpRequired`). A leader's broadcast already
    // passed the leader's own fences.
    if (this.catchUpRequired && !opts.isPull && !opts.fromBroadcast) {
      return Promise.resolve();
    }
    // Reset fence (see `resetDepth`): live frames from the socket being
    // replaced. The leader's broadcasts to a follower are NOT fenced:
    // after its `reset` they already describe the new replica.
    if (this.resetDepth > 0 && !opts.isPull && !opts.fromBroadcast) {
      return Promise.resolve();
    }
    const epoch = this.replicaEpoch;
    // Group commit for live frames (WS events, tab broadcasts without a
    // pull cursor or logEpoch). While an earlier batch is still applying and writing
    // to IndexedDB, frames that arrive join the next queued batch instead
    // of queueing one apply + two IDB transactions each. The first frame
    // after an idle period starts its batch at once, so batching adds no
    // latency; under load each batch is one store notify and one IDB
    // transaction (rows + cursor).
    if (
      !opts.isPull &&
      !opts.isSnapshot &&
      targetCursor === undefined &&
      opts.logEpoch === undefined
    ) {
      const fromBroadcast = opts.fromBroadcast === true;
      const open = this.liveBatch;
      if (open && open.fromBroadcast === fromBroadcast && open.epoch === epoch) {
        open.changes.push(...changes);
        return open.promise;
      }
      const batch: LiveBatch = {
        changes: [...changes],
        fromBroadcast,
        epoch,
        promise: Promise.resolve(),
      };
      batch.promise = this.chainApply(() => {
        // Close the batch when it starts: frames from here on go into
        // the next one, so each frame is applied exactly once, in order.
        if (this.liveBatch === batch) this.liveBatch = null;
        return this.applyBatch(batch.changes, undefined, { fromBroadcast }, epoch);
      });
      this.liveBatch = batch;
      return batch.promise;
    }
    return this.chainApply(() => this.applyBatch(changes, targetCursor, opts, epoch));
  }

  /** Live frames waiting for their apply to start. See `enqueueApply`. */
  private liveBatch: LiveBatch | null = null;

  /** Bumped by every replica reset. An apply step records the epoch it
   *  was queued in and drops its work when a reset happened since: its
   *  changes belong to the replica that was wiped. */
  private replicaEpoch = 0;
  /** > 0 while `resetReplicaInner` runs. Live frames that arrive then
   *  come from the socket of the replica being wiped; the pull that
   *  follows every reset delivers anything current. */
  private resetDepth = 0;

  /**
   * True from a token change until a session refresh says who the new
   * token belongs to. While true, owned writes are not pushed (the
   * owner can't be checked) and a push retries the refresh with backoff.
   */
  private identityPending = false;
  /** Numbers the tenant the app was shown when a write was made. A tenant
   *  change that drops the queued writes starts a new number when it
   *  commits the new session, and drops the writes of earlier numbers.
   *  A follower takes the number from the leader's `session` message. */
  private tenantEpoch = 0;
  /** A follower has heard the leader's number (`tenantEpoch`). Until
   *  then its forwarded writes carry none, and the leader counts them as
   *  made for its current tenant. */
  private tenantEpochKnown = false;
  /** The `tenantEpoch` each queued write was made under, by op id. A
   *  write with no number (read from storage) counts as made for the
   *  current tenant when pushed, and as made for the previous tenant
   *  when a tenant change drops writes. */
  private writeEpochs = new Map<string, number>();
  /** True from the moment a session answer decides that the tenant
   *  changed and the queued writes must be dropped, until they are. No
   *  write is sent meanwhile (see `pushable`). */
  private tenantResetHold = false;
  /** Bearer token the committed session was fetched with (leader). A
   *  push whose current token differs holds owned writes: the token may
   *  belong to someone else. `undefined` until a session is committed. */
  private sessionToken: string | null | undefined = undefined;
  /** The `/api/auth/me` request in flight, and the token it was sent with.
   *  `refreshSessionIfStale` joins it instead of sending another. */
  private sessionFetch: {
    token: string | null;
    seq: number;
    promise: Promise<SessionRead | null>;
  } | null = null;
  private identityRetryTimer: ReturnType<typeof setTimeout> | null = null;
  /** Delayed push / pull retries scheduled through `later()`. `stop()`
   *  clears them, so a stopped engine makes no further requests. */
  private retryTimers = new Set<ReturnType<typeof setTimeout>>();
  private identityRetryAttempts = 0;

  /** Chain one apply step behind every queued one. Anything chained
   *  here closes the open live batch first, so later live frames can
   *  never be applied ahead of it. Errors stay scoped to the step. */
  private chainApply(step: () => Promise<void>): Promise<void> {
    if (this.liveBatch) this.liveBatch = null;
    const next = this.applyQueue.then(step);
    this.applyQueue = next.catch(() => {});
    return next;
  }

  /** Apply one batch: seq-filter, apply to memory, persist rows and the
   *  advanced cursor, and fan out to follower tabs. Runs on the apply
   *  queue only. */
  private async applyBatch(
    changes: ChangeEvent[],
    targetCursor: SyncCursor | undefined,
    opts: {
      fromBroadcast?: boolean;
      isPull?: boolean;
      logEpoch?: string | null;
      isSnapshot?: boolean;
    },
    epoch: number,
  ): Promise<void> {
    // Queued before a replica reset: these changes belong to the wiped
    // replica (another identity, or a cursor the server rejected).
    if (epoch !== this.replicaEpoch) return;
    // Per-event monotonic filter: re-applies of an already-seen seq
    // are skipped before touching the store. Without that, a
    // retransmit (WS + pull window overlap) would have us run
    // applyChange twice against the local store. A live batch holds
    // frames that used to apply one at a time, so it filters against a
    // running high mark: a frame at or below an earlier frame's seq is
    // dropped exactly as it was when that frame had already advanced the
    // cursor. A pull page keeps every change above the cursor — EXCEPT a
    // from-zero snapshot page (`isSnapshot && cursor.last_seq === 0`), where
    // rows existing in the DB after a fresh/restarted seq-0 change log carry
    // `seq: 0` and MUST be installed into the empty replica.
    const live = targetCursor === undefined && !opts.isPull;
    const acceptZeroSnapshot = opts.isSnapshot === true && this.cursor.last_seq === 0;
    let high = this.cursor.last_seq;
    const filtered: ChangeEvent[] = [];
    // A leader's broadcast already passed this check on the leader.
    const checkGaps = live && !opts.fromBroadcast && !this.connectionOrdered;
    for (const c of changes) {
      if (typeof c.seq !== "number") continue;
      if (checkGaps && c.seq > high + 1) {
        // The changes from here on arrive through the catch-up pull.
        this.onLiveGap();
        break;
      }
      const keep = acceptZeroSnapshot
        ? c.seq >= this.cursor.last_seq
        : live
          ? c.seq > high
          : c.seq > this.cursor.last_seq;
      if (keep) {
        filtered.push(c);
        if (c.seq > high) high = c.seq;
      }
    }
    for (const c of filtered) this.noteReconcileTouched(c.entity, c.row_id);
    // Pick the cursor target. Explicit `targetCursor` (from pull) wins
    // — pull's response carries the server's authoritative current_seq
    // even when no changes landed in this window. Otherwise derive
    // from the last applied seq.
    const candidate =
      targetCursor ??
      (filtered.length > 0
        ? { last_seq: filtered[filtered.length - 1].seq }
        : null);
    const advance =
      candidate && candidate.last_seq > this.cursor.last_seq ? candidate : null;
    let cursorOnDisk = false;
    if (filtered.length > 0) {
      const persistence = this.persistence;
      if (persistence?.saveBatch && this.store._persistFn) {
        // One transaction for the rows and the advanced cursor: they
        // commit or abort together. Once persistence degraded, the
        // cursor stays frozen on disk (see `persistDegraded`).
        const rows = this.store.applyInMemory(filtered);
        const cursorToSave = advance && !this.persistDegraded ? advance : null;
        const durable = await persistence.saveBatch(rows, cursorToSave);
        if (!durable) this.persistDegraded = true;
        cursorOnDisk = durable && cursorToSave !== null;
      } else if (this.store._persistFn) {
        // Row by row, in order. Stop writing once a reset happened: the
        // reset cleared disk and later rows would land after it.
        const rows = this.store.applyInMemory(filtered);
        let durable = true;
        for (const row of rows) {
          if (epoch !== this.replicaEpoch) break;
          const result = this.store._persistFn(row);
          if (result instanceof Promise && (await result) === false) durable = false;
        }
        // A row in this batch didn't reach disk (quota / abort). Latch
        // the degraded flag so we never persist a cursor ahead of the
        // durable replica — the next cold start must re-pull this gap.
        if (!durable) this.persistDegraded = true;
      } else {
        this.store.applyInMemory(filtered);
      }
    }
    // A reset ran while this batch was writing: it wiped memory and
    // disk, so the cursor and logEpoch must not move back up to this batch's seqs.
    if (epoch !== this.replicaEpoch) return;
    if (opts.logEpoch !== undefined) {
      this.logEpoch = opts.logEpoch;
    }
    if (advance) {
      // In-memory cursor ALWAYS advances — live sync stays correct.
      this.cursor = advance;
      // Writes the server applied at or before the cursor are in the
      // server rows now.
      this.store.releaseAcked(this.cursor.last_seq);
      // The on-disk cursor only advances while persistence is healthy.
      // Once degraded, freezing it keeps disk self-consistent (cursor
      // never exceeds the rows actually written) so restart re-pulls.
      if (this.persistence && !this.persistDegraded && !cursorOnDisk) {
        await this.persistence.saveCursor(this.cursor);
      }
    }
    // Multi-tab: leader fans the batch out so follower replicas
    // converge without their own WS. Skip when we ourselves
    // RECEIVED this batch from another tab — otherwise a tab that
    // was promoted between receiving and applying would re-broadcast
    // its own copy, and even though the seq filter dedupes on
    // arrival the round-trip is wasted bandwidth.
    if (
      this.isMultiTabLeader &&
      !opts.fromBroadcast &&
      (filtered.length > 0 || (candidate !== null && this.logEpoch !== null))
    ) {
      this.broadcastToTabs({
        type: "applied",
        changes: filtered,
        targetCursor: candidate ?? undefined,
        logEpoch: this.logEpoch,
      });
    }
  }

  /**
   * Reconcile path. Routes through the same applyQueue as WS/pull so
   * a reconcile batch can't interleave with a fresher change event
   * mid-apply — but reconcile carries no real seqs, so the seq filter
   * and cursor advance from `enqueueApply` are deliberately absent.
   * Pending mutations are protected upstream (in applyEntityReconcile)
   * before the batch is ever built.
   */
  private enqueueReconcile(
    entity: string,
    upserts: Row[],
    removalIds: string[],
    tombstoneSeq: number,
    opts: { fromBroadcast?: boolean } = {},
  ): Promise<void> {
    return this.enqueueReconcilePlan(entity, tombstoneSeq, () => ({ upserts, removalIds }), opts);
  }

  /** `enqueueReconcile`, with the rows decided when the step runs on the
   *  apply queue, after every change event queued ahead of it. `plan`
   *  returns null to apply nothing.
   *
   *  `share`: the fetch that `plan` compares, for an entity that follower
   *  tabs asked for. A follower can lack rows that this tab has, and the
   *  diff against this tab's replica leaves those rows out. So the leader
   *  sends every fetched row instead of the diff, also when the diff is
   *  empty, and each tab compares them with its own replica. */
  private enqueueReconcilePlan(
    entity: string,
    tombstoneSeq: number,
    plan: () => { upserts: Row[]; removalIds: string[] } | null,
    opts: {
      fromBroadcast?: boolean;
      share?: { rows: Row[]; truncated: boolean; touched: ReadonlySet<string>; requests: string[] };
    } = {},
  ): Promise<void> {
    const epoch = this.replicaEpoch;
    return this.chainApply(async () => {
      if (epoch !== this.replicaEpoch) return;
      const planned = plan();
      if (planned === null) return;
      const { upserts, removalIds } = planned;
      const share = this.isMultiTabLeader && !opts.fromBroadcast ? opts.share : undefined;
      // The touched ids as they are when the plan ran: the tabs apply the
      // same change events before this message.
      const touched = share ? [...share.touched] : [];
      if (upserts.length === 0 && removalIds.length === 0) {
        if (share) this.broadcastReconciledFull(entity, share, touched, tombstoneSeq);
        return;
      }
      const changes = this.store.applyReconcileInMemory(
        entity, upserts, removalIds, tombstoneSeq,
      );
      if (epoch !== this.replicaEpoch) return;
      if (changes.length > 0 && this.store._persistFn) {
        try {
          if (this.persistence?.saveBatch) {
            const durable = await this.persistence.saveBatch(changes, null);
            if (epoch !== this.replicaEpoch) return;
            if (!durable) this.persistDegraded = true;
          } else {
            for (const change of changes) {
              if (epoch !== this.replicaEpoch) break;
              const durable = await this.store._persistFn(change);
              if (epoch !== this.replicaEpoch) return;
              if (durable === false) this.persistDegraded = true;
            }
          }
        } catch {
          if (epoch !== this.replicaEpoch) return;
          this.persistDegraded = true;
        }
      }
      if (epoch !== this.replicaEpoch) return;
      // Leader fans the reconcile batch out so each follower can
      // converge without its own fetch. Suppress when we ourselves
      // received this batch via the channel (promotion mid-flight
      // would otherwise echo it).
      if (share) {
        this.broadcastReconciledFull(entity, share, touched, tombstoneSeq);
      } else if (this.isMultiTabLeader && !opts.fromBroadcast) {
        this.broadcastToTabs({
          type: "reconciled",
          entity,
          upserts,
          removalIds,
          tombstoneSeq,
        });
      }
    });
  }

  /** Answer follower requests with the fetched rows. Only while this tab is
   *  the leader: a tab that lost the lead during the apply leaves the
   *  requests open, and the tabs send them to the new leader. */
  private broadcastReconciledFull(
    entity: string,
    share: { rows: Row[]; truncated: boolean; requests: string[] },
    touched: string[],
    tombstoneSeq: number,
  ): void {
    if (!this.isMultiTabLeader) return;
    this.markReconcileRequestsAnswered(entity, share.requests);
    // This tab's own requests that it took over as leader.
    this.completeReconcileRequests(entity, share.requests, share.truncated);
    const message: { type: "reconciled-full" } & ReconciledFull = {
      type: "reconciled-full",
      entity,
      rows: share.rows,
      truncated: share.truncated,
      touched,
      tombstoneSeq,
      requests: share.requests,
    };
    this.broadcastToTabs(message);
  }

  /**
   * The app is going to the background (React Native `AppState`
   * "background"). Closes the live connection, cancels a pending pull
   * retry, and sends queued writes. The connection stays closed until
   * `enterForeground()`. `@pylonsync/react-native` calls this for you.
   * Parity with the Swift engine's `enterBackground()`.
   */
  async enterBackground(): Promise<void> {
    if (!this.running || this.suspended) return;
    // The process can end while the app is away: store the write queue now,
    // without waiting for a save retry.
    this.mutations.saveNow();
    this.suspended = true;
    this.transport?.stop();
    this.closeConnection();
    this.cancelPullRetry();
    // The server can change rows while the connection is closed; on
    // return the automatic reconcile runs if it is due.
    this.offlineSinceMatch = true;
    this.setConnectionStatus("offline");
    if (this.mutations.pending().length > 0) await this.push();
  }

  /**
   * The app is back in the foreground. Pulls what changed while it was
   * away, sends queued writes, and connects again at once.
   */
  async enterForeground(): Promise<void> {
    if (!this.running || !this.suspended) return;
    this.suspended = false;
    this.setConnectionStatus("connecting");
    // The session may have changed while the socket was closed.
    await this.notifySessionChanged();
    await this.pull();
    if (this.mutations.pending().length > 0) await this.push();
    if (this.running && !this.suspended) this.transport?.start();
    this.schedulePendingReconcile();
  }

  /**
   * The network came back: check the live connection at once (or end a
   * reconnect backoff) and pull. Browsers call this on `online`;
   * `@pylonsync/react-native` calls it from NetInfo.
   */
  networkBecameAvailable(): void {
    if (!this.running || this.suspended) return;
    this.transport?.probe?.();
    void this.pull();
  }

  /**
   * Send queued writes and pull once. For work the app runs while in the
   * background (a background fetch task or a silent push). Waits for a
   * startup still in progress. Resolves `true` when a pull reached the
   * server and succeeded and no write is still waiting.
   *
   * In a follower tab, the leader tab runs it. The call then compares this
   * tab's entities with the server through the leader (`reconcile`), since
   * the leader's broadcasts do not hold rows it applied before this tab
   * opened. It resolves `false` when the leader does not accept the request
   * within 5 seconds or answer within 60, when this tab's replica is reset
   * during the call, and on `stop()`.
   */
  async syncNow(): Promise<boolean> {
    await this.starting?.catch(() => {});
    if (!this.running) return false;
    if (!this.isMultiTabLeader) return this.syncNowAsFollower();
    return this.syncNowAsLeader();
  }

  private async syncNowAsFollower(): Promise<boolean> {
    const epoch = this.replicaEpoch;
    const current = () => this.running && this.replicaEpoch === epoch;
    const synced = await new Promise<boolean>((resolve) => {
      const request = newRequestId();
      this.syncRequests.set(request, { resolve, timer: null });
      this.armSyncRequestTimer(request, SyncEngine.SYNC_ACCEPT_TIMEOUT_MS);
      this.broadcastToTabs({ type: "sync-request", request });
    });
    if (!synced || !current()) return false;
    const entities = [...new Set([...this.store.entityNames(), ...this.observedEntities])];
    if (entities.length > 0 && !(await this.reconcileForSync(entities))) return false;
    return current() && this.mutations.pending().length === 0;
  }

  private async syncNowAsLeader(): Promise<boolean> {
    // Writes made before the session resolved wait for it; the automatic
    // identity retry does not run in the background. That covers a
    // session that never resolved (an offline cold start).
    const pushBefore = this.inFlightPush;
    if (this.identityPending || !this.session.hasObserved() || this.sessionReadOwed()) {
      await this.retrySessionRead();
    }
    // Resolving the first session starts a push of the held writes; a
    // second request now would resend the batch at once, ahead of that
    // push's retry backoff.
    const pushStarted = this.inFlightPush !== pushBefore ? this.inFlightPush : null;
    if (pushStarted) await pushStarted;
    else if (this.mutations.pending().length > 0) await this.push();
    const pulled = await this.pullStartedAfter(this.pullStarts);
    return pulled && this.mutations.pending().length === 0;
  }

  /**
   * Run pulls until one that started after pull number `mark` finished,
   * and report whether it succeeded. `pull()` hands a caller the pull
   * already running, which may have started before `mark`; the second
   * call then starts a new one.
   */
  private async pullStartedAfter(
    mark: number,
    live: () => boolean = () => this.running,
  ): Promise<boolean> {
    for (let attempt = 0; attempt < 2; attempt++) {
      if (!live()) return false;
      await this.pull();
      if (this.lastSucceededPullStart > mark) return true;
      // The pull that just finished started after the mark, and failed.
      if (this.lastFinishedPullStart > mark) return false;
    }
    return false;
  }

  /** Limits on `connectionHold`. Past either, the hold is dropped and
   *  the engine catches up through a pull. */
  private static readonly CONNECTION_HOLD_MAX_EVENTS = 10_000;
  private static readonly CONNECTION_HOLD_MAX_BYTES = 16 * 1024 * 1024;
  /** How long a new connection waits for `sync-ready` before it pulls
   *  anyway. Older servers never send it. */
  private static readonly SYNC_READY_TIMEOUT_MS = 2_000;

  /** A socket opened: hold its frames, wait for `sync-ready`, then pull
   *  and release them. Resolves `true` when the pull succeeded. */
  private async openConnection(): Promise<boolean> {
    this.connectionGeneration += 1;
    const generation = this.connectionGeneration;
    this.connectionOpen = true;
    this.connectionOrdered = false;
    this.connectionReadyAt = null;
    this.connectionHold = { generation, events: [], bytes: 0, overflowed: false };
    this.scheduleLiveCatchUp(generation);
    await new Promise<void>((resolve) => {
      const timer = setTimeout(resolve, SyncEngine.SYNC_READY_TIMEOUT_MS);
      this.syncReadyWaiter = () => {
        clearTimeout(timer);
        resolve();
      };
    });
    if (generation !== this.connectionGeneration) return false;
    this.syncReadyWaiter = null;
    return this.fenceConnection(generation);
  }

  /** Pull until a pull that started after `sync-ready` (or after the wait
   *  for it ran out) has succeeded, then apply the held frames. */
  private async fenceConnection(generation: number): Promise<boolean> {
    const current = () => this.running && generation === this.connectionGeneration;
    for (;;) {
      const mark = this.pullStarts;
      const ok = await this.pullStartedAfter(mark, current);
      if (!current()) return false;
      if (!ok) {
        // The held events are above the cursor; the pull's retry reads
        // them from the log. The reconcile waits for that pull.
        this.connectionHold = null;
        // A pull already queued may have read the log before the dropped
        // frames: only one numbered after them lifts the fence.
        this.requireCatchUp(this.pullStarts);
        this.reconcileAfterCatchUp = generation;
        return false;
      }
      // `sync-ready` arrived while that pull ran, so the pull may have
      // started before the server registered the connection.
      if (this.connectionReadyAt !== null && this.connectionReadyAt > mark) continue;
      break;
    }
    const hold = this.connectionHold;
    this.connectionHold = null;
    if (hold?.overflowed) {
      const mark = this.pullStarts;
      this.requireCatchUp(mark);
      void this.pullStartedAfter(mark, current);
    } else if (hold && hold.events.length > 0) {
      // Events the pull already applied are below the cursor and skipped.
      await this.enqueueApply(hold.events);
    }
    return true;
  }

  /** The open connection's `sync-ready` frame. */
  private onSyncReady(ordered: boolean): void {
    if (!this.connectionOpen || this.connectionReadyAt !== null) return;
    this.connectionReadyAt = this.pullStarts;
    this.connectionOrdered = ordered;
    if (this.syncReadyWaiter) {
      this.syncReadyWaiter();
      this.syncReadyWaiter = null;
      return;
    }
    // A fence still up re-pulls on its own (see `fenceConnection`).
    if (this.connectionHold) return;
    // The wait ran out and the fence came down before the server
    // registered the connection. A change committed in between reached
    // neither that pull nor this socket: fence again and pull.
    const generation = this.connectionGeneration;
    this.connectionHold = { generation, events: [], bytes: 0, overflowed: false };
    void this.fenceConnection(generation);
  }

  /** Stop applying live frames until a pull started after pull number
   *  `mark` succeeds. */
  private requireCatchUp(mark: number): void {
    this.catchUpRequired = true;
    this.catchUpAfter = Math.max(this.catchUpAfter, mark);
  }

  /** The first pull of a connection landed: sweep for rows deleted
   *  while it was down, unless that pull read a whole snapshot. */
  private afterConnectionSynced(): Promise<void> | void {
    // Cold-load fast-path: skip reconcile only when this WAS a
    // true cold start (no IDB cache → the pull-from-0 returned
    // every visible row, reconcile would refetch the same set).
    // A returning user whose pull happened to start from 0
    // (cursor rolled back, partial cache wipe) MUST still run
    // reconcile to catch rows deleted on the server while the
    // tab was closed — the snapshot path only returns currently-
    // visible rows, never tombstones, so ghost rows on the
    // cached side persist without the reconcile pass.
    if (this.lastPullStartedFromZero && !this._hadCachedReplica) {
      this.lastPullStartedFromZero = false;
      return;
    }
    this.lastPullStartedFromZero = false;
    // A complete snapshot or a full reconcile in the last few
    // minutes already matched the replica to the server, deletions
    // included (see `autoReconcileIntervalMs`).
    if (!this.autoReconcileDue()) return;
    return this.reconcile();
  }

  /** The server ended the last connection with frames this replica did
   *  not get, and a pull does not bring back a `session-changed` or a
   *  `sync-reconcile` frame. Read the session again (a tenant flip resets
   *  the replica), then reconcile every entity, even right after a
   *  snapshot. A reconcile retries the entities it skips; after a failed
   *  session read, the next connection does both again. Parity with the
   *  Swift `sweepAfterConnect`. */
  private async recoverLostFrames(): Promise<void> {
    this.resyncAfterReconnect = false;
    // As `refreshResolvedSession`, but a failed read is kept for later.
    if (this.isMultiTabLeader) {
      const next = await this.fetchSessionBootstrap();
      if (next === null) {
        this.resyncAfterReconnect = true;
      } else {
        await this.applySessionTransition(next.session, /* broadcast */ true, {
          token: next.token,
          readSeq: next.seq,
        });
      }
    }
    this.lastPullStartedFromZero = false;
    // A lost hint may name an entity the last snapshot found empty and no
    // screen observes yet: its first observation fetches it.
    this.snapshotEpoch = -1;
    await this.reconcileAndRetrySkips(undefined, true);
  }

  /** The connection's first pull landed, now or after a retry. */
  private connectionSynced(): Promise<void> | void {
    if (this.resyncAfterReconnect) return this.recoverLostFrames();
    return this.afterConnectionSynced();
  }

  /** The socket closed or the engine stopped: drop the fence. Held
   *  events are below no cursor yet; the next connection pulls them. */
  private closeConnection(): void {
    this.connectionGeneration += 1;
    this.connectionOpen = false;
    this.connectionOrdered = false;
    if (this.liveCatchUpTimer !== null) {
      clearTimeout(this.liveCatchUpTimer);
      this.liveCatchUpTimer = null;
    }
    this.connectionReadyAt = null;
    this.connectionHold = null;
    this.syncReadyWaiter?.();
    this.syncReadyWaiter = null;
  }

  /** Pull every `liveCatchUpIntervalMs` to 1.5 times that while the
   *  connection `generation` is open. */
  private scheduleLiveCatchUp(generation: number): void {
    if (this.liveCatchUpTimer !== null) clearTimeout(this.liveCatchUpTimer);
    this.liveCatchUpTimer = null;
    const base = liveCatchUpBaseMs(this.config.liveCatchUpIntervalMs);
    if (base === null) return;
    const current = () => generation === this.connectionGeneration && this.running && !this.suspended;
    this.liveCatchUpTimer = setTimeout(() => {
      this.liveCatchUpTimer = null;
      if (!current()) return;
      // Its own queue entry: a caller's `pull()` does not join it, so the
      // check below can skip it. A follower's pullInner is a no-op.
      void this.opQueue
        .enqueue("live-catch-up", async () => {
          if (!current()) return;
          const succeeded = this.lastSucceededPullStart;
          await this.pullInner();
          // A pull that rebuilt the replica (a 410) cleared the
          // initial-sync signal. Only a successful one settles it again.
          if (this.isMultiTabLeader && this.lastSucceededPullStart > succeeded) {
            this.markInitialSyncSettled();
          }
        })
        .catch(() => {});
      this.scheduleLiveCatchUp(generation);
    }, base + Math.random() * base * 0.5);
  }

  /** A live change skipped a number on a connection that does not keep
   *  the order: the change in between may be lost. Stop applying live
   *  changes until a pull that starts now succeeds. Jumps before that
   *  pull starts share it. */
  private onLiveGap(): void {
    const mark = this.pullStarts;
    if (this.catchUpRequired && this.catchUpAfter >= mark) return;
    this.requireCatchUp(mark);
    if (this.running && !this.suspended) {
      void this.pullStartedAfter(mark, () => this.running && !this.suspended);
    }
  }

  /** A live frame could not be read. Later frames must not move the
   *  cursor past it: stop applying them and catch up through a pull. */
  private onMalformedFrame(): void {
    console.warn("[sync] unreadable live frame; catching up with a pull");
    if (this.connectionHold) this.connectionHold.overflowed = true;
    // A pull already running may have read the log before this frame's
    // change: only a pull that starts now can lift the fence.
    const mark = this.pullStarts;
    this.requireCatchUp(mark);
    if (this.running && !this.suspended) {
      void this.pullStartedAfter(mark, () => this.running && !this.suspended);
    }
  }

  /** Stop the sync engine. */
  stop(): void {
    this.running = false;
    this.suspended = false;
    this.starting = null;
    this.mutations.stop();
    this.closeConnection();
    this.cancelPendingReconcile();
    this.failSyncRequests();
    if (this.identityRetryTimer !== null) {
      clearTimeout(this.identityRetryTimer);
      this.identityRetryTimer = null;
    }
    for (const timer of this.retryTimers) clearTimeout(timer);
    this.retryTimers.clear();
    this.pushRetryTimer = null;
    this.pullRetryTimer = null;
    this.pullFailureCount = 0;
    for (const controller of this.activeFetches) {
      controller.abort();
    }
    this.activeFetches.clear();
    if (this.transport) {
      this.transport.stop();
      this.transport = null;
    }
    if (
      this.visibilityHandler &&
      typeof document !== "undefined" &&
      typeof document.removeEventListener === "function"
    ) {
      document.removeEventListener("visibilitychange", this.visibilityHandler);
      this.visibilityHandler = null;
    }
    if (this.pageHideHandler && typeof window !== "undefined" && typeof window.removeEventListener === "function") {
      window.removeEventListener("pagehide", this.pageHideHandler);
      this.pageHideHandler = null;
    }
    if (
      this.onlineHandler &&
      typeof window !== "undefined" &&
      typeof window.removeEventListener === "function"
    ) {
      window.removeEventListener("online", this.onlineHandler);
      this.onlineHandler = null;
    }
    if (this.orchestrator) {
      this.orchestrator.stop();
      this.orchestrator = null;
    }
    this.setConnectionStatus("offline");
  }


  /**
   * Drop local cursor + store + notify. Safe to call from any state.
   * Used by:
   *  - the 410 RESYNC_REQUIRED handler (server says our cursor is stale)
   *  - the identity-change detector in pull() (new auth = new visible set)
   *  - callers that need to force a clean re-pull (tests, sign-out flows)
   *
   * Does NOT issue the subsequent pull — callers decide when to re-pull.
   * That keeps the lifecycle explicit: a caller can reset, swap config,
   * then pull.
   *
   * Clears IndexedDB too. Without that, locals that should have been
   * deleted server-side (e.g. another client deleted rows while this tab
   * was closed, then this tab's cursor 410'd) survived on disk and got
   * rehydrated on the next page load — phantom rows that no purge of
   * in-memory state could fix.
   */
  async resetReplica(opts: { wipeMutations?: boolean } = {}): Promise<void> {
    // Rows fetched for the old replica must not land in the new one.
    this.cancelPendingReconcile();
    // Public callers go through the queue so a reset can't race with
    // an in-flight pull / push / reconcile. Internal callers that
    // already hold the queue slot use `resetReplicaInner` directly.
    return this.opQueue.enqueue("reset", () => this.resetReplicaInner(opts));
  }

  /**
   * Atomically wipe the replica (preserving queued mutations) and rebuild from
   * sequence 0 inside a single `opQueue` slot. Holds `resetDepth` across the
   * reset → pull handoff until `pullInner` opens `pullHold` so no racing live
   * WS frame can advance the cursor past 0 before the snapshot begins.
   * Returns `true` only when the from-zero rebuild completed and synced.
   */
  private async resyncReplicaForRecovery(): Promise<boolean> {
    // Use a distinct `opQueue` key from plain `resetReplica()` ("reset") so a
    // queued plain reset never absorbs/discards the recovery pull callback,
    // while concurrent recovery callers still coalesce on one rebuild.
    return this.opQueue.enqueue("resync-recovery", async () => {
      if (!this.isMultiTabLeader) return false;
      this.cancelPendingReconcile();
      this.resetDepth += 1;
      let released = false;
      try {
        await this.resetReplicaInner({ wipeMutations: false });
        const pullPromise = this.pullInner();
        this.resetDepth -= 1;
        released = true;
        await pullPromise;
      } finally {
        if (!released) this.resetDepth -= 1;
      }
      return this._synced && this.lastPullStartedFromZero;
    });
  }

  /**
   * Wipe the hydrated replica when it belongs to a different identity than
   * the currently-resolved session — the shared-browser / account-switch
   * leak that surfaces only across a page reload (a live token flip is
   * already caught by `observeToken` in pull()). No-op when nothing was
   * hydrated, when the persisted identity is unknown (a pre-tag replica —
   * we tag it on this run instead of wiping, so the protection kicks in
   * from the next reload), or when it already matches.
   */
  private async guardReplicaIdentity(): Promise<void> {
    if (!this._hadCachedReplica) return;
    const prev = this._replicaIdentity;
    if (prev === undefined) return;
    // OFFLINE start: /api/auth/me never resolved, so the session is the
    // EMPTY placeholder (userId null) — that's "unknown", not "anonymous".
    // Wiping here destroyed the cached replica on every airplane-mode
    // reload (the offline cold start persistence exists FOR). Keep the
    // cache; if the session later resolves as a different identity, the
    // observeSession/observeToken verdicts reset the replica then.
    if (!this.session.hasObserved()) return;
    const now = this.session.resolved().userId;
    if (prev === now) return;
    // Identity flipped across the reload. Drop the prior identity's rows.
    // Keep pending offline writes ONLY for guest→user (the anonymous-merge
    // login: the server reassigns the guest's rows to the new user, and the
    // queued writes should re-push under the user). For any other flip
    // (user A → user B, user → guest) discard them so one identity's
    // unsynced writes never push under another.
    // Queued writes stay: each carries its owner, and push holds the ones
    // of a signed-out user and discards the ones of another user.
    await this.resetReplica({ wipeMutations: false });
    this.persistReplicaIdentity();
    // The reset cleared the writes on screen. The new user's queued writes
    // show again over the rows the next pull brings.
    this.store.applyPendingWrites(
      this.mutations.pending().filter((m) => writeShownTo(m, now)),
      (m) => this.writeSource(m),
    );
  }

  /**
   * Record the identity that owns the current replica (in memory + on disk)
   * so a later cold start can detect an account switch. Fire-and-forget —
   * the tag is a hint; a missed write just degrades to "tag unknown" which
   * the guard treats conservatively (no wipe, re-tag next run).
   */
  private persistReplicaIdentity(): void {
    // Before /api/auth/me answered, the session is a placeholder: it
    // says nothing about who owns the replica. Keep the old tag.
    if (!this.session.hasObserved()) return;
    const id = this.session.resolved().userId;
    this._replicaIdentity = id;
    if (this.persistence && !this.persistDegraded) {
      void this.persistence.saveIdentity(id);
    }
  }

  /**
   * Drop the local replica and pull fresh. `wipeMutations` decides the
   * fate of the durable offline write queue:
   * - `false` (default, 410 RESYNC, SAME user): KEEP pending writes —
   *   they survive the snapshot refresh and re-push under the same
   *   session.
   * - `true` (token/tenant flip, DIFFERENT identity): DROP them — the
   *   queued writes belong to the outgoing identity and must never be
   *   replayed as the incoming one (cross-identity write leak).
   */
  private async resetReplicaInner(
    opts: { wipeMutations?: boolean; fromLeader?: boolean; keepWrites?: boolean } = {},
  ): Promise<void> {
    this.replicaEpoch += 1;
    this.liveBatch = null;
    // A reset drops pending reconciles (`cancelPendingReconcile`) and the
    // rows a `syncNow()` call waits for; such a call reports false.
    this.failReconcileWaiters();
    this.resetDepth += 1;
    try {
      await this.resetReplicaSteps(opts);
    } finally {
      this.resetDepth -= 1;
    }
  }

  /** `keepWrites` (tenant change, leader): with `wipeMutations`, the queued
   *  writes stay; the session commit drops the previous tenant's writes
   *  (`dropWritesOfEarlierTenants`). Followers are told to wipe theirs. */
  private async resetReplicaSteps(
    opts: { wipeMutations?: boolean; fromLeader?: boolean; keepWrites?: boolean },
  ): Promise<void> {
    const wipeMutations = opts.wipeMutations === true;
    this.cursor = { last_seq: 0 };
    this.logEpoch = null;
    // The replica is about to be wiped and will re-pull from 0 (org switch,
    // identity flip, or a 410 cursor reset). Re-enter "loading" until that
    // re-pull lands rows — otherwise switching to another org flashes an empty
    // list for the seconds the snapshot takes. Re-arm the fallback so it can't
    // pin; the arriving rows (populated org) or the deadline (empty org)
    // re-settle it.
    //
    // ORDER MATTERS: this must precede `clearAll()`. `clearAll()` is the only
    // notify on this path, and it used to run FIRST — so every subscriber
    // re-read the signal while it was still `true`, and the flip to `false` on
    // the next line reached nobody. The documented protection above silently
    // did nothing: an org switch dropped straight to the new org's empty list.
    this._initialSyncSettled = false;
    this._synced = false;
    this.setProgress({});
    this.armInitialSyncFallback();
    this.store.clearAll();
    // Disk is about to be wiped + re-pulled from 0, so any prior
    // persist degradation is moot — start the durability invariant
    // fresh. (If the fresh snapshot also fails to persist, enqueueApply
    // re-latches the flag.)
    this.persistDegraded = false;
    if (wipeMutations) {
      this.cancelPushRetry();
      this.pushFailureCount = 0;
      this.newPushIds.clear();
      // Identity flip: discard the outgoing identity's pending offline
      // writes (and persist the empty queue to disk via the mutation
      // backend). persistence.clear() deliberately leaves MUTATIONS_STORE
      // alone for the 410 path, so this is the only site that drops them.
      if (opts.keepWrites !== true) this.mutations.clearAll();
      // A follower's queue is memory-only. Its identity changed, so the
      // leader's has too (they share the token): ask the leader to read
      // the session now. Its identity-change reset covers every tab. The
      // stored writes keep their owners; push drops another user's.
      if (!this.queueWriter && !opts.fromLeader) {
        this.broadcastToTabs({ type: "session-check" });
      }
    }
    // The cache is now empty. The next pull will start from 0 and
    // return a full snapshot — that's a true cold start, so the
    // onConnected fast-path may skip the post-pull reconcile. Without
    // this flip, a sign-out → sign-in inside the same tab would
    // forever re-run reconcile after every pull because
    // `_hadCachedReplica` was set to true at start() time and never
    // cleared.
    this._hadCachedReplica = false;
    if (this.persistence) {
      try {
        await this.persistence.clear();
        await this.persistence.saveCursor({ last_seq: 0 });
        // clear() wiped the cursor store (identity tag included). The
        // replica is about to be re-pulled for the CURRENT identity, so
        // re-tag it to match — otherwise the on-disk tag reads "unknown"
        // until the next cold-start pull re-records it.
        if (this.session.hasObserved()) {
          const id = this.session.resolved().userId;
          this._replicaIdentity = id;
          await this.persistence.saveIdentity(id);
        } else if (this._replicaIdentity !== undefined) {
          await this.persistence.saveIdentity(this._replicaIdentity);
        }
      } catch {
        /* best-effort */
      }
    }
    // Leader broadcasts the reset so follower replicas wipe their
    // own copies in lockstep — otherwise a follower keeps stale
    // rows under the old identity until its own pull catches up. The
    // `wipeMutations` flag rides along so followers make the same
    // keep-vs-drop decision for THEIR forwarded offline writes.
    if (this.isMultiTabLeader) {
      this.broadcastToTabs({ type: "reset", wipeMutations });
    }
  }

  /**
   * localStorage key for the auth token, namespaced by appName. Matches
   * the key the React package's `configureClient` writes to so the sync
   * engine and the hooks agree on where the token lives.
   */
  private tokenStorageKey(): string {
    const app = this.config.appName || "default";
    return app === "default" ? "pylon_token" : `pylon:${app}:token`;
  }

  /** Current auth token from config or the storage adapter. Null when neither has one. */
  private currentToken(): string | null {
    if (this.config.token) return this.config.token;
    const key = this.tokenStorageKey();
    const token = this.storage.get(key);
    if (token) return token;
    // Non-destructive legacy adoption, mirroring React's configureClient:
    // an app that shipped on the default `pylon_token` keeps its session
    // when it adopts a namespace. On web this is a no-op (React already
    // copied it in shared localStorage); it matters for async/native
    // adapters the React layer doesn't touch. COPY, never delete.
    if (key !== "pylon_token") {
      const legacy = this.storage.get("pylon_token");
      if (legacy) {
        this.storage.set(key, legacy);
        return legacy;
      }
    }
    return null;
  }

  /**
   * Call a Pylon Action / Mutation by name.
   *
   * Wraps `POST /api/fn/<name>` with the engine's bearer/cookie auth
   * AND observes the `X-Pylon-Change-Seq` response header. If the
   * server reports the action generated change events that the local
   * replica hasn't seen yet, the engine immediately fires a one-shot
   * pull — closing the latency window between the HTTP response
   * landing here and the WS broadcast of the same events arriving.
   *
   * App code that uses this method no longer needs the
   * "after-mutation refetch()" workaround pattern (see pylon-cloud's
   * domains/page.tsx, pre-2026-05-17, which called refetch() four
   * times for exactly this reason).
   *
   * Throws (`Error & {status, code?}`) on non-2xx with the server's
   * error envelope. Returns the parsed JSON response.
   */
  async fn<T = unknown>(name: string, args: unknown = {}): Promise<T> {
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(name)) {
      // Guard against accidentally embedding URL slashes/query in the
      // function name. The framework validates server-side too, but
      // failing here is a clearer DX error message.
      throw new Error(`Invalid function name: ${JSON.stringify(name)}`);
    }
    return this.requestWithChangeSync<T>(
      "POST",
      `/api/fn/${name}`,
      args,
    );
  }

  /** Shared by `fn()` and any future entity-mutation wrappers. POSTs
   *  through the central transport, observes `X-Pylon-Change-Seq`,
   *  and triggers a one-shot pull when the server says it produced
   *  events past our local cursor. The pull short-circuits cheaply
   *  (`{changes:[]}`) if WS broadcast already caught us up — so the
   *  worst case is one extra in-flight pull per mutation, never a
   *  stale render. */
  private async requestWithChangeSync<T>(
    method: string,
    path: string,
    body?: unknown,
  ): Promise<T> {
    return pylonFetch<T>(
      {
        baseUrl: this.config.baseUrl,
        getToken: () =>
          this.config.token ??
          this.storage.get(this.tokenStorageKey()) ??
          undefined,
        onChangeSeq: (seq) => {
          if (seq > this.cursor.last_seq) {
            void this.pull();
          }
        },
        onBearerRejected: (token) => this.dropRejectedToken(token),
      },
      path,
      {
        method: method as "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
        json: body,
      },
    );
  }

  /** Pull changes from the server. Coalesces concurrent callers via
   *  the op queue and serializes against push / reconcile / reset, so
   *  the cursor can't be read mid-reset and the change-log delta can't
   *  interleave with a sweeping reconcile. The 410 RESYNC retry path
   *  recurses into `pullInner` directly to avoid self-deadlock on the
   *  queue. */
  async pull(): Promise<void> {
    await this.opQueue.enqueue("pull", () => this.pullInner());
    // A completed leader pull is a server-confirmed view — settle the
    // initial-sync signal so `useQuery`'s loading drops (cold start, and the
    // re-sync after a replica wipe / org switch). Followers no-op in
    // pullInner and settle via the leader's broadcasts or the fallback, so we
    // gate on leadership here to avoid an empty-state flash on a follower.
    if (this.isMultiTabLeader) this.markInitialSyncSettled();
  }

  private async pullInner(): Promise<void> {
    // Followers don't talk to the network — the leader broadcasts
    // every applied change over the multi-tab channel, and our local
    // applyQueue picks it up there.
    if (!this.isMultiTabLeader) return;
    // Identity change detection. If the token flipped since the last pull
    // (anonymous → signed in, user A → user B, signed in → signed out),
    // the server's visible set changed under us and the cursor we saved
    // reflects the previous identity. Reset before pulling so we rebuild
    // the replica from seq=0 under the new identity.
    const { tokenChanged } = this.session.observeToken(this.currentToken());
    if (tokenChanged) {
      // The live socket was opened with the OLD token (the bearer rides
      // the WS subprotocol at connect time), so the server keeps
      // fanning out the previous identity's events to it. Cycle the
      // transport BEFORE the reset so no old-identity frame lands in the
      // new replica: stop() closes the socket, start() reconnects and
      // reads the token fresh. The new socket's onConnected pull sees
      // the token as already observed, so this does not recurse.
      this.cycleTransport();
      // Until the session refresh below says who the new token belongs
      // to, owned writes wait (see `pushable`).
      this.identityPending = true;
      // We're holding the "pull" slot in the op queue — bypass the
      // queue's reset path to avoid self-deadlock. Queued writes stay:
      // each carries its owner, and push drops the ones that belong to
      // someone else.
      await this.resetReplicaInner({ wipeMutations: false });
      // Token flipped → the cached tenant is for the previous user. Pull
      // the fresh session in parallel with the cursor catch-up below.
      // This pull already reset the replica and cycled the transport,
      // so the session refresh must not do either a second time. Its
      // answer and the rebuild see the server at the same time. A read
      // retried later does not have that evidence (no pull says which
      // tenant its rows belong to), so it compares with the session
      // committed before the flip and resets if that differs. That reset
      // also drops the writes queued since: nothing says which tenant they
      // were made for, so they are not sent to the tenant the read found.
      void this.refreshResolvedSession({ replicaAlreadyReset: true, replicaEpoch: this.replicaEpoch });
    }

    // Cancel any scheduled retry — this pull IS the retry.
    this.cancelPullRetry();
    // Capture whether this pull started from cursor=0 BEFORE the
    // snapshot loop mutates the cursor. On successful exhaustion the
    // WS onConnected hook reads the flag to skip the redundant
    // bootstrap reconcile (the snapshot path already returned every
    // policy-visible row, per-entity refetch right after is waste).
    const startedFromZero = this.cursor.last_seq === 0;
    this.pullStarts += 1;
    const pullStart = this.pullStarts;
    this.setProgress({ pulling: true, snapshot: false, rows: 0, pages: 0 });
    // Open the live-event hold for the pull's whole (possibly multi-page)
    // duration so a racing WS frame can't leapfrog the cursor — past the
    // snapshot's rows on a from-zero pull, or past the not-yet-pulled gap
    // on a delta catch-up (see `pullHold`). The pull's own applies pass
    // `isPull` so they're never held. The 410 handler discards this
    // buffer before recursing, so the nested pull always opens (and owns)
    // a fresh hold.
    this.pullHold = [];
    // Declared outside the try: on a mid-loop fetch error the previous
    // page's apply may still be in flight, and the catch (410 reset →
    // re-pull) MUST let it settle first — otherwise the orphaned apply
    // races the replica wipe and re-writes stale rows into the fresh
    // store (and drags the cursor forward under the recursive pull).
    let pendingApply: Promise<void> | null = null;
    try {
      // Snapshot pagination: when the cursor is 0 and the server's
      // table is larger than a single batch, the response carries
      // `snapshot_after` for the next page. The change-log tail
      // paginates via `has_more`. Both loop until exhausted BEFORE
      // returning so a fresh client always observes a consistent full
      // snapshot (not a 1k-row prefix it mistakes for the whole
      // replica) and a catching-up client drains the whole tail.
      //
      // Fetch/apply pipelining: applying a page (IndexedDB writes) and
      // fetching the next one are independent, so page N's apply runs
      // WHILE page N+1 is in flight — catch-up latency is
      // max(network, apply) per page instead of their sum. Ordering is
      // safe because enqueueApply chains every batch onto the same
      // applyQueue in call order; page N+1 is only ENQUEUED after page
      // N's apply resolved, so a failed apply aborts the loop instead
      // of letting later pages advance the cursor over a hole.
      //
      // The next `since` comes from each RESPONSE's cursor, not
      // `this.cursor` — the apply is what advances `this.cursor`, and
      // waiting on it is exactly what pipelining removes. Mid-snapshot
      // the server pins the response cursor at 0, which keeps routing
      // to the snapshot path.
      let snapshotAfter: string | undefined;
      let hasMore = false;
      // The server reported more pages but the cursor did not move.
      let stoppedEarly = false;
      let firstPass = true;
      let nextSince = this.cursor.last_seq;
      // Adaptive page size: a small first page paints quickly, then each
      // full page doubles the next one up to the server's maximum, so a
      // large catch-up costs a few round trips instead of hundreds.
      let pageRows = SyncEngine.FIRST_PULL_PAGE_ROWS;
      // Ids per entity seen in a snapshot (a pull from 0, or the server's
      // answer to a far-behind cursor). When the snapshot completes, local
      // rows it did not send are deleted: a snapshot has no tombstones.
      let snapshotSeen: Map<string, Set<string>> | null = null;
      // A snapshot replaced rows this replica already held (a catch-up, or a
      // pull from 0 over a cached replica), and whether its last page said
      // which entities it covers. Without that list the deletes can't be
      // swept here, and the next automatic reconcile has to.
      let replacedRows = startedFromZero && this._hadCachedReplica;
      let snapshotCompleted = false;
      while (firstPass || snapshotAfter || hasMore) {
        firstPass = false;
        // `snapshot_after` is an OPAQUE cursor the server already URL-encoded
        // (it `url_encode`s the JSON payload). It MUST be appended raw — running
        // it back through URLSearchParams would double-encode it, the server's
        // single `url_decode` would leave it still-encoded, `serde_json::from_str`
        // would fail, and the server would treat the page as "no resume" and
        // restart the snapshot from row 0 — an infinite re-snapshot loop for any
        // table larger than one page (SNAPSHOT_BATCH_LIMIT rows). `since` is a
        // plain integer, so it's safe to inline.
        // `snapshot_ok=1`: a far-behind cursor gets a snapshot of current
        // rows (applied in place, then the log resumes from its seq)
        // instead of a 410 that wipes the replica.
        let query = `since=${nextSince}&limit=${pageRows}&snapshot_ok=1`;
        if (snapshotAfter) {
          query += `&snapshot_after=${snapshotAfter}`;
        } else if (nextSince > 0 && this.logEpoch) {
          query += `&epoch=${encodeURIComponent(this.logEpoch)}`;
        }
        const resp = await this.request<PullResponse>("GET", `/api/sync/pull?${query}`);
        const respLogEpoch = typeof resp.log_epoch === "string" ? resp.log_epoch : null;
        // If any pull from a non-zero cursor (`nextSince > 0`) returned a
        // different `log_epoch` than the replica's current epoch, the server
        // restarted into a new log lifetime whose sequence numbers may overlap
        // or sit below our old cursor. Do NOT adopt the new epoch in place —
        // trigger the 410 full-resync path so we wipe the cursor and rehydrate
        // cleanly from seq 0.
        if (
          nextSince > 0 &&
          this.logEpoch !== null &&
          respLogEpoch !== this.logEpoch
        ) {
          const err = new Error("Change-log epoch mismatch during delta pull") as Error & {
            status?: number;
          };
          err.status = 410;
          throw err;
        }
        if (pendingApply) await pendingApply;
        pendingApply = this.enqueueApply(resp.changes, resp.cursor, {
          isPull: true,
          logEpoch: respLogEpoch,
          isSnapshot: resp.snapshot === true || startedFromZero,
        });
        if (resp.snapshot && !startedFromZero) replacedRows = true;
        if (resp.snapshot) {
          snapshotSeen ??= new Map();
          for (const ev of resp.changes) {
            let ids = snapshotSeen.get(ev.entity);
            if (!ids) snapshotSeen.set(ev.entity, (ids = new Set()));
            ids.add(ev.row_id);
          }
          if (resp.snapshot_entities) {
            snapshotCompleted = true;
            const entities = resp.snapshot_entities;
            const seen = snapshotSeen;
            const tombstoneSeq = resp.cursor.last_seq;
            snapshotSeen = null;
            const applied = pendingApply;
            pendingApply = applied.then(() => this.sweepAfterSnapshot(entities, seen, tombstoneSeq));
          }
        }
        if (resp.changes.length >= pageRows) {
          pageRows = Math.min(pageRows * 2, SyncEngine.MAX_PULL_PAGE_ROWS);
        }
        this.setProgress({
          snapshot: resp.snapshot === true || this._progress.snapshot,
          rows: this._progress.rows + resp.changes.length,
          pages: this._progress.pages + 1,
        });
        // Guard against a server that reports more pages without
        // advancing the cursor (a transient no-progress page): break
        // rather than refetch the same page forever. The next poll /
        // change event re-drives the pull.
        const advanced = resp.cursor.last_seq > nextSince;
        nextSince = resp.cursor.last_seq;
        // `snapshot_after` is only set when the server is mid-snapshot.
        snapshotAfter = resp.snapshot_after ?? undefined;
        hasMore = !snapshotAfter && resp.has_more && advanced;
        stoppedEarly = !snapshotAfter && resp.has_more && !advanced;
      }
      if (pendingApply) await pendingApply;
      // Pages remain: this pull did not catch up, so it fails (and is
      // retried) instead of lifting the fences.
      if (stoppedEarly) throw new Error("the pull stopped before the last page");
      if (replacedRows && !snapshotCompleted) this.sweepNeeded = true;
      // Clear the resync circuit breaker ONLY on a successful DELTA
      // pull — one that started from a real, non-zero cursor the server
      // honored. A snapshot pull from cursor=0 succeeding does NOT prove
      // our cursor is stable, so it must NOT clear the breaker.
      //
      // Why this matters (the bug this replaced): the reset used to fire
      // on every successful page, including the cursor=0 snapshot that a
      // 410 triggers. So a stale-cursor 410 → full snapshot → fresh-
      // cursor 410 ping-pong — a client bouncing between cluster
      // instances whose in-memory change logs diverge, with no shared
      // persistent log to serve the delta — reset the breaker every
      // cycle. The exponential backoff below could never engage, and the
      // client re-ran a full `select *` snapshot of EVERY entity roughly
      // every 3 seconds, indefinitely. That drove a ~280GB PlanetScale
      // egress bill. Resetting only on a delta means repeated resyncs
      // escalate into the backoff instead of melting egress.
      if (!startedFromZero) {
        this.consecutive_410s = 0;
      }
      // Snapshot+tail loop exhausted without throwing: if we started
      // from cursor=0 we just hydrated the full replica from server
      // truth. Record it so onConnected skips the reconcile that would
      // otherwise re-fetch every entity via cursor pagination.
      this.lastPullStartedFromZero = startedFromZero;
      // Pull landed cleanly → replay the live events we held during it, in
      // arrival (≈seq) order. They filter against the now-advanced cursor,
      // so events newer than what the pull delivered apply and older ones
      // (already delivered by the pull) are deduped. Clearing `pullHold`
      // first means this replay applies normally (it isn't re-held).
      if (pullStart > this.catchUpAfter) {
        this.catchUpRequired = false;
        if (this.pullHold) {
          const held = this.pullHold;
          this.pullHold = null;
          if (held.length > 0) await this.enqueueApply(held);
        }
        if (this.reconcileAfterCatchUp === this.connectionGeneration) {
          this.reconcileAfterCatchUp = null;
          if (this.running && !this.suspended) void this.connectionSynced();
        }
      } else {
        // This pull started before the frame that set the fence, so it
        // may not hold that frame's change. The held events stay in the
        // log for the next pull, which lifts the fence. It starts after
        // this one ends (a pull() call now would return this pull), unless
        // another pull has started by then.
        this.pullHold = null;
        const started = this.pullStarts;
        this.later(0, () => {
          if (this.pullStarts === started && !this.suspended) void this.pull();
        });
      }
      this.pullFailureCount = 0;
      this.lastSucceededPullStart = Math.max(this.lastSucceededPullStart, pullStart);
      if (startedFromZero) {
        this.recoveryGeneration += 1;
      }
      this.markSynced();
    } catch (err) {
      // Settle any in-flight page apply before acting on the error —
      // the 410 path below wipes the replica, and an apply landing
      // after the wipe would resurrect stale rows and advance the
      // cursor under the recursive re-pull. Failures are already
      // handled batch-locally; only settlement matters here.
      if (pendingApply) await pendingApply.catch(() => {});
      // Swallow network + transient errors so the poll/reconnect loop
      // keeps trying — but on 429 bump the backoff counter so the next
      // reconnect waits noticeably longer. Without this, a rate-limited
      // pull triggers onclose → scheduleReconnect → pull → 429 in a
      // tight loop that the server reads as abuse.
      const status = (err as { status?: number })?.status;
      if (status === 429) {
        // Push the next reconnect noticeably further out so a rate-
        // limited pull doesn't drive a tight 429 / reconnect / pull
        // / 429 loop the server reads as abuse. The +3 attempts skips
        // straight to a longer backoff window.
        this.transport?.bumpReconnect(3);
      }
      // 410 RESYNC_REQUIRED: cursor is from a previous server lifetime, or
      // it fell off the retention window. Drop local state + cursor and
      // re-pull from seq=0. The server replays all current entity rows as
      // seed events on startup so the fresh pull reconstructs state.
      //
      // Circuit breaker. The first resync in an episode snapshots
      // immediately (good UX: a cursor that genuinely fell off retention
      // recovers in one round trip). But a SECOND 410 with no successful
      // delta pull in between means re-snapshotting isn't converging —
      // the cursor we just minted from the snapshot is itself stale
      // (instance ping-pong, or a server that can't serve our delta). At
      // that point each snapshot is a full `select *` of every entity,
      // so we MUST back off instead of looping. The breaker only clears
      // on a successful delta pull (see the `!startedFromZero` reset
      // above) — NOT on the snapshot itself, which is what made this
      // loop unbounded and burned ~280GB of egress.
      if (status === 410) {
        const attempt = this.consecutive_410s;
        this.consecutive_410s += 1;
        if (attempt === 0) {
          // First resync of the episode — snapshot now. Bypass the queue
          // (we ARE the pull op holding the slot; the public pull()
          // would re-enqueue and share our own promise back → deadlock).
          // Discard this failed episode's held events first so the
          // nested pull opens (and owns) a fresh hold; the from-zero
          // snapshot it runs covers everything the buffer held.
          this.pullHold = null;
          await this.resetReplicaInner();
          await this.pullInner();
        } else {
          // Snapshotted once and still 410 → not converging. Back off
          // exponentially instead of re-snapshotting. Clears only when a
          // delta pull finally succeeds (cursor stabilised).
          const delayMs = Math.min(30_000, 1000 * 2 ** Math.min(attempt, 5));
          console.warn(
            `[pylon] persistent 410 RESYNC_REQUIRED (attempt ${attempt + 1}); backing off ${delayMs}ms`,
          );
          this.later(delayMs, () => {
            // Retry after the delay; a delta success resets the counter,
            // a repeat 410 extends the backoff (no snapshot). A
            // backgrounded engine pulls on foreground.
            if (!this.suspended) void this.pull();
          });
        }
      } else if (
        this.running &&
        (status === undefined || status >= 500 || status === 408 || status === 429)
      ) {
        // Transient pull failure (network drop, request timeout, 5xx, 408,
        // 429): schedule an exponential-backoff retry so a cold load or
        // catch-up pull doesn't leave `_synced === false` ("Fetching")
        // forever when the WebSocket happens to stay open.
        const attempt = this.pullFailureCount;
        this.pullFailureCount += 1;
        // A floor so `reconnectDelay: 0` cannot retry in a tight loop, and
        // up to 20% jitter so clients a server failed together spread out.
        const baseMs = Math.max(MIN_PULL_RETRY_MS, this.config.reconnectDelay ?? 1_000);
        let delayMs = Math.min(30_000, baseMs * 2 ** Math.min(attempt, 5));
        if (status === 429) delayMs = Math.max(delayMs, 4_000);
        this.schedulePullRetry(delayMs * (1 + Math.random() * 0.2));
      }
    } finally {
      // Pull failed (network error / 410 mid-fetch): DISCARD any still-held
      // live events rather than applying them. The cursor never reached the
      // held seqs, so the next pull re-fetches those events from the log;
      // applying them here would advance the cursor over the un-pulled gap
      // (the exact leapfrog the hold exists to prevent). Live events that
      // arrive before the next pull succeeds are not applied either
      // (`catchUpRequired`). On success the try already drained + nulled
      // the hold, so this is a no-op there — and the 410 recursion drained
      // or re-owned it before we got here.
      if (this.pullHold !== null) {
        this.pullHold = null;
        this.catchUpRequired = true;
      }
      this.lastFinishedPullStart = pullStart;
      this.setProgress({ pulling: false });
    }
  }

  /** Rows a reconcile fetches per entity, at most. */
  private static readonly RECONCILE_ROW_CAP = 20_000;
  /** The server's page maximum for replication reads (`?sync=1`). */
  private static readonly MAX_RECONCILE_PAGE_ROWS = 5_000;

  /** Rows the first page of a pull asks for. Later pages double. */
  private static readonly FIRST_PULL_PAGE_ROWS = 1000;
  /** The server's page maximum (MAX_PAGE_ROWS in routes/sync.rs). */
  private static readonly MAX_PULL_PAGE_ROWS = 10_000;

  /**
   * After a complete snapshot: delete server rows of `entities` that the
   * snapshot did not send. Local writes stay applied.
   * The deletes are tombstoned at the snapshot's seq, so an older event
   * cannot bring a row back.
   */
  private async sweepAfterSnapshot(
    entities: string[],
    seen: Map<string, Set<string>>,
    tombstoneSeq: number,
  ): Promise<void> {
    for (const entity of entities) {
      const ids = seen.get(entity);
      const removalIds: string[] = [];
      for (const id of this.store.reconcileIds(entity)) {
        if (ids?.has(id)) continue;
        removalIds.push(id);
      }
      if (removalIds.length > 0) {
        await this.enqueueReconcile(entity, [], removalIds, tombstoneSeq);
      }
    }
    this.markMatchedServer();
    this.snapshotEpoch = this.replicaEpoch;
  }

  /** Consecutive 410 RESYNC_REQUIRED responses since the last successful
   *  pull. Used by the circuit breaker in pull() to bound the retry
   *  storm against a misconfigured server. Resets to 0 on any pull
   *  that doesn't throw a 410. */
  private consecutive_410s = 0;

  /** Consecutive TRANSIENT push failures (offline / 5xx / 429 / 401)
   *  since the last server response. Drives the exponential backoff on
   *  the retry of a transient-failed push so an offline tab doesn't
   *  hot-loop. Reset to 0 the moment the server returns any response. */
  private pushFailureCount = 0;

  /** Consecutive transient pull failures (network / timeout / 5xx / 429)
   *  since the last successful pull. Drives exponential backoff for
   *  `pullRetryTimer`. */
  private pullFailureCount = 0;
  private pullRetryTimer: ReturnType<typeof setTimeout> | null = null;
  /** In-flight HTTP AbortControllers owned by this engine; aborted on
   *  `stop()` and on per-request timeout (`requestTimeoutMs`). */
  private activeFetches = new Set<AbortController>();

  /** Set by pullInner whenever the just-completed pull started with
   *  `cursor.last_seq === 0` (cold load OR post-reset). The WS
   *  onConnected hook reads this to skip the reconcile() that would
   *  otherwise fire immediately after the bootstrap pull — the
   *  snapshot path of pull already returned every row visible under
   *  current policy, so per-entity reconcile fetches right after are
   *  pure waste (~300ms on the critical path). One-shot: the flag is
   *  cleared on read so a subsequent reconnect-after-disconnect still
   *  runs reconcile normally. */
  private lastPullStartedFromZero = false;
  /** When the replica last matched the server: a complete snapshot
   *  (local rows it did not hold deleted) or a full reconcile. 0 = never
   *  this run. */
  private matchedServerAt = 0;
  /** The replica epoch a complete snapshot filled. An entity with no
   *  rows in it is empty on the server too. */
  private snapshotEpoch = -1;

  /** Whether an automatic sweep (connect, visibility) should run. */
  /** The connection dropped (or this run started from a cached replica)
   *  since the replica last matched the server. */
  private offlineSinceMatch = false;
  /** A snapshot replaced cached rows without saying which entities it
   *  covers, so rows deleted on the server may still be here. */
  private sweepNeeded = false;

  /**
   * Whether an automatic sweep (connect, visibility) should run: after a
   * snapshot that could not sweep its own deletes, or when the app was
   * offline since the replica last matched the server and the last match
   * is `autoReconcileIntervalMs` old. Never right after a complete
   * snapshot, and not merely because the app came to the foreground.
   */
  private autoReconcileDue(): boolean {
    if (this.sweepNeeded) return true;
    if (!this.offlineSinceMatch) return false;
    const interval = this.config.autoReconcileIntervalMs ?? 300_000;
    return this.matchedServerAt === 0 || Date.now() - this.matchedServerAt >= interval;
  }

  /** The replica matches the server now. */
  private markMatchedServer(): void {
    this.matchedServerAt = Date.now();
    this.offlineSinceMatch = false;
    this.sweepNeeded = false;
  }

  /** When the last full `reconcile()` finished (a scoped one does not
   *  count: it covers only its entities). Used to debounce —
   *  reconcile runs on connect, WS reconnect, AND visibility-change, so
   *  a quick tab-flick after a normal reconnect shouldn't refetch every
   *  entity twice within seconds. Configurable via `reconcileMinIntervalMs`. */
  private lastReconcileAt = 0;

  /** Entities the app has subscribed to via `useQuery` / `useQueryOne`,
   *  even ones the local replica has zero rows for. The reconcile
   *  safety net defaults to `store.entityNames()` — entities with at
   *  least one local row — so a server row in a NEVER-cached entity (a
   *  row created on another surface, or a freshly-added entity) stayed
   *  invisible until a full snapshot / cache clear: `useQuery` reads
   *  the local store and a delta `pull()` can't recover a row created
   *  before the cursor. Tracking observed entities lets the no-arg
   *  reconcile sweep them too. See `observeEntity`. */
  private observedEntities = new Set<string>();

  /** Per-entity count of CONSECUTIVE 403s seen during reconcile, reset on
   *  any successful fetch. A single 403 can be transient (a bearer caught
   *  mid-refresh, a momentary policy blip) and must NOT wipe the local cache;
   *  we only drop an entity's rows after two in a row. See `reconcile`. */
  private reconcile403Streak = new Map<string, number>();

  /**
   * Reconcile the local replica against server truth.
   *
   * For each entity that has at least one local row, fetch the
   * authoritative row set from `/api/entities/<entity>` (already
   * policy-filtered) and apply the diff:
   *
   * - Local rows whose id is missing from the server set → removed.
   * - Server rows whose JSON differs from local → overwritten.
   * - Server rows the local replica doesn't have → inserted.
   *
   * This is the safety net the WS / pull path can't provide on its own:
   *
   *   - Deletes made by other surfaces (Mac SDK, server-side actions,
   *     admin tools) while this client was offline can fall off the
   *     in-memory ChangeLog before this client reconnects. The pull
   *     then returns an empty diff and the local phantom rows persist
   *     forever. Reconcile catches them.
   *
   *   - Mutations broadcast on a sibling Fly machine (multi-instance
   *     deploys, autoscaled apps) never reach this WS. Reconcile is
   *     the only mechanism that observes them.
   *
   *   - Events broadcast in the brief window between a pull completing
   *     and the WS opening get dropped because the WS has no replay-
   *     on-connect; reconcile makes those eventually-consistent.
   *
   * Debounced via `lastReconcileAt` so a flurry of triggers
   * (reconnect + visibility-change firing back-to-back) coalesces to
   * one network round per entity.
   *
   * Pass an explicit entity list to scope the reconcile (callers like
   * `db.useQueryOne` that know what they care about). When called with
   * no arg, every entity with local rows OR observed via `useQuery`
   * (see `observeEntity`) is checked.
   */
  /**
   * Register interest in an entity — called by `useQuery` /
   * `useQueryOne` on mount. Two effects:
   *
   *   1. Adds the entity to the reconcile sweep so the safety net
   *      covers it even with zero local rows (see `observedEntities`).
   *   2. The FIRST time an entity is observed while the replica is
   *      hydrated and that entity is locally empty, fires a one-shot
   *      scoped reconcile so a server row this client never cached
   *      appears on page-open — instead of waiting for the next
   *      reconnect / visibility-change trigger. Bounded: at most once
   *      per entity per engine (the `observedEntities` guard).
   *
   * Genuinely-empty entities just pay one cheap policy-filtered fetch;
   * entities where the client missed an insert get the row back.
   */
  observeEntity(entity: string): void {
    if (this.observedEntities.has(entity)) return;
    this.observedEntities.add(entity);
    if (!this.isMultiTabLeader) {
      // Follower: only the leader talks to the network. Forward the
      // interest so the LEADER adds this entity to its reconcile sweep
      // and fetches any server row we never cached — then converge via
      // the `reconciled` broadcast. Without the forward, a follower's
      // useQuery on a never-cached entity renders empty forever (the
      // leader never sweeps an entity it has no local rows for and was
      // never told a peer cares about).
      this.broadcastToTabs({ type: "entity-observe", entity });
      return;
    }
    if (this.isHydrated() && this.store.list(entity).length === 0 && this.emptyMayBeStale()) {
      // Scoped reconcile bypasses the no-arg debounce and reuses the
      // session-flip / cursor-drift guards in reconcileInner.
      void this.reconcile([entity]);
    }
  }

  /** Whether an entity with no local rows may still have rows on the
   *  server that no pull will deliver. Not when a snapshot is coming (the
   *  cursor is 0 and no pull has completed since the last reset) or one
   *  already filled this replica: a snapshot sends every visible row. */
  private emptyMayBeStale(): boolean {
    const snapshotComing = this.cursor.last_seq === 0 && !this._synced;
    return !snapshotComing && this.snapshotEpoch !== this.replicaEpoch;
  }

  /**
   * Compare `entities` with the server, like `reconcile(entities)`, and
   * resolve once the result is known: `true` when every entity's fetch
   * succeeded, read every row (no row cap), and its rows are in this tab's
   * replica. `false` when a fetch failed or stopped at the row cap, on
   * `stop()`, and when the replica is reset during the call. In a follower
   * tab the leader fetches; the promise waits up to 60 seconds for its
   * answer. Waits for a startup in progress.
   */
  async reconcileAndWait(entities: string[]): Promise<boolean> {
    await this.starting?.catch(() => {});
    if (!this.running) return false;
    if (entities.length === 0) return true;
    return this.reconcileForSync(entities);
  }

  async reconcile(entities?: string[]): Promise<void> {
    if (!this.isMultiTabLeader && entities && entities.length > 0) {
      // Only the leader fetches. It reconciles these, retrying a failed
      // fetch, and sends the fetched rows back (`reconciled-full`). This
      // tab keeps the request until that answer arrives, and sends it
      // again to the next leader if this leader closes first. The promise
      // does not wait for the answer.
      const request = newRequestId();
      this.reconcileRequests.set(request, new Set(entities));
      this.broadcastToTabs({ type: "reconcile-request", entities: [...entities], request });
      return;
    }
    return this.reconcileAndRetrySkips(entities, false);
  }

  /** This tab's reconcile requests that are not answered yet, as request
   *  id to the entities still waiting. A request stays here until a leader
   *  answers it, also when this tab is the leader that answers it. */
  private reconcileRequests = new Map<string, Set<string>>();

  /** Leader path: follower requests whose fetch is running, and the last
   *  ones this tab answered, by `reconcileRequestKey`. A request that
   *  arrives again (a tab sends its open requests after an election) is
   *  not fetched again. */
  private reconcileRequestsInFlight = new Set<string>();
  private answeredReconcileRequests = new Set<string>();
  private static readonly ANSWERED_RECONCILE_REQUESTS_MAX = 1000;

  private markReconcileRequestsAnswered(entity: string, requests: readonly string[]): void {
    for (const request of requests) {
      const key = reconcileRequestKey(entity, request);
      this.answeredReconcileRequests.delete(key);
      this.answeredReconcileRequests.add(key);
    }
    while (this.answeredReconcileRequests.size > SyncEngine.ANSWERED_RECONCILE_REQUESTS_MAX) {
      this.answeredReconcileRequests.delete(this.answeredReconcileRequests.values().next().value!);
    }
  }

  /** Leader path: tell the tabs the owner given to writes they forwarded
   *  with no owner, so a tab can retry its write after a failure. */
  private sendForwardedOwners(owners: [string, string | null][]): void {
    if (owners.length > 0) this.broadcastToTabs({ type: "mutations-owned", owners });
  }

  /** Follower path: this tab's `syncNow()` calls that no leader answered
   *  yet, as request id to the call's resolve function and its timer. */
  private syncRequests = new Map<
    string,
    { resolve: (ok: boolean) => void; timer: ReturnType<typeof setTimeout> | null }
  >();
  /** How long a leader has to accept a `sync-request`. A leader that runs
   *  an older client does not know the message. */
  private static readonly SYNC_ACCEPT_TIMEOUT_MS = 5_000;
  /** How long a leader that accepted a `sync-request` has to answer it. */
  private static readonly SYNC_ANSWER_TIMEOUT_MS = 60_000;
  /** Counts this tab's promotions to leader. A `sync-answer` goes out only
   *  in the term the request arrived in. */
  private leaderTerm = 0;
  /** How long a follower's `syncNow()` waits for the reconcile after the
   *  leader's answer. The leader retries a failing fetch without end. */
  private static readonly SYNC_RECONCILE_TIMEOUT_MS = 60_000;
  /** Follower path: reconcile requests a `syncNow()` call waits for, as
   *  request id to the call's resolve function, whether a fetch failed or
   *  stopped at the row cap, and its deadline. */
  private reconcileWaiters = new Map<
    string,
    { resolve: (ok: boolean) => void; failed: boolean; timer: ReturnType<typeof setTimeout> }
  >();

  /** Resolve the `syncNow()` request `request` false after `ms`. */
  private armSyncRequestTimer(request: string, ms: number): void {
    const waiting = this.syncRequests.get(request);
    if (!waiting) return;
    if (waiting.timer !== null) clearTimeout(waiting.timer);
    waiting.timer = setTimeout(() => {
      if (this.syncRequests.get(request) !== waiting) return;
      this.dropSyncRequest(request);
      waiting.resolve(false);
    }, ms);
  }

  private dropSyncRequest(request: string): void {
    const waiting = this.syncRequests.get(request);
    if (waiting?.timer) clearTimeout(waiting.timer);
    this.syncRequests.delete(request);
  }

  /** Send this tab's open `syncNow()` requests to the leader, and give it
   *  the accept time again. */
  private forwardSyncRequests(): void {
    for (const request of this.syncRequests.keys()) {
      this.armSyncRequestTimer(request, SyncEngine.SYNC_ACCEPT_TIMEOUT_MS);
      this.broadcastToTabs({ type: "sync-request", request });
    }
  }

  /** This tab became the leader: it runs the `syncNow()` calls it sent to
   *  the previous leader. A tab that lost the lead again sends them to the
   *  new leader. */
  private takeOwnSyncRequests(): void {
    if (this.syncRequests.size === 0) return;
    if (!this.isMultiTabLeader) {
      this.forwardSyncRequests();
      return;
    }
    // Each call keeps its deadline until this sync ends.
    const requests = [...this.syncRequests.keys()];
    void this.syncNowAsLeader().then((ok) => {
      for (const request of requests) {
        const entry = this.syncRequests.get(request);
        if (!entry) continue;
        this.dropSyncRequest(request);
        entry.resolve(ok);
      }
    });
  }

  /** Give each open `syncNow()` request `ms` from now. */
  private armSyncRequestTimers(ms: number): void {
    for (const request of this.syncRequests.keys()) this.armSyncRequestTimer(request, ms);
  }

  /** `stop()`: no leader will answer this tab's `syncNow()` calls. */
  private failSyncRequests(): void {
    const waiting = [...this.syncRequests.keys()].map((request) => {
      const entry = this.syncRequests.get(request)!;
      this.dropSyncRequest(request);
      return entry.resolve;
    });
    for (const resolve of waiting) resolve(false);
    this.failReconcileWaiters();
  }

  /** Reconcile `entities` for `syncNow()` and `reconcileAndWait()`, and
   *  resolve whether every fetch succeeded once the rows are applied in
   *  this tab. */
  private async reconcileForSync(entities: string[]): Promise<boolean> {
    if (this.isMultiTabLeader) {
      const { skipped, failed, truncated } = await this.reconcileReportingSkips(entities, true);
      return skipped.length === 0 && failed.length === 0 && truncated.length === 0;
    }
    const request = newRequestId();
    return new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => this.failReconcileWaiters([request]), SyncEngine.SYNC_RECONCILE_TIMEOUT_MS);
      this.reconcileWaiters.set(request, { resolve, failed: false, timer });
      this.reconcileRequests.set(request, new Set(entities));
      this.broadcastToTabs({ type: "reconcile-request", entities, request });
    });
  }

  /** Resolve the `syncNow()` reconcile waits `requests` (all when not
   *  given) false, and drop their requests. */
  private failReconcileWaiters(requests: Iterable<string> = [...this.reconcileWaiters.keys()]): void {
    for (const request of requests) {
      const waiter = this.reconcileWaiters.get(request);
      if (!waiter) continue;
      this.reconcileWaiters.delete(request);
      this.reconcileRequests.delete(request);
      clearTimeout(waiter.timer);
      waiter.resolve(false);
    }
  }

  /** This tab became the leader: it reconciles the entities it asked the
   *  previous leader for itself. The requests stay open until that
   *  reconcile answers them, so a tab that loses the lead first sends them
   *  to the next leader. */
  private takeOwnReconcileRequests(): void {
    for (const [request, entities] of this.reconcileRequests) {
      this.queuePendingReconcile([...entities], request);
    }
  }

  /** Send this tab's open reconcile requests to the leader. */
  private forwardReconcileRequests(): void {
    for (const [request, entities] of this.reconcileRequests) {
      this.broadcastToTabs({ type: "reconcile-request", entities: [...entities], request });
    }
  }

  /** `requests` got their answer for `entity`. `incomplete`: the fetch
   *  failed in a way a retry would repeat, or stopped at the row cap. */
  private completeReconcileRequests(
    entity: string,
    requests: readonly string[],
    incomplete = false,
  ): void {
    for (const request of requests) {
      const entities = this.reconcileRequests.get(request);
      if (!entities) continue;
      entities.delete(entity);
      const waiter = this.reconcileWaiters.get(request);
      if (waiter && incomplete) waiter.failed = true;
      if (entities.size > 0) continue;
      this.reconcileRequests.delete(request);
      if (!waiter) continue;
      this.reconcileWaiters.delete(request);
      clearTimeout(waiter.timer);
      // The rows of the answer are applied through the apply queue.
      void this.chainApply(async () => {}).then(() => waiter.resolve(!waiter.failed));
    }
  }

  /** `force`: a full sweep runs even within `reconcileMinIntervalMs` of
   *  the last one. */
  private async reconcileAndRetrySkips(entities: string[] | undefined, force: boolean): Promise<void> {
    const epoch = this.pendingReconcileEpoch;
    const { done, skipped, failed, startedAt } = await this.reconcileReportingSkips(entities, force);
    // stop() or resetReplica() ran meanwhile: leave pending work alone.
    if (epoch !== this.pendingReconcileEpoch) return;
    // An entity skipped because its fetch failed or raced a newer change
    // stays pending until a reconcile of it completes. Otherwise a row that
    // became readable while this replica was away (a share, a new folder)
    // stays missing until the next focus or reconnect.
    // Clear only requests this pass covers: one made after it started (a
    // hint during the fetch) may name rows its response does not hold.
    // A permanent failure clears them too: a retry would fail again.
    // An entity a follower asked for stays pending: only the pending
    // reconcile sends the fetched rows to the tabs.
    for (const e of [...done, ...failed]) {
      const pending = this.pendingReconcile.get(e);
      if (pending !== undefined && pending.seq <= startedAt && pending.requests.length === 0) {
        this.pendingReconcile.delete(e);
      }
    }
    if (skipped.length > 0) this.queuePendingReconcile(skipped);
  }

  /** Entities to reconcile that have not reconciled yet: named by a server
   *  hint (`sync-reconcile`), or skipped by an earlier reconcile. */
  private pendingReconcile = new Map<string, PendingReconcile>();
  /** Numbers each pending request, so a pass clears only older ones. */
  private pendingReconcileSeq = 0;
  private pendingReconcileTimer: ReturnType<typeof setTimeout> | null = null;
  /** A flush is in the operation queue or running. */
  private pendingReconcileQueued = false;
  /** Bumped by stop() and resetReplica(): pending work queued before it
   *  does not run. */
  private pendingReconcileEpoch = 0;
  private lastPendingReconcileAt = Number.NEGATIVE_INFINITY;
  /** Hints that arrive this close together share one reconcile. */
  private static readonly PENDING_RECONCILE_DEBOUNCE_MS = 100;
  /** At most one hinted reconcile per this interval. */
  private static readonly PENDING_RECONCILE_MIN_INTERVAL_MS = 1_000;
  /** Backoff for entities whose fetch failed: doubling from the base,
   *  capped. */
  private static readonly PENDING_RECONCILE_RETRY_BASE_MS = 250;
  /** Five minutes. A hinted reconcile must land (no other event tells this
   *  replica that a share changed), so retries never stop; they slow down.
   *  With the old cap of 10 s, a tab asked a server that kept failing every
   *  10 s for as long as it was open. */
  private static readonly PENDING_RECONCILE_RETRY_MAX_MS = 300_000;

  /**
   * Keep `entities` pending until a reconcile of them completes. Used for
   * server hints (`sync-reconcile`: a share, an unshare, a folder
   * membership changed which rows this user may read, and no other event
   * will tell this replica) and for entities an earlier reconcile skipped.
   * Requests are merged, run at most once a second, and an entity whose
   * fetch failed is retried with backoff until it lands or the engine
   * stops. Each entity has its own backoff, doubling up to
   * PENDING_RECONCILE_RETRY_MAX_MS; a new request for an entity in backoff
   * keeps its due time.
   */
  private queuePendingReconcile(entities: string[], request?: string): void {
    const dueAt = monotonicMs() + SyncEngine.PENDING_RECONCILE_DEBOUNCE_MS;
    for (const e of entities) {
      const current = this.pendingReconcile.get(e);
      const requests = current?.requests ?? [];
      // An entity already pending keeps its due time: hints that keep
      // coming do not hold it back, and one in backoff stays in it.
      this.pendingReconcile.set(e, {
        seq: ++this.pendingReconcileSeq,
        attempts: current?.attempts ?? 0,
        dueAt: current === undefined ? dueAt : current.dueAt,
        requests: request === undefined || requests.includes(request) ? requests : [...requests, request],
      });
    }
    this.schedulePendingReconcile();
  }

  /** Set the timer for the earliest due entity. A flush in the queue sets
   *  it when it ends. */
  private schedulePendingReconcile(): void {
    if (!this.running || this.suspended || this.pendingReconcileQueued) return;
    if (this.pendingReconcileTimer !== null) {
      clearTimeout(this.pendingReconcileTimer);
      this.pendingReconcileTimer = null;
    }
    if (this.pendingReconcile.size === 0) return;
    const earliest = Math.min(...[...this.pendingReconcile.values()].map((p) => p.dueAt));
    const now = monotonicMs();
    // Rounded up: a timer that fires before the due time finds nothing due.
    const wait = Math.ceil(
      Math.max(earliest - now, this.lastPendingReconcileAt + SyncEngine.PENDING_RECONCILE_MIN_INTERVAL_MS - now, 0),
    );
    this.pendingReconcileTimer = setTimeout(() => {
      this.pendingReconcileTimer = null;
      void this.flushPendingReconcile();
    }, wait);
  }

  /** The wait before retry `attempts` of an entity whose fetch failed. */
  private static pendingReconcileBackoffMs(attempts: number): number {
    return Math.min(
      // The exponent is capped so the product stays a finite number.
      SyncEngine.PENDING_RECONCILE_RETRY_BASE_MS * 2 ** Math.min(attempts - 1, 30),
      SyncEngine.PENDING_RECONCILE_RETRY_MAX_MS,
    );
  }

  private async flushPendingReconcile(): Promise<void> {
    // In the background the pending entities wait for `enterForeground`.
    if (!this.running || this.suspended || this.pendingReconcile.size === 0) return;
    // One flush waits in the queue at a time. It takes the entities due
    // when it starts; the others wait for their own due time.
    if (this.pendingReconcileQueued) return;
    const epoch = this.pendingReconcileEpoch;
    this.pendingReconcileQueued = true;
    // The entities stay pending until this runs, so a reconcile that runs
    // first and clears one (a success, or a failure that would repeat)
    // removes it from this one.
    let taken = new Map<string, PendingReconcile>();
    let skipped: string[];
    const inFlight: string[] = [];
    try {
      // Queued like any reconcile, and dropped if stop() or resetReplica()
      // ran while it waited.
      const result = await this.opQueue.enqueue(`reconcile-pending:${epoch}:${Date.now()}`, async () => {
        if (epoch !== this.pendingReconcileEpoch || !this.running) return null;
        // The app went to the background while this waited: the entities
        // wait for `enterForeground`.
        if (this.suspended) return null;
        const now = monotonicMs();
        for (const [e, p] of this.pendingReconcile) {
          if (p.dueAt <= now) taken.set(e, p);
        }
        for (const e of taken.keys()) this.pendingReconcile.delete(e);
        if (taken.size === 0) return null;
        // Only a flush that fetches counts toward the once-a-second spacing.
        this.lastPendingReconcileAt = now;
        const requests = new Map<string, string[]>();
        for (const [e, p] of taken) {
          if (p.requests.length > 0) requests.set(e, p.requests);
          for (const request of p.requests) inFlight.push(reconcileRequestKey(e, request));
        }
        for (const key of inFlight) this.reconcileRequestsInFlight.add(key);
        return this.reconcileInner([...taken.keys()], requests);
      });
      skipped = result === null ? [] : result.skipped;
    } catch {
      skipped = [...taken.keys()];
    } finally {
      for (const key of inFlight) this.reconcileRequestsInFlight.delete(key);
      if (epoch === this.pendingReconcileEpoch) this.pendingReconcileQueued = false;
    }
    if (epoch !== this.pendingReconcileEpoch) return;
    // A failed entity waits for its backoff. A request for it made during
    // the fetch keeps its number and takes the backoff too: the server
    // failed it either way.
    const now = monotonicMs();
    for (const e of skipped) {
      const attempts = (taken.get(e)?.attempts ?? 0) + 1;
      const dueAt = now + SyncEngine.pendingReconcileBackoffMs(attempts);
      const newer = this.pendingReconcile.get(e);
      const requests = [...new Set([...(taken.get(e)?.requests ?? []), ...(newer?.requests ?? [])])];
      this.pendingReconcile.set(e, { seq: newer?.seq ?? ++this.pendingReconcileSeq, attempts, dueAt, requests });
    }
    this.schedulePendingReconcile();
  }

  /** Drop pending reconciles, including queued ones (stop, replica reset). */
  private cancelPendingReconcile(): void {
    this.pendingReconcileEpoch += 1;
    this.pendingReconcileQueued = false;
    if (this.pendingReconcileTimer !== null) {
      clearTimeout(this.pendingReconcileTimer);
      this.pendingReconcileTimer = null;
    }
    this.pendingReconcile.clear();
  }

  /** `reconcile`, resolving with the entities it reconciled and the ones
   *  it skipped (the fetch failed, or the cursor moved during it). */
  private async reconcileReportingSkips(entities?: string[], force = false): Promise<ReconcileOutcome> {
    const minIntervalMs = this.config.reconcileMinIntervalMs ?? 2_000;
    const now = Date.now();
    if (entities === undefined && !force && now - this.lastReconcileAt < minIntervalMs) {
      return { done: [], skipped: [], failed: [], truncated: [], startedAt: this.pendingReconcileSeq };
    }
    // Reconcile waits behind any in-flight pull / refresh / push so it
    // can't apply rows captured under a stale session.
    if (entities === undefined) {
      // Full sweeps coalesce via the queue's keyed dedupe — callers in
      // the same window share one fetch per entity.
      return this.opQueue.enqueue("reconcile", async () => {
        try {
          return await this.reconcileInner();
        } finally {
          this.lastReconcileAt = Date.now();
        }
      });
    }
    // Scoped reconciles batch by entity: every call made before the
    // batch starts running adds its entities to the batch, and all of
    // them are fetched in parallel. A call made after the batch started
    // opens a new batch, so no requested entity is dropped.
    const open = this.scopedReconcileBatch;
    if (open) {
      for (const e of entities) open.entities.add(e);
      return open.promise;
    }
    const batch: { entities: Set<string>; promise: Promise<ReconcileOutcome> } = {
      entities: new Set(entities),
      promise: Promise.resolve({ done: [], skipped: [], failed: [], truncated: [], startedAt: this.pendingReconcileSeq }),
    };
    this.scopedReconcileBatch = batch;
    this.scopedReconcileSeq += 1;
    batch.promise = this.opQueue.enqueue(
      `reconcile-scoped:${this.scopedReconcileSeq}`,
      async () => {
        if (this.scopedReconcileBatch === batch) this.scopedReconcileBatch = null;
        return this.reconcileInner([...batch.entities]);
      },
    );
    return batch.promise;
  }

  /** One per reconcile fetch in flight: the ids of the entity's rows that a
   *  change event wrote since the fetch started. The fetched rows may be
   *  older than those events, so the reconcile leaves these rows alone. */
  private reconcileWatches = new Set<{ entity: string; touched: Set<string> }>();

  /** Record a row that something newer than a running fetch just wrote or
   *  removed: a change event, a revocation. */
  private noteReconcileTouched(entity: string, rowId: string): void {
    for (const watch of this.reconcileWatches) {
      if (watch.entity === entity) watch.touched.add(rowId);
    }
  }

  /** Scoped reconcile batch that has not started running yet. */
  private scopedReconcileBatch: {
    entities: Set<string>;
    promise: Promise<ReconcileOutcome>;
  } | null = null;
  private scopedReconcileSeq = 0;

  /** `requests`: for an entity that follower tabs asked for, the request
   *  ids. Its fetched rows go to the tabs as a `reconciled-full` message. */
  private async reconcileInner(
    entities?: string[],
    requests?: ReadonlyMap<string, string[]>,
  ): Promise<ReconcileOutcome> {
    const startedAt = this.pendingReconcileSeq;
    // Same reasoning as pullInner: the leader reconciles, broadcasts
    // results, and follower replicas converge via the channel.
    if (!this.isMultiTabLeader) return { done: [], skipped: [], failed: [], truncated: [], startedAt };
    // Sweep entities with local rows PLUS entities the app has observed
    // via useQuery (even when empty locally). Without the observed set,
    // a server row in a never-cached entity is never reconciled and
    // stays invisible until a full snapshot.
    const names =
      entities ??
      [...new Set([...this.store.entityNames(), ...this.observedEntities])];
    if (names.length === 0) return { done: [], skipped: [], failed: [], truncated: [], startedAt };
    const skipped: string[] = [];
    const failed: string[] = [];
    const done: string[] = [];
    const truncated: string[] = [];
    // Tombstone seq for any local row the server doesn't return. Using
    // the current cursor means future inserts (which have higher seqs)
    // bypass the tombstone — re-creation server-side still propagates.
    const tombstoneSeq = this.cursor.last_seq;
    const reconcileEntity = async (entity: string, touched: Set<string>): Promise<void> => {
      const sessionBeforeFetch = this.session.signature();
      const epochBeforeFetch = this.replicaEpoch;
      let serverRows: Row[];
      let fetchTruncated: boolean;
      try {
        const fetched = await this.fetchEntityRows(entity);
        serverRows = fetched.rows;
        fetchTruncated = fetched.truncated;
      } catch (err) {
        // Network errors are expected (offline, transient 5xx). Skip
        // this entity; the next reconcile trigger will retry.
        const status = (err as { status?: number })?.status;
        // The answer is for the session or replica from before: reported
        // as skipped, like a fetch that succeeded across the change, so the
        // entity (and any request for it) is fetched again now.
        if (this.replicaEpoch !== epochBeforeFetch || this.session.signature() !== sessionBeforeFetch) {
          skipped.push(entity);
          return;
        }
        if (status === 404) {
          // Entity removed from the manifest — definitive. Drop its rows.
          this.reconcile403Streak.delete(entity);
          await this.dropEntity(entity, tombstoneSeq, touched, requests?.get(entity));
          done.push(entity);
          return;
        }
        if (status === 403) {
          // A 403 can be TRANSIENT — a bearer caught mid-refresh, a tenant
          // flip that raced the fetch, or a momentary server-side policy
          // blip. Nuking every local row on the first one makes the data
          // flash away and reappear next reconcile (the "rows vanish on
          // load" bug, on the error path this time). Two gates before we
          // drop:
          //   1. If the session flipped during the fetch, the 403 reflects
          //      the OLD context — never drop; the next reconcile under the
          //      new session decides (mirrors the success-path guard below).
          if (this.session.signature() !== sessionBeforeFetch) {
            return;
          }
          //   2. Otherwise require TWO consecutive 403s for this entity, so
          //      a one-off blip can't wipe the cache. A successful fetch
          //      (below) resets the streak.
          const streak = (this.reconcile403Streak.get(entity) ?? 0) + 1;
          if (streak < 2) {
            this.reconcile403Streak.set(entity, streak);
            skipped.push(entity);
            return;
          }
          this.reconcile403Streak.delete(entity);
          await this.dropEntity(entity, tombstoneSeq, touched, requests?.get(entity));
          done.push(entity);
          return;
        }
        // Not reconciled (offline, 408, 429, a 5xx): reported, so a server
        // hint stays pending and retries. Another failure would fail again.
        if (isRetryableFetchError(err)) {
          skipped.push(entity);
        } else {
          failed.push(entity);
          this.answerFailedReconcile(entity, requests?.get(entity));
        }
        return;
      }
      // Successful fetch — the entity is readable, so any prior 403 streak
      // is broken (even if the session check below skips the apply).
      this.reconcile403Streak.delete(entity);
      if (this.session.signature() !== sessionBeforeFetch) {
        // Session changed (token flipped, tenant switched, user
        // signed out → in, etc.). The rows we fetched reflect the
        // OLD session's policy view; applying them now would
        // tombstone rows visible under the NEW session. Reported as
        // skipped, so a requested entity is fetched again.
        skipped.push(entity);
        return;
      }
      const applied = await this.applyEntityReconcile(
        entity,
        serverRows,
        tombstoneSeq,
        fetchTruncated,
        touched,
        // Checked when the apply runs: either can change while the apply
        // waits behind queued change events.
        // A replica reset during the fetch wiped the rows this fetch
        // would be compared with; the pull after the reset refills them.
        () => this.session.signature() === sessionBeforeFetch && this.replicaEpoch === epochBeforeFetch,
        requests?.get(entity),
      );
      // Not applied: reported as skipped, like a session change found
      // when the fetch ends, so a requested entity is fetched again.
      if (applied) done.push(entity);
      else skipped.push(entity);
      if (applied && fetchTruncated) truncated.push(entity);
    };
    // Fan out the per-entity fetches in parallel. Bootstrap reconcile
    // used to serialize 5 entities × ~60ms each → 300ms of dead time
    // on the critical path before channels render. Each entity has its
    // own watch and its own session check, so the fan-out weakens neither.
    await Promise.all(
      names.map(async (entity) => {
        // Two things can change while the paginated fetch is in flight:
        //
        //   1. Change events arrive (WS, pull, another tab). A fetched row
        //      may be older than the event that wrote it, and a row the
        //      event inserted may be missing from the fetch. The watch
        //      records the ids those events wrote, and the apply leaves
        //      those rows alone (see applyEntityReconcile). The rest of the
        //      fetch still applies, so an entity that changes all the time
        //      (an append-only log) reconciles in one fetch.
        //
        //   2. Session flips: the resolved tenant/user changed while
        //      the fetch was in flight (e.g., the app called
        //      /api/auth/select-org just after we issued the fetch).
        //      The server filtered the response under the OLD tenant
        //      context, so applying the result would tombstone rows
        //      that ARE visible under the NEW tenant. This is the
        //      "dashboard flashes data away on first load" bug — the
        //      engine starts before the app calls selectOrg, fetches
        //      under tenant=null, returns 0 rows, then the apply pass
        //      nukes every locally-cached row. Skip the apply when
        //      the session signature changed; the next reconcile
        //      (triggered by session-changed envelope) will re-fetch
        //      under the new context.
        const watch = { entity, touched: new Set<string>() };
        this.reconcileWatches.add(watch);
        try {
          await reconcileEntity(entity, watch.touched);
        } finally {
          this.reconcileWatches.delete(watch);
        }
      }),
    );
    // A full sweep that reconciled every entity matched the replica to the
    // server (see autoReconcileDue).
    if (entities === undefined && skipped.length === 0 && failed.length === 0) this.markMatchedServer();
    return { done, skipped, failed, truncated, startedAt };
  }

  /** Fetch every row for an entity. Uses cursor pagination so big tables
   *  don't blow past server-side limits; loops until `has_more` is false
   *  or a safety cap is hit. Returns `truncated: true` when the cap was hit
   *  with rows STILL on the server — the fetched set is then INCOMPLETE and
   *  the caller must not infer deletions from it (see applyEntityReconcile). */
  private async fetchEntityRows(
    entity: string,
  ): Promise<{ rows: Row[]; truncated: boolean }> {
    const out: Row[] = [];
    let cursor: string | null = null;
    // At most RECONCILE_ROW_CAP rows in 20 pages. A `sync:true` entity larger than this
    // should switch to `sync: false` + search/by-id (see useInfiniteQuery).
    // Pages start at 1000 rows and double up to the server's replication
    // maximum: each page costs a round trip, so a 7k-row entity takes 3
    // requests instead of 8.
    // The page cap bounds requests when pages come back short (a sparse
    // policy can leave few visible rows per page).
    let limit = 1000;
    for (let page = 0; page < 20 && out.length < SyncEngine.RECONCILE_ROW_CAP; page++) {
      // `sync=1` marks this as a REPLICATION fetch, which is what makes an
      // entity's `sync` scope apply. Without it the server treats the request
      // as an ordinary app read and returns unscoped rows — correct for a
      // direct read, wrong here, since these rows land in the replica.
      const qs: string = cursor
        ? `?limit=${limit}&sync=1&after=${encodeURIComponent(cursor)}`
        : `?limit=${limit}&sync=1`;
      const resp: {
        data: Row[];
        next_cursor: string | null;
        has_more: boolean;
      } = await this.request("GET", `/api/entities/${entity}/cursor${qs}`);
      for (const row of resp.data) out.push(row);
      if (!resp.has_more || !resp.next_cursor) {
        return { rows: out, truncated: false };
      }
      cursor = resp.next_cursor;
      if (resp.data.length >= limit) {
        limit = Math.min(limit * 2, SyncEngine.MAX_RECONCILE_PAGE_ROWS);
      }
    }
    // Exhausted the page cap while the server still had more rows: the set
    // is incomplete. Surface it so reconcile upserts-only instead of
    // deleting every row past the cap.
    return { rows: out, truncated: true };
  }

  /**
   * Apply one entity's fetched rows. Resolves false when `stillValid` said
   * no and nothing was applied.
   *
   * The diff against the replica is computed on the apply queue, behind
   * every change event that arrived during the fetch. At that point
   * `touched` holds the id of each row such an event wrote. Those rows are
   * neither upserted nor removed: the fetch may have read them before the
   * event, and the event is the newer state.
   */
  private async applyEntityReconcile(
    entity: string,
    serverRows: Row[],
    tombstoneSeq: number,
    truncated: boolean,
    touched: ReadonlySet<string>,
    stillValid: () => boolean,
    requests?: string[],
  ): Promise<boolean> {
    let applied = true;
    await this.enqueueReconcilePlan(
      entity,
      tombstoneSeq,
      () => {
        if (!stillValid()) {
          applied = false;
          return null;
        }
        return this.planEntityReconcile(entity, serverRows, truncated, touched);
      },
      { share: requests && requests.length > 0 ? { rows: serverRows, truncated, touched, requests } : undefined },
    );
    return applied;
  }

  /** The upserts and removals that match the replica to `serverRows`. Runs
   *  on the apply queue. */
  private planEntityReconcile(
    entity: string,
    serverRows: Row[],
    truncated: boolean,
    touched: ReadonlySet<string>,
  ): { upserts: Row[]; removalIds: string[] } {
    // Reconcile compares and writes the server rows only. Local writes
    // stay applied over them, so an offline insert not yet pushed is not
    // a phantom row here.
    // Test: `hydrated_offline_mutations_survive_startup_reconcile`.
    const serverIds = new Set<string>();
    const upserts: Row[] = [];
    for (const row of serverRows) {
      const id = (row as { id?: unknown }).id;
      if (typeof id !== "string" || id.length === 0) continue;
      serverIds.add(id);
      if (touched.has(id)) continue;
      const local = this.store.serverGet(entity, id);
      if (!local || rowsDiffer(local, row)) {
        upserts.push(row);
      }
    }
    // Removals: every local row whose id isn't in the server set is
    // stale. The reconcile primitive tombstones at `tombstoneSeq` so
    // future legitimate re-creations (with strictly greater seqs)
    // still flow through.
    //
    // BUT only when the server set is COMPLETE. A truncated fetch (entity
    // larger than the 20k reconcile page cap) returns just the first pages —
    // a row absent from it may simply live on an un-fetched page, not be
    // deleted. Inferring deletion here would silently tombstone every row
    // past the cap (the rows flap: full resync re-adds them, next reconcile
    // deletes them again). Upsert only; never remove from an incomplete set.
    const removalIds: string[] = [];
    if (truncated) {
      console.warn(
        `[reconcile] "${entity}" exceeds the ${SyncEngine.RECONCILE_ROW_CAP}-row client-replication ` +
          `cap; skipping stale-row cleanup to avoid deleting un-fetched rows. ` +
          `Mark large server-queried entities \`sync: false\` and read them via ` +
          `search + by-id instead of replicating the whole table.`,
      );
    } else {
      for (const id of this.store.reconcileIds(entity)) {
        // Inserted by an event after the fetch read past its position.
        if (touched.has(id)) continue;
        if (!serverIds.has(id)) removalIds.push(id);
      }
    }
    return { upserts, removalIds };
  }

  /** Remove every row of an entity this replica may no longer read (404,
   *  or 403 twice), except the rows change events wrote during the fetch
   *  (`touched`): they are newer than the answer. `requests`: follower
   *  requests for it, answered with no rows, so each tab removes its own
   *  rows of it. */
  private async dropEntity(
    entity: string,
    tombstoneSeq: number,
    touched: ReadonlySet<string> = new Set(),
    requests?: string[],
  ): Promise<void> {
    if (requests && requests.length > 0) {
      await this.enqueueReconcilePlan(
        entity,
        tombstoneSeq,
        () => this.planEntityReconcile(entity, [], false, touched),
        { share: { rows: [], truncated: false, touched, requests } },
      );
      return;
    }
    const removalIds = this.store.reconcileIds(entity).filter((id) => !touched.has(id));
    if (removalIds.length > 0) {
      await this.enqueueReconcile(entity, [], removalIds, tombstoneSeq);
    }
  }

  /** The fetch for follower requests failed in a way a retry would repeat
   *  (a 400, a response that does not parse): tell the tabs, so they stop
   *  asking. */
  private answerFailedReconcile(entity: string, requests: string[] | undefined): void {
    if (!requests || requests.length === 0 || !this.isMultiTabLeader) return;
    this.markReconcileRequestsAnswered(entity, requests);
    this.completeReconcileRequests(entity, requests, true);
    this.broadcastToTabs({ type: "reconcile-failed", entity, requests });
  }

  /**
   * Fetch `/api/auth/me` and feed the result into the SessionResolver,
   * acting on the verdict it returns (reset replica + pull on a real
   * tenant flip, notify subscribers if any field changed). Callers:
   *   - `start()` — initial load
   *   - the token-flip branch in `pull()`
   *   - `notifySessionChanged()` — app code invokes this after it mutates
   *     server session state (login, logout, `/api/auth/select-org`) so the
   *     cached session + React subscribers update immediately instead of
   *     waiting for the next pull/reconnect cycle.
   *
   * On tenant flip this also resets the replica — same logic as the
   * token-flip path, for the same reason (visible set changed).
   */
  async refreshResolvedSession(
    opts: { replicaAlreadyReset?: boolean; replicaEpoch?: number } = {},
  ): Promise<void> {
    // Followers don't fetch /api/auth/me — the leader does and
    // broadcasts the result, which `handleMultiTabMessage` routes
    // into the resolver.
    if (!this.isMultiTabLeader) return;
    const next = await this.fetchSessionBootstrap();
    if (next === null) {
      // The token's owner is unknown, or a reported change still waits for
      // an answer: retry with backoff. Otherwise the next pull or
      // reconnect reads again.
      if (this.identityPending || this.sessionReadOwed()) this.scheduleIdentityRetry();
      return;
    }
    // A dropped answer means a newer request's answer was applied.
    await this.applySessionTransition(next.session, /* broadcast */ true, {
      ...opts,
      token: next.token,
      readSeq: next.seq,
    });
  }

  /** A session change was reported and no answer to a request sent after
   *  it has been applied yet. */
  private sessionReadOwed(): boolean {
    return this.sessionAppliedSeq <= this.sessionChangeSeq;
  }

  /**
   * Pure HTTP fetch of /api/auth/me → ResolvedSession. Unlike
   * `refreshResolvedSession`, this does NOT gate on `isMultiTabLeader`
   * — bootstrap callers in `start()` fire this in PARALLEL with the
   * multi-tab election to overlap two independent latency windows
   * (election ~250ms || auth/me ~60ms). At that point no other tabs'
   * messages have been observed yet, so there's no broadcast-policy
   * violation; the caller is responsible for discarding the result
   * if it lost the election.
   *
   * Returns null on HTTP error / network failure / parse error — the
   * caller's next pull cycle (or the WS `session-changed` envelope)
   * will retry. Errors must not abort bootstrap.
   */
  private fetchSessionBootstrap(): Promise<SessionRead | null> {
    const token = this.currentToken();
    const seq = ++this.sessionReadSeq;
    const promise = this.fetchSession(token).then((read) => (read ? { ...read, seq } : null));
    this.sessionFetch = { token, seq, promise };
    const clear = () => {
      if (this.sessionFetch?.promise === promise) this.sessionFetch = null;
    };
    promise.then(clear, clear);
    return promise;
  }

  private async fetchSession(
    token: string | null,
  ): Promise<{ session: ResolvedSession; token: string | null } | null> {
    try {
      return await this.withSyncTimeout(async (signal) => {
        const res = await this.rawFetch("/api/auth/me", signal);
        if (!res.ok) return null;
        const raw = (await res.json()) as {
          user_id?: string | null;
          tenant_id?: string | null;
          is_admin?: boolean;
          roles?: string[];
          avatar_url?: string | null;
        };
        if ((raw.user_id ?? null) === null) this.warnForeignToken();
        return {
          token,
          session: {
            userId: raw.user_id ?? null,
            tenantId: raw.tenant_id ?? null,
            isAdmin: raw.is_admin ?? false,
            roles: raw.roles ?? [],
            avatarUrl: raw.avatar_url ?? null,
          },
        };
      });
    } catch {
      // Swallow — /api/auth/me errors are transient and the next pull
      // will retry. Don't take down the sync loop for this.
      return null;
    }
  }

  /**
   * A stored token that /api/auth/me resolves to no user is either expired
   * or — the common footgun — a FOREIGN token: two Pylon apps sharing an
   * origin (every app on localhost:4321 in dev) both read the default,
   * unprefixed `pylon_token`, so one app sends the other's token and the
   * server rejects it. The failure surfaces far away as "anonymous session"
   * from createOrg, which names neither the token nor the keyspace.
   *
   * Heal it here instead of "on next login": clear the app's OWN namespaced
   * token so the invalid value stops being sent and the app drops cleanly to
   * signed-out (a real sign-in then writes a valid token into this namespace).
   * Only the namespaced key — never the shared default `pylon_token`, which may
   * belong to a different app on this origin. Warn once so the cause is named.
   * A genuinely signed-out user has no stored token, so this stays quiet.
   */
  private warnForeignToken(): void {
    if (this.warnedForeignToken) return;
    if (this.config.token) return; // explicit token, not a keyspace artifact
    const key = this.tokenStorageKey();
    if (!this.storage.get(key)) return; // no token → normal signed-out
    this.warnedForeignToken = true;
    if (key !== "pylon_token") {
      // Self-heal: drop the rejected token from this app's namespace so the
      // next request doesn't resend it. Leaves the ambiguous default key alone.
      this.storage.remove(key);
      this.storage.remove(key.replace(/:token$/, ":userId"));
    }
    console.warn(
      '[pylon] a stored auth token was rejected (/api/auth/me resolved to an ' +
        'anonymous identity) and has been cleared from this app. If more than ' +
        'one Pylon app runs on this origin, they share the default ' +
        '"pylon_token" keyspace and clobber each other\'s sessions. Give each ' +
        "app a name: init({ appName }) / configureClient({ appName }).",
    );
  }

  /**
   * The server answered with `X-Pylon-Bearer-Rejected`: the token the request
   * sent resolved to no one (expired, revoked, or not a session of this app).
   * Clear it from the app's namespace so later requests stop sending it and
   * the session cookie, when there is one, applies alone. A token passed in
   * `config.token` belongs to the caller and stays.
   */
  private dropRejectedToken(token: string): void {
    if (this.config.token) return;
    if (clearRejectedToken(this.storage, this.tokenStorageKey(), token)) {
      console.warn(
        "[pylon] the server rejected the stored auth token (expired, revoked, " +
          "or issued by another app) and it has been cleared. Requests now " +
          "authenticate with the session cookie when there is one.",
      );
    }
  }

  /** `dropRejectedToken` for a response to a request that sent `token`. */
  private observeBearerVerdict(res: Response, token: string | null | undefined): void {
    if (token && bearerRejected(res)) this.dropRejectedToken(token);
  }

  /**
   * Apply a freshly-observed session through the resolver and act on
   * the verdict. Serialized via `sessionChain` so concurrent triggers
   * (refreshResolvedSession from app code + multi-tab `session`
   * broadcast + WS `session-changed` envelope) run in arrival order
   * and the latest tenant wins — without this, two interleaved
   * inspect-then-commit pairs could commit an older session AFTER
   * the newer one.
   */
  private applySessionTransition(
    next: ResolvedSession,
    broadcast: boolean,
    opts: {
      replicaAlreadyReset?: boolean;
      token?: string | null;
      /** `next` came from another tab's `session` broadcast. */
      fromTab?: boolean;
      /** With `replicaAlreadyReset`: the `replicaEpoch` of the rebuild. */
      replicaEpoch?: number;
      /** The number of the request that read `next`. */
      readSeq?: number;
      /** With `fromTab`: the leader's tenant number (`tenantEpoch`). */
      epoch?: number;
    } = {},
  ): Promise<boolean> {
    const prev = this.sessionChain;
    let stale = false;
    // Swallow errors when storing back to the chain so a single
    // thrown transition doesn't poison the FIFO for everyone after.
    // Callers receive the swallowed chain — they shouldn't see (or
    // need to handle) errors from a session refresh.
    this.sessionChain = prev.then(async () => {
      // A leader reads its own session (also right after promotion). A
      // broadcast that reaches it comes from a former leader and can be
      // older than a read in flight here: applying it would drop that
      // read's answer.
      if (opts.fromTab && this.isMultiTabLeader) {
        stale = true;
        return;
      }
      // An answer for a token that has changed since the request went out
      // describes the previous sign-in. Committing it would mark the new
      // token as seen with the old identity, so drop it and ask again.
      if (opts.token !== undefined && opts.token !== this.currentToken()) {
        if (this.isMultiTabLeader) this.refreshSessionIfStale().catch(() => {});
        return;
      }
      // The answer to a request sent after this one was applied already.
      // This answer can describe the session before a change (an org
      // switch), and applying it would undo the change and wipe the writes
      // queued under it.
      if (opts.readSeq !== undefined && opts.readSeq < this.sessionAppliedSeq) {
        stale = true;
        return;
      }
      // This answer is the one a reported session change waited for.
      const answersReportedChange =
        this.sessionReadOwed() && (opts.readSeq ?? this.sessionReadSeq + 1) > this.sessionChangeSeq;
      this.sessionAppliedSeq = opts.readSeq ?? ++this.sessionReadSeq;
      // The read a token-flip pull sent with its rebuild skips the reset,
      // unless a session change was reported after the read went out (the
      // rebuild may then hold the rows from before the change), or the
      // replica was reset since (it holds another rebuild's rows).
      const replicaAlreadyReset =
        opts.replicaAlreadyReset === true &&
        (opts.readSeq === undefined || opts.readSeq > this.sessionChangeSeq) &&
        opts.replicaEpoch === this.replicaEpoch;
      // Defer the null→X / X→Y / first-resolution distinction to the
      // resolver, but DON'T commit the new resolved session until the
      // old identity's rows are gone — that closes the window where
      // useSession would report the new tenant while useQuery still has
      // the old tenant's rows. It does not wait for the new rows: the
      // re-pull can take seconds on a slow phone.
      const verdict = this.session.inspectSession(next);
      const prevUserId = this.session.resolved().userId;
      // Commit the session and act on it. Runs once: right after the wipe
      // when there is one, so `useSession` and `sessionResolved()` update
      // while the replica refills from the server (an app renders from the
      // session and shows `useSyncProgress` for the data), else after the
      // branch below.
      let committed = false;
      // The tenant moved and the writes made for the previous one are
      // dropped. The commit starts a new tenant number and drops them in
      // the same step.
      let dropWrites = false;
      const commit = () => {
        if (committed) return;
        committed = true;
        const firstResolution = !this.session.hasObserved();
        if (dropWrites) this.tenantEpoch += 1;
        if (opts.epoch !== undefined && !this.isMultiTabLeader) {
          this.tenantEpoch = opts.epoch;
          this.tenantEpochKnown = true;
        }
        this.session.commitObservation(next);
        if (dropWrites) this.dropWritesOfEarlierTenants();
        // Uploads this tab is saving for the first time belong to the first
        // session's user, in every tab (see `UploadManager.stampSaving`).
        if (firstResolution) this.uploads.stampSaving(next.userId);
        // The stored writes were shown for the page's user. Show the ones
        // of the user the session names.
        if (this.pageOwner !== undefined) {
          this.pageOwner = undefined;
          this.store.applyPendingWrites(
            this.mutations.pending().filter((m) => writeShownTo(m, next.userId)),
            (m) => this.writeSource(m),
          );
        }
        // The reset above tagged the replica with the outgoing user (the
        // session was not committed yet). Re-tag it with the new owner.
        if (userFlipped && this.isMultiTabLeader) this.persistReplicaIdentity();
        // The session now says who the token belongs to: push writes
        // that were waiting for it (their owner may be this user).
        if (this.isMultiTabLeader) {
          const wasPending = this.identityPending || firstResolution;
          if (opts.token !== undefined) this.sessionToken = opts.token;
          // Writes made before a session was known for the current token
          // (before the first one, or forwarded by a tab during a token
          // change) belong to this one.
          if (wasPending) {
            const stamped = this.mutations.stampPendingOwner(next.userId);
            this.sendForwardedOwners(
              stamped.filter((id) => this.forwardedOpIds.has(id)).map((id) => [id, next.userId]),
            );
            this.claimUploadsOf(stamped);
          }
          this.identityPending = false;
          this.identityRetryAttempts = 0;
          if (
            (wasPending || userFlipped) &&
            this.running &&
            !this.suspended &&
            this.mutations.pending().length > 0
          ) {
            void this.push();
          }
          // Uploads follow the same owner rule: send (or, for another
          // user's, discard) what is queued for the session of this token.
          void this.uploads.process();
        }
        if (verdict.identityChanged || firstResolution) {
          // The first answer flips `sessionResolved()` even when the
          // session itself matches the placeholder (anonymous caller).
          this.store.notify();
        }
        if (broadcast && this.isMultiTabLeader) {
          this.broadcastToTabs({ type: "session", resolved: next, epoch: this.tenantEpoch });
        }
      };
      // USER flip (sign-in, sign-out, account switch) observed on a
      // session refresh. The rows, the cursor, and the live socket all
      // belong to the previous identity, and a tenant verdict alone
      // misses the common case where both sides have no tenant
      // (anonymous → signed in). Wipe, reconnect as the new identity,
      // and pull every entity from zero. Always wipes, whatever
      // `resetOnTenantFlip` says.
      //
      // Leader only. A follower hears about the flip from the leader's
      // `session` message, which arrives AFTER the leader's `reset` and
      // the re-pulled rows; acting on it again would wipe those rows and
      // the IndexedDB the tabs share.
      const userFlipped =
        this.session.hasObserved() && prevUserId !== next.userId;
      if (userFlipped && this.isMultiTabLeader) {
        // Owned writes wait until the new identity is committed below.
        this.identityPending = true;
        if (!replicaAlreadyReset) {
          // Mark the current token as seen so the pull below does not
          // detect the same flip and reset a second time.
          this.session.observeToken(this.currentToken());
          // Close the old identity's socket before the wipe so none of
          // its frames land in the new replica.
          this.cycleTransport();
          // Queued writes stay: each carries its owner, and push drops
          // the ones that belong to someone else.
          await this.resetAndPull({ wipeMutations: false }, commit);
        }
      } else if (userFlipped) {
        // Follower: the leader's reset already wiped this tab.
      } else if (
        verdict.tenantChanged &&
        replicaAlreadyReset &&
        verdict.replicaInvalidated &&
        this.config.resetOnTenantFlip !== false &&
        this.isMultiTabLeader
      ) {
        // A token-flip pull rebuilt the replica for this tenant already.
        // Drop the previous tenant's writes, with no await before the drop.
        dropWrites = true;
        commit();
      } else if (verdict.tenantChanged && !replicaAlreadyReset) {
        // `resetOnTenantFlip: false` — the app has declared its read
        // policies MEMBERSHIP-scoped, so the replica is already valid
        // for every org the user belongs to and the wipe would be pure
        // waste (the "switch orgs → blank dashboard for seconds" cost).
        // Only the TENANT verdict honors the flag; user flips (token
        // change, guardReplicaIdentity) always wipe.
        const skipReset = this.config.resetOnTenantFlip === false;
        // Leader only, like the user flip above: a follower's replica is
        // wiped by the leader's `reset` message.
        const reset =
          verdict.replicaInvalidated && !skipReset && this.isMultiTabLeader;
        if (reset) {
          // Reset and re-pull in one op-queue slot (see resetAndPull).
          // The tenant's view changed: the commit after the wipe drops the
          // outgoing tenant's writes and keeps the ones made since. No
          // write is sent from here until that drop.
          dropWrites = true;
          this.tenantResetHold = true;
          try {
            // The commit drops the previous tenant's writes; the writes made
            // for the new tenant can go from there, before the re-pull.
            await this.resetAndPull({ wipeMutations: true, keepWrites: true }, () => {
              commit();
              this.tenantResetHold = false;
            });
          } finally {
            commit();
            this.tenantResetHold = false;
          }
        }
        if (this.isMultiTabLeader) {
          // Only the leader pulls — followers receive subsequent
          // applied broadcasts that close the catch-up window.
          // No wipe: the replica is valid for the new tenant as it is
          // (membership-scoped reads), so the session commits first.
          if (!reset) {
            commit();
            await this.pull();
          }
          if (skipReset) {
            // No wipe happened, so rows of an org the user only just
            // JOINED aren't in the replica and no change event will
            // re-deliver them (their events predate membership). The
            // membership-scoped reconcile sweep upserts them.
            void this.reconcile();
          }
        }
      }
      commit();
      // Writes that waited for the tenant change or for this answer (a
      // reported change) can go, unless a newer change is reported.
      if (
        this.isMultiTabLeader &&
        (dropWrites || answersReportedChange) &&
        this.running &&
        !this.suspended &&
        this.mutations.pending().length > 0
      ) {
        void this.push();
      }
    }).catch(() => {});
    return this.sessionChain.then(() => !stale);
  }

  /** Reset the replica and pull from zero in ONE op-queue slot, so no
   *  live frame can move the cursor between the reset and the pull's
   *  hold (the pull would then run as a delta and miss rows). */
  private resetAndPull(
    opts: { wipeMutations: boolean; keepWrites?: boolean },
    afterReset?: () => void,
  ): Promise<void> {
    return this.opQueue.enqueue("reset-pull", async () => {
      await this.resetReplicaInner(opts);
      // The replica is empty: the caller commits the new session here, so
      // the app does not wait for the whole re-pull to learn who is signed in.
      afterReset?.();
      await this.pullInner();
    }).then(() => {
      if (this.isMultiTabLeader) this.markInitialSyncSettled();
    });
  }

  /** The signed-in user for uploads: the session read with the current
   *  token, or `undefined` while that is not known. */
  private uploadSessionOwner(): string | null | undefined {
    if (this.identityPending || !this.session.hasObserved()) return undefined;
    if (this.sessionToken !== undefined && this.currentToken() !== this.sessionToken) return undefined;
    return this.session.resolved().userId;
  }

  /** See `UploadManagerHost.ownerForPendingUpload`. Leader only, once the
   *  stored queue is read: before that a write of the upload may be
   *  missing from the queue. */
  private ownerForPendingUpload(record: QueuedUpload, fromEarlierRun: boolean): string | null | undefined {
    if (!this.isMultiTabLeader || !this.queueWriter) return undefined;
    if (this.queueStorage && !this.mutations.storageRead()) return undefined;
    const ref = UPLOAD_REF_PREFIX + record.localId;
    const write = [...this.mutations.pending(), ...this.mutations.failed()].find(
      (m) =>
        m.change.entity === record.attach.entity &&
        m.change.row_id === record.attach.id &&
        (m.change.data as Record<string, unknown> | undefined)?.[record.attach.field] === ref,
    );
    if (write?.ownerPending) return undefined;
    // A write of an older client has no owner; then the rule below applies.
    if (write && write.owner !== undefined) return write.owner;
    // An upload made in this run whose write is not here yet: the write
    // is on its way from the tab that made it.
    if (!fromEarlierRun) return undefined;
    return this.uploadSessionOwner();
  }

  /** The writes `opIds` just got their owner. Each pending upload a write
   *  names with `local:<id>` gets the same owner, in the store. */
  private claimUploadsOf(opIds: readonly string[]): void {
    for (const id of opIds) {
      const m = this.mutations.get(id);
      if (!m || m.ownerPending || m.owner === undefined || !m.change.data) continue;
      for (const value of Object.values(m.change.data)) {
        const localId = uploadIdOfRef(value);
        if (localId !== null) void this.uploads.claim(localId, m.owner);
      }
    }
  }

  /** The user a write made now belongs to: the resolved session, or,
   *  before `/api/auth/me` answered this run, the user the page was
   *  rendered for, else the identity the replica was tagged with on disk. `undefined` =
   *  unknown. The owner is stored with the write, so a later run, or the
   *  leader tab, pushes it only as that user. */
  private currentOwner(): string | null | undefined {
    if (this.session.hasObserved()) return this.session.resolved().userId;
    if (this.pageOwner !== undefined) return this.pageOwner;
    return this._replicaIdentity;
  }

  /**
   * Decide what push does with a queued write, by its owner:
   * - `send`: it belongs to the signed-in user (or its owner is unknown,
   *   an older client's write), or a guest's write after that guest
   *   signed in (the server merges the guest's rows into the account).
   * - `hold`: nobody is signed in, or a token change has not resolved
   *   yet; the write waits for the next identity. Also a copy shown from
   *   a stored queue this tab could not read.
   * - `discard`: another user is signed in. The write is dropped so one
   *   user's writes never push as another's.
   * - `wait` (tenant rule, checked first): a write is sent only under the
   *   tenant it was made for. It waits while a tenant change is decided
   *   and its drop has not run (`tenantResetHold`), while a reported
   *   session change waits for its answer, and when it was made under an
   *   earlier tenant number (the drop of that tenant removes it). Its
   *   caller keeps waiting: the change sends or drops it.
   */
  private pushable(
    m: PendingMutation,
    token: string | null,
  ): "send" | "hold" | "discard" | "wait" {
    // A copy shown from a stored queue this tab could not read: the run
    // that reads the queue sends it.
    if (this.mutations.isMirrored(m.id)) return "hold";
    if (
      this.tenantResetHold ||
      this.sessionReadOwed() ||
      (this.writeEpochs.get(m.id) ?? this.tenantEpoch) !== this.tenantEpoch
    ) {
      return "wait";
    }
    if (m.ownerPending) return "hold";
    if (m.owner === undefined) return "send";
    if (this.identityPending || !this.session.hasObserved()) return "hold";
    // The token changed since the session was fetched: it may be someone
    // else's. Hold until a refresh says whose it is.
    if (this.sessionToken !== undefined && token !== this.sessionToken) {
      this.identityPending = true;
      return "hold";
    }
    const now = this.session.resolved().userId;
    if (m.owner === now) return "send";
    if (now === null) return "hold";
    if (typeof m.owner === "string" && m.owner.startsWith("guest_") && !now.startsWith("guest_")) {
      return "send";
    }
    return "discard";
  }

  /** A push found writes waiting on an unresolved token change, or a read
   *  after a reported session change failed. Retry the session refresh with
   *  backoff (1 s, 2 s, ... 30 s) until it answers; the refresh then pushes
   *  the held writes. */
  private scheduleIdentityRetry(): void {
    if (this.identityRetryTimer !== null || !this.running) return;
    const attempt = this.identityRetryAttempts;
    this.identityRetryAttempts += 1;
    const delay = Math.min(30_000, 1000 * 2 ** Math.min(attempt, 5));
    this.identityRetryTimer = setTimeout(() => {
      this.identityRetryTimer = null;
      // enterForeground() refreshes the session.
      if (this.suspended) return;
      void this.retrySessionRead().then(() => {
        if (this.identityPending || !this.session.hasObserved() || this.sessionReadOwed()) {
          this.scheduleIdentityRetry();
        }
      });
    }, delay);
  }

  private async rawFetch(path: string, signal?: AbortSignal): Promise<Response> {
    const headers: Record<string, string> = {};
    const token = this.currentToken();
    if (token) headers["Authorization"] = `Bearer ${token}`;
    // `credentials: "include"` so cookie-auth apps (Yapless and
    // anyone else relying on the `<app>_session` cookie pylon sets
    // at login) actually authenticate on /api/auth/me. Without it
    // `refreshResolvedSession` returns 401 → tenantNow stays the
    // same → `resetReplica` never fires on /api/auth/select-org
    // → the local store keeps every previous tenant's rows in
    // cache and `db.useQuery` returns stale data after a switch.
    const res = await fetch(`${this.config.baseUrl}${path}`, {
      headers,
      credentials: "include",
      signal,
    });
    this.observeBearerVerdict(res, token);
    return res;
  }

  /**
   * Public alias for `refreshResolvedSession`. Almost never needed by
   * app code today — the server pushes a `session-changed` envelope
   * over WS whenever the session is mutated (select-org, clear-org,
   * session revoke, even from other tabs / admin tools / server
   * actions), and the engine's WS handler refreshes automatically.
   *
   * Kept as an escape hatch for the rare case where you mutated the
   * session via a path that doesn't go through the framework's auth
   * surface (e.g. directly writing to the SessionStore from a Rust
   * plugin that bypassed `notify_session_changed`).
   *
   * The `selectOrg` / `clearOrg` / `signOut` helpers below remain as
   * convenience wrappers that combine the HTTP call with an immediate
   * local refresh — useful when the same tab needs the new state
   * before the WS round-trip lands.
   */
  notifySessionChanged(): Promise<void> {
    this.sessionChangeSeq = this.sessionReadSeq;
    return this.refreshResolvedSession();
  }

  /**
   * Refresh the session only when it is not known for the current token:
   * no answer yet this run, or the token changed since the last answer.
   * A request already in flight for the token is joined, not repeated.
   * `useSession` calls this on mount, so a screen with many session
   * readers makes at most one `/api/auth/me` request per resolve.
   * After a server-side session change, use `notifySessionChanged`,
   * which always fetches.
   */
  async refreshSessionIfStale(): Promise<void> {
    if (!this.isMultiTabLeader) return;
    const token = this.currentToken();
    if (this.session.hasObserved() && this.sessionToken === token && !this.sessionReadOwed()) {
      return;
    }
    const inflight = this.sessionFetch;
    if (inflight && inflight.token === token && inflight.seq > this.sessionChangeSeq) {
      // The request's owner (start() or a refresh) applies the answer.
      await inflight.promise;
      await this.sessionChain;
      return;
    }
    await this.retrySessionRead();
  }

  /** Read the session again after a read failed. The answer is compared
   *  with the committed session: a replica a token-flip pull rebuilt since
   *  is reset again when they differ, because nothing says which tenant
   *  its rows belong to. */
  private retrySessionRead(): Promise<void> {
    return this.refreshResolvedSession();
  }

  /**
   * Drop a row from the local replica because the server signaled
   * that the current subscriber's read policy was revoked for it.
   *
   * `tombstoneSeq` is the server's high-water seq at the time of
   * revocation (from the envelope). Stale in-flight WS frames with
   * `seq <= tombstoneSeq` are filtered locally; legitimate
   * re-grant + re-insert at higher seqs still land. Also fires a
   * catch-up pull on revocation so any frame with `seq >
   * tombstoneSeq` that arrives before the next legitimate event
   * gets reconciled against server truth.
   *
   * Uses `LocalStore.revokeRow` (not `reconcileRemove`) so the
   * tombstone is recorded even for CRDT-only consumers whose row
   * was never materialized into `tables`.
   *
   * Also notifies row-eviction listeners so external row-bound
   * resources (LoroDoc registries, etc.) can unmount.
   */
  private handleRowRevocation(
    entity: string,
    rowId: string,
    tombstoneSeq: number,
  ): void {
    // A reconcile fetch in flight may have read the row before the server
    // revoked it. Without this it would put the row back, and nothing later
    // would remove it again.
    this.noteReconcileTouched(entity, rowId);
    const removed = this.store.revokeRow(entity, rowId, tombstoneSeq);
    if (removed) {
      if (this.persistence) {
        void this.persistence.deleteRow(entity, rowId).catch(() => {
          /* best-effort */
        });
      }
      this.store.notify();
    }
    for (const listener of this.rowEvictionListeners) {
      listener(entity, rowId);
    }
    // Fire a catch-up pull so any in-flight frame with seq above
    // the revocation tombstone is resolved against server truth.
    // Fire-and-forget — pull is internally serialized so concurrent
    // triggers coalesce.
    void this.pull();
  }

  /**
   * Register a listener invoked when the server signals a per-
   * subscriber row revocation. Used by `@pylonsync/loro` to evict
   * the LoroDoc registry entry for the row so collaborative doc
   * handles unmount cleanly. Returns an unsubscribe function.
   */
  addRowEvictionListener(
    listener: (entity: string, rowId: string) => void,
  ): () => void {
    this.rowEvictionListeners.add(listener);
    return () => {
      this.rowEvictionListeners.delete(listener);
    };
  }

  /**
   * Switch the caller's active tenant (organization) and refresh the
   * resolved session in one shot. Membership is verified server-side
   * (POST /api/auth/select-org throws 403 if the user isn't a member
   * of the target org), and the engine's local replica resets so
   * `db.useQuery` stops returning the previous tenant's rows.
   *
   * Throws on any non-2xx response. The error carries the
   * server-issued JSON error body when available, so callers can
   * branch on `err.code === "NOT_A_MEMBER"` etc.
   */
  async selectOrg(orgId: string): Promise<void> {
    await this.authMutate("/api/auth/select-org", { orgId });
    await this.notifySessionChanged();
  }

  /**
   * Drop the caller's active tenant — back to the "no active org"
   * state typical of a login-lobby route. Refreshes the resolved
   * session so React subscribers re-render with `tenantId: null`.
   */
  async clearOrg(): Promise<void> {
    await this.authMutate("/api/auth/select-org", { orgId: null });
    await this.notifySessionChanged();
  }

  /**
   * Revoke the current session server-side (DELETE /api/auth/session)
   * and refresh — leaves the caller anonymous. The refresh sees the
   * user flip, wipes the replica (memory and IndexedDB), and re-pulls
   * as the anonymous identity.
   */
  async signOut(): Promise<void> {
    await this.authMutate("/api/auth/session", undefined, "DELETE");
    await this.notifySessionChanged();
  }

  /** Relay mode: fetch a fresh signed connect target from the machine
   *  before each socket attempt. The machine authenticates + enriches
   *  this caller and mints the blob the relay's policy filter runs
   *  against — fetching per-connect is what bounds revoked-role
   *  staleness to the token TTL. Returns "origin" once the machine
   *  answers 404 (no relay for this app), and from then on. Returns null
   *  on any other failure; the transport treats that as a failed connect
   *  and backs off. */
  private async fetchRelayTarget(): Promise<{ url: string; blob: string } | "origin" | null> {
    if (this.relayUnavailable) return "origin";
    try {
      const headers: Record<string, string> = {};
      const token =
        this.config.token ??
        this.storage.get(this.tokenStorageKey()) ??
        undefined;
      if (token) headers["Authorization"] = `Bearer ${token}`;
      return await this.withSyncTimeout(async (signal) => {
        const res = await fetch(`${this.config.baseUrl}/api/sync/relay-token`, {
          headers,
          credentials: "include",
          signal,
        });
        this.observeBearerVerdict(res, token);
        if (res.status === 404) {
          this.relayUnavailable = true;
          return "origin";
        }
        if (!res.ok) return null;
        const body = (await res.json()) as { token?: string; url?: string };
        if (!body.token || !body.url) return null;
        const sep = body.url.includes("?") ? "&" : "?";
        // `since` lets the relay replay its ring tail ahead of live
        // frames; the engine's reconnect pull against the machine is
        // still the correctness backstop for anything older. The token
        // stays OUT of the URL — the transport sends it as a subprotocol.
        const since = this.cursor.last_seq ?? 0;
        return { url: `${body.url}${sep}since=${since}`, blob: body.token };
      });
    } catch {
      return null;
    }
  }

  /** Shared transport for the auth helpers above. Same bearer/cookie
   *  policy as `request()` — keeps the auth flows on the same
   *  authentication footing as data sync. */
  private async authMutate(
    path: string,
    body?: unknown,
    method = "POST",
  ): Promise<unknown> {
    const headers: Record<string, string> = {};
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const token =
      this.config.token ??
      this.storage.get(this.tokenStorageKey()) ??
      undefined;
    if (token) headers["Authorization"] = `Bearer ${token}`;
    const { res, text } = await this.withSyncTimeout(async (signal) => {
      const response = await fetch(`${this.config.baseUrl}${path}`, {
        method,
        headers,
        credentials: "include",
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal,
      });
      this.observeBearerVerdict(response, token);
      const bodyText = await response.text();
      return { res: response, text: bodyText };
    });
    let parsed: unknown = null;
    if (text) {
      try {
        parsed = JSON.parse(text);
      } catch {
        // Server returned non-JSON (HTML error page from a proxy,
        // empty 204, etc.) — fall through; the !res.ok branch will
        // synthesise a useful Error from the status.
      }
    }
    if (!res.ok) {
      const err = new Error(
        (parsed as { error?: { message?: string } } | null)?.error?.message ??
          `${method} ${path} failed: ${res.status}`,
      ) as Error & { status?: number; code?: string };
      err.status = res.status;
      const code = (parsed as { error?: { code?: string } } | null)?.error
        ?.code;
      if (code) err.code = code;
      throw err;
    }
    return parsed;
  }

  private inFlightPush: Promise<void> | null = null;
  private newPushIds = new Set<string>();
  private pushReplayRequested = false;
  private pushRetryTimer: ReturnType<typeof setTimeout> | null = null;

  /** Explicit recovery retries all pending writes. Concurrent callers share
   *  the complete drain, including writes added during the request. */
  push(): Promise<void> {
    this.pushReplayRequested = true;
    return this.inFlightPush ?? this.drainPush();
  }

  private pushNew(ids: string[]): Promise<void> {
    for (const id of ids) this.newPushIds.add(id);
    return this.inFlightPush ?? this.drainPush();
  }

  private drainPush(): Promise<void> {
    this.inFlightPush = (async () => {
      try {
        do {
          await this.opQueue.enqueue("push", async () => {
            const replay = this.pushReplayRequested;
            this.pushReplayRequested = false;
            const ids = this.newPushIds;
            this.newPushIds = new Set();
            if (replay) this.cancelPushRetry();
            await this.pushInner(replay ? null : ids);
          });
        } while (this.pushReplayRequested || this.newPushIds.size > 0);
      } finally {
        this.inFlightPush = null;
      }
    })();
    return this.inFlightPush;
  }

  private async pushInner(newIds: Set<string> | null): Promise<void> {
    // Tenant numbers of writes that have left the queue.
    for (const id of this.writeEpochs.keys()) {
      if (!this.mutations.get(id)) this.writeEpochs.delete(id);
    }
    // Followers forward new writes only. During backoff, new writes settle
    // locally without copying or sending the existing queue again.
    const delta = newIds !== null && (!this.isMultiTabLeader || this.pushRetryTimer !== null);
    const queued: PendingMutation[] = delta ? [] : this.mutations.pending();
    if (delta) {
      for (const id of newIds) {
        const mutation = this.mutations.get(id);
        if (mutation?.status === "pending") queued.push(mutation);
      }
    }
    if (queued.length === 0) return;

    // Multi-tab follower: we don't own the network. Forward the
    // pending batch to the leader and let it push. The leader
    // broadcasts `mutations-acked` when the server confirms; that
    // path clears our queue. Note we don't clear locally here — if
    // the leader dies before pushing, on promotion we still have
    // the queue and can ship it ourselves. The leader checks each
    // write's owner.
    if (!this.isMultiTabLeader) {
      const own = this.mutations.forwardable(queued);
      if (own.length > 0) this.forwardWrites(own);
      return;
    }

    // Owner check (see `pushable`). Discarded writes leave the queue with
    // code DISCARDED, here and in the tab that made them; their rows were
    // wiped with the old identity's replica, so nothing is rolled back.
    // Held writes stay queued; their callers are released.
    const token = this.currentToken();
    const pending: PendingMutation[] = [];
    const discarded: { opId: string; error: string; code: string }[] = [];
    const held: string[] = [];
    let waiting = false;
    for (const m of queued) {
      const verdict = this.pushable(m, token);
      if (verdict === "send") {
        pending.push(m);
      } else if (verdict === "wait") {
        waiting = true;
      } else if (verdict === "discard") {
        this.store.dropWrite(m.change.entity, m.change.row_id, m.id);
        this.mutations.discard(m.id);
        discarded.push({ opId: m.id, error: "discarded: another user is signed in", code: "DISCARDED" });
      } else {
        this.mutations.settleQueued(m.id);
        held.push(m.id);
      }
    }
    if (discarded.length > 0) this.broadcastToTabs({ type: "mutations-failed", ops: discarded });
    // A reported session change whose read failed: retry the read.
    if (waiting && this.sessionReadOwed()) this.scheduleIdentityRetry();
    if (held.length > 0) {
      this.broadcastToTabs({ type: "mutations-queued", opIds: held });
      if (this.identityPending || !this.session.hasObserved()) {
        this.scheduleIdentityRetry();
      }
    }
    if (pending.length === 0) return;

    if (this.pushRetryTimer !== null) {
      for (const mutation of pending) this.mutations.settleQueued(mutation.id);
      this.broadcastToTabs({ type: "mutations-queued", opIds: pending.map((mutation) => mutation.id) });
      return;
    }

    try {
      // Sent with the token the owner check ran against.
      const resp = await this.request<PushResponse>(
        "POST",
        "/api/sync/push",
        {
          changes: pending.map((m) => m.change),
          client_id: this.clientId,
        },
        token,
      );

      // Per-op `results` mapping: match by op_id when present, fall
      // back to positional. Invariant: a partial-failure batch lands
      // the correct status on each mutation by id, never by position.
      // Test: `push_partial_failure_maps_results_by_op_id`.
      const appliedIds: string[] = [];
      // The seq each applied op committed at, for `ackWrite`.
      const ackSeqs: Record<string, number> = {};
      const appliedPredecessors: Array<{
        entity: string;
        rowId: string;
        origBase: number | undefined;
        appliedSeq: number;
        wasInsert: boolean;
      }> = [];
      const transientQueuedOpIds: string[] = [];
      const transientBlockedRows = new Set<string>();
      const skipAdvanceIds = new Set<string>();
      let maxAppliedSeq = 0;
      let maxConflictSeq = 0;
      let needsReplicaResync = false;
      let hasInFlightDedupe = false;
      if (Array.isArray(resp.results)) {
        const byOpId = new Map<string, PushOpResult>();
        for (const r of resp.results) {
          if (r.op_id) byOpId.set(r.op_id, r);
        }
        for (let i = 0; i < pending.length; i++) {
          const m = pending[i];
          const rowKey = `${m.change.entity}/${m.change.row_id}`;
          const r =
            (m.change.op_id ? byOpId.get(m.change.op_id) : undefined) ??
            resp.results[i];
          if (!r) {
            // No verdict for this op: it stays queued for the next push.
            // Release its caller like a transient failure.
            this.mutations.settleQueued(m.id);
            skipAdvanceIds.add(m.id);
            transientBlockedRows.add(rowKey);
            continue;
          }
          // applied: first-time commit at r.seq.
          // replayed: same op_id arrived again after a confirmed apply;
          // r.seq is the original write's seq. Both are terminal-success
          // from the client's perspective.
          // deduped: legacy server response — treat as replayed.
          if (r.status === "applied" || r.status === "replayed" || r.status === "deduped") {
            appliedIds.push(m.id);
            this.forwardedOpIds.delete(m.id);
            if (typeof r.seq === "number") ackSeqs[m.id] = r.seq;
            if (typeof r.seq === "number") {
              if (r.seq > maxAppliedSeq) maxAppliedSeq = r.seq;
              // Do not let a later op's acknowledgement advance an earlier
              // transiently blocked op on the same row.
              if (!transientBlockedRows.has(rowKey)) {
                appliedPredecessors.push({
                  entity: m.change.entity,
                  rowId: m.change.row_id,
                  origBase: m.change.base_seq,
                  appliedSeq: r.seq,
                  wasInsert: m.change.kind === "insert",
                });
              }
            }
          } else if (r.status === "pending") {
            // A concurrent push carrying this op_id is still in
            // flight on the server. Keep the mutation queued; a
            // later push() will retry. The client must NOT mark
            // applied here — the in-flight writer might fail and
            // forget the claim, leaving the row un-committed.
            hasInFlightDedupe = true;
            skipAdvanceIds.add(m.id);
            transientBlockedRows.add(rowKey);
          } else if (r.status === "error") {
            const msg =
              typeof r.error === "string"
                ? r.error
                : r.error?.message ?? "unknown";
            const code =
              typeof r.error === "object" && r.error !== null
                ? r.error.code
                : undefined;
            if (code === "SYNC_LOG_UNAVAILABLE") {
              // Transient server history-store outage: keep the optimistic edit
              // pending and schedule a backoff retry instead of rolling back.
              // Also mark this row blocked so no later acknowledgement in this
              // batch advances this unresolved edit's base_seq.
              this.mutations.settleQueued(m.id);
              transientQueuedOpIds.push(m.id);
              skipAdvanceIds.add(m.id);
              transientBlockedRows.add(rowKey);
              continue;
            }
            const serverSeq =
              typeof r.server_seq === "number" ? r.server_seq : undefined;
            const serverRow =
              r.server_row !== undefined ? r.server_row : undefined;
            const resyncRequired =
              r.resync_required === true ||
              (code === "CONFLICT" &&
                serverSeq !== undefined &&
                m.change.base_seq !== undefined &&
                serverSeq < m.change.base_seq)
                ? true
                : undefined;
            if (resyncRequired) {
              needsReplicaResync = true;
            } else if (serverSeq !== undefined && serverSeq > maxConflictSeq) {
              maxConflictSeq = serverSeq;
            }
            const meta =
              serverSeq !== undefined ||
              serverRow !== undefined ||
              resyncRequired !== undefined
                ? { serverSeq, serverRow, resyncRequired }
                : undefined;
            this.failPushedMutation(m, msg, code, meta);
          }
        }
      } else {
        // Legacy server response (pre-0.3.188): count-based mapping.
        // Buggy on partial failures but the best we can do without
        // the per-op envelope. Guard `resp.errors` — older test
        // mocks omit the field entirely; pre-0.3.224 the `[]` index
        // threw and was swallowed by the bare catch below, which
        // silently dropped the success path for legacy responses.
        const applied = typeof resp.applied === "number" ? resp.applied : 0;
        const errors = Array.isArray(resp.errors) ? resp.errors : [];
        for (let i = 0; i < pending.length; i++) {
          if (i < applied) {
            appliedIds.push(pending[i].id);
          } else if (errors[i - applied]) {
            this.failPushedMutation(pending[i], errors[i - applied]);
          } else {
            this.mutations.settleQueued(pending[i].id);
          }
        }
      }

      if (transientQueuedOpIds.length === 0) {
        this.pushFailureCount = 0;
      }

      this.mutations.markAppliedMany(appliedIds);
      this.ackWrites(appliedIds, ackSeqs);
      // Compose consecutive dependent same-row acknowledgements so if a push
      // commits e1 (base 10 → seq 11) and e2 (base 10 → seq 12), a third edit
      // queued during that push at base 10 advances straight to 12. Stop the
      // chain at any unguarded non-insert edit or unrelated base so queued
      // writes never skip intervening changes; explicit bases stay untouched.
      interface AppliedChain {
        entity: string;
        rowId: string;
        origBases: Set<number>;
        appliedSeq: number;
        wasInsert: boolean;
      }
      const finalizedChains: AppliedChain[] = [];
      const activeChains = new Map<string, AppliedChain>();
      for (const pred of appliedPredecessors) {
        const key = `${pred.entity}/${pred.rowId}`;
        const existing = activeChains.get(key);
        if (pred.wasInsert) {
          if (existing) finalizedChains.push(existing);
          activeChains.set(key, {
            entity: pred.entity,
            rowId: pred.rowId,
            origBases: new Set<number>(),
            appliedSeq: pred.appliedSeq,
            wasInsert: true,
          });
        } else if (pred.origBase === undefined) {
          // Unguarded non-insert edit breaks any active dependent chain.
          if (existing) {
            finalizedChains.push(existing);
            activeChains.delete(key);
          }
        } else if (
          existing &&
          (existing.origBases.has(pred.origBase) ||
            existing.appliedSeq === pred.origBase)
        ) {
          // Only extend an active chain when the next op proves continuity with
          // the chain's base(s) or exact applied seq — never extend an insert
          // chain across an intervening external edit at an unrelated seq.
          existing.origBases.add(pred.origBase);
          if (pred.appliedSeq > existing.appliedSeq) {
            existing.appliedSeq = pred.appliedSeq;
          }
        } else {
          if (existing) finalizedChains.push(existing);
          activeChains.set(key, {
            entity: pred.entity,
            rowId: pred.rowId,
            origBases: new Set<number>([pred.origBase]),
            appliedSeq: pred.appliedSeq,
            wasInsert: false,
          });
        }
      }
      for (const chain of activeChains.values()) {
        finalizedChains.push(chain);
      }
      for (const chain of finalizedChains) {
        this.mutations.advanceAutoBaseSeq(
          chain.entity,
          chain.rowId,
          chain.origBases,
          chain.appliedSeq,
          chain.wasInsert,
          skipAdvanceIds,
        );
      }

      // Broadcast per-op outcomes BEFORE clearing locally so followers
      // can update their queue status. Filter strictly by current
      // status — pending[i] is the LIVE PendingMutation that markApplied
      // / markFailed just mutated, so `m.status` tells us exactly what
      // happened. Ops that stayed "pending" (server-side in-flight
      // dedupe) get neither — the leader will retry, and a later push
      // will broadcast a real ack.
      const ackedOpIds: string[] = [];
      const failedOps: {
        opId: string;
        error: string;
        code?: string;
        serverSeq?: number;
        serverRow?: Row | null;
        resyncRequired?: boolean;
      }[] = [];
      for (const m of pending) {
        const opId = m.change.op_id;
        if (typeof opId !== "string") continue;
        if (m.status === "applied") {
          ackedOpIds.push(opId);
        } else if (m.status === "failed") {
          failedOps.push({
            opId,
            error: m.error ?? "unknown",
            code: m.errorCode,
            ...(m.serverSeq !== undefined ? { serverSeq: m.serverSeq } : {}),
            ...(m.serverRow !== undefined ? { serverRow: m.serverRow } : {}),
            ...(m.resyncRequired !== undefined ? { resyncRequired: m.resyncRequired } : {}),
          });
        }
      }
      if (ackedOpIds.length > 0) {
        this.broadcastToTabs({ type: "mutations-acked", opIds: ackedOpIds, seqs: ackSeqs });
      }
      if (failedOps.length > 0) {
        this.broadcastToTabs({ type: "mutations-failed", ops: failedOps });
      }
      if (transientQueuedOpIds.length > 0) {
        this.broadcastToTabs({ type: "mutations-queued", opIds: transientQueuedOpIds });
      }

      this.mutations.clear();

      // Recovery: if the server reported an invalid/evicted log lifetime
      // (`resync_required`), atomically reset and rebuild from seq 0 so our
      // cursor and `logEpoch` re-align with the live server. Otherwise trigger
      // a catch-up pull when any applied or conflicting seq is ahead of our cursor.
      if (needsReplicaResync) {
        void this.resyncReplicaForRecovery();
      } else if (Math.max(maxAppliedSeq, maxConflictSeq) > this.cursor.last_seq) {
        // Fire-and-forget — pull() is internally serialized via
        // inFlightPull so concurrent triggers from WS + this branch
        // coalesce.
        void this.pull();
      }
      if (transientQueuedOpIds.length > 0) {
        const attempt = this.pushFailureCount;
        this.pushFailureCount += 1;
        const delayMs = Math.min(30_000, 1000 * 2 ** Math.min(attempt, 5));
        this.schedulePushRetry(delayMs);
      } else if (hasInFlightDedupe) {
        // If any op came back with status="pending" (a concurrent push
        // is still in flight on the server for the same op_id), schedule
        // a retry shortly. The first writer will either Commit (and
        // we'll get the canonical seq on next push, or pick it up via
        // WS rebroadcast) or Fail (the entry is forgotten, our retry
        // takes the Proceed slot). 250ms is short enough that user
        // perception doesn't notice, long enough to not hot-loop. A
        // caller may be waiting on these ops, so it runs in the
        // background too.
        this.schedulePushRetry(250, { inBackground: true });
      }
    } catch (err) {
      // Whole-request failure. CRITICAL distinction:
      //
      //  - TRANSIENT (offline / network drop / 5xx / 429 / 401 / 408):
      //    the server never durably rejected the write. We MUST keep
      //    the mutations `pending` and the optimistic ghost intact, and
      //    retry with backoff. Marking them failed + rolling back here
      //    is what broke offline support — an offline insert vanished
      //    from the UI and was never re-sent (it became `failed`, and
      //    pushInner only ships `pending`). A network `fetch` throw has
      //    NO `.status`, so it lands here as transient. op_id makes the
      //    eventual retry idempotent even if the server HAD committed.
      //
      //  - PERMANENT (400/403/404/409/422): a client error that won't
      //    change on retry (malformed batch, forbidden, gone). Fail +
      //    roll back the optimistic ghost + surface mutations-failed.
      const msg = err instanceof Error ? err.message : String(err);
      const status = (err as { status?: number })?.status;
      const code = (err as { code?: string })?.code;
      if (isPermanentPushError(status)) {
        const failedOps: { opId: string; error: string; code?: string }[] = [];
        for (const m of pending) {
          this.failPushedMutation(m, msg, code);
          const opId = m.change.op_id;
          if (typeof opId === "string") {
            failedOps.push({ opId, error: msg, code });
          }
        }
        if (failedOps.length > 0) {
          this.broadcastToTabs({ type: "mutations-failed", ops: failedOps });
        }
        this.mutations.clear();
        // eslint-disable-next-line no-console
        console.warn(`[sync] /api/sync/push rejected (status ${status}):`, msg);
      } else {
        // Transient: leave the queue + ghosts alone, retry with bounded
        // exponential backoff. Resets on the next response (success or
        // per-op rejection). A 429 also pushes the WS reconnect out so a
        // rate-limited push doesn't drive a tight loop.
        if (status === 429) this.transport?.bumpReconnect(3);
        // The writes stay queued and retry below. Release the callers
        // awaiting them (here and in follower tabs): the optimistic rows
        // are in place, and a later rejection shows up as a failed
        // mutation.
        const queuedOpIds: string[] = [];
        for (const m of pending) {
          this.mutations.settleQueued(m.id);
          queuedOpIds.push(m.id);
        }
        this.broadcastToTabs({ type: "mutations-queued", opIds: queuedOpIds });
        const attempt = this.pushFailureCount;
        this.pushFailureCount += 1;
        const delayMs = Math.min(30_000, 1000 * 2 ** Math.min(attempt, 5));
        // eslint-disable-next-line no-console
        console.warn(
          `[sync] /api/sync/push transient failure (status ${status ?? "offline"}); keeping ${pending.length} mutation(s) pending, retrying in ${delayMs}ms`,
        );
        this.schedulePushRetry(delayMs);
      }
    }
  }

  private cancelPullRetry(): void {
    if (this.pullRetryTimer === null) return;
    clearTimeout(this.pullRetryTimer);
    this.retryTimers.delete(this.pullRetryTimer);
    this.pullRetryTimer = null;
  }

  private schedulePullRetry(ms: number): void {
    this.cancelPullRetry();
    const timer = setTimeout(() => {
      this.retryTimers.delete(timer);
      this.pullRetryTimer = null;
      if (this.running && !this.suspended) void this.pull();
    }, ms);
    this.pullRetryTimer = timer;
    this.retryTimers.add(timer);
  }

  private async withSyncTimeout<T>(
    fn: (signal: AbortSignal) => Promise<T>,
  ): Promise<T> {
    const controller = new AbortController();
    this.activeFetches.add(controller);
    const timeoutMs =
      this.config.requestTimeoutMs ?? DEFAULT_SYNC_REQUEST_TIMEOUT_MS;
    const timer =
      timeoutMs > 0
        ? setTimeout(() => {
            const err = new Error(`Sync request timed out after ${timeoutMs}ms`);
            err.name = "TimeoutError";
            controller.abort(err);
          }, timeoutMs)
        : null;
    try {
      return await fn(controller.signal);
    } finally {
      if (timer !== null) clearTimeout(timer);
      this.activeFetches.delete(controller);
    }
  }

  private cancelPushRetry(): void {
    if (this.pushRetryTimer === null) return;
    clearTimeout(this.pushRetryTimer);
    this.retryTimers.delete(this.pushRetryTimer);
    this.pushRetryTimer = null;
  }

  private schedulePushRetry(ms: number, opts: { inBackground?: boolean } = {}): void {
    this.cancelPushRetry();
    const timer = setTimeout(() => {
      this.retryTimers.delete(timer);
      this.pushRetryTimer = null;
      // A backgrounded engine pushes on foreground or from syncNow().
      if (this.running && (!this.suspended || opts.inBackground)) void this.push();
    }, ms);
    this.pushRetryTimer = timer;
    this.retryTimers.add(timer);
  }

  /** Run `fn` after `ms` unless the engine stops first. A retry from a
   *  stopped engine would otherwise still reach the network. A callback
   *  that sends a request checks `suspended` itself. */
  private later(ms: number, fn: () => void): void {
    const timer = setTimeout(() => {
      this.retryTimers.delete(timer);
      if (this.running) fn();
    }, ms);
    this.retryTimers.add(timer);
  }

  /**
   * Mark a pending mutation as failed AND undo its optimistic ghost
   * in the local replica. Without the rollback step, a server-
   * rejected insert leaves a ghost row that survives indefinitely
   * (reconcile skips rows with pending/failed mutations to avoid
   * sweeping the user's in-flight edit). The exact failure mode is
   * "send a message, the server says no, refresh — the ghost is
   * still there until you find the failed-state UI."
   *
   * Updates can't be rolled back without a pre-update snapshot
   * (not captured today); the user-visible ghost-update sticks
   * until the next reconcile observes the canonical row. Deletes
   * leave a tombstone that should also be cleared, but the current
   * `LocalStore` API doesn't expose the un-tombstone path — flagged
   * for follow-up. Inserts are the dominant case (chat send is an
   * insert; collaborative-edit is an update with a separate CRDT
   * channel) so insert-only rollback is the right shape to ship now.
   */
  private failPushedMutation(
    m: PendingMutation,
    error: string,
    code?: string,
    meta?: { serverSeq?: number; serverRow?: Row | null; resyncRequired?: boolean },
  ): void {
    const wasForwarded = this.forwardedOpIds.delete(m.id);
    const { entity, row_id, kind } = m.change;
    // On CONFLICT with a visible authoritative `serverRow`, apply it to the
    // server row through the per-row freshness check (and verify no newer
    // live event is held in `pullHold` for this row) so a delayed conflict
    // response at seq 12 can never overwrite a live WS/pull event at seq 13
    // for the same row.
    if (
      (kind === "update" || kind === "delete") &&
      code === "CONFLICT" &&
      meta?.serverRow !== undefined &&
      !meta.resyncRequired
    ) {
      const heldNewer =
        meta.serverSeq !== undefined &&
        this.pullHold !== null &&
        this.pullHold.some(
          (ev) =>
            ev.entity === entity &&
            ev.row_id === row_id &&
            ev.seq > meta.serverSeq!,
        );
      if (!heldNewer) {
        this.store.applyConflictSnapshot(entity, row_id, meta.serverRow, meta.serverSeq);
      }
    }
    // The row goes back to the server row with the other writes on it.
    this.store.dropWrite(entity, row_id, m.id);
    this.mutations.markFailed(m.id, error, code, meta);
    if (code === "CONFLICT") {
      this.conflictEpochByOp.set(m.id, m.change.base_epoch ?? this.logEpoch);
    }
    if (
      meta?.resyncRequired === true ||
      (meta?.serverSeq !== undefined &&
        m.change.base_seq !== undefined &&
        meta.serverSeq < m.change.base_seq)
    ) {
      this.resyncRequiredAtGen.set(m.id, this.recoveryGeneration);
    }
    // Fire `onConflict` ONLY on the tab that originated the mutation. A leader
    // processing a forwarded follower mutation delegates `onConflict` to the
    // follower via `mutations-failed`, ensuring a single replacement write
    // across all tabs when `onConflict` invokes `retryWrite`.
    // A copy shown from the stored queue: the tab that sent it reports it.
    if (
      !wasForwarded &&
      !this.mutations.isMirrored(m.id) &&
      code === "CONFLICT" &&
      (kind === "update" || kind === "delete") &&
      this.config.onConflict
    ) {
      try {
        this.config.onConflict({
          opId: m.id,
          entity,
          rowId: row_id,
          kind,
          localData: m.change.data,
          prevRow: m.prevRow,
          baseSeq: m.change.base_seq,
          serverSeq: meta?.serverSeq,
          serverRow: meta?.serverRow,
          resyncRequired: meta?.resyncRequired,
          message: error,
        });
      } catch (err) {
        console.warn("[sync] onConflict handler threw:", err);
      }
    }
  }

  /** Insert a row with optimistic local update.
   *
   *  The row is in the local store before this returns a promise. The
   *  promise resolves with the row id once the server applies the write,
   *  or once the write is queued because the server could not be reached
   *  (offline, 5xx); a queued write that the server rejects later shows up
   *  as a failed mutation. The promise rejects with a
   *  `MutationRejectedError` when the server rejects the write (policy
   *  denial, validation); the optimistic row is removed first.
   *
   *  Invariant: the optimistic ghost and the canonical server row
   *  share a single id. The client mints a Pylon-shaped id, threads
   *  it through the data payload, and the server honors it on the
   *  canonical insert. Test:
   *  `insert_optimistic_ghost_and_server_row_share_id`. */
  async insert(entity: string, data: Row): Promise<string> {
    const id = generateId();
    const dataWithId = { ...data, id };
    const opId = this.queueAndShow(() =>
      this.mutations.add(
        {
          entity,
          row_id: id,
          kind: "insert",
          data: dataWithId,
        },
        undefined,
        this.currentOwner(),
        this.currentOwner() === undefined,
      ),
    );
    await this.sendAndAwait(opId);
    return id;
  }

  /** Push, then wait for the mutation's outcome and for the queue save.
   *  The wait starts before the push so an outcome that lands during the
   *  push is not missed. */
  private async sendAndAwait(opId: string, forwarded?: () => void): Promise<void> {
    const outcome = this.mutations.waitForOutcome(opId);
    // Mark the promise handled: push() can settle it before we await it.
    outcome.catch(() => {});
    // The leader can report the save before the push outcome arrives.
    const savedByLeader = this.mutations.savedElsewhere(opId);
    await this.pushNew([opId]);
    forwarded?.();
    if (!this.isMultiTabLeader) {
      // A follower forwards the write and waits for the leader's verdict.
      // A frozen or dying leader must not hang the caller: after the
      // timeout the write counts as queued (a later verdict still rolls it
      // back and marks it failed).
      const timer = setTimeout(
        () => this.mutations.settleQueued(opId),
        FOLLOWER_OUTCOME_TIMEOUT_MS,
      );
      try {
        await outcome;
      } finally {
        clearTimeout(timer);
      }
    } else {
      await outcome;
    }
    // A write the server has not applied yet is confirmed only once the
    // queue holding it is on disk, so an app kill now cannot lose it.
    await this.writeSaved(savedByLeader);
  }

  /** Update a row with optimistic local update. Settles like `insert`:
   *  rejects with a `MutationRejectedError` (after restoring the prior
   *  value, or the server row on `CONFLICT`) when the server rejects the write. */
  async update(
    entity: string,
    id: string,
    data: Partial<Row>,
    opts?: { baseSeq?: number },
  ): Promise<void> {
    return this.updateAs(this.currentOwner(), entity, id, data, opts);
  }

  /** `update` as the owner `owner` (`undefined` = pending). `forwarded`
   *  runs once a follower sent the write to the leader. */
  private async updateAs(
    owner: string | null | undefined,
    entity: string,
    id: string,
    data: Partial<Row>,
    opts?: { baseSeq?: number },
    forwarded?: () => void,
  ): Promise<void> {
    // The row before the write, for `onConflict` (`prevRow`).
    const before = this.store.get(entity, id);
    const prev = before ? { ...before } : null;
    const autoStamped =
      opts?.baseSeq === undefined && Boolean(this.config.conflictDetection);
    const baseSeq =
      opts?.baseSeq ?? (autoStamped ? this.cursor.last_seq : undefined);
    const opId = this.queueAndShow(() =>
      this.mutations.add(
        {
          entity,
          row_id: id,
          kind: "update",
          data: data as Row,
          ...(baseSeq !== undefined ? { base_seq: baseSeq } : {}),
          ...(baseSeq !== undefined && this.logEpoch ? { base_epoch: this.logEpoch } : {}),
        },
        prev,
        owner,
        owner === undefined,
        undefined,
        autoStamped,
      ),
    );
    await this.sendAndAwait(opId, forwarded);
  }

  /** Delete a row with optimistic local update. Settles like `insert`:
   *  rejects with a `MutationRejectedError` (after restoring the row, or
   *  the server row on `CONFLICT`) when the server rejects the delete. */
  async delete(
    entity: string,
    id: string,
    opts?: { baseSeq?: number },
  ): Promise<void> {
    // The row before the write, for `onConflict` (`prevRow`).
    const before = this.store.get(entity, id);
    const prev = before ? { ...before } : null;
    const autoStamped =
      opts?.baseSeq === undefined && Boolean(this.config.conflictDetection);
    const baseSeq =
      opts?.baseSeq ?? (autoStamped ? this.cursor.last_seq : undefined);
    const opId = this.queueAndShow(() =>
      this.mutations.add(
        {
          entity,
          row_id: id,
          kind: "delete",
          ...(baseSeq !== undefined ? { base_seq: baseSeq } : {}),
          ...(baseSeq !== undefined && this.logEpoch ? { base_epoch: this.logEpoch } : {}),
        },
        prev,
        this.currentOwner(),
        this.currentOwner() === undefined,
        undefined,
        autoStamped,
      ),
    );
    await this.sendAndAwait(opId);
  }

  // -----------------------------------------------------------------------
  // Infinite scroll / cursor pagination
  // -----------------------------------------------------------------------

  /** Load a page of data from an entity with cursor-based pagination. */
  async loadPage(
    entity: string,
    options?: { limit?: number; offset?: number; order?: OrderSpec }
  ): Promise<{ data: Row[]; total: number; hasMore: boolean }> {
    const limit = options?.limit ?? 20;
    const offset = options?.offset ?? 0;

    const filter: Record<string, unknown> = {
      $limit: limit,
      $offset: offset,
    };
    if (options?.order) {
      filter.$order = options.order;
    }

    const resp = await this.request<Row[]>(
      "POST",
      `/api/query/${entity}`,
      filter
    );

    const data = Array.isArray(resp) ? resp : [];
    return {
      data,
      total: data.length, // Server doesn't return total in filtered query
      hasMore: data.length === limit,
    };
  }

  /**
   * Create an infinite query that appends pages.
   * Returns an object with loadMore() and the current accumulated data.
   */
  createInfiniteQuery(entity: string, options?: { pageSize?: number; order?: OrderSpec }) {
    const pageSize = options?.pageSize ?? 20;
    let allRows: Row[] = [];
    let offset = 0;
    let hasMore = true;
    let loading = false;

    const listeners = new Set<() => void>();

    const notify = () => {
      for (const fn of listeners) fn();
    };

    return {
      /** Load the next page. */
      loadMore: async () => {
        if (!hasMore || loading) return;
        loading = true;
        try {
          const page = await this.loadPage(entity, { limit: pageSize, offset, order: options?.order });
          allRows = [...allRows, ...page.data];
          offset += page.data.length;
          hasMore = page.hasMore;
          notify();
        } finally {
          loading = false;
        }
      },
      /** Get current accumulated rows. */
      get data() { return allRows; },
      /** Whether more pages are available. */
      get hasMore() { return hasMore; },
      /** Whether currently loading. */
      get loading() { return loading; },
      /** Subscribe to changes. */
      subscribe: (fn: () => void) => {
        listeners.add(fn);
        return () => listeners.delete(fn);
      },
      /** Reset and start over. */
      reset: () => {
        allRows = [];
        offset = 0;
        hasMore = true;
      },
    };
  }

  /** Get the current cursor position. */
  getCursor(): SyncCursor {
    return { ...this.cursor };
  }

  /** Whether the real-time transport is currently open. True for an
   *  open WebSocket / EventSource and for a running poll loop; false
   *  for a follower tab (no transport) or before start() / after stop(). */
  get connected(): boolean {
    return this.transport?.isOpen() ?? false;
  }

  // -----------------------------------------------------------------------
  // Presence
  // -----------------------------------------------------------------------

  /** Set this client's presence data and broadcast it. */
  setPresence(data: Record<string, unknown>): void {
    this.presenceData = data;
    this.sendWs({
      type: "presence",
      event: "update",
      data: this.presenceData,
    });
  }

  /** Send a topic message to all connected clients. */
  publishTopic(topic: string, data: unknown): void {
    this.sendWs({
      type: "topic",
      topic,
      data,
    });
  }

  /**
   * Subscribe this client to binary CRDT updates for one row. Refcounted
   * so two `useLoroDoc` consumers on the same `(entity, rowId)` don't
   * unsubscribe each other on unmount — only the last `unsubscribeCrdt`
   * call ships the unsubscribe message to the server.
   *
   * The first subscriber for a row sends the `crdt-subscribe` over WS,
   * which prompts the server to ship the current snapshot back as a
   * binary frame so the new tab converges to the latest state.
   *
   * Idempotent at the WS level: re-calling for the same row with no
   * intervening unsubscribe just bumps the refcount.
   */
  subscribeCrdt(entity: string, rowId: string): void {
    this.subscriptions.subscribeCrdt(entity, rowId);
  }

  /**
   * Decrement the refcount for a row. When it hits zero we ship a
   * `crdt-unsubscribe` to the server and forget the row, so a future
   * reconnect won't try to resubscribe.
   *
   * Calling `unsubscribeCrdt` more times than `subscribeCrdt` is a
   * no-op rather than an error — keeps React's StrictMode double-
   * invocation in dev from over-decrementing past zero.
   */
  unsubscribeCrdt(entity: string, rowId: string): void {
    this.subscriptions.unsubscribeCrdt(entity, rowId);
  }

  // -----------------------------------------------------------------------
  // Reactive query subscriptions
  //
  // Convex-shaped: the client mounts `useReactiveQuery(fnName, args)`,
  // the server runs the handler with dep tracking, registers the sub,
  // and pushes the initial result. Whenever a future mutation touches
  // anything in the dep set, the server re-runs the handler and pushes
  // the new result. The handler always re-runs under the subscriber's
  // original auth context — not the mutating user's — so policy gates
  // applied at first run apply on every re-run.
  // -----------------------------------------------------------------------

  /**
   * Register a reactive query subscription. The caller-minted `sub_id`
   * is used by the React hook to dispatch result/error pushes to the
   * right component. Returns nothing — push handling is async via the
   * registered handler.
   *
   * Idempotent: re-calling with the same `sub_id` replaces the prior
   * handler + spec. Useful when args change and the hook re-registers.
   *
   * The actual subscribe message goes over the WS — works only when
   * the socket is open. When called before the WS opens (initial
   * mount during start()), the spec is still recorded and gets sent
   * on `ws.onopen`'s re-registration sweep.
   */
  subscribeReactive(
    sub_id: string,
    fn_name: string,
    args: unknown,
    handler: (msg: ReactiveMessage) => void,
  ): void {
    this.subscriptions.subscribeReactive(sub_id, fn_name, args, handler);
  }

  /** Tear down a reactive subscription. Sends the unsubscribe to the
   *  server and clears local state. No-op for unknown sub_ids — React
   *  StrictMode double-unmount won't error. */
  unsubscribeReactive(sub_id: string): void {
    this.subscriptions.unsubscribeReactive(sub_id);
  }

  /** Send a JSON message via the active transport. No-op when no
   *  transport exists (follower tab) or the transport doesn't support
   *  uplink (SSE, polling). Subscribe / presence / topic / ping frames
   *  all route here. */
  private sendWs(msg: unknown): void {
    this.transport?.send(msg);
  }

  // -----------------------------------------------------------------------
  // Room presence subscriptions
  //
  // Replaces the SDK's per-component `setInterval(GET /api/rooms/<room>,
  // 5s)` polling loop. Wire shape (server v0.3.214+):
  //
  //   client → server:
  //     { type: "room-subscribe",   room: "channel:foo" }
  //     { type: "room-unsubscribe", room: "channel:foo" }
  //   server → client:
  //     { type: "room-snapshot", room, members: [...] }
  //     { type: "room-update",   room, action: "join"|"leave"|"presence"|"broadcast",
  //                                          member?, data? }
  //     { type: "error", code: "NOT_IN_ROOM", room }   // server gate
  //
  // The actual `POST /api/rooms/join` still happens over HTTP (it carries
  // initial presence + identity, returns the snapshot). This API only
  // moves the "stay subscribed to membership deltas" loop off polling
  // and onto the WS push channel. setPresence + broadcast also stay on
  // HTTP for now — the WS-RPC envelope for those lands in v0.3.217.
  // -----------------------------------------------------------------------

  /**
   * Subscribe to a room's membership over WebSocket. The callback fires
   * whenever the room's `members` list OR `error` state changes — read
   * the current snapshot via `getRoomMembers(roomId)` and the latest
   * error via `getRoomError(roomId)` inside the callback.
   *
   * Refcounted: multiple subscribers for the same `roomId` share one
   * `room-subscribe` on the wire. Returns an unsubscribe function;
   * the last unsubscribe ships `room-unsubscribe`.
   *
   * Follower tabs forward the register / unregister over the multi-tab
   * channel so the leader's WS carries one subscribe per room across
   * the whole origin. Inbound snapshot / update / error envelopes land
   * on the leader's WS and the leader fans them out cross-tab so each
   * follower's local registry routes to its own subscribers.
   *
   * Idempotent w.r.t. wire frames: a re-subscribe with no intervening
   * full unsubscribe doesn't re-send `room-subscribe`. ServerSubscriptions-
   * style replay on reconnect is built in — the registry resends
   * `room-subscribe` for every active room on WS reopen.
   */
  subscribeRoom(roomId: string, callback: RoomSubscriber): () => void {
    if (this.isMultiTabLeader) {
      // Leader path: register against the local registry which owns
      // the wire. If a follower had already forwarded this room, the
      // WS sub is already alive — `register()` short-circuits the
      // re-send via the registry's first-add gate.
      return this.rooms.register(roomId, callback);
    }
    // Follower path: register locally for callback routing, then ask
    // the leader to subscribe on our behalf (only on first local
    // subscriber for the room — multiple mounts in the same follower
    // tab share one `room-sub-register`, mirroring the leader-side
    // ServerSubscriptions first-add gate). The leader echoes snapshots
    // / updates / errors back over the broadcast channel and our local
    // registry's notify() fires our callback.
    const hadRoomBefore = this.rooms.has(roomId);
    const unsubscribe = this.rooms.register(roomId, callback);
    if (!hadRoomBefore) {
      this.broadcastToTabs({
        type: "room-sub-register",
        room: roomId,
      });
    }
    return () => {
      unsubscribe();
      // If this was the LAST subscriber on this tab for the room,
      // tell the leader so it can drop us from the forwarder set.
      if (!this.rooms.has(roomId)) {
        this.broadcastToTabs({
          type: "room-sub-unregister",
          room: roomId,
        });
      }
    };
  }

  /**
   * Subscribe to BROADCAST MESSAGES relayed through a room (the
   * payloads sent via `POST /api/rooms/broadcast` / `useRoom`'s
   * `broadcast()`). Same refcounted wire-subscription and leader /
   * follower routing as `subscribeRoom` — the two channels share one
   * `room-subscribe` per room per origin.
   *
   * The callback receives `{ topic, payload, from }` where `from` is
   * the server-stamped sender user id (own broadcasts echo back —
   * filter on `from` if unwanted). Returns an unsubscribe function.
   */
  subscribeRoomMessages(
    roomId: string,
    callback: (message: import("./room-subscriptions").RoomMessage) => void,
  ): () => void {
    if (this.isMultiTabLeader) {
      return this.rooms.registerMessages(roomId, callback);
    }
    // Follower path mirrors subscribeRoom: register locally for
    // routing, ask the leader to hold the wire sub on first add.
    const hadRoomBefore = this.rooms.has(roomId);
    const unsubscribe = this.rooms.registerMessages(roomId, callback);
    if (!hadRoomBefore) {
      this.broadcastToTabs({ type: "room-sub-register", room: roomId });
    }
    return () => {
      unsubscribe();
      if (!this.rooms.has(roomId)) {
        this.broadcastToTabs({ type: "room-sub-unregister", room: roomId });
      }
    };
  }

  /** Force-unsubscribe every local subscriber of a room and ship a
   *  `room-unsubscribe`. Used by the `useRoom` hook's manual `leave()`
   *  action so a deliberate exit propagates to the server immediately. */
  unsubscribeRoom(roomId: string): void {
    this.rooms.unregisterRoom(roomId);
    if (!this.isMultiTabLeader) {
      this.broadcastToTabs({
        type: "room-sub-unregister",
        room: roomId,
      });
    }
  }

  /** Re-send `room-subscribe` for a room this tab is subscribed to and
   *  clear its error. Call after rejoining the room over HTTP following a
   *  `NOT_IN_ROOM` error; the server replies with a fresh snapshot. A
   *  follower asks the leader, which owns the wire subscription. */
  resubscribeRoom(roomId: string): void {
    if (this.isMultiTabLeader) {
      this.rooms.resubscribe(roomId);
      return;
    }
    this.broadcastToTabs({ type: "room-sub-resubscribe", room: roomId });
  }

  /** Read the current cached members snapshot for `roomId`. Returns
   *  `null` when no snapshot has landed yet (distinct from `[]` for
   *  an empty room). */
  getRoomMembers(roomId: string): RoomMember[] | null {
    return this.rooms?.members(roomId) ?? null;
  }

  /** Read the latest error for `roomId` (e.g. NOT_IN_ROOM). null when
   *  none. */
  getRoomError(roomId: string): RoomError | null {
    return this.rooms?.error(roomId) ?? null;
  }

  /** Active transport kind. Used by the `useRoom` hook to decide
   *  between WS push and HTTP polling fallback — only the WS transport
   *  supports the room-subscribe push protocol; SSE and polling fall
   *  back to the legacy 5s GET /api/rooms/<room>. */
  getActiveTransportType(): TransportType {
    return this.transportKind();
  }

  /** True when the active transport is a WebSocket AND the socket is
   *  currently open. The `useRoom` hook gates its WS-push path on this
   *  — when false, fall back to polling. */
  isWebSocketConnected(): boolean {
    return this.transportKind() === "websocket" && this.connected;
  }

  /** Resolved transport kind, with the websocket default applied. */
  private transportKind(): TransportKind {
    return this.config.transport ?? "websocket";
  }

  /** Build the host surface the transport calls back into. One object
   *  shared across transport lifetime — the engine fields it reads (
   *  config, transport state, callbacks) are stable references. */
  private transportHost(): TransportHost {
    return {
      baseUrl: this.config.baseUrl,
      wsUrl: this.config.wsUrl,
      ...(this.config.relay ? { getRelayTarget: () => this.fetchRelayTarget() } : {}),
      pingIntervalMs: this.config.pingIntervalMs,
      pongTimeoutMs: this.config.pongTimeoutMs,
      connectTimeoutMs: this.config.connectTimeoutMs,
      reconnectDelayMs: this.config.reconnectDelay,
      pollIntervalMs: this.config.pollInterval,
      getToken: () => this.currentToken() ?? undefined,
      isLeader: () => this.isMultiTabLeader,
      // A backgrounded engine reconnects nothing until enterForeground().
      isRunning: () => this.running && !this.suspended,
      onChangeEvent: (ev) => {
        void this.enqueueApply([ev]);
      },
      onJsonMessage: (msg) => this.dispatchInboundMessage(msg),
      onBinaryFrame: (bytes) => this.dispatchBinaryFrame(bytes),
      onConnected: () => {
        // Re-send every active server-subscription (CRDT rows,
        // reactive queries, future kinds) across the new socket. The
        // server purges per-client subscription state on disconnect,
        // so without this resync the subscriber's first event would
        // never arrive.
        this.serverSubs.replay();
        // Room subscriptions live in their own registry (not under
        // serverSubs) because they carry per-room state (members
        // snapshot, error). Replay them on the same beat so the
        // server starts pushing room-snapshot/room-update again for
        // every room the user is still subscribed to.
        this.rooms.replay();
        // Pull-on-open catches every event broadcast in the gap
        // between the prior pull() returning and the socket actually
        // opening. Reconcile fires after the pull since pull is the
        // cheap incremental path; reconcile is the server-truth
        // backstop for anything pull couldn't replay.
        //
        // Cold-load fast path: if pull just hydrated a full snapshot
        // from cursor=0, the snapshot already returned every row
        // visible under current policy. The reconcile pass that would
        // normally follow is pure waste — same rows, second time,
        // ~60ms × N entities. Skip it once; visibility-change and
        // reconnect-after-disconnect paths invoke reconcile() directly
        // (not gated by this flag) so the safety net still triggers.
        void this.openConnection().then((ok) => {
          if (ok) return this.connectionSynced();
        });
      },
      onDisconnected: (info) => {
        if (info?.resyncRequired) this.resyncAfterReconnect = true;
        // The transport's own reconnect loop drives the recovery; the
        // connection-status flip already happened inside the transport.
        // Record the gap: the next automatic sweep may be due.
        this.offlineSinceMatch = true;
        this.closeConnection();
      },
      onMalformedFrame: () => this.onMalformedFrame(),
      setStatus: (s) => this.setConnectionStatus(s),
      performPollTick: async () => {
        if (this.pushRetryTimer === null) await this.push();
        await this.pull();
      },
      performReconnectPull: async () => {
        // Wrapped in try so a transient pull failure doesn't kill the
        // reconnect chain; the next attempt will retry.
        try {
          await this.pull();
        } catch {
          /* best-effort */
        }
      },
    };
  }

  /** Dispatch a typed JSON envelope inbound from the transport. The
   *  transport already filtered out ChangeEvents (those go through
   *  onChangeEvent → enqueueApply). Anything else lands here. */
  private dispatchInboundMessage(msg: Record<string, unknown>): void {
    if (msg.type === "sync-ready") {
      this.onSyncReady(msg.ordered === 1);
      return;
    }
    // Presence event.
    if (msg.type === "presence") {
      this.store.notify();
      return;
    }

    // Server-driven revocation: a subscriber whose read policy was
    // revoked mid-session for a specific row. Drop the row from the
    // local replica at the current cursor seq so the tombstone
    // supersedes any racing late-arriving WS update for the same
    // row, and notify any LoroDoc subscriber (registered via
    // `addRowEvictionListener`) so collaborative doc handles unmount
    // cleanly.
    //
    // Distinct from a regular Delete change event because this
    // envelope has no global seq — the row's underlying data hasn't
    // been deleted, only the recipient's visibility of it. Other
    // subscribers (with matching policy) keep their row intact.
    if (
      msg.type === "row-revoked" &&
      typeof msg.entity === "string" &&
      typeof msg.row_id === "string"
    ) {
      const revokeSeq =
        typeof msg.seq === "number" && msg.seq > 0
          ? (msg.seq as number)
          : this.cursor.last_seq;
      this.handleRowRevocation(msg.entity, msg.row_id, revokeSeq);
      return;
    }

    // Session mutated server-side. Fires for select-org / clear-org
    // / session revoke — every tab connected as this user gets the
    // envelope (cross-machine too via the cluster bus). Trigger a
    // fresh /api/auth/me read which updates the cached session AND,
    // on tenant flip, resets the replica so stale rows from the
    // previous tenant disappear.
    // A change elsewhere (a share, an unshare, a folder membership)
    // changed which rows of these entities this user may read, without a
    // change event for the rows themselves. Reconcile them.
    if (msg.type === "sync-reconcile" && Array.isArray(msg.entities)) {
      const entities = msg.entities.filter((e): e is string => typeof e === "string");
      if (entities.length > 0) this.queuePendingReconcile(entities);
      return;
    }

    if (msg.type === "session-changed") {
      void this.notifySessionChanged();
      return;
    }

    // Room push: snapshot / update / error envelopes from the WS.
    // Leader receives them on its socket and routes through the local
    // registry; if any follower forwarded a sub for the room, fan the
    // envelope out cross-tab so follower-local registries pick up the
    // same state. The followers receive `room-fanout-*` envelopes
    // through the orchestrator and apply them to their own registries.
    if (msg.type === "room-snapshot" && typeof msg.room === "string") {
      const room = msg.room;
      const members = Array.isArray(msg.members)
        ? (msg.members as RoomMember[])
        : [];
      this.rooms.applySnapshot(room, members);
      if ((this.roomForwarders.get(room)?.size ?? 0) > 0) {
        this.broadcastToTabs({
          type: "room-fanout-snapshot",
          room,
          members,
        });
      }
      return;
    }
    if (msg.type === "room-update" && typeof msg.room === "string") {
      const room = msg.room;
      const action = msg.action as
        | "join"
        | "leave"
        | "presence"
        | "broadcast"
        | undefined;
      if (!action) return;
      const member = (msg.member as RoomMember | undefined) ?? undefined;
      const data = msg.data;
      this.rooms.applyUpdate(room, action, member, data);
      if ((this.roomForwarders.get(room)?.size ?? 0) > 0) {
        this.broadcastToTabs({
          type: "room-fanout-update",
          room,
          action,
          member,
          data,
        });
      }
      return;
    }
    // The server removed us from a room tied to a row we may no longer
    // read. It stops sending the room's events; clear the members and tell
    // the hook, which stops rejoining.
    if (msg.type === "room-revoked" && typeof msg.room === "string") {
      const room = msg.room;
      const error: RoomError = { code: "ROOM_REVOKED" };
      this.rooms.applySnapshot(room, []);
      this.rooms.applyError(room, error);
      if ((this.roomForwarders.get(room)?.size ?? 0) > 0) {
        this.broadcastToTabs({ type: "room-fanout-snapshot", room, members: [] });
        this.broadcastToTabs({ type: "room-fanout-error", room, error });
      }
      return;
    }
    if (
      msg.type === "error" &&
      typeof msg.room === "string" &&
      typeof msg.code === "string"
    ) {
      // Server-side gate failure on a room subscribe. Surface to the
      // hook via the registry so the React side can render an error
      // state. Server only emits this in the `room-subscribe` reject
      // path right now, but the dispatch is keyed by `code` so future
      // error codes (rate-limited, room-full, etc.) route here too.
      const room = msg.room;
      const code: RoomErrorCode =
        msg.code === "NOT_IN_ROOM" || msg.code === "ROOM_FORBIDDEN" ? msg.code : "UNKNOWN";
      const error: RoomError = {
        code,
        message: typeof msg.message === "string" ? msg.message : undefined,
      };
      this.rooms.applyError(room, error);
      if ((this.roomForwarders.get(room)?.size ?? 0) > 0) {
        this.broadcastToTabs({
          type: "room-fanout-error",
          room,
          error,
        });
      }
      return;
    }

    // Reactive query push: the server-side ReactiveRegistry re-ran a
    // subscribed handler and the result hash changed. Route to the
    // local handler if we own the subscription AND forward to follower
    // tabs via the multi-tab channel so a follower's
    // `useReactiveQuery` handler fires too.
    if (msg.type === "reactive-result" && typeof msg.sub_id === "string") {
      const payload = { kind: "result" as const, result: msg.result };
      this.subscriptions.handleReactiveMessage(msg.sub_id, payload);
      this.broadcastToTabs({
        type: "reactive-msg",
        sub_id: msg.sub_id,
        payload,
      });
      return;
    }
    if (msg.type === "reactive-error" && typeof msg.sub_id === "string") {
      const errPayload = {
        kind: "error" as const,
        code: typeof msg.code === "string" ? msg.code : "REACTIVE_ERROR",
        message: typeof msg.message === "string" ? msg.message : "",
      };
      this.subscriptions.handleReactiveMessage(msg.sub_id, errPayload);
      this.broadcastToTabs({
        type: "reactive-msg",
        sub_id: msg.sub_id,
        payload: errPayload,
      });
      return;
    }
  }

  /** Route a binary frame to local consumers AND, when at least one
   *  follower tab forwarded a CRDT sub, mirror over the multi-tab
   *  channel so followers see Loro updates too. */
  private dispatchBinaryFrame(bytes: Uint8Array): void {
    const route = crdtFrameRoute(bytes);
    for (const handler of this.binaryHandlers) {
      try {
        handler(bytes);
      } catch (err) {
        console.warn("[sync] binary handler threw:", err);
      }
    }
    // Known CRDT frames need a follower subscribed to this row.
    // Other binary formats retain the general follower fallback.
    if (route
      ? this.subscriptions.hasCrdtForwardersFor(route.entity, route.rowId)
      : this.subscriptions.hasCrdtForwarders()) {
      this.broadcastToTabs({ type: "binary", bytes });
    }
  }

  private async request<T>(
    method: string,
    path: string,
    body?: unknown,
    tokenOverride?: string | null,
  ): Promise<T> {
    const headers: Record<string, string> = {};
    if (body) headers["Content-Type"] = "application/json";
    // Prefer the token explicitly configured on the engine; fall back to
    // the conventional localStorage key that `@pylonsync/react`'s auth
    // helpers store. Without this fallback, the sync engine runs as an
    // anonymous caller and gets rate-limited into a 429 reconnect storm
    // once the anon bucket fills.
    const token =
      tokenOverride !== undefined
        ? tokenOverride ?? undefined
        : this.config.token ??
          this.storage.get(this.tokenStorageKey()) ??
          undefined;
    if (token) headers["Authorization"] = `Bearer ${token}`;

    // credentials: "include" so cookie-auth apps (Yapless and any other
    // app relying on the `<app>_session` cookie pylon sets at login)
    // actually authenticate on /api/sync/pull + /api/entities/<E>/cursor.
    // Without it the pull goes anonymous, every policy default-denies,
    // and the response is `{changes: []}` even when the same browser
    // session can read every row via the entity API. Reported in
    // Repro C against v0.3.131; closed in v0.3.134.
    return this.withSyncTimeout(async (signal) => {
      const res = await fetch(`${this.config.baseUrl}${path}`, {
        method,
        headers,
        credentials: "include",
        body: body ? JSON.stringify(body) : undefined,
        signal,
      });
      this.observeBearerVerdict(res, token);

      if (!res.ok) {
        // Surface the status so the caller can distinguish transient
        // (429/503) from permanent (400/404) failures — the reconnect
        // loop uses this to decide whether to back off.
        const err = new Error(`Sync request failed: ${res.status}`) as Error & {
          status?: number;
          code?: string;
        };
        err.status = res.status;
        // Carry the server's error envelope ({ error: { code, message } })
        // so a rejected push can tell the caller why.
        try {
          const body = (await res.json()) as {
            error?: { code?: string; message?: string };
          };
          if (typeof body?.error?.code === "string") err.code = body.error.code;
          if (typeof body?.error?.message === "string") {
            err.message = body.error.message;
          }
        } catch {
          // Not JSON (proxy error page, empty body): keep the status text.
        }
        throw err;
      }

      return res.json() as Promise<T>;
    });
  }
}

/** Default timeout for SyncEngine HTTP requests (ms). */
const DEFAULT_SYNC_REQUEST_TIMEOUT_MS = 15_000;
/** The shortest wait before a failed pull is retried. */
const MIN_PULL_RETRY_MS = 250;

// ---------------------------------------------------------------------------
// SSR / Hydration types
// ---------------------------------------------------------------------------

/** How long a follower tab's insert/update/delete waits for the leader's
 *  verdict before it resolves as queued. */
const FOLLOWER_OUTCOME_TIMEOUT_MS = 5_000;

/** A delete the server applied, as `mutations-acked` sends it. */

/** A rejected write, as `mutations-failed` sends it to other tabs. */
type WriteFailure = {
  opId: string;
  error: string;
  code?: string;
  serverSeq?: number;
  serverRow?: Row | null;
  resyncRequired?: boolean;
};
/** ms a leader waits before it claims back a stored queue another tab
 *  claimed. */
const QUEUE_RECLAIM_MS = 1_000;

/** Live change frames queued for one apply step (see `enqueueApply`). */
interface LiveBatch {
  changes: ChangeEvent[];
  fromBroadcast: boolean;
  /** `replicaEpoch` when the batch opened. */
  epoch: number;
  promise: Promise<void>;
}

/** Data shape for hydrating the client from server-rendered content. */
export interface HydrationData {
  /** Map of entity name -> rows fetched on the server. */
  entities: Record<string, Record<string, unknown>[]>;
  /** The sync cursor at the time of server fetch. */
  cursor?: SyncCursor;
}

/**
 * Server-side helper: fetch entities from the pylon API and return
 * hydration data that can be passed to the client's SyncEngine.hydrate().
 *
 * Use this in Next.js server components, getServerSideProps, or route handlers.
 */
export async function getServerData(
  baseUrl: string,
  entities: string[],
  options?: { token?: string }
): Promise<HydrationData> {
  const headers: Record<string, string> = {};
  if (options?.token) {
    headers["Authorization"] = `Bearer ${options.token}`;
  }

  const entityData: Record<string, Record<string, unknown>[]> = {};

  for (const entity of entities) {
    try {
      const res = await fetch(`${baseUrl}/api/entities/${entity}`, { headers });
      if (res.ok) {
        entityData[entity] = (await res.json()) as Record<string, unknown>[];
      } else {
        entityData[entity] = [];
      }
    } catch {
      entityData[entity] = [];
    }
  }

  // Get current sync cursor.
  let cursor: SyncCursor = { last_seq: 0 };
  try {
    const res = await fetch(`${baseUrl}/api/sync/pull?since=0&limit=0`, { headers });
    if (res.ok) {
      const pull = (await res.json()) as PullResponse;
      cursor = pull.cursor;
    }
  } catch {
    // Use beginning cursor.
  }

  return { entities: entityData, cursor };
}

/** @deprecated The engine no longer caches binary frames. */
export const LAST_CRDT_FRAMES_MAX = 64;

/**
 * Header-only peek at a binary CRDT frame: returns `"entity|rowId"` for
 * a SNAPSHOT frame, null for anything else (updates, foreign binary,
 * truncated bytes). Mirrors the layout of
 * `crates/router::encode_crdt_frame` / `@pylonsync/loro`'s wire.ts:
 *
 *   [type: u8] [entity_len: u16 BE] [entity utf8]
 *   [row_id_len: u16 BE] [row_id utf8] [payload]
 *
 * The layout is defined canonically in crates/router/src/lib.rs
 * (CRDT_FRAME_SNAPSHOT / encode_crdt_frame) — if it changes there,
 * this parser and the Swift one change with it.
 *
 * The engine still treats the PAYLOAD as opaque — this reads only the
 * routing header. A snapshot type does not prove the payload is complete.
 */
export function crdtFrameKey(bytes: Uint8Array): string | null {
  const route = crdtFrameRoute(bytes);
  return route?.snapshot ? `${route.entity}|${route.rowId}` : null;
}

const crdtHeaderDecoder = new TextDecoder("utf-8", { fatal: true });

function crdtFrameRoute(bytes: Uint8Array): { entity: string; rowId: string; snapshot: boolean } | null {
  if (bytes.length < 5 || (bytes[0] !== 0x10 && bytes[0] !== 0x11)) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const entityLen = view.getUint16(1, false);
  const entityEnd = 3 + entityLen;
  if (entityLen === 0 || entityEnd + 2 > bytes.length) return null;
  const rowIdLen = view.getUint16(entityEnd, false);
  const rowIdEnd = entityEnd + 2 + rowIdLen;
  if (rowIdLen === 0 || rowIdEnd > bytes.length) return null;
  try {
    return {
      entity: crdtHeaderDecoder.decode(bytes.subarray(3, entityEnd)),
      rowId: crdtHeaderDecoder.decode(bytes.subarray(entityEnd + 2, rowIdEnd)),
      snapshot: bytes[0] === 0x10,
    };
  } catch {
    return null;
  }
}

function rowsDiffer(a: Row, b: Row): boolean {
  return stableStringify(a) !== stableStringify(b);
}

/**
 * Is a whole-request push failure PERMANENT (the write was durably
 * rejected and won't succeed on retry) vs TRANSIENT (offline / server
 * hiccup / rate limit — retry will eventually land)?
 *
 *  - `undefined` status = a `fetch` network throw (offline, DNS, CORS,
 *    connection reset) → transient.
 *  - 400/403/404/409/422 = client errors that are stable across retries
 *    (malformed batch, forbidden, gone, conflict, unprocessable) →
 *    permanent.
 *  - everything else (5xx, 429 rate-limit, 408 timeout, 401 needs
 *    re-auth, 502/503/504) → transient: keep the mutation queued and
 *    retry. Per-op policy rejections do NOT come through here — they
 *    arrive as a 200 with per-op `results`, handled on the success path.
 */
function isPermanentPushError(status?: number): boolean {
  if (status === undefined) return false;
  return (
    status === 400 ||
    status === 403 ||
    status === 404 ||
    status === 409 ||
    status === 422
  );
}

function stableStringify(value: unknown): string {
  if (value === null || typeof value !== "object") return JSON.stringify(value);
  if (Array.isArray(value)) {
    return "[" + value.map((v) => stableStringify(v)).join(",") + "]";
  }
  const obj = value as Record<string, unknown>;
  const keys = Object.keys(obj).sort();
  const parts = keys.map(
    (k) => JSON.stringify(k) + ":" + stableStringify(obj[k]),
  );
  return "{" + parts.join(",") + "}";
}

// ---------------------------------------------------------------------------
// Convenience factory
// ---------------------------------------------------------------------------

/**
 * One-shot guard: detect the most common production misconfig — a
 * deployed app running on HTTPS with `baseUrl` still pointing at a
 * `localhost` API. Symptom in the wild: blank screen, "Failed to
 * fetch" in DevTools, browser blocking mixed-content WS upgrades.
 *
 * The check fires once per page load and is browser-only (server-
 * side renders see localhost as a legitimate target). It's a loud
 * `console.error` block — surfaces in DevTools, Vercel deploy logs,
 * and Sentry-style trackers — but doesn't throw, so existing apps
 * can't lock up on a misconfigured deploy.
 */
let warnedMisconfig = false;
function warnIfMisconfigured(baseUrl: string): void {
  if (warnedMisconfig) return;
  if (typeof window === "undefined") return;
  const pageHttps = window.location?.protocol === "https:";
  const apiLocalhost =
    /^https?:\/\/(localhost|127\.0\.0\.1|0\.0\.0\.0)(:|\/|$)/.test(baseUrl);
  if (!pageHttps || !apiLocalhost) return;
  warnedMisconfig = true;
  // eslint-disable-next-line no-console
  console.error(
    "[pylon] Misconfigured deployment:\n" +
      "  Page is on " + window.location.origin + " (https)\n" +
      "  Pylon baseUrl is " + baseUrl + " (localhost)\n" +
      "\n" +
      "Likely cause: NEXT_PUBLIC_PYLON_URL (or your framework's equivalent)\n" +
      "is unset in this deployment. The client falls back to localhost,\n" +
      "and every API request fails with 'Failed to fetch'.\n" +
      "\n" +
      "Fix: set NEXT_PUBLIC_PYLON_URL=https://<your-pylon-host> in the\n" +
      "deployment env, then redeploy. If your dashboard proxies /api/*\n" +
      "to the backend same-origin, set it to '' (empty string) instead.",
  );
}

/**
 * Create a sync engine connected to the pylon backend.
 *
 * Default `baseUrl` resolution order:
 *  1. Explicit `baseUrl` argument — wins always.
 *  2. `window.location.origin` when running in a browser — same-origin
 *     deployments (Next.js + Vercel rewrites, embedded SPA, etc.) want
 *     this and forgetting to pass it should NOT silently leak
 *     `localhost:4321` requests in production.
 *  3. `http://localhost:4321` — the `pylon dev` default for SSR /
 *     non-browser callers (Node scripts, tests).
 */
export function createSyncEngine(
  baseUrl?: string,
  options?: Partial<SyncEngineConfig>,
): SyncEngine {
  // `??` would treat an empty string as "set" — but `init({ baseUrl: "" })`
  // is the intuitive "use page origin" incantation and must fall back. Use
  // `||` so undefined/null/"" all route to the auto-detected origin.
  const explicit = baseUrl && baseUrl.length > 0 ? baseUrl : undefined;
  const resolved =
    explicit ??
    (typeof window !== "undefined" && window.location?.origin
      ? window.location.origin
      : "http://localhost:4321");
  return new SyncEngine({
    pageSession: explicit === undefined && options?.token === undefined,
    ...(options ?? {}),
    baseUrl: resolved,
  });
}

/** Rough size of a held change, for the hold's byte limit. */
function approximateBytes(change: ChangeEvent): number {
  return 64 + (change.data == null ? 0 : JSON.stringify(change.data).length);
}
