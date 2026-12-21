import XCTest
import PylonClient
@testable import PylonSync

/// Parity tests for the behaviors the 2026-06 sync review found missing
/// from the Swift engine (P1-1 … P1-7). Each mirrors a scenario the TS
/// engine already pins in `packages/sync/src/scenarios.test.ts`.
final class SyncEngineParityP1Tests: XCTestCase {

    /// A scriptable fake pylon server: rows, a change log, a mutable
    /// `/api/auth/me` body, a queue of push outcomes, and a request log.
    actor Server {
        var rows: [String: [String: Row]] = [:]
        var seq: Int64 = 0
        var changes: [ChangeEvent] = []
        var me: [String: Any] = ["user_id": "u1", "tenant_id": NSNull(), "is_admin": false, "roles": []]
        /// HTTP statuses to answer the next pushes with (200 = apply).
        var pushOutcomes: [Int] = []
        var requests: [(method: String, path: String, query: String?)] = []
        var pullSinces: [Int64] = []

        func setMe(userId: String, tenantId: String?) {
            me = ["user_id": userId, "tenant_id": tenantId ?? NSNull(), "is_admin": false, "roles": []]
        }
        func primePush(_ statuses: [Int]) { pushOutcomes = statuses }
        /// `/api/auth/me` answers anonymous (an expired or revoked session).
        func setAnonymous() {
            me = ["user_id": NSNull(), "tenant_id": NSNull(), "is_admin": false, "roles": []]
        }
        /// Entities whose pushed writes are rejected per op (HTTP 200 with
        /// a per-op error), like a write policy denial.
        var denied: [String: (code: String, message: String)] = [:]
        func deny(_ entity: String, code: String, message: String) { denied[entity] = (code, message) }
        /// When set, the next push waits for this many nanoseconds.
        var pushDelayNanos: UInt64 = 0
        func setPushDelay(_ n: UInt64) { pushDelayNanos = n }
        func takePushDelay() -> UInt64 {
            defer { pushDelayNanos = 0 }
            return pushDelayNanos
        }
        /// The next push reports its writes as replayed at this seq and
        /// applies nothing.
        var replaySeq: Int64?
        func replayNextPush(at seq: Int64) { replaySeq = seq }
        /// Entities whose cursor fetch always reports another page.
        var endless: Set<String> = []
        func pageForever(_ entity: String) { endless.insert(entity) }
        /// Pushed writes that set this field are rejected per op.
        var deniedField: String?
        func denyWrites(setting field: String) { deniedField = field }
        /// While set, applied pushes stay out of the change log (a log that
        /// lags the write), and pulls do not report their seqs.
        var holdLog = false
        var heldChanges: [ChangeEvent] = []
        func setHoldLog(_ hold: Bool) {
            holdLog = hold
            if !hold { changes += heldChanges; heldChanges = [] }
        }
        func seed(_ change: ChangeEvent) {
            seq = max(seq, change.seq)
            changes.append(change)
            if rows[change.entity] == nil { rows[change.entity] = [:] }
            if change.kind == .delete {
                rows[change.entity]?.removeValue(forKey: change.row_id)
            } else {
                var row = change.data ?? [:]
                row["id"] = .string(change.row_id)
                rows[change.entity]?[change.row_id] = row
            }
        }
        func paths(startingWith prefix: String) -> [String] {
            requests.map(\.path).filter { $0.hasPrefix(prefix) }
        }
        /// Pushes the session check refused (`409 SESSION_CHANGED`).
        var refusedPushes = 0
        func refusedPushCount() -> Int { refusedPushes }
        /// Whether `expect` names the session `/api/auth/me` answers with.
        func sessionMatches(_ expect: SessionExpect) -> Bool {
            expect.user_id == me["user_id"] as? String && expect.tenant_id == me["tenant_id"] as? String
        }
        func meCount() -> Int { requests.filter { $0.path == "/api/auth/me" }.count }
        func pushCount() -> Int { requests.filter { $0.path == "/api/sync/push" }.count }

        func handle(_ req: URLRequest) throws -> (Int, Data) {
            let path = req.url?.path ?? ""
            let method = req.httpMethod ?? "GET"
            requests.append((method, path, req.url?.query))
            switch (method, path) {
            case ("GET", "/api/auth/me"):
                return (200, try JSONSerialization.data(withJSONObject: me))
            case ("GET", "/api/sync/pull"):
                let comps = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)
                let since = Int64(comps?.queryItems?.first(where: { $0.name == "since" })?.value ?? "0") ?? 0
                pullSinces.append(since)
                let visible = changes.filter { $0.seq > since }
                let resp: [String: Any] = [
                    "changes": visible.map { c -> [String: Any] in
                        var d: [String: Any] = [
                            "seq": c.seq, "entity": c.entity, "row_id": c.row_id,
                            "kind": c.kind.rawValue, "timestamp": c.timestamp,
                        ]
                        if let data = c.data { d["data"] = anyJSON(.object(data)) }
                        return d
                    },
                    "cursor": ["last_seq": max(since, changes.map(\.seq).max() ?? 0)],
                    "has_more": false,
                ]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            case ("POST", "/api/sync/push"):
                if !pushOutcomes.isEmpty {
                    let status = pushOutcomes.removeFirst()
                    if status != 200 {
                        return (status, Data(#"{"error":{"code":"UNAVAILABLE","message":"try later"}}"#.utf8))
                    }
                }
                let body = req.httpBody ?? Data()
                let push = try JSONDecoder().decode(PushRequest.self, from: body)
                // The session check crates/router runs: a push whose
                // `expect` names another user or tenant applies nothing.
                if let expect = push.expect, !sessionMatches(expect) {
                    refusedPushes += 1
                    return (409, Data(#"{"error":{"code":"SESSION_CHANGED","message":"The session changed."}}"#.utf8))
                }
                var results: [[String: Any]] = []
                if let replay = replaySeq {
                    replaySeq = nil
                    let replayed = push.changes.map { ["op_id": $0.op_id ?? "", "status": "replayed", "seq": replay] as [String: Any] }
                    let resp: [String: Any] = [
                        "applied": 0, "errors": [], "cursor": ["last_seq": seq], "results": replayed,
                    ]
                    return (200, try JSONSerialization.data(withJSONObject: resp))
                }
                for change in push.changes {
                    if let d = denied[change.entity] {
                        results.append(["op_id": change.op_id ?? "", "status": "error",
                                        "error": ["code": d.code, "message": d.message]])
                        continue
                    }
                    if let field = deniedField, change.data?[field] != nil {
                        results.append(["op_id": change.op_id ?? "", "status": "error",
                                        "error": ["code": "FORBIDDEN", "message": "no"]])
                        continue
                    }
                    seq += 1
                    if rows[change.entity] == nil { rows[change.entity] = [:] }
                    switch change.kind {
                    case .delete:
                        rows[change.entity]?.removeValue(forKey: change.row_id)
                    default:
                        var row = change.data ?? [:]
                        row["id"] = .string(change.row_id)
                        rows[change.entity]?[change.row_id] = row
                    }
                    let event = ChangeEvent(seq: seq, entity: change.entity, row_id: change.row_id,
                                            kind: change.kind, data: change.data, timestamp: "")
                    if holdLog { heldChanges.append(event) } else { changes.append(event) }
                    results.append(["op_id": change.op_id ?? "", "status": "applied", "seq": seq])
                }
                let resp: [String: Any] = [
                    "applied": results.filter { ($0["status"] as? String) == "applied" }.count,
                    "errors": [], "cursor": ["last_seq": seq],
                    "results": results, "max_applied_seq": seq,
                ]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            default:
                // Reconcile fetch: GET /api/entities/<E>/cursor → the
                // entity's current rows, one page.
                if method == "GET", path.hasPrefix("/api/entities/"), path.hasSuffix("/cursor") {
                    let entity = String(path.dropFirst("/api/entities/".count).dropLast("/cursor".count))
                    let data = (rows[entity] ?? [:]).values.map { anyJSON(.object($0)) }
                    let more = endless.contains(entity)
                    let resp: [String: Any] = [
                        "data": data, "has_more": more, "next_cursor": more ? "next" as Any : NSNull(),
                    ]
                    return (200, try JSONSerialization.data(withJSONObject: resp))
                }
                return (404, Data("{}".utf8))
            }
        }
    }

    /// Counts connects and records the token each socket was opened with.
    final class SocketLog: @unchecked Sendable {
        private let lock = NSLock()
        private(set) var tokens: [String?] = []
        func record(_ token: String?) { lock.lock(); tokens.append(token); lock.unlock() }
        var count: Int { lock.lock(); defer { lock.unlock() }; return tokens.count }
    }

    /// A socket that stays open until closed and delivers nothing.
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
        pollInterval: TimeInterval = 60,
        resetOnTenantFlip: Bool = true,
        token: String = "tok1",
        webSocketFactory: (@Sendable (URL, String?) -> PylonWebSocket)? = nil
    ) async -> (SyncEngine, PylonClient) {
        let transportMock = MockTransport()
        transportMock.setHandler { [server] req in
            if req.url?.path == "/api/sync/push" {
                let delay = await server.takePushDelay()
                if delay > 0 { try await Task.sleep(nanoseconds: delay) }
            }
            return try await server.handle(req)
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: transportMock
        )
        await client.setSession(token: token)
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!,
            transport: transport,
            pollInterval: pollInterval,
            reconnectBaseDelay: 0.01,
            resetOnTenantFlip: resetOnTenantFlip
        )
        let engine = await SyncEngine(config: cfg, client: client, webSocketFactory: webSocketFactory)
        return (engine, client)
    }

    // MARK: P1-7 — the ghost and the canonical row share one id

    func testInsertGhostAndServerRowShareId() async throws {
        let server = Server()
        let (engine, _) = await makeEngine(server)
        // Writes push once the session is known (owner check).
        await engine.refreshResolvedSession()
        await engine.pull()
        let id = try await engine.insert("Todo", ["title": "ship"])
        XCTAssertEqual(id.count, 40, "Pylon-shaped id: 32 hex nanos + 8 hex counter")
        XCTAssertTrue(id.allSatisfy { $0.isHexDigit })
        let store = await engine.store
        XCTAssertEqual(store.list("Todo").count, 1, "one row, not a ghost plus a canonical copy")
        XCTAssertEqual(store.get("Todo", id: id)?["title"]?.stringValue, "ship")
        let serverRows = await server.rows
        XCTAssertNotNil(serverRows["Todo"]?[id], "the server stored the row under the client id")
        // The server's own change event for the row lands on the same id.
        await engine.pull()
        XCTAssertEqual(store.list("Todo").count, 1)
    }

    // MARK: P1-2 — a pending delete hides the row until the server has it

    func testAPendingDeleteHidesTheRowUntilItsAckedSeq() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 5, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "a"]))
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Todo", row_id: "t1", kind: .delete))
        XCTAssertNil(store.get("Todo", id: "t1"))
        // A late update for the row does not bring it back.
        store.applyChange(ChangeEvent(seq: 6, entity: "Todo", row_id: "t1", kind: .update, data: ["title": "late"]))
        XCTAssertNil(store.get("Todo", id: "t1"))
        // The server applied the delete at 7 and its event arrived …
        store.applyChange(ChangeEvent(seq: 7, entity: "Todo", row_id: "t1", kind: .delete, data: nil))
        store.ackWrite("Todo", id: "t1", opId: "op_d", seq: 7)
        // … so a later re-create of the id lands.
        store.applyChange(ChangeEvent(seq: 8, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "again"]))
        XCTAssertEqual(store.get("Todo", id: "t1")?["title"]?.stringValue, "again")
    }

    func testARejectedDeleteYieldsToAServerTombstone() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 5, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "a"]))
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Todo", row_id: "t1", kind: .delete))
        // The server deleted the row while the (rejected) push was in flight.
        store.applyChange(ChangeEvent(seq: 6, entity: "Todo", row_id: "t1", kind: .delete, data: nil))
        store.dropWrite("Todo", id: "t1", opId: "op_d")
        XCTAssertNil(store.get("Todo", id: "t1"), "the server's delete outranks the local rollback")
    }

    /// Parity with "an accepted edit stays shown until its change event
    /// arrives, even when a later edit on the row is rejected" in
    /// conflict-detection.test.ts.
    func testAnAcceptedEditStaysWhenALaterEditIsRejected() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "a", "body": "x"]))
        let (engine, _) = await makeEngine(server)
        await engine.refreshResolvedSession()
        await engine.pull()
        await server.setHoldLog(true)
        await server.denyWrites(setting: "body")
        // The second edit is queued while the first is in flight.
        await server.setPushDelay(200_000_000)
        let first = Task { try await engine.update("Note", id: "n1", ["title": "accepted"]) }
        try await Task.sleep(nanoseconds: 50_000_000)
        do {
            try await engine.update("Note", id: "n1", ["body": "rejected"])
            XCTFail("the second edit is rejected")
        } catch {}
        try await first.value
        let store = await engine.store
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "accepted", "body": "x"])
        await server.setHoldLog(false)
        await engine.pull()
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "accepted", "body": "x"])
    }

    /// Disk holds the server's rows only. A queued write is shown again
    /// after a restart from the mutation queue. Parity with "rows written
    /// to disk hold no local edits".
    func testDiskHoldsServerRowsAndARestartShowsQueuedWrites() async throws {
        let path = NSTemporaryDirectory() + "pylon_layers_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let server = Server()
        await server.seed(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "a", "done": false]))
        await server.primePush(Array(repeating: 503, count: 50))

        func engine(_ persistence: SQLitePersistence) async -> SyncEngine {
            let transportMock = MockTransport()
            transportMock.setHandler { [server] req in try await server.handle(req) }
            let client = PylonClient(
                config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
                storage: MemoryStorage(), transport: transportMock)
            await client.setSession(token: "tok1")
            return await SyncEngine(
                config: SyncEngineConfig(baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60),
                client: client, persistence: persistence)
        }

        let first = try SQLitePersistence(path: path)
        let e1 = await engine(first)
        await e1.start()
        try await e1.update("Note", id: "n1", ["title": "mine"])
        await server.seed(ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["done": true]))
        await e1.pull()
        let shown = await e1.store.get("Note", id: "n1")
        XCTAssertEqual(shown, ["id": "n1", "title": "mine", "done": true])
        await e1.stop()
        let saved = try await first.loadAllRows()["Note"]?.first
        XCTAssertEqual(saved, ["id": "n1", "title": "a", "done": true], "disk holds the server row")

        let e2 = await engine(try SQLitePersistence(path: path))
        await e2.start()
        let restored = await e2.store.get("Note", id: "n1")
        XCTAssertEqual(restored, ["id": "n1", "title": "mine", "done": true], "the queued write shows again")
        await e2.stop()
    }

    /// Parity with "an accepted write at or below the cursor is not kept
    /// over the row".
    func testAnAcceptedWriteAtOrBelowTheCursorIsNotKept() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 10, entity: "Other", row_id: "o1", kind: .insert, data: ["x": 1]))
        let (engine, _) = await makeEngine(server)
        await engine.refreshResolvedSession()
        await engine.pull()
        let store = await engine.store
        // A row read from disk carries no seq; the cursor is past the write.
        store.applyChange(ChangeEvent(seq: 0, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "newer"]))
        await server.replayNextPush(at: 5)
        try await engine.update("Note", id: "n1", ["title": "old edit"])
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "newer"])
    }

    /// A rejected delete queued by an older client, which dropped the row
    /// from disk, fetches the row again.
    func testARejectedLegacyDeleteFetchesTheRowAgain() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "kept"]))
        let (engine, _) = await makeEngine(server)
        await engine.refreshResolvedSession()
        await engine.pull()
        let store = await engine.store
        // The replica past the row's seq, without the row.
        store.applyChange(ChangeEvent(seq: 0, entity: "Note", row_id: "n1", kind: .delete))
        XCTAssertNil(store.get("Note", id: "n1"))
        await server.deny("Note", code: "FORBIDDEN", message: "no")
        _ = await engine.mutations.add(
            ClientChange(entity: "Note", row_id: "n1", kind: .delete), prevRow: ["id": "n1", "title": "kept"],
            owner: "u1", ownerKnown: true)
        await engine.push()
        for _ in 0..<50 where store.get("Note", id: "n1") == nil {
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "kept"])
    }

    /// Parity with "a revocation under a pending delete reports the server
    /// row it removed".
    func testARevocationUnderAPendingDeleteReportsTheServerRow() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1"]))
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        XCTAssertTrue(store.revokeRow("Note", id: "n1", tombstoneSeq: 2))
        store.dropWrite("Note", id: "n1", opId: "op_d")
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "a reconcile ends an optimistic row from a server call".
    func testAReconcileEndsAnUnqueuedRow() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["title": "draft", "extra": 1])
        store.applyReconcileBatch("Note", upserts: [["id": "n1", "title": "server"]], removalIds: [], tombstoneSeq: 5)
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "server"])
    }

    /// Parity with "a store and a queue used without the engine apply a
    /// write timed before others in queue order".
    func testAWriteTimedBeforeOthersAppliesInQueueOrder() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete), queuedAt: 9)
        store.applyPendingWrite(
            opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "older"]), queuedAt: 7)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "an accepted write keeps its place over an earlier
    /// pending write".
    func testAnAcceptedWriteKeepsItsPlaceOverAnEarlierPendingWrite() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "a"]))
        let first = ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "first"])
        store.applyPendingWrite(opId: "op_1", change: first, queuedAt: 1)
        store.applyPendingWrite(opId: "op_2", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "second"]), queuedAt: 2)
        store.ackWrite("Note", id: "n1", opId: "op_2", seq: 5)
        store.applyPendingWrite(opId: "op_1", change: first, queuedAt: 1)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "second")
    }

    /// Parity with "a restored write does not move an optimistic row past a
    /// later queued delete".
    func testARestoredWriteDoesNotMoveAnOptimisticRowPastALaterDelete() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["title": "draft"])
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete), queuedAt: 5)
        store.applyPendingWrite(
            opId: "op_u", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "stored"]),
            queuedAt: 9, restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
        // The delete fails: the optimistic row goes after the restored update.
        store.dropWrite("Note", id: "n1", opId: "op_d")
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "draft")
        store.applyPendingWrite(
            opId: "op_u", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "stored"]),
            queuedAt: 9, restored: true)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "draft")
    }

    /// Parity with "removing many queued writes from a row with many
    /// optimistic writes stays fast".
    func testRemovingManyQueuedWritesStaysFast() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["u": .int(-1)])
        for i in 0..<500 { store.optimisticUpdate("Note", id: "n1", ["u": .int(Int64(i))]) }
        for i in 0..<500 {
            store.applyPendingWrite(
                opId: "op_\(i)", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["q": .int(Int64(i))]),
                queuedAt: Double(i), restored: true)
        }
        let started = Date()
        for i in 0..<500 { store.dropWrite("Note", id: "n1", opId: "op_\(i)") }
        XCTAssertLessThan(Date().timeIntervalSince(started), 2)
    }

    /// Parity with "a queued write without a queue time goes after stored
    /// writes timed before now".
    func testAnUntimedQueuedWriteGoesAfterStoredWritesTimedBeforeNow() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        store.applyPendingWrite(
            opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]),
            queuedAt: Date().timeIntervalSince1970 * 1000 - 60_000, restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "a restored write without a queue time keeps its place
    /// in the batch".
    func testARestoredUntimedWriteKeepsItsPlaceInTheBatch() {
        let store = LocalStore()
        var insert = PendingMutation(id: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]))
        insert.queuedAt = nil
        var delete = PendingMutation(id: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        delete.queuedAt = Date().timeIntervalSince1970 * 1000 - 60_000
        store.applyPendingWrites([insert, delete], restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "an invalid queue time does not move the store's clock".
    func testAnInvalidQueueTimeDoesNotMoveTheStoreClock() {
        let store = LocalStore()
        var other = PendingMutation(id: "op_inf", change: ClientChange(entity: "Note", row_id: "other", kind: .insert, data: [:]))
        other.queuedAt = .infinity
        store.applyPendingWrites([other], restored: true)
        var insert = PendingMutation(id: "z_insert", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]))
        insert.queuedAt = nil
        var delete = PendingMutation(id: "a_delete", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        delete.queuedAt = nil
        store.applyPendingWrites([insert], restored: false)
        store.applyPendingWrites([delete], restored: false)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "a batch marks only the writes from the stored queue as
    /// restored".
    func testABatchMarksOnlyStoredWritesAsRestored() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("base")]), queuedAt: 1)
        store.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
        var stored = PendingMutation(id: "op_s", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("stored")]))
        stored.queuedAt = 2
        var forwarded = PendingMutation(id: "op_f", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("forwarded")]))
        forwarded.queuedAt = 3
        store.applyPendingWrites([stored, forwarded], restored: { $0.id == "op_s" })
        XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("forwarded"))
    }

    /// Parity with "untimed queued writes order by when the store first
    /// applied them". The restored check runs outside the store lock, so
    /// it may read the store.
    func testUntimedWritesOrderByFirstApplyAndChecksRunOutsideTheLock() {
        let store = LocalStore()
        var insert = PendingMutation(id: "z_insert", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]))
        insert.queuedAt = nil
        var delete = PendingMutation(id: "a_delete", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        delete.queuedAt = nil
        store.applyPendingWrites([insert, delete], restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
        var timed = PendingMutation(id: "op_t", change: ClientChange(entity: "Note", row_id: "o", kind: .insert, data: [:]))
        timed.queuedAt = 1
        store.applyPendingWrites([timed, delete, insert], restored: { _ in
            _ = store.get("Note", id: "n1")
            return true
        })
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "an older forwarded write does not move an optimistic
    /// edit before queued writes made before it".
    func testAnOlderForwardedWriteKeepsTheOptimisticEditOnTop() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("base")]), queuedAt: 1)
        store.applyPendingWrite(opId: "op_u", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("queued")]), queuedAt: 5)
        store.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
        var forwarded = PendingMutation(id: "op_f", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["flag": .bool(true)]))
        forwarded.queuedAt = 3
        store.applyPendingWrites([forwarded])
        XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("optimistic"))
        XCTAssertEqual(store.get("Note", id: "n1")?["flag"], .bool(true))
    }

    /// Parity with "an older forwarded write keeps an optimistic edit over
    /// restored writes applied before it".
    func testAnOlderForwardedWriteKeepsTheEditOverRestoredWrites() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("base")]), queuedAt: 1, restored: true)
        store.applyPendingWrite(opId: "op_u", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("queued")]), queuedAt: 5, restored: true)
        store.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
        var forwarded = PendingMutation(id: "op_f", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["flag": .bool(true)]))
        forwarded.queuedAt = 3
        store.applyPendingWrites([forwarded])
        XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("optimistic"))
        XCTAssertEqual(store.get("Note", id: "n1")?["flag"], .bool(true))
    }

    /// Parity with "a batch of queued writes gives the rows, row order,
    /// and write order that one write at a time gives" (Swift tables have
    /// no row order).
    func testABatchOfQueuedWritesMatchesOneAtATime() {
        var seed: UInt64 = 99
        func random() -> Double {
            seed = (seed &* 1103515245 &+ 12345) % (1 << 31)
            return Double(seed) / Double(1 << 31)
        }
        let sources: [LocalStore.WriteSource] = [.local, .stored, .forwarded]
        let kinds: [ChangeKind] = [.update, .update, .update, .insert, .delete]
        let rowIds = ["n1", "n2", "n3", "n4"]
        for _ in 0..<500 {
            let one = LocalStore()
            let batch = LocalStore()
            for store in [one, batch] {
                store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "v": .int(0)]))
                store.applyChange(ChangeEvent(seq: 2, entity: "Note", row_id: "n3", kind: .insert, data: ["id": .string("n3"), "v": .int(0)]))
                store.applyPendingWrite(opId: "op_pre", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["pre": .int(1)]), queuedAt: 50)
                store.optimisticUpdate("Note", id: "n1", ["edit": .int(1)])
            }
            var writes: [(PendingMutation, LocalStore.WriteSource)] = []
            let n = 2 + Int(random() * 10)
            for k in 0..<n {
                let source = sources[Int(random() * 3)]
                let kind = kinds[Int(random() * Double(kinds.count))]
                let rowId = rowIds[Int(random() * Double(rowIds.count))]
                let earlier = writes.filter { $0.0.change.row_id == rowId }
                let id = !earlier.isEmpty && random() < 0.2 ? earlier[Int(random() * Double(earlier.count))].0.id : "op_\(k)"
                let untimed = source == .stored && random() < 0.3
                var m = PendingMutation(id: id, change: ClientChange(entity: "Note", row_id: rowId, kind: kind, data: kind == .delete ? nil : ["f\(k % 4)": .int(Int64(k))]))
                m.queuedAt = untimed ? nil : Double(Int(random() * 100))
                writes.append((m, source))
            }
            for (m, source) in writes { one.applyPendingWrites([m], source: source) }
            var next = 0
            batch.applyPendingWrites(writes.map { $0.0 }, source: { _ in defer { next += 1 }; return writes[next].1 })
            for id in rowIds { XCTAssertEqual(batch.get("Note", id: id), one.get("Note", id: id)) }
        }
    }

    /// Parity with "dropping or acking a queued write keeps an optimistic
    /// edit with the same op id".
    func testDroppingOrAckingAQueuedWriteKeepsAnOptimisticEditWithTheSameOpId() {
        for drop in [true, false] {
            let store = LocalStore()
            store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "v": .int(0)]))
            store.optimisticUpdate("Note", id: "n1", ["edit": .int(1)])
            let local = store.writeIds("Note", id: "n1")[0].opId
            store.applyPendingWrite(opId: local, change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["q": .int(1)]), queuedAt: 1)
            if drop { store.dropWrite("Note", id: "n1", opId: local) } else { store.ackWrite("Note", id: "n1", opId: local, seq: nil) }
            XCTAssertEqual(store.get("Note", id: "n1"), ["id": .string("n1"), "v": .int(0), "edit": .int(1)])
        }
    }

    /// Parity with "rolling back an optimistic insert leaves the order a
    /// later replay gives". A queue time far ahead of the clock gives the
    /// optimistic writes that time.
    func testRollingBackAnOptimisticInsertLeavesTheOrderALaterReplayGives() {
        let far = 20_000_000_000_000.0
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "v": .int(0)]))
        store.applyPendingWrite(opId: "z", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["v": .string("z")]), queuedAt: far, source: .stored)
        store.optimisticInsertWithId("Note", id: "n1", ["v": .string("insert")])
        store.dropWrite("Note", id: "n1", opId: "z")
        store.optimisticUpdate("Note", id: "n1", ["v": .string("edit")])
        let a = ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["v": .string("a")])
        store.applyPendingWrite(opId: "a", change: a, queuedAt: far, source: .forwarded)
        store.rollbackOptimisticInsert("Note", id: "n1")
        let shown = store.get("Note", id: "n1")
        // Applying `a` again arranges the row's writes again.
        store.applyPendingWrite(opId: "a", change: a, queuedAt: far, source: .forwarded)
        XCTAssertEqual(store.get("Note", id: "n1"), shown)
    }

    /// Parity with the TS store: an empty batch notifies no listener.
    func testAnEmptyBatchOfQueuedWritesNotifiesNoListener() {
        let store = LocalStore()
        let calls = LockedCounter()
        let unsubscribe = store.subscribe { calls.add() }
        defer { unsubscribe() }
        store.applyPendingWrites([], source: .stored)
        XCTAssertEqual(calls.value, 0)
    }

    /// Parity with "replaying many stored writes on one row stays fast".
    func testReplayingManyStoredWritesOnOneRowStaysFast() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1")]))
        store.optimisticUpdate("Note", id: "n1", ["edit": .int(1)])
        let writes = (0..<2000).map { i -> PendingMutation in
            var m = PendingMutation(id: "op_\(i)", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["v": .int(Int64(i))]))
            m.queuedAt = Double(i)
            return m
        }
        let started = Date()
        store.applyPendingWrites(writes, source: .stored)
        XCTAssertLessThan(Date().timeIntervalSince(started), 0.5)
        XCTAssertEqual(store.get("Note", id: "n1")?["v"], .int(1999))
        XCTAssertEqual(store.get("Note", id: "n1")?["edit"], .int(1))
        // A row inserted offline, then updated many times.
        var insert = PendingMutation(id: "op_ins", change: ClientChange(entity: "Note", row_id: "n2", kind: .insert, data: ["id": .string("n2")]))
        insert.queuedAt = -1
        let offline = [insert] + writes.map { m -> PendingMutation in
            var copy = PendingMutation(id: m.id + "_2", change: ClientChange(entity: "Note", row_id: "n2", kind: .update, data: m.change.data))
            copy.queuedAt = m.queuedAt
            return copy
        }
        let again = Date()
        store.applyPendingWrites(offline, source: .stored)
        XCTAssertLessThan(Date().timeIntervalSince(again), 0.5)
        XCTAssertEqual(store.get("Note", id: "n2")?["v"], .int(1999))
    }

    /// Parity with "a forwarded write queued before an optimistic edit was
    /// made goes under it", "... after ... goes over it", and "a local
    /// write made after an optimistic edit stays over it when a forwarded
    /// write is queued earlier".
    func testAForwardedWriteGoesUnderAnEditMadeAfterItWasQueued() {
        let now = Date().timeIntervalSince1970 * 1000
        func storeWithEdit() -> LocalStore {
            let store = LocalStore()
            store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("server")]))
            store.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
            return store
        }
        func forwarded(_ title: String, at: Double) -> PendingMutation {
            var m = PendingMutation(id: "op_f", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string(title), "flag": .bool(true)]))
            m.queuedAt = at
            return m
        }
        let older = storeWithEdit()
        older.applyPendingWrites([forwarded("older", at: now - 10_000)], source: .forwarded)
        XCTAssertEqual(older.get("Note", id: "n1")?["title"], .string("optimistic"))
        XCTAssertEqual(older.get("Note", id: "n1")?["flag"], .bool(true))

        let newer = storeWithEdit()
        newer.applyPendingWrites([forwarded("newer", at: now + 10_000)], source: .forwarded)
        XCTAssertEqual(newer.get("Note", id: "n1")?["title"], .string("newer"))

        let capped = storeWithEdit()
        capped.applyPendingWrite(opId: "op_l", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("local")]), queuedAt: now - 20_000)
        capped.applyPendingWrites([forwarded("older", at: now - 10_000)], source: .forwarded)
        XCTAssertEqual(capped.get("Note", id: "n1")?["title"], .string("older"))
    }

    /// Parity with "a forwarded write does not move an optimistic edit
    /// under stored writes".
    func testAForwardedWriteDoesNotMoveTheEditUnderStoredWrites() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("base")]), queuedAt: 1)
        store.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
        var forwarded = PendingMutation(id: "op_f", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("forwarded")]))
        forwarded.queuedAt = 3
        var stored = PendingMutation(id: "op_s", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("stored")]))
        stored.queuedAt = 5
        store.applyPendingWrites([forwarded, stored], source: { $0.id == "op_s" ? .stored : .forwarded })
        XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("optimistic"))
    }

    /// Parity with "an optimistic edit keeps its place when a queued write
    /// under it leaves".
    func testAnOptimisticEditKeepsItsPlaceWhenAQueuedWriteLeaves() {
        for drop in [true, false] {
            let store = LocalStore()
            store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("base")]), queuedAt: 1)
            store.applyPendingWrite(opId: "op_u", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["flag": .bool(true)]), queuedAt: 5)
            store.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
            var forwarded = PendingMutation(id: "op_f", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("forwarded")]))
            forwarded.queuedAt = 3
            store.applyPendingWrites([forwarded], source: .forwarded)
            XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("optimistic"))
            if drop {
                store.dropWrite("Note", id: "n1", opId: "op_u")
            } else {
                store.ackWrite("Note", id: "n1", opId: "op_u", seq: nil)
            }
            XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("optimistic"), "drop: \(drop)")
        }
    }

    /// Parity with "a forwarded write that arrives after a write under an
    /// optimistic edit left goes under the edit" and "an optimistic edit
    /// keeps its place when a stored write applied after it leaves".
    func testAnOptimisticEditKeepsItsPlaceAcrossLeavingWrites() {
        func update(_ id: String, _ data: Row, _ at: Double) -> PendingMutation {
            var m = PendingMutation(id: id, change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: data))
            m.queuedAt = at
            return m
        }
        let insert = ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("base")])

        let late = LocalStore()
        late.applyPendingWrite(opId: "op_i", change: insert, queuedAt: 1)
        late.applyPendingWrites([update("op_u", ["flag": .bool(true)], 5)])
        late.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
        late.dropWrite("Note", id: "n1", opId: "op_u")
        late.applyPendingWrites([update("op_f", ["title": .string("forwarded")], 3)], source: .forwarded)
        XCTAssertEqual(late.get("Note", id: "n1")?["title"], .string("optimistic"))

        let stored = LocalStore()
        stored.applyPendingWrite(opId: "op_i", change: insert, queuedAt: 1)
        stored.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
        stored.applyPendingWrites(
            [update("op_f", ["title": .string("forwarded")], 3), update("op_s", ["flag": .bool(true)], 5)],
            source: { $0.id == "op_s" ? .stored : .forwarded })
        XCTAssertEqual(stored.get("Note", id: "n1")?["title"], .string("optimistic"))
        stored.dropWrite("Note", id: "n1", opId: "op_s")
        XCTAssertEqual(stored.get("Note", id: "n1")?["title"], .string("optimistic"))
    }

    /// Parity with "a local write made after a stored write left still goes
    /// over an optimistic row".
    func testALocalWriteAfterAStoredWriteLeftGoesOverTheOptimisticRow() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["title": .string("draft")])
        store.applyPendingWrite(opId: "op_s", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string("stored")]), queuedAt: 9, source: .stored)
        store.dropWrite("Note", id: "n1", opId: "op_s")
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete), queuedAt: 5)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "releasing many acknowledged writes under many
    /// optimistic writes stays fast".
    func testReleasingManyAckedWritesUnderManyOptimisticWritesStaysFast() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "n": .int(0)]), queuedAt: 1)
        func opId(_ i: Int) -> String { "op_" + String(repeating: "0", count: 5 - String(i).count) + String(i) }
        let n = 2000
        for i in 0..<n {
            store.applyPendingWrite(opId: opId(i), change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["n": .int(Int64(i))]), queuedAt: Double(2 + i))
        }
        for i in 0..<n { store.optimisticUpdate("Note", id: "n1", ["o": .int(Int64(i))]) }
        for i in 0..<n { store.ackWrite("Note", id: "n1", opId: opId(i), seq: 10) }
        let started = Date()
        store.releaseAcked(10)
        let elapsed = Date().timeIntervalSince(started) * 1000
        XCTAssertLessThan(elapsed, 50, "release took \(elapsed) ms")
        XCTAssertEqual(store.get("Note", id: "n1")?["o"], .int(Int64(n - 1)))
    }

    /// Parity with "a stored write kept over an optimistic edit by a local
    /// write still holds when it leaves". The first application of the
    /// stored write already shows the right row.
    func testAStoredWriteKeptByALocalWriteStillHoldsWhenItLeaves() {
        func update(_ id: String, _ data: Row, _ at: Double) -> PendingMutation {
            var m = PendingMutation(id: id, change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: data))
            m.queuedAt = at
            return m
        }
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1"), "title": .string("base")]), queuedAt: 1)
        store.optimisticUpdate("Note", id: "n1", ["title": .string("optimistic")])
        store.applyPendingWrites([update("op_u", ["flag": .int(1)], 5)])
        store.applyPendingWrites([update("op_f", ["title": .string("forwarded")], 3)], source: .forwarded)
        store.applyPendingWrites([update("op_s", ["flag": .int(2)], 9)], source: .stored)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("optimistic"))
        store.dropWrite("Note", id: "n1", opId: "op_s")
        XCTAssertEqual(store.get("Note", id: "n1")?["title"], .string("optimistic"))
    }

    /// Parity with "a timed write applied again without a time keeps its
    /// place".
    func testATimedWriteAppliedAgainWithoutATimeKeepsItsPlace() {
        let store = LocalStore()
        let insert = ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:])
        store.applyPendingWrite(opId: "a_insert", change: insert, queuedAt: 7, restored: true)
        store.applyPendingWrite(opId: "b_delete", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete), queuedAt: 7, restored: true)
        store.applyPendingWrite(opId: "a_insert", change: insert, restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "clearing the replica resets the store's queue clock" and
    /// "the store orders any finite queue time".
    func testClearResetsTheStoreClockAndAnyFiniteTimeOrders() {
        let store = LocalStore()
        var insert = PendingMutation(id: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]))
        insert.queuedAt = nil
        var delete = PendingMutation(id: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        delete.queuedAt = 10
        store.applyPendingWrites([insert, delete], restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
        store.clearAll()
        store.applyPendingWrites([insert, delete], restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))

        let low = LocalStore()
        var lowInsert = PendingMutation(id: "z_insert", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]))
        lowInsert.queuedAt = -4_503_599_627_370_497
        var lowDelete = PendingMutation(id: "a_delete", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        lowDelete.queuedAt = -4_503_599_627_370_496
        low.applyPendingWrites([lowInsert, lowDelete], restored: true)
        XCTAssertNil(low.get("Note", id: "n1"))

        // Parity with "untimed writes keep first-apply order after the
        // largest finite time" and "untimed writes follow every earlier
        // queued write at any finite time".
        for topAt in [4_503_599_627_370_496, 4_503_599_627_370_497, Double.greatestFiniteMagnitude] {
            let top = LocalStore()
            top.applyPendingWrite(opId: "op_top", change: ClientChange(entity: "Note", row_id: "o", kind: .insert, data: [:]), queuedAt: topAt, restored: true)
            top.applyPendingWrite(opId: "z_insert", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]), restored: true)
            top.applyPendingWrite(opId: "a_delete", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete), restored: true)
            XCTAssertNil(top.get("Note", id: "n1"), "\(topAt)")
            let row = LocalStore()
            row.applyPendingWrite(opId: "z_insert", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]), queuedAt: topAt, restored: true)
            row.applyPendingWrite(opId: "a_delete", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete), restored: true)
            XCTAssertNil(row.get("Note", id: "n1"), "\(topAt)")
        }
    }

    /// Parity with "a restored batch applied twice keeps the times it gave
    /// untimed writes".
    func testARestoredBatchAppliedTwiceKeepsItsTimes() {
        let store = LocalStore()
        var insert = PendingMutation(id: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: [:]))
        insert.queuedAt = nil
        var delete = PendingMutation(id: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        delete.queuedAt = 10
        store.applyPendingWrites([insert, delete], restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
        store.applyPendingWrites([insert, delete], restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "many optimistic updates to one row stay fast".
    func testManyOptimisticUpdatesToOneRowStayFast() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["n": 0])
        let started = Date()
        for i in 1...3000 { store.optimisticUpdate("Note", id: "n1", ["n": .int(Int64(i))]) }
        XCTAssertLessThan(Date().timeIntervalSince(started), 1.5)
        XCTAssertEqual(store.get("Note", id: "n1")?["n"], .int(3000))
    }

    /// Parity with "queued writes after an optimistic row apply over it".
    func testQueuedWritesAfterAnUnqueuedRowApplyOverIt() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["title": "draft"])
        store.applyPendingWrite(opId: "op_u", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "edited"]))
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "edited"])
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Queued writes apply in queue order (`queuedAt`), whatever order they
    /// are applied in.
    func testQueuedWritesApplyInQueueOrder() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "a"]))
        store.applyPendingWrite(opId: "op_new", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "new"]), queuedAt: 2)
        store.applyPendingWrite(opId: "op_old", change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "old"]), queuedAt: 1)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "new")
    }

    /// Applying the queue again keeps a newer write made outside the queue
    /// on top.
    func testApplyingTheQueueAgainKeepsANewerUnqueuedWrite() {
        let store = LocalStore()
        let insert = ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "queued"])
        store.applyPendingWrite(opId: "op_i", change: insert, queuedAt: 1)
        store.optimisticDelete("Note", id: "n1")
        store.applyPendingWrite(opId: "op_i", change: insert, queuedAt: 2, restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "writes outside the queue apply over a queued write
    /// applied before them".
    func testUnqueuedWritesApplyOverAQueuedWriteAppliedBeforeThem() {
        let store = LocalStore()
        store.applyPendingWrite(opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "queued"]))
        store.optimisticUpdate("Note", id: "n1", ["title": "later"])
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "later"])
        store.optimisticDelete("Note", id: "n1")
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "writes outside the queue apply over queued writes
    /// restored after them".
    func testUnqueuedWritesApplyOverQueuedWritesRestoredAfterThem() {
        let store = LocalStore()
        store.optimisticDelete("Note", id: "n1")
        store.applyPendingWrite(
            opId: "op_i", change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "stored"]),
            queuedAt: 1, restored: true)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "queued writes after an optimistic row apply over it".
    func testQueuedWritesAfterAnOptimisticRowApplyOverIt() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["title": "draft"])
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Note", row_id: "n1", kind: .delete), queuedAt: 1)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// A reconcile whose fetch ran out of pages removes no row. Parity with
    /// the TS truncated fetch.
    func testATruncatedReconcileRemovesNoRow() async throws {
        let server = Server()
        await server.pageForever("Big")
        let (engine, _) = await makeEngine(server)
        await engine.refreshResolvedSession()
        let store = await engine.store
        store.applyChange(ChangeEvent(seq: 1, entity: "Big", row_id: "b1", kind: .insert, data: ["x": 1]))
        await engine.reconcile(["Big"])
        XCTAssertNotNil(store.get("Big", id: "b1"))
    }

    // MARK: P1-3 — a transient push failure retries with backoff

    func testTransientPushFailureRetries() async throws {
        let server = Server()
        await server.primePush([503])
        let (engine, _) = await makeEngine(server)
        // Writes push once the session is known (owner check).
        await engine.refreshResolvedSession()
        await engine.pull()
        let id = try await engine.insert("Todo", ["title": "offline"])
        // First push failed (503) and nothing else drives a retry in
        // WS/SSE mode — the engine's own backoff must.
        let v1 = await server.pushCount()
        XCTAssertEqual(v1, 1)
        let v2 = await server.rows["Todo"]?.count ?? 0
        XCTAssertEqual(v2, 0)
        let v3 = await engine.mutations.pending().count
        XCTAssertEqual(v3, 1, "still queued, ghost kept")
        try await Task.sleep(nanoseconds: 1_500_000_000)
        let v4 = await server.pushCount()
        XCTAssertGreaterThanOrEqual(v4, 2, "retried after ~1s")
        let v5 = await server.rows["Todo"]?[id]
        XCTAssertNotNil(v5)
        let v6 = await engine.mutations.pending().count
        XCTAssertEqual(v6, 0)
    }

    // MARK: P1-4 — row-revoked and session-changed envelopes

    func testRowRevokedFrameRemovesTheRowAndBlocksStaleReplay() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "visible"]))
        let (engine, _) = await makeEngine(server)
        await engine.pull()
        let store = await engine.store
        XCTAssertNotNil(store.get("Note", id: "n1"))

        await engine.handleTextFrame(#"{"type":"row-revoked","entity":"Note","row_id":"n1","seq":9}"#)
        XCTAssertNil(store.get("Note", id: "n1"))
        // A stale insert below the revocation seq must not resurrect it.
        await engine.handleTextFrame(#"{"type":"change","seq":1,"entity":"Note","row_id":"n1","kind":"insert","data":{"id":"n1","title":"STALE"}}"#)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    func testSessionChangedFrameRefreshesTheSession() async throws {
        let server = Server()
        let (engine, _) = await makeEngine(server)
        await engine.refreshResolvedSession()
        let before = await server.meCount()
        await engine.handleTextFrame(#"{"type":"session-changed"}"#)
        let v7 = await server.meCount()
        XCTAssertEqual(v7, before + 1, "the envelope re-reads /api/auth/me")
    }

    // MARK: P1-5 — tenant flip verdicts

    func testFirstTenantResolutionKeepsTheReplicaAndPulls() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "keep"]))
        let (engine, _) = await makeEngine(server)
        await engine.refreshResolvedSession() // tenant: null observed
        await engine.pull()
        let sincesBefore = await server.pullSinces

        // null → X: the engine started before select-org landed. The
        // cached rows ARE for this tenant, so no wipe, just a pull.
        await server.setMe(userId: "u1", tenantId: "org-a")
        await engine.refreshResolvedSession()
        let store = await engine.store
        XCTAssertNotNil(store.get("Note", id: "n1"), "first resolution must not wipe")
        let sinces = await server.pullSinces
        XCTAssertEqual(sinces.count, sincesBefore.count + 1, "a pull ran after the flip")
        XCTAssertEqual(sinces.last, 5, "delta pull from the kept cursor, not a from-zero snapshot")
        let v8 = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(v8, "org-a")
    }

    func testTenantFlipWipesTheReplicaAndRepullsFromZero() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "org-a row"]))
        await server.setMe(userId: "u1", tenantId: "org-a")
        let (engine, _) = await makeEngine(server)
        await engine.refreshResolvedSession()
        await engine.pull()
        let v9 = await engine.currentCursor().last_seq
        XCTAssertEqual(v9, 5)
        // Queue an offline write under org-a: it is held in org-b and sent
        // after a switch back to org-a.
        await server.primePush([503])
        _ = try await engine.insert("Note", ["title": "draft"])
        let v10 = await engine.mutations.pending().count
        XCTAssertEqual(v10, 1)

        await server.setMe(userId: "u1", tenantId: "org-b")
        await engine.refreshResolvedSession()
        let sinces = await server.pullSinces
        XCTAssertEqual(sinces.last, 0, "X → Y wipes and re-pulls from zero")
        let v12 = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(v12, "org-b")
        // Let the retry timer from the primed 503 fire: the org-a write is
        // held, not sent to org-b, and not shown there.
        try await Task.sleep(nanoseconds: 1_200_000_000)
        let held = await engine.mutations.pending().count
        XCTAssertEqual(held, 1, "the outgoing tenant's queued write is held")
        let sentInB = await server.rows["Note"]?.values.contains { $0["title"] == .string("draft") } ?? false
        XCTAssertFalse(sentInB)
        let shownInB = await engine.store.list("Note").contains { $0["title"] == .string("draft") }
        XCTAssertFalse(shownInB, "org-b does not show the org-a write")

        await server.setMe(userId: "u1", tenantId: "org-a")
        await engine.refreshResolvedSession()
        await engine.push()
        let left = await engine.mutations.pending().count
        XCTAssertEqual(left, 0, "the write goes after a switch back to org-a")
        let sentInA = await server.rows["Note"]?.values.contains { $0["title"] == .string("draft") } ?? false
        XCTAssertTrue(sentInA)
    }

    func testTenantFlipWithResetDisabledKeepsRowsAndReconciles() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "shared"]))
        await server.setMe(userId: "u1", tenantId: "org-a")
        let (engine, _) = await makeEngine(server, resetOnTenantFlip: false)
        await engine.refreshResolvedSession()
        await engine.pull()

        await server.setMe(userId: "u1", tenantId: "org-b")
        await engine.refreshResolvedSession()
        let store = await engine.store
        XCTAssertNotNil(store.get("Note", id: "n1"), "membership-scoped: rows survive the org switch")
        let v13 = await server.pullSinces.last
        XCTAssertEqual(v13, 5, "delta pull, no snapshot")
        let v14 = await server.paths(startingWith: "/api/entities/").isEmpty
        XCTAssertFalse(v14,
                       "a reconcile sweep picks up rows of the org the user just joined")
    }

    // MARK: P1-6 — the poll tick does not reconcile

    func testPollTickPushesAndPullsWithoutReconciling() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "a"]))
        let (engine, _) = await makeEngine(server, transport: .poll, pollInterval: 0.05)
        await engine.start()
        try await Task.sleep(nanoseconds: 400_000_000)
        await engine.stop()
        let pulls = await server.pullSinces.count
        XCTAssertGreaterThanOrEqual(pulls, 3, "the tick keeps pulling")
        let v15 = await server.paths(startingWith: "/api/entities/").isEmpty
        XCTAssertTrue(v15,
                      "no per-entity refetch on every tick (that re-downloaded every table)")
    }

    // MARK: F4 parity — an identity flip cycles the live socket

    func testIdentityFlipReconnectsTheWebSocketWithTheNewToken() async throws {
        let server = Server()
        let log = SocketLog()
        let (engine, client) = await makeEngine(server, transport: .websocket) { _, token in
            log.record(token)
            return IdleSocket()
        }
        await engine.start()
        XCTAssertEqual(log.count, 1)
        XCTAssertEqual(log.tokens.first ?? nil, "tok1")

        await client.setSession(token: "tok2")
        await engine.pull() // the token-flip path
        try await Task.sleep(nanoseconds: 200_000_000)
        XCTAssertEqual(log.count, 2, "exactly one new socket: the cycled connect, no reconnect storm")
        XCTAssertEqual(log.tokens.last ?? nil, "tok2", "the new socket binds the new identity")
        await engine.stop()
    }

    // MARK: P1-1 — pull apply is seq-monotonic

    func testPullDoesNotReapplyAnAlreadySeenSeq() async throws {
        let server = Server()
        await server.seed(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .insert, data: ["title": "server"]))
        let (engine, _) = await makeEngine(server)
        await engine.pull()
        let store = await engine.store
        // A local edit newer than seq 5 that the server has not echoed yet.
        store.optimisticUpdate("Note", id: "n1", ["title": "local-newer"])
        // A retransmit of seq 5 (WS + pull window overlap) must not clobber it.
        await engine.handleTextFrame(#"{"type":"change","seq":5,"entity":"Note","row_id":"n1","kind":"insert","data":{"id":"n1","title":"server"}}"#)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "local-newer")
    }
}

private func anyJSON(_ v: JSONValue) -> Any {
    switch v {
    case .null: return NSNull()
    case .bool(let b): return b
    case .int(let i): return i
    case .double(let d): return d
    case .string(let s): return s
    case .array(let a): return a.map(anyJSON)
    case .object(let o): return o.mapValues(anyJSON)
    }
}

/// A call count a `@Sendable` listener can add to.
final class LockedCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    func add() { lock.lock(); count += 1; lock.unlock() }
    var value: Int { lock.lock(); defer { lock.unlock() }; return count }
}
