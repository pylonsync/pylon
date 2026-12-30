import XCTest
import PylonClient
@testable import PylonSync

/// Rows and queued writes stay with the user they belong to when another
/// person uses the same device. Parity with
/// `packages/sync/src/account-switch.test.ts`.
final class AccountSwitchTests: XCTestCase {
    /// A server that answers as `user`, whatever the token.
    private actor Server {
        var user: String? = "u1"
        /// Who a push is resolved to, when that differs from `user`.
        var pushUser: String??
        var merged: String?
        var offline = false
        /// Rows each user can read, at seq 1.
        var visible: [String: [String]] = [:]
        var seq: Int64 = 1
        var pushed: [(id: String, as: String?)] = []
        var bodies: [[String: Any]] = []
        var pulls: [String] = []
        /// Answers for the next pulls, before the usual ones.
        var pullScript: [@Sendable (Server) async throws -> (Int, String)] = []
        /// This server says so when a sign-in merged no guest.
        var saysNoMerge = false
        /// Codes of the next push answers' errors.
        var pushErrors: [String] = []

        /// Whose token is whose. Requests with another token are `user`'s.
        var tokens: [String: String] = [:]
        /// Session reads wait while this is set.
        var sessionHeld = false
        /// `retry_after_ms` of the next push answers.
        var putOff: [Int64] = []
        var pushTimes: [Date] = []
        /// The next put-off answer says `pending` without a time for this op's row.
        var alsoInFlight: String?
        func inFlight(_ row: String) { alsoInFlight = row }

        func name(_ tokens: [String: String]) { self.tokens = tokens }
        func holdSession(_ held: Bool) { sessionHeld = held }
        func putOffPushes(_ waits: [Int64]) { putOff = waits }
        func expectedUsers() -> [String?] { bodies.map { $0["expected_user"] as? String } }
        func script(_ answers: [@Sendable (Server) async throws -> (Int, String)]) { pullScript = answers }
        func sayNoMerge() { saysNoMerge = true }
        func failPushes(_ codes: [String]) { pushErrors = codes }
        func signIn(_ user: String?, merged: String? = nil) { self.user = user; self.merged = merged }
        func resolvePushes(to user: String??) { pushUser = user }
        func setOffline(_ value: Bool) { offline = value }
        func show(_ ids: [String], to user: String) { visible[user] = ids }
        func pushedIds() -> [String] { pushed.map(\.id) }
        func expectedUser(_ i: Int) -> Any? { bodies[i]["expected_user"] }

        func handle(_ req: URLRequest) async throws -> (Int, Data) {
            let path = req.url?.path ?? ""
            let token = req.value(forHTTPHeaderField: "Authorization")?.dropFirst("Bearer ".count)
            while path == "/api/auth/me", sessionHeld { try await Task.sleep(nanoseconds: 5_000_000) }
            if let token, let named = tokens[String(token)] { user = named }
            switch path {
            case "/api/auth/me":
                if offline { throw URLError(.notConnectedToInternet) }
                var me: [String: Any] = [
                    "user_id": user ?? NSNull(), "tenant_id": NSNull(), "is_admin": false, "roles": [],
                ]
                if let merged { me["merged_guest_id"] = merged } else if saysNoMerge { me["merged_guest_id"] = NSNull() }
                return (200, try JSONSerialization.data(withJSONObject: me))
            case "/api/sync/pull":
                let query = req.url?.query ?? ""
                pulls.append(query)
                if !pullScript.isEmpty {
                    let (status, body) = try await pullScript.removeFirst()(self)
                    return (status, Data(body.utf8))
                }
                let ids = query.contains("since=0") ? visible[user ?? ""] ?? [] : []
                return (200, try JSONSerialization.data(withJSONObject: [
                    "changes": ids.map { [
                        "seq": 1, "entity": "Note", "row_id": $0, "kind": "insert", "timestamp": "",
                        "data": ["id": $0],
                    ] as [String: Any] },
                    "cursor": ["last_seq": seq], "has_more": false,
                ] as [String: Any]))
            case "/api/sync/push":
                let body = try JSONSerialization.jsonObject(with: req.httpBody ?? Data()) as? [String: Any] ?? [:]
                bodies.append(body)
                let caller = pushUser ?? user
                if let expected = body["expected_user"], expected as? String != caller {
                    return (409, Data(#"{"error":{"code":"SESSION_CHANGED","message":"Another user is signed in."}}"#.utf8))
                }
                let changes = body["changes"] as? [[String: Any]] ?? []
                pushTimes.append(Date())
                if !putOff.isEmpty {
                    let wait = putOff.removeFirst()
                    return (200, try JSONSerialization.data(withJSONObject: [
                        "applied": 0, "errors": [], "cursor": ["last_seq": seq],
                        "results": changes.map { c -> [String: Any] in
                            var result: [String: Any] = ["op_id": c["op_id"] ?? "", "status": "pending"]
                            if c["row_id"] as? String != alsoInFlight { result["retry_after_ms"] = wait }
                            return result
                        },
                    ] as [String: Any]))
                }
                if !pushErrors.isEmpty {
                    let code = pushErrors.removeFirst()
                    return (200, try JSONSerialization.data(withJSONObject: [
                        "applied": 0, "errors": [code], "cursor": ["last_seq": seq],
                        "results": changes.map {
                            ["op_id": $0["op_id"] ?? "", "status": "error", "error": ["code": code, "message": code]]
                        },
                    ] as [String: Any]))
                }
                for c in changes { pushed.append((c["row_id"] as? String ?? "", caller)) }
                return (200, try JSONSerialization.data(withJSONObject: [
                    "applied": changes.count, "errors": [], "cursor": ["last_seq": seq],
                    "results": changes.map { ["op_id": $0["op_id"] ?? "", "status": "applied", "seq": seq + 1] },
                ] as [String: Any]))
            default:
                return (200, Data(#"{"data":[],"has_more":false,"next_cursor":null}"#.utf8))
            }
        }
    }

    /// SQLite whose calls can fail, and that logs what changes the replica.
    private final class Disk: SyncPersistence, @unchecked Sendable {
        let inner: SQLitePersistence
        private let lock = NSLock()
        private var _calls: [String] = []
        private var _failing: Set<String> = []
        init(_ path: String) throws { inner = try SQLitePersistence(path: path) }
        var calls: [String] { lock.withLock { _calls } }
        func fail(_ names: Set<String>) { lock.withLock { _failing = names } }
        private func check(_ name: String, log: String? = nil) throws {
            let fails = lock.withLock { () -> Bool in
                if _failing.contains(name) { return true }
                if let log { _calls.append(log) }
                return false
            }
            if fails { throw URLError(.cannotWriteToFile) }
        }
        func loadAllRows() async throws -> [String: [Row]] { try await inner.loadAllRows() }
        func loadCursor() async throws -> SyncCursor? { try await inner.loadCursor() }
        func saveCursor(_ cursor: SyncCursor) async throws { try await inner.saveCursor(cursor) }
        func persist(_ change: ChangeEvent) async throws { try await inner.persist(change) }
        func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {
            for c in changes { try check("rows", log: "row \(c.row_id)") }
            try await inner.persistBatch(changes, cursor: cursor)
        }
        func clearRows() async throws {
            try check("clear", log: "clear")
            try await inner.clearRows()
        }
        func saveIdentity(_ userId: String?) async throws {
            try check("identity", log: "identity \(userId ?? "nil")")
            try await inner.saveIdentity(userId)
        }
        func loadIdentity() async throws -> (known: Bool, userId: String?) {
            try check("loadIdentity")
            return try await inner.loadIdentity()
        }
        func saveAll(_ mutations: [PendingMutation]) async throws { try await inner.saveAll(mutations) }
        func loadAll() async throws -> [PendingMutation] { try await inner.loadAll() }

        func seed(_ ids: [String], owner: String?) async throws {
            for id in ids {
                try await inner.persist(ChangeEvent(seq: 1, entity: "Note", row_id: id, kind: .insert, data: ["id": .string(id)]))
            }
            try await inner.saveCursor(SyncCursor(last_seq: 1))
            if let owner { try await inner.saveIdentity(owner) }
        }
        func ids() async throws -> [String] {
            (try await inner.loadAllRows()["Note"] ?? []).compactMap { $0["id"]?.stringValue }.sorted()
        }
        func tag() async throws -> String? { try await inner.loadIdentity().userId }
    }

    private var paths: [String] = []
    private var engines: [SyncEngine] = []

    override func tearDown() async throws {
        for engine in engines { await engine.stop() }
        for path in paths { try? FileManager.default.removeItem(atPath: path) }
    }

    private func disk() throws -> Disk {
        let path = NSTemporaryDirectory() + "pylon_account_\(UUID().uuidString).db"
        paths.append(path)
        return try Disk(path)
    }

    private func engine(
        _ server: Server, _ disk: SyncPersistence? = nil, storage: PylonStorage = MemoryStorage(),
        token: String = "tok"
    ) async -> SyncEngine {
        let mock = MockTransport()
        mock.setHandler { [server] req in try await server.handle(req) }
        let url = URL(string: "http://test.invalid")!
        let client = PylonClient(
            config: PylonClientConfig(baseURL: url), storage: storage, transport: mock)
        await client.setSession(token: token)
        let engine = await SyncEngine(
            config: SyncEngineConfig(baseURL: url, transport: .poll, pollInterval: 60),
            client: client, persistence: disk)
        engines.append(engine)
        return engine
    }

    private func shown(_ engine: SyncEngine) async -> [String] {
        await engine.store.list("Note").compactMap { $0["id"]?.stringValue }.sorted()
    }

    private func eventually(
        _ what: String, file: StaticString = #filePath, line: UInt = #line,
        _ body: () async throws -> Bool
    ) async throws {
        for _ in 0..<200 {
            if try await body() { return }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTFail("timed out: \(what)", file: file, line: line)
    }

    private func write(_ id: String, owner: String?, status: PendingMutation.Status = .pending) -> PendingMutation {
        var m = PendingMutation(
            id: "op-\(id)",
            change: ClientChange(entity: "Note", row_id: id, kind: .insert, data: ["id": .string(id)], op_id: "op-\(id)"),
            status: status, prevRow: ["id": .string(id), "title": "before"])
        m.owner = owner
        m.ownerKnown = true
        return m
    }

    // MARK: - The stored replica

    func testTheReplicaIsTaggedBeforeTheFirstRowIsStored() async throws {
        let server = Server()
        await server.show(["a"], to: "u1")
        let disk = try disk()
        await engine(server, disk).start()
        XCTAssertEqual(disk.calls.first, "identity u1")
        XCTAssertTrue(disk.calls.contains("row a"))
    }

    func testAnotherUsersStoredRowsAreDroppedByTheFirstAnswer() async throws {
        let server = Server()
        await server.show(["b"], to: "u2")
        await server.signIn("u2")
        let disk = try disk()
        try await disk.seed(["a"], owner: "u1")
        let engine = await engine(server, disk)
        await engine.start()
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["b"])
        let stored = try await disk.ids()
        XCTAssertEqual(stored, ["b"])
        XCTAssertEqual(disk.calls, ["clear", "identity u2", "row b"], "cleared, then tagged, then stored")
        let pulls = await server.pulls.count
        XCTAssertEqual(pulls, 1, "one snapshot")
    }

    func testAnUntaggedReplicaIsDroppedOnceTheSessionIsKnown() async throws {
        let server = Server()
        await server.show(["b"], to: "u1")
        let disk = try disk()
        try await disk.seed(["a"], owner: nil)
        let engine = await engine(server, disk)
        await engine.start()
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["b"])
        let stored = try await disk.ids()
        XCTAssertEqual(stored, ["b"])
    }

    func testTheSameUserKeepsTheStoredRows() async throws {
        let server = Server()
        let disk = try disk()
        try await disk.seed(["a"], owner: "u1")
        let engine = await engine(server, disk)
        await engine.start()
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["a"])
        XCTAssertFalse(disk.calls.contains("clear"))
        let pulls = await server.pulls
        XCTAssertTrue(pulls.allSatisfy { $0.contains("since=1") }, "\(pulls)")
    }

    func testASessionReadBeforeStartKeepsAnotherUsersRowsOut() async throws {
        let server = Server()
        await server.signIn("u2")
        let disk = try disk()
        try await disk.seed(["a"], owner: "u1")
        let engine = await engine(server, disk)
        await engine.refreshResolvedSession()
        let kept = try await disk.ids()
        XCTAssertEqual(kept, ["a"], "nothing changes before start reads the storage")
        await engine.start()
        let rows = await shown(engine)
        XCTAssertEqual(rows, [])
        try await eventually("the storage is u2's") {
            let ids = try await disk.ids(), tag = try await disk.tag()
            return ids.isEmpty && tag == "u2"
        }
    }

    func testRowsPulledWhileNobodyIsKnownAreStoredOnceTheUserIs() async throws {
        let server = Server()
        await server.show(["a"], to: "u1")
        await server.setOffline(true)
        let disk = try disk()
        let engine = await engine(server, disk)
        await engine.start()
        var rows = await shown(engine)
        XCTAssertEqual(rows, ["a"])
        XCTAssertEqual(disk.calls, [], "nothing is stored without an owner")
        await server.setOffline(false)
        // The engine reads the session again by itself.
        try await eventually("the replica is stored") { try await disk.ids() == ["a"] }
        let cursor = try await disk.inner.loadCursor()?.last_seq
        XCTAssertEqual(cursor, 1)
        rows = await shown(engine)
        XCTAssertEqual(rows, ["a"])
    }

    func testRowsThatCannotBeClearedAreNeverTaggedAsTheNewUsers() async throws {
        let server = Server()
        await server.signIn("u2")
        await server.show(["b"], to: "u2")
        let disk = try disk()
        try await disk.seed(["a"], owner: "u1")
        disk.fail(["clear"])
        let engine = await engine(server, disk)
        await engine.start()
        let tag = try await disk.tag()
        XCTAssertEqual(tag, "u1")
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["b"])
        disk.fail([])
        await engine.refreshResolvedSession()
        try await eventually("the storage is u2's") {
            let ids = try await disk.ids(), tag = try await disk.tag()
            return ids == ["b"] && tag == "u2"
        }
    }

    func testAReplicaWhoseTagCannotBeReadIsReplacedAndTheQueueStillWorks() async throws {
        let server = Server()
        await server.show(["b"], to: "u1")
        let disk = try disk()
        try await disk.seed(["a"], owner: "u1")
        try await disk.saveAll([write("w", owner: "u1")])
        disk.fail(["loadIdentity"])
        let engine = await engine(server, disk)
        await engine.start()
        try await eventually("the write is sent") { await server.pushedIds() == ["w"] }
        try await eventually("the replica is replaced") { try await disk.ids() == ["b"] }
    }

    func testAnAccountSwitchReplacesTheStoredRows() async throws {
        let server = Server()
        await server.show(["a"], to: "u1")
        await server.show(["b"], to: "u2")
        let disk = try disk()
        let engine = await engine(server, disk)
        await engine.start()
        await server.signIn("u2")
        await engine.notifySessionChanged()
        try await eventually("the storage is u2's") {
            let ids = try await disk.ids(), tag = try await disk.tag()
            return ids == ["b"] && tag == "u2"
        }
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["b"])
    }

    // MARK: - Queued writes

    func testAStoredWriteOfAnUnknownUserStaysStoredHiddenAndNotSent() async throws {
        let disk = try disk()
        // An earlier version stored this without a token mark.
        var legacy = write("n1", owner: nil)
        legacy.ownerKnown = nil
        legacy.ownerPending = true
        var noToken = write("n2", owner: nil)
        noToken.ownerKnown = nil
        noToken.ownerPending = true
        noToken.ownerToken = ""
        try await disk.saveAll([legacy, noToken])
        for user in ["u2", "u1", nil, "u1"] as [String?] {
            let server = Server()
            await server.signIn(user)
            let engine = await engine(server, disk)
            await engine.start()
            await engine.push()
            let pushed = await server.pushedIds()
            XCTAssertEqual(pushed, [])
            let rows = await shown(engine)
            XCTAssertEqual(rows, [])
            await engine.stop()
            let stored = try await disk.loadAll()
            XCTAssertEqual(stored.map { $0.change.data?["id"]?.stringValue }, ["n1", "n2"])
            XCTAssertTrue(stored.allSatisfy { $0.status == .pending })
        }
        let engine = await engine(Server(), disk)
        await engine.start()
        await engine.resetReplica(wipeMutations: true)
        let left = try await disk.loadAll().count
        XCTAssertEqual(left, 2, "a change of organization keeps them")
    }

    func testAStoredWriteWithoutAnOwnerIsTheReplicaUsers() async throws {
        for (user, sent) in [("u1", ["old"]), ("u2", [])] {
            let server = Server()
            await server.signIn(user)
            let disk = try disk()
            try await disk.seed([], owner: "u1")
            var old = write("old", owner: nil)
            old.ownerKnown = nil
            try await disk.saveAll([old])
            let engine = await engine(server, disk)
            await engine.start()
            await engine.push()
            let pushed = await server.pushedIds()
            XCTAssertEqual(pushed, sent)
        }
    }

    func testSigningOutHidesTheWritesAndSigningInAgainSendsThem() async throws {
        let server = Server()
        await server.signIn(nil)
        let disk = try disk()
        try await disk.seed(["a"], owner: "u1")
        try await disk.saveAll([write("w", owner: "u1")])
        let engine = await engine(server, disk)
        await engine.start()
        var rows = await shown(engine)
        XCTAssertEqual(rows, [])
        let kept = await engine.mutations.all().first
        XCTAssertNotNil(kept)
        XCTAssertNil(kept?.prevRow, "the row value goes with the replica")
        await server.signIn("u1")
        await engine.notifySessionChanged()
        try await eventually("the write is sent") { await server.pushedIds() == ["w"] }
        rows = await shown(engine)
        XCTAssertEqual(rows, ["w"])
    }

    func testAnotherAccountDeletesTheEarlierUsersFailedWrites() async throws {
        let server = Server()
        await server.signIn("u2")
        let disk = try disk()
        try await disk.saveAll([write("failed", owner: "u1", status: .failed)])
        let engine = await engine(server, disk)
        await engine.start()
        let left = await engine.mutations.all()
        XCTAssertEqual(left, [])
        let stored = try await disk.loadAll()
        XCTAssertEqual(stored, [])
    }

    func testAGuestsWritesGoOnlyToTheAccountItWasMergedInto() async throws {
        let server = Server()
        await server.signIn("u1")
        let disk = try disk()
        try await disk.saveAll([write("g", owner: "guest_1")])
        let engine = await engine(server, disk)
        await engine.start()
        await engine.push()
        var pushed = await server.pushedIds()
        XCTAssertEqual(pushed, [], "nobody says that u1 was this guest")
        await server.signIn("u1", merged: "guest_2")
        await engine.notifySessionChanged()
        await engine.push()
        pushed = await server.pushedIds()
        XCTAssertEqual(pushed, [])
        await server.signIn("u1", merged: "guest_1")
        await engine.notifySessionChanged()
        try await eventually("the write is sent") { await server.pushedIds() == ["g"] }
    }

    func testAGuestSessionThatBecomesAnAccountsCountsAsMerged() async throws {
        let server = Server()
        await server.signIn("guest_1")
        let engine = await engine(server)
        await engine.start()
        await server.resolvePushes(to: .some("someone else"))
        _ = try await engine.insert("Note", ["title": "from the guest"])
        await server.resolvePushes(to: nil)
        await server.signIn("u1")
        await engine.notifySessionChanged()
        try await eventually("the write is sent") { await server.pushed.map(\.as) == ["u1"] }
    }

    func testAPushForAnotherUserIsHeldAndSentLater() async throws {
        let server = Server()
        let engine = await engine(server)
        await engine.start()
        await server.resolvePushes(to: .some("u2"))
        let id = try await engine.insert("Note", ["title": "mine"])
        let m = await engine.mutations.all().first
        XCTAssertEqual(m?.status, .pending, "the answer rejects nothing")
        // The retries back off.
        try await Task.sleep(nanoseconds: 300_000_000)
        let tries = await server.bodies.count
        XCTAssertLessThanOrEqual(tries, 3)
        await server.resolvePushes(to: nil)
        try await eventually("the write is sent") { await server.pushedIds() == [id] }
        let expected = await server.expectedUser(0) as? String
        XCTAssertEqual(expected, "u1")
    }

    func testAnAnonymousPushSaysThatNobodyIsExpected() async throws {
        let server = Server()
        await server.signIn(nil)
        let engine = await engine(server)
        await engine.start()
        _ = try await engine.insert("Note", ["title": "x"])
        let expected = await server.expectedUser(0)
        XCTAssertTrue(expected is NSNull)
        let without = try JSONEncoder().encode(PushRequest(changes: [], client_id: "c"))
        XCTAssertFalse(String(decoding: without, as: UTF8.self).contains("expected_user"))
    }

    func testAServerThatSaysNoGuestWasMergedIsBelieved() async throws {
        let server = Server()
        await server.sayNoMerge()
        await server.signIn("guest_1")
        let engine = await engine(server)
        await engine.start()
        await server.resolvePushes(to: .some("someone else"))
        _ = try await engine.insert("Note", ["title": "from the guest"])
        await server.resolvePushes(to: nil)
        await server.signIn("u1")
        await engine.notifySessionChanged()
        await engine.push()
        let pushed = await server.pushedIds()
        XCTAssertEqual(pushed, [], "u1 was not this guest")
    }

    func testAWriteTheServerCannotJudgeNowIsSentAgain() async throws {
        let server = Server()
        await server.failPushes(["SYNC_LOG_UNAVAILABLE"])
        let engine = await engine(server)
        await engine.start()
        let id = try await engine.insert("Note", ["title": "x"])
        let rows = await shown(engine)
        XCTAssertEqual(rows, [id])
        try await eventually("the write is sent") { await server.pushedIds() == [id] }
    }

    func testAWriteTheServerPutsOffReleasesItsCallerAndIsSentOnceAfterEachWait() async throws {
        let server = Server()
        await server.putOffPushes([1000, 1000])
        let engine = await engine(server)
        await engine.start()
        let id = try await engine.insert("Note", ["title": "x"])
        var times = await server.pushTimes
        XCTAssertEqual(times.count, 1, "the caller does not wait for the retry")
        try await eventually("the write is sent") { await server.pushedIds() == [id] }
        times = await server.pushTimes
        XCTAssertEqual(times.count, 3)
        XCTAssertGreaterThanOrEqual(times[1].timeIntervalSince(times[0]), 0.99)
        XCTAssertGreaterThanOrEqual(times[2].timeIntervalSince(times[1]), 1.99)
    }

    func testNothingIsPushedBeforeTheTimeTheServerAskedFor() async throws {
        let server = Server()
        await server.setOffline(false)
        let mock = MockTransport()
        mock.setHandler { [server] req in try await server.handle(req) }
        let url = URL(string: "http://test.invalid")!
        let client = PylonClient(
            config: PylonClientConfig(baseURL: url), storage: MemoryStorage(), transport: mock)
        let engine = await SyncEngine(
            config: SyncEngineConfig(baseURL: url, transport: .poll, pollInterval: 0.05), client: client)
        engines.append(engine)
        await engine.start()
        // One write is put off, and one is being written by another request.
        let change = { (id: String) in ClientChange(entity: "Note", row_id: id, kind: .insert, data: ["id": .string(id)]) }
        await engine.mutations.add(change("n1"), owner: "u1", ownerKnown: true)
        await engine.mutations.add(change("n2"), owner: "u1", ownerKnown: true)
        await server.inFlight("n2")
        await server.putOffPushes([1000])
        await engine.push()
        // Polls, a new write and the retry of the second write come sooner.
        let id = try await engine.insert("Note", ["title": "x"])
        try await eventually("the writes are sent") { await server.pushedIds().count == 3 }
        let times = await server.pushTimes
        XCTAssertEqual(times.count, 2)
        XCTAssertGreaterThanOrEqual(times[1].timeIntervalSince(times[0]), 0.99)
        let pushed = await server.pushedIds()
        XCTAssertEqual(pushed, ["n1", "n2", id])
    }

    // MARK: - Work done right after a new token is stored

    /// The cookie, or the user of the same token, changed.
    func testAWriteRightAfterNotifySessionChangedIsTheNewUsers() async throws {
        let server = Server()
        let engine = await engine(server)
        await engine.start()
        await server.holdSession(true)
        await server.signIn("u2")
        let notify = Task { await engine.notifySessionChanged() }
        try await Task.sleep(nanoseconds: 20_000_000)
        let write = Task { try await engine.insert("Note", ["title": "x"]) }
        try await Task.sleep(nanoseconds: 50_000_000)
        await server.holdSession(false)
        await notify.value
        let id = try await write.value
        try await eventually("the write is sent") { await server.pushedIds() == [id] }
        let expected = await server.expectedUsers()
        XCTAssertEqual(expected, ["u2"])
    }

    func testAWriteRightAfterASignInIsTheNewUsers() async throws {
        for from in ["none", "t1"] {
            let server = Server()
            await server.name(["t1": "u1", "t2": "u2"])
            await server.signIn(nil)
            let engine = await engine(server, token: from)
            await engine.start()
            await server.holdSession(true)
            await engine.client.setSession(token: "t2")
            async let id = engine.insert("Note", ["title": "mine"])
            async let told: Void = engine.notifySessionChanged()
            try await eventually("the write is on screen") { await self.shown(engine).count == 1 }
            let before = await server.pushedIds()
            XCTAssertEqual(before, [])
            await server.holdSession(false)
            let row = try await id
            await told
            try await eventually("the write is sent") { await server.pushedIds() == [row] }
            let users = await server.expectedUsers()
            XCTAssertEqual(users, ["u2"], "before: \(from)")
            let failed = await engine.mutations.all().filter { $0.status == .failed }
            XCTAssertEqual(failed.count, 0)
        }
    }

    func testAWriteMadeWithATokenDoesNotGoToTheUserOfALaterOne() async throws {
        let server = Server()
        await server.name(["t1": "u1", "t1b": "u1", "t2": "u2"])
        let engine = await engine(server, token: "t1")
        await engine.start()
        await server.holdSession(true)
        await engine.client.setSession(token: "t2")
        async let id = engine.insert("Note", ["title": "of u2"])
        try await eventually("the write is queued") { await engine.mutations.pending().count == 1 }
        await engine.client.setSession(token: "t1b")
        await server.holdSession(false)
        await engine.pull()
        await engine.refreshResolvedSession()
        let row = try await id
        try await Task.sleep(nanoseconds: 50_000_000)
        var pushed = await server.pushedIds()
        XCTAssertEqual(pushed, [])
        let rows = await shown(engine)
        XCTAssertEqual(rows, [])
        await engine.client.setSession(token: "t2")
        await engine.notifySessionChanged()
        try await eventually("the write is sent") { await server.pushedIds() == [row] }
        pushed = await server.expectedUsers().compactMap { $0 }
        XCTAssertEqual(pushed, ["u2"])
    }

    func testAWriteAfterASignInSurvivesARestartBeforeTheSessionAnswers() async throws {
        let server = Server()
        await server.name(["t1": "u1", "t2": "u2"])
        let disk = try disk()
        let first = await engine(server, disk, token: "t1")
        await first.start()
        await server.holdSession(true)
        await first.client.setSession(token: "t2")
        async let id = first.insert("Note", ["title": "mine"])
        try await eventually("the write is stored") { try await disk.loadAll().count == 1 }
        let row = try await id
        await first.stop()
        // `first` never hears an answer: `server` keeps its session reads.
        let copy = try self.disk()
        try await copy.saveAll(try await disk.loadAll())
        let next = Server()
        await next.name(["t2": "u2"])
        let second = await engine(next, copy, token: "t2")
        await second.start()
        try await eventually("the write is sent") { await next.pushedIds() == [row] }
        let users = await next.expectedUsers()
        XCTAssertEqual(users, ["u2"])
        await server.setOffline(true)
        await server.holdSession(false)
    }

    func testAnEngineWithoutStorageReadsTheSessionAgainAfterAFailedStart() async throws {
        let server = Server()
        await server.setOffline(true)
        let engine = await engine(server)
        await engine.start()
        await server.setOffline(false)
        try await eventually("the session is read") { await engine.isSessionResolved() }
    }

    // MARK: - The first rows on screen

    func testStoredRowsOfAnotherUserThanTheTokensAreNotShown() async throws {
        let storage = MemoryStorage()
        let server = Server()
        await server.signIn("u2")
        await engine(server, storage: storage).refreshResolvedSession()

        let disk = try disk()
        try await disk.seed(["a"], owner: "u1")
        try await disk.saveAll([write("w", owner: "u1")])
        // The session cannot be read.
        await server.setOffline(true)
        await server.script([{ _ in throw URLError(.notConnectedToInternet) }])
        let engine = await engine(server, disk, storage: storage)
        await engine.start()
        var rows = await shown(engine)
        XCTAssertEqual(rows, [])
        let kept = try await disk.ids()
        XCTAssertEqual(kept, ["a"], "not deleted on a guess")
        // The token is u1's after all.
        await server.signIn("u1")
        await server.setOffline(false)
        await engine.refreshResolvedSession()
        rows = await shown(engine)
        XCTAssertEqual(rows, ["a", "w"])
        try await eventually("the replica is stored again") {
            let ids = try await disk.ids()
            return ids == ["a"]
        }
    }

    func testStoredRowsShowBeforeTheSessionAnswersWhenNothingContradictsThem() async throws {
        for known in [true, false] {
            let storage = MemoryStorage()
            let server = Server()
            if known { await engine(server, storage: storage).refreshResolvedSession() }
            let disk = try disk()
            try await disk.seed(["a"], owner: "u1")
            await server.setOffline(true)
            await server.script([{ _ in throw URLError(.notConnectedToInternet) }])
            let engine = await engine(server, disk, storage: storage)
            await engine.start()
            let rows = await shown(engine)
            XCTAssertEqual(rows, ["a"])
        }
    }

    func testTheStoredIdentityBelongsToOneToken() {
        let storage = MemoryStorage()
        TokenIdentity.remember("u1", for: "tok", in: storage, appName: "default")
        XCTAssertFalse(storage.get("pylon_identity")!.contains("tok\""), "the token is not stored again")
        XCTAssertEqual(TokenIdentity.user(of: "tok", in: storage, appName: "default").user, "u1")
        XCTAssertFalse(TokenIdentity.user(of: "tok2", in: storage, appName: "default").known)
        XCTAssertFalse(TokenIdentity.user(of: nil, in: storage, appName: "default").known)
        TokenIdentity.remember(nil, for: nil, in: storage, appName: "default")
        XCTAssertNil(storage.get("pylon_identity"))
        // The value the TS client computes.
        XCTAssertEqual(TokenIdentity.fingerprint("tok"), "1dr907w2vop")
    }

    // MARK: - A session that changes

    func testRowsPulledForAnUnknownUserAreNotTheNextUsers() async throws {
        let server = Server()
        await server.show(["a"], to: "u1")
        await server.show(["b"], to: "u2")
        await server.setOffline(true)
        let disk = try disk()
        let engine = await engine(server, disk)
        await engine.start()
        // Another person signs in, with the same bearer token in use.
        await server.signIn("u2")
        await server.setOffline(false)
        await engine.refreshResolvedSession()
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["b"])
        try await eventually("the storage is u2's") {
            let ids = try await disk.ids(), tag = try await disk.tag()
            return ids == ["b"] && tag == "u2"
        }
    }

    func testRowsPulledWithAnotherTokenAreReplacedAlsoWhenTheTagNamesTheNextUser() async throws {
        let server = Server()
        await server.name(["t1": "u1", "t2": "u2"])
        await server.show(["a"], to: "u1")
        await server.show(["b"], to: "u2")
        await server.setOffline(true)
        let disk = try disk()
        try await disk.inner.saveIdentity("u1")
        let engine = await engine(server, disk, token: "t2")
        await engine.start()
        var rows = await shown(engine)
        XCTAssertEqual(rows, ["b"])
        await server.setOffline(false)
        await engine.client.setSession(token: "t1")
        await engine.refreshResolvedSession()
        rows = await shown(engine)
        XCTAssertEqual(rows, ["a"])
        try await eventually("the storage is u1's") { try await disk.ids() == ["a"] }
        XCTAssertFalse(disk.calls.contains("row b"))
    }

    func testACursorRefusedAfterASnapshotIsReplacedByOneLaterSnapshot() async throws {
        let server = Server()
        await server.show(["a"], to: "u1")
        let engine = await engine(server)
        await engine.start()
        let refused: @Sendable (Server) async throws -> (Int, String) = { _ in
            (410, #"{"error":{"code":"RESYNC_REQUIRED","message":"x"}}"#)
        }
        let snapshot: @Sendable (Server) async throws -> (Int, String) = { _ in (200, Self.page(["a"])) }
        let snapshots = { await server.pulls.filter { $0.contains("since=0") }.count }
        await server.script([refused, snapshot, refused, refused, refused, snapshot])
        await engine.pull()
        await engine.pull()
        await engine.pull()
        var count = await snapshots()
        XCTAssertEqual(count, 2, "one snapshot waits, however often the engine pulls")
        try await eventually("a second snapshot") { await snapshots() == 3 }
        try await Task.sleep(nanoseconds: 100_000_000)
        count = await snapshots()
        XCTAssertEqual(count, 3)
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["a"])
    }

    func testAPullThatSucceedsCancelsTheWaitingSnapshot() async throws {
        let server = Server()
        let engine = await engine(server)
        await engine.start()
        let refused: @Sendable (Server) async throws -> (Int, String) = { _ in
            (410, #"{"error":{"code":"RESYNC_REQUIRED","message":"x"}}"#)
        }
        await server.script([refused, { _ in (200, Self.page([])) }, refused])
        await engine.pull()
        await engine.pull()
        await engine.pull()
        let before = await server.pulls.count
        try await Task.sleep(nanoseconds: 2_500_000_000)
        let after = await server.pulls.count
        XCTAssertEqual(after, before)
    }

    private static func page(_ ids: [String], after: String? = nil, seq: Int64 = 1) -> String {
        let changes = ids.map {
            #"{"seq":\#(after == nil ? seq : 1),"entity":"Note","row_id":"\#($0)","kind":"insert","timestamp":"","data":{"id":"\#($0)"}}"#
        }.joined(separator: ",")
        let end = after.map { #""snapshot_after":"\#($0)""# } ?? #""snapshot_entities":["Note"]"#
        return #"{"changes":[\#(changes)],"cursor":{"last_seq":\#(after == nil ? seq : 0)},"has_more":\#(after != nil),"snapshot":true,\#(end)}"#
    }

    func testARefusedSnapshotPageReadsTheSessionBeforeAnythingIsStored() async throws {
        let server = Server()
        await server.show(["b"], to: "u2")
        await server.script([
            { _ in (200, Self.page(["a"], after: "p1")) },
            { server in
                await server.signIn("u2")
                return (410, #"{"error":{"code":"RESYNC_REQUIRED","message":"x"}}"#)
            },
        ])
        let disk = try disk()
        let engine = await engine(server, disk)
        await engine.start()
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["b"])
        try await eventually("the storage is u2's") {
            let ids = try await disk.ids(), tag = try await disk.tag()
            return ids == ["b"] && tag == "u2"
        }
        XCTAssertLessThan(
            try XCTUnwrap(disk.calls.firstIndex(of: "identity u2")),
            try XCTUnwrap(disk.calls.firstIndex(of: "row b")))
        XCTAssertGreaterThan(engine.views.current, 0, "infinite queries drop their rows")
    }

    func testASnapshotAnotherServerRefusesToContinueCompletesLater() async throws {
        let server = Server()
        let refused: @Sendable (Server) async throws -> (Int, String) = { _ in
            (410, #"{"error":{"code":"RESYNC_REQUIRED","message":"x"}}"#)
        }
        await server.script([
            { _ in (200, Self.page(["a", "gone"], after: "p1")) }, refused,
            { _ in (200, Self.page(["a", "gone"], after: "p1")) }, refused,
            // The old server is gone, and one row was deleted meanwhile.
            { _ in (200, Self.page(["a"], after: "p1")) },
            { _ in (200, Self.page(["b"], seq: 5)) },
        ])
        let disk = try disk()
        let engine = await engine(server, disk)
        await engine.start()
        try await eventually("the snapshot completes") { await engine.currentCursor().last_seq == 5 }
        let rows = await shown(engine)
        XCTAssertEqual(rows, ["a", "b"])
        try await eventually("and is stored") { try await disk.ids() == ["a", "b"] }
    }

    func testAResyncKeepsUnsentWritesOnScreen() async throws {
        let server = Server()
        await server.show(["a"], to: "u1")
        await server.failPushes(Array(repeating: "SYNC_LOG_UNAVAILABLE", count: 20))
        let engine = await engine(server)
        await engine.start()
        let id = try await engine.insert("Note", ["title": "unsent"])
        await engine.resetReplica()
        var rows = await shown(engine)
        XCTAssertEqual(rows, [id])
        await server.script([{ _ in (410, #"{"error":{"code":"RESYNC_REQUIRED","message":"x"}}"#) }])
        await engine.pull()
        rows = await shown(engine)
        XCTAssertEqual(rows, ["a", id].sorted())
    }

    func testANewTokenOfTheSameUserKeepsUnsentWritesOnScreen() async throws {
        let server = Server()
        let engine = await engine(server)
        await engine.start()
        await server.resolvePushes(to: .some("someone else"))
        let id = try await engine.insert("Note", ["title": "unsent"])
        await engine.client.setSession(token: "tok2")
        await engine.pull()
        try await eventually("the write is on screen") { await self.shown(engine) == [id] }
        await server.resolvePushes(to: nil)
        try await eventually("and sent") { await server.pushedIds() == [id] }
    }

    func testADocumentIsReplacedWhenAnotherUserSignsIn() async throws {
        let server = Server()
        let engine = await engine(server)
        await engine.start()
        let doc = PylonLoroDoc(entity: "Note", rowId: "a")
        await doc.attach(to: engine)
        try doc.row.insert(key: "title", v: "u1's")
        let replaced = expectation(description: "replaced")
        doc.onReplaced = { replaced.fulfill() }
        await engine.refreshResolvedSession()
        XCTAssertNotNil(doc.row.get(key: "title"), "the same user keeps it")
        await server.signIn("u2")
        await engine.notifySessionChanged()
        await fulfillment(of: [replaced], timeout: 2)
        XCTAssertNil(doc.row.get(key: "title"))
    }

    // MARK: - Pages outside the replica

    private struct Note: Decodable, Sendable { let id: String }

    /// Answers each `/cursor` request with the next page.
    private actor PageServer {
        var user = "u1"
        var pages: [@Sendable (PageServer) async -> (Int, String)]
        var after: [String?] = []
        init(_ pages: [@Sendable (PageServer) async -> (Int, String)]) { self.pages = pages }
        func signIn(_ user: String) { self.user = user }
        func handle(_ req: URLRequest) async -> (Int, Data) {
            if req.url?.path == "/api/auth/me" {
                return (200, Data(#"{"user_id":"\#(user)","is_admin":false,"roles":[]}"#.utf8))
            }
            guard req.url?.path.hasSuffix("/cursor") == true else { return (500, Data()) }
            let items = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)?.queryItems
            after.append(items?.first { $0.name == "after" }?.value)
            guard !pages.isEmpty else { return (500, Data()) }
            let (status, body) = await pages.removeFirst()(self)
            return (status, Data(body.utf8))
        }
    }

    private static func rows(_ ids: [String], next: String?) -> (Int, String) {
        let data = ids.map { #"{"id":"\#($0)"}"# }.joined(separator: ",")
        return (200, #"{"data":[\#(data)],"has_more":\#(next != nil),"next_cursor":\#(next.map { "\"\($0)\"" } ?? "null")}"#)
    }

    private func paged(_ server: PageServer) async -> (SyncEngine, InfiniteQuery<Note>) {
        let mock = MockTransport()
        mock.setHandler { req in await server.handle(req) }
        let url = URL(string: "http://test.invalid")!
        let client = PylonClient(config: PylonClientConfig(baseURL: url), storage: MemoryStorage(), transport: mock)
        let engine = await SyncEngine(config: SyncEngineConfig(baseURL: url, transport: .poll), client: client)
        await engine.refreshResolvedSession()
        return (engine, engine.createInfiniteQuery("Note", pageSize: 2))
    }

    func testAnInfiniteQueryAddsNoRowTwice() async throws {
        let server = PageServer([
            { _ in Self.rows(["a", "b"], next: "p1") },
            // This server started over.
            { _ in Self.rows(["a", "b"], next: "b") },
            { _ in Self.rows(["c"], next: nil) },
        ])
        let (_, query) = await paged(server)
        try await query.loadMore()
        let second = try await query.loadMore()
        XCTAssertEqual(second.map(\.id), ["c"])
        let all = await query.data().map(\.id)
        XCTAssertEqual(all, ["a", "b", "c"])
    }

    func testAnInfiniteQueryDropsTheEarlierUsersRows() async throws {
        let server = PageServer([
            { _ in Self.rows(["a1", "a2"], next: "p1") },
            { _ in Self.rows(["b1"], next: nil) },
        ])
        let (engine, query) = await paged(server)
        try await query.loadMore()
        let told = expectation(description: "told")
        told.assertForOverFulfill = false
        _ = await query.subscribe { told.fulfill() }
        await server.signIn("u2")
        await engine.refreshResolvedSession()
        await fulfillment(of: [told], timeout: 2)
        var rows = await query.data().map(\.id)
        XCTAssertEqual(rows, [])
        try await query.loadMore()
        rows = await query.data().map(\.id)
        XCTAssertEqual(rows, ["b1"])
        let after = await server.after
        XCTAssertEqual(after, [nil, nil])
    }

    func testAnInfiniteQueryIgnoresAnAnswerForTheEarlierUser() async throws {
        let box = EngineBox()
        let server = PageServer([{ server in
            await server.signIn("u2")
            await box.engine?.refreshResolvedSession()
            return Self.rows(["a1"], next: nil)
        }])
        let (engine, query) = await paged(server)
        await box.set(engine)
        let loaded = try await query.loadMore()
        XCTAssertEqual(loaded.count, 0)
        let rows = await query.data()
        XCTAssertEqual(rows.count, 0)
        let more = await query.hasMorePages()
        XCTAssertTrue(more)
    }

    private actor EngineBox {
        var engine: SyncEngine?
        func set(_ engine: SyncEngine) { self.engine = engine }
    }

    func testAnInfiniteQueryStartsAgainWhenItsCursorIsRefused() async throws {
        let server = PageServer([
            { _ in Self.rows(["a", "b"], next: "p1") },
            { _ in (410, #"{"error":{"code":"CURSOR_INVALID","message":"x"}}"#) },
            { _ in Self.rows(["c", "d"], next: nil) },
        ])
        let (_, query) = await paged(server)
        try await query.loadMore()
        try await query.loadMore()
        let rows = await query.data().map(\.id)
        XCTAssertEqual(rows, ["c", "d"])
    }

    func testAFailedPageOfAnInfiniteQueryLosesNoRow() async throws {
        let server = PageServer([
            { _ in Self.rows(["a"], next: "p1") },
            { _ in (400, "{}") },
            { _ in Self.rows(["a"], next: "p1") },
            { _ in Self.rows(["b"], next: nil) },
        ])
        let (_, query) = await paged(server)
        do {
            try await query.loadMore()
            XCTFail("the second request fails")
        } catch {}
        try await query.loadMore()
        let rows = await query.data().map(\.id)
        XCTAssertEqual(rows, ["a", "b"])
        let after = await server.after
        XCTAssertEqual(after, [nil, "p1", nil, "p1"])
    }

    func testAnInfiniteQueryAsksForAtLeastOneRow() async throws {
        let server = PageServer([{ _ in Self.rows(["a"], next: nil) }])
        let (engine, _) = await paged(server)
        for size in [0, -3] {
            let query: InfiniteQuery<Note> = engine.createInfiniteQuery("Note", pageSize: size)
            let used = await query.pageSize
            XCTAssertEqual(used, 1)
        }
    }

    // MARK: - Storage errors, ids, pages

    func testAReadErrorIsNotTheEndOfTheData() async throws {
        let path = NSTemporaryDirectory() + "pylon_account_\(UUID().uuidString).db"
        paths.append(path)
        // Closing the last connection moves the log into the file.
        var open: SQLitePersistence? = try SQLitePersistence(path: path)
        for i in 0..<400 {
            try await open?.persist(ChangeEvent(
                seq: 1, entity: "Note", row_id: "n\(i)", kind: .insert,
                data: ["id": .string("n\(i)"), "text": .string(String(repeating: "x", count: 200))]))
        }
        open = nil
        // Damage the pages after the first ones.
        let file = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        let size = try file.seekToEnd()
        try file.seek(toOffset: 4096 * 8)
        try file.write(contentsOf: Data(repeating: 0xff, count: Int(size) - 4096 * 8))
        try file.close()
        let damaged = try SQLitePersistence(path: path)
        do {
            let rows = try await damaged.loadAllRows()
            XCTFail("read \(rows["Note"]?.count ?? 0) of 400 rows without an error")
        } catch {}
    }

    func testIdsRiseAndDoNotTellTheNextOne() {
        let at = Date()
        var ids = (0..<70_000).map { _ in PylonIds.generate(at: at) }
        ids += (0..<10).map { _ in PylonIds.generate(at: at.addingTimeInterval(-5)) }
        XCTAssertTrue(ids.allSatisfy { $0.count == 40 && $0.allSatisfy(\.isHexDigit) })
        XCTAssertTrue(zip(ids, ids.dropFirst()).allSatisfy { $0 < $1 })
        let counters = ids.prefix(50).map { UInt32($0.suffix(8), radix: 16)! }
        let steps = Set(zip(counters, counters.dropFirst()).map { $1 &- $0 })
        XCTAssertGreaterThan(steps.count, 40)
    }

    func testAnInfiniteQueryReadsPastShortAndEmptyPages() async throws {
        struct Note: Decodable, Sendable { let id: String }
        let pages: [String: String] = [
            "": #"{"data":[],"has_more":true,"next_cursor":"p1"}"#,
            "p1": #"{"data":[{"id":"a"}],"has_more":true,"next_cursor":"p2"}"#,
            "p2": #"{"data":[{"id":"b"}],"has_more":true,"next_cursor":"p3"}"#,
            "p3": #"{"data":[],"has_more":false,"next_cursor":null}"#,
        ]
        let mock = MockTransport()
        mock.setHandler { req in
            let items = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)?.queryItems
            return (200, Data(pages[items?.first { $0.name == "after" }?.value ?? ""]!.utf8))
        }
        let url = URL(string: "http://test.invalid")!
        let client = PylonClient(config: PylonClientConfig(baseURL: url), storage: MemoryStorage(), transport: mock)
        let engine = await SyncEngine(config: SyncEngineConfig(baseURL: url, transport: .poll), client: client)
        let query: InfiniteQuery<Note> = engine.createInfiniteQuery("Note", pageSize: 2)
        let first = try await query.loadMore()
        XCTAssertEqual(first.map(\.id), ["a", "b"])
        var more = await query.hasMorePages()
        XCTAssertTrue(more)
        let second = try await query.loadMore()
        XCTAssertEqual(second.count, 0)
        more = await query.hasMorePages()
        XCTAssertFalse(more)
    }
}
