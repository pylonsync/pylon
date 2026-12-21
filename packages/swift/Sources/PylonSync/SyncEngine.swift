import Foundation
import PylonClient

#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

public struct SyncEngineConfig: Sendable {
    public var baseURL: URL
    /// Override for the WebSocket URL. Defaults to `/api/sync/ws` on the
    /// `baseURL` origin (`wss` for `https`), which the server accepts on its
    /// main port. Set this when the WebSocket is on a different host or port.
    public var wsURL: URL?
    /// Override for the SSE endpoint. Falls back to `baseURL` host with
    /// port + 2 and path `/events` (matches `pylon dev` convention).
    public var sseURL: URL?
    public var transport: TransportType
    public var pollInterval: TimeInterval
    /// Base delay for the exponential backoff, in seconds. Default 1s.
    public var reconnectBaseDelay: TimeInterval
    public var appName: String
    /// Keep the local replica across ORG switches (same user). Default
    /// `true`: a tenant flip wipes the replica and re-bootstraps, because
    /// tenant-scoped read policies mean the visible set genuinely changed.
    /// Set `false` ONLY when every synced entity's read policy is
    /// MEMBERSHIP-scoped (`exists(OrgMember ...)`): then the replica is
    /// valid across all the user's orgs, and an org switch keeps every
    /// row and reconciles in the background instead of wiping. USER flips
    /// (login/logout) always wipe regardless. Parity with the TS engine's
    /// `resetOnTenantFlip`.
    public var resetOnTenantFlip: Bool
    /// Connect the live-event socket through the Durable Object sync
    /// relay instead of the machine's own WS. The engine fetches a
    /// signed connect target from `GET /api/sync/relay-token` before
    /// each connect (fresh token every reconnect). Pull/push/mutations
    /// still go to `baseURL`; the relay carries change events only —
    /// room, CRDT, and reactive subscriptions need the direct machine
    /// WS. Parity with the TS engine's `relay` config.
    public var relay: Bool
    /// Follow the app's lifecycle on iOS, iPadOS, tvOS and visionOS. When
    /// the app goes to the background, the engine sends queued writes,
    /// saves its cursor and closes the live connection. When the app
    /// comes back, it pulls and connects again at once, without backoff.
    /// It also reconnects when the network comes back. Default `true`. Set
    /// `false` to call `enterBackground()` and `enterForeground()` yourself.
    public var followsAppLifecycle: Bool
    /// While a live connection is open, pull every `liveCatchUpInterval`
    /// to 1.5 times that, in seconds. The pull reads a change the server
    /// committed but the connection lost, when no later change shows the
    /// gap. Default 60. 0, a negative number or `.infinity` turns it off;
    /// values above about 16 days are capped. Parity with the TS engine's
    /// `liveCatchUpIntervalMs`.
    public var liveCatchUpInterval: TimeInterval

    public enum TransportType: String, Sendable {
        case websocket
        case sse
        case poll
    }

    public init(
        baseURL: URL,
        wsURL: URL? = nil,
        sseURL: URL? = nil,
        transport: TransportType = .websocket,
        pollInterval: TimeInterval = 1.0,
        reconnectBaseDelay: TimeInterval = 1.0,
        appName: String = "default",
        resetOnTenantFlip: Bool = true,
        relay: Bool = false,
        followsAppLifecycle: Bool = true,
        liveCatchUpInterval: TimeInterval = 60
    ) {
        self.baseURL = baseURL
        self.wsURL = wsURL
        self.sseURL = sseURL
        self.transport = transport
        self.pollInterval = pollInterval
        self.reconnectBaseDelay = reconnectBaseDelay
        self.appName = appName
        self.resetOnTenantFlip = resetOnTenantFlip
        self.relay = relay
        self.followsAppLifecycle = followsAppLifecycle
        self.liveCatchUpInterval = liveCatchUpInterval
    }
}

/// Coordinates pull, push, local store, mutation queue, and the realtime
/// transport. Mirrors `SyncEngine` from `packages/sync/src/index.ts` —
/// same wire formats, same identity-flip detection, same circuit breakers.
///
/// Call `start()` to boot, `stop()` to tear down. Insert/update/delete
/// methods write optimistically and replicate via the queue. Subscribe via
/// `store.subscribe(_:)` to react to changes.
public actor SyncEngine {
    public let config: SyncEngineConfig
    public let store: LocalStore
    public let mutations: MutationQueue
    public let client: PylonClient

    /// Stable per-client identifier. Persisted via the storage adapter so
    /// reloads get the same id.
    public let clientId: String

    private(set) var cursor: SyncCursor = SyncCursor()

    private var running = false
    /// Set by `stop()`, cleared by `start()`. Delayed push / pull retries
    /// check it, so a stopped engine makes no further requests. (Not
    /// `running`: an engine used without `start()` still retries.)
    private var stopped = false
    /// The app is in the background (`enterBackground()`): the live
    /// connection is closed and does not reconnect until
    /// `enterForeground()`.
    private var suspended = false
    /// Highest lifecycle notification applied. See `applyLifecycle`.
    private var lifecycleSequence: UInt64 = 0
    /// Numbers lifecycle notifications for every observer this engine
    /// has, so one from an observer of an earlier `start()` is older than
    /// any from the current one.
    nonisolated let lifecycleCounter = LifecycleCounter()
    /// Startup has read the saved cursor (or there is no persistence).
    private var persistenceLoaded = false

    /// Live frames from the current connection, held from the moment it
    /// opens until a pull that started after the server's `sync-ready`
    /// frame has landed. The server sends `sync-ready` once the connection
    /// gets every later change; a held frame applied after an earlier pull
    /// could move the cursor past a change committed in between. Parity
    /// with the TS `connectionHold`.
    private struct ConnectionHold {
        let generation: UInt64
        var events: [ChangeEvent] = []
        var bytes = 0
        /// The hold passed its limit or saw an unreadable frame: catch up
        /// through a pull instead of applying it.
        var overflowed = false
    }
    private var connectionHold: ConnectionHold?
    /// A connection is open (between `openConnection` and
    /// `closeConnection`).
    private var connectionOpen = false
    /// The open connection's `sync-ready` carried `ordered: 1`: changes
    /// arrive in number order, so a skipped number is a change this client
    /// cannot read. Without it, a skipped number may be a lost change.
    private var connectionOrdered = false
    /// The open connection's periodic pull (`liveCatchUpInterval`).
    private var liveCatchUpTask: Task<Void, Never>?
    /// `pullStarts` when the open connection's `sync-ready` arrived; nil
    /// before it does. A pull numbered above it started after the server
    /// registered the connection.
    private var connectionReadyAt: Int?
    /// The current connection's wait for `sync-ready`.
    private var syncReadyWaiter: (generation: UInt64, continuation: CheckedContinuation<Void, Never>)?
    private static let connectionHoldMaxEvents = 10_000
    private static let connectionHoldMaxBytes = 16 * 1024 * 1024
    /// Older servers never send `sync-ready`.
    private static let syncReadyTimeoutNanos: UInt64 = 2_000_000_000
    /// `syncNow()` is running: a push does not start its own catch-up pull.
    private var syncNowInProgress = false
    /// The pending backoff reconnect. Cancelled when the transport closes
    /// or reconnects at once.
    private var reconnectTask: Task<Void, Never>?
    /// App lifecycle and network observers (`followsAppLifecycle`).
    private var lifecycle: AppLifecycleObserver?
    private var ws: PylonWebSocket?
    private var reconnectAttempts = 0
    private var consecutive410s = 0
    /// Consecutive TRANSIENT push failures (offline / 5xx / 429 / 401)
    /// since the last server response. Drives the exponential backoff on
    /// the retry so an offline client does not hot-loop. Reset to 0 the
    /// moment the server returns any response. Parity with TS
    /// `pushFailureCount`.
    private var pushFailureCount = 0
    private var pushRetryScheduled = false
    /// Bumped on every WS / SSE connect. A consume loop that ends only
    /// schedules a reconnect when its generation is still current, so a
    /// deliberate cycle (identity flip) does not spawn a second socket.
    private var transportGeneration: UInt64 = 0
    /// Live-event hold buffer, non-nil while a pull is in flight (parity
    /// with the TS engine's `pullHold`). A live WS/SSE frame landing
    /// mid-pull used to apply immediately and jump the cursor past the
    /// not-yet-pulled gap, so the pull's own events were then dropped by
    /// the seq gate — silently missing rows until a reconcile swept them.
    /// Held frames replay (seq-gated) after the pull lands; on a failed
    /// pull they're discarded — the cursor never reached their seqs, so
    /// the next pull re-fetches them from the log.
    private var pullHold: [ChangeEvent]? = nil
    /// A pull failed, so the cursor is behind events the log holds. Until
    /// a pull succeeds, live frames are not applied: one would move the
    /// cursor past the events the pull could not read, and they would
    /// never apply. The next pull delivers them from the log. Parity with
    /// the TS engine's `catchUpRequired`.
    private var catchUpRequired = false
    /// Only a pull with a start number above this lifts `catchUpRequired`.
    /// A pull that started before an unreadable frame may not hold the
    /// change that frame carried. See `requireCatchUp`.
    private var catchUpAfter = 0
    /// Pulls started, and the start number of the newest that succeeded.
    /// A pull numbered above a mark started after the mark was taken.
    private var pullStarts = 0
    private var lastSucceededPullStart = 0
    /// The catch-up pull an unreadable frame started, while it runs.
    private var catchUpPullTask: Task<Void, Never>?
    /// The queue's stop from `stop()`, which `start()` waits for.
    private var queueStop: Task<Void, Never>?
    /// Failed pulls in a row, for the retry backoff.
    private var pullFailureCount = 0
    private var pullRetryTask: Task<Void, Never>? = nil
    // Group commit (TS parity: live frames share one IndexedDB
    // transaction). Rows and the cursor queue here and a single writer
    // drains them: everything queued while a write is in flight goes to
    // disk in the next transaction, in order, with the newest cursor.
    private var pendingWrites: [ChangeEvent] = []
    private var pendingCursor: SyncCursor? = nil
    private var writerRunning = false
    private var writeWaiters: [CheckedContinuation<Void, Never>] = []
    /// Set when a batch failed to write; the on-disk cursor then stays
    /// frozen so a restart re-pulls the gap (TS `persistDegraded`).
    private var persistDegraded = false
    /// Bumped by every replica reset. A pull records the epoch it started
    /// in and drops its pages once a reset happened: they belong to the
    /// wiped replica.
    private var replicaEpoch: UInt64 = 0
    /// > 0 while `resetReplica` runs. Live frames arriving then come from
    /// the socket of the replica being wiped and are dropped; the pull
    /// that follows every reset delivers anything current.
    private var resetDepth = 0
    /// The user the replica is being synced for. Set at the START of an
    /// identity flip (before any await), so a session refresh that runs
    /// during the flip (the reconnect's `connectWs`) sees no second flip.
    private var replicaUserId: String? = nil
    private var replicaUserKnown = false
    /// True from a token change until a session refresh says who the new
    /// token belongs to. Owned writes wait meanwhile, and a push retries
    /// the refresh with backoff. Parity with TS `identityPending`.
    private var identityPending = false
    /// `409 SESSION_CHANGED` push answers in a row (`onSessionChangedPush`).
    private var sessionChangedPushes = 0
    /// The delayed session read after repeated refusals, while it waits.
    private var sessionChangedRetry: Task<Void, Never>? = nil
    /// The session read a refusal started, while it runs. `stop()` cancels
    /// it, and a cancelled read applies nothing.
    private var sessionChangedRead: Task<Void, Never>? = nil
    private var identityRetryScheduled = false
    private var identityRetryTask: Task<Void, Never>? = nil
    /// Numbers the scheduled identity retries (see `runIdentityRetry`).
    private var identityRetryKey: UInt64 = 0
    private var identityRetryAttempts = 0
    /// Identifies the pull that owns `pullHold`, so an older overlapping
    /// pull that ends (or is cut short by a reset) does not close a newer
    /// pull's hold and drop its buffered frames.
    private var pullHoldOwner: UUID? = nil
    /// Bearer token the current session was fetched with. A push whose
    /// token differs holds owned writes (TS `sessionToken`).
    private var sessionToken: String? = nil
    private var sessionTokenKnown = false
    /// The user and tenant the replica holds rows for (`SyncPersistence`):
    /// read at start, then the session each answer names.
    private var storedIdentity: StoredIdentity? = nil
    /// The tag storage confirmed it holds. Rows are saved only while it is
    /// `storedIdentity` (`identityConfirmed`), so no run stores one user's
    /// rows under another's tag.
    private var savedIdentityOnDisk: StoredIdentity? = nil
    /// A token-change pull rebuilt the replica: the tag on disk is the
    /// previous session's until the answer saves the new one.
    private var tagStale = false
    /// Rows and cursor read from storage. They are shown once the stored
    /// identity is checked against the first session answer, or offline
    /// (`assumeStoredIdentity`). Parity with TS `heldReplica`.
    private var heldRows: [String: [Row]]? = nil
    private var heldCursor: SyncCursor? = nil
    /// No session answer yet this run: the stored replica shows as the
    /// stored identity's.
    private var storedIdentityAssumed = false
    private var lastSeenToken: String? = nil
    private var lastSeenTokenObserved = false
    /// Number of the last `/api/auth/me` request sent. TS `sessionReadSeq`.
    private var sessionReadSeq = 0
    /// Number of the newest request whose answer was applied. An answer to
    /// an older request is dropped: it can describe the session before a
    /// change, such as an org switch, and applying it would undo the change
    /// and wipe the writes queued under it. TS `sessionAppliedSeq`.
    private var sessionAppliedSeq = 0
    /// `sessionReadSeq` when a session change was last reported
    /// (`notifySessionChanged`). Until the answer to a later request is
    /// applied, the session is owed: `syncNow` reads it again, and a failed
    /// read is retried with backoff. TS `sessionChangeSeq`.
    private var sessionChangeSeq = -1
    /// Applying an answer awaits persistence and the write queue. The actor
    /// runs other work at those points, so answers are applied one at a
    /// time, in the order they acquire this lock.
    private var sessionApplying = false
    private var sessionApplyWaiters: [CheckedContinuation<Void, Never>] = []
    private var lastSeenTenant: String? = nil
    private var lastSeenTenantObserved = false
    private var resolvedSession = ResolvedSession()
    private var presenceData: [String: JSONValue] = [:]
    private var crdtSubscribers: [String: Int] = [:]
    private var crdtSubscriptions: Set<String> = []
    private var binaryHandlers: [UUID: @Sendable (Data) -> Void] = [:]
    private var pollTask: Task<Void, Never>?
    private var receiveTask: Task<Void, Never>?
    private var inFlightPush: Task<Void, Never>?
    private var stableTimer: Task<Void, Never>?
    private var persistence: SyncPersistence?
    private var sseStream: PylonEventStream?
    private var sseTask: Task<Void, Never>?
    private var wsConnected = false
    /// Set when `/api/sync/relay-token` answers 404: the server does not
    /// use a relay for this app, so this engine syncs over the server's
    /// socket. Parity with the TS engine's `relayUnavailable`.
    private var relayUnavailable = false

    // Reconcile state (TS parity). `observedEntities` are entities the UI has
    // queried (even if empty locally) so reconcile sweeps server rows in a
    // never-cached entity. `hydrated` flips true after the first pull, so a
    // scoped reconcile only fires once data has loaded. `lastReconcileAt`
    // debounces no-arg reconciles; `reconcileInFlight` coalesces concurrent
    // ones. `lastPullStartedFromZero` records whether the last pull was a
    // cold snapshot (skip the post-pull reconcile then — the snapshot IS
    // authoritative).
    private var observedEntities: Set<String> = []
    private var hydrated = false
    private var lastReconcileAt: Date = .distantPast
    /// The server ended the last connection because it could not deliver
    /// to it (WebSocket close 4410, or any end of an SSE stream). The next
    /// connection runs a full reconcile. Parity with TS `resyncAfterReconnect`.
    private var resyncAfterReconnect = false
    private var reconcileInFlight = false
    /// Entities whose last reconcile fetch failed (offline, a 5xx). Each
    /// is fetched again with its own backoff until a fetch succeeds.
    /// Parity with the TS `pendingReconcile` retry.
    private var failedReconcile: [String: ReconcileRetry] = [:]
    /// Sleeps until the earliest due retry.
    private var reconcileRetryTask: Task<Void, Never>?
    private static let reconcileRetryBaseMs: UInt64 = 250
    private static let reconcileRetryMaxMs: UInt64 = 300_000
    /// Requests that arrived while a reconcile was running. Drained by the
    /// running call before it returns, so no requested entity is dropped.
    private var pendingScopedReconcile: Set<String> = []
    /// Readable from tests, which wait for a full sweep to queue.
    private(set) var pendingFullReconcile = false
    private var reconcileWaiters: [CheckedContinuation<Void, Never>] = []
    private var lastPullStartedFromZero = false

    // Initial-sync loading signal (TS parity — `_initialSyncSettled` in
    // packages/sync/src/index.ts). A query's `loading` must stay true through
    // the window where the local cache has hydrated (possibly EMPTY) but the
    // first SERVER pull hasn't landed yet — otherwise a cold launch, or a
    // post-`resetReplica` org switch, flashes the empty state for the seconds
    // the snapshot takes. `isInitialSyncSettled()` flips true after the first
    // successful pull settles; a 12s fallback guarantees it can never pin
    // (offline, or an empty entity that never receives a pull). Reset to false
    // on `resetReplica` so an org switch re-enters loading until the re-pull
    // lands.
    private var _initialSyncSettled = false
    private var initialSyncFallback: Task<Void, Never>?

    /// True after the first server pull settles (or the fallback fires). Drives
    /// `PylonQuery.loading` — mirrors `SyncEngine.isInitialSyncSettled()` in TS.
    public func isInitialSyncSettled() -> Bool { _initialSyncSettled }

    /// True once a pull completed against the server in this run since the
    /// last replica reset. Unlike `isInitialSyncSettled()` there is no
    /// fallback deadline: it stays false while the replica holds only what
    /// the local cache had (possibly stale or partial) and while the server
    /// is unreachable. Drives `PylonQuery.synced`. Mirrors TS `isSynced()`.
    public func isSynced() -> Bool { _synced }
    private var _synced = false

    private func markSynced() {
        if _synced { return }
        _synced = true
        store.notify()
    }

    /// Flip the signal true (idempotent) + notify observers so a `PylonQuery`
    /// re-reads and drops its `loading`. Cancels any armed fallback.
    private func markInitialSyncSettled() {
        initialSyncFallback?.cancel()
        initialSyncFallback = nil
        if _initialSyncSettled { return }
        _initialSyncSettled = true
        store.notify()
    }

    /// Safety net so `loading` never pins: settle after a deadline even if no
    /// pull lands (offline; an empty entity whose pull errors). The real pull
    /// settles it far sooner in the normal case. Re-armable — a replica wipe
    /// (org switch / identity flip) resets the signal and re-arms this.
    private func armInitialSyncFallback() {
        initialSyncFallback?.cancel()
        initialSyncFallback = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 12_000_000_000)
            if Task.isCancelled { return }
            await self?.markInitialSyncSettled()
        }
    }

    /// Optional WebSocket factory. Default is `URLSessionWebSocket`.
    private let webSocketFactory: @Sendable (URL, String?) -> PylonWebSocket
    private let sseStreamFactory: @Sendable (URL, String?) -> PylonEventStream

    public init(
        config: SyncEngineConfig,
        client: PylonClient,
        persistence: SyncPersistence? = nil,
        webSocketFactory: (@Sendable (URL, String?) -> PylonWebSocket)? = nil,
        sseStreamFactory: (@Sendable (URL, String?) -> PylonEventStream)? = nil
    ) async {
        self.sseStreamFactory = sseStreamFactory ?? { url, token in SSEStream(url: url, token: token) }
        self.config = config
        self.client = client
        self.store = LocalStore()
        self.mutations = MutationQueue()
        self.persistence = persistence
        self.webSocketFactory = webSocketFactory ?? { url, token in
            URLSessionWebSocket(url: url, token: token)
        }
        let storage = await client.storage
        self.clientId = SyncEngine.resolveClientId(storage: storage)
    }

    private static func resolveClientId(storage: PylonStorage) -> String {
        if let existing = storage.get(StorageKeys.clientId), !existing.isEmpty {
            return existing
        }
        let fresh = "cl_" + UUID().uuidString.lowercased()
        storage.set(StorageKeys.clientId, value: fresh)
        return fresh
    }

    // MARK: - Lifecycle

    public func start() async {
        guard !running else { return }
        running = true
        stopped = false
        persistenceLoaded = false
        // Before the first await: a background notification during the
        // startup requests must not be missed.
        if config.followsAppLifecycle, lifecycle == nil {
            lifecycle = AppLifecycleObserver(engine: self)
        }

        // A write made before the queue's storage is read is saved by its
        // hydrate, and returns only then.
        var queueStored = false
        await queueStop?.value
        queueStop = nil
        // Hold first: a failed save is tried again only after the stored
        // queue is read, so it cannot replace what another engine stored.
        if persistence != nil { await mutations.holdSavesForStorage() }
        await mutations.resume()
        if let persistence {
            do {
                // The stored rows and cursor are held until the user and
                // tenant they were stored for are checked against the first
                // session answer (`releaseStoredRows`). Until then the store
                // shows none of them, so a shared device never shows one
                // user's rows to another.
                heldRows = try await persistence.loadAllRows()
                heldCursor = try await persistence.loadCursor()
                storedIdentity = (try? await persistence.loadStoredIdentity()) ?? nil
                savedIdentityOnDisk = storedIdentity
                tagStale = false
                let local = persistence
                store.persistFn = { [weak self] change in
                    guard let self, await self.identityConfirmed() else { return }
                    try? await local.persist(change)
                }
                await mutations.attachPersistence(persistence)
                await mutations.hydrate()
                // The stored queued writes show with the stored rows, once
                // a session (or, offline, the stored identity) says which
                // of them it sees (`showWritesOfSession`).
                queueStored = true
                persistenceLoaded = true
            } catch {
                // Persistence init failures degrade to memory-only.
            }
        }
        if !queueStored { await mutations.releaseSaves() }

        await refreshResolvedSession()
        // No answer: work offline as the stored identity.
        if heldRows != nil { await assumeStoredIdentity() }
        // Re-enter loading until the FIRST pull lands rows (or the fallback
        // fires). pull()'s success path flips the signal; this arms the safety
        // net so an offline launch (pull errors) still settles within 12s.
        armInitialSyncFallback()
        await pull()
        hydrated = true
        if let persistence {
            try? await persistence.saveCursor(cursor)
        }

        await connectTransport()
    }

    public func stop() {
        running = false
        stopped = true
        // A later start reads the stored replica again.
        heldRows = nil
        heldCursor = nil
        storedIdentityAssumed = false
        suspended = false
        lifecycle?.cancel()
        lifecycle = nil
        closeTransport()
        initialSyncFallback?.cancel()
        initialSyncFallback = nil
        cancelReconcileRetry()
        cancelIdentityRetry()
        sessionChangedRetry?.cancel()
        sessionChangedRetry = nil
        sessionChangedRead?.cancel()
        sessionChangedRead = nil
        // No save retries from a stopped engine. `start()` waits for this.
        let queue = mutations
        queueStop = Task { await queue.stop() }
    }

    /// The app is going to the background. Sends queued writes, saves the
    /// cursor, and closes the live connection, which iOS would otherwise
    /// cut when it suspends the app. Called automatically when
    /// `followsAppLifecycle` is on.
    public func enterBackground() async {
        guard running, !suspended else { return }
        // Suspended before the first await: a foreground step that runs
        // during it reconnects, and this step closes nothing after that.
        suspended = true
        closeTransport()
        // The process can end while the app is away: store the write queue
        // now, without waiting for a save retry.
        await mutations.saveNow()
        await push()
        await saveCursorUnlessDegraded()
    }

    /// Save the cursor once queued row writes are on disk. After a failed
    /// row write the cursor stays frozen, so a restart pulls the gap again.
    /// Before startup has read the saved cursor, the in-memory one is
    /// zero and must not replace it.
    private func saveCursorUnlessDegraded() async {
        await waitForPersistIdle()
        if let persistence, persistenceLoaded, !persistDegraded {
            try? await persistence.saveCursor(cursor)
        }
    }

    enum LifecycleEvent: Sendable { case background, foreground }

    /// Apply a lifecycle notification. `sequence` numbers notifications in
    /// the order the system posted them; one older than the last applied
    /// is dropped, so a background step that runs late cannot close the
    /// connection of an app that is already back.
    func applyLifecycle(_ event: LifecycleEvent, sequence: UInt64) async {
        guard sequence > lifecycleSequence else { return }
        lifecycleSequence = sequence
        switch event {
        case .background: await enterBackground()
        case .foreground: await enterForeground()
        }
    }

    /// The app is back in the foreground. Pulls what changed while it was
    /// away, sends queued writes, and connects again at once. Called
    /// automatically when `followsAppLifecycle` is on.
    public func enterForeground() async {
        guard running, suspended else { return }
        suspended = false
        reconnectAttempts = 0
        // The session may have changed while the socket was closed.
        await notifySessionChanged()
        await push()
        await pull()
        await connectTransport()
        scheduleReconcileRetry()
    }

    /// The network came back. If the live connection is down, connect
    /// again at once instead of waiting out the backoff, and pull.
    func networkBecameAvailable() async {
        guard running, !suspended else { return }
        reconnectAttempts = 0
        switch config.transport {
        case .websocket:
            guard !wsConnected else { return }
            reconnectTask?.cancel()
            reconnectTask = nil
            await pull()
            // A foreground step can connect during the pull.
            guard running, !suspended, !wsConnected else { return }
            await connectWs()
        case .sse:
            guard sseStream == nil else {
                await pull()
                return
            }
            reconnectTask?.cancel()
            reconnectTask = nil
            await pull()
            // A foreground step can connect during the pull.
            guard running, !suspended, sseStream == nil else { return }
            await connectSse()
        case .poll:
            await pull()
        }
    }

    /// Send queued writes and pull once, then save the cursor. For work the
    /// app runs while in the background: a `BGAppRefreshTask`, or a silent
    /// push notification. Returns `true` when the pull succeeded and no
    /// write is still waiting to be sent.
    @discardableResult
    public func syncNow() async -> Bool {
        guard running else { return false }
        // Writes made before the session resolved wait for it; the
        // automatic identity retry does not run in the background. That
        // covers a session that never resolved (an offline cold start).
        if identityPending || !lastSeenTenantObserved || sessionReadOwed() { await retrySessionRead() }
        syncNowInProgress = true
        await push()
        syncNowInProgress = false
        let pulled = await pull()
        await saveCursorUnlessDegraded()
        let unsent = await mutations.pending()
        return pulled && unsent.isEmpty
    }

    private func connectTransport() async {
        switch config.transport {
        case .websocket:
            await connectWs()
        case .sse:
            await connectSse()
        case .poll:
            startPolling()
        }
    }

    /// Close the live connection and cancel every timer that would reopen
    /// it or send requests.
    private func closeTransport() {
        // A connect attempt waiting on a token sees the new number and
        // opens nothing.
        transportGeneration &+= 1
        closeConnection()
        ws?.close()
        ws = nil
        wsConnected = false
        receiveTask?.cancel()
        receiveTask = nil
        reconnectTask?.cancel()
        reconnectTask = nil
        pollTask?.cancel()
        pollTask = nil
        stableTimer?.cancel()
        stableTimer = nil
        sseStream?.close()
        sseStream = nil
        sseTask?.cancel()
        sseTask = nil
        pullRetryTask?.cancel()
        pullRetryTask = nil
    }

    /// True when the WebSocket transport is currently connected. SSE/poll
    /// modes always report `false` here — they have no persistent socket.
    public var connected: Bool {
        wsConnected
    }

    // MARK: - Pull / Push

    /// Pull changes from the server. Detects identity flips (token /
    /// tenant) and resets the replica before pulling under the new
    /// identity. Returns `true` when this pull read the server to its head
    /// and applied what it read.
    @discardableResult
    public func pull() async -> Bool {
        await runPull().ok
    }

    /// A pull's result. `lostHold`: it failed after a newer pull took the
    /// live-frame hold, so it scheduled no retry of its own.
    private struct PullOutcome {
        var ok: Bool
        var lostHold = false
    }

    private func runPull() async -> PullOutcome {
        // The stored rows wait for the session check; start pulls after it.
        if heldRows != nil { return PullOutcome(ok: false) }
        let tokenNow = await client.currentToken()
        if lastSeenTokenObserved && lastSeenToken != tokenNow {
            lastSeenToken = tokenNow
            // The live socket authenticated as the OLD identity and keeps
            // streaming that identity's events until it reconnects. Cycle
            // it BEFORE the wipe so none of its frames land in the new
            // replica. Parity with the TS engine's `tokenChanged` path.
            let reopen = closeTransportForFlip()
            // Until the session refresh says who the new token belongs to,
            // owned writes wait (see `pushable`). Queued writes stay: each
            // carries its owner, and push drops the ones of another user.
            identityPending = true
            // The rows pulled from here are the new token's: they are not
            // saved under the previous session's tag (`identityConfirmed`).
            tagStale = true
            await resetReplica(wipeMutations: false)
            // This pull already reset the replica and cycled the socket, so
            // the session refresh must not do either a second time: its
            // answer and the rebuild see the server at the same time. A read
            // retried later does not have that evidence (no pull says which
            // tenant its rows belong to), so it resets if the session
            // differs, and drops the writes queued since: nothing says which
            // tenant they were made for. The new socket waits for this same
            // read instead of making its own.
            let flip = FlipRead(token: tokenNow, epoch: replicaEpoch)
            let read = Task { await self.refreshResolvedSession(flip: flip) }
            reopenTransport(reopen, sessionRead: read)
        }
        lastSeenToken = tokenNow
        lastSeenTokenObserved = true
        let epoch = replicaEpoch

        // A cold pull (cursor == 0) drains a full snapshot — paginated by the
        // server via `snapshot_after` (NOT `has_more`), which the engine
        // previously ignored, rendering only the first page. Drain BOTH so a
        // fresh client gets a consistent snapshot. `since` stays fixed at the
        // entry cursor during snapshot pages; for the delta tail it advances.
        let startedFromZero = cursor.last_seq == 0
        let sinceParam = cursor.last_seq
        // Open the live-event hold for the pull's whole duration so a
        // racing WS/SSE frame can't leapfrog the cursor past rows this
        // pull hasn't delivered yet (see `pullHold`). The success path
        // drains + replays it; this backstop discards whatever remains
        // on a failed pull (the next pull re-fetches those events).
        let holdOwner = UUID()
        var lostHold = false
        pullStarts += 1
        let pullStart = pullStarts
        // An overlapping older pull's buffered frames carry over: this pull
        // now owns the hold and replays them when it lands.
        pullHold = pullHold ?? []
        pullHoldOwner = holdOwner
        defer {
            // Still the owner here means this pull did not land: discard
            // the held frames and fence later ones (`catchUpRequired`).
            if pullHoldOwner == holdOwner {
                pullHold = nil
                pullHoldOwner = nil
                catchUpRequired = true
            }
        }
        // Fetch/apply pipelining (parity with the TS engine): page N's
        // apply runs while page N+1 is in flight, so a multi-page
        // catch-up costs max(network, apply) per page instead of their
        // sum. Ordering holds because the next apply only STARTS after
        // the previous one finished, and the cursor only advances
        // inside the apply task, after its rows landed. The next
        // `since` comes from each RESPONSE's cursor (`nextSince`), not
        // the engine cursor — the apply is what advances the engine
        // cursor, and waiting on it is exactly what pipelining removes.
        //
        // Declared outside the do: on a mid-loop fetch error the
        // previous page's apply may still be in flight, and the catch
        // (410 reset → re-pull) MUST let it settle first — otherwise
        // the orphaned apply races the replica wipe and re-writes
        // stale rows into the fresh store.
        var pendingApply: Task<Void, Never>? = nil
        do {
            var snapshotAfter: String? = nil
            var nextSince = sinceParam
            var pages = 0
            // The server said there is nothing more. False when a guard
            // below stopped paging first.
            var readToEnd = false
            while pages < 10_000 {
                pages += 1
                let since = snapshotAfter != nil ? sinceParam : nextSince
                let resp = try await client.syncPull(since: since, snapshotAfter: snapshotAfter)
                // A reset ran while this page was in flight: it belongs to
                // the wiped replica. The pull that follows the reset
                // starts over.
                if epoch != replicaEpoch { break }
                // Reset the 410 circuit breaker ONLY on a successful DELTA
                // pull — a snapshot success leaving the counter intact means
                // repeated resyncs escalate backoff instead of melting egress.
                if !startedFromZero { consecutive410s = 0 }
                if let pending = pendingApply { await pending.value }
                let changes = resp.changes
                let respCursor = resp.cursor
                // Task {} inherits the actor's isolation, so touching
                // `cursor` / `persistence` here is safe; the pull loop
                // and this task interleave only at suspension points
                // (the network await vs. the store await).
                pendingApply = Task {
                    if epoch != self.replicaEpoch { return }
                    // A new log can start at zero with rows already in the database.
                    // LocalStore keeps pending writes overlaid above server rows.
                    let acceptZero = startedFromZero && resp.snapshot == true && self.cursor.last_seq == 0
                    let fresh = changes.filter { change in
                        if change.seq > self.cursor.last_seq { return true }
                        return acceptZero && change.seq == 0
                    }
                    self.noteTouchedForReconcile(fresh)
                    let rows = fresh.isEmpty ? [] : self.store.applyChangesInMemory(fresh)
                    var advance: SyncCursor? = nil
                    if respCursor.last_seq > self.cursor.last_seq {
                        self.cursor = respCursor
                        advance = respCursor
                        // Writes the server applied at or before the cursor
                        // are in the server rows now.
                        self.store.releaseAcked(respCursor.last_seq)
                    }
                    // Rows and cursor land in one transaction; the pull
                    // waits for it before the next page applies.
                    await self.persistInOrder(rows, cursor: advance, wait: true)
                }
                // No-progress guard: a page that reports more but does
                // not advance the cursor would refetch itself forever.
                let advanced = respCursor.last_seq > nextSince
                nextSince = max(nextSince, respCursor.last_seq)
                if let sa = resp.snapshot_after {
                    snapshotAfter = sa // more snapshot pages — keep `since` fixed
                } else if resp.has_more && advanced {
                    snapshotAfter = nil // delta tail — `since` advances per response
                } else {
                    readToEnd = !resp.has_more
                    break
                }
            }
            if let pending = pendingApply { await pending.value }
            // Cut short by a reset: nothing here describes the new replica.
            if epoch != replicaEpoch {
                return PullOutcome(ok: false, lostHold: pullHoldOwner != holdOwner)
            }
            // Pages remain: this pull did not catch up, so it fails (and is
            // retried) instead of lifting the fences.
            if !readToEnd { throw PullStoppedEarly() }
            // Pull landed cleanly → replay the frames held during it, in
            // arrival order. Each one re-checks the seq gate against the
            // now-advanced cursor, so frames the pull already delivered
            // dedupe and genuinely newer ones apply. Nil FIRST so the
            // replay isn't re-held.
            // Only the pull that owns the hold settles it: an older pull that
            // lands after a newer one failed must not lift the newer fence.
            lastSucceededPullStart = max(lastSucceededPullStart, pullStart)
            if pullHoldOwner == holdOwner {
                pullFailureCount = 0
                pullRetryTask?.cancel()
                pullRetryTask = nil
                let held = pullHold ?? []
                pullHold = nil
                pullHoldOwner = nil
                if pullStart > catchUpAfter {
                    catchUpRequired = false
                    for change in held {
                        guard await applyLiveEvent(change) else { break }
                    }
                } else {
                    // This pull started before the frame that set the
                    // fence, so it may not hold that frame's change. The
                    // held events stay in the log for the next pull.
                    startCatchUpPull()
                }
            }
            lastPullStartedFromZero = startedFromZero
            // First successful pull settled — drop query `loading`. Idempotent:
            // a no-op on every pull after the first (until the next resetReplica
            // flips the signal back to false).
            markInitialSyncSettled()
            markSynced()
            return PullOutcome(ok: true)
        } catch let error as PylonError {
            // Settle any in-flight page apply before acting on the
            // error — the 410 path wipes the replica, and an apply
            // landing after the wipe would resurrect stale rows and
            // advance the cursor under the recursive re-pull.
            if let pending = pendingApply { await pending.value }
            // A newer pull owns the hold and schedules its own retries.
            let owner = pullHoldOwner == holdOwner
            lostHold = !owner
            switch error.httpStatus {
            case 429:
                reconnectAttempts += 3
                if owner { schedulePullRetry(minimum: 4) }
            case let status? where status >= 500 || status == 408:
                if owner { schedulePullRetry() }
            case nil:
                if owner { schedulePullRetry() }
            case 410:
                let attempt = consecutive410s
                consecutive410s += 1
                if attempt == 0 {
                    // Discard this failed episode's held frames before the
                    // recursive pull opens its own hold — the from-zero
                    // snapshot it runs covers everything the buffer held.
                    pullHold = nil
                    await resetReplica()
                    return await runPull()
                } else {
                    let delayMs = min(30_000, 1000 * (1 << min(attempt, 5)))
                    Task {
                        try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
                        await self.pullUnlessStopped()
                    }
                }
            default:
                break
            }
        } catch {
            // A network failure. Settle an in-flight apply so its rows and
            // cursor advance land before the next pull reads the cursor.
            if let pending = pendingApply { await pending.value }
            if pullHoldOwner == holdOwner { schedulePullRetry() } else { lostHold = true }
        }
        return PullOutcome(ok: false, lostHold: lostHold)
    }

    /// Retry a failed pull with exponential backoff from
    /// `reconnectBaseDelay` (at least 0.25s, so a zero base cannot retry in
    /// a tight loop), capped at 30s, plus up to 20% jitter. Parity with the
    /// TS engine's pull retry.
    private func schedulePullRetry(minimum: TimeInterval = 0) {
        guard running, !suspended else { return }
        let attempt = pullFailureCount
        pullFailureCount += 1
        let base = max(0.25, config.reconnectBaseDelay)
        let delay = max(minimum, min(30, base * pow(2, Double(min(attempt, 5)))))
        let jittered = delay * Double.random(in: 1...1.2)
        pullRetryTask?.cancel()
        pullRetryTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(jittered * 1_000_000_000))
            guard !Task.isCancelled, let self else { return }
            await self.retryFired()
        }
    }

    /// The scheduled retry is no longer pending once it runs.
    private func retryFired() async {
        // Replaced by a newer retry while this one hopped to the actor.
        guard !Task.isCancelled else { return }
        pullRetryTask = nil
        await pullUnlessStopped()
    }

    // MARK: - Reconcile (phantom-row sweep)

    /// Stable signature of the resolved session. A reconcile whose fetch
    /// raced a tenant/user flip must NOT apply its result — rows fetched
    /// under the old tenant would tombstone rows visible under the new one
    /// (the "flashes data away on first load" bug).
    private func sessionSignature() -> String {
        let roles = resolvedSession.roles.sorted().joined(separator: ",")
        return "\(resolvedSession.userId ?? "")|\(resolvedSession.tenantId ?? "")|\(resolvedSession.isAdmin ? "1" : "0")|\(roles)"
    }

    /// Register an entity the UI is observing (via a query) so reconcile
    /// sweeps it even when it has no local rows yet. Fires a one-shot scoped
    /// reconcile when the entity is empty post-hydration — covers a query on
    /// a never-cached entity that should surface a server row.
    public func observeEntity(_ entity: String) async {
        if observedEntities.contains(entity) { return }
        observedEntities.insert(entity)
        if hydrated && store.list(entity).isEmpty {
            await reconcile([entity])
        }
    }

    /// Sweep phantom rows: fetch each entity's authoritative server set and
    /// remove any local row the server no longer returns (plus upsert any
    /// drifted row). `nil` sweeps all known + observed entities (debounced);
    /// an explicit list bypasses the debounce. Rows with pending/failed
    /// mutations are protected. Mirrors TS `reconcile()` — this is the
    /// behavior that clears recordings deleted on another surface / server-
    /// side, which the Swift engine previously never did.
    public func reconcile(_ entities: [String]? = nil) async {
        await reconcile(entities, ignoringInterval: false)
    }

    private func reconcile(_ entities: [String]?, ignoringInterval: Bool) async {
        let minIntervalMs = 2000.0
        if entities == nil, !ignoringInterval,
           Date().timeIntervalSince(lastReconcileAt) * 1000 < minIntervalMs {
            return
        }
        if reconcileInFlight {
            // Queue this request behind the running sweep instead of
            // dropping it: a scoped call adds its entities, a full call
            // asks for one more full sweep. The caller returns once its
            // entities were fetched.
            if let entities {
                pendingScopedReconcile.formUnion(entities)
            } else {
                pendingFullReconcile = true
            }
            await withCheckedContinuation { reconcileWaiters.append($0) }
            return
        }
        reconcileInFlight = true
        // Only a full sweep holds back the next full sweep; a scoped one
        // covers only its entities.
        var ranFull = entities == nil
        // An entity a session change cut off is fetched again.
        pendingScopedReconcile.formUnion(await reconcileInner(entities))
        while pendingFullReconcile || !pendingScopedReconcile.isEmpty {
            let full = pendingFullReconcile
            let scoped = pendingScopedReconcile
            pendingFullReconcile = false
            pendingScopedReconcile = []
            let cutOff: [String]
            if full {
                ranFull = true
                // A full sweep covers local and observed entities; requested
                // ones outside those are fetched with it.
                cutOff = await reconcileInner(nil, also: scoped)
            } else {
                cutOff = await reconcileInner(Array(scoped))
            }
            pendingScopedReconcile.formUnion(cutOff)
        }
        reconcileInFlight = false
        if ranFull { lastReconcileAt = Date() }
        scheduleReconcileRetry()
        let waiters = reconcileWaiters
        reconcileWaiters = []
        for w in waiters { w.resume() }
    }

    /// A failed entity's retry: failed fetches in a row, and when the next
    /// one may run. `ContinuousClock` keeps counting while the device
    /// sleeps, and a change of the device's time does not move it.
    private struct ReconcileRetry {
        var attempts: Int
        var dueAt: ContinuousClock.Instant
    }

    /// Record a failed fetch of `entity`. Its delay doubles with each
    /// failure in a row (250 ms up to 5 minutes).
    private func recordReconcileFailure(_ entity: String) {
        let attempts = (failedReconcile[entity]?.attempts ?? 0) + 1
        let exponent = UInt64(min(attempts - 1, 20))
        let delayMs = min(Self.reconcileRetryBaseMs << exponent, Self.reconcileRetryMaxMs)
        failedReconcile[entity] = ReconcileRetry(
            attempts: attempts,
            dueAt: .now + .milliseconds(Int(delayMs))
        )
    }

    /// Wake at the earliest due retry. A sweep in flight calls this when it
    /// ends; in the background the failed entities wait for
    /// `enterForeground`.
    private func scheduleReconcileRetry() {
        reconcileRetryTask?.cancel()
        reconcileRetryTask = nil
        guard isLive, !reconcileInFlight,
              let earliest = failedReconcile.values.map(\.dueAt).min()
        else { return }
        reconcileRetryTask = Task { [weak self] in
            if earliest > .now { try? await Task.sleep(until: earliest, clock: .continuous) }
            guard !Task.isCancelled, let self else { return }
            await self.retryFailedReconcile()
        }
    }

    /// Fetch the failed entities that are due. The others wait for their
    /// own due time.
    private func retryFailedReconcile() async {
        reconcileRetryTask = nil
        // A sweep in flight reschedules when it ends; joining it would
        // fetch after it even if the app went to the background.
        guard isLive, !reconcileInFlight else { return }
        let now = ContinuousClock.now
        let due = failedReconcile.filter { $0.value.dueAt <= now }.map(\.key)
        if due.isEmpty {
            scheduleReconcileRetry()
            return
        }
        await reconcile(due)
    }

    /// No response, 408, 429 or a 5xx. Parity with the TS reconcile.
    private static func isRetryableFetchError(_ error: Error) -> Bool {
        guard let error = error as? PylonError else { return true }
        switch error {
        case .transport:
            return true
        case .http(let status, _, _):
            return status == 408 || status == 429 || status >= 500
        default:
            return false
        }
    }

    /// Drop the retry (stop, replica reset).
    private func cancelReconcileRetry() {
        reconcileRetryTask?.cancel()
        reconcileRetryTask = nil
        failedReconcile = [:]
    }

    /// One per reconcile fetch in flight: the ids of the entity's rows that
    /// a change event wrote since the fetch started. The fetched rows may be
    /// older than those events, so the reconcile leaves these rows alone.
    /// Parity with the TS `reconcileWatches`.
    private var reconcileWatches: [Int: (entity: String, touched: Set<String>)] = [:]
    private var nextReconcileWatch = 0

    private func noteTouchedForReconcile(_ changes: [ChangeEvent]) {
        for change in changes { noteTouchedForReconcile(entity: change.entity, rowId: change.row_id) }
    }

    /// Record a row that something newer than a running fetch just wrote or
    /// removed: a change event, a revocation.
    private func noteTouchedForReconcile(entity: String, rowId: String) {
        for key in reconcileWatches.keys where reconcileWatches[key]?.entity == entity {
            reconcileWatches[key]?.touched.insert(rowId)
        }
    }

    /// Returns the entities whose fetch a session change cut off.
    private func reconcileInner(_ entities: [String]?, also extra: Set<String> = []) async -> [String] {
        let names = entities.map { Array(Set($0).union(extra)) }
            ?? Array(Set(store.entityNames()).union(observedEntities).union(extra))
        if names.isEmpty { return [] }
        var cutOff: [String] = []
        // Tombstone any local row the server omits at the current cursor, so
        // a future re-creation (higher seq) still flows through.
        let tombstoneSeq = cursor.last_seq
        for entity in names {
            let sessionBefore = sessionSignature()
            let epochBefore = replicaEpoch
            let serverRows: [Row]
            let truncated: Bool
            nextReconcileWatch += 1
            let watch = nextReconcileWatch
            reconcileWatches[watch] = (entity: entity, touched: [])
            // Read after the fetch, with no suspension before the apply below.
            defer { reconcileWatches[watch] = nil }
            do {
                (serverRows, truncated) = try await fetchEntityRows(entity)
            } catch let err as PylonError where err.httpStatus == 403 || err.httpStatus == 404 {
                // A reset during the fetch dropped the old replica's rows
                // and retries.
                guard replicaEpoch == epochBefore else { continue }
                let touched = reconcileWatches[watch]?.touched ?? []
                // A kept row may have changed before the failing page was
                // asked for: fetched again by `scheduleReconcileRetry`, with
                // the backoff of earlier failures.
                if dropEntity(entity, tombstoneSeq: tombstoneSeq, touched: touched) {
                    recordReconcileFailure(entity)
                } else {
                    failedReconcile[entity] = nil
                }
                continue
            } catch {
                // A reset during the fetch dropped the old replica's retries.
                guard replicaEpoch == epochBefore else { continue }
                // Offline, 408, 429 or a 5xx: fetched again by
                // `scheduleReconcileRetry`. Another failure would fail again.
                if Self.isRetryableFetchError(error) {
                    recordReconcileFailure(entity)
                } else {
                    failedReconcile[entity] = nil
                }
                continue
            }
            failedReconcile[entity] = nil
            // The session flipped during the fetch: the rows were read
            // under the old session and would tombstone rows the new one
            // can see. Fetched again under the new session.
            if sessionSignature() != sessionBefore {
                cutOff.append(entity)
                continue
            }
            // A replica reset during the fetch wiped the rows this fetch
            // would be compared with; the pull after the reset refills them.
            if replicaEpoch != epochBefore { continue }
            // Change events that arrived during the fetch. The fetch still
            // applies; only the rows those events wrote are left alone,
            // because the fetch may have read them before the event. An
            // entity that changes all the time still reconciles.
            let touched = reconcileWatches[watch]?.touched ?? []

            var serverIds = Set<String>()
            var upserts: [Row] = []
            for row in serverRows {
                guard case let .string(id)? = row["id"], !id.isEmpty else { continue }
                serverIds.insert(id)
                if touched.contains(id) { continue }
                // Compared with the server row; local writes stay applied
                // over it.
                let local = store.serverGet(entity, id: id)
                if local == nil || local! != row { upserts.append(row) }
            }
            var removalIds: [String] = []
            // An incomplete fetch updates rows and removes none: a row it
            // did not reach may still exist. Parity with the TS engine.
            if !truncated {
                for id in store.reconcileIds(entity) {
                    if touched.contains(id) { continue }
                    if !serverIds.contains(id) { removalIds.append(id) }
                }
            }
            if upserts.isEmpty && removalIds.isEmpty { continue }
            store.applyReconcileBatch(entity, upserts: upserts, removalIds: removalIds, tombstoneSeq: tombstoneSeq)
        }
        return cutOff
    }

    /// Fetch every row for an entity via cursor pagination (cap 20 pages =
    /// 20k rows; larger tables shouldn't be fully mirrored client-side).
    /// 1000/page matches the sync-pull batch limits — the server honors it
    /// only on replication fetches, and each page is a full round trip, so
    /// the page size directly divides sweep latency (parity with the TS
    /// engine's fetchEntityRows).
    /// `truncated`: the page cap ran out while the server had more rows.
    private func fetchEntityRows(_ entity: String) async throws -> (rows: [Row], truncated: Bool) {
        var out: [Row] = []
        var after: String? = nil
        for _ in 0..<20 {
            // `replication: true` -> `sync=1`, which is what makes the entity's
            // sync scope apply. These rows land in the replica; an app read
            // through loadPage/InfiniteQuery deliberately stays unscoped.
            let page = try await client.listCursor(
                entity, after: after, limit: 1000, replication: true, as: Row.self)
            out.append(contentsOf: page.data)
            guard page.has_more, let next = page.next_cursor else { return (out, false) }
            after = next
        }
        return (out, true)
    }

    /// Drop every (unprotected) local row for an entity that became
    /// unreadable (403, policy revoked) or removed (404) — keeping them
    /// around just leaks invisible state.
    /// Rows that change events wrote during the fetch (`touched`) stay:
    /// they are newer than the answer.
    /// Returns true when it kept a touched row.
    @discardableResult
    private func dropEntity(_ entity: String, tombstoneSeq: Int64, touched: Set<String>) -> Bool {
        let ids = store.reconcileIds(entity)
        let removalIds = ids.filter { !touched.contains($0) }
        let kept = removalIds.count < ids.count
        if !removalIds.isEmpty {
            store.applyReconcileBatch(entity, upserts: [], removalIds: removalIds, tombstoneSeq: tombstoneSeq)
        }
        return kept
    }

    /// Push pending mutations. Coalesces concurrent callers to a single
    /// in-flight push.
    public func push() async {
        if let inFlight = inFlightPush {
            await inFlight.value
            // The push ended. Its starter clears it when it resumes; until
            // then a call here must not join it again (an ended task
            // returns at once, and the loop below would never yield).
            if inFlightPush == inFlight { inFlightPush = nil }
        } else {
            let task = Task { await self.pushInner() }
            inFlightPush = task
            await task.value
            if inFlightPush == task { inFlightPush = nil }
        }
        // A call that joined a running push got that push's result, but
        // that push had taken its batch before this caller's mutation was
        // queued. Send any mutation no push has attempted yet. Mutations
        // that failed transiently were attempted and wait for their
        // backoff retry instead. Parity with the TS `push()`.
        // A stopped or backgrounded engine pushes only when asked
        // (`syncNow`): a push that ends after `stop()` starts no other.
        guard !followUpPushSkipped else { return }
        let unsent = await mutations.pending().contains { !attemptedOps.contains($0.id) }
        // `stop()` can run during the queue read.
        if unsent, !followUpPushSkipped { await push() }
    }

    /// Whether `push()` skips sending the writes that joined a push after
    /// it took its batch.
    private var followUpPushSkipped: Bool { stopped || (suspended && !syncNowInProgress) }

    /// Op ids of pending mutations that some push already sent.
    private var attemptedOps: Set<String> = []

    private func pushInner() async {
        let queued = await mutations.pending()
        let pendingIds = Set(queued.map(\.id))
        attemptedOps = attemptedOps.intersection(pendingIds).union(pendingIds)
        guard !queued.isEmpty else { return }
        let token = await client.currentToken()
        // Owner and tenant check (see `pushable`), and the session the batch
        // is checked against, with no await between them. The server refuses
        // the batch when its session for the request is another one
        // (`expect`). Discarded writes leave the queue with code DISCARDED
        // (their rows went with the old identity's replica, so nothing is
        // rolled back). Held writes stay queued; their callers are released.
        var pending: [PendingMutation] = []
        var discards: [PendingMutation] = []
        var releases: [String] = []
        for m in queued {
            switch pushable(m, token: token) {
            case .send: pending.append(m)
            case .discard: discards.append(m)
            case .hold: releases.append(m.id)
            }
        }
        let expect = currentSessionExpect()
        for m in discards {
            store.dropWrite(m.change.entity, id: m.change.row_id, opId: m.id)
            await mutations.discard(m.id)
        }
        for id in releases { await mutations.settleQueued(id) }
        if !releases.isEmpty && (identityPending || !(replicaUserKnown || lastSeenTenantObserved)) {
            scheduleIdentityRetry()
        }
        guard !pending.isEmpty else { return }
        // A session read waits out the backoff after repeated refusals:
        // the writes stay queued until it answers.
        if sessionChangedRetry != nil {
            await settleQueued(pending)
            return
        }
        let req = PushRequest(changes: pending.map(\.change), client_id: clientId, expect: expect)
        do {
            // Sent with the token the owner check ran against.
            let resp = try await client.syncPush(req, token: token)
            // Any server response (success or per-op rejection) ends the
            // transient-failure episode.
            pushFailureCount = 0
            sessionChangedPushes = 0
            var inFlightDedupe = false
            if let results = resp.results, !results.isEmpty {
                // Per-op mapping by op_id — correct on a partial batch failure
                // (e.g. op 1 applied, op 2 rejected, op 3 applied). Positional
                // mapping misaligns those.
                var byOpId: [String: PushOpResult] = [:]
                for r in results { if let op = r.op_id { byOpId[op] = r } }
                for m in pending {
                    guard let r = byOpId[m.id] else {
                        // No verdict for this op: it stays queued for the
                        // next push. Release its caller (TS parity).
                        await mutations.settleQueued(m.id)
                        continue
                    }
                    switch r.status {
                    case "applied", "replayed", "deduped":
                        await mutations.markApplied(m.id)
                        ackWrite(m, seq: r.seq)
                    case "error":
                        await failPushedMutation(m, error: r.error?.message ?? "rejected", code: r.error?.code)
                    case "pending":
                        // A concurrent push with this op_id is still in
                        // flight on the server. Keep it queued and retry
                        // shortly (TS parity: 250 ms).
                        inFlightDedupe = true
                    default:
                        break
                    }
                }
            } else {
                // Legacy positional format (servers < 0.3.188).
                for (i, m) in pending.enumerated() {
                    if i < resp.applied {
                        await mutations.markApplied(m.id)
                        ackWrite(m, seq: nil)
                    } else if i - resp.applied < resp.errors.count {
                        await failPushedMutation(m, error: resp.errors[i - resp.applied])
                    } else {
                        // No error for this op: it stays queued (TS parity).
                        await mutations.settleQueued(m.id)
                    }
                }
            }
            await mutations.clear()
            // Catch-up pull: if the server applied past our cursor (server-
            // side defaults, linked-row side effects), pull NOW instead of
            // waiting for the WS rebroadcast (which may be slow or dropped).
            let maxApplied = resp.max_applied_seq ?? resp.cursor.last_seq
            // syncNow pulls right after its push and reports that pull;
            // a background engine pulls on foreground.
            if maxApplied > cursor.last_seq, !syncNowInProgress, !suspended {
                Task { await self.pull() }
            }
            // A caller may be waiting on these ops, so this retry runs in
            // the background too.
            if inFlightDedupe {
                Task { [weak self] in
                    try? await Task.sleep(nanoseconds: 250_000_000)
                    guard let self, await !self.stopped else { return }
                    await self.push()
                }
            }
        } catch let err as PylonError {
            // The server's session is not the one these writes were checked
            // against (an org switch or sign-in this engine has not read).
            // It applied none of them.
            if case let .http(status, code, _) = err, status == 409, code == sessionChangedCode {
                await onSessionChangedPush(pending)
                return
            }
            // Permanent rejection (4xx) → roll back the optimistic ghosts and
            // stop retrying. Transient (5xx/429/offline/no-status) → leave
            // pending; the poll loop / next push retries.
            if isPermanentPushError(err.httpStatus) {
                pushFailureCount = 0
                var msg = "rejected"
                var errCode: String? = nil
                if case let .http(_, code, m) = err {
                    msg = m ?? code ?? "rejected"
                    errCode = code
                }
                for m in pending { await failPushedMutation(m, error: msg, code: errCode) }
                await mutations.clear()
            } else {
                await settleQueued(pending)
                scheduleTransientPushRetry(status: err.httpStatus)
            }
        } catch {
            // Network throw (no status) — transient. Leave pending.
            await settleQueued(pending)
            scheduleTransientPushRetry(status: nil)
        }
    }

    /// Retry a transiently-failed push with bounded exponential backoff
    /// (1s, 2s, … 30s). Without this a push that failed while offline in
    /// WS / SSE mode sat in the queue until the next local write; only the
    /// poll loop retried. A 429 also pushes the reconnect backoff out so a
    /// rate-limited push does not drive a tight loop. Parity with the TS
    /// transient branch of `push()`.
    private func scheduleTransientPushRetry(status: Int?) {
        if status == 429 { reconnectAttempts += 3 }
        let attempt = pushFailureCount
        pushFailureCount += 1
        if pushRetryScheduled { return }
        pushRetryScheduled = true
        let delayMs = min(30_000, 1000 * (1 << min(attempt, 5)))
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            guard let self else { return }
            await self.retryPush()
        }
    }

    /// The server refused a push with `409 SESSION_CHANGED`. The writes stay
    /// queued (their callers are released, as for a write queued offline),
    /// and the session is read again as for a reported change; the answer
    /// pushes again. After a second refusal in a row the read waits with
    /// backoff (1 s, 2 s, ... 30 s), and pushes meanwhile keep their writes
    /// queued, so a session read that keeps disagreeing with the server
    /// does not loop. Parity with TS `onSessionChangedPush`.
    private func onSessionChangedPush(_ pending: [PendingMutation]) async {
        await settleQueued(pending)
        // A session read is owed from here, also when it cannot run now
        // (in the background `syncNow` reads it).
        sessionChangeSeq = sessionReadSeq
        let attempt = sessionChangedPushes
        sessionChangedPushes += 1
        if attempt == 0 {
            sessionChangedRead = Task { await self.notifySessionChangedUnlessStopped() }
            return
        }
        guard sessionChangedRetry == nil else { return }
        let delayMs = min(30_000, 1000 * (1 << min(attempt - 1, 5)))
        sessionChangedRetry = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            guard !Task.isCancelled, let self else { return }
            await self.runSessionChangedRetry()
        }
    }

    private func runSessionChangedRetry() async {
        sessionChangedRead = sessionChangedRetry
        sessionChangedRetry = nil
        await notifySessionChangedUnlessStopped()
    }

    /// enterForeground reads the session; a stopped engine reads nothing.
    private func notifySessionChangedUnlessStopped() async {
        guard !stopped, !suspended else { return }
        await notifySessionChanged()
    }

    private func retryPush() async {
        pushRetryScheduled = false
        await pushUnlessStopped()
    }

    /// Running and not in the background: automatic work may run.
    private var isLive: Bool { running && !suspended }

    /// For automatic retries. A backgrounded engine skips them; the
    /// foreground pull and push cover what they would have done.
    private func pushUnlessStopped() async {
        guard !stopped, !suspended else { return }
        await push()
    }

    private func pullUnlessStopped() async {
        guard !stopped, !suspended else { return }
        await pull()
    }

    /// Roll back an optimistic mutation the server permanently rejected:
    /// remove the ghost (insert) or restore the captured pre-mutation row
    /// (update/delete), then mark the mutation failed so the UI can surface
    /// it. Without this a rejected edit leaves a ghost row forever.
    /// The writes stay queued and retry with backoff. Release the callers
    /// awaiting them: the optimistic rows are in place, and a later
    /// rejection shows up as a failed mutation.
    private func settleQueued(_ pending: [PendingMutation]) async {
        for m in pending { await mutations.settleQueued(m.id) }
    }

    /// The server applied `m` at `seq`. It stays shown until its change
    /// event reaches the store; at or below the cursor it already has.
    private func ackWrite(_ m: PendingMutation, seq: Int64?) {
        let pendingSeq = seq.flatMap { $0 > cursor.last_seq ? $0 : nil }
        store.ackWrite(m.change.entity, id: m.change.row_id, opId: m.id, seq: pendingSeq)
    }

    private func failPushedMutation(_ m: PendingMutation, error: String, code: String? = nil) async {
        let (entity, rowId) = (m.change.entity, m.change.row_id)
        // Replicas saved by older clients dropped a row from disk as soon
        // as its delete was queued. With no server row held, the row is
        // fetched again.
        let refetch = m.change.kind == .delete && m.prevRow != nil && store.serverGet(entity, id: rowId) == nil
        // The row goes back to the server row with the other writes on it.
        store.dropWrite(entity, id: rowId, opId: m.id)
        await mutations.markFailed(m.id, error: error, code: code)
        if refetch {
            Task { [weak self] in await self?.reconcile([entity]) }
        }
    }

    /// Permanent push errors must NOT retry: 400/403/404/409/422. A missing
    /// status (network throw) and 5xx/429/401/408 are transient → keep
    /// retrying with backoff.
    private func isPermanentPushError(_ status: Int?) -> Bool {
        guard let status else { return false }
        return [400, 403, 404, 409, 422].contains(status)
    }

    // MARK: - Optimistic mutations

    /// Insert a row with optimistic local update.
    ///
    /// The row is in the local store before the first suspension. Returns
    /// the row id once the server applies the write, or once the write is
    /// queued because the server could not be reached (offline, 5xx); a
    /// queued write that the server rejects later shows up as a failed
    /// mutation. Throws `MutationRejectedError` when the server rejects the
    /// write (policy denial, validation); the optimistic row is removed
    /// first. Parity with the TS `insert()`.
    ///
    /// Invariant: the optimistic ghost and the canonical server row share
    /// one id. The client mints a Pylon-shaped id, threads it through the
    /// data payload, and the server honors it on the canonical insert.
    @discardableResult
    public func insert(_ entity: String, _ data: Row) async throws -> String {
        let id = PylonIds.generate()
        var withId = data
        withId["id"] = .string(id)
        let change = ClientChange(entity: entity, row_id: id, kind: .insert, data: withId)
        let opId = await mutations.add(
            change, trackOutcome: true,
            owner: currentOwner().user, ownerKnown: currentOwner().known,
            ownerPending: !currentOwner().known,
            tenant: currentTenant().tenant, tenantKnown: currentTenant().known,
            onQueued: { [store] m in store.applyPendingWrite(opId: m.id, change: m.change, queuedAt: m.queuedAt) })
        try await sendAndAwait(opId)
        return id
    }

    /// Update a row with optimistic local update. Throws
    /// `MutationRejectedError` (after restoring the prior value) when the
    /// server rejects the write.
    public func update(_ entity: String, id: String, _ data: Row) async throws {
        // The row before the write (`PendingMutation.prevRow`).
        let prev = store.get(entity, id: id)
        let change = ClientChange(entity: entity, row_id: id, kind: .update, data: data)
        let opId = await mutations.add(
            change, prevRow: prev, trackOutcome: true,
            owner: currentOwner().user, ownerKnown: currentOwner().known,
            ownerPending: !currentOwner().known,
            tenant: currentTenant().tenant, tenantKnown: currentTenant().known,
            onQueued: { [store] m in store.applyPendingWrite(opId: m.id, change: m.change, queuedAt: m.queuedAt) })
        try await sendAndAwait(opId)
    }

    /// Delete a row with optimistic local update. Throws
    /// `MutationRejectedError` (after restoring the row) when the server
    /// rejects the delete.
    public func delete(_ entity: String, id: String) async throws {
        let prev = store.get(entity, id: id)
        let change = ClientChange(entity: entity, row_id: id, kind: .delete)
        let opId = await mutations.add(
            change, prevRow: prev, trackOutcome: true,
            owner: currentOwner().user, ownerKnown: currentOwner().known,
            ownerPending: !currentOwner().known,
            tenant: currentTenant().tenant, tenantKnown: currentTenant().known,
            onQueued: { [store] m in store.applyPendingWrite(opId: m.id, change: m.change, queuedAt: m.queuedAt) })
        try await sendAndAwait(opId)
    }

    /// Push, then wait for the mutation's outcome. The mutation was added
    /// with `trackOutcome`, so an outcome that lands during the push is
    /// kept for the wait.
    private func sendAndAwait(_ opId: String) async throws {
        await push()
        // The write joined a push after it took its batch, and the push
        // that would send it was skipped. It stays queued for the next
        // sync and its caller returns. Only this caller releases the
        // write: a write still being saved has not reached its own push.
        if followUpPushSkipped, !attemptedOps.contains(opId),
           await mutations.pending().contains(where: { $0.id == opId }) {
            await mutations.settleQueued(opId)
        }
        try await mutations.waitForOutcome(opId)
    }

    // MARK: - WebSocket

    private func deriveWsURL() -> URL {
        config.wsURL ?? Self.sameOriginWsURL(config.baseURL)
    }

    /// `/api/sync/ws` on the origin of `baseURL`. The server accepts the
    /// upgrade on its main port, so a proxy that forwards `/api/*` carries
    /// the socket too. Same as the TS transport's `deriveWsUrl`.
    static func sameOriginWsURL(_ baseURL: URL) -> URL {
        // Start from the base URL's own components: `URL.host` returns an IPv6
        // literal without brackets, and a URL built from it is invalid.
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: true) else {
            return baseURL
        }
        components.scheme = baseURL.scheme == "https" ? "wss" : "ws"
        components.user = nil
        components.password = nil
        components.path = "/api/sync/ws"
        components.query = nil
        components.fragment = nil
        return components.url ?? baseURL
    }

    /// Where a relay-mode socket connects. Mirrors the TS transport's
    /// `getRelayTarget` results.
    enum RelayTarget: Equatable {
        /// The relay ws URL (with the `since` cursor) and the signed blob.
        /// The blob travels in the `bearer.<blob>` subprotocol, not the
        /// URL, so the credential stays out of proxy/CDN access logs.
        case relay(url: URL, blob: String)
        /// The server does not use a relay for this app: connect to the
        /// server's own socket.
        case origin
        /// The token fetch failed: back off like a failed connect.
        case retry
    }

    /// Relay mode: `GET /api/sync/relay-token`. A 404 selects the server's
    /// socket for the rest of this engine's life.
    func fetchRelayTarget() async -> RelayTarget {
        if relayUnavailable { return .origin }
        let minted: PylonClient.RelayTokenResponse
        do {
            minted = try await client.syncRelayToken()
        } catch PylonError.http(status: 404, _, _) {
            relayUnavailable = true
            return .origin
        } catch {
            return .retry
        }
        let sep = minted.url.contains("?") ? "&" : "?"
        guard let url = URL(string: "\(minted.url)\(sep)since=\(cursor.last_seq)") else {
            return .retry
        }
        return .relay(url: url, blob: minted.token)
    }

    /// `sessionRead`: the session read of the token flip that closed the
    /// previous connection. The new connection waits for it instead of
    /// reading the session itself. Any other reconnect reads it afresh.
    private func connectWs(sessionRead flipRead: Task<Bool, Never>? = nil) async {
        guard running, !suspended else { return }
        transportGeneration &+= 1
        let generation = transportGeneration
        // The engine may stop or go to the background, or start another
        // attempt, during each await.
        func current() -> Bool { running && !suspended && generation == transportGeneration }
        // Re-auth before (re)opening the socket: detect a tenant/token change
        // that happened while it was closed (sign-out→in, org switch) so we
        // open with fresh credentials + a reset replica instead of streaming
        // the old identity's rows.
        let sessionRead: Bool
        if let flipRead {
            sessionRead = await flipRead.value
        } else {
            sessionRead = await refreshResolvedSession(flip: nil)
        }
        guard current() else { return }
        let url: URL
        let token: String?
        // Relay mode: mint a fresh signed connect target for THIS attempt.
        // The blob rides the bearer subprotocol (the factory prefixes
        // `bearer.`), so the machine session token never reaches the relay
        // and the blob never hits the URL.
        switch config.relay ? await fetchRelayTarget() : .origin {
        case let .relay(relayURL, blob):
            url = relayURL
            token = blob
        case .origin:
            url = deriveWsURL()
            token = await client.currentToken()
        case .retry:
            guard current() else { return }
            wsConnected = false
            scheduleReconnect()
            return
        }
        guard current() else { return }
        // A second connect (foreground and network recovery at once)
        // replaces the first socket; close it so only one stays open.
        receiveTask?.cancel()
        receiveTask = nil
        ws?.close()
        let socket = webSocketFactory(url, token)
        ws = socket
        do {
            try await socket.connect()
        } catch {
            if generation == transportGeneration {
                wsConnected = false
                if running { scheduleReconnect() }
            }
            return
        }
        guard current() else {
            socket.close()
            return
        }
        wsConnected = true
        openConnection(generation: generation)
        // Sweep rows that changed while disconnected — the WS only delivers
        // LIVE events, so a delete/update that landed during the outage is
        // otherwise missed. Skip right after a cold snapshot (already
        // authoritative). Debounced, so cheap on rapid reconnects.
        sweepAfterConnect(sessionRead: sessionRead)
        // Stable-window timer: only reset reconnectAttempts after the
        // socket has been alive for 5s. Mirrors the TS engine's logic to
        // prevent a 1008-then-disconnect loop from clearing the backoff.
        stableTimer?.cancel()
        let stable = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 5_000_000_000)
            guard let self else { return }
            await self.markStable()
        }
        stableTimer = stable

        // Re-subscribe any active CRDT rows on the fresh socket.
        for key in crdtSubscriptions {
            let parts = key.split(separator: "\u{0000}", maxSplits: 1)
            if parts.count == 2 {
                let entity = String(parts[0])
                let rowId = String(parts[1])
                try? await socket.send(text: jsonEncodeMessage(["type": "crdt-subscribe", "entity": entity, "rowId": rowId]))
            }
        }

        receiveTask = Task { [weak self] in
            guard let self else { return }
            await self.consume(socket: socket, generation: generation)
        }
    }

    /// Close the live transport and reconnect with fresh credentials.
    /// Used on an identity flip: the open socket was authenticated as the
    /// previous identity. The old consume loop sees a stale generation
    /// and does not schedule its own reconnect.
    /// Which transport `closeTransportForFlip` closed, for `reopenTransport`.
    private enum ClosedTransport { case none, websocket, sse }

    /// Close the live connection without opening a new one. A token flip
    /// closes it before the wipe, so no frame of the old identity lands in
    /// the new replica, and reopens it once the flip's session read exists.
    private func closeTransportForFlip() -> ClosedTransport {
        guard running else { return .none }
        closeConnection()
        switch config.transport {
        case .websocket:
            guard ws != nil else { return .none }
            transportGeneration &+= 1
            receiveTask?.cancel()
            receiveTask = nil
            ws?.close()
            ws = nil
            wsConnected = false
            return .websocket
        case .sse:
            guard sseStream != nil else { return .none }
            transportGeneration &+= 1
            sseTask?.cancel()
            sseTask = nil
            sseStream?.close()
            sseStream = nil
            return .sse
        case .poll:
            return .none
        }
    }

    private func reopenTransport(_ closed: ClosedTransport, sessionRead: Task<Bool, Never>) {
        guard running else { return }
        switch closed {
        case .websocket: Task { [weak self] in await self?.connectWs(sessionRead: sessionRead) }
        case .sse: Task { [weak self] in await self?.connectSse(sessionRead: sessionRead) }
        case .none: break
        }
    }

    private func cycleTransport() {
        guard running else { return }
        closeConnection()
        switch config.transport {
        case .websocket:
            guard ws != nil else { return }
            transportGeneration &+= 1
            receiveTask?.cancel()
            receiveTask = nil
            ws?.close()
            ws = nil
            wsConnected = false
            Task { [weak self] in await self?.connectWs() }
        case .sse:
            guard sseStream != nil else { return }
            transportGeneration &+= 1
            sseTask?.cancel()
            sseTask = nil
            sseStream?.close()
            sseStream = nil
            Task { [weak self] in await self?.connectSse() }
        case .poll:
            break
        }
    }

    private func markStable() {
        reconnectAttempts = 0
        stableTimer = nil
    }

    private func consume(socket: PylonWebSocket, generation: UInt64) async {
        do {
            for try await message in socket.messages() {
                // A buffered frame from a closed connection: its fence is
                // gone, and the frame could move the cursor past a change
                // the replica lacks.
                guard generation == transportGeneration else { break }
                switch message {
                case .text(let text):
                    await handleTextFrame(text)
                case .binary(let data):
                    let handlers = binaryHandlers.values
                    for h in handlers {
                        h(data)
                    }
                }
            }
        } catch {
            // Stream errored — fall through to reconnect path.
        }
        // A cycled socket (identity flip) already has a successor; only
        // the current generation drives a reconnect.
        guard generation == transportGeneration else { return }
        if socket.closedForResync { resyncAfterReconnect = true }
        wsConnected = false
        closeConnection()
        scheduleReconnect()
    }

    // MARK: - SSE transport (fallback)

    private func deriveSseURL() -> URL {
        if let override = config.sseURL { return override }
        var components = URLComponents(url: config.baseURL, resolvingAgainstBaseURL: false)!
        if let port = components.port {
            // pylon dev convention: SSE on port + 2 (WS on port + 1).
            components.port = port + 2
        }
        components.path = "/events"
        return components.url ?? config.baseURL
    }

    private func connectSse(sessionRead flipRead: Task<Bool, Never>? = nil) async {
        guard running, !suspended else { return }
        transportGeneration &+= 1
        let generation = transportGeneration
        // The engine may stop or go to the background, or start another
        // attempt, during each await.
        func current() -> Bool { running && !suspended && generation == transportGeneration }
        let sessionRead: Bool
        if let flipRead {
            sessionRead = await flipRead.value
        } else {
            sessionRead = await refreshResolvedSession(flip: nil)
        }
        guard current() else { return }
        let url = deriveSseURL()
        let token = await client.currentToken()
        guard current() else { return }
        sseTask?.cancel()
        sseStream?.close()
        let stream = sseStreamFactory(url, token)
        sseStream = stream
        openConnection(generation: generation)
        stream.connect()
        sweepAfterConnect(sessionRead: sessionRead)
        sseTask = Task { [weak self] in
            guard let self else { return }
            await self.consumeSse(stream: stream, generation: generation)
        }
    }

    private func consumeSse(stream: PylonEventStream, generation: UInt64) async {
        do {
            for try await event in stream.messages() {
                // See `consume(socket:generation:)`.
                guard generation == transportGeneration else { break }
                await handleTextFrame(event)
            }
        } catch {
            // Connection ended with an error — fall through to backoff.
        }
        guard generation == transportGeneration else { return }
        // The server ends a stream it cannot deliver to; the stream end
        // carries no reason, so every end counts.
        resyncAfterReconnect = true
        sseStream = nil
        closeConnection()
        // Same exponential backoff as the WS path so SSE clients don't form
        // a second reconnect wave on server restart.
        scheduleReconnect()
    }

    // MARK: - Connection fence

    /// The connection is open. Reconcile the rows that changed while it
    /// was down, unless the last pull read a whole snapshot.
    ///
    /// After `resyncAfterReconnect`, the sweep is a full reconcile, even
    /// right after a snapshot or another sweep: a pull does not bring back
    /// a lost `sync-reconcile` frame. A lost `session-changed` frame is
    /// covered by the session read before the connect; when that read
    /// failed, the flag stays for the next connection.
    private func sweepAfterConnect(sessionRead: Bool) {
        if resyncAfterReconnect {
            if sessionRead { resyncAfterReconnect = false }
            Task { [weak self] in await self?.reconcile(nil, ignoringInterval: true) }
        } else if !lastPullStartedFromZero {
            Task { [weak self] in await self?.reconcile() }
        }
    }

    /// A connection opened: hold its frames, wait for `sync-ready`, then
    /// pull and release them.
    private func openConnection(generation: UInt64) {
        endSyncReadyWait()
        connectionOpen = true
        connectionOrdered = false
        connectionReadyAt = nil
        connectionHold = ConnectionHold(generation: generation)
        scheduleLiveCatchUp(generation: generation)
        Task { [weak self] in await self?.runConnectionPull(generation: generation, waitForReady: true) }
    }

    /// The connection closed: drop the fence. Held events are above the
    /// cursor; the next connection's pull delivers them.
    private func closeConnection() {
        connectionOpen = false
        connectionOrdered = false
        liveCatchUpTask?.cancel()
        liveCatchUpTask = nil
        connectionReadyAt = nil
        connectionHold = nil
        endSyncReadyWait()
    }

    private func endSyncReadyWait(generation: UInt64? = nil) {
        guard let waiter = syncReadyWaiter else { return }
        if let generation, waiter.generation != generation { return }
        syncReadyWaiter = nil
        waiter.continuation.resume()
    }

    private func connectionIsCurrent(_ generation: UInt64) -> Bool {
        running && connectionOpen && generation == transportGeneration
    }

    /// Pull until a pull that started after `sync-ready` (or after the wait
    /// for it ran out) has succeeded, then apply the held frames.
    private func runConnectionPull(generation: UInt64, waitForReady: Bool) async {
        // This runs in a task that `openConnection` starts, so `sync-ready`
        // can arrive before the wait below is set up. `onSyncReady` then
        // finds no waiter and records `connectionReadyAt`: do not wait for
        // a frame that already came.
        if waitForReady, connectionReadyAt == nil {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                syncReadyWaiter = (generation, continuation)
                Task { [weak self] in
                    try? await Task.sleep(nanoseconds: SyncEngine.syncReadyTimeoutNanos)
                    await self?.endSyncReadyWait(generation: generation)
                }
            }
        }
        while true {
            guard connectionIsCurrent(generation) else { return }
            let mark = pullStarts
            // A pull started from here on starts after the mark. Another
            // pull that started after it and succeeded counts too.
            if lastSucceededPullStart <= mark { await pull() }
            guard connectionIsCurrent(generation) else { return }
            if lastSucceededPullStart <= mark {
                // The held events are above the cursor; a later pull reads
                // them from the log.
                connectionHold = nil
                // A pull still out may have read the log before the
                // dropped frames: only one numbered after them lifts it.
                requireCatchUp(after: pullStarts)
                // A pull that lost the hold to a newer one schedules no
                // retry; make sure one is coming.
                if pullHoldOwner == nil, pullRetryTask == nil { schedulePullRetry() }
                return
            }
            // `sync-ready` arrived while that pull ran, so the pull may have
            // started before the server registered the connection.
            if let readyAt = connectionReadyAt, readyAt > mark { continue }
            break
        }
        guard let hold = connectionHold, hold.generation == generation else { return }
        connectionHold = nil
        if hold.overflowed {
            requireCatchUp(after: pullStarts)
            await pull()
            return
        }
        // Events the pull already applied are below the cursor and skipped.
        for change in hold.events {
            guard await applyLiveEvent(change) else { break }
        }
    }

    /// Pull every `liveCatchUpInterval` to 1.5 times that while the
    /// connection `generation` is open.
    private func scheduleLiveCatchUp(generation: UInt64) {
        liveCatchUpTask?.cancel()
        liveCatchUpTask = nil
        guard let base = Self.liveCatchUpBase(config.liveCatchUpInterval) else { return }
        liveCatchUpTask = Task { [weak self] in
            while true {
                let wait = base + Double.random(in: 0...(base * 0.5))
                try? await Task.sleep(nanoseconds: UInt64(wait * 1_000_000_000))
                guard !Task.isCancelled, let self,
                      await self.runLiveCatchUp(generation) else { return }
            }
        }
    }

    /// Pull if the connection `generation` is still open and the app is in
    /// the foreground. The check and the pull's start run in one actor
    /// turn. Returns false when the connection is gone.
    private func runLiveCatchUp(_ generation: UInt64) async -> Bool {
        guard connectionIsCurrent(generation), !suspended else { return false }
        await pull()
        return true
    }

    /// The largest `liveCatchUpInterval`, in seconds (about 16 days), so
    /// the delay with jitter fits in nanoseconds. Parity with the TS cap.
    private static let liveCatchUpMaxSeconds: TimeInterval = 1_431_655

    /// `liveCatchUpInterval`, capped. `nil`: off (zero, negative, or not a
    /// finite number). Parity with the TS engine.
    private static func liveCatchUpBase(_ configured: TimeInterval) -> TimeInterval? {
        guard configured.isFinite, configured > 0 else { return nil }
        return min(configured, liveCatchUpMaxSeconds)
    }

    /// A live change skipped a number on a connection that does not keep
    /// the order: the change in between may be lost. Stop applying live
    /// changes until a pull that starts now succeeds. Jumps before that
    /// pull starts share it.
    private func onLiveGap() {
        let mark = pullStarts
        if catchUpRequired && catchUpAfter >= mark { return }
        requireCatchUp(after: mark)
        guard pullHoldOwner == nil else { return }
        startCatchUpPull()
    }

    /// The open connection's `sync-ready` frame.
    private func onSyncReady(ordered: Bool) {
        guard connectionOpen, connectionReadyAt == nil else { return }
        connectionOrdered = ordered
        connectionReadyAt = pullStarts
        if syncReadyWaiter != nil {
            endSyncReadyWait()
            return
        }
        // A fence still up re-pulls on its own (see `runConnectionPull`).
        if connectionHold != nil { return }
        // The wait ran out and the fence came down before the server
        // registered the connection. A change committed in between reached
        // neither that pull nor this connection: fence again and pull.
        let generation = transportGeneration
        connectionHold = ConnectionHold(generation: generation)
        Task { [weak self] in await self?.runConnectionPull(generation: generation, waitForReady: false) }
    }

    /// Stop applying live frames until a pull started after pull number
    /// `mark` succeeds.
    private func requireCatchUp(after mark: Int) {
        catchUpRequired = true
        catchUpAfter = max(catchUpAfter, mark)
    }

    /// Hold a live change while the connection is being set up. Returns
    /// false when no fence is up. Mutates the stored hold in place, so the
    /// events array is not copied per frame.
    private func holdForConnection(_ change: ChangeEvent, bytes: Int) -> Bool {
        guard connectionHold != nil else { return false }
        if connectionHold!.overflowed { return true }
        connectionHold!.events.append(change)
        connectionHold!.bytes += bytes
        if connectionHold!.events.count > SyncEngine.connectionHoldMaxEvents
            || connectionHold!.bytes > SyncEngine.connectionHoldMaxBytes {
            connectionHold!.overflowed = true
            connectionHold!.events = []
            connectionHold!.bytes = 0
        }
        return true
    }

    /// A live frame could not be read. Later frames must not move the
    /// cursor past it: stop applying them and catch up through a pull that
    /// starts after it. One catch-up pull at a time: a pull already out
    /// starts the next when it lands (see `pull()`).
    private func onMalformedFrame() {
        if connectionHold != nil {
            connectionHold!.overflowed = true
            connectionHold!.events = []
        }
        requireCatchUp(after: pullStarts)
        guard pullHoldOwner == nil else { return }
        startCatchUpPull()
    }

    /// Start the catch-up pull unless one is already out.
    private func startCatchUpPull() {
        guard running, !suspended, catchUpPullTask == nil else { return }
        catchUpPullTask = Task { [weak self] in
            guard let self else { return }
            let outcome = await self.runPull()
            await self.endCatchUpPull(outcome)
        }
    }

    /// The catch-up pull finished without lifting the fence (it lost the
    /// hold to another pull, or started too early), and no other pull or
    /// retry is out. After a success, start another now; after a failure
    /// that lost the hold, retry with backoff.
    private func endCatchUpPull(_ outcome: PullOutcome) {
        catchUpPullTask = nil
        guard catchUpRequired, pullHoldOwner == nil, pullRetryTask == nil,
              lastSucceededPullStart <= catchUpAfter else { return }
        if outcome.ok {
            startCatchUpPull()
        } else if outcome.lostHold {
            // It failed after losing the hold, so it scheduled no retry.
            // Other failures follow the pull's error policy.
            schedulePullRetry()
        }
    }

    /// Tests: frames passed to `handleTextFrame` come from a connection
    /// that keeps the order, so a skipped number is not a lost change.
    func assumeOrderedConnection() {
        connectionOrdered = true
    }

    // Internal (not private) so tests can inject a live frame mid-pull —
    // the leapfrog regression drives this exact entry point.
    func handleTextFrame(_ text: String) async {
        guard let data = text.data(using: .utf8),
              let parsed = try? JSONDecoder().decode(WSEnvelope.self, from: data) else {
            // A typed message whose fields have other shapes is skipped, as
            // before. Anything else may be a change.
            let object = text.data(using: .utf8).flatMap { try? JSONSerialization.jsonObject(with: $0) }
            let typed = (object as? [String: Any])?["type"] is String
            if !typed || looksLikeChange(object) { onMalformedFrame() }
            return
        }
        if parsed.type == "sync-ready" {
            onSyncReady(ordered: parsed.ordered == 1)
            return
        }
        // Change-shaped, but not a whole change; or neither a change nor a
        // typed message.
        if parsed.toChangeEvent() == nil,
           (parsed.seq != nil && parsed.entity != nil && parsed.kind != nil) || parsed.type == nil {
            onMalformedFrame()
            return
        }
        if let change = parsed.toChangeEvent() {
            // Reset fence (see `resetDepth`).
            if resetDepth > 0 { return }
            // Connection fence (see `connectionHold`).
            if holdForConnection(change, bytes: data.count) { return }
            // Pull fence: while a pull is in flight, hold live frames so
            // they can't advance the cursor past rows the pull hasn't
            // delivered yet (see `pullHold`). Replayed after the pull.
            if pullHold != nil {
                pullHold?.append(change)
                return
            }
            // Catch-up fence (see `catchUpRequired`).
            if catchUpRequired { return }
            await applyLiveEvent(change)
        } else if parsed.type == "presence" {
            store.notify()
        } else if parsed.type == "row-revoked", let entity = parsed.entity, let rowId = parsed.row_id {
            // Server-driven revocation: this client lost read access to
            // one row. Drop it at the carried seq (else the current cursor)
            // so a racing late frame for the same row cannot resurrect it.
            let seq = (parsed.seq ?? 0) > 0 ? parsed.seq! : cursor.last_seq
            await handleRowRevocation(entity: entity, rowId: rowId, tombstoneSeq: seq)
        } else if parsed.type == "session-changed" {
            // Session mutated server-side (select-org / clear-org / revoke).
            // Re-read /api/auth/me; a tenant flip resets the replica.
            await notifySessionChanged()
        }
    }

    /// Apply a `row-revoked` envelope. Distinct from a delete change event:
    /// it has no global seq and only this recipient's visibility changed.
    /// Mirrors the TS `handleRowRevocation`.
    private func handleRowRevocation(entity: String, rowId: String, tombstoneSeq: Int64) async {
        // A reconcile fetch in flight may have read the row before the
        // server revoked it. Without this it would put the row back.
        noteTouchedForReconcile(entity: entity, rowId: rowId)
        let removed = store.revokeRow(entity, id: rowId, tombstoneSeq: tombstoneSeq)
        if removed, let persistence {
            try? await persistence.persist(ChangeEvent(
                seq: tombstoneSeq, entity: entity, row_id: rowId, kind: .delete, data: nil, timestamp: ""))
            store.notify()
        }
        // Catch-up pull so any in-flight frame above the revocation seq is
        // resolved against server truth.
        Task { [weak self] in await self?.pull() }
    }

    /// Apply one live change event through the seq gate: already-seen
    /// seqs are dropped, newer ones apply and advance (+persist) the
    /// cursor. Shared by the direct WS path and the post-pull replay.
    ///
    /// The frame applies to memory at once; its row and the cursor queue
    /// for the writer and reach disk in the next transaction (group
    /// commit), so a burst of frames costs one SQLite transaction per
    /// write in flight instead of two per frame.
    ///
    /// Returns false when the change skipped a number on a connection that
    /// does not keep the order: the changes from it on arrive through the
    /// catch-up pull.
    @discardableResult
    private func applyLiveEvent(_ change: ChangeEvent) async -> Bool {
        if !connectionOrdered && change.seq > cursor.last_seq + 1 {
            onLiveGap()
            return false
        }
        if change.seq > cursor.last_seq {
            noteTouchedForReconcile([change])
            let rows = store.applyChangesInMemory([change])
            cursor = SyncCursor(last_seq: change.seq)
            store.releaseAcked(change.seq)
            await persistInOrder(rows, cursor: cursor, wait: false)
        }
        return true
    }

    /// Queue rows (+ cursor) for the writer. `wait: true` returns once
    /// they are on disk. The writer runs one batch at a time, in FIFO
    /// order, so disk order matches memory order.
    private func persistInOrder(_ rows: [ChangeEvent], cursor: SyncCursor?, wait: Bool) async {
        guard persistence != nil else { return }
        if rows.isEmpty && cursor == nil { return }
        pendingWrites.append(contentsOf: rows)
        if let cursor, !persistDegraded { pendingCursor = cursor }
        if !writerRunning {
            writerRunning = true
            Task { await self.runWriter() }
        }
        if wait {
            await withCheckedContinuation { writeWaiters.append($0) }
        }
    }

    private func runWriter() async {
        while !pendingWrites.isEmpty || pendingCursor != nil {
            let batch = pendingWrites
            let batchCursor = pendingCursor
            let waiters = writeWaiters
            pendingWrites = []
            pendingCursor = nil
            writeWaiters = []
            // The tag on disk is not these rows' session: they stay in
            // memory, and the cursor stays back so a restart pulls them.
            if persistence != nil, !identityConfirmed() { persistDegraded = true }
            if let persistence, identityConfirmed() {
                do {
                    try await persistence.persistBatch(batch, cursor: persistDegraded ? nil : batchCursor)
                } catch {
                    // The transaction rolled back: keep memory authoritative
                    // and freeze the on-disk cursor so a restart re-pulls.
                    persistDegraded = true
                }
            }
            for w in waiters { w.resume() }
        }
        writerRunning = false
        let idle = writeWaiters
        writeWaiters = []
        for w in idle { w.resume() }
    }

    /// Wait until every queued write is on disk. Tests and `resetReplica`
    /// use it.
    func waitForPersistIdle() async {
        if !writerRunning { return }
        await withCheckedContinuation { writeWaiters.append($0) }
    }

    private func scheduleReconnect() {
        guard running, !suspended else { return }
        reconnectAttempts += 1
        let delay = computeBackoff(attempts: reconnectAttempts, baseDelay: config.reconnectBaseDelay)
        reconnectTask?.cancel()
        reconnectTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled, let self else { return }
            await self.reconnectAfterBackoff()
        }
    }

    private func reconnectAfterBackoff() async {
        reconnectTask = nil
        guard running, !suspended else { return }
        await pull()
        await connectTransport()
    }

    private func startPolling() {
        guard running, !suspended else { return }
        let interval = config.pollInterval
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while let self, await self.isLive {
                try? await Task.sleep(nanoseconds: UInt64(interval * 1_000_000_000))
                if Task.isCancelled { return }
                // Push then pull, like the TS `performPollTick`. No
                // reconcile here: a full per-entity refetch every tick
                // re-downloaded every table on every poll.
                await self.push()
                await self.pull()
            }
        }
    }

    // MARK: - Resolved session + identity flip

    public func currentResolvedSession() -> ResolvedSession {
        resolvedSession
    }

    /// Whether `/api/auth/me` has answered during this run. Before that,
    /// `currentResolvedSession()` is the empty placeholder, which readers
    /// must not mistake for a signed-out user. Mirrors the TS
    /// `SyncEngine.sessionResolved()`.
    public func isSessionResolved() -> Bool {
        lastSeenTenantObserved
    }

    public func refreshResolvedSession() async {
        await refreshResolvedSession(flip: nil)
    }

    /// The read a token-flip pull sends with its rebuild: the token the
    /// pull saw and the `replicaEpoch` of the rebuilt replica.
    struct FlipRead: Sendable {
        let token: String?
        let epoch: UInt64
    }

    /// Returns false when /api/auth/me could not be read.
    /// `flip`: the read a token-flip pull sent with its rebuild. It skips
    /// the reset only when it read the pull's token, no session change was
    /// reported after it went out, and the replica was not reset since.
    @discardableResult
    private func refreshResolvedSession(flip: FlipRead?) async -> Bool {
        do {
            let tokenUsed = await client.currentToken()
            sessionReadSeq &+= 1
            let seq = sessionReadSeq
            let next = try await client.me()
            // A cancelled read (an identity retry that `stop()` cancelled)
            // applies nothing.
            if Task.isCancelled { return false }
            await acquireSessionApply()
            // `stop()` can cancel the read while it waits for the lock.
            if Task.isCancelled {
                releaseSessionApply()
                return false
            }
            // An answer for a token that changed since the request went out
            // describes the previous sign-in. Applying it would mark the new
            // token as seen with the old identity, so ask again. Checked
            // with the lock held: the token can change while this answer
            // waits for it. The lock is released before the new read.
            let tokenNow = await client.currentToken()
            // `stop()` can cancel the read during the token read.
            if Task.isCancelled {
                releaseSessionApply()
                return false
            }
            if tokenNow != tokenUsed {
                releaseSessionApply()
                return await refreshResolvedSession(flip: nil)
            }
            defer { releaseSessionApply() }
            // The answer to a request sent after this one was applied
            // already. This answer can describe the session before a change
            // (an org switch), and applying it would undo the change and
            // wipe the writes queued under it.
            if seq < sessionAppliedSeq { return true }
            let answersReportedChange = sessionReadOwed() && seq > sessionChangeSeq
            sessionAppliedSeq = seq
            // The answer satisfies the read the retry waited for: the next
            // failure starts the backoff again (TS `commit`).
            identityRetryAttempts = 0
            // After a reported change, the rebuild may hold the rows from
            // before it. A read of another token, or a reset since the
            // rebuild, leaves rows this answer does not describe.
            let alreadyReset = flip.map {
                seq > sessionChangeSeq && $0.token == tokenUsed && $0.epoch == replicaEpoch
            } ?? false
            let firstResolution = !lastSeenTenantObserved
            let prevUserId = replicaUserKnown ? replicaUserId : resolvedSession.userId
            let userFlip = lastSeenTenantObserved && prevUserId != next.userId
            // Same verdict as the TS SessionResolver.inspectSession:
            //   tenantChanged      — a tenant we had observed moved.
            //   isFirstResolution  — null → X: the engine started before
            //                        select-org landed; the cached rows ARE
            //                        for the new tenant, so no wipe.
            //   replicaInvalidated — a real X → Y (or X → null) flip.
            let tenantNow = next.tenantId
            let tenantChanged = !userFlip && lastSeenTenantObserved && lastSeenTenant != tenantNow
            let isFirstResolution = lastSeenTenantObserved && lastSeenTenant == nil && tenantNow != nil
            let replicaInvalidated = tenantChanged && !isFirstResolution
            // `resetOnTenantFlip: false` — membership-scoped reads: the
            // replica is valid across all the user's orgs, so keep every
            // row and reconcile to pick up rows of an org the user only
            // just joined (their change events predate membership).
            let skipReset = !config.resetOnTenantFlip
            // The tenant moved: the replica is wiped unless a token-flip
            // pull already rebuilt it. Queued writes stay: each carries the
            // tenant it was made in. Push holds the previous tenant's (they
            // go after a switch back) and sends the new tenant's, and the
            // server refuses any write whose tenant is not its session's
            // (`expect`).
            let wipeReplica = replicaInvalidated && !skipReset && !alreadyReset
            // Recorded before the first await: a push that runs during the
            // reset below checks writes against this token. When the answer
            // names another user, owned writes wait from here: until the
            // owner below changes, the new token and the previous owner do
            // not match. Each branch below clears the wait.
            if prevUserId != next.userId { identityPending = true }
            sessionToken = tokenUsed
            sessionTokenKnown = true
            // The first answer checks the stored replica: rows stored for
            // another user or tenant are dropped (from disk too), and the
            // ones of this session show. A replica already shown offline as
            // the stored identity is wiped and pulled again.
            let storedForOther = firstResolution && storedIdentityDiffers(next)
            let wasAssumed = storedIdentityAssumed
            if firstResolution {
                storedIdentityAssumed = false
                releaseStoredRows(show: !storedForOther)
            }
            // Writes made before any session resolved belong to this one.
            if firstResolution {
                await mutations.stampPendingOwner(next.userId, tenant: next.tenantId)
            }
            await tagReplicaIdentity(next)
            if storedForOther {
                await resetReplica(wipeMutations: false)
                if wasAssumed { Task { await self.pullUnlessStopped() } }
            }
            // USER flip (sign-in, sign-out, account switch). The rows, the
            // cursor, and the live socket belong to the previous identity,
            // and the tenant verdict below misses the common case where
            // both sides have no tenant (anonymous → signed in). Wipe,
            // reconnect as the new identity, and pull every entity from
            // zero. Always wipes, whatever `resetOnTenantFlip` says.
            // Parity with the TS engine's `applySessionTransition`.
            if userFlip {
                // Claim the flip before any await: a refresh that runs
                // during it (the reconnect's `connectWs`) must not see it
                // again and reset a second time.
                replicaUserId = next.userId
                replicaUserKnown = true
                lastSeenTenant = next.tenantId
                lastSeenTenantObserved = true
                // Owned writes wait while the flip runs.
                identityPending = true
                defer {
                    identityPending = false
                    identityRetryAttempts = 0
                }
                if !alreadyReset {
                    // Mark the current token as seen so the pull below does
                    // not detect the same flip and reset a second time.
                    lastSeenToken = await client.currentToken()
                    lastSeenTokenObserved = true
                    // Close the old identity's socket before the wipe. Queued
                    // writes stay: push drops the ones of another user.
                    cycleTransport()
                    resolvedSession = next
                    store.notify()
                    await resetAndPull(wipeMutations: false)
                } else {
                    resolvedSession = next
                    store.notify()
                }
                if !(await mutations.pending().isEmpty) { Task { await self.pushUnlessStopped() } }
                return true
            }
            replicaUserId = next.userId
            replicaUserKnown = true
            // A token change for the same user (rotation): the owner is
            // known again. Writes that waited for it are pushed below.
            let ownerResolved = identityPending
            identityPending = false
            if ownerResolved { identityRetryAttempts = 0 }
            // Record the tenant before any await so a refresh that runs
            // during the reset sees no second flip. Writes made from here on
            // are made in the new tenant.
            lastSeenTenant = tenantNow
            lastSeenTenantObserved = true
            if next != resolvedSession {
                resolvedSession = next
                store.notify()
            }
            // Writes made during the awaits above (the identity save) with
            // no session known were made in this one.
            if firstResolution {
                await mutations.stampPendingOwner(next.userId, tenant: next.tenantId)
            }
            // The writes on screen were shown for the previous session (or,
            // on the first answer, read from the stored queue): show the ones
            // this session sees and take off the others.
            if firstResolution || tenantChanged { await showWritesOfSession() }
            if wipeReplica {
                // Wipe rows, then re-pull from zero under the new tenant. The
                // writes this session sees go back on screen once the wipe is
                // done (`showWritesOfSession` below), and the new tenant's go.
                await resetAndPull(wipeMutations: false)
                await showWritesOfSession()
            } else if tenantChanged && !alreadyReset {
                // No wipe (membership-scoped reads, or null → X): pull the
                // delta under the new tenant.
                await pull()
            }
            if tenantChanged && skipReset && !alreadyReset {
                await reconcile()
            }
            // Writes that waited for the owner, the tenant change, or this
            // answer (a reported change, or a refused push) can go now. Each
            // queued write is decided again in this session, so a push that
            // ended before this answer does not count as having sent them.
            if ownerResolved || tenantChanged || answersReportedChange,
               !(await mutations.pending().isEmpty) {
                attemptedOps = []
                Task { await self.pushUnlessStopped() }
            }
            return true
        } catch {
            // /api/auth/me failures are transient. While the token's owner is
            // unknown or a reported change waits for an answer, retry with
            // backoff; otherwise the next pull or reconnect reads again.
            if identityPending || sessionReadOwed() { scheduleIdentityRetry() }
            return false
        }
    }

    /// A session change was reported and no answer to a request sent after
    /// it has been applied yet.
    private func sessionReadOwed() -> Bool {
        sessionAppliedSeq <= sessionChangeSeq
    }

    private func acquireSessionApply() async {
        if !sessionApplying {
            sessionApplying = true
            return
        }
        await withCheckedContinuation { sessionApplyWaiters.append($0) }
    }

    /// Hands the lock to the next waiter, if any.
    private func releaseSessionApply() {
        if sessionApplyWaiters.isEmpty {
            sessionApplying = false
        } else {
            sessionApplyWaiters.removeFirst().resume()
        }
    }

    /// Reset, then pull from zero with live frames held in between: a frame
    /// that applied after the reset and before the pull opened its hold
    /// would move the cursor and turn the snapshot into a delta. Parity
    /// with TS `resetAndPull`.
    private func resetAndPull(wipeMutations: Bool) async {
        await resetReplica(wipeMutations: wipeMutations)
        pullHold = []
        pullHoldOwner = nil
        await pull()
    }

    /// The user a write made now belongs to: the resolved session (during
    /// a token change, the one committed before it), else the stored
    /// replica's identity. `known == false` when neither. The tenant comes
    /// from the same session (`currentTenant`). Parity with TS `writeStamp`.
    private func currentOwner() -> (user: String?, known: Bool) {
        if replicaUserKnown { return (replicaUserId, true) }
        if lastSeenTenantObserved { return (resolvedSession.userId, true) }
        if let stored = storedIdentity { return (stored.userId, true) }
        return (nil, false)
    }

    /// The tenant a write made now is made in, from the same session as
    /// `currentOwner`. `known == false` with no session, or a stored
    /// identity saved without a tenant (such a write is sent in any tenant
    /// of its owner).
    private func currentTenant() -> (tenant: String?, known: Bool) {
        if lastSeenTenantObserved { return (lastSeenTenant, true) }
        if let stored = storedIdentity, stored.tenantKnown { return (stored.tenantId, true) }
        return (nil, false)
    }

    /// Record `next` as the replica's identity, in memory and on disk. A
    /// failed save leaves the disk tag unconfirmed: rows wait (see
    /// `identityConfirmed`) and the next answer saves again.
    private func tagReplicaIdentity(_ next: ResolvedSession) async {
        let tag = StoredIdentity(userId: next.userId, tenantId: next.tenantId)
        storedIdentity = tag
        guard let persistence else { return }
        if savedIdentityOnDisk == tag {
            tagStale = false
            return
        }
        do {
            try await persistence.saveStoredIdentity(tag)
            savedIdentityOnDisk = tag
            if storedIdentity == tag { tagStale = false }
        } catch {
            // Unconfirmed: rows are not saved until a save succeeds.
        }
    }

    /// Whether storage holds the tag of the rows in memory. A replica
    /// stored before tags existed has none until the first answer tags it.
    func identityConfirmed() -> Bool {
        persistence == nil || (!tagStale && savedIdentityOnDisk == storedIdentity)
    }

    /// Whether the stored replica was stored for another user, or (unless
    /// reads are membership-scoped) another tenant, than `session`. A
    /// replica with no tag, or a tag with no tenant, is checked as far as it
    /// says. Parity with TS `storedIdentityDiffers`.
    private func storedIdentityDiffers(_ session: ResolvedSession) -> Bool {
        guard let stored = storedIdentity else { return false }
        if stored.userId != session.userId { return true }
        guard stored.tenantKnown, config.resetOnTenantFlip else { return false }
        return stored.tenantId != session.tenantId
    }

    /// Show (or drop) the rows and cursor held since start.
    private func releaseStoredRows(show: Bool) {
        guard let rows = heldRows else { return }
        let held = heldCursor
        heldRows = nil
        heldCursor = nil
        guard show else { return }
        var any = false
        for (entity, entityRows) in rows {
            for row in entityRows {
                guard let id = row["id"]?.stringValue else { continue }
                store.applyChange(ChangeEvent(seq: 0, entity: entity, row_id: id, kind: .insert, data: row, timestamp: ""))
                any = true
            }
        }
        if let held { cursor = held }
        if any { store.notify() }
    }

    /// No session answer at start: show the stored replica and the queued
    /// writes of the stored identity. The first answer checks them.
    private func assumeStoredIdentity() async {
        storedIdentityAssumed = true
        releaseStoredRows(show: true)
        await showWritesOfSession()
    }

    private enum PushVerdict { case send, hold, discard }

    /// What push does with a queued write, by its owner and tenant. Parity
    /// with TS `pushable`: send it as its owner (or a guest's write after
    /// that guest signed in); hold it while nobody is signed in or a token
    /// change is unresolved; discard it once another user is signed in. A
    /// write of the signed-in user made in another tenant is held: it goes
    /// after a switch back to that tenant. The server checks the same rule
    /// against its own session (`expect`), so a switch this engine has not
    /// read yet refuses the push with `SESSION_CHANGED`.
    private func pushable(_ m: PendingMutation, token: String?) -> PushVerdict {
        if m.ownerPending == true { return .hold }
        guard m.ownerKnown == true else { return .send }
        // Owned writes push only as the session resolved this run.
        if identityPending || !(replicaUserKnown || lastSeenTenantObserved) { return .hold }
        // The token changed since the session was fetched: it may be
        // someone else's. Hold until a refresh says whose it is.
        if sessionTokenKnown && token != sessionToken {
            identityPending = true
            return .hold
        }
        return sessionVerdict(m)
    }

    /// The owner and tenant rule against the resolved session, without the
    /// token check. Parity with TS `sessionVerdict`.
    private func sessionVerdict(_ m: PendingMutation) -> PushVerdict {
        if m.ownerPending == true || m.ownerKnown != true { return .send }
        // Offline before any answer, the stored identity's writes show.
        if !lastSeenTenantObserved, !replicaUserKnown {
            guard storedIdentityAssumed, let stored = storedIdentity else { return .hold }
            guard m.owner == stored.userId else { return .hold }
            guard m.tenantKnown == true, stored.tenantKnown else { return .send }
            return m.tenant == stored.tenantId ? .send : .hold
        }
        let nowUser = replicaUserKnown ? replicaUserId : resolvedSession.userId
        if m.owner == nowUser {
            guard m.tenantKnown == true, lastSeenTenantObserved else { return .send }
            return m.tenant == lastSeenTenant ? .send : .hold
        }
        guard let user = nowUser else { return .hold }
        if (m.owner?.hasPrefix("guest_") ?? false) && !user.hasPrefix("guest_") { return .send }
        return .discard
    }

    /// The session a push is checked against: the user and tenant of the
    /// session resolved this run. `nil` before one resolved.
    private func currentSessionExpect() -> SessionExpect? {
        guard lastSeenTenantObserved else { return nil }
        let user = replicaUserKnown ? replicaUserId : resolvedSession.userId
        return SessionExpect(user_id: user, tenant_id: lastSeenTenant)
    }


    /// Show the queued writes the resolved session sees (`sessionVerdict`
    /// sends them) and take the others off the screen: a write held for
    /// another tenant shows only after a switch back to it.
    private func showWritesOfSession() async {
        let storedIds = await mutations.storedIds()
        var shown: [PendingMutation] = []
        for m in await mutations.pending() {
            if sessionVerdict(m) == .send {
                shown.append(m)
            } else {
                store.dropWrite(m.change.entity, id: m.change.row_id, opId: m.id)
            }
        }
        store.applyPendingWrites(shown, source: { storedIds.contains($0.id) ? .stored : .local })
    }

    /// Writes wait on an unresolved token change, or a read after a reported
    /// session change failed: retry the session refresh with backoff (1 s,
    /// 2 s, ... 30 s) until it answers; the refresh then pushes held writes.
    private func scheduleIdentityRetry() {
        guard !identityRetryScheduled, running else { return }
        identityRetryScheduled = true
        let attempt = identityRetryAttempts
        identityRetryAttempts += 1
        let delayMs = min(30_000, 1000 * (1 << min(attempt, 5)))
        identityRetryKey &+= 1
        let key = identityRetryKey
        identityRetryTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            guard !Task.isCancelled else { return }
            await self?.runIdentityRetry(key)
        }
    }

    private func cancelIdentityRetry() {
        identityRetryTask?.cancel()
        identityRetryTask = nil
        identityRetryScheduled = false
    }

    /// `key`: the retry's number. Its task handle stays set through the
    /// read, so `stop()` can cancel the read, and a cancelled read applies
    /// nothing.
    /// The retry stays marked as scheduled until its read finishes, so a
    /// push during the read starts no second retry, and `stop()` cancels
    /// the task that reads.
    private func runIdentityRetry(_ key: UInt64) async {
        defer {
            if identityRetryKey == key {
                identityRetryTask = nil
                identityRetryScheduled = false
            }
        }
        // enterForeground refreshes the session; a stopped engine reads
        // nothing.
        guard running, !suspended else { return }
        await retrySessionRead()
        guard !Task.isCancelled, running else { return }
        identityRetryScheduled = false
        if identityPending || !(replicaUserKnown || lastSeenTenantObserved) || sessionReadOwed() {
            scheduleIdentityRetry()
        }
    }

    /// Read the session again after a read failed. The answer is compared
    /// with the applied session: a replica a token-flip pull rebuilt since
    /// is reset again when they differ, because nothing says which tenant
    /// its rows belong to.
    func retrySessionRead() async {
        await refreshResolvedSession(flip: nil)
    }

    public func notifySessionChanged() async {
        sessionChangeSeq = sessionReadSeq
        await refreshResolvedSession()
    }

    /// Drop the local replica and reset the cursor to 0 so the next pull
    /// resnapshots. Wipes BOTH memory and the on-disk rows (else a phantom
    /// replica rehydrates on next launch). `wipeMutations` is true on an
    /// IDENTITY flip (token/tenant) — the outgoing identity's un-pushed writes
    /// must not be replayed under the new token; false on a same-identity 410
    /// resnapshot, where pending offline writes are still valid and must
    /// survive. Mirrors the TS `resetReplicaInner({ wipeMutations })`.
    public func resetReplica(wipeMutations: Bool = false) async {
        replicaEpoch &+= 1
        // Frames buffered by an in-flight pull belong to the wiped replica.
        if pullHold != nil { pullHold = [] }
        resetDepth += 1
        defer { resetDepth -= 1 }
        // Stored rows not shown yet belong to the replica being wiped.
        heldRows = nil
        heldCursor = nil
        cursor = SyncCursor()
        store.clearAll()
        cancelReconcileRetry()
        // Drop writes queued for the old replica and let an in-flight batch
        // finish BEFORE clearing disk, so none of it lands after the wipe.
        pendingWrites = []
        pendingCursor = nil
        await waitForPersistIdle()
        persistDegraded = false
        if let persistence {
            try? await persistence.clearRows()
            try? await persistence.saveCursor(SyncCursor())
        }
        if wipeMutations { await mutations.wipeAll() }
        // Replica wiped + cursor reset to 0 — the next pull re-snapshots from
        // scratch. Re-enter loading so an org switch shows a skeleton (not an
        // empty list) until that re-pull lands; re-arm the fallback so it can't
        // pin. The next pull's success re-settles it. (TS resetReplicaInner
        // parity — the useQuery loading-flash fix, framework #315.)
        _initialSyncSettled = false
        _synced = false
        store.notify()
        armInitialSyncFallback()
    }

    // MARK: - Presence + topics

    public func setPresence(_ data: [String: JSONValue]) async {
        presenceData = data
        try? await sendWs(["type": "presence", "event": "update", "data": .object(data)])
    }

    public func publishTopic(_ topic: String, data: JSONValue) async {
        try? await sendWs(["type": "topic", "topic": .string(topic), "data": data])
    }

    private func sendWs(_ msg: [String: JSONValue]) async throws {
        guard let ws else { return }
        let text = jsonEncodeMessage(msg.mapValues { v -> Any in toAnyJSON(v) })
        try await ws.send(text: text)
    }

    private func sendWs(_ msg: [String: Any]) async throws {
        guard let ws else { return }
        let text = jsonEncodeMessage(msg)
        try await ws.send(text: text)
    }

    private func jsonEncodeMessage(_ msg: [String: Any]) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: msg) else { return "{}" }
        return String(data: data, encoding: .utf8) ?? "{}"
    }

    private func toAnyJSON(_ v: JSONValue) -> Any {
        switch v {
        case .null: return NSNull()
        case .bool(let b): return b
        case .int(let i): return i
        case .double(let d): return d
        case .string(let s): return s
        case .array(let a): return a.map(toAnyJSON)
        case .object(let o): return o.mapValues(toAnyJSON)
        }
    }

    // MARK: - CRDT subscriptions

    public func subscribeCrdt(entity: String, rowId: String) async {
        let key = "\(entity)\u{0000}\(rowId)"
        let prev = crdtSubscribers[key] ?? 0
        crdtSubscribers[key] = prev + 1
        if prev == 0 {
            crdtSubscriptions.insert(key)
            try? await sendWs(["type": "crdt-subscribe", "entity": entity, "rowId": rowId])
        }
    }

    public func unsubscribeCrdt(entity: String, rowId: String) async {
        let key = "\(entity)\u{0000}\(rowId)"
        let prev = crdtSubscribers[key] ?? 0
        guard prev > 0 else { return }
        if prev == 1 {
            crdtSubscribers.removeValue(forKey: key)
            crdtSubscriptions.remove(key)
            try? await sendWs(["type": "crdt-unsubscribe", "entity": entity, "rowId": rowId])
        } else {
            crdtSubscribers[key] = prev - 1
        }
    }

    @discardableResult
    public func onBinaryFrame(_ handler: @escaping @Sendable (Data) -> Void) -> () -> Void {
        let id = UUID()
        binaryHandlers[id] = handler
        return { [weak self] in
            // Copy the weak binding into an immutable local before the
            // Task closure captures it — Swift 6 strict concurrency
            // rejects capturing the (mutable) weak `self` var directly
            // in concurrently-executing code.
            let engine = self
            Task { await engine?.removeBinaryHandler(id: id) }
        }
    }

    private func removeBinaryHandler(id: UUID) {
        binaryHandlers.removeValue(forKey: id)
    }

    // MARK: - Pagination

    /// Fetch one page from a typed entity. Mirrors the TS `loadPage` —
    /// uses cursor pagination (`/api/entities/{entity}/cursor?after=…`).
    public func loadPage<T: Decodable & Sendable>(
        _ entity: String,
        after: String? = nil,
        limit: Int = 20,
        as type: T.Type = T.self
    ) async throws -> CursorPage<T> {
        try await client.listCursor(entity, after: after, limit: limit)
    }

    /// Create an `InfiniteQuery` accumulator for an entity. Returns a value
    /// you can call `loadMore()` on; subscribers fire on each page-append.
    /// Marked `nonisolated` so SwiftUI wrappers can construct one inside
    /// `init` without an `await`.
    public nonisolated func createInfiniteQuery<T: Decodable & Sendable>(
        _ entity: String,
        pageSize: Int = 20,
        as type: T.Type = T.self
    ) -> InfiniteQuery<T> {
        InfiniteQuery(client: client, entity: entity, pageSize: pageSize)
    }

    // MARK: - Hydration

    /// Hydrate the local store from server-rendered data. Call before
    /// `start()` to skip a redundant initial pull.
    public func hydrate(_ data: HydrationData) {
        for (entity, rows) in data.entities {
            for row in rows {
                if let id = row["id"]?.stringValue {
                    store.applyChange(ChangeEvent(
                        seq: 0,
                        entity: entity,
                        row_id: id,
                        kind: .insert,
                        data: row
                    ))
                }
            }
        }
        if let c = data.cursor { cursor = c }
    }

    public func currentCursor() -> SyncCursor { cursor }
}

// MARK: - Wire envelope

/// Internal type used to peek at WebSocket frames before deciding whether
/// they're sync `ChangeEvent`s or control messages.
/// A JSON object with a numeric `seq` and string `entity` and `kind`.
private func looksLikeChange(_ object: Any?) -> Bool {
    guard let dict = object as? [String: Any] else { return false }
    return dict["seq"] is NSNumber && dict["entity"] is String && dict["kind"] is String
}

/// A pull stopped paging before the server's last page.
private struct PullStoppedEarly: Error {}

private struct WSEnvelope: Decodable {
    let seq: Int64?
    let entity: String?
    let row_id: String?
    let kind: ChangeKind?
    let data: [String: JSONValue]?
    let timestamp: String?
    let type: String?
    /// `sync-ready` only: 1 when changes arrive in number order.
    let ordered: Int?

    func toChangeEvent() -> ChangeEvent? {
        guard let seq, let entity, let row_id, let kind else { return nil }
        return ChangeEvent(
            seq: seq,
            entity: entity,
            row_id: row_id,
            kind: kind,
            data: data,
            timestamp: timestamp ?? ""
        )
    }
}

// MARK: - Persistence protocol

/// Persistence backend for the sync engine — entity rows, sync cursor, and
/// the mutation queue. The `SQLiteSyncPersistence` impl in this module
/// satisfies it. Apps targeting environments without filesystem access
/// (Workers, in-memory tests) can pass `nil` to skip persistence.
public protocol SyncPersistence: MutationQueuePersistence {
    func loadAllRows() async throws -> [String: [Row]]
    func loadCursor() async throws -> SyncCursor?
    func saveCursor(_ cursor: SyncCursor) async throws
    func persist(_ change: ChangeEvent) async throws
    /// Delete every persisted entity row. Used by `resetReplica` so an identity
    /// flip / 410 resnapshot doesn't leave the previous identity's (or stale)
    /// rows on disk to be rehydrated on next launch — the on-disk half of the
    /// "cross-identity read leak". Does NOT touch the cursor or the mutation
    /// queue (the engine resets those explicitly).
    func clearRows() async throws
    /// Write row changes in order and, when given, the cursor, as ONE
    /// atomic transaction. The default writes row by row, then the
    /// cursor; `SQLitePersistence` overrides it with a transaction.
    func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws
    /// Save / load which user the replica belongs to. Writes made before
    /// the session resolves are tagged with it. The defaults store nothing.
    func saveIdentity(_ userId: String?) async throws
    func loadIdentity() async throws -> (known: Bool, userId: String?)
    /// Save / load the user and tenant the replica belongs to. The stored
    /// rows are shown only once these match a session. The defaults use
    /// `saveIdentity` / `loadIdentity`, which record the user only.
    func saveStoredIdentity(_ identity: StoredIdentity) async throws
    func loadStoredIdentity() async throws -> StoredIdentity?
}

/// The user and tenant a stored replica was synced for. `tenantKnown ==
/// false`: saved by an adapter or a version that records the user only.
/// Parity with TS `StoredIdentity`.
public struct StoredIdentity: Equatable, Sendable {
    public var userId: String?
    public var tenantId: String?
    public var tenantKnown: Bool

    public init(userId: String?, tenantId: String?, tenantKnown: Bool = true) {
        self.userId = userId
        self.tenantId = tenantKnown ? tenantId : nil
        self.tenantKnown = tenantKnown
    }
}

extension SyncPersistence {
    public func saveIdentity(_ userId: String?) async throws {}
    public func loadIdentity() async throws -> (known: Bool, userId: String?) { (false, nil) }
    public func saveStoredIdentity(_ identity: StoredIdentity) async throws {
        try await saveIdentity(identity.userId)
    }
    public func loadStoredIdentity() async throws -> StoredIdentity? {
        let tag = try await loadIdentity()
        return tag.known ? StoredIdentity(userId: tag.userId, tenantId: nil, tenantKnown: false) : nil
    }

    public func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {
        for change in changes { try await persist(change) }
        if let cursor { try await saveCursor(cursor) }
    }
}
