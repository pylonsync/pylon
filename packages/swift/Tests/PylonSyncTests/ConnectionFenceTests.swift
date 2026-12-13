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

        func handle(_ req: URLRequest) throws -> (Int, Data) {
            switch req.url?.path ?? "" {
            case "/api/sync/pull":
                if failNextPull {
                    failNextPull = false
                    return (503, Data(#"{"error":{"code":"SYNC_LOG_UNAVAILABLE","message":"retry"}}"#.utf8))
                }
                let items = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)?.queryItems
                let since = Int(items?.first(where: { $0.name == "since" })?.value ?? "0") ?? 0
                let body: [String: Any] = [
                    "changes": Array(log.dropFirst(since)),
                    "cursor": ["last_seq": log.count], "has_more": false,
                ]
                return (200, try JSONSerialization.data(withJSONObject: body))
            default:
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
    }

    final class Sockets: @unchecked Sendable {
        private let lock = NSLock()
        private var opened: [Socket] = []
        var last: Socket? { lock.lock(); defer { lock.unlock() }; return opened.last }
        func add(_ s: Socket) { lock.lock(); opened.append(s); lock.unlock() }
    }

    private func makeEngine(_ server: LogServer, _ sockets: Sockets) async -> SyncEngine {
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
            reconnectBaseDelay: 60,
            followsAppLifecycle: false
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
}
