import XCTest
import PylonClient
@testable import PylonSync

/// The engine closes its live connection when the app goes to the
/// background, sends queued writes first, and connects again at once when
/// the app comes back or the network returns.
final class AppLifecycleTests: XCTestCase {

    /// A minimal sync server: pull returns nothing new, push records rows
    /// unless the server is offline.
    actor Server {
        var offline = false
        var pullFails = false
        var pulls = 0
        var pushRequests = 0
        var pushedRows: [String] = []
        var seq: Int64 = 0
        /// The next push answers that its ops are still in flight.
        var nextPushInFlight = false
        var meFails = false
        func setNextPushInFlight() { nextPushInFlight = true }
        func setMeFails(_ value: Bool) { meFails = value }

        var pullSinces: [Int64] = []
        /// While set, a pull waits here until `openGate()`.
        private var gated = false
        private var gateWaiters: [CheckedContinuation<Void, Never>] = []
        private(set) var gatedPulls = 0
        func closeGate() { gated = true }
        /// Let the oldest waiting pull through.
        func openOne() {
            guard !gateWaiters.isEmpty else { return }
            gateWaiters.removeFirst().resume()
        }
        func openGate() {
            gated = false
            let waiters = gateWaiters
            gateWaiters = []
            for w in waiters { w.resume() }
        }
        func passGate(_ req: URLRequest) async {
            guard gated, req.url?.path == "/api/sync/pull" else { return }
            gatedPulls += 1
            await withCheckedContinuation { gateWaiters.append($0) }
        }
        func setOffline(_ value: Bool) { offline = value }
        private func since(_ req: URLRequest) -> Int64 {
            let items = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)?.queryItems
            return Int64(items?.first(where: { $0.name == "since" })?.value ?? "0") ?? 0
        }
        func setPullFails(_ value: Bool) { pullFails = value }

        func handle(_ req: URLRequest) throws -> (Int, Data) {
            if req.url?.path == "/api/sync/push" { pushRequests += 1 }
            if offline { throw URLError(.notConnectedToInternet) }
            switch req.url?.path ?? "" {
            case "/api/sync/pull":
                pulls += 1
                if pullFails {
                    return (503, Data(#"{"error":{"code":"SYNC_LOG_UNAVAILABLE","message":"retry"}}"#.utf8))
                }
                pullSinces.append(since(req))
                return (200, Data(#"{"changes":[],"cursor":{"last_seq":\#(seq)},"has_more":false}"#.utf8))
            case "/api/sync/push":
                let parsed = try JSONDecoder().decode(PushRequest.self, from: req.httpBody ?? Data())
                if nextPushInFlight {
                    nextPushInFlight = false
                    let results = parsed.changes.map { ["op_id": $0.op_id ?? "", "status": "pending"] }
                    let body: [String: Any] = [
                        "applied": 0, "errors": [], "results": results, "cursor": ["last_seq": seq],
                    ]
                    return (200, try JSONSerialization.data(withJSONObject: body))
                }
                var results: [[String: Any]] = []
                for change in parsed.changes {
                    seq += 1
                    pushedRows.append(change.row_id)
                    results.append(["op_id": change.op_id ?? "", "status": "applied", "seq": seq])
                }
                let body: [String: Any] = [
                    "applied": parsed.changes.count, "errors": [], "results": results,
                    "cursor": ["last_seq": seq],
                ]
                return (200, try JSONSerialization.data(withJSONObject: body))
            default:
                if meFails, req.url?.path == "/api/auth/me" { throw URLError(.notConnectedToInternet) }
                return (200, Data(#"{"user_id":"u1","tenant_id":null,"is_admin":false,"roles":[]}"#.utf8))
            }
        }
    }

    /// Records every socket the engine opens. The test ends a socket to
    /// stand for the server or the network dropping it.
    final class Sockets: @unchecked Sendable {
        private let lock = NSLock()
        private var opened: [Socket] = []
        var count: Int { lock.lock(); defer { lock.unlock() }; return opened.count }
        var last: Socket? { lock.lock(); defer { lock.unlock() }; return opened.last }
        var openCount: Int { lock.lock(); defer { lock.unlock() }; return opened.filter { !$0.isClosed }.count }
        func add(_ s: Socket) { lock.lock(); opened.append(s); lock.unlock() }
    }

    final class Socket: PylonWebSocket, @unchecked Sendable {
        private let lock = NSLock()
        private let stream: AsyncThrowingStream<WSMessage, Error>
        private let continuation: AsyncThrowingStream<WSMessage, Error>.Continuation
        private var closed = false
        init() { (stream, continuation) = AsyncThrowingStream<WSMessage, Error>.makeStream() }
        var isClosed: Bool { lock.lock(); defer { lock.unlock() }; return closed }
        func connect() async throws {}
        func send(text: String) async throws {}
        func send(binary: Data) async throws {}
        func messages() -> AsyncThrowingStream<WSMessage, Error> { stream }
        func close() {
            lock.lock()
            closed = true
            lock.unlock()
            continuation.finish()
        }
        /// Send a text frame to the engine.
        func deliver(_ text: String) {
            continuation.yield(.text(text))
        }
    }

    /// An SSE stream that sends nothing until closed.
    final class EventStream: PylonEventStream, @unchecked Sendable {
        private let lock = NSLock()
        private var closed = false
        private let stream: AsyncThrowingStream<String, Error>
        private let continuation: AsyncThrowingStream<String, Error>.Continuation
        init() { (stream, continuation) = AsyncThrowingStream<String, Error>.makeStream() }
        var isClosed: Bool { lock.lock(); defer { lock.unlock() }; return closed }
        func connect() {}
        func messages() -> AsyncThrowingStream<String, Error> { stream }
        func close() {
            lock.lock(); closed = true; lock.unlock()
            continuation.finish()
        }
    }

    final class EventStreams: @unchecked Sendable {
        private let lock = NSLock()
        private var opened: [EventStream] = []
        var openCount: Int { lock.lock(); defer { lock.unlock() }; return opened.filter { !$0.isClosed }.count }
        var count: Int { lock.lock(); defer { lock.unlock() }; return opened.count }
        func add(_ s: EventStream) { lock.lock(); opened.append(s); lock.unlock() }
    }

    private func makeEngine(
        _ server: Server,
        _ sockets: Sockets,
        streams: EventStreams = EventStreams(),
        reconnectBaseDelay: TimeInterval = 60,
        transport: SyncEngineConfig.TransportType = .websocket,
        pollInterval: TimeInterval = 1,
        persistence: SyncPersistence? = nil
    ) async -> SyncEngine {
        let http = MockTransport { req in
            await server.passGate(req)
            return try await server.handle(req)
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: http
        )
        await client.setSession(token: "tok")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!,
            transport: transport,
            pollInterval: pollInterval,
            reconnectBaseDelay: reconnectBaseDelay,
            followsAppLifecycle: false
        )
        return await SyncEngine(
            config: cfg,
            client: client,
            persistence: persistence,
            webSocketFactory: { _, _ in
                let socket = Socket()
                sockets.add(socket)
                return socket
            },
            sseStreamFactory: { _, _ in
                let stream = EventStream()
                streams.add(stream)
                return stream
            }
        )
    }

    private func waitUntil(
        _ what: String,
        timeout: TimeInterval = 5,
        _ condition: () async -> Bool
    ) async throws {
        let deadline = Date().addingTimeInterval(timeout)
        while !(await condition()) {
            if Date() > deadline { XCTFail("timed out: \(what)"); return }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
    }

    /// A write queue backend whose first delta write fails.
    actor FailOnceQueueStore: IncrementalMutationQueuePersistence {
        private(set) var calls = 0
        func saveAll(_ mutations: [PendingMutation]) async throws {}
        func loadAll() async throws -> [PendingMutation] { [] }
        func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws {
            calls += 1
            if calls == 1 { throw URLError(.cannotWriteToFile) }
        }
    }

    func testBackgroundStoresTheWriteQueueAtOnce() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        let store = FailOnceQueueStore()
        await engine.mutations.attachPersistence(store)
        await engine.mutations.hydrate()
        _ = await engine.mutations.add(ClientChange(entity: "Todo", row_id: "t1", kind: .delete))
        let failed = await store.calls
        XCTAssertEqual(failed, 1)
        // The push fails and changes nothing in the queue: only the
        // background step saves it.
        await server.setOffline(true)
        // The retry waits 1 s. The process can end while the app is away.
        await engine.enterBackground()
        try await waitUntil("the queue is stored before the retry", timeout: 0.5) { await store.calls >= 2 }
    }

    func testBackgroundClosesTheSocketAndForegroundReconnectsAtOnce() async throws {
        let server = Server()
        let sockets = Sockets()
        // A 60s backoff: a reconnect inside this test can only come from
        // enterForeground.
        let engine = await makeEngine(server, sockets)
        await engine.start()
        XCTAssertEqual(sockets.count, 1)

        await engine.enterBackground()
        XCTAssertTrue(sockets.last?.isClosed ?? false)
        var connected = await engine.connected
        XCTAssertFalse(connected)

        let pullsBefore = await server.pulls
        await engine.enterForeground()
        XCTAssertEqual(sockets.count, 2)
        connected = await engine.connected
        XCTAssertTrue(connected)
        let pullsAfter = await server.pulls
        XCTAssertGreaterThan(pullsAfter, pullsBefore, "foreground pulls what changed")
        await engine.stop()
    }

    func testBackgroundCancelsAPendingReconnect() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets, reconnectBaseDelay: 0.05)
        await engine.start()
        // The connection drops; a reconnect is scheduled now or after
        // the background step. Either way no socket opens.
        sockets.last?.close()
        await engine.enterBackground()
        try await Task.sleep(nanoseconds: 600_000_000)
        XCTAssertEqual(sockets.count, 1, "no socket opens while the app is in the background")
        await engine.stop()
    }

    func testBackgroundSendsQueuedWrites() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await server.setOffline(true)
        let id = try await engine.insert("Todo", ["title": .string("buy milk")])
        await server.setOffline(false)
        let before = await server.pushedRows
        XCTAssertFalse(before.contains(id), "the write was queued while offline")

        await engine.enterBackground()
        let after = await server.pushedRows
        XCTAssertTrue(after.contains(id), "going to the background sends queued writes")
        await engine.stop()
    }

    func testTheReturningNetworkReconnectsWithoutBackoff() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        sockets.last?.close()
        try await waitUntil("the drop is seen") { !(await engine.connected) }
        // The backoff is 60s; the network coming back connects now.
        await engine.networkBecameAvailable()
        XCTAssertEqual(sockets.count, 2)
        let connected = await engine.connected
        XCTAssertTrue(connected)
        await engine.stop()
    }

    func testSyncNowReportsWhetherItCaughtUp() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await engine.enterBackground()

        var ok = await engine.syncNow()
        XCTAssertTrue(ok)

        await server.setPullFails(true)
        ok = await engine.syncNow()
        XCTAssertFalse(ok, "a failed pull is reported")
        XCTAssertEqual(sockets.count, 1, "syncNow opens no socket in the background")
        await engine.stop()
    }

    func testForegroundAndNetworkRecoveryLeaveOneSSEStreamOpen() async throws {
        let server = Server()
        let sockets = Sockets()
        let streams = EventStreams()
        let engine = await makeEngine(server, sockets, streams: streams, transport: .sse)
        await engine.start()
        await engine.enterBackground()
        await server.closeGate()
        let foreground = Task { await engine.enterForeground() }
        try await waitUntil("the foreground pull starts") { await server.gatedPulls == 1 }
        let network = Task { await engine.networkBecameAvailable() }
        try await waitUntil("the recovery pull starts") { await server.gatedPulls == 2 }
        await server.openOne()
        await foreground.value
        await server.openGate()
        await network.value
        XCTAssertEqual(streams.openCount, 1, "one live stream")
        // One at start, one on return: recovery does not replace it.
        XCTAssertEqual(streams.count, 2)
        await engine.stop()
    }

    func testALateBackgroundStepDoesNotCloseAnAppThatIsBack() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        // The system posted background (1), then foreground (2); the
        // background work runs last.
        await engine.applyLifecycle(.foreground, sequence: 2)
        await engine.applyLifecycle(.background, sequence: 1)
        let connected = await engine.connected
        XCTAssertTrue(connected)
        XCTAssertFalse(sockets.last?.isClosed ?? true)
        await engine.stop()
    }

    /// A write queue backend whose first write fails and whose second
    /// write blocks its caller for `hold` seconds. The queue calls it from
    /// inside its actor, so the queue stays busy meanwhile. A GCD timer,
    /// not a Swift task, ends the block, so it ends also when every
    /// cooperative thread waits; the wait itself is bounded.
    final class BlockingQueueStore: OrderedMutationQueuePersistence, @unchecked Sendable {
        private let lock = NSLock()
        private var calls = 0
        private var _blocked = false
        private let gate = DispatchSemaphore(value: 0)
        private let hold: TimeInterval
        private let probe: @Sendable () -> Bool
        private var _probed: Bool?
        /// `probe` runs when the second write starts; `probed` is its result.
        init(hold: TimeInterval, probe: @escaping @Sendable () -> Bool = { false }) {
            self.hold = hold
            self.probe = probe
        }
        var blocked: Bool { lock.lock(); defer { lock.unlock() }; return _blocked }
        var probed: Bool? { lock.lock(); defer { lock.unlock() }; return _probed }
        func saveAll(_ mutations: [PendingMutation]) async throws {}
        func loadAll() async throws -> [PendingMutation] { [] }
        func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws {}
        func startSaveChanges(
            upserts: [PendingMutation],
            removedIds: [String],
            done: @escaping @Sendable (Error?) -> Void
        ) {
            lock.lock()
            calls += 1
            let call = calls
            if call == 2 { _blocked = true }
            lock.unlock()
            if call == 1 { done(URLError(.cannotWriteToFile)); return }
            if call == 2 {
                let seen = probe()
                lock.lock(); _probed = seen; lock.unlock()
                DispatchQueue.global().asyncAfter(deadline: .now() + hold) { [gate] in gate.signal() }
                _ = gate.wait(timeout: .now() + hold + 5)
            }
            done(nil)
        }
    }

    func testAForegroundDuringTheBackgroundSaveLeavesTheAppConnected() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        guard let socket = sockets.last else { return XCTFail("no socket at start") }
        let store = BlockingQueueStore(hold: 0.3, probe: { socket.isClosed })
        await engine.mutations.attachPersistence(store)
        await engine.mutations.hydrate()
        // The first save fails, so the background step saves again.
        _ = await engine.mutations.add(ClientChange(entity: "Todo", row_id: "t1", kind: .delete))
        let background = Task { await engine.enterBackground() }
        let deadline = Date().addingTimeInterval(5)
        while !store.blocked {
            guard Date() < deadline else { return XCTFail("the background save never started") }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        // The foreground step runs while the background step waits for the
        // write queue, which stays blocked for 0.3 s.
        let foreground = Task { await engine.enterForeground() }
        await background.value
        await foreground.value
        // The background step closes the socket before it saves, so a
        // foreground step that runs during the save sees the app as away.
        XCTAssertEqual(store.probed, true, "the socket was open when the background save started")
        let connected = await engine.connected
        XCTAssertTrue(connected, "the app is back: it stays connected")
        XCTAssertFalse(sockets.last?.isClosed ?? true)
        await engine.stop()
    }

    func testForegroundAndNetworkRecoveryLeaveOneSocketOpen() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await engine.enterBackground()
        // Network recovery starts while the foreground pull is out, and
        // its own pull ends after the foreground step has connected.
        await server.closeGate()
        let foreground = Task { await engine.enterForeground() }
        try await waitUntil("the foreground pull starts") { await server.gatedPulls == 1 }
        let network = Task { await engine.networkBecameAvailable() }
        try await waitUntil("the recovery pull starts") { await server.gatedPulls == 2 }
        await server.openOne()
        await foreground.value
        await server.openGate()
        await network.value
        XCTAssertEqual(sockets.openCount, 1, "one live socket")
        await engine.enterBackground()
        XCTAssertEqual(sockets.openCount, 0)
        await engine.stop()
    }

    func testABackgroundedEngineMakesNoAutomaticRetries() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await server.setOffline(true)
        _ = try await engine.insert("Todo", ["title": .string("offline")])
        await engine.enterBackground()
        let before = await server.pushRequests
        // The transient push retry is 1-2s away.
        try await Task.sleep(nanoseconds: 2_500_000_000)
        let after = await server.pushRequests
        XCTAssertEqual(after, before, "no push retry while in the background")
        await engine.stop()
    }

    func testAPollingEngineStopsPollingInTheBackground() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets, transport: .poll, pollInterval: 0.05)
        await engine.start()
        await engine.enterBackground()
        // The app comes back, and goes to the background again while the
        // foreground pull is out.
        await server.closeGate()
        let foreground = Task { await engine.enterForeground() }
        try await waitUntil("the foreground pull starts") { await server.gatedPulls > 0 }
        await engine.enterBackground()
        await server.openGate()
        await foreground.value
        let before = await server.pulls
        try await Task.sleep(nanoseconds: 300_000_000)
        let after = await server.pulls
        XCTAssertEqual(after, before)
        await engine.stop()
    }

    func testSyncNowMakesOnePull() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await engine.enterBackground()
        await server.setOffline(true)
        _ = try await engine.insert("Todo", ["title": .string("queued")])
        await server.setOffline(false)
        let before = await server.pulls
        let ok = await engine.syncNow()
        XCTAssertTrue(ok)
        try await Task.sleep(nanoseconds: 100_000_000)
        let after = await server.pulls
        XCTAssertEqual(after - before, 1, "the push's catch-up pull is the syncNow pull")
        await engine.stop()
    }

    func testBackgroundKeepsTheCursorFrozenAfterAFailedRowWrite() async throws {
        let path = NSTemporaryDirectory() + "pylon_lifecycle_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let persistence = try LiveBatchPersistTests.CountingPersistence(path: path)
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets, persistence: persistence)
        await engine.start()
        // Lift the connection fence: sync-ready, then the connection's pull.
        let pullsBefore = await server.pulls
        try await waitUntil("the socket is read") { sockets.last != nil }
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        try await waitUntil("the connection pull runs") { await server.pulls > pullsBefore }
        try await Task.sleep(nanoseconds: 20_000_000)
        let saved = try await persistence.inner.loadCursor()?.last_seq ?? 0
        let batchesBefore = persistence.batches
        persistence.failNextBatch = true
        await engine.handleTextFrame(#"{"seq":5,"entity":"Todo","row_id":"t5","kind":"insert","data":{"id":"t5"}}"#)
        await engine.waitForPersistIdle()
        XCTAssertGreaterThan(persistence.batches, batchesBefore, "the row write ran")
        XCTAssertFalse(persistence.failNextBatch, "and failed")
        await engine.enterBackground()
        let after = try await persistence.inner.loadCursor()?.last_seq ?? 0
        XCTAssertEqual(after, saved, "the row did not reach disk, so the cursor stays")
        await engine.stop()
    }

    /// SQLite persistence whose first row load waits for `open()`.
    final class SlowStartPersistence: SyncPersistence, @unchecked Sendable {
        let inner: SQLitePersistence
        private let lock = NSLock()
        private var waiter: CheckedContinuation<Void, Never>?
        private var released = false
        init(path: String) throws { inner = try SQLitePersistence(path: path) }
        func open() {
            lock.lock()
            released = true
            let w = waiter
            waiter = nil
            lock.unlock()
            w?.resume()
        }
        func loadAllRows() async throws -> [String: [Row]] {
            await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
                lock.lock()
                if released { lock.unlock(); c.resume(); return }
                waiter = c
                lock.unlock()
            }
            return try await inner.loadAllRows()
        }
        func loadCursor() async throws -> SyncCursor? { try await inner.loadCursor() }
        func saveCursor(_ cursor: SyncCursor) async throws { try await inner.saveCursor(cursor) }
        func persist(_ change: ChangeEvent) async throws { try await inner.persist(change) }
        func clearRows() async throws { try await inner.clearRows() }
        func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {
            try await inner.persistBatch(changes, cursor: cursor)
        }
        func saveAll(_ mutations: [PendingMutation]) async throws { try await inner.saveAll(mutations) }
        func loadAll() async throws -> [PendingMutation] { try await inner.loadAll() }
    }

    /// Rows in SQLite; the write queue in memory, saved only as whole
    /// snapshots. The next save after `failNext()` fails after 30 ms.
    final class SnapshotQueuePersistence: SyncPersistence, @unchecked Sendable {
        let inner: SQLitePersistence
        private let lock = NSLock()
        private var queue: [PendingMutation] = []
        private var failing = false
        init(path: String) throws { inner = try SQLitePersistence(path: path) }
        func failNext() { lock.lock(); failing = true; lock.unlock() }
        var count: Int { lock.lock(); defer { lock.unlock() }; return queue.count }
        func loadAllRows() async throws -> [String: [Row]] { try await inner.loadAllRows() }
        func loadCursor() async throws -> SyncCursor? { try await inner.loadCursor() }
        func saveCursor(_ cursor: SyncCursor) async throws { try await inner.saveCursor(cursor) }
        func persist(_ change: ChangeEvent) async throws { try await inner.persist(change) }
        func clearRows() async throws { try await inner.clearRows() }
        func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {
            try await inner.persistBatch(changes, cursor: cursor)
        }
        func saveAll(_ mutations: [PendingMutation]) async throws {
            lock.lock()
            let fail = failing
            failing = false
            lock.unlock()
            if fail {
                try await Task.sleep(nanoseconds: 30_000_000)
                throw URLError(.cannotWriteToFile)
            }
            lock.lock()
            queue = mutations
            lock.unlock()
        }
        func loadAll() async throws -> [PendingMutation] {
            lock.lock()
            defer { lock.unlock() }
            return queue
        }
    }

    func testARestartReadsTheStoredQueueBeforeItRetriesAFailedSave() async throws {
        let path = NSTemporaryDirectory() + "pylon_lifecycle_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let persistence = try SnapshotQueuePersistence(path: path)
        let server = Server()
        await server.setOffline(true)
        let first = await makeEngine(server, Sockets(), persistence: persistence)
        await first.start()
        persistence.failNext()
        let lost = Task { _ = try? await first.insert("Todo", ["title": .string("not saved")]) }
        try await Task.sleep(nanoseconds: 5_000_000)
        await first.stop()
        await lost.value
        // Another engine stores a write while the first is stopped.
        let second = await makeEngine(server, Sockets(), persistence: persistence)
        await second.start()
        _ = try? await second.insert("Todo", ["title": .string("other engine")])
        await second.stop()
        XCTAssertEqual(persistence.count, 1)
        // The first engine starts again.
        await first.start()
        try await Task.sleep(nanoseconds: 100_000_000)
        await first.stop()
        XCTAssertEqual(persistence.count, 2)
    }

    func testBackgroundDuringStartupKeepsTheSavedCursor() async throws {
        let path = NSTemporaryDirectory() + "pylon_lifecycle_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let persistence = try SlowStartPersistence(path: path)
        try await persistence.inner.saveCursor(SyncCursor(last_seq: 77))
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets, persistence: persistence)
        let starting = Task { await engine.start() }
        // The app goes to the background while startup reads the disk.
        try await Task.sleep(nanoseconds: 50_000_000)
        await engine.enterBackground()
        persistence.open()
        await starting.value
        let saved = try await persistence.inner.loadCursor()?.last_seq
        XCTAssertEqual(saved, 77)
        await engine.stop()
    }

    func testLifecycleNumbersCarryAcrossARestart() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await engine.applyLifecycle(.background, sequence: engine.lifecycleCounter.next())
        await engine.applyLifecycle(.foreground, sequence: engine.lifecycleCounter.next())
        await engine.stop()
        await engine.start()
        // The observer of this start numbers from the same counter.
        await engine.applyLifecycle(.background, sequence: engine.lifecycleCounter.next())
        XCTAssertTrue(sockets.last?.isClosed ?? false)
        await engine.stop()
    }

    func testOverlappingSyncNowCallsReportTheirOwnPulls() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await engine.enterBackground()
        await server.setPullFails(true)
        async let first = engine.syncNow()
        async let second = engine.syncNow()
        let results = await [first, second]
        XCTAssertEqual(results, [false, false])
        await engine.stop()
    }

    func testAWriteTheServerStillHasInFlightFinishesInTheBackground() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await engine.enterBackground()
        await server.setNextPushInFlight()
        let write = Task { try await engine.insert("Todo", ["title": .string("from a background task")]) }
        try await waitUntil("the server answers in flight") { await server.pushRequests >= 1 }
        try await waitUntil("the write settles", timeout: 2) {
            await engine.mutations.pending().count == 0
        }
        let pushed = await server.pushedRows.count
        XCTAssertEqual(pushed, 1)
        // Not awaited: without the retry the write never settles.
        write.cancel()
        await engine.stop()
    }

    func testSyncNowResolvesAPendingSessionBeforeItPushes() async throws {
        let server = Server()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        await server.setMeFails(true)
        await engine.client.setSession(token: "tok-2") // rotation; the refresh fails
        await engine.pull()
        _ = try? await engine.insert("Todo", ["title": .string("held for the session")])
        await engine.enterBackground()
        await server.setMeFails(false)
        let ok = await engine.syncNow()
        XCTAssertTrue(ok)
        let pending = await engine.mutations.pending().count
        XCTAssertEqual(pending, 0)
        await engine.stop()
    }

    func testSyncNowResolvesASessionThatNeverResolvedAtStartup() async throws {
        let server = Server()
        let sockets = Sockets()
        await server.setMeFails(true)
        let engine = await makeEngine(server, sockets)
        await engine.start()
        let write = Task { try? await engine.insert("Todo", ["title": .string("held for the session")]) }
        try await waitUntil("the write is queued") { await engine.mutations.pending().count == 1 }
        await engine.enterBackground()
        await server.setMeFails(false)
        let ok = await engine.syncNow()
        XCTAssertTrue(ok)
        let pending = await engine.mutations.pending().count
        XCTAssertEqual(pending, 0)
        write.cancel()
        await engine.stop()
    }
}
