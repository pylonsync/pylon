import XCTest
import PylonClient
@testable import PylonSync

/// The stored replica is shown only for the session it was stored for.
/// Rows and queued writes read from storage stay off the screen until the
/// stored user and tenant are checked against the first session answer.
/// A mismatch drops them. Offline, they show as the stored identity's.
/// Parity with `packages/sync/src/stored-replica.test.ts`.
final class StoredReplicaTests: XCTestCase {
    typealias Server = SyncEngineParityP1Tests.Server
    typealias Switch = MutationOwnerTests.Switch

    private var paths: [String] = []

    override func tearDown() {
        for path in paths { try? FileManager.default.removeItem(atPath: path) }
        paths = []
        super.tearDown()
    }

    /// A SQLite replica of `identity` with one stored note, `n1`, at cursor 42.
    private func stored(_ identity: StoredIdentity?, legacyUser: String? = nil) async throws -> SQLitePersistence {
        let path = NSTemporaryDirectory() + "pylon_stored_\(UUID().uuidString).db"
        paths.append(path)
        let disk = try SQLitePersistence(path: path)
        try await disk.persist(ChangeEvent(
            seq: 42, entity: "Note", row_id: "n1", kind: .insert,
            data: ["id": "n1", "title": "stored"], timestamp: ""))
        try await disk.saveCursor(SyncCursor(last_seq: 42))
        if let identity { try await disk.saveStoredIdentity(identity) }
        if let legacyUser { try await disk.saveIdentity(legacyUser) }
        return disk
    }

    private func makeEngine(
        _ server: Server,
        persistence: SyncPersistence,
        failSwitch: Switch? = nil,
        resetOnTenantFlip: Bool = true
    ) async -> SyncEngine {
        let mock = MockTransport()
        mock.setHandler { [server] req in
            if req.url?.path == "/api/auth/me", failSwitch?.failMe == true {
                throw URLError(.notConnectedToInternet)
            }
            if failSwitch?.failMe == true, req.url?.path == "/api/sync/pull" {
                throw URLError(.notConnectedToInternet)
            }
            return try await server.handle(req)
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        var cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        cfg.resetOnTenantFlip = resetOnTenantFlip
        return await SyncEngine(config: cfg, client: client, persistence: persistence)
    }

    private func titles(_ engine: SyncEngine) async -> [String] {
        let store = await engine.store
        return store.list("Note").compactMap { $0["title"]?.stringValue }
    }

    func testRowsStoredForAnotherUserAreDroppedFromScreenAndDisk() async throws {
        let disk = try await stored(StoredIdentity(userId: "u1", tenantId: nil))
        let server = Server()
        await server.setMe(userId: "u2", tenantId: nil)
        let engine = await makeEngine(server, persistence: disk)
        await engine.start()
        let shown = await titles(engine)
        XCTAssertEqual(shown, [])
        let rows = try await disk.loadAllRows()
        XCTAssertNil(rows["Note"]?.first { $0["id"]?.stringValue == "n1" })
        let tag = try await disk.loadStoredIdentity()
        XCTAssertEqual(tag, StoredIdentity(userId: "u2", tenantId: nil))
        await engine.stop()
    }

    func testRowsStoredForTheSessionShowAndTheCursorIsKept() async throws {
        let disk = try await stored(StoredIdentity(userId: "u1", tenantId: "org-a"))
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let engine = await makeEngine(server, persistence: disk)
        await engine.start()
        let shown = await titles(engine)
        XCTAssertEqual(shown, ["stored"])
        let since = await server.pullSinces.first
        XCTAssertEqual(since, 42)
        await engine.stop()
    }

    func testRowsStoredInAnotherTenantAreDroppedUnlessReadsAreMembershipScoped() async throws {
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-b")
        let dropped = await makeEngine(server, persistence: try await stored(StoredIdentity(userId: "u1", tenantId: "org-a")))
        await dropped.start()
        var shown = await titles(dropped)
        XCTAssertEqual(shown, [])
        await dropped.stop()

        let kept = await makeEngine(
            server, persistence: try await stored(StoredIdentity(userId: "u1", tenantId: "org-a")),
            resetOnTenantFlip: false)
        await kept.start()
        shown = await titles(kept)
        XCTAssertEqual(shown, ["stored"])
        await kept.stop()
    }

    func testATagWithNoTenantIsCheckedByItsUserOnly() async throws {
        let disk = try await stored(nil, legacyUser: "u1")
        let server = Server()
        await server.setMe(userId: "u1", tenantId: "org-a")
        let engine = await makeEngine(server, persistence: disk)
        await engine.start()
        let shown = await titles(engine)
        XCTAssertEqual(shown, ["stored"])
        let tag = try await disk.loadStoredIdentity()
        XCTAssertEqual(tag, StoredIdentity(userId: "u1", tenantId: "org-a"))
        await engine.stop()
    }

    func testOfflineTheStoredRowsShowAndAnotherUsersAnswerRemovesThem() async throws {
        let disk = try await stored(StoredIdentity(userId: "u1", tenantId: nil))
        let server = Server()
        await server.setMe(userId: "u2", tenantId: nil)
        let offline = Switch()
        offline.failMe = true
        let engine = await makeEngine(server, persistence: disk, failSwitch: offline)
        await engine.start()
        var shown = await titles(engine)
        XCTAssertEqual(shown, ["stored"])
        // A write made offline is made as the stored identity.
        _ = try? await engine.insert("Note", ["title": "offline"])
        let m = await engine.mutations.pending().first { $0.change.data?["title"]?.stringValue == "offline" }
        XCTAssertEqual(m?.owner, "u1")
        XCTAssertEqual(m?.ownerKnown, true)
        XCTAssertEqual(m?.tenantKnown, true)

        offline.failMe = false
        await engine.notifySessionChanged()
        try await Task.sleep(nanoseconds: 100_000_000)
        shown = await titles(engine)
        XCTAssertEqual(shown, [])
        let pushed = await server.rows["Note"] ?? [:]
        XCTAssertTrue(pushed.isEmpty, "u1's offline write is not sent as u2")
        await engine.stop()
    }

    func testAStoredWriteOfTheStoredUserIsNotShownOrSentForAnotherUser() async throws {
        let disk = try await stored(StoredIdentity(userId: "u1", tenantId: nil))
        var op = PendingMutation(
            id: "op-1",
            change: ClientChange(entity: "Note", row_id: "n2", kind: .insert,
                                 data: ["id": "n2", "title": "u1's draft"], op_id: "op-1"))
        op.owner = "u1"
        op.ownerKnown = true
        op.tenantKnown = true
        try await disk.saveAll([op])
        let server = Server()
        await server.setMe(userId: "u2", tenantId: nil)
        let engine = await makeEngine(server, persistence: disk)
        await engine.start()
        try await Task.sleep(nanoseconds: 100_000_000)
        let shown = await titles(engine)
        XCTAssertEqual(shown, [])
        let pushed = await server.rows["Note"] ?? [:]
        XCTAssertNil(pushed["n2"])
        await engine.stop()
    }

    /// SQLite persistence whose identity save fails for `failFor`.
    final class FailingTagPersistence: SyncPersistence, @unchecked Sendable {
        let inner: SQLitePersistence
        let failFor: String
        init(_ inner: SQLitePersistence, failFor: String) { self.inner = inner; self.failFor = failFor }
        struct SaveFailed: Error {}
        func saveStoredIdentity(_ identity: StoredIdentity) async throws {
            if identity.userId == failFor { throw SaveFailed() }
            try await inner.saveStoredIdentity(identity)
        }
        func loadStoredIdentity() async throws -> StoredIdentity? { try await inner.loadStoredIdentity() }
        func clearRows() async throws { try await inner.clearRows() }
        func loadAllRows() async throws -> [String: [Row]] { try await inner.loadAllRows() }
        func loadCursor() async throws -> SyncCursor? { try await inner.loadCursor() }
        func saveCursor(_ cursor: SyncCursor) async throws { try await inner.saveCursor(cursor) }
        func persist(_ change: ChangeEvent) async throws { try await inner.persist(change) }
        func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {
            try await inner.persistBatch(changes, cursor: cursor)
        }
        func saveAll(_ mutations: [PendingMutation]) async throws { try await inner.saveAll(mutations) }
        func loadAll() async throws -> [PendingMutation] { try await inner.loadAll() }
    }

    func testRowsAreNotSavedUnderATagStorageDidNotConfirm() async throws {
        let inner = try await stored(StoredIdentity(userId: "u1", tenantId: nil))
        let disk = FailingTagPersistence(inner, failFor: "u2")
        let server = Server()
        await server.setMe(userId: "u1", tenantId: nil)
        let engine = await makeEngine(server, persistence: disk)
        await engine.start()
        await server.setMe(userId: "u2", tenantId: nil)
        await server.seed(ChangeEvent(
            seq: 50, entity: "Note", row_id: "b1", kind: .insert,
            data: ["id": "b1", "title": "u2's"], timestamp: ""))
        await engine.notifySessionChanged()
        await engine.waitForPersistIdle()
        let shown = await titles(engine)
        XCTAssertTrue(shown.contains("u2's"))
        let rows = try await inner.loadAllRows()
        XCTAssertNil(rows["Note"]?.first { $0["id"]?.stringValue == "b1" }, "u2's row is not stored under u1's tag")
        let tag = try await inner.loadStoredIdentity()
        XCTAssertEqual(tag?.userId, "u1")
        await engine.stop()
    }
}
