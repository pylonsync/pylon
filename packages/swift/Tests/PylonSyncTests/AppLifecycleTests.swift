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
        private var continuation: AsyncThrowingStream<WSMessage, Error>.Continuation?
        private var closed = false
        var isClosed: Bool { lock.lock(); defer { lock.unlock() }; return closed }
        func connect() async throws {}
        func send(text: String) async throws {}
        func send(binary: Data) async throws {}
        func messages() -> AsyncThrowingStream<WSMessage, Error> {
            AsyncThrowingStream { c in
                self.lock.lock()
                self.continuation = c
                let alreadyClosed = self.closed
                self.lock.unlock()
                if alreadyClosed { c.finish() }
            }
        }
        func close() {
            lock.lock()
            closed = true
            let c = continuation
            lock.unlock()
            c?.finish()
        }
    }

    private func makeEngine(
        _ server: Server,
        _ sockets: Sockets,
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
        return await SyncEngine(config: cfg, client: client, persistence: persistence) { _, _ in
            let socket = Socket()
            sockets.add(socket)
            return socket
        }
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
        let saved = try await persistence.inner.loadCursor()?.last_seq ?? 0
        persistence.failNextBatch = true
        await engine.handleTextFrame(#"{"seq":5,"entity":"Todo","row_id":"t5","kind":"insert","data":{"id":"t5"}}"#)
        await engine.waitForPersistIdle()
        await engine.enterBackground()
        let after = try await persistence.inner.loadCursor()?.last_seq ?? 0
        XCTAssertEqual(after, saved, "the row did not reach disk, so the cursor stays")
        await engine.stop()
    }
}