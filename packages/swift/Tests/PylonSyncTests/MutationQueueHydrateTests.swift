import XCTest
import PylonClient
import SQLite3
@testable import PylonSync

/// The queue reads its stored entries before it saves anything, and keeps
/// them ahead of writes added while the read was out. Parity with the TS
/// `mutation-queue-hydrate.test.ts`.
final class MutationQueueHydrateTests: XCTestCase {

    /// A store whose read waits for `finishLoad`.
    actor SlowStore: MutationQueuePersistence {
        private var loadWaiter: CheckedContinuation<[PendingMutation], Error>?
        private(set) var saves: [[String]] = []
        func saveAll(_ mutations: [PendingMutation]) async throws { saves.append(mutations.map(\.id)) }
        func loadAll() async throws -> [PendingMutation] {
            try await withCheckedThrowingContinuation { loadWaiter = $0 }
        }
        var loading: Bool { loadWaiter != nil }
        func finishLoad(_ result: Result<[PendingMutation], Error>) {
            loadWaiter?.resume(with: result)
            loadWaiter = nil
        }
    }

    private func stored(_ id: String) -> PendingMutation {
        PendingMutation(id: id, change: ClientChange(entity: "A", row_id: id, kind: .delete, op_id: id))
    }

    private func change(_ id: String) -> ClientChange {
        ClientChange(entity: "A", row_id: id, kind: .delete)
    }

    private func waitForLoad(_ store: SlowStore) async throws {
        for _ in 0..<200 where !(await store.loading) { try await Task.sleep(nanoseconds: 5_000_000) }
    }

    /// Add a write from another task (it returns only after the read) and
    /// wait until the queue holds it.
    private func addDuringRead(_ queue: MutationQueue, _ row: String) async throws -> Task<String, Never> {
        let before = await queue.all().count
        let change = self.change(row)
        let task = Task { await queue.add(change) }
        for _ in 0..<200 where await queue.all().count == before {
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        return task
    }

    func testAWriteAddedDuringTheReadIsSavedAfterTheStoredOnes() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        let add = try await addDuringRead(queue, "new")
        let early = await store.saves
        XCTAssertEqual(early, [], "nothing is saved before the stored queue is read")
        await store.finishLoad(.success([stored("old")]))
        await hydration.value
        let added = await add.value
        let order = await queue.pending().map(\.id)
        XCTAssertEqual(order, ["old", added])
        let last = await store.saves.last
        XCTAssertEqual(last, ["old", added])
    }

    func testAnEmptyStoredQueueStillSavesTheWritesAddedDuringTheRead() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        let add = try await addDuringRead(queue, "new")
        await store.finishLoad(.success([]))
        await hydration.value
        let added = await add.value
        let last = await store.saves.last
        XCTAssertEqual(last, [added])
    }

    func testAWriteAddedDuringTheReadReturnsAfterItIsSaved() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        let add = try await addDuringRead(queue, "new")
        try await Task.sleep(nanoseconds: 20_000_000)
        let saves = await store.saves
        XCTAssertEqual(saves, [], "the write is not on disk yet")
        await store.finishLoad(.success([]))
        let added = await add.value
        let last = await store.saves.last
        XCTAssertEqual(last, [added], "add returned after its save")
        await hydration.value
    }

    func testAWriteAddedDuringTheReadOnTheConstructorPathWaitsForTheRead() async throws {
        let store = SlowStore()
        let queue = MutationQueue(persistence: store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        let add = try await addDuringRead(queue, "new")
        let early = await store.saves
        XCTAssertEqual(early, [])
        await store.finishLoad(.success([stored("old")]))
        await hydration.value
        let added = await add.value
        let last = await store.saves.last
        XCTAssertEqual(last, ["old", added])
    }

    func testAFailedReadLeavesTheStoredQueueAlone() async throws {
        let store = SlowStore()
        let queue = MutationQueue(persistence: store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.failure(URLError(.cannotOpenFile)))
        await hydration.value
        _ = await queue.add(change("new"))
        let saves = await store.saves
        XCTAssertEqual(saves, [])
    }

    func testAWipeAfterAFailedReadClearsTheStoredQueue() async throws {
        let store = SlowStore()
        let queue = MutationQueue(persistence: store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.failure(URLError(.cannotOpenFile)))
        await hydration.value
        _ = await queue.add(change("old identity"))
        await queue.wipeAll()
        let afterWipe = await store.saves.last
        XCTAssertEqual(afterWipe, [])
        // Saves work again: the store now matches the queue.
        let added = await queue.add(change("new identity"))
        let last = await store.saves.last
        XCTAssertEqual(last, [added])
    }

    /// The first save is slow; later ones are fast.
    actor SlowFirstSave: MutationQueuePersistence {
        private var first = true
        private(set) var stored: [String] = []
        func loadAll() async throws -> [PendingMutation] { [] }
        func saveAll(_ mutations: [PendingMutation]) async throws {
            if first {
                first = false
                try await Task.sleep(nanoseconds: 30_000_000)
            }
            stored = mutations.map(\.id)
        }
    }

    func testFullSnapshotSavesLandInTheOrderTheyWereMade() async throws {
        let store = SlowFirstSave()
        let queue = MutationQueue(persistence: store)
        await queue.hydrate()
        let a = change("a")
        let first = Task { await queue.add(a) }
        try await Task.sleep(nanoseconds: 5_000_000)
        let b = await queue.add(change("b"))
        let firstId = await first.value
        let stored = await store.stored
        XCTAssertEqual(stored, [firstId, b])
    }

    func testAStoredEntryThisBuildCannotReadSurvivesTheReadAndLaterSaves() async throws {
        let path = NSTemporaryDirectory() + "pylon_queue_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let disk = try SQLitePersistence(path: path)
        try await disk.saveAll([stored("readable")])
        // A payload from another build that this one cannot decode.
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(path, &db), SQLITE_OK)
        var insert: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(db, "INSERT INTO mutations (id, payload) VALUES ('future', '{\"v\":2}')", -1, &insert, nil), SQLITE_OK)
        XCTAssertEqual(sqlite3_step(insert), SQLITE_DONE)
        sqlite3_finalize(insert)
        sqlite3_close(db)

        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let loaded = await queue.all().map(\.id)
        XCTAssertEqual(loaded, ["readable"])
        _ = await queue.add(change("new"))
        await queue.remove("readable")

        var check: OpaquePointer?
        XCTAssertEqual(sqlite3_open(path, &check), SQLITE_OK)
        defer { sqlite3_close(check) }
        var stmt: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(check, "SELECT id FROM mutations WHERE id = 'future'", -1, &stmt, nil), SQLITE_OK)
        defer { sqlite3_finalize(stmt) }
        XCTAssertEqual(sqlite3_step(stmt), SQLITE_ROW, "the unreadable entry is still stored")
    }

    /// Delta saves in insertion order (like SQLite rowids). `failures`
    /// fails that many writes; `delay` slows the next write.
    actor OrderedStore: IncrementalMutationQueuePersistence {
        private(set) var stored: [PendingMutation] = []
        private(set) var writes = 0
        var failures = 0
        var delay: UInt64 = 0
        func fail(_ n: Int) { failures = n }
        func slowNext(nanos: UInt64) { delay = nanos }
        func put(_ m: PendingMutation) { stored.append(m) }
        private func check() async throws {
            writes += 1
            if delay > 0 {
                let d = delay
                delay = 0
                try await Task.sleep(nanoseconds: d)
            }
            if failures > 0 {
                failures -= 1
                throw NSError(domain: "disk busy", code: 5)
            }
        }
        func saveAll(_ mutations: [PendingMutation]) async throws {
            try await check()
            stored = mutations
        }
        func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws {
            try await check()
            for m in upserts {
                if let i = stored.firstIndex(where: { $0.id == m.id }) { stored[i] = m } else { stored.append(m) }
            }
            stored.removeAll { removedIds.contains($0.id) }
        }
        func loadAll() async throws -> [PendingMutation] { stored }
        var ids: [String] { stored.map(\.id) }
    }

    func testAFailedDeltaWriteIsWrittenAgainByTheNextSaveInQueueOrder() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        await store.fail(1)
        let a = await queue.add(change("a"))
        let b = await queue.add(change("b"))
        let ids = await store.ids
        XCTAssertEqual(ids, [a, b])
    }

    func testAFailureOfASaveStillOutIsRetriedByTheNextSave() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        await store.fail(1)
        await store.slowNext(nanos: 50_000_000)
        let first = Task { await queue.add(self.change("insert")) }
        try await Task.sleep(nanoseconds: 10_000_000)
        let b = await queue.add(change("update"))
        let a = await first.value
        let ids = await store.ids
        XCTAssertEqual(ids, [a, b])
    }

    func testAFailedSaveIsRetriedWithoutAnotherWrite() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        await store.fail(1)
        let a = await queue.add(change("a"))
        let none = await store.ids
        XCTAssertEqual(none, [])
        try await Task.sleep(nanoseconds: 1_200_000_000)
        let ids = await store.ids
        XCTAssertEqual(ids, [a])
    }

    func testAFailedWipeIsRetriedWithoutDeletingAWriteStoredSince() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        _ = await queue.add(change("old user"))
        await store.fail(1)
        await queue.wipeAll()
        // Another process stores a write before the retry.
        await store.put(stored("other"))
        try await Task.sleep(nanoseconds: 1_200_000_000)
        let ids = await store.ids
        XCTAssertEqual(ids, ["other"])
    }

    func testTheReadDoesNotWriteBackEntriesAlreadyStored() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        _ = await queue.add(change("a"))
        let before = await store.writes
        await queue.attachPersistence(store)
        await queue.hydrate()
        let after = await store.writes
        XCTAssertEqual(after, before)
    }

    func testAWriteRemovedWhileSavesAreHeldStaysRemoved() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        let id = await queue.add(change("dismissed"))
        await queue.holdSavesForStorage()
        let removal = Task { await queue.remove(id) }
        for _ in 0..<200 where await queue.all().count > 0 { try await Task.sleep(nanoseconds: 5_000_000) }
        await queue.attachPersistence(store)
        await queue.hydrate()
        await removal.value
        let left = await queue.all().count
        let ids = await store.ids
        XCTAssertEqual(left, 0)
        XCTAssertEqual(ids, [])
    }

    func testReleasedSavesStayBlockedForABackendThatWasNeverRead() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.failure(NSError(domain: "read", code: 1)))
        await hydration.value
        // A later start fails before it reads the queue again.
        await queue.holdSavesForStorage()
        await queue.releaseSaves()
        _ = await queue.add(change("new"))
        let saves = await store.saves
        XCTAssertEqual(saves, [])
    }

    func testSQLiteStoresTheOtherEntriesWhenOneCannotBeEncoded() async throws {
        let path = NSTemporaryDirectory() + "pylon_queue_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let disk = try SQLitePersistence(path: path)
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        _ = await queue.add(ClientChange(entity: "A", row_id: "nan", kind: .update, data: ["n": .double(.nan)]))
        let ok = await queue.add(change("fine"))
        let ids = try await disk.loadAll().map(\.id)
        XCTAssertEqual(ids, [ok])
    }

    func testAWriteAddedBeforeStorageAttachesIsSavedByTheRead() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        let early = await queue.add(change("before storage"))
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.success([]))
        await hydration.value
        let last = await store.saves.last
        XCTAssertEqual(last, [early])
    }

    func testAWriteHeldForStorageReturnsAfterTheReadAndItsSave() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        await queue.holdSavesForStorage()
        let add = try await addDuringRead(queue, "early")
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.success([]))
        await hydration.value
        let id = await add.value
        let last = await store.saves.last
        XCTAssertEqual(last, [id])
    }

    func testReleasedSavesLetAHeldWriteReturn() async throws {
        let queue = MutationQueue()
        await queue.holdSavesForStorage()
        let add = try await addDuringRead(queue, "memory only")
        await queue.releaseSaves()
        _ = await add.value
        let pending = await queue.pending().count
        XCTAssertEqual(pending, 1)
    }

    /// The second save takes 50 ms; the read returns what was saved.
    actor SlowSaveStore: MutationQueuePersistence {
        private(set) var stored: [PendingMutation] = []
        private var saves = 0
        func saveAll(_ mutations: [PendingMutation]) async throws {
            saves += 1
            if saves == 2 { try await Task.sleep(nanoseconds: 50_000_000) }
            stored = mutations
        }
        func loadAll() async throws -> [PendingMutation] { stored }
    }

    func testAReadAfterARemovalSeesTheRemoval() async throws {
        let store = SlowSaveStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        let id = await queue.add(change("a"))
        // The removal's save is still out when the queue reads again.
        let removal = Task { await queue.remove(id) }
        try await Task.sleep(nanoseconds: 10_000_000)
        await queue.hydrate()
        await removal.value
        let left = await queue.all().count
        XCTAssertEqual(left, 0)
    }

    func testAFailedReadKeepsNoRecordOfLaterWrites() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.failure(NSError(domain: "read", code: 1)))
        await hydration.value
        for i in 0..<100 {
            let id = await queue.add(change("w\(i)"))
            await queue.markApplied(id)
        }
        await queue.clear()
        let recorded = await queue.unsavedCount
        XCTAssertEqual(recorded, 0)
    }

    func testSQLiteKeepsTheQueueOrderWhenAnEntryChanges() async throws {
        let path = NSTemporaryDirectory() + "pylon_queue_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let disk = try SQLitePersistence(path: path)
        var first = stored("first")
        first.ownerPending = true
        try await disk.saveAll([first, stored("second")])
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        await queue.stampPendingOwner("u1")
        let reread = try await disk.loadAll().map(\.id)
        XCTAssertEqual(reread, ["first", "second"])
    }
}
