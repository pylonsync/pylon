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
    /// The one pull waiting after repeated 410s.
    private var resyncTask: Task<Void, Never>?
    /// That wait is over: a pull that gets a 410 may take a new snapshot.
    private var resyncDue = false
    /// Consecutive TRANSIENT push failures (offline / 5xx / 429 / 401)
    /// since the last server response. Drives the exponential backoff on
    /// the retry so an offline client does not hot-loop. Reset to 0 the
    /// moment the server returns any response. Parity with TS
    /// `pushFailureCount`.
    private var pushFailureCount = 0
    private var pushRetryScheduled = false
    /// No push is sent before this time (`holdPushes`).
    private var pushHeldUntil: Date?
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
    /// `/api/auth/me` requests sent so far.
    private var sessionReads = 0
    /// The request whose answer is committed.
    private var answeredRead = 0
    /// `sessionReads` when this engine last heard that the session changed.
    /// Only a later request tells who is signed in since then. Parity with
    /// TS `changedAt`.
    private var changedAt = -1
    private var sessionFresh: Bool { answeredRead > changedAt }
    private var identityRetryScheduled = false
    private var identityRetryAttempts = 0
    /// Identifies the pull that owns `pullHold`, so an older overlapping
    /// pull that ends (or is cut short by a reset) does not close a newer
    /// pull's hold and drop its buffered frames.
    private var pullHoldOwner: UUID? = nil
    /// Bearer token the current session was fetched with. A push whose
    /// token differs holds owned writes (TS `sessionToken`).
    private var sessionToken: String? = nil
    private var sessionTokenKnown = false
    /// Where the client keeps its token, read without a suspension.
    private let tokenStorage: PylonStorage
    private let tokenKey: String
    /// Whose rows the replica holds: the tag stored with it, then the user
    /// of each session answer.
    private var savedIdentity: String? = nil
    private var savedIdentityKnown = false
    /// The replica was read from storage without a tag: whose rows it holds
    /// is not known.
    private var untaggedReplica = false
    /// Rows were pulled while it was not known who is signed in. They are
    /// the next session's only when its answer is for the token they were
    /// all pulled with (`token`; `nil` = none, or more than one).
    private var unverifiedRows: PulledWith? = nil
    private struct PulledWith { var token: String? }
    /// Stored rows of another user than the one the token was last known to
    /// belong to. Shown when the server says that their owner is signed in.
    private var withheld: (rows: [String: [Row]], cursor: SyncCursor?)? = nil
    /// Rises when the rows this client may read are another user's or
    /// another organization's.
    nonisolated let views = ReplicaViews()
    private var userListeners: [UUID: @Sendable () -> Void] = [:]
    /// `start()` has not reached its own first pull.
    private var bootstrapping = false
    // The stored replica. Rows and the cursor are stored only while the
    // storage is tagged with the signed-in user and holds no other user's
    // rows. Only the writer (`runWriter`) changes these stored parts.
    /// The stored tag names the signed-in user.
    private var storageTagged = false
    /// The stored rows are someone else's, or were not read: clear them
    /// before anything is stored.
    private var storageStale = true
    /// The rows in memory are not all stored. The whole replica is stored
    /// once it is known who is signed in.
    private var replicaUnsaved = true
    /// The cursor in storage, as far as this engine knows.
    private var storedCursor: SyncCursor? = nil
    /// Work for the writer besides queued rows: settle the storage, and
    /// (after a reset) clear it, also while nobody is known.
    private var storageRequested = false
    private var clearRequested = false
    /// The guest the signed-in user's sign-in merged into their account.
    private var mergedGuest: (guest: String, user: String)? = nil
    /// `SESSION_CHANGED` answers in a row, for the backoff.
    private var sessionChangedAnswers = 0
    private var lastSeenToken: String? = nil
    private var lastSeenTokenObserved = false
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
        self.tokenStorage = storage
        self.tokenKey = StorageKeys.token(appName: await client.config.appName)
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
        bootstrapping = true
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
            // A write of an earlier run finishes before the read.
            await waitForPersistIdle()
            let tag = await loadStoredReplica(persistence)
            persistenceLoaded = true
            await mutations.attachPersistence(persistence)
            await mutations.hydrate(replicaOwner: tag)
            // The stored writes follow the owner rule of a session known
            // already.
            if lastSeenTenantObserved {
                if sessionFresh {
                    await mutations.stampPendingOwner(replicaUserId, token: mark(sessionToken), first: false)
                }
                await mutations.settleOwners(replicaUserId, merged: mergedGuest?.guest)
            }
            // Disk holds server rows only: show the queued writes over
            // them, in queue order.
            await showOwnWrites()
            queueStored = true
            requestStorage()
        }
        if !queueStored { await mutations.releaseSaves() }

        // The first answer clears a replica of another user (see
        // `refreshResolvedSession`); the pull below fills it.
        await refreshResolvedSession()
        bootstrapping = false
        // Re-enter loading until the FIRST pull lands rows (or the fallback
        // fires). pull()'s success path flips the signal; this arms the safety
        // net so an offline launch (pull errors) still settles within 12s.
        armInitialSyncFallback()
        await pull()
        hydrated = true
        await saveCursorUnlessDegraded()

        await connectTransport()
        // Rows pulled without a session answer are kept in memory only, and
        // writes wait for it.
        if !lastSeenTenantObserved { scheduleIdentityRetry() }
    }

    /// Read the stored replica, and show it when it can be the signed-in
    /// user's. Returns its tag. Mirrors the TS `readStoredReplica` and the
    /// check after it.
    private func loadStoredReplica(_ persistence: SyncPersistence) async -> (known: Bool, userId: String?) {
        storageTagged = false
        storageStale = false
        replicaUnsaved = false
        persistDegraded = false
        untaggedReplica = false
        storedCursor = nil
        let epoch = replicaEpoch
        do {
            let tag = try await persistence.loadIdentity()
            let cached = try await persistence.loadAllRows()
            let saved = try await persistence.loadCursor()
            // A reset during the read cleared the storage.
            guard epoch == replicaEpoch else { return tag }
            installPersistFn()
            let isEmpty = cached.allSatisfy { $0.value.isEmpty } && (saved?.last_seq ?? 0) == 0
            // The session may be known already, from a call before this
            // read. Another user's rows are never shown.
            let user = replicaUserKnown ? replicaUserId : resolvedSession.userId
            let theirs = tag.known ? tag.userId != user : !isEmpty
            if lastSeenTenantObserved, theirs {
                dropStoredReplica()
                return tag
            }
            if tag.known {
                savedIdentity = tag.userId
                savedIdentityKnown = true
            }
            untaggedReplica = !tag.known && !isEmpty
            storedCursor = saved
            if !lastSeenTenantObserved, !isEmpty {
                let expected = TokenIdentity.user(
                    of: await client.currentToken(), in: await client.storage, appName: config.appName)
                guard epoch == replicaEpoch else { return tag }
                if expected.known, !tag.known || tag.userId != expected.user, !lastSeenTenantObserved {
                    withheld = (cached, saved)
                    return tag
                }
            }
            installStoredRows(cached, cursor: saved)
            return tag
        } catch {
            // Whose rows these are cannot be read: they are replaced.
            guard epoch == replicaEpoch else { return (false, nil) }
            installPersistFn()
            dropStoredReplica()
            return (false, nil)
        }
    }

    private func installStoredRows(_ entities: [String: [Row]], cursor saved: SyncCursor?) {
        var shown = false
        for (entity, rows) in entities {
            for row in rows {
                guard let id = row["id"]?.stringValue else { continue }
                store.applyChange(ChangeEvent(
                    seq: 0, entity: entity, row_id: id, kind: .insert, data: row, timestamp: ""))
                shown = true
            }
        }
        if shown { store.notify() }
        if let saved { cursor = saved }
    }

    /// The withheld rows are the signed-in user's: show them. Another
    /// user's are dropped by the reset that follows. Mirrors the TS
    /// `showWithheld`.
    private func showWithheld() {
        guard let stored = withheld else { return }
        withheld = nil
        if cursor.last_seq == 0 { installStoredRows(stored.rows, cursor: stored.cursor) }
    }

    private func dropStoredReplica() {
        storageStale = true
        replicaUnsaved = true
        persistDegraded = true
    }

    /// Rows a reconcile wrote reach the disk through the writer. One that
    /// comes after a reset belongs to the dropped replica.
    private func installPersistFn() {
        let epoch = replicaEpoch
        store.persistFn = { [weak self] change in
            await self?.persistReconciled(change, epoch: epoch)
        }
    }

    private func persistReconciled(_ change: ChangeEvent, epoch: UInt64) async {
        guard epoch == replicaEpoch else { return }
        await persistInOrder([change], cursor: nil, wait: true)
    }

    /// Whether a queued write may be shown to the person at this device:
    /// its owner (`now`) is signed in, or it was made with the token in use
    /// (marked `token`), whose user is not known yet. Mirrors the TS
    /// `writeVisible`.
    private func writeVisible(_ m: PendingMutation, now: (user: String?, known: Bool), token: String) -> Bool {
        guard m.ownerKnown == true else {
            return pendingOwner(made: m.ownerToken, user: nil, answered: token, first: true).known
        }
        return now.known && ownerVerdict(m.owner, current: now.user) == .send
    }

    /// Show the signed-in user's queued writes over the server rows, and
    /// nobody else's. Mirrors the TS `showOwnWrites`.
    private func showOwnWrites() async {
        // Stored writes were made before this run's.
        let storedIds = await mutations.storedIds()
        let pending = await mutations.pending()
        let (now, token) = (currentOwner(), tokenMark())
        let visible = pending.filter { writeVisible($0, now: now, token: token) }
        let shown = Set(visible.map(\.id))
        for m in pending where !shown.contains(m.id) {
            store.dropWrite(m.change.entity, id: m.change.row_id, opId: m.id)
        }
        store.applyPendingWrites(
            visible, source: { storedIds.contains($0.id) ? .stored : .local })
        // A write that left the queue meanwhile is not shown again.
        let left = Set(await mutations.pending().map(\.id))
        for m in pending where !left.contains(m.id) {
            store.dropWrite(m.change.entity, id: m.change.row_id, opId: m.id)
        }
    }

    public func stop() {
        running = false
        stopped = true
        suspended = false
        lifecycle?.cancel()
        lifecycle = nil
        closeTransport()
        initialSyncFallback?.cancel()
        initialSyncFallback = nil
        cancelReconcileRetry()
        cancelResync()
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
        suspended = true
        closeTransport()
        await push()
        await saveCursorUnlessDegraded()
    }

    /// Save the cursor once queued row writes are on disk. After a failed
    /// row write the cursor stays frozen, so a restart pulls the gap again.
    /// Before startup has read the saved cursor, the in-memory one is
    /// zero and must not replace it.
    private func saveCursorUnlessDegraded() async {
        await waitForPersistIdle()
        if persistenceLoaded, !persistDegraded, !replicaUnsaved, cursor != storedCursor {
            await persistInOrder([], cursor: cursor, wait: true)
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
        await refreshResolvedSession()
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
        if identityPending || !lastSeenTenantObserved { await refreshResolvedSession() }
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
        let tokenNow = await client.currentToken()
        if lastSeenTokenObserved && lastSeenToken != tokenNow {
            lastSeenToken = tokenNow
            // The live socket authenticated as the OLD identity and keeps
            // streaming that identity's events until it reconnects. Cycle
            // it BEFORE the wipe so none of its frames land in the new
            // replica. Parity with the TS engine's `tokenChanged` path.
            cycleTransport()
            // Until the session refresh says who the new token belongs to,
            // owned writes wait (see `pushable`). Queued writes stay: each
            // carries its owner, and push drops the ones of another user.
            identityPending = true
            views.reset()
            await resetReplica(wipeMutations: false)
            // Writes made with the new token stay on screen.
            await showOwnWrites()
            // This pull already reset the replica and cycled the socket, so
            // the session refresh must not do either a second time.
            Task { await self.refreshResolvedSession(replicaAlreadyReset: true) }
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
        /// The request in flight asks for the next page of a snapshot.
        var continuing = false
        do {
            var snapshotAfter: String? = nil
            // Ids per entity seen in the snapshot. When it completes, local
            // rows it did not send are deleted: a snapshot has no
            // tombstones, and an earlier one may have ended halfway.
            var snapshotIds: [String: Set<String>] = [:]
            var nextSince = sinceParam
            var pages = 0
            // The server said there is nothing more. False when a guard
            // below stopped paging first.
            var readToEnd = false
            while pages < 10_000 {
                pages += 1
                let since = snapshotAfter != nil ? sinceParam : nextSince
                continuing = snapshotAfter != nil
                let resp = try await client.syncPull(since: since, snapshotAfter: snapshotAfter)
                continuing = false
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
                var complete: (entities: [String], ids: [String: Set<String>])? = nil
                if resp.snapshot == true {
                    for change in changes { snapshotIds[change.entity, default: []].insert(change.row_id) }
                    if resp.snapshot_after == nil, let entities = resp.snapshot_entities {
                        complete = (entities, snapshotIds)
                    }
                }
                // Task {} inherits the actor's isolation, so touching
                // `cursor` / `persistence` here is safe; the pull loop
                // and this task interleave only at suspension points
                // (the network await vs. the store await).
                pendingApply = Task { [complete] in
                    if epoch != self.replicaEpoch { return }
                    // A new log can start at zero with rows already in the database.
                    // LocalStore keeps pending writes overlaid above server rows.
                    let acceptZero = startedFromZero && resp.snapshot == true && self.cursor.last_seq == 0
                    var fresh = changes.filter { change in
                        if change.seq > self.cursor.last_seq { return true }
                        return acceptZero && change.seq == 0
                    }
                    if let complete, respCursor.last_seq >= self.cursor.last_seq {
                        for entity in complete.entities {
                            let sent = complete.ids[entity] ?? []
                            for id in self.store.reconcileIds(entity) where !sent.contains(id) {
                                fresh.append(ChangeEvent(
                                    seq: respCursor.last_seq, entity: entity, row_id: id, kind: .delete,
                                    data: nil, timestamp: ""))
                            }
                        }
                    }
                    if !fresh.isEmpty, self.identityPending || !self.lastSeenTenantObserved {
                        let one = self.unverifiedRows == nil || self.unverifiedRows?.token == tokenNow
                        self.unverifiedRows = PulledWith(token: one ? tokenNow : nil)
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
            cancelResync()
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
                let rebuild = attempt == 0 || resyncDue
                resyncDue = false
                if attempt == 0 { consecutive410s = 1 }
                if continuing {
                    // Only the user a snapshot started for can continue it,
                    // so another user may be signed in now. Learn who it is
                    // before any row is stored.
                    if attempt == 0 {
                        pullHold = nil
                        catchUpRequired = true
                        identityPending = true
                        await resetReplica()
                        return await pullAsCurrentUser()
                    }
                    scheduleResync(readSession: true)
                } else if rebuild {
                    // Discard this failed episode's held frames before the
                    // recursive pull opens its own hold — the from-zero
                    // snapshot it runs covers everything the buffer held.
                    pullHold = nil
                    await resetReplica()
                    return await runPull()
                } else {
                    // Snapshotted once and still refused. The pull after the
                    // wait tries the cursor again, and takes a new snapshot
                    // when the server still refuses it.
                    scheduleResync()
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

    /// One pull after repeated 410s, 1 s to 30 s later. Parity with the TS
    /// `scheduleResync`.
    private func scheduleResync(readSession: Bool = false) {
        guard resyncTask == nil, !stopped else { return }
        let attempt = consecutive410s
        consecutive410s += 1
        let delayMs = min(30_000, 1000 * (1 << min(attempt, 5)))
        resyncTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            guard !Task.isCancelled else { return }
            await self?.runResync(readSession: readSession)
        }
    }

    private func runResync(readSession: Bool) async {
        // Cancelled while this call waited for the actor.
        guard !Task.isCancelled else { return }
        resyncTask = nil
        resyncDue = true
        // A backgrounded engine pulls on foreground.
        guard !stopped, !suspended else { return }
        if readSession { await refreshResolvedSession() }
        await pullUnlessStopped()
    }

    private func cancelResync() {
        resyncDue = false
        resyncTask?.cancel()
        resyncTask = nil
    }

    /// Read who is signed in, then pull. For a replica that was just
    /// emptied because the caller may be another user. Mirrors the TS
    /// `pullAsCurrentUser`.
    private func pullAsCurrentUser() async -> PullOutcome {
        let before = currentOwner()
        await refreshResolvedSession(replicaAlreadyReset: true)
        if identityPending || !lastSeenTenantObserved {
            scheduleIdentityRetry()
        } else if !before.known || before.user != replicaUserId {
            views.reset()
            // The live socket still has the earlier user's session.
            if !bootstrapping { cycleTransport() }
        }
        return await runPull()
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
                failedReconcile[entity] = nil
                dropEntity(entity, tombstoneSeq: tombstoneSeq)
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
    private func dropEntity(_ entity: String, tombstoneSeq: Int64) {
        let removalIds = store.reconcileIds(entity)
        if removalIds.isEmpty { return }
        store.applyReconcileBatch(entity, upserts: [], removalIds: removalIds, tombstoneSeq: tombstoneSeq)
    }

    /// Push pending mutations. Coalesces concurrent callers to a single
    /// in-flight push.
    public func push() async {
        if let inFlight = inFlightPush {
            await inFlight.value
        } else {
            let task = Task { await self.pushInner() }
            inFlightPush = task
            await task.value
            inFlightPush = nil
        }
        // A call that joined a running push got that push's result, but
        // that push had taken its batch before this caller's mutation was
        // queued. Send any mutation no push has attempted yet. Mutations
        // that failed transiently were attempted and wait for their
        // backoff retry instead. Parity with the TS `push()`.
        let unsent = await mutations.pending().contains { !attemptedOps.contains($0.id) }
        if unsent { await push() }
    }

    /// Op ids of pending mutations that some push already sent.
    private var attemptedOps: Set<String> = []

    private func pushInner() async {
        let token = await client.currentToken()
        // A write queued without an owner is the signed-in user's.
        if lastSeenTenantObserved, sessionFresh, !identityPending, sessionTokenKnown, token == sessionToken {
            await mutations.stampPendingOwner(replicaUserId, token: mark(token), first: false)
        }
        let queued = await mutations.pending()
        let pendingIds = Set(queued.map(\.id))
        attemptedOps = attemptedOps.intersection(pendingIds).union(pendingIds)
        guard !queued.isEmpty else { return }
        // Owner check (see `pushable`). Discarded writes leave the queue with
        // code DISCARDED (their rows went with the old identity's replica,
        // so nothing is rolled back). Held writes stay queued; their callers
        // are released.
        let user = replicaUserId
        let verdicts = queued.map { ($0, pushable($0, token: token)) }
        var pending: [PendingMutation] = []
        var anyHeld = false
        for (m, verdict) in verdicts {
            switch verdict {
            case .send: pending.append(m)
            case .discard:
                await mutations.discard(m.id)
                store.dropWrite(m.change.entity, id: m.change.row_id, opId: m.id)
            case .hold:
                anyHeld = true
                await mutations.settleQueued(m.id)
            }
        }
        if anyHeld && (identityPending || !lastSeenTenantObserved) {
            scheduleIdentityRetry()
        }
        guard !pending.isEmpty else { return }
        // The session changed during the check: `push()` checks them again.
        if identityPending || replicaUserId != user {
            await settleQueued(pending)
            attemptedOps.subtract(pending.map(\.id))
            return
        }
        // The server asked to wait: nothing is sent before then, whatever
        // asked for this push. `retryPush` sends it all.
        if let until = pushHeldUntil, Date() < until {
            await settleQueued(pending)
            return
        }
        // Every write here belongs to this user. The server applies nothing
        // when the request is somebody else's.
        let req = PushRequest(
            changes: pending.map(\.change), client_id: clientId, expected_user: .init(user))
        do {
            // Sent with the token the owner check ran against.
            let resp = try await client.syncPush(req, token: token)
            // Any server response (success or per-op rejection) ends the
            // transient-failure episode.
            let failuresBefore = pushFailureCount
            pushFailureCount = 0
            sessionChangedAnswers = 0
            var inFlightDedupe = false
            var logUnavailable = false
            /// The longest wait the server asked for.
            var retryAfterMs: Int64 = 0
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
                    case "error" where r.error?.code == "SYNC_LOG_UNAVAILABLE":
                        // The server cannot read its log now. The write
                        // stays queued and is retried (TS parity).
                        await mutations.settleQueued(m.id)
                        logUnavailable = true
                    case "error":
                        await failPushedMutation(m, error: r.error?.message ?? "rejected", code: r.error?.code)
                    case "pending" where r.retry_after_ms != nil:
                        // A temporary failure on the server. The write is
                        // safely queued: release its caller, and send it
                        // again later.
                        await mutations.settleQueued(m.id)
                        retryAfterMs = max(retryAfterMs, r.retry_after_ms ?? 0, 1)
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
            if retryAfterMs > 0 {
                pushFailureCount = failuresBefore
                holdPushes(baseMs: max(1000, retryAfterMs))
            } else if logUnavailable {
                pushFailureCount = failuresBefore
                scheduleTransientPushRetry(status: nil)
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
            // Permanent rejection (4xx) → roll back the optimistic ghosts and
            // stop retrying. Transient (5xx/429/offline/no-status) → leave
            // pending; the poll loop / next push retries.
            if case .http(status: 409, code: "SESSION_CHANGED", _) = err {
                // Nothing was applied: the server resolved the request to
                // another user than the writes are for.
                pushFailureCount = 0
                await settleQueued(pending)
                onSessionChangedAnswer()
            } else if isPermanentPushError(err.httpStatus) {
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

    /// The server asked to send writes later (`retry_after_ms`): send none
    /// for that time, doubled per attempt up to 60 s, then send them all.
    private func holdPushes(baseMs: Int64) {
        let attempt = pushFailureCount
        pushFailureCount += 1
        let delayMs = min(60_000, min(60_000, baseMs) * (1 << min(attempt, 6)))
        let until = Date().addingTimeInterval(Double(delayMs) / 1000)
        pushHeldUntil = until
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            await self?.endPushHold(until)
        }
    }

    private func endPushHold(_ until: Date) async {
        guard pushHeldUntil == until else { return }
        pushHeldUntil = nil
        await pushUnlessStopped()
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
        // `showOwnWrites` may have applied it again before it failed.
        store.dropWrite(entity, id: rowId, opId: m.id)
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
        let owner = newWorkOwner()
        let opId = await mutations.add(
            change, trackOutcome: true,
            owner: owner.user, ownerKnown: owner.known,
            ownerPending: !owner.known, ownerToken: owner.known ? nil : tokenMark(),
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
        let owner = newWorkOwner()
        let opId = await mutations.add(
            change, prevRow: prev, trackOutcome: true,
            owner: owner.user, ownerKnown: owner.known,
            ownerPending: !owner.known, ownerToken: owner.known ? nil : tokenMark(),
            onQueued: { [store] m in store.applyPendingWrite(opId: m.id, change: m.change, queuedAt: m.queuedAt) })
        try await sendAndAwait(opId)
    }

    /// Delete a row with optimistic local update. Throws
    /// `MutationRejectedError` (after restoring the row) when the server
    /// rejects the delete.
    public func delete(_ entity: String, id: String) async throws {
        let prev = store.get(entity, id: id)
        let change = ClientChange(entity: entity, row_id: id, kind: .delete)
        let owner = newWorkOwner()
        let opId = await mutations.add(
            change, prevRow: prev, trackOutcome: true,
            owner: owner.user, ownerKnown: owner.known,
            ownerPending: !owner.known, ownerToken: owner.known ? nil : tokenMark(),
            onQueued: { [store] m in store.applyPendingWrite(opId: m.id, change: m.change, queuedAt: m.queuedAt) })
        try await sendAndAwait(opId)
    }

    /// Push, then wait for the mutation's outcome. The mutation was added
    /// with `trackOutcome`, so an outcome that lands during the push is
    /// kept for the wait.
    private func sendAndAwait(_ opId: String) async throws {
        await push()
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

    private func connectWs() async {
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
        let sessionRead = await refreshResolvedSession(replicaAlreadyReset: false)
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

    private func connectSse() async {
        guard running, !suspended else { return }
        transportGeneration &+= 1
        let generation = transportGeneration
        // The engine may stop or go to the background, or start another
        // attempt, during each await.
        func current() -> Bool { running && !suspended && generation == transportGeneration }
        let sessionRead = await refreshResolvedSession(replicaAlreadyReset: false)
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
        if waitForReady {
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
            // A typed message whose fields have other shapes is skipped.
            // Anything else may be a change.
            let object = text.data(using: .utf8).flatMap { try? JSONSerialization.jsonObject(with: $0) }
            let type = (object as? [String: Any])?["type"] as? String
            if type == nil || type == "change" { onMalformedFrame() }
            return
        }
        if parsed.type == "sync-ready" {
            onSyncReady(ordered: parsed.ordered == 1)
            return
        }
        // A frame with another `type` is a message, whatever other fields it
        // carries: presence and topic frames hold another client's data.
        if parsed.type == nil || parsed.type == "change" {
            guard let change = parsed.toChangeEvent() else {
                onMalformedFrame()
                return
            }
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
        if removed {
            await persistInOrder([ChangeEvent(
                seq: tombstoneSeq, entity: entity, row_id: rowId, kind: .delete, data: nil, timestamp: "")],
                cursor: nil, wait: true)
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
        startWriter()
        if wait {
            await withCheckedContinuation { writeWaiters.append($0) }
        }
    }

    private func startWriter() {
        guard !writerRunning else { return }
        writerRunning = true
        Task { await self.runWriter() }
    }

    /// Bring the stored replica up to date with who is signed in: its tag,
    /// and the rows that could not be stored without it. `clear` empties
    /// it, whoever is signed in.
    private func requestStorage(clear: Bool = false) {
        guard persistence != nil else { return }
        storageRequested = true
        if clear { clearRequested = true }
        startWriter()
    }

    private func runWriter() async {
        while storageRequested || !pendingWrites.isEmpty || pendingCursor != nil {
            let batch = pendingWrites
            let batchCursor = pendingCursor
            let waiters = writeWaiters
            storageRequested = false
            pendingWrites = []
            pendingCursor = nil
            writeWaiters = []
            if let persistence { await store(batch, cursor: batchCursor, in: persistence) }
            for w in waiters { w.resume() }
        }
        writerRunning = false
        let idle = writeWaiters
        writeWaiters = []
        for w in idle { w.resume() }
    }

    /// One step of the writer: clear what is not the signed-in user's, tag
    /// the storage, then store the batch, or the whole replica when parts of
    /// it could not be stored before. While it is not known who is signed
    /// in, rows stay in memory only. Mirrors the TS `tagStorage` and
    /// `storeWholeReplica`.
    private func store(_ rows: [ChangeEvent], cursor batchCursor: SyncCursor?, in persistence: SyncPersistence) async {
        let epoch = replicaEpoch
        func user() -> (known: Bool, id: String?) {
            identityPending || !lastSeenTenantObserved ? (false, nil) : (true, replicaUserId)
        }
        func keepInMemory() {
            guard epoch == replicaEpoch else { return }
            replicaUnsaved = true
            persistDegraded = true
        }
        // Without its cursor first, rows lost to a stop in between would
        // never be pulled again.
        func clear() async throws {
            storedCursor = nil
            try await persistence.saveCursor(SyncCursor())
            try await persistence.clearRows()
        }
        let clearNow = clearRequested
        clearRequested = false
        let loading = running && !persistenceLoaded
        // Before `start()`, the storage may hold a replica to show.
        if !persistenceLoaded, !clearNow, rows.isEmpty, batchCursor == nil { return }
        if storageStale, clearNow || (user().known && !loading) {
            do { try await clear() } catch { return keepInMemory() }
            // Another reset asked for its own clear.
            guard epoch == replicaEpoch else { return }
            storageStale = false
        }
        let owner = user()
        guard owner.known, !loading, !storageStale else {
            if !rows.isEmpty || batchCursor != nil { keepInMemory() }
            return
        }
        if !storageTagged {
            do { try await persistence.saveIdentity(owner.id) } catch { return keepInMemory() }
            guard epoch == replicaEpoch else { return }
            guard user() == owner else { return keepInMemory() }
            storageTagged = true
        }
        do {
            if replicaUnsaved {
                // Memory holds the batch too. What is applied from here on
                // is queued and stored after this.
                replicaUnsaved = false
                persistDegraded = false
                let (all, at) = (store.serverRows(), cursor)
                try await clear()
                try await persistence.persistBatch(all, cursor: at)
                if epoch == replicaEpoch { storedCursor = at }
            } else {
                let at = persistDegraded ? nil : batchCursor
                if rows.isEmpty, at == nil { return }
                try await persistence.persistBatch(rows, cursor: at)
                if let at, epoch == replicaEpoch { storedCursor = at }
            }
        } catch {
            // The transaction rolled back: keep memory authoritative
            // and freeze the on-disk cursor so a restart re-pulls.
            if epoch == replicaEpoch { persistDegraded = true }
        }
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
        await refreshResolvedSession(replicaAlreadyReset: false)
    }

    /// Returns false when /api/auth/me could not be read.
    @discardableResult
    private func refreshResolvedSession(replicaAlreadyReset: Bool) async -> Bool {
        do {
            let tokenUsed = await client.currentToken()
            sessionReads += 1
            let read = sessionReads
            let next = try await client.me()
            // Another token was stored during the request: this answer can be
            // for either.
            guard await client.currentToken() == tokenUsed else {
                return await refreshResolvedSession(replicaAlreadyReset: replicaAlreadyReset)
            }
            // A later request was answered first.
            guard read >= answeredRead else { return true }
            let firstResolution = !lastSeenTenantObserved
            let prevUserId = replicaUserKnown ? replicaUserId : resolvedSession.userId
            let prevTenant = lastSeenTenant
            // USER flip (sign-in, sign-out, account switch), or the first
            // answer of this run over a stored replica that is not this
            // user's. The rows, the cursor, and the live socket belong to
            // the previous identity, and the tenant verdict below misses
            // the common case where both sides have no tenant (anonymous →
            // signed in). Wipe, reconnect as the new identity, and pull
            // every entity from zero. Always wipes, whatever
            // `resetOnTenantFlip` says. Parity with the TS engine's
            // `applySessionTransition`.
            let userChanged = firstResolution ? replicaIsForeign(next.userId) : prevUserId != next.userId
            // Rows received while nobody was known can be another user's,
            // unless they were pulled with the token of this answer.
            let unverified = unverifiedRows.map { $0.token == nil || $0.token != tokenUsed } ?? false
            let flipped = userChanged || unverified
            let replicaAlreadyReset = replicaAlreadyReset && !unverified
            // Claim the answer before any await: a refresh that runs during
            // the steps below (the reconnect's `connectWs`) must not see
            // the same change again and reset a second time.
            // Also when a new token names the same user: writes made
            // meanwhile have no owner yet.
            let wasPending = !sessionFresh || identityPending || (sessionTokenKnown && sessionToken != tokenUsed)
            answeredRead = read
            identityPending = flipped
            replicaUserId = next.userId
            replicaUserKnown = true
            savedIdentity = next.userId
            savedIdentityKnown = true
            untaggedReplica = false
            unverifiedRows = nil
            if flipped {
                withheld = nil
                if !replicaAlreadyReset { views.reset() }
                for listener in userListeners.values { listener() }
            }
            sessionToken = tokenUsed
            sessionTokenKnown = true
            lastSeenTenant = next.tenantId
            lastSeenTenantObserved = true
            showWithheld()
            TokenIdentity.remember(
                next.userId, for: tokenUsed, in: await client.storage, appName: config.appName)
            let adopted = adoptGuest(next, previous: firstResolution ? nil : prevUserId)
            // Writes made before this session was known belong to its user.
            if sessionFresh {
                await mutations.stampPendingOwner(next.userId, token: mark(tokenUsed), first: firstResolution)
            }
            await mutations.settleOwners(next.userId, merged: mergedGuest?.guest)
            if flipped {
                // Owned writes wait while the flip runs.
                defer {
                    identityPending = false
                    identityRetryAttempts = 0
                    requestStorage()
                }
                if replicaAlreadyReset {
                    resolvedSession = next
                    store.notify()
                    await showOwnWrites()
                } else {
                    // Mark the current token as seen so the pull below does
                    // not detect the same flip and reset a second time.
                    lastSeenToken = await client.currentToken()
                    lastSeenTokenObserved = true
                    // Close the old identity's socket before the wipe. Queued
                    // writes stay: push drops the ones of another user.
                    if !bootstrapping { cycleTransport() }
                    resolvedSession = next
                    store.notify()
                    if bootstrapping {
                        // `start()` pulls next.
                        await resetReplica(wipeMutations: false)
                        await showOwnWrites()
                    } else {
                        await resetAndPull(wipeMutations: false, showWrites: true)
                    }
                }
                if !(await mutations.pending().isEmpty) { Task { await self.push() } }
                return true
            }
            identityRetryAttempts = 0
            if next != resolvedSession {
                resolvedSession = next
                store.notify()
            }
            if wasPending || firstResolution || adopted { await showOwnWrites() }
            requestStorage()
            if wasPending || firstResolution || adopted, !(await mutations.pending().isEmpty) {
                // The owner is known (again): push what waited for it.
                Task { await self.push() }
            }
            // Same verdict as the TS SessionResolver.inspectSession:
            //   tenantChanged      — a tenant we had observed moved.
            //   fromNoTenant       — null → X: the engine started before
            //                        select-org landed; the cached rows ARE
            //                        for the new tenant, so no wipe.
            //   replicaInvalidated — a real X → Y (or X → null) flip.
            let tenantChanged = !firstResolution && prevTenant != next.tenantId
            let fromNoTenant = prevTenant == nil && next.tenantId != nil
            let replicaInvalidated = tenantChanged && !fromNoTenant
            // `resetOnTenantFlip: false` — membership-scoped reads: the
            // replica is valid across all the user's orgs, so keep every
            // row and reconcile to pick up rows of an org the user only
            // just joined (their change events predate membership).
            let skipReset = !config.resetOnTenantFlip
            // A token-flip pull already reset and re-pulled under the new
            // credentials, so the tenant it carries is already applied.
            if tenantChanged && replicaAlreadyReset { return true }
            if tenantChanged {
                // Re-pull under the new tenant. After a wipe this is the
                // from-zero snapshot; without one it is the delta.
                if replicaInvalidated && !skipReset {
                    // Tenant flip is an identity change → wipe rows + queued writes.
                    views.reset()
                    await resetAndPull(wipeMutations: true)
                } else {
                    await pull()
                }
                if skipReset {
                    await reconcile()
                }
            }
            return true
        } catch {
            // /api/auth/me failures are transient — let the next pull retry.
            return false
        }
    }

    /// Reset, then pull from zero with live frames held in between: a frame
    /// that applied after the reset and before the pull opened its hold
    /// would move the cursor and turn the snapshot into a delta. Parity
    /// with TS `resetAndPull`. `showWrites`: show the queued writes of the
    /// user who is signed in now.
    private func resetAndPull(wipeMutations: Bool, showWrites: Bool = false) async {
        await resetReplica(wipeMutations: wipeMutations)
        pullHold = []
        pullHoldOwner = nil
        if showWrites { await showOwnWrites() }
        await pull()
    }

    /// The token in use, as the client reads it for a request.
    private func tokenInUse() -> String? { tokenStorage.get(tokenKey) }

    /// See `PendingMutation.ownerToken`.
    private func mark(_ token: String?) -> String { token.map(TokenIdentity.fingerprint) ?? "" }
    private func tokenMark() -> String { mark(tokenInUse()) }

    /// The user a write made now belongs to. `known == false`: the server
    /// has not named the user of the token in use. Mirrors the TS
    /// `newWorkOwner`.
    private func newWorkOwner() -> (user: String?, known: Bool) {
        guard sessionFresh else { return (nil, false) }
        if lastSeenTenantObserved { return currentOwner() }
        guard let token = tokenInUse() else { return currentOwner() }
        let named = TokenIdentity.user(of: token, in: tokenStorage, appName: config.appName)
        return (named.user, named.known)
    }

    /// The user whose rows and writes may be shown: the resolved session's,
    /// else the one the replica is tagged with. `known == false` when
    /// neither, also from the moment a new token is stored until the server
    /// names its user.
    private func currentOwner() -> (user: String?, known: Bool) {
        if sessionTokenKnown, tokenInUse() != sessionToken { return (nil, false) }
        if replicaUserKnown { return (replicaUserId, true) }
        if lastSeenTenantObserved { return (resolvedSession.userId, true) }
        if withheld != nil { return (nil, false) }
        if savedIdentityKnown { return (savedIdentity, true) }
        return (nil, false)
    }

    /// Whether the replica can hold rows of someone else than `user`: its
    /// tag names another user, or it has none and holds rows.
    private func replicaIsForeign(_ user: String?) -> Bool {
        savedIdentityKnown ? savedIdentity != user : untaggedReplica || unverifiedRows != nil
    }

    /// Remember the guest whose writes are the signed-in account's: the one
    /// the server says the sign-in merged, or, for an older server that does
    /// not say, the guest whose session this engine saw turn into the
    /// account's. Returns whether that guest is new. Mirrors the TS
    /// `settleOwners`.
    private func adoptGuest(_ next: ResolvedSession, previous: String?) -> Bool {
        let known = mergedGuest?.user == next.userId ? mergedGuest?.guest : nil
        if known == nil { mergedGuest = nil }
        if let user = next.userId, !isGuestUser(user),
           let guest = next.mergedGuestId ?? (next.reportsMergedGuest ? nil : previous), isGuestUser(guest) {
            mergedGuest = (guest, user)
        }
        return mergedGuest?.guest != known
    }

    /// What push does with a queued write, by its owner. Parity with TS
    /// `pushable`: hold it also while a token change is unresolved, or its
    /// owner is not known.
    private func pushable(_ m: PendingMutation, token: String?) -> OwnerVerdict {
        // The token changed since the session was fetched: it may be
        // someone else's. Hold until a refresh says whose it is.
        if sessionTokenKnown && token != sessionToken {
            identityPending = true
            return .hold
        }
        guard m.ownerKnown == true, !identityPending, lastSeenTenantObserved else { return .hold }
        return ownerVerdict(m.owner, current: replicaUserId)
    }

    /// The server resolved a push to another user than the one it was sent
    /// for. Hold what is owned, and read the session: at once the first
    /// time, then with backoff until a push is accepted.
    private func onSessionChangedAnswer() {
        identityPending = true
        let attempt = sessionChangedAnswers
        sessionChangedAnswers += 1
        scheduleIdentityRetry(afterMs: attempt == 0 ? 0 : min(30_000, 1000 * (1 << min(attempt - 1, 5))))
    }

    /// Writes wait on an unresolved token change: retry the session refresh
    /// with backoff (1 s, 2 s, ... 30 s) until it answers; the refresh then
    /// pushes them.
    private func scheduleIdentityRetry(afterMs: Int? = nil) {
        guard !identityRetryScheduled, running else { return }
        identityRetryScheduled = true
        let attempt = identityRetryAttempts
        if afterMs == nil { identityRetryAttempts += 1 }
        let delayMs = afterMs ?? min(30_000, 1000 * (1 << min(attempt, 5)))
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            await self?.runIdentityRetry()
        }
    }

    private func runIdentityRetry() async {
        identityRetryScheduled = false
        // enterForeground refreshes the session.
        guard !suspended else { return }
        await refreshResolvedSession()
        if identityPending || !lastSeenTenantObserved || !sessionFresh { scheduleIdentityRetry() }
    }

    public func notifySessionChanged() async {
        // Work made from here on belongs to the user the next answer names.
        changedAt = sessionReads
        await refreshResolvedSession()
        if !sessionFresh { scheduleIdentityRetry() }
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
        cursor = SyncCursor()
        store.clearAll()
        cancelReconcileRetry()
        // Drop writes queued for the old replica and let an in-flight batch
        // finish BEFORE clearing disk, so none of it lands after the wipe.
        pendingWrites = []
        pendingCursor = nil
        persistDegraded = false
        replicaUnsaved = false
        storageTagged = false
        untaggedReplica = false
        unverifiedRows = nil
        withheld = nil
        if persistence != nil {
            installPersistFn()
            // The stored rows are those of the replica dropped here, until
            // the writer clears them. A clear that fails is tried again
            // before anything is stored.
            storageStale = true
            requestStorage(clear: true)
            await waitForPersistIdle()
        }
        if wipeMutations {
            await mutations.wipeAll()
        } else if !identityPending {
            // Queued writes are not in the rows the next pull brings.
            await showOwnWrites()
        }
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

    /// Call `listener` when another user is signed in, before anything of
    /// that user arrives.
    func onUserChange(_ listener: @escaping @Sendable () -> Void) -> () -> Void {
        let id = UUID()
        userListeners[id] = listener
        return { [weak self] in
            let engine = self
            Task { await engine?.removeUserListener(id: id) }
        }
    }

    private func removeUserListener(id: UUID) {
        userListeners.removeValue(forKey: id)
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
        InfiniteQuery(client: client, views: views, entity: entity, pageSize: pageSize) { [weak self] in
            let engine = self
            Task { await engine?.refreshResolvedSession() }
        }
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
}

extension SyncPersistence {
    public func saveIdentity(_ userId: String?) async throws {}
    public func loadIdentity() async throws -> (known: Bool, userId: String?) { (false, nil) }

    public func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {
        for change in changes { try await persist(change) }
        if let cursor { try await saveCursor(cursor) }
    }
}
