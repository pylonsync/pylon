import XCTest
import PylonClient
@testable import PylonSync

/// A session read must describe the token that is current when it is
/// applied, and a read retried after a failure must not reset a replica
/// that a pull already rebuilt. No other session change may skip a reset
/// it needs. Parity with the last two tests in
/// `packages/sync/src/session-late-tab.test.ts` and with
/// `packages/sync/src/session-reset-marker.test.ts`.
final class SessionStaleTokenTests: XCTestCase {
    typealias Server = SyncEngineParityP1Tests.Server

    /// Changes what the transport does for the next requests.
    final class Faults: @unchecked Sendable {
        private let lock = NSLock()
        private var _meFailures = 0
        private var _failPulls = false
        private var _onMe: (@Sendable () async -> Void)?
        private var _beforeMe: (@Sendable () async -> Void)?
        private var _beforePull: (@Sendable () async -> Void)?
        private var _meCount = 0
        func locked<T>(_ body: () -> T) -> T { lock.lock(); defer { lock.unlock() }; return body() }
        var meFailures: Int {
            get { locked { _meFailures } }
            set { locked { _meFailures = newValue } }
        }
        var failPulls: Bool {
            get { locked { _failPulls } }
            set { locked { _failPulls = newValue } }
        }
        /// Runs once, after the next /api/auth/me answer is read and before
        /// it is returned.
        var onMe: (@Sendable () async -> Void)? {
            get { locked { _onMe } }
            set { locked { _onMe = newValue } }
        }
        /// Runs once, before the next /api/auth/me request is answered.
        var beforeMe: (@Sendable () async -> Void)? {
            get { locked { _beforeMe } }
            set { locked { _beforeMe = newValue } }
        }
        /// Runs once, before the next pull is answered.
        var beforePull: (@Sendable () async -> Void)? {
            get { locked { _beforePull } }
            set { locked { _beforePull = newValue } }
        }
        /// /api/auth/me requests seen.
        var meCount: Int {
            get { locked { _meCount } }
            set { locked { _meCount = newValue } }
        }
    }

    private func makeEngine(_ server: Server, _ faults: Faults) async -> (SyncEngine, PylonClient) {
        let mock = MockTransport()
        mock.setHandler { [server, faults] req in
            let path = req.url?.path ?? ""
            if path == "/api/auth/me" {
                faults.meCount += 1
                if let hook = faults.beforeMe {
                    faults.beforeMe = nil
                    await hook()
                }
                if faults.meFailures > 0 {
                    faults.meFailures -= 1
                    return (503, Data())
                }
                let answer = try await server.handle(req)
                if let hook = faults.onMe {
                    faults.onMe = nil
                    await hook()
                }
                return answer
            }
            if path == "/api/sync/pull", let hook = faults.beforePull {
                faults.beforePull = nil
                await hook()
            }
            if path == "/api/sync/pull" && faults.failPulls { return (503, Data()) }
            return try await server.handle(req)
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        let engine = await SyncEngine(config: cfg, client: client, persistence: nil)
        await engine.refreshResolvedSession()
        await engine.pull()
        return (engine, client)
    }

    func testASessionAnswerForATokenThatChangedSinceIsNotApplied() async throws {
        let server = Server()
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)

        // Sign in as A; while A's answer is in flight, sign in as B.
        await server.setMe(userId: "ua", tenantId: nil)
        await client.setSession(token: "tokA")
        faults.onMe = { [server, client] in
            await server.setMe(userId: "ub", tenantId: nil)
            await client.setSession(token: "tokB")
        }
        await engine.refreshResolvedSession()
        await engine.pull()
        try await Task.sleep(nanoseconds: 200_000_000)
        let user = await engine.currentResolvedSession().userId
        XCTAssertEqual(user, "ub")
    }

    func testARetriedSessionReadRebuildsTheReplicaAgain() async throws {
        let server = Server()
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)

        // A new sign-in: the pull sees the token change and rebuilds the
        // replica, but its session read fails.
        await server.setMe(userId: "u2", tenantId: nil)
        await server.seed(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert,
                                      data: ["title": .string("kept")], timestamp: ""))
        faults.meFailures = 1
        await client.setSession(token: "tok2")
        await engine.pull()
        try await Task.sleep(nanoseconds: 200_000_000)
        XCTAssertEqual(faults.meFailures, 0)
        var row = await engine.store.get("Note", id: "n1")
        XCTAssertNotNil(row)

        // Nothing says whose rows the rebuild holds, so the retried read
        // resets the replica. Pulls fail: only that reset empties it.
        faults.failPulls = true
        await engine.retrySessionRead()
        let user = await engine.currentResolvedSession().userId
        XCTAssertEqual(user, "u2")
        row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "the retried read resets the rebuilt replica")
        // The next pull fills it again.
        faults.failPulls = false
        await engine.pull()
        row = await engine.store.get("Note", id: "n1")
        XCTAssertNotNil(row)
    }

    /// Parity with "an automatic retry after an org switch nobody reported
    /// resets the replica".
    func testARetryAfterAnOrgSwitchNobodyReportedResetsTheReplica() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)
        try await rebuildAfterAFailedRead(server, faults, engine, client, token: "tok2")

        // The server moves the session to org B. Nothing reports it.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.failPulls = true
        await engine.retrySessionRead()
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "org A's row must not stay after the switch to org B")
    }

    /// Parity with "a token-flip pull's own read that answers after a
    /// reported org switch resets the replica".
    func testAFlipReadThatAnswersAfterAReportedOrgSwitchResetsTheReplica() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)

        // A new token. Before the pull's read is answered, the server moves
        // to org B and the app reports it; that report's read is held.
        let gate = Gate()
        faults.beforeMe = { [server, faults, engine, gate] in
            // The pull rebuilds the replica with org A's row first. Later
            // pulls fail, so only a reset removes it.
            while await engine.store.get("Note", id: "n1") == nil {
                try? await Task.sleep(nanoseconds: 5_000_000)
            }
            faults.failPulls = true
            await server.setMe(userId: "u1", tenantId: "org-b")
            faults.beforeMe = { await gate.wait() }
            Task { await engine.notifySessionChanged() }
            while faults.meCount < 3 { try? await Task.sleep(nanoseconds: 5_000_000) }
        }
        await client.setSession(token: "tok2")
        await engine.pull()
        // The pull's read answers org B while the report's read waits.
        for _ in 0..<200 where await engine.currentResolvedSession().tenantId != "org-b" {
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        try await Task.sleep(nanoseconds: 100_000_000)
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "the rebuild may hold org A's rows, so the answer resets it")
        await gate.open()
    }

    /// Loads row n1, then signs in with a new token whose session read
    /// fails, so the pull rebuilds the replica and records the token.
    private func rebuildAfterAFailedRead(
        _ server: Server, _ faults: Faults, _ engine: SyncEngine, _ client: PylonClient, token: String?
    ) async throws {
        faults.meFailures = 1
        if let token { await client.setSession(token: token) } else { await client.clearSession() }
        await engine.pull()
        try await Task.sleep(nanoseconds: 200_000_000)
        XCTAssertEqual(faults.meFailures, 0)
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNotNil(row)
    }

    private func seedNote(_ server: Server) async {
        await server.seed(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert,
                                      data: ["title": .string("org a")], timestamp: ""))
    }

    func testAnOrgSwitchAfterAFailedSessionReadStillResetsTheReplica() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)
        try await rebuildAfterAFailedRead(server, faults, engine, client, token: "tok2")

        // The user switches to org B with the same token. Pulls fail, so
        // only the reset can remove org A's row.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.failPulls = true
        await engine.notifySessionChanged()
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "org A's row must not stay after the switch to org B")
    }

    func testASignOutAfterALaterSignInStillResetsTheReplica() async throws {
        let server = Server()
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)

        // Sign-out: the pull rebuilds the replica and its session read fails.
        await server.setAnonymous()
        try await rebuildAfterAFailedRead(server, faults, engine, client, token: nil)

        // Another user signs in, then signs out.
        await server.setMe(userId: "u2", tenantId: nil)
        await client.setSession(token: "tok3")
        await engine.notifySessionChanged()
        await server.setAnonymous()
        await client.clearSession()
        faults.failPulls = true
        await engine.notifySessionChanged()
        let user = await engine.currentResolvedSession().userId
        XCTAssertNil(user)
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "u2's rows must not stay after the sign-out")
    }

    func testARetryAfterAFailedOrgSwitchReadStillResetsTheReplica() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)
        try await rebuildAfterAFailedRead(server, faults, engine, client, token: "tok2")

        // The org switch read fails too. The identity retry reads it again.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.meFailures = 1
        await engine.notifySessionChanged()
        XCTAssertEqual(faults.meFailures, 0)
        faults.failPulls = true
        await engine.retrySessionRead()
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "org A's row must not stay after the switch to org B")
    }

    func testARetryInFlightDuringAFailedOrgSwitchStillResetsTheReplica() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)
        try await rebuildAfterAFailedRead(server, faults, engine, client, token: "tok2")

        // The user switches to org B while a retry is in flight. The switch's
        // own read fails before the retry's answer is applied.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.onMe = { [faults, engine] in
            faults.meFailures = 1
            await engine.notifySessionChanged()
        }
        faults.failPulls = true
        await engine.retrySessionRead()
        XCTAssertEqual(faults.meFailures, 0)
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "org A's row must not stay after the switch to org B")
    }

    func testASessionAnswerOvertakenByAnOrgSwitchIsDropped() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)

        // A new token: the pull's session read answers org A, and before that
        // answer is applied the user switches to org B.
        faults.onMe = { [server, engine] in
            await server.setMe(userId: "u1", tenantId: "org-b")
            await engine.notifySessionChanged()
        }
        await client.setSession(token: "tok2")
        await engine.pull()
        try await Task.sleep(nanoseconds: 300_000_000)
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b", "the org A answer must not undo the switch")
    }

    // MARK: - Session lock and identity retry

    actor Gate {
        private var open_ = false
        private var waiters: [CheckedContinuation<Void, Never>] = []
        func wait() async {
            if open_ { return }
            await withCheckedContinuation { waiters.append($0) }
        }
        func open() {
            open_ = true
            for w in waiters { w.resume() }
            waiters = []
        }
    }

    func testAnAnswerWhoseTokenChangedWhileItWaitedForTheLockIsNotApplied() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        await seedNote(server)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)

        // An org switch holds the session lock while its pull waits.
        let gate = Gate()
        faults.beforePull = { await gate.wait() }
        await server.setMe(userId: "u1", tenantId: "org-b")
        let switching = Task { await engine.notifySessionChanged() }
        try await Task.sleep(nanoseconds: 100_000_000)
        // A read for the same token is answered and waits for the lock.
        let waiting = Task { await engine.refreshResolvedSession() }
        try await Task.sleep(nanoseconds: 100_000_000)
        // Another user signs in before that answer is applied.
        await server.setMe(userId: "u2", tenantId: nil)
        await client.setSession(token: "tok-u2")
        await gate.open()
        await switching.value
        await waiting.value
        let user = await engine.currentResolvedSession().userId
        XCTAssertEqual(user, "u2", "an answer for the previous token must not be applied")
    }

    func testAStoppedEngineMakesNoIdentityRetry() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let faults = Faults()
        let (engine, _) = await makeEngine(server, faults)
        await engine.start()
        // A reported change whose read fails schedules a retry after 1 s.
        faults.meFailures = 1
        await engine.notifySessionChanged()
        let before = faults.meCount
        await engine.stop()
        try await Task.sleep(nanoseconds: 1_400_000_000)
        XCTAssertEqual(faults.meCount, before, "a stopped engine must not read the session")
    }

    func testTheRetryBackoffStartsAgainAfterAnAnsweredOrgSwitch() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let faults = Faults()
        let (engine, _) = await makeEngine(server, faults)
        await engine.start()

        // A switch to org B: its read fails, and the retry after 1 s answers.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.meFailures = 1
        await engine.notifySessionChanged()
        try await Task.sleep(nanoseconds: 1_400_000_000)
        var tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")

        // A switch back to org A fails the same way. Its retry waits 1 s
        // again, not 2 s.
        await server.setMe(userId: "u1", tenantId: "org-a")
        faults.meFailures = 1
        await engine.notifySessionChanged()
        try await Task.sleep(nanoseconds: 1_400_000_000)
        tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-a")
    }

    // MARK: - Replica generation and the flip read's token

    /// Parity with "a token-flip pull's read that answers after a later
    /// rebuild resets the replica".
    func testAFlipReadThatAnswersAfterALaterRebuildResetsTheReplica() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: nil)
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)

        // Sign-out: the pull rebuilds the replica, and its read answers
        // signed out but is held.
        let gate = Gate()
        await server.setAnonymous()
        faults.onMe = { await gate.wait() }
        await client.clearSession()
        await engine.pull()
        while faults.meCount < 2 { try await Task.sleep(nanoseconds: 5_000_000) }

        // Another user signs in: the pull rebuilds the replica with their
        // row, and its read fails.
        await server.setMe(userId: "u2", tenantId: nil)
        await seedNote(server)
        faults.meFailures = 1
        await client.setSession(token: "tok-u2")
        await engine.pull()
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(faults.meFailures, 0)
        var row = await engine.store.get("Note", id: "n1")
        XCTAssertNotNil(row)

        // They sign out before the first read answers. That answer matches
        // the token again, but the replica holds the second user's row.
        await server.setAnonymous()
        await client.clearSession()
        faults.failPulls = true
        await gate.open()
        try await Task.sleep(nanoseconds: 300_000_000)
        let user = await engine.currentResolvedSession().userId
        XCTAssertNil(user)
        row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "u2's row must not stay after the sign-out")
    }

    /// Parity with "a retried read after a token-flip rebuild keeps the
    /// writes queued since".
    /// TS: "a write queued after a token-flip rebuild is not sent to a
    /// tenant nobody vouched for".
    func testAWriteQueuedAfterATokenFlipRebuildIsNotSentToATenantNobodyVouchedFor() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)
        await engine.start()

        // A new token, still for org A: the pull rebuilds the replica, and
        // its session read fails. Owned writes wait for the session.
        faults.meFailures = 1
        await client.setSession(token: "tok2")
        await engine.pull()
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(faults.meFailures, 0)
        let id = try await engine.insert("Note", ["title": .string("for org a")])
        try await Task.sleep(nanoseconds: 100_000_000)

        // The server moves the session to org B; nothing reports it. The
        // retried read answers org B: the write is not sent under org B.
        await server.setMe(userId: "u1", tenantId: "org-b")
        await engine.retrySessionRead()
        await engine.push()
        try await Task.sleep(nanoseconds: 100_000_000)
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        let stored = await server.rows["Note"]?[id]
        XCTAssertNil(stored, "a write made against org A's rows must not reach org B")
    }

    /// Token storage that changes the token at one read: after `arm`, the
    /// first `reads` token reads see the stored token, and the ones after
    /// see `next`.
    final class SwitchingStorage: PylonStorage, @unchecked Sendable {
        private let lock = NSLock()
        private var map: [String: String] = [:]
        private var armed: (left: Int, next: String)?
        func arm(after reads: Int, next: String) {
            lock.lock(); defer { lock.unlock() }
            armed = (reads, next)
        }
        func get(_ key: String) -> String? {
            lock.lock(); defer { lock.unlock() }
            if key.hasSuffix("token"), let a = armed {
                if a.left == 0 {
                    map[key] = a.next
                    armed = nil
                } else {
                    armed = (a.left - 1, a.next)
                }
            }
            return map[key]
        }
        func set(_ key: String, value: String) {
            lock.lock(); defer { lock.unlock() }
            map[key] = value
        }
        func remove(_ key: String) {
            lock.lock(); defer { lock.unlock() }
            map.removeValue(forKey: key)
        }
    }

    /// A flip read that reads another token than the one the pull saw does
    /// not skip the reset: the pull's rows belong to the token it sent.
    func testAFlipReadOfAnotherTokenResetsTheReplica() async throws {
        let server = Server()
        let storage = SwitchingStorage()
        let mock = MockTransport()
        // The session answer names the user the request's token belongs to.
        mock.setHandler { [server] req in
            if req.url?.path == "/api/auth/me" {
                switch req.value(forHTTPHeaderField: "Authorization") {
                case "Bearer tok-u2": await server.setMe(userId: "u2", tenantId: nil)
                case "Bearer tok-u3": await server.setMe(userId: "u3", tenantId: nil)
                default: await server.setMe(userId: "u1", tenantId: nil)
                }
            }
            // u3's pulls fail, so only a reset removes u2's row.
            if req.url?.path == "/api/sync/pull",
               req.value(forHTTPHeaderField: "Authorization") == "Bearer tok-u3" {
                return (503, Data())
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
        let engine = await SyncEngine(config: cfg, client: client, persistence: nil)
        await engine.refreshResolvedSession()
        await engine.pull()

        // The pull reads u2's token and sends its request with it (two
        // reads). The flip read then reads u3's token.
        await seedNote(server)
        await client.setSession(token: "tok-u2")
        storage.arm(after: 2, next: "tok-u3")
        await engine.pull()
        try await Task.sleep(nanoseconds: 300_000_000)
        let user = await engine.currentResolvedSession().userId
        XCTAssertEqual(user, "u3")
        let row = await engine.store.get("Note", id: "n1")
        XCTAssertNil(row, "u2's row must not stay under u3's session")
    }

    func testStopCancelsAnIdentityRetryThatIsReading() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let faults = Faults()
        let (engine, _) = await makeEngine(server, faults)
        await engine.start()

        // A switch to org B whose read fails schedules a retry after 1 s.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.meFailures = 1
        await engine.notifySessionChanged()
        let gate = Gate()
        faults.beforeMe = { await gate.wait() }
        let before = faults.meCount
        // The retry starts its read; the engine stops while it waits.
        while faults.meCount == before { try await Task.sleep(nanoseconds: 10_000_000) }
        await engine.stop()
        let pulls = await server.paths(startingWith: "/api/sync/pull").count
        await gate.open()
        try await Task.sleep(nanoseconds: 300_000_000)
        let after = await server.paths(startingWith: "/api/sync/pull").count
        XCTAssertEqual(after, pulls, "a stopped engine must not pull for a retry's answer")
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-a", "a cancelled retry applies nothing")
    }

    /// `stop()` cancels a retry whose answer waits for the session lock:
    /// the answer applies nothing once the lock is free.
    func testStopCancelsAnIdentityRetryThatWaitsForTheSessionLock() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let faults = Faults()
        let (engine, _) = await makeEngine(server, faults)
        await engine.start()

        // A switch to org B whose read fails schedules a retry after 1 s.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.meFailures = 1
        await engine.notifySessionChanged()

        // A second report holds the session lock while its pull waits.
        let gate = Gate()
        faults.beforePull = { await gate.wait() }
        let switching = Task { await engine.notifySessionChanged() }
        try await Task.sleep(nanoseconds: 100_000_000)
        // The retry reads org C and waits for the lock.
        await server.setMe(userId: "u1", tenantId: "org-c")
        let before = faults.meCount
        let deadline = Date().addingTimeInterval(5)
        while faults.meCount == before {
            guard Date() < deadline else { return XCTFail("the retry never read") }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        try await Task.sleep(nanoseconds: 100_000_000)
        await engine.stop()
        await gate.open()
        await switching.value
        try await Task.sleep(nanoseconds: 300_000_000)
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b", "a cancelled retry applies nothing")
    }

    /// A push during a retry's read starts no second retry, so `stop()`
    /// cancels the retry that reads.
    func testStopCancelsTheRetryThatReadsWhenAPushHeldWritesMeanwhile() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let faults = Faults()
        let (engine, client) = await makeEngine(server, faults)
        await engine.start()

        // A new token whose read fails: owned writes wait, and a retry
        // runs after 1 s.
        await server.setMe(userId: "u1", tenantId: "org-b")
        faults.meFailures = 1
        await client.setSession(token: "tok2")
        await engine.pull()
        _ = try await engine.insert("Note", ["title": .string("held")])

        // The retry's read waits; a push holds the write meanwhile.
        let gate = Gate()
        faults.beforeMe = { await gate.wait() }
        let before = faults.meCount
        let deadline = Date().addingTimeInterval(5)
        while faults.meCount == before {
            guard Date() < deadline else { return XCTFail("the retry never read") }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        await engine.push()
        await engine.stop()
        let pulls = await server.paths(startingWith: "/api/sync/pull").count
        await gate.open()
        try await Task.sleep(nanoseconds: 300_000_000)
        let after = await server.paths(startingWith: "/api/sync/pull").count
        XCTAssertEqual(after, pulls, "a stopped engine must not pull for a retry's answer")
    }

}
