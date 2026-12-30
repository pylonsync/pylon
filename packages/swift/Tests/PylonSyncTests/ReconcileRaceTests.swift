import XCTest
import PylonClient
@testable import PylonSync

/// Change events that arrive while a reconcile fetch is in flight. Parity
/// with "a reconcile whose fetch raced change events" in
/// `packages/sync/src/reconcile.test.ts`.
///
/// The reconcile used to discard a fetch when any change event arrived
/// during it. An entity that is written all the time (an append-only log)
/// never reconciled. Now the fetch applies, and only the rows those events
/// wrote are left alone: the fetch may have read them before the event.
final class ReconcileRaceTests: XCTestCase {

    final class EngineBox: @unchecked Sendable {
        private let lock = NSLock()
        private var engine: SyncEngine?
        func set(_ e: SyncEngine) { lock.lock(); engine = e; lock.unlock() }
        func get() -> SyncEngine? { lock.lock(); defer { lock.unlock() }; return engine }
    }

    final class UserBox: @unchecked Sendable {
        private let lock = NSLock()
        private var user = "u1"
        func set(_ u: String) { lock.lock(); user = u; lock.unlock() }
        func get() -> String { lock.lock(); defer { lock.unlock() }; return user }
    }

    final class Counter: @unchecked Sendable {
        private let lock = NSLock()
        private var n = 0
        func bump() { lock.lock(); n += 1; lock.unlock() }
        var value: Int { lock.lock(); defer { lock.unlock() }; return n }
    }

    /// An engine whose server answers `rows` for a Folder reconcile fetch,
    /// after delivering `frames` to the engine as live change events.
    private func makeEngine(
        rows: [[String: Any]],
        frames: [String],
        fetches: Counter,
        resetDuringFetch: Bool = false,
        sessionChangeDuringFirstFetch: Bool = false
    ) async -> SyncEngine {
        let box = EngineBox()
        let user = UserBox()
        let mock = MockTransport()
        mock.setHandler { req in
            let path = req.url?.path ?? ""
            switch path {
            case "/api/auth/me":
                let body: [String: Any] = [
                    "user_id": user.get(), "tenant_id": NSNull(), "is_admin": false, "roles": [],
                ]
                return (200, try JSONSerialization.data(withJSONObject: body))
            case "/api/sync/pull":
                let resp: [String: Any] = ["changes": [], "cursor": ["last_seq": 0], "has_more": false]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            case "/api/entities/Folder/cursor":
                fetches.bump()
                if let engine = box.get() {
                    for frame in frames { await engine.handleTextFrame(frame) }
                    if resetDuringFetch { await engine.resetReplica(wipeMutations: false) }
                    if sessionChangeDuringFirstFetch && fetches.value == 1 {
                        user.set("u2")
                        await engine.refreshResolvedSession()
                    }
                }
                let resp: [String: Any] = ["data": rows, "has_more": false, "next_cursor": NSNull()]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            default:
                return (404, Data("{}".utf8))
            }
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        let engine = await SyncEngine(config: cfg, client: client)
        await engine.refreshResolvedSession()
        await engine.pull()
        box.set(engine)
        return engine
    }

    private func frame(_ seq: Int, _ kind: String, _ id: String, name: String? = nil) -> String {
        let data = name.map { #","data":{"id":"\#(id)","name":"\#($0)"}"# } ?? ""
        return #"{"seq":\#(seq),"entity":"Folder","row_id":"\#(id)","kind":"\#(kind)"\#(data)}"#
    }

    private func names(_ engine: SyncEngine) async -> [String: String] {
        let store = await engine.store
        var out: [String: String] = [:]
        for row in store.list("Folder") {
            guard case let .string(id)? = row["id"] else { continue }
            if case let .string(name)? = row["name"] { out[id] = name } else { out[id] = "" }
        }
        return out
    }

    func testAFetchThatRacedAChangeAppliesAtOnce() async throws {
        let fetches = Counter()
        let engine = await makeEngine(
            rows: [["id": "f1", "name": "Team"]],
            frames: [frame(1, "insert", "other", name: "Other")],
            fetches: fetches)
        await engine.reconcile(["Folder"])
        let got = await names(engine)
        XCTAssertEqual(got, ["f1": "Team", "other": "Other"])
        XCTAssertEqual(fetches.value, 1)
    }

    func testARowAnEventUpdatedDuringTheFetchKeepsTheEventsValue() async throws {
        let fetches = Counter()
        // The server read f1 before the update, so the fetch carries the old name.
        let engine = await makeEngine(
            rows: [["id": "f1", "name": "Old"], ["id": "f2", "name": "Second"]],
            frames: [frame(2, "update", "f1", name: "New")],
            fetches: fetches)
        await engine.handleTextFrame(frame(1, "insert", "f1", name: "Old"))
        await engine.reconcile(["Folder"])
        let got = await names(engine)
        XCTAssertEqual(got, ["f1": "New", "f2": "Second"])
    }

    func testARowAnEventInsertedDuringTheFetchIsNotRemovedAndAStaleRowIs() async throws {
        let fetches = Counter()
        // The insert landed after the server read past its position.
        let engine = await makeEngine(
            rows: [],
            frames: [frame(2, "insert", "fresh", name: "Fresh")],
            fetches: fetches)
        await engine.handleTextFrame(frame(1, "insert", "stale", name: "Deleted on the server"))
        await engine.reconcile(["Folder"])
        let got = await names(engine)
        XCTAssertEqual(got, ["fresh": "Fresh"])
    }

    func testARowAnEventDeletedDuringTheFetchIsNotBroughtBack() async throws {
        let fetches = Counter()
        // The server read f1 before the delete.
        let engine = await makeEngine(
            rows: [["id": "f1", "name": "Team"]],
            frames: [frame(2, "delete", "f1")],
            fetches: fetches)
        await engine.handleTextFrame(frame(1, "insert", "f1", name: "Team"))
        await engine.reconcile(["Folder"])
        let got = await names(engine)
        XCTAssertEqual(got, [:])
    }

    func testARowRevokedDuringTheFetchIsNotPutBack() async throws {
        let fetches = Counter()
        // The server read f1 before it revoked it. A later event for another
        // row moves the cursor past the revocation.
        let engine = await makeEngine(
            rows: [["id": "f1", "name": "Team"], ["id": "f2", "name": "Second"]],
            frames: [
                #"{"type":"row-revoked","entity":"Folder","row_id":"f1","seq":2}"#,
                frame(3, "insert", "f3", name: "Third"),
            ],
            fetches: fetches)
        // Event 3 comes from a connection that keeps the order.
        await engine.assumeOrderedConnection()
        await engine.handleTextFrame(frame(1, "insert", "f1", name: "Team"))
        await engine.reconcile(["Folder"])
        let got = await names(engine)
        XCTAssertEqual(got, ["f2": "Second", "f3": "Third"])
    }

    /// Parity with "an entity whose fetch a session change cut off is
    /// reconciled again" in reconcile.test.ts.
    func testAnEntityWhoseFetchASessionChangeCutOffIsFetchedAgain() async throws {
        let fetches = Counter()
        let engine = await makeEngine(
            rows: [["id": "f1", "name": "a"]], frames: [], fetches: fetches,
            sessionChangeDuringFirstFetch: true)
        await engine.reconcile(["Folder"])
        XCTAssertEqual(fetches.value, 2)
    }

    /// Parity with "a scoped reconcile does not hold back a full one".
    func testAScopedReconcileDoesNotHoldBackAFullOne() async throws {
        let fetches = Counter()
        let engine = await makeEngine(rows: [["id": "f1", "name": "a"]], frames: [], fetches: fetches)
        await engine.reconcile(["Folder"])
        XCTAssertEqual(fetches.value, 1)
        await engine.reconcile()
        XCTAssertEqual(fetches.value, 2)
    }

    /// A requested entity with no local rows and no observer keeps its
    /// retry when a full sweep is queued behind the cut-off fetch.
    func testARequestedEntityCutOffBySessionIsFetchedWithAQueuedFullSweep() async throws {
        let box = EngineBox()
        let user = UserBox()
        let ghostFetches = Counter()
        let mock = MockTransport()
        mock.setHandler { req in
            let path = req.url?.path ?? ""
            switch path {
            case "/api/auth/me":
                let body: [String: Any] = [
                    "user_id": user.get(), "tenant_id": NSNull(), "is_admin": false, "roles": [],
                ]
                return (200, try JSONSerialization.data(withJSONObject: body))
            case "/api/sync/pull":
                let resp: [String: Any] = ["changes": [], "cursor": ["last_seq": 0], "has_more": false]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            case "/api/entities/Ghost/cursor":
                ghostFetches.bump()
                if ghostFetches.value == 1, let engine = box.get() {
                    user.set("u2")
                    await engine.refreshResolvedSession()
                    // A full sweep asked for while this fetch runs; the fetch
                    // returns once it is queued.
                    Task { await engine.reconcile() }
                    var queued = false
                    for _ in 0..<400 {
                        queued = await engine.pendingFullReconcile
                        if queued { break }
                        try? await Task.sleep(nanoseconds: 5_000_000)
                    }
                    XCTAssertTrue(queued, "full sweep queued")
                }
                let resp: [String: Any] = ["data": [], "has_more": false, "next_cursor": NSNull()]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            default:
                return (404, Data("{}".utf8))
            }
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        let engine = await SyncEngine(config: cfg, client: client)
        await engine.refreshResolvedSession()
        await engine.pull()
        box.set(engine)
        await engine.reconcile(["Ghost"])
        XCTAssertEqual(ghostFetches.value, 2)
    }

    /// Parity with "a delete the server confirms as replayed does not block
    /// a later insert of the id" in conflict-detection.test.ts.
    func testADeleteConfirmedAsReplayedDoesNotBlockALaterInsert() async throws {
        let mock = MockTransport()
        mock.setHandler { req in
            switch req.url?.path ?? "" {
            case "/api/auth/me":
                let body: [String: Any] = ["user_id": "u1", "tenant_id": NSNull(), "is_admin": false, "roles": []]
                return (200, try JSONSerialization.data(withJSONObject: body))
            case "/api/sync/pull":
                let resp: [String: Any] = ["changes": [], "cursor": ["last_seq": 0], "has_more": false]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            case "/api/sync/push":
                let body = try JSONSerialization.jsonObject(with: req.httpBody ?? Data()) as? [String: Any]
                let change = (body?["changes"] as? [[String: Any]])?.first ?? [:]
                let result: [String: Any] = [
                    "op_id": change["op_id"] ?? "", "entity": "Note", "row_id": "n1", "kind": "delete",
                    "status": "replayed", "seq": 5,
                ]
                let resp: [String: Any] = [
                    "applied": 0, "deduped": 1, "errors": [], "results": [result], "cursor": ["last_seq": 5],
                ]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            default:
                return (404, Data("{}".utf8))
            }
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        let engine = await SyncEngine(config: cfg, client: client)
        await engine.refreshResolvedSession()
        let store = await engine.store
        store.applyChange(ChangeEvent(
            seq: 1, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": .string("n1"), "title": .string("a")], timestamp: ""))
        try await engine.delete("Note", id: "n1")
        await engine.push()
        store.applyChange(ChangeEvent(
            seq: 6, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": .string("n1"), "title": .string("again")], timestamp: ""))
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "again")
    }

    /// An engine whose server confirms every delete as replayed at
    /// `deleteSeq`, after `pushDelayMs`, and answers a Note reconcile with
    /// `noteRows` after `reconcileDelayMs`.
    private func makeDeleteEngine(
        deleteSeq: Int, pushDelayMs: UInt64 = 0, noteRows: [[String: Any]] = [], reconcileDelayMs: UInt64 = 0
    ) async -> SyncEngine {
        let mock = MockTransport()
        mock.setHandler { req in
            switch req.url?.path ?? "" {
            case "/api/auth/me":
                let body: [String: Any] = ["user_id": "u1", "tenant_id": NSNull(), "is_admin": false, "roles": []]
                return (200, try JSONSerialization.data(withJSONObject: body))
            case "/api/sync/pull":
                let resp: [String: Any] = ["changes": [], "cursor": ["last_seq": 0], "has_more": false]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            case "/api/entities/Note/cursor":
                try? await Task.sleep(nanoseconds: reconcileDelayMs * 1_000_000)
                let resp: [String: Any] = ["data": noteRows, "has_more": false, "next_cursor": NSNull()]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            case "/api/sync/push":
                try? await Task.sleep(nanoseconds: pushDelayMs * 1_000_000)
                let body = try JSONSerialization.jsonObject(with: req.httpBody ?? Data()) as? [String: Any]
                let change = (body?["changes"] as? [[String: Any]])?.first ?? [:]
                let result: [String: Any] = [
                    "op_id": change["op_id"] ?? "", "entity": "Note", "row_id": "n1", "kind": "delete",
                    "status": "replayed", "seq": deleteSeq,
                ]
                let resp: [String: Any] = [
                    "applied": 0, "deduped": 1, "errors": [], "results": [result],
                    "cursor": ["last_seq": deleteSeq],
                ]
                return (200, try JSONSerialization.data(withJSONObject: resp))
            default:
                return (404, Data("{}".utf8))
            }
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        let engine = await SyncEngine(config: cfg, client: client)
        await engine.refreshResolvedSession()
        return engine
    }

    /// Parity with "a rejected edit leaves the fields the server changed
    /// while it was in flight": the engine rebuilds the row on rejection.
    func testARejectedEditKeepsServerFieldsChangedWhileItWasInFlight() async throws {
        let mock = MockTransport()
        mock.setHandler { req in
            switch req.url?.path ?? "" {
            case "/api/auth/me":
                let body: [String: Any] = ["user_id": "u1", "tenant_id": NSNull(), "is_admin": false, "roles": []]
                return (200, try JSONSerialization.data(withJSONObject: body))
            case "/api/sync/push":
                try? await Task.sleep(nanoseconds: 150_000_000)
                return (403, Data(#"{"error":{"code":"FORBIDDEN","message":"denied"}}"#.utf8))
            default:
                return (404, Data("{}".utf8))
            }
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        let engine = await SyncEngine(
            config: SyncEngineConfig(baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60),
            client: client)
        await engine.refreshResolvedSession()
        let store = await engine.store
        store.applyChange(ChangeEvent(
            seq: 1, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": .string("n1"), "title": .string("a"), "done": .bool(false)], timestamp: ""))
        let updating = Task { try? await engine.update("Note", id: "n1", ["title": .string("mine")]) }
        try await Task.sleep(nanoseconds: 30_000_000)
        store.applyChange(ChangeEvent(
            seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["done": .bool(true)], timestamp: ""))
        await updating.value
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "a", "done": true])
    }

    /// A delete confirmed while a reconcile fetch runs: the fetch read the
    /// row before the delete and must not put it back.
    func testAReconcileRunningWhenADeleteIsConfirmedDoesNotRestoreTheRow() async throws {
        let engine = await makeDeleteEngine(
            deleteSeq: 1, noteRows: [["id": "n1", "title": "a"]], reconcileDelayMs: 150)
        let store = await engine.store
        store.applyChange(ChangeEvent(
            seq: 0, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": .string("n1"), "title": .string("a")], timestamp: ""))
        let reconcile = Task { await engine.reconcile(["Note"]) }
        try await Task.sleep(nanoseconds: 30_000_000)
        try await engine.delete("Note", id: "n1")
        await engine.push()
        await reconcile.value
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// A delete confirmed after a replica reset hides the row until the new
    /// replica holds the change, and changes no server row itself.
    func testADeleteConfirmedAfterAReplicaResetWaitsForItsChange() async throws {
        let engine = await makeDeleteEngine(deleteSeq: 5, pushDelayMs: 150)
        let store = await engine.store
        store.applyChange(ChangeEvent(
            seq: 1, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": .string("n1")], timestamp: ""))
        let deleting = Task { try? await engine.delete("Note", id: "n1"); await engine.push() }
        try await Task.sleep(nanoseconds: 30_000_000)
        await engine.resetReplica(wipeMutations: false)
        let fresh = await engine.store
        fresh.applyChange(ChangeEvent(
            seq: 1, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": .string("n1"), "title": .string("new replica")], timestamp: ""))
        await deleting.value
        XCTAssertNil(fresh.get("Note", id: "n1"))
        XCTAssertEqual(fresh.serverGet("Note", id: "n1")?["title"]?.stringValue, "new replica")
        // Another client made the row again after the delete.
        fresh.applyChange(ChangeEvent(
            seq: 6, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": .string("n1"), "title": .string("made again")], timestamp: ""))
        fresh.releaseAcked(6)
        XCTAssertEqual(fresh.get("Note", id: "n1")?["title"]?.stringValue, "made again")
    }

    func testAFetchThatAReplicaResetInterruptedIsNotApplied() async throws {
        let fetches = Counter()
        // The reset wipes the replica; the pull that follows it refills it.
        let engine = await makeEngine(
            rows: [["id": "f1", "name": "From before the reset"]],
            frames: [],
            fetches: fetches,
            resetDuringFetch: true)
        await engine.reconcile(["Folder"])
        let got = await names(engine)
        XCTAssertEqual(got, [:])
    }
}
