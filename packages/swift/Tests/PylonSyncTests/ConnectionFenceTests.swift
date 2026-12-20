import XCTest
import PylonClient
@testable import PylonSync

/// A new live connection holds its frames until a pull that started after
/// the server's `sync-ready` frame has landed. Parity with the TS
/// `connection-fence.test.ts`.
final class ConnectionFenceTests: XCTestCase {

    /// A change log. Pull returns every change above `since`.
    actor LogServer {
        private(set) var log: [[String: Any]] = []
        var failNextPull = false
        func setFailNextPull() { failNextPull = true }
        var head: Int64 { Int64(log.count) }
        private(set) var pulls = 0
        /// Runs once, after the next pull has read the log and before it
        /// answers.
        private var afterRead: (@Sendable () async -> Void)?
        func setAfterRead(_ hook: (@Sendable () async -> Void)?) { afterRead = hook }
        /// The next pull waits this long, then fails with a 503.
        private var slowFailure: UInt64?
        func setSlowFailure(nanos: UInt64) { slowFailure = nanos }
        /// Every pull takes this long.
        private var pullDelay: UInt64 = 0
        func setPullDelay(nanos: UInt64) { pullDelay = nanos }
        /// Answer pulls with `has_more` and a cursor that does not move.
        private var stuck = false
        func setStuck(_ on: Bool = true) { stuck = on }
        /// Every pull answers 403.
        private var forbidden = false
        func setForbidden() { forbidden = true }
        /// While set, /api/auth/me waits for `openMe()`.
        private var meGated = false
        private var meWaiters: [CheckedContinuation<Void, Never>] = []
        func gateMe() { meGated = true }
        func openMe() {
            meGated = false
            let waiters = meWaiters
            meWaiters.removeAll()
            for w in waiters { w.resume() }
        }

        /// Append a change and return its frame text.
        func insert(_ id: String) -> String {
            let change: [String: Any] = [
                "seq": log.count + 1, "entity": "Todo", "row_id": id, "kind": "insert",
                "data": ["id": id], "timestamp": "",
            ]
            log.append(change)
            let data = try! JSONSerialization.data(withJSONObject: change)
            return String(decoding: data, as: UTF8.self)
        }

        /// The path of every request, in order.
        private(set) var paths: [String] = []
        /// Rows a reconcile reads that no change in the log delivers: a
        /// share made while the client was away.
        private var shared: [[String: Any]] = []
        func share(_ id: String) { shared.append(["id": id]) }
        /// The next reconcile reads answer this status, one each.
        private var listFailures: [Int] = []
        func setFailNextList(_ status: Int = 503, times: Int = 1) {
            listFailures += Array(repeating: status, count: times)
        }
        /// While set, a reconcile read waits for `openList()`.
        private var listGated = false
        private var listWaiters: [CheckedContinuation<Void, Never>] = []
        func gateList() { listGated = true }
        func openList() {
            listGated = false
            let waiters = listWaiters
            listWaiters.removeAll()
            for w in waiters { w.resume() }
        }
        var listFailuresLeft: Int { listFailures.count }
        /// While set, a read of Note waits for `openNote()`.
        private var noteGated = false
        private var noteWaiters: [CheckedContinuation<Void, Never>] = []
        func gateNote() { noteGated = true }
        /// The next read of Note answers this status.
        private var noteFailure: Int?
        func setFailNextNote(_ status: Int) { noteFailure = status }
        func openNote() {
            noteGated = false
            let waiters = noteWaiters
            noteWaiters.removeAll()
            for w in waiters { w.resume() }
        }
        var noteReads: Int { paths.filter { $0 == "/api/entities/Note/cursor" }.count }
        var listReads: Int { paths.filter { $0 == "/api/entities/Todo/cursor" }.count }

        func handle(_ req: URLRequest) async throws -> (Int, Data) {
            paths.append(req.url?.path ?? "")
            let unavailable = Data(#"{"error":{"code":"SYNC_LOG_UNAVAILABLE","message":"retry"}}"#.utf8)
            switch req.url?.path ?? "" {
            case "/api/sync/pull":
                pulls += 1
                if forbidden {
                    return (403, Data(#"{"error":{"code":"FORBIDDEN","message":"no"}}"#.utf8))
                }
                if pullDelay > 0 { try await Task.sleep(nanoseconds: pullDelay) }
                if failNextPull {
                    failNextPull = false
                    return (503, unavailable)
                }
                if let nanos = slowFailure {
                    slowFailure = nil
                    try await Task.sleep(nanoseconds: nanos)
                    return (503, unavailable)
                }
                let items = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)?.queryItems
                let since = Int(items?.first(where: { $0.name == "since" })?.value ?? "0") ?? 0
                if stuck {
                    let body: [String: Any] = [
                        "changes": [], "cursor": ["last_seq": since], "has_more": true,
                    ]
                    return (200, try JSONSerialization.data(withJSONObject: body))
                }
                let body: [String: Any] = [
                    "changes": Array(log.dropFirst(since)),
                    "cursor": ["last_seq": log.count], "has_more": false,
                ]
                let data = try JSONSerialization.data(withJSONObject: body)
                if let hook = afterRead {
                    afterRead = nil
                    await hook()
                }
                return (200, data)
            case "/api/entities/Note/cursor":
                if noteGated { await withCheckedContinuation { noteWaiters.append($0) } }
                if let status = noteFailure {
                    noteFailure = nil
                    return (status, Data(#"{"error":{"code":"FAILED","message":"no"}}"#.utf8))
                }
                return (200, Data(#"{"data":[],"next_cursor":null,"has_more":false}"#.utf8))
            case "/api/entities/Todo/cursor":
                if listGated { await withCheckedContinuation { listWaiters.append($0) } }
                if !listFailures.isEmpty {
                    let status = listFailures.removeFirst()
                    return (status, Data(#"{"error":{"code":"FAILED","message":"no"}}"#.utf8))
                }
                let rows = log.compactMap { $0["data"] as? [String: Any] } + shared
                let body: [String: Any] = ["data": rows, "next_cursor": NSNull(), "has_more": false]
                return (200, try JSONSerialization.data(withJSONObject: body))
            default:
                if meGated { await withCheckedContinuation { meWaiters.append($0) } }
                return (200, Data(#"{"user_id":"u1","tenant_id":null,"is_admin":false,"roles":[]}"#.utf8))
            }
        }
    }

    /// A socket the test sends frames on.
    final class Socket: PylonWebSocket, @unchecked Sendable {
        private let stream: AsyncThrowingStream<WSMessage, Error>
        private let continuation: AsyncThrowingStream<WSMessage, Error>.Continuation
        init() { (stream, continuation) = AsyncThrowingStream<WSMessage, Error>.makeStream() }
        func connect() async throws {}
        func send(text: String) async throws {}
        func send(binary: Data) async throws {}
        func messages() -> AsyncThrowingStream<WSMessage, Error> { stream }
        func close() { continuation.finish() }
        func deliver(_ text: String) { continuation.yield(.text(text)) }
        private let lock = NSLock()
        private var resync = false
        var closedForResync: Bool { lock.lock(); defer { lock.unlock() }; return resync }
        /// The server closes the socket, with code 4410 when `resync`.
        func serverClose(resync: Bool) {
            lock.lock(); self.resync = resync; lock.unlock()
            continuation.finish()
        }
    }

    private func waitUntil(_ what: String, _ condition: () async -> Bool) async throws {
        for _ in 0..<500 {
            if await condition() { return }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        XCTFail("timed out waiting for \(what)")
    }

    final class Sockets: @unchecked Sendable {
        private let lock = NSLock()
        private var opened: [Socket] = []
        var last: Socket? { lock.lock(); defer { lock.unlock() }; return opened.last }
        var count: Int { lock.lock(); defer { lock.unlock() }; return opened.count }
        func add(_ s: Socket) { lock.lock(); opened.append(s); lock.unlock() }
    }

    private func makeEngine(
        _ server: LogServer, _ sockets: Sockets, retryBase: TimeInterval = 60,
        liveCatchUp: TimeInterval = 60
    ) async -> SyncEngine {
        let http = MockTransport { req in try await server.handle(req) }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: http
        )
        await client.setSession(token: "tok")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!,
            transport: .websocket,
            reconnectBaseDelay: retryBase,
            followsAppLifecycle: false,
            liveCatchUpInterval: liveCatchUp
        )
        return await SyncEngine(config: cfg, client: client) { _, _ in
            let socket = Socket()
            sockets.add(socket)
            return socket
        }
    }

    private func settle(_ ms: UInt64 = 100) async throws {
        try await Task.sleep(nanoseconds: ms * 1_000_000)
    }

    private func row(_ engine: SyncEngine, _ id: String) async -> Bool {
        await engine.store.get("Todo", id: id) != nil
    }

    func testAChangeCommittedBeforeTheSocketRegistersStillArrives() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        // Open but not registered: this change is not sent on the socket.
        _ = await server.insert("t10")
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        let live = await server.insert("t11")
        sockets.last!.deliver(live)
        try await settle(200)
        let t10 = await row(engine, "t10")
        let t11 = await row(engine, "t11")
        XCTAssertTrue(t10)
        XCTAssertTrue(t11)
        let cursor = await engine.currentCursor().last_seq
        let head = await server.head
        XCTAssertEqual(cursor, head)
        await engine.stop()
    }

    /// The server's WebSocket and SSE connections send the ready frame
    /// with `ordered: 1`; it opens the fence the same way.
    func testTheOrderedReadyFrameOpensTheFence() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        _ = await server.insert("t10")
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        let live = await server.insert("t11")
        sockets.last!.deliver(live)
        try await settle(200)
        let t10 = await row(engine, "t10")
        let t11 = await row(engine, "t11")
        XCTAssertTrue(t10)
        XCTAssertTrue(t11)
        let cursor = await engine.currentCursor().last_seq
        let head = await server.head
        XCTAssertEqual(cursor, head)
        await engine.stop()
    }

    /// A pull does not bring back a lost `sync-reconcile` frame. After a
    /// 4410 close the next connection reconciles every entity, even
    /// within the 2 s that skip the sweep after an ordinary drop.
    func testA4410CloseReconcilesAfterTheReconnectEvenWithinTheInterval() async throws {
        let server = LogServer()
        let sockets = Sockets()
        _ = await server.insert("t1")
        let engine = await makeEngine(server, sockets, retryBase: 0.01)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        try await settle(300)
        // A sweep just ran: the next ordinary connect skips its own.
        await engine.reconcile()
        func sweeps() async -> Int {
            await server.paths.filter { $0 == "/api/entities/Todo/cursor" }.count
        }
        let before = await sweeps()

        sockets.last!.serverClose(resync: false)
        try await waitUntil("the second socket") { sockets.count == 2 }
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        try await settle(300)
        let afterDrop = await sweeps()
        XCTAssertEqual(afterDrop, before)

        sockets.last!.serverClose(resync: true)
        try await waitUntil("the third socket") { sockets.count == 3 }
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        try await settle(300)
        let afterResync = await sweeps()
        XCTAssertEqual(afterResync, afterDrop + 1)
        await engine.stop()
    }

    /// The sweep after a 4410 close fails with a 503: the entity is fetched
    /// again, so the row a lost `sync-reconcile` frame named still arrives.
    func testAFailedRecoverySweepIsRetried() async throws {
        let server = LogServer()
        let sockets = Sockets()
        _ = await server.insert("t1")
        let engine = await makeEngine(server, sockets, retryBase: 0.01)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        try await settle(300)

        await server.share("shared")
        await server.setFailNextList()
        sockets.last!.serverClose(resync: true)
        try await waitUntil("the second socket") { sockets.count == 2 }
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        try await waitUntil("the shared row") { await self.row(engine, "shared") }
        await engine.stop()
    }

    private func startedEngine(_ server: LogServer, _ sockets: Sockets) async throws -> SyncEngine {
        _ = await server.insert("t1")
        let engine = await makeEngine(server, sockets, retryBase: 0.01)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready","ordered":1}"#)
        try await settle(300)
        return engine
    }

    /// A 400 fails again on retry: it is not retried.
    func testAReconcileThatFailsWithA400IsNotRetried() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        await server.setFailNextList(400)
        let before = await server.listReads
        await engine.reconcile(["Todo"])
        try await settle(600)
        let after = await server.listReads
        XCTAssertEqual(after, before + 1)
        await engine.stop()
    }

    /// `reconcileAndWait` reports whether the fetch succeeded.
    func testReconcileAndWaitReportsTheOutcome() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        let loaded = await engine.reconcileAndWait(["Todo"])
        XCTAssertTrue(loaded)
        await server.setFailNextList(400)
        let failed = await engine.reconcileAndWait(["Todo"])
        XCTAssertFalse(failed)
        await engine.stop()
    }

    /// An entity the server removed (404) keeps the row a change event
    /// wrote during the fetch: the event is newer than the answer.
    func testAnEmptyAnswerKeepsARowAChangeWroteDuringTheFetch() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = try await startedEngine(server, sockets)
        await server.gateList()
        await server.setFailNextList(404)
        let before = await server.listReads
        let sweep = Task { await engine.reconcileAndWait(["Todo"]) }
        try await waitUntil("the gated read") { await server.listReads == before + 1 }
        sockets.last!.deliver(await server.insert("t9"))
        try await waitUntil("the live row") { await self.row(engine, "t9") }
        await server.openList()
        let loaded = await sweep.value
        XCTAssertTrue(loaded)
        let kept = await row(engine, "t9")
        XCTAssertTrue(kept)
        let dropped = await row(engine, "t1")
        XCTAssertFalse(dropped)
        await engine.stop()
    }

    /// A fetch that a replica reset overtook does not queue a retry for
    /// the new replica.
    func testAFailedFetchFromBeforeAResetIsNotRetried() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        await server.gateList()
        await server.setFailNextList()
        let before = await server.listReads
        let sweep = Task { await engine.reconcile(["Todo"]) }
        try await waitUntil("the gated read") { await server.listReads == before + 1 }
        await engine.resetReplica()
        await server.openList()
        await sweep.value
        try await settle(600)
        let after = await server.listReads
        XCTAssertEqual(after, before + 1)
        await engine.stop()
    }

    /// In the background a failed entity waits; the foreground retries it.
    func testAFailedReconcileWaitsForTheForeground() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        await server.setFailNextList()
        let before = await server.listReads
        await engine.reconcile(["Todo"])
        await engine.enterBackground()
        try await settle(600)
        let inBackground = await server.listReads
        XCTAssertEqual(inBackground, before + 1)
        await server.share("shared")
        await engine.enterForeground()
        try await waitUntil("the shared row") { await self.row(engine, "shared") }
        await engine.stop()
    }

    /// A sweep that succeeds while a long retry wait runs ends that wait:
    /// the next failure retries after the first delay (250 ms), not the
    /// remainder of the long one.
    func testASuccessEndsTheRetryWait() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        // Three failed rounds: the next wait is one second.
        await server.setFailNextList(times: 3)
        await engine.reconcile(["Todo"])
        try await waitUntil("three failed reads") { await server.listFailuresLeft == 0 }
        try await settle(50)
        await engine.reconcile(["Todo"])
        await server.setFailNextList()
        await server.share("shared")
        await engine.reconcile(["Todo"])
        let failedAt = Date()
        try await waitUntil("the shared row") { await self.row(engine, "shared") }
        XCTAssertLessThan(Date().timeIntervalSince(failedAt), 0.8)
        await engine.stop()
    }

    // MARK: Delivery order (parity with live-order.test.ts)

    /// Start, open the connection with this `sync-ready`, and wait for the
    /// connection's pull.
    private func connected(
        _ server: LogServer, _ sockets: Sockets, ready: String, liveCatchUp: TimeInterval = 60
    ) async throws -> SyncEngine {
        let engine = await makeEngine(server, sockets, retryBase: 0.01, liveCatchUp: liveCatchUp)
        await engine.start()
        try await waitUntil("the socket") { sockets.count > 0 }
        let before = await server.pulls
        sockets.last!.deliver(ready)
        try await waitUntil("the connection pull") { await server.pulls > before }
        try await settle(50)
        return engine
    }

    /// 1 reaches this client, 2 to 99 belong to other users, then 100.
    private func writeAroundOthers(_ server: LogServer, _ socket: Socket) async {
        socket.deliver(await server.insert("mine-1"))
        for i in 2...99 { _ = await server.insert("theirs-\(i)") }
        socket.deliver(await server.insert("mine-100"))
    }

    func testAnOrderedConnectionAppliesASkippedNumberWithoutAPull() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = try await connected(server, sockets, ready: #"{"type":"sync-ready","ordered":1}"#)
        let before = await server.pulls
        await writeAroundOthers(server, sockets.last!)
        try await waitUntil("mine-100") { await self.row(engine, "mine-100") }
        try await settle(100)
        let after = await server.pulls
        XCTAssertEqual(after, before)
        let cursor = await engine.currentCursor().last_seq
        XCTAssertEqual(cursor, 100)
        await engine.stop()
    }

    func testAConnectionWithoutTheOrderCatchesUpWithOnePull() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = try await connected(server, sockets, ready: #"{"type":"sync-ready"}"#)
        let before = await server.pulls
        await writeAroundOthers(server, sockets.last!)
        try await waitUntil("mine-100") { await self.row(engine, "mine-100") }
        try await settle(100)
        let after = await server.pulls
        XCTAssertEqual(after, before + 1)
        let skipped = await row(engine, "theirs-50")
        XCTAssertTrue(skipped, "the pull read the skipped numbers")
        await engine.stop()
    }

    func testALostLastChangeArrivesThroughThePeriodicPull() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = try await connected(
            server, sockets, ready: #"{"type":"sync-ready","ordered":1}"#, liveCatchUp: 0.05)
        _ = await server.insert("lost")
        try await waitUntil("the lost row") { await self.row(engine, "lost") }
        await engine.stop()
    }

    func testTheOrderIsReadAgainOnEachConnection() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = try await connected(server, sockets, ready: #"{"type":"sync-ready","ordered":1}"#)
        sockets.last!.serverClose(resync: false)
        try await waitUntil("a second socket") { sockets.count > 1 }
        // An older server: no `sync-ready`; the pull runs after the wait.
        let pullsAtOpen = await server.pulls
        try await waitUntil("the connection pull") { await server.pulls > pullsAtOpen }
        try await settle(50)
        let before = await server.pulls
        await writeAroundOthers(server, sockets.last!)
        try await waitUntil("mine-100") { await self.row(engine, "mine-100") }
        try await settle(100)
        let after = await server.pulls
        XCTAssertEqual(after, before + 1)
        await engine.stop()
    }

    func testAStoppedEngineMakesNoPeriodicPull() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = try await connected(
            server, sockets, ready: #"{"type":"sync-ready","ordered":1}"#, liveCatchUp: 0.03)
        await engine.stop()
        // A pull sent before the stop can still reach the server.
        try await settle(100)
        let before = await server.pulls
        try await settle(200)
        let after = await server.pulls
        XCTAssertEqual(after, before)
    }

    /// 0 and a negative interval turn the periodic pull off (a negative
    /// one used to crash on the jitter range).
    func testAnIntervalOfZeroOrLessTurnsThePeriodicPullOff() async throws {
        for interval in [0.0, -1.0] {
            let server = LogServer()
            let sockets = Sockets()
            let engine = try await connected(
                server, sockets, ready: #"{"type":"sync-ready","ordered":1}"#, liveCatchUp: interval)
            let before = await server.pulls
            try await settle(150)
            let after = await server.pulls
            XCTAssertEqual(after, before, "interval \(interval)")
            await engine.stop()
        }
    }

    /// A retry that comes due while another sweep runs does not join it:
    /// joined, it would fetch after that sweep, in the background.
    func testARetryDoesNotJoinASweepInFlight() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        await server.setFailNextList()
        let before = await server.listReads
        await engine.reconcile(["Todo"])
        await server.gateList()
        let sweep = Task { await engine.reconcile(["Todo"]) }
        try await waitUntil("the gated read") { await server.listReads == before + 2 }
        // The retry (250 ms) comes due while the sweep waits.
        try await settle(400)
        await engine.enterBackground()
        await server.openList()
        await sweep.value
        try await settle(400)
        let after = await server.listReads
        XCTAssertEqual(after, before + 2)
        await engine.stop()
    }

    /// A retry that came due during a sweep of another entity runs when
    /// that sweep ends, at the same backoff: 250 ms again would be 500 ms.
    func testARetryDueDuringASweepRunsWhenItEnds() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        await server.setFailNextList()
        await engine.reconcile(["Todo"])
        await server.gateNote()
        let sweep = Task { await engine.reconcile(["Note"]) }
        try await waitUntil("the Note read") { await server.noteReads == 1 }
        // The retry (250 ms) comes due while the Note read waits.
        try await settle(400)
        await server.share("shared")
        let openedAt = Date()
        await server.openNote()
        await sweep.value
        try await waitUntil("the shared row") { await self.row(engine, "shared") }
        XCTAssertLessThan(Date().timeIntervalSince(openedAt), 0.35)
        await engine.stop()
    }

    /// The retry that came due during a sweep fetches only the entity
    /// that was due. The sweep's own failure (Note, 429) waits for its
    /// first delay.
    func testADueRetryLeavesTheSweepsOwnFailureToItsDelay() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        await server.setFailNextList()
        await engine.reconcile(["Todo"])
        await server.gateNote()
        await server.setFailNextNote(429)
        let sweep = Task { await engine.reconcile(["Note"]) }
        try await waitUntil("the Note read") { await server.noteReads == 1 }
        try await settle(400)
        let todoBefore = await server.listReads
        await server.openNote()
        await sweep.value
        try await waitUntil("the Todo retry") { await server.listReads > todoBefore }
        try await settle(100)
        let noteReads = await server.noteReads
        XCTAssertEqual(noteReads, 1, "Note waits for its own delay")
        await engine.stop()
    }

    /// Each failed entity has its own backoff: Note's first failure is
    /// retried after 250 ms, while Todo, three failures in, waits 1 s.
    func testANewFailureGetsItsOwnFirstDelay() async throws {
        let server = LogServer()
        let engine = try await startedEngine(server, Sockets())
        await server.setFailNextList(503, times: 3)
        await engine.reconcile(["Todo"])
        try await waitUntil("three Todo failures") { await server.listReads == 3 }
        try await settle(50)
        await server.setFailNextNote(429)
        let failedAt = Date()
        await engine.reconcile(["Note"])
        try await waitUntil("the Note retry") { await server.noteReads == 2 }
        XCTAssertLessThan(Date().timeIntervalSince(failedAt), 0.6)
        let todoReads = await server.listReads
        XCTAssertEqual(todoReads, 3, "Todo waits for its own delay")
        await engine.stop()
    }

    func testAServerWithoutSyncReadyStillSyncsAfterTheWait() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        _ = await server.insert("t1")
        let live = await server.insert("t2")
        sockets.last!.deliver(live)
        try await settle()
        // Held until the connection's pull, which waits for sync-ready.
        let early = await row(engine, "t2")
        XCTAssertFalse(early)
        try await settle(2_300)
        let t1 = await row(engine, "t1")
        let t2 = await row(engine, "t2")
        XCTAssertTrue(t1)
        XCTAssertTrue(t2)
        await engine.stop()
    }

    func testAFailedConnectionPullKeepsLiveFramesFromMovingTheCursor() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        let before = await engine.currentCursor().last_seq
        _ = await server.insert("t1")
        // t2 arrives on the socket and is held; then the connection's
        // pull fails. The held frame must not apply.
        let live = await server.insert("t2")
        sockets.last!.deliver(live)
        await server.setFailNextPull()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        let t2 = await row(engine, "t2")
        XCTAssertFalse(t2)
        let cursor = await engine.currentCursor().last_seq
        XCTAssertEqual(cursor, before)
        await engine.pull()
        let t1 = await row(engine, "t1")
        let t2After = await row(engine, "t2")
        XCTAssertTrue(t1)
        XCTAssertTrue(t2After)
        await engine.stop()
    }

    func testAnUnreadableFrameStopsLaterFramesUntilAPullCatchesUp() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        // The frame for t1 arrives cut off; t2 arrives intact.
        let lost = await server.insert("t1")
        sockets.last!.deliver(String(lost.prefix(12)))
        let live = await server.insert("t2")
        sockets.last!.deliver(live)
        try await settle(200)
        let t1 = await row(engine, "t1")
        let t2 = await row(engine, "t2")
        XCTAssertTrue(t1, "the catch-up pull delivers the change the frame lost")
        XCTAssertTrue(t2)
        let cursor = await engine.currentCursor().last_seq
        let head = await server.head
        XCTAssertEqual(cursor, head)
        await engine.stop()
    }

    func testASplitMultibyteCharacterSurvivesTheSSEParser() {
        var parser = SSEParser()
        let bytes = Data(#"data: {"title":"café"}"#.utf8) + Data("\n\n".utf8)
        // Cut inside the two-byte "é".
        let cut = bytes.firstIndex(of: 0xC3)! + 1
        XCTAssertEqual(parser.feed(bytes.subdata(in: 0..<cut)), [])
        XCTAssertEqual(parser.feed(bytes.subdata(in: cut..<bytes.count)), [#"{"title":"café"}"#])
    }

    func testSyncReadyAfterTheWaitRanOutFencesAgain() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        // The wait runs out and its pull finishes before the server
        // registers the socket.
        try await settle(2_300)
        // Reaches neither that pull nor the socket.
        _ = await server.insert("t1")
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        let live = await server.insert("t2")
        sockets.last!.deliver(live)
        try await settle(200)
        let t1 = await row(engine, "t1")
        let t2 = await row(engine, "t2")
        XCTAssertTrue(t1)
        XCTAssertTrue(t2)
        let cursor = await engine.currentCursor().last_seq
        let head = await server.head
        XCTAssertEqual(cursor, head)
        await engine.stop()
    }

    func testSyncReadyWhileTheFallbackPullIsOutPullsAgain() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        // After the fallback pull reads the log, a change commits and the
        // server registers the socket, before the pull answers.
        await server.setAfterRead { [sockets] in
            _ = await server.insert("t1")
            sockets.last!.deliver(#"{"type":"sync-ready"}"#)
            try? await Task.sleep(nanoseconds: 20_000_000)
        }
        try await settle(2_300)
        let live = await server.insert("t2")
        sockets.last!.deliver(live)
        try await settle(200)
        let t1 = await row(engine, "t1")
        let t2 = await row(engine, "t2")
        XCTAssertTrue(t1)
        XCTAssertTrue(t2)
        let cursor = await engine.currentCursor().last_seq
        let head = await server.head
        XCTAssertEqual(cursor, head)
        await engine.stop()
    }

    func testAFrameBufferedOnAClosedConnectionDoesNotApply() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        let socket = sockets.last!
        // t1 is held by the fence. The receive loop then stops on a session
        // refresh with t2 queued behind it, and the app goes away.
        let held = await server.insert("t1")
        socket.deliver(held)
        await server.gateMe()
        socket.deliver(#"{"type":"session-changed"}"#)
        let buffered = await server.insert("t2")
        socket.deliver(buffered)
        try await settle()
        await engine.enterBackground()
        await server.openMe()
        try await settle()
        let cursor = await engine.currentCursor().last_seq
        XCTAssertEqual(cursor, 0, "no frame from the closed connection moved the cursor")
        // Coming back delivers both.
        await engine.enterForeground()
        try await settle(100)
        let t1 = await row(engine, "t1")
        let t2 = await row(engine, "t2")
        XCTAssertTrue(t1)
        XCTAssertTrue(t2)
        await engine.stop()
    }

    func testAFailedConnectionPullOverlappedByASuccessfulOneReleasesTheFence() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        // The connection's pull fails after a manual pull, started later,
        // has succeeded.
        await server.setSlowFailure(nanos: 100_000_000)
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle(20)
        _ = await server.insert("t1")
        await engine.pull()
        try await settle(200)
        let live = await server.insert("t2")
        sockets.last!.deliver(live)
        try await settle(100)
        let t2 = await row(engine, "t2")
        XCTAssertTrue(t2, "live frames apply again")
        let cursor = await engine.currentCursor().last_seq
        let head = await server.head
        XCTAssertEqual(cursor, head)
        await engine.stop()
    }

    func testManyUnreadableFramesShareOneCatchUpPull() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        // All 50 arrive while the first catch-up pull is out.
        await server.setPullDelay(nanos: 100_000_000)
        let before = await server.pulls
        for i in 0..<50 { sockets.last!.deliver("{\"seq\":\(i + 1),") }
        try await settle(500)
        let pulls = await server.pulls - before
        // The first, and one more that starts after the last frame.
        XCTAssertLessThanOrEqual(pulls, 2)
        await engine.stop()
    }

    func testAPullStoppedBeforeTheLastPageReportsFailure() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        _ = await server.insert("t1")
        await server.setStuck()
        let ok = await engine.pull()
        XCTAssertFalse(ok)
        await engine.stop()
    }

    func testAPullStoppedBeforeTheLastPageKeepsTheFence() async throws {
        let server = LogServer()
        let sockets = Sockets()
        _ = await server.insert("t0")
        let engine = await makeEngine(server, sockets)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        await server.setStuck()
        let lost = await server.insert("t1")
        sockets.last!.deliver(String(lost.prefix(12)))
        try await settle()
        let live = await server.insert("t2")
        sockets.last!.deliver(live)
        try await settle()
        let t2 = await row(engine, "t2")
        XCTAssertFalse(t2, "held: the catch-up pull did not reach the last page")
        await server.setStuck(false)
        await engine.pull()
        let t1 = await row(engine, "t1")
        let t2After = await row(engine, "t2")
        XCTAssertTrue(t1)
        XCTAssertTrue(t2After)
        await engine.stop()
    }

    func testFramesDroppedByAFailedConnectionPullNeedAPullStartedAfterThem() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        try await settle()
        // The connection's pull fails after the manual pull has read the
        // log but before it answers; t1's frame arrives in between and is
        // dropped with the connection's hold.
        await server.setSlowFailure(nanos: 50_000_000)
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle(10)
        let socket = sockets.last!
        await server.setAfterRead {
            let frame = await server.insert("t1")
            socket.deliver(frame)
            try? await Task.sleep(nanoseconds: 150_000_000)
        }
        await engine.pull()
        let live = await server.insert("t2")
        socket.deliver(live)
        try await settle(200)
        let t1 = await row(engine, "t1")
        let cursor = await engine.currentCursor().last_seq
        XCTAssertTrue(t1 || cursor == 0, "the cursor never moves past a change the replica lacks")
        await engine.stop()
    }

    func testACatchUpPullThatLostTheHoldStartsAnother() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        let socket = sockets.last!
        // The catch-up pull for the first unreadable frame is slow.
        await server.setAfterRead { try? await Task.sleep(nanoseconds: 200_000_000) }
        socket.deliver(#"{"seq":1,"#)
        try await settle(20)
        // A manual pull lands first and lifts the fence; a second
        // unreadable frame arrives while the slow pull is still out.
        await engine.pull()
        socket.deliver(#"{"seq":2,"#)
        try await settle(400)
        let live = await server.insert("t1")
        socket.deliver(live)
        try await settle(100)
        let t1 = await row(engine, "t1")
        XCTAssertTrue(t1, "live frames apply again")
        await engine.stop()
    }

    func testACatchUpPullThatFailsIsNotRestartedAtOnce() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        await server.setForbidden()
        let before = await server.pulls
        sockets.last!.deliver(#"{"seq":1,"#)
        try await settle(200)
        let pulls = await server.pulls - before
        XCTAssertLessThanOrEqual(pulls, 2)
        await engine.stop()
    }

    func testACatchUpPullThatLostTheHoldAndFailedIsRetried() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets, retryBase: 0.25)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        let socket = sockets.last!
        // The catch-up pull for the first unreadable frame fails slowly.
        await server.setSlowFailure(nanos: 200_000_000)
        socket.deliver(#"{"seq":1,"#)
        try await settle(20)
        // A manual pull lands first; a second unreadable frame arrives
        // while the slow pull is still out.
        await engine.pull()
        socket.deliver(#"{"seq":2,"#)
        try await settle(800)
        let live = await server.insert("t1")
        socket.deliver(live)
        // The retry runs on a timer; under load it can land after a fixed wait.
        try await waitUntil("live frames apply again") { await row(engine, "t1") }
        await engine.stop()
    }

    func testACatchUpPullThatFailsKeepsTheErrorPolicy() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets, retryBase: 0.25)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        // 403 is not retried.
        await server.setForbidden()
        let before = await server.pulls
        sockets.last!.deliver(#"{"seq":1,"#)
        try await settle(1_000)
        let pulls = await server.pulls - before
        XCTAssertEqual(pulls, 1)
        await engine.stop()
    }

    private actor FirstOnly {
        private var used = false
        func take() -> Bool { defer { used = true }; return !used }
    }

    /// `sync-ready` can be read before the connection's wait for it is set
    /// up. The engine must not wait out the 2 s timeout for a frame that
    /// already came: the connection pull starts at once.
    func testASyncReadyReadBeforeTheWaitStartsIsNotLost() async throws {
        for attempt in 0..<40 {
            let server = LogServer()
            let sockets = Sockets()
            let engine = await makeEngine(server, sockets)
            await engine.start()
            sockets.last!.deliver(#"{"type":"sync-ready"}"#)
            let started = Date()
            var pulled = false
            // The start pull, then the connection pull.
            while Date().timeIntervalSince(started) < 1 {
                if await server.paths.filter({ $0 == "/api/sync/pull" }).count >= 2 { pulled = true; break }
                try await Task.sleep(nanoseconds: 5_000_000)
            }
            await engine.stop()
            XCTAssertTrue(pulled, "attempt \(attempt): the connection waited for a sync-ready that already came")
            if !pulled { return }
        }
    }

    func testACatchUpPullCutOffByAResetStillRetries() async throws {
        let server = LogServer()
        let sockets = Sockets()
        let engine = await makeEngine(server, sockets, retryBase: 0.25)
        await engine.start()
        sockets.last!.deliver(#"{"type":"sync-ready"}"#)
        try await settle()
        let socket = sockets.last!
        // Only the catch-up pull for the first unreadable frame is slow.
        let first = FirstOnly()
        await server.setAfterRead {
            if await first.take() { try? await Task.sleep(nanoseconds: 300_000_000) }
        }
        socket.deliver(#"{"seq":1,"#)
        try await settle(20)
        // A reset cuts the slow pull short, and a newer pull lands first.
        await engine.resetReplica()
        await engine.pull()
        // A second unreadable frame arrives before the slow pull ends.
        socket.deliver(#"{"seq":2,"#)
        try await settle(900)
        let live = await server.insert("t1")
        socket.deliver(live)
        try await settle(100)
        let t1 = await row(engine, "t1")
        XCTAssertTrue(t1, "live frames apply again")
        await engine.stop()
    }
}

