import XCTest
import PylonClient
@testable import PylonSync

/// A server that does not use a sync relay for the app answers
/// `GET /api/sync/relay-token` with 404. An engine with `relay: true` then
/// syncs over the server's own socket for the rest of its life; any other
/// failure is retried against the relay. Parity with TS
/// `packages/sync/src/relay-fallback.test.ts`.
final class RelayFallbackTests: XCTestCase {

    private final class Counter: @unchecked Sendable {
        var calls = 0
    }

    private func makeEngine(status: Int, counter: Counter) async -> SyncEngine {
        let transport = MockTransport { req in
            if req.url?.path == "/api/sync/relay-token" {
                counter.calls += 1
                if status == 200 {
                    let body: [String: Any] = [
                        "token": "blob", "url": "wss://relay.invalid/sync/ws?app=a", "exp": 0,
                    ]
                    return (200, try JSONSerialization.data(withJSONObject: body))
                }
                return (status, Data("{}".utf8))
            }
            return (404, Data("{}".utf8))
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: transport
        )
        var cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        cfg.relay = true
        return await SyncEngine(config: cfg, client: client)
    }

    func testA404SelectsTheServerSocketForGood() async {
        let counter = Counter()
        let engine = await makeEngine(status: 404, counter: counter)
        var target = await engine.fetchRelayTarget()
        XCTAssertEqual(target, .origin)
        target = await engine.fetchRelayTarget()
        XCTAssertEqual(target, .origin)
        XCTAssertEqual(counter.calls, 1)
    }

    func testOtherFailuresRetryTheRelay() async {
        for status in [401, 500, 503] {
            let counter = Counter()
            let engine = await makeEngine(status: status, counter: counter)
            var target = await engine.fetchRelayTarget()
            XCTAssertEqual(target, .retry)
            target = await engine.fetchRelayTarget()
            XCTAssertEqual(target, .retry)
            XCTAssertEqual(counter.calls, 2, "status \(status)")
        }
    }

    func testTheServerSocketIsOnTheBaseURLOrigin() {
        XCTAssertEqual(
            SyncEngine.sameOriginWsURL(URL(string: "https://app.example.com/some/path")!),
            URL(string: "wss://app.example.com/api/sync/ws")!)
        XCTAssertEqual(
            SyncEngine.sameOriginWsURL(URL(string: "http://localhost:4321")!),
            URL(string: "ws://localhost:4321/api/sync/ws")!)
        XCTAssertEqual(
            SyncEngine.sameOriginWsURL(URL(string: "http://[::1]:8080/app?x=1#y")!),
            URL(string: "ws://[::1]:8080/api/sync/ws")!)
    }

    private final class Gate: @unchecked Sendable {
        private let lock = NSLock()
        private var asked = false
        private var released = false
        var wasAsked: Bool { lock.lock(); defer { lock.unlock() }; return asked }
        func ask() { lock.lock(); asked = true; lock.unlock() }
        func release() { lock.lock(); released = true; lock.unlock() }
        func waitForRelease() async {
            while !{ lock.lock(); defer { lock.unlock() }; return released }() {
                try? await Task.sleep(nanoseconds: 5_000_000)
            }
        }
    }

    private final class IdleSocket: PylonWebSocket, @unchecked Sendable {
        func connect() async throws {}
        func send(text: String) async throws {}
        func send(binary: Data) async throws {}
        func messages() -> AsyncThrowingStream<WSMessage, Error> { AsyncThrowingStream { _ in } }
        func close() {}
    }

    /// An engine stopped while the relay-token request is out opens no
    /// socket when the server then answers 404.
    func testAStoppedEngineOpensNoSocketAfterTheTokenRequest() async throws {
        let gate = Gate()
        let opened = Counter()
        let transport = MockTransport { req in
            if req.url?.path == "/api/sync/relay-token" {
                gate.ask()
                await gate.waitForRelease()
                return (404, Data("{}".utf8))
            }
            return (404, Data("{}".utf8))
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: transport
        )
        var cfg = SyncEngineConfig(baseURL: URL(string: "http://test.invalid")!, transport: .websocket)
        cfg.relay = true
        let engine = await SyncEngine(config: cfg, client: client) { _, _ in
            opened.calls += 1
            return IdleSocket()
        }
        let started = Task { await engine.start() }
        while !gate.wasAsked {
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        await engine.stop()
        gate.release()
        await started.value
        XCTAssertEqual(opened.calls, 0)
        let connected = await engine.connected
        XCTAssertFalse(connected)
    }

    func testAMintedTokenSelectsTheRelay() async {
        let engine = await makeEngine(status: 200, counter: Counter())
        let target = await engine.fetchRelayTarget()
        XCTAssertEqual(
            target,
            .relay(url: URL(string: "wss://relay.invalid/sync/ws?app=a&since=0")!, blob: "blob"))
    }
}
