import XCTest
import PylonClient
@testable import PylonSync

/// Sign-in without a restart must re-sync EVERY entity. Parity with
/// `packages/sync/src/identity-resync.test.ts`.
///
/// The session refresh after sign-in saw a user flip with no tenant flip
/// and only updated the cached session: no wipe, no pull, and the socket
/// stayed bound to the anonymous identity. Concurrent scoped reconciles
/// also dropped every request after the first.
final class IdentityResyncTests: XCTestCase {

    /// Rows are visible only to a signed-in caller. The bearer token maps
    /// to a user id; no token means anonymous.
    actor Server {
        var changes: [ChangeEvent] = []
        var seq: Int64 = 0
        var users: [String: String] = [:] // token → user id
        var owners: [String: String] = [:] // row id → owner (nil = any signed-in user)
        var pullSinces: [Int64] = []
        var tenants: [String: String] = [:] // token → active tenant
        var meFailures = 0
        /// While set, a push answers 503.
        var pushFails = false
        /// Each push that was answered: the token it carried and its row ids.
        var pushes: [(token: String?, rows: [String])] = []
        func setPushFails(_ value: Bool) { pushFails = value }

        func addUser(token: String, userId: String) { users[token] = userId }
        func setTenant(token: String, tenantId: String) { tenants[token] = tenantId }
        func failSessionReads(_ count: Int) { meFailures = count }
        func seed(_ entity: String, _ id: String, owner: String? = nil) {
            seq += 1
            changes.append(ChangeEvent(seq: seq, entity: entity, row_id: id, kind: .insert,
                                       data: ["id": .string(id)], timestamp: ""))
            if let owner { owners[id] = owner }
        }
        func rows(_ entity: String, visibleTo user: String?) -> [ChangeEvent] {
            guard let user else { return [] }
            return changes.filter { $0.entity == entity && (owners[$0.row_id] ?? user) == user }
        }

        func handle(_ req: URLRequest) throws -> (Int, Data) {
            let path = req.url?.path ?? ""
            let auth = req.value(forHTTPHeaderField: "Authorization") ?? ""
            let token = auth.hasPrefix("Bearer ") ? String(auth.dropFirst(7)) : nil
            let user = token.flatMap { users[$0] }
            switch path {
            case "/api/auth/me":
                if meFailures > 0 {
                    meFailures -= 1
                    return (503, Data())
                }
                let tenant: Any = token.flatMap { tenants[$0] } ?? NSNull()
                let body: [String: Any] = [
                    "user_id": user ?? NSNull(), "tenant_id": tenant, "is_admin": false, "roles": [],
                ]
                return (200, try JSONSerialization.data(withJSONObject: body))
            case "/api/sync/push":
                if pushFails { return (503, Data()) }
                let parsed = try JSONDecoder().decode(PushRequest.self, from: req.httpBody ?? Data())
                pushes.append((token, parsed.changes.map(\.row_id)))
                var results: [[String: Any]] = []
                for change in parsed.changes {
                    seq += 1
                    results.append(["op_id": change.op_id ?? "", "status": "applied", "seq": seq])
                }
                let body: [String: Any] = [
                    "applied": parsed.changes.count, "errors": [], "results": results,
                    "cursor": ["last_seq": seq],
                ]
                return (200, try JSONSerialization.data(withJSONObject: body))
            case "/api/sync/pull":
                let comps = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)
                let since = Int64(comps?.queryItems?.first(where: { $0.name == "since" })?.value ?? "0") ?? 0
                pullSinces.append(since)
                let visible = changes.filter {
                    $0.seq > since && user != nil && (owners[$0.row_id] ?? user!) == user!
                }
                let resp: [String: Any] = [
                    "changes": visible.map { c -> [String: Any] in
                        ["seq": c.seq, "entity": c.entity, "row_id": c.row_id,
                         "kind": c.kind.rawValue, "timestamp": "", "data": ["id": c.row_id]]
                    },
                    "cursor": ["last_seq": seq],
                    "has_more": false,
                ]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            default:
                if path.hasPrefix("/api/entities/"), path.hasSuffix("/cursor") {
                    let entity = String(path.dropFirst("/api/entities/".count).dropLast("/cursor".count))
                    let data = rows(entity, visibleTo: user).map { ["id": $0.row_id] }
                    let resp: [String: Any] = ["data": data, "has_more": false, "next_cursor": NSNull()]
                    return (200, try JSONSerialization.data(withJSONObject: resp))
                }
                return (404, Data("{}".utf8))
            }
        }
    }

    final class SocketLog: @unchecked Sendable {
        private let lock = NSLock()
        private(set) var tokens: [String?] = []
        func record(_ token: String?) { lock.lock(); tokens.append(token); lock.unlock() }
        var count: Int { lock.lock(); defer { lock.unlock() }; return tokens.count }
    }

    final class IdleSocket: PylonWebSocket, @unchecked Sendable {
        private var continuation: AsyncThrowingStream<WSMessage, Error>.Continuation?
        func connect() async throws {}
        func send(text: String) async throws {}
        func send(binary: Data) async throws {}
        func messages() -> AsyncThrowingStream<WSMessage, Error> {
            AsyncThrowingStream { c in self.continuation = c }
        }
        func close() { continuation?.finish() }
    }

    private func makeEngine(
        _ server: Server,
        transport: SyncEngineConfig.TransportType = .poll,
        webSocketFactory: (@Sendable (URL, String?) -> PylonWebSocket)? = nil
    ) async -> (SyncEngine, PylonClient) {
        let mock = MockTransport()
        mock.setHandler { [server] req in try await server.handle(req) }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!,
            transport: transport,
            pollInterval: 60,
            reconnectBaseDelay: 0.01
        )
        let engine = await SyncEngine(config: cfg, client: client, webSocketFactory: webSocketFactory)
        return (engine, client)
    }

    func testAnonymousToSignedInPullsEveryEntity() async throws {
        let server = Server()
        await server.addUser(token: "tokU1", userId: "u1")
        await server.seed("Company", "c1")
        await server.seed("Company", "c2")
        await server.seed("Deal", "d1")
        await server.seed("Deal", "d2")
        await server.seed("Deal", "d3")
        let (engine, client) = await makeEngine(server)
        await engine.refreshResolvedSession()
        await engine.pull()
        let store = await engine.store
        XCTAssertEqual(store.list("Company").count, 0)

        // Sign in: store the token, then refresh the session.
        await client.setSession(token: "tokU1")
        await engine.notifySessionChanged()

        let userId = await engine.currentResolvedSession().userId
        XCTAssertEqual(userId, "u1")
        XCTAssertEqual(store.list("Company").count, 2)
        XCTAssertEqual(store.list("Deal").count, 3)
        let sinces = await server.pullSinces
        XCTAssertEqual(sinces.last, 0, "the sign-in re-pulls from zero")
    }

    func testUserAToUserBWipesAsRows() async throws {
        let server = Server()
        await server.addUser(token: "tokA", userId: "uA")
        await server.addUser(token: "tokB", userId: "uB")
        await server.seed("Note", "a1", owner: "uA")
        await server.seed("Note", "b1", owner: "uB")
        let (engine, client) = await makeEngine(server)
        await client.setSession(token: "tokA")
        await engine.refreshResolvedSession()
        await engine.pull()
        let store = await engine.store
        XCTAssertEqual(store.list("Note").compactMap { $0["id"]?.stringValue }, ["a1"])

        await client.setSession(token: "tokB")
        await engine.notifySessionChanged()
        XCTAssertEqual(store.list("Note").compactMap { $0["id"]?.stringValue }, ["b1"])
    }

    func testSignInReconnectsTheSocketWithTheNewToken() async throws {
        let server = Server()
        await server.addUser(token: "tokU1", userId: "u1")
        let log = SocketLog()
        let (engine, client) = await makeEngine(server, transport: .websocket) { _, token in
            log.record(token)
            return IdleSocket()
        }
        await engine.start()
        XCTAssertEqual(log.count, 1)
        XCTAssertEqual(log.tokens.first ?? nil, nil)

        await client.setSession(token: "tokU1")
        await engine.notifySessionChanged()
        try await Task.sleep(nanoseconds: 200_000_000)
        XCTAssertEqual(log.count, 2, "one new socket for the signed-in identity")
        XCTAssertEqual(log.tokens.last ?? nil, "tokU1")
        await engine.stop()
    }

    /// The flip cycles the socket, and the reconnect's `connectWs` refreshes
    /// the session while the flip's own pull is still running. It must not
    /// see a second flip and reset + re-snapshot again.
    func testSignInOnTheWebSocketTransportResetsAndSnapshotsOnce() async throws {
        let server = Server()
        await server.addUser(token: "tokU1", userId: "u1")
        await server.seed("Company", "c1")
        let (engine, client) = await makeEngine(server, transport: .websocket) { _, _ in IdleSocket() }
        await engine.start()
        let before = await server.pullSinces.count

        await client.setSession(token: "tokU1")
        await engine.notifySessionChanged()
        try await Task.sleep(nanoseconds: 300_000_000)
        let after = Array(await server.pullSinces.dropFirst(before))
        XCTAssertEqual(after.filter { $0 == 0 }.count, 1, "one from-zero snapshot per sign-in, saw \(after)")
        let store = await engine.store
        XCTAssertEqual(store.list("Company").count, 1)
        await engine.stop()
    }

    /// A pull sees the new token first: it resets, cycles the socket and
    /// reads the session. The reconnect's `connectWs` reads the session too,
    /// and must not reset and snapshot a second time.
    func testATokenFlipSeenByAPullSnapshotsOnce() async throws {
        let server = Server()
        await server.addUser(token: "tokU1", userId: "u1")
        await server.seed("Company", "c1")
        let (engine, client) = await makeEngine(server, transport: .websocket) { _, _ in IdleSocket() }
        await engine.start()
        let before = await server.pullSinces.count

        await client.setSession(token: "tokU1")
        await engine.pull()
        try await Task.sleep(nanoseconds: 300_000_000)
        let after = Array(await server.pullSinces.dropFirst(before))
        XCTAssertEqual(after.filter { $0 == 0 }.count, 1, "one from-zero snapshot per sign-in, saw \(after)")
        let user = await engine.currentResolvedSession().userId
        XCTAssertEqual(user, "u1")
        let store = await engine.store
        XCTAssertEqual(store.list("Company").count, 1)
        await engine.stop()
    }

    final class Sockets: @unchecked Sendable {
        private let lock = NSLock()
        private var all: [IdleSocket] = []
        func make() -> IdleSocket {
            let socket = IdleSocket()
            lock.lock(); all.append(socket); lock.unlock()
            return socket
        }
        var last: IdleSocket? { lock.lock(); defer { lock.unlock() }; return all.last }
    }

    /// A token flip whose session read fails leaves the reset marker in
    /// place. A later network reconnect must still read the session afresh:
    /// an org change it missed resets the replica.
    func testAPlainReconnectAfterAFailedFlipReadSeesAMissedOrgChange() async throws {
        let server = Server()
        await server.addUser(token: "tokU1", userId: "u1")
        await server.addUser(token: "tokU2", userId: "u1")
        await server.setTenant(token: "tokU1", tenantId: "org-a")
        await server.setTenant(token: "tokU2", tenantId: "org-a")
        await server.seed("Company", "c1")
        let sockets = Sockets()
        let (engine, client) = await makeEngine(server, transport: .websocket) { _, _ in sockets.make() }
        await client.setSession(token: "tokU1")
        await engine.start()
        try await Task.sleep(nanoseconds: 200_000_000)

        // A new token: the pull resets the replica. Every session read fails
        // until the org changes below.
        await server.failSessionReads(Int.max)
        await client.setSession(token: "tokU2")
        await engine.pull()
        try await Task.sleep(nanoseconds: 300_000_000)

        // The org changes server-side with no session-changed frame, then
        // the socket drops and reconnects.
        await server.setTenant(token: "tokU2", tenantId: "org-b")
        await server.failSessionReads(0)
        let before = await server.pullSinces.count
        sockets.last?.close()
        try await Task.sleep(nanoseconds: 500_000_000)
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        let after = Array(await server.pullSinces.dropFirst(before))
        XCTAssertTrue(after.contains(0), "the org change must reset and pull from zero, saw \(after)")
        await engine.stop()
    }

    /// Holds or fails chosen `/api/auth/me` requests. Request numbers start
    /// at 1 and count every session read the engine sends.
    final class MeGate: @unchecked Sendable {
        enum Step { case pass, holdAnswer, holdThenFail }
        private let lock = NSLock()
        private var count = 0
        private var steps: [Int: Step] = [:]
        private var gates: [Int: CheckedContinuation<Void, Never>] = [:]
        private var opened: Set<Int> = []
        func plan(_ n: Int, _ step: Step) { lock.lock(); steps[n] = step; lock.unlock() }
        var sent: Int { lock.lock(); defer { lock.unlock() }; return count }
        func next() -> (Int, Step) {
            lock.lock(); defer { lock.unlock() }
            count += 1
            return (count, steps[count] ?? .pass)
        }
        func wait(_ n: Int) async {
            await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
                lock.lock()
                if opened.contains(n) { lock.unlock(); c.resume(); return }
                gates[n] = c
                lock.unlock()
            }
        }
        func open(_ n: Int) {
            lock.lock()
            opened.insert(n)
            let c = gates.removeValue(forKey: n)
            lock.unlock()
            c?.resume()
        }
    }

    /// Persistence whose next `saveIdentity` waits for `release()`, so a
    /// test can run a second session refresh while the first one is
    /// suspended in the middle of applying its answer.
    final class IdentityGate: SyncPersistence, @unchecked Sendable {
        private let lock = NSLock()
        private var armed = false
        private var waiting: CheckedContinuation<Void, Never>?
        private(set) var holding = false
        func arm() { lock.lock(); armed = true; lock.unlock() }
        var isHolding: Bool { lock.lock(); defer { lock.unlock() }; return holding }
        func release() {
            lock.lock(); let c = waiting; waiting = nil; holding = false; lock.unlock()
            c?.resume()
        }
        func saveIdentity(_ userId: String?) async throws {
            lock.lock()
            let hold = armed
            armed = false
            lock.unlock()
            guard hold else { return }
            await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
                lock.lock(); waiting = c; holding = true; lock.unlock()
            }
        }
        func loadAllRows() async throws -> [String: [Row]] { [:] }
        func loadCursor() async throws -> SyncCursor? { nil }
        func saveCursor(_ cursor: SyncCursor) async throws {}
        func persist(_ change: ChangeEvent) async throws {}
        func clearRows() async throws {}
        func saveAll(_ mutations: [PendingMutation]) async throws {}
        func loadAll() async throws -> [PendingMutation] { [] }
    }

    private func makeGatedEngine(
        _ server: Server,
        gate: MeGate,
        transport: SyncEngineConfig.TransportType = .poll,
        persistence: SyncPersistence? = nil,
        webSocketFactory: (@Sendable (URL, String?) -> PylonWebSocket)? = nil
    ) async -> (SyncEngine, PylonClient) {
        let mock = MockTransport()
        mock.setHandler { [server, gate] req in
            guard req.url?.path == "/api/auth/me" else { return try await server.handle(req) }
            let (n, step) = gate.next()
            switch step {
            case .pass:
                return try await server.handle(req)
            case .holdAnswer:
                let answer = try await server.handle(req)
                await gate.wait(n)
                return answer
            case .holdThenFail:
                await gate.wait(n)
                return (503, Data())
            }
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!,
            transport: transport,
            pollInterval: 60,
            reconnectBaseDelay: 0.01
        )
        let engine = await SyncEngine(
            config: cfg, client: client, persistence: persistence, webSocketFactory: webSocketFactory)
        return (engine, client)
    }

    /// An org A read lands after the switch to org B was sent, and the org
    /// B read fails. The switch is still owed, so `syncNow` reads again.
    /// TS: "an org switch whose read fails after an older read landed is
    /// read again".
    func testAnOrgSwitchWhoseReadFailsAfterAnOlderReadLandedIsReadAgain() async throws {
        let server = Server()
        await server.addUser(token: "tok", userId: "u1")
        await server.setTenant(token: "tok", tenantId: "org-a")
        let gate = MeGate()
        let (engine, client) = await makeGatedEngine(server, gate: gate)
        await client.setSession(token: "tok")
        await engine.start()
        try await Task.sleep(nanoseconds: 100_000_000)
        let base = gate.sent

        gate.plan(base + 1, .holdAnswer)
        gate.plan(base + 2, .holdThenFail)
        let older = Task { await engine.refreshResolvedSession() }
        while gate.sent < base + 1 { try await Task.sleep(nanoseconds: 1_000_000) }
        await server.setTenant(token: "tok", tenantId: "org-b")
        let switched = Task { await engine.notifySessionChanged() }
        while gate.sent < base + 2 { try await Task.sleep(nanoseconds: 1_000_000) }

        gate.open(base + 1)
        await older.value
        gate.open(base + 2)
        await switched.value

        _ = await engine.syncNow()
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        await engine.stop()
    }

    /// A refresh suspended while it applies an org A answer must not finish
    /// after a newer org B answer and switch the engine back to org A.
    func testAnAnswerSuspendedMidApplyDoesNotOverwriteANewerOne() async throws {
        let server = Server()
        await server.addUser(token: "tok", userId: "u1")
        await server.setTenant(token: "tok", tenantId: "org-a")
        let persistence = IdentityGate()
        let gate = MeGate()
        let (engine, client) = await makeGatedEngine(server, gate: gate, persistence: persistence)
        await client.setSession(token: "tok")
        await engine.start()
        try await Task.sleep(nanoseconds: 100_000_000)

        // An org C answer stops while it saves the replica's owner (an
        // answer for the session already saved saves nothing).
        await server.setTenant(token: "tok", tenantId: "org-c")
        persistence.arm()
        let older = Task { await engine.refreshResolvedSession() }
        while !persistence.isHolding { try await Task.sleep(nanoseconds: 1_000_000) }

        await server.setTenant(token: "tok", tenantId: "org-b")
        let newer = Task { await engine.notifySessionChanged() }
        try await Task.sleep(nanoseconds: 100_000_000)
        persistence.release()
        await older.value
        await newer.value
        try await Task.sleep(nanoseconds: 100_000_000)

        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        await engine.stop()
    }

    /// An account switch reported with `notifySessionChanged` records the
    /// new token before it saves the new owner. A push in between must not
    /// send the previous user's write with the new user's token.
    func testAPushDuringAnAccountSwitchDoesNotSendThePreviousUsersWrite() async throws {
        let server = Server()
        await server.addUser(token: "tok-u1", userId: "u1")
        await server.addUser(token: "tok-u2", userId: "u2")
        let persistence = IdentityGate()
        let gate = MeGate()
        let (engine, client) = await makeGatedEngine(server, gate: gate, persistence: persistence)
        await client.setSession(token: "tok-u1")
        await engine.start()
        try await Task.sleep(nanoseconds: 100_000_000)

        // u1's write cannot be pushed yet.
        await server.setPushFails(true)
        let id = try await engine.insert("Note", ["title": .string("u1's note")])
        try await Task.sleep(nanoseconds: 100_000_000)

        // u2 signs in. The switch stops while it saves the replica's owner.
        await client.setSession(token: "tok-u2")
        persistence.arm()
        let switching = Task { await engine.notifySessionChanged() }
        let deadline = Date().addingTimeInterval(5)
        while !persistence.isHolding {
            guard Date() < deadline else { return XCTFail("the switch never saved the owner") }
            try await Task.sleep(nanoseconds: 1_000_000)
        }
        await server.setPushFails(false)
        await engine.push()
        persistence.release()
        await switching.value
        try await Task.sleep(nanoseconds: 100_000_000)

        let sentAsU2 = await server.pushes.filter { $0.token == "tok-u2" }.flatMap(\.rows)
        XCTAssertFalse(sentAsU2.contains(id), "u1's write went out with u2's token")
        await engine.stop()
    }

    /// A sign-in whose session read fails, with no queued writes, is read
    /// again with backoff. Before, only a push of held writes retried it.
    func testAFailedSignInReadIsRetriedWithNoQueuedWrites() async throws {
        let server = Server()
        await server.addUser(token: "tokU1", userId: "u1")
        await server.addUser(token: "tokU2", userId: "u2")
        let gate = MeGate()
        let sockets = Sockets()
        let (engine, client) = await makeGatedEngine(
            server, gate: gate, transport: .websocket) { _, _ in sockets.make() }
        await client.setSession(token: "tokU1")
        await engine.start()
        try await Task.sleep(nanoseconds: 200_000_000)

        await server.failSessionReads(1)
        await client.setSession(token: "tokU2")
        await engine.pull()
        // The first retry runs about 1 s after the failed read.
        try await Task.sleep(nanoseconds: 1_600_000_000)
        let user = await engine.currentResolvedSession().userId
        XCTAssertEqual(user, "u2")
        await engine.stop()
    }

    func testConcurrentScopedReconcilesFetchEveryEntity() async throws {
        let server = Server()
        await server.addUser(token: "tokU1", userId: "u1")
        let (engine, client) = await makeEngine(server)
        await client.setSession(token: "tokU1")
        await engine.refreshResolvedSession()
        await engine.pull()
        await server.seed("Company", "c1")
        await server.seed("Deal", "d1")
        await server.seed("Deal", "d2")

        async let a: Void = engine.reconcile(["Company"])
        async let b: Void = engine.reconcile(["Deal"])
        _ = await (a, b)

        let store = await engine.store
        XCTAssertEqual(store.list("Company").count, 1)
        XCTAssertEqual(store.list("Deal").count, 2)
    }
}
