import XCTest
import PylonClient
@testable import PylonSync

/// A tenant change keeps the queued writes: the previous tenant's are held
/// (they go after a switch back) and the new tenant's are sent. No write
/// reaches another tenant than the one it was made in. A retry that
/// `stop()` cancels applies nothing.
final class TenantResetWritesTests: XCTestCase {
    typealias Server = SyncEngineParityP1Tests.Server
    typealias GatedPersistence = IdentityResetSafetyTests.GatedPersistence

    /// Token storage whose next token read after `blockNextRead()` waits
    /// for `release()` (at most 5 s).
    final class BlockingTokenStorage: PylonStorage, @unchecked Sendable {
        private let lock = NSLock()
        private var map: [String: String] = [:]
        private var armed = false
        private var _blocked = false
        private let gate = DispatchSemaphore(value: 0)
        func blockNextRead() { lock.lock(); armed = true; lock.unlock() }
        var blocked: Bool { lock.lock(); defer { lock.unlock() }; return _blocked }
        func release() { gate.signal() }
        func get(_ key: String) -> String? {
            lock.lock()
            let wait = armed && key.hasSuffix("token")
            if wait { armed = false; _blocked = true }
            lock.unlock()
            if wait { _ = gate.wait(timeout: .now() + 5) }
            lock.lock(); defer { lock.unlock() }
            return map[key]
        }
        func set(_ key: String, value: String) { lock.lock(); map[key] = value; lock.unlock() }
        func remove(_ key: String) { lock.lock(); map.removeValue(forKey: key); lock.unlock() }
    }

    private func makeEngine(
        _ server: Server,
        persistence: SyncPersistence? = nil,
        storage: PylonStorage = MemoryStorage(),
        meFailures: Locked<Int>? = nil,
        onMe: Locked<(@Sendable () -> Void)?>? = nil
    ) async -> SyncEngine {
        let mock = MockTransport()
        mock.setHandler { [server] req in
            if req.url?.path == "/api/auth/me" {
                if let meFailures, meFailures.take() { return (503, Data()) }
                let answer = try await server.handle(req)
                onMe?.swap(nil)?()
                return answer
            }
            return try await server.handle(req)
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: storage,
            transport: mock
        )
        await client.setSession(token: "tok1")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        let engine = await SyncEngine(config: cfg, client: client, persistence: persistence)
        await engine.refreshResolvedSession()
        await engine.pull()
        return engine
    }

    /// A value behind a lock, for the transport handler.
    final class Locked<T>: @unchecked Sendable {
        private let lock = NSLock()
        private var value: T
        init(_ value: T) { self.value = value }
        func swap(_ next: T) -> T { lock.lock(); defer { lock.unlock() }; let v = value; value = next; return v }
    }

    private func gatedPersistence() throws -> (GatedPersistence, String) {
        let path = NSTemporaryDirectory() + "pylon_tenant_reset_\(UUID().uuidString).db"
        return (try GatedPersistence(path: path), path)
    }

    func testAPushDuringATenantResetSendsNoWriteOfThePreviousTenant() async throws {
        let (persistence, path) = try gatedPersistence()
        defer { try? FileManager.default.removeItem(atPath: path) }
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let engine = await makeEngine(server, persistence: persistence)
        await server.primePush([503])
        let id = try await engine.insert("Note", ["title": .string("for org a")])

        // The server moves the session to org B. The reset waits in clearRows
        // while a push runs.
        await server.setMe(userId: "u1", tenantId: "org-b")
        persistence.arm()
        let reset = Task { await engine.notifySessionChanged() }
        while !persistence.started() { try await Task.sleep(nanoseconds: 1_000_000) }
        await engine.push()
        persistence.release()
        await reset.value
        try await Task.sleep(nanoseconds: 200_000_000)

        let sent = await server.rows["Note"]?[id]
        XCTAssertNil(sent, "a write made for org A must not reach org B")
        let queued = await engine.mutations.pending().contains { $0.change.row_id == id }
        XCTAssertTrue(queued, "org A's write is held, not dropped")

        await server.setMe(userId: "u1", tenantId: "org-a")
        await engine.notifySessionChanged()
        await engine.push()
        let sentInA = await server.rows["Note"]?[id]
        XCTAssertNotNil(sentInA, "the write goes after a switch back to org A")
    }

    func testAWriteMadeForTheNewTenantDuringTheResetIsKept() async throws {
        let (persistence, path) = try gatedPersistence()
        defer { try? FileManager.default.removeItem(atPath: path) }
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let engine = await makeEngine(server, persistence: persistence)

        await server.setMe(userId: "u1", tenantId: "org-b")
        persistence.arm()
        let reset = Task { await engine.notifySessionChanged() }
        while !persistence.started() { try await Task.sleep(nanoseconds: 1_000_000) }
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b", "the app is shown org B while the reset runs")
        // A write for org B while the reset runs. It waits for the reset
        // (its caller too). The server is unavailable for the first push
        // that sends it.
        await server.primePush([503])
        let write = Task { try await engine.insert("Note", ["title": .string("for org b")]) }
        while await engine.mutations.all().isEmpty { try await Task.sleep(nanoseconds: 1_000_000) }
        persistence.release()
        await reset.value
        let id = try await write.value
        try await Task.sleep(nanoseconds: 200_000_000)

        let queued = await engine.mutations.pending().contains { $0.change.row_id == id }
        let sentAlready = await server.rows["Note"]?[id] != nil
        XCTAssertTrue(queued || sentAlready, "the reset must not drop the write made for org B")
        await engine.push()
        let sent = await server.rows["Note"]?[id]
        XCTAssertNotNil(sent, "the write made for org B reaches org B")
    }

    /// The token read blocks a cooperative thread, and `stop()` needs
    /// another one: skipped when the pool has one thread.
    func testStopCancelsARetryWhileItReadsTheToken() async throws {
        try XCTSkipIf(
            ProcessInfo.processInfo.environment["LIBDISPATCH_COOPERATIVE_POOL_STRICT"] == "1",
            "needs a second cooperative thread")
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let storage = BlockingTokenStorage()
        let meFailures = Locked(0)
        let onMe = Locked<(@Sendable () -> Void)?>(nil)
        let engine = await makeEngine(
            server, storage: storage, meFailures: meFailures, onMe: onMe)
        await engine.start()

        // A switch to org B whose read fails schedules a retry after 1 s.
        await server.setMe(userId: "u1", tenantId: "org-b")
        _ = meFailures.swap(1)
        await engine.notifySessionChanged()
        // The retry's answer arrives; its next token read waits.
        _ = onMe.swap({ storage.blockNextRead() })
        let deadline = Date().addingTimeInterval(5)
        while !storage.blocked {
            guard Date() < deadline else { return XCTFail("the retry never read the token") }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        await engine.stop()
        storage.release()
        try await Task.sleep(nanoseconds: 300_000_000)

        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-a", "a cancelled retry applies nothing")
    }
}

private extension TenantResetWritesTests.Locked where T == Int {
    /// Takes one unit when the value is above zero.
    func take() -> Bool {
        let v = swap(0)
        if v > 0 { _ = swap(v - 1); return true }
        return false
    }
}
