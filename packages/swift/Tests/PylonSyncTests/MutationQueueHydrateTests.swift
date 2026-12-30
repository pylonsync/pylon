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

    private func owned(_ id: String) -> PendingMutation {
        var m = stored(id)
        m.owner = "u1"
        m.ownerKnown = true
        return m
    }

    /// A store whose reads fail until `recover()`.
    actor FailingReads: MutationQueuePersistence {
        private(set) var stored: [PendingMutation]
        private(set) var saves = 0
        private var failing = true
        init(_ stored: [PendingMutation]) { self.stored = stored }
        func recover() { failing = false }
        func saveAll(_ mutations: [PendingMutation]) async throws {
            stored = mutations
            saves += 1
        }
        func loadAll() async throws -> [PendingMutation] {
            if failing { throw URLError(.cannotOpenFile) }
            return stored
        }
    }

    func testAReadThatStartsDuringAWipeKeepsTheStoredWritesOfAnUnknownUser() async throws {
        let store = SlowStore()
        let queue = MutationQueue(persistence: store)
        let failed = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.failure(URLError(.cannotOpenFile)))
        await failed.value
        var unknown = stored("b")
        unknown.ownerPending = true
        let wipe = Task { await queue.wipeAll() }
        try await waitForLoad(store)
        let again = Task { await queue.hydrate() }
        try await Task.sleep(nanoseconds: 20_000_000)
        await store.finishLoad(.success([owned("a"), unknown]))
        try await waitForLoad(store)
        await store.finishLoad(.success([unknown]))
        await again.value
        await wipe.value
        let saves = await store.saves
        XCTAssertFalse(saves.isEmpty)
        XCTAssertTrue(saves.allSatisfy { $0 == ["b"] }, "\(saves)")
    }

    func testAWipeAfterAFailedReadKeepsTheStoredWritesOfAnUnknownUser() async throws {
        var unknown = stored("b")
        unknown.ownerPending = true
        let store = FailingReads([owned("a"), unknown])
        let queue = MutationQueue(persistence: store)
        await queue.hydrate()
        // The storage still fails: nothing is replaced.
        await queue.wipeAll()
        let saves = await store.saves
        XCTAssertEqual(saves, 0)
        await store.recover()
        await queue.wipeAll()
        var ids = await store.stored.map(\.id)
        XCTAssertEqual(ids, ["b"])
        let added = await queue.add(change("c"), owner: "u2", ownerKnown: true)
        ids = await store.stored.map(\.id)
        XCTAssertEqual(ids, ["b", added])
        await queue.stampPendingOwner("u2", token: "", first: true)
        let kept = await queue.all().first
        XCTAssertNil(kept?.owner)
        XCTAssertEqual(kept?.ownerPending, true)
    }

    func testAWipeAfterAFailedReadClearsTheStoredQueue() async throws {
        let store = SlowStore()
        let queue = MutationQueue(persistence: store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.failure(URLError(.cannotOpenFile)))
        await hydration.value
        _ = await queue.add(change("old identity"), owner: "u1", ownerKnown: true)
        let wipe = Task { await queue.wipeAll() }
        try await waitForLoad(store)
        await store.finishLoad(.success([owned("stored")]))
        await wipe.value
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
        /// Each write waits the next of these first.
        var delays: [UInt64] = []
        func slowWrites(_ nanos: [UInt64]) { delays = nanos }
        var readDelay: UInt64 = 0
        func slowRead(_ nanos: UInt64) { readDelay = nanos }
        private func check() async throws {
            writes += 1
            if !delays.isEmpty { try await Task.sleep(nanoseconds: delays.removeFirst()) }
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
        func loadAll() async throws -> [PendingMutation] {
            if readDelay > 0 { try await Task.sleep(nanoseconds: readDelay) }
            return stored
        }
        var ids: [String] { stored.map(\.id) }
    }

    /// Parity with "queue times stop at the highest valid time, and the
    /// queue reads back in its order" (Swift reads in stored order, so a
    /// time past the bound takes the time before it).
    func testTheQueueReadsBackInItsOrderNearTheHighestValidTime() async throws {
        let store = OrderedStore()
        var old = stored("zz")
        old.queuedAt = 4_503_599_627_370_496 - 2
        await store.put(old)
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        for k in 0..<6 { _ = await queue.add(change("w\(k)")) }
        let ids = await queue.pending().map(\.id)
        XCTAssertEqual(ids.first, "zz")
        let again = MutationQueue()
        await again.attachPersistence(store)
        await again.hydrate()
        let reread = await again.pending().map(\.id)
        XCTAssertEqual(reread, ids)
        let times = await store.stored.compactMap(\.queuedAt)
        XCTAssertTrue(times.allSatisfy { MutationQueue.validTime($0) != nil })
    }

    /// A write queued after a stored write at the bound goes over it in
    /// the store, before and after a read.
    func testAWriteQueuedAtTheBoundGoesOverTheStoredWriteBeforeAndAfterARead() async throws {
        let store = OrderedStore()
        var insert = PendingMutation(id: "zz", change: ClientChange(entity: "A", row_id: "r1", kind: .insert, data: ["id": .string("r1")], op_id: "zz"))
        insert.queuedAt = 4_503_599_627_370_496
        await store.put(insert)
        func shown(_ queue: MutationQueue) async -> Row? {
            let local = LocalStore()
            local.applyPendingWrites(await queue.pending(), source: .stored)
            return local.get("A", id: "r1")
        }
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        _ = await queue.add(ClientChange(entity: "A", row_id: "r1", kind: .delete))
        let before = await shown(queue)
        XCTAssertNil(before)
        let again = MutationQueue()
        await again.attachPersistence(store)
        await again.hydrate()
        let after = await shown(again)
        XCTAssertNil(after)
    }

    /// Times made distinct on a read stay valid, so the next read keeps
    /// the order.
    func testDistinctTimesNearTheBoundStayValidAcrossReads() async throws {
        let store = OrderedStore()
        for (id, at) in [("A", 4_503_599_627_370_496.0), ("B", 4_503_599_627_370_495.5), ("C", 4_503_599_627_370_495.5)] {
            var m = stored(id)
            m.queuedAt = at
            await store.put(m)
        }
        var orders: [[String]] = []
        for _ in 0..<3 {
            let queue = MutationQueue()
            await queue.attachPersistence(store)
            await queue.hydrate()
            orders.append(await queue.pending().map(\.id))
        }
        XCTAssertEqual(orders[0], ["B", "C", "A"])
        XCTAssertEqual(orders[1], orders[0])
        XCTAssertEqual(orders[2], orders[0])
        let times = await store.stored.compactMap(\.queuedAt)
        XCTAssertTrue(times.allSatisfy { MutationQueue.validTime($0) != nil })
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
        // The retry writes both, the older first.
        try await Task.sleep(nanoseconds: 1_200_000_000)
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

    func testAFailedWipeIsRetriedAndRemovesEveryStoredEntry() async throws {
        let path = NSTemporaryDirectory() + "pylon_queue_\(UUID().uuidString).db"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let disk = try SQLitePersistence(path: path)
        try await disk.saveAll([stored("old user")])
        // A payload this build cannot decode.
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(path, &db), SQLITE_OK)
        XCTAssertEqual(sqlite3_exec(db, #"INSERT INTO mutations (id, payload) VALUES ('future', '{"v":2}')"#, nil, nil, nil), SQLITE_OK)
        let flaky = FailOnce(disk)
        let queue = MutationQueue()
        await queue.attachPersistence(flaky)
        await queue.hydrate()
        await flaky.failNext()
        // The table is locked: the wipe fails, then its retry lands.
        await queue.wipeAll()
        try await Task.sleep(nanoseconds: 1_200_000_000)
        var stmt: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(db, "SELECT COUNT(*) FROM mutations", -1, &stmt, nil), SQLITE_OK)
        XCTAssertEqual(sqlite3_step(stmt), SQLITE_ROW)
        XCTAssertEqual(sqlite3_column_int(stmt, 0), 0)
        sqlite3_finalize(stmt)
        sqlite3_close(db)
    }

    /// Forwards to a backend; `failNext()` fails the next write.
    actor FailOnce: IncrementalMutationQueuePersistence {
        let inner: SQLitePersistence
        var failing = false
        init(_ inner: SQLitePersistence) { self.inner = inner }
        func failNext() { failing = true }
        private func check() throws {
            if failing {
                failing = false
                throw NSError(domain: "disk busy", code: 5)
            }
        }
        func saveAll(_ mutations: [PendingMutation]) async throws {
            try check()
            try await inner.saveAll(mutations)
        }
        func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws {
            try check()
            try await inner.saveChanges(upserts: upserts, removedIds: removedIds)
        }
        func loadAll() async throws -> [PendingMutation] { try await inner.loadAll() }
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
        let recorded = await queue.dirtyCount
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

    /// Full snapshots; the first save waits for `release()`.
    actor GatedSnapshotStore: MutationQueuePersistence {
        private(set) var stored: [PendingMutation]
        private var gate: CheckedContinuation<Void, Never>?
        private var gated = true
        init(_ stored: [PendingMutation] = []) { self.stored = stored }
        func saveAll(_ mutations: [PendingMutation]) async throws {
            if gated {
                gated = false
                await withCheckedContinuation { gate = $0 }
            }
            stored = mutations
        }
        func release() { gate?.resume(); gate = nil; gated = false }
        func loadAll() async throws -> [PendingMutation] { stored }
        var ids: [String] { stored.map(\.id) }
    }

    func testASaveWaitingWhenTheBackendChangesDoesNotWriteToTheNewOne() async throws {
        let first = GatedSnapshotStore()
        let second = GatedSnapshotStore([stored("theirs")])
        await second.release()
        let queue = MutationQueue()
        await queue.attachPersistence(first)
        await queue.hydrate()
        let add = Task { await queue.add(self.change("a")) }
        try await Task.sleep(nanoseconds: 20_000_000)
        // Queued behind the blocked save.
        let queued = Task { await queue.add(self.change("b")) }
        try await Task.sleep(nanoseconds: 20_000_000)
        await queue.attachPersistence(second)
        let hydration = Task { await queue.hydrate() }
        try await Task.sleep(nanoseconds: 20_000_000)
        await first.release()
        await hydration.value
        _ = await add.value
        _ = await queued.value
        let ids = await second.ids
        XCTAssertTrue(ids.contains("theirs"))
    }

    /// `onQueued` runs before the save, so a push during the save finds
    /// the write in the store.
    func testOnQueuedRunsBeforeTheSave() async throws {
        let disk = GatedSnapshotStore()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        final class Seen: @unchecked Sendable { var ids: [String] = [] }
        let seen = Seen()
        let add = Task { await queue.add(self.change("a"), onQueued: { seen.ids.append($0.id) }) }
        try await Task.sleep(nanoseconds: 20_000_000)
        let pending = await queue.pending().map(\.id)
        XCTAssertEqual(seen.ids, pending, "registered while the save waits")
        await disk.release()
        let id = await add.value
        XCTAssertEqual(seen.ids, [id])
    }

    /// Writes get increasing queue times; stored entries without one keep
    /// their stored place with distinct times.
    func testQueueTimesFollowTheQueue() async throws {
        var timed = stored("timed")
        timed.queuedAt = 100
        let disk = GatedSnapshotStore([stored("legacy0"), timed, stored("legacy")])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let a = await queue.add(change("a"))
        let b = await queue.add(change("b"))
        let all = await queue.pending()
        XCTAssertEqual(all.map(\.id), ["legacy0", "timed", "legacy", a, b])
        let times = all.map { $0.queuedAt! }
        XCTAssertEqual(times, times.sorted())
        XCTAssertEqual(Set(times).count, times.count)
        let ta = all.first { $0.id == a }!.queuedAt!, tb = all.first { $0.id == b }!.queuedAt!
        XCTAssertGreaterThan(ta, 100)
        XCTAssertGreaterThan(tb, ta)
    }

    /// Stored entries go first; a write made this run before the read with
    /// a time before a stored entry's (the clock moved back) moves after
    /// it, and a new write after that.
    func testReadingTheQueuePutsThisRunsWritesAfterStoredOnes() async throws {
        var ahead = stored("ahead")
        ahead.queuedAt = Date().timeIntervalSince1970 * 1000 + 5 * 60_000
        let disk = GatedSnapshotStore([ahead])
        await disk.release()
        let queue = MutationQueue()
        let live = await queue.add(change("live"))
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let entries = await queue.pending()
        XCTAssertEqual(entries.map(\.id), ["ahead", live])
        XCTAssertGreaterThan(entries[1].queuedAt!, entries[0].queuedAt!)
        let next = await queue.add(change("next"))
        let order = await queue.pending().map(\.id)
        XCTAssertEqual(order, ["ahead", live, next])
        let savedLive = await disk.stored.first { $0.id == live }?.queuedAt
        XCTAssertEqual(savedLive, entries[1].queuedAt, "the moved time is saved")
    }

    /// A stored entry without a time is saved with the one it gets.
    func testALegacyEntryIsSavedWithItsTime() async throws {
        var a = stored("a"); a.queuedAt = 100
        var c = stored("c"); c.queuedAt = 50
        let disk = GatedSnapshotStore([a, stored("legacy"), c])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let saved = await disk.stored.first { $0.id == "legacy" }?.queuedAt
        XCTAssertEqual(saved, 100.001)
        let ids = await queue.pending().map(\.id)
        XCTAssertEqual(ids, ["c", "a", "legacy"])
    }

    /// What `SyncEngine` does: show each write when it is queued, and the
    /// whole queue after a read.
    private func show(_ store: LocalStore) -> @Sendable (PendingMutation) -> Void {
        { m in store.applyPendingWrite(opId: m.id, change: m.change, queuedAt: m.queuedAt) }
    }

    private func showRead(_ queue: MutationQueue, _ store: LocalStore) async {
        store.applyPendingWrites(await queue.pending(), restored: true)
    }

    /// Reading the queue keeps a newer optimistic write over an older
    /// queued write on the same row, and this run's delete over a stored
    /// insert timed ahead of the clock.
    func testReadingTheQueueKeepsThisRunsWritesOnTop() async throws {
        var insert = PendingMutation(
            id: "stored_insert",
            change: ClientChange(entity: "Note", row_id: "s1", kind: .insert, data: ["title": "stored"], op_id: "stored_insert"))
        insert.queuedAt = Date().timeIntervalSince1970 * 1000 + 5 * 60_000
        let disk = GatedSnapshotStore([insert])
        await disk.release()
        let store = LocalStore()
        let queue = MutationQueue()
        _ = await queue.add(ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "queued"]), onQueued: show(store))
        store.optimisticDelete("Note", id: "n1")
        _ = await queue.add(ClientChange(entity: "Note", row_id: "s1", kind: .delete), onQueued: show(store))
        await queue.attachPersistence(disk)
        await queue.hydrate()
        await showRead(queue, store)
        XCTAssertNil(store.get("Note", id: "n1"), "the optimistic delete stays on top")
        XCTAssertNil(store.get("Note", id: "s1"), "this run's delete goes after the stored insert")
        let rows = await queue.pending().map(\.change.row_id)
        XCTAssertEqual(rows, ["s1", "n1", "s1"])
    }

    /// Parity with "writes made while the clock stands still read back in
    /// the order they were made": queue times are distinct, also after a
    /// stored entry timed ahead of the clock.
    func testWritesMadeWithTheClockAheadReadBackInOrder() async throws {
        var ahead = stored("ahead")
        ahead.queuedAt = Date().timeIntervalSince1970 * 1000 + 60_000
        let disk = GatedSnapshotStore([ahead])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let insert = await queue.add(change("i"))
        let del = await queue.add(change("d"))
        let saved = await disk.stored
        let reversed = GatedSnapshotStore(saved.reversed())
        await reversed.release()
        let reloaded = MutationQueue()
        await reloaded.attachPersistence(reversed)
        await reloaded.hydrate()
        let ids = await reloaded.pending().map(\.id)
        XCTAssertEqual(ids, ["ahead", insert, del])
    }

    /// A queued insert and a later optimistic delete keep their order when
    /// a read puts the insert after a stored write.
    func testAReadKeepsAQueuedWriteBeforeALaterOptimisticOne() async throws {
        var ahead = stored("ahead")
        ahead.queuedAt = Date().timeIntervalSince1970 * 1000 + 10 * 60_000
        let disk = GatedSnapshotStore([ahead])
        await disk.release()
        let store = LocalStore()
        let queue = MutationQueue()
        _ = await queue.add(ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "queued"]), onQueued: show(store))
        store.optimisticDelete("Note", id: "n1")
        await queue.attachPersistence(disk)
        await queue.hydrate()
        await showRead(queue, store)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Writes outside the queue made between the read and showing its
    /// writes keep their own order.
    func testWritesOutsideTheQueueKeepTheirOrderAcrossARead() async throws {
        let disk = GatedSnapshotStore([stored("s")])
        await disk.release()
        let store = LocalStore()
        let queue = MutationQueue()
        _ = await queue.add(ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": "queued"]), onQueued: show(store))
        await queue.attachPersistence(disk)
        await queue.hydrate()
        store.optimisticInsertWithId("Note", id: "n1", ["title": "made during the read"])
        store.optimisticDelete("Note", id: "n1")
        await showRead(queue, store)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "a read of the stored queue applies its writes in queue
    /// order".
    func testAReadOfTheStoredQueueAppliesItsWritesInQueueOrder() async throws {
        let store = LocalStore()
        let queue = MutationQueue()
        let del = await queue.add(ClientChange(entity: "Note", row_id: "n1", kind: .delete), onQueued: show(store))
        var insert = PendingMutation(
            id: "mut_0_insert",
            change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "stored"], op_id: "mut_0_insert"))
        insert.queuedAt = 7
        var storedDelete = await queue.pending().first { $0.id == del }!
        storedDelete.queuedAt = 7
        let disk = GatedSnapshotStore([insert, storedDelete])
        await disk.release()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        await showRead(queue, store)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "entries an older client stored keep their place
    /// before a timed entry at the same time".
    func testLegacyEntriesKeepTheirPlaceBeforeATimedEntryAtTheSameTime() async throws {
        var timed = stored("c"); timed.queuedAt = 1000
        let disk = GatedSnapshotStore([stored("a"), stored("b"), timed])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let entries = await queue.pending()
        XCTAssertEqual(entries.map(\.id), ["a", "b", "c"])
        let times = entries.map { $0.queuedAt! }
        XCTAssertEqual(times, times.sorted())
        XCTAssertEqual(Set(times).count, times.count, "distinct")
    }

    /// Stored writes sharing a time ahead of the clock stay before this
    /// run's writes.
    func testThisRunsWriteGoesAfterStoredWritesSharingATime() async throws {
        let ahead = Date().timeIntervalSince1970 * 1000 + 60_000
        var entries: [PendingMutation] = []
        for (i, kind) in [ChangeKind.update, .update, .insert].enumerated() {
            var m = PendingMutation(
                id: "mut_\(i)",
                change: ClientChange(entity: "Note", row_id: "n1", kind: kind, data: ["title": "stored"], op_id: "mut_\(i)"))
            m.queuedAt = ahead
            entries.append(m)
        }
        let disk = GatedSnapshotStore(entries)
        await disk.release()
        let store = LocalStore()
        let queue = MutationQueue()
        _ = await queue.add(ClientChange(entity: "Note", row_id: "n1", kind: .delete), onQueued: show(store))
        await queue.attachPersistence(disk)
        await queue.hydrate()
        await showRead(queue, store)
        XCTAssertNil(store.get("Note", id: "n1"))
    }

    /// Parity with "entries an older client stored keep their order in a
    /// gap too small to split".
    func testLegacyEntriesKeepTheirOrderInAGapTooSmallToSplit() async throws {
        let t = 1_800_000_000_000.0
        var before = stored("before"); before.queuedAt = t
        var after = stored("after"); after.queuedAt = t + 0.001
        let disk = GatedSnapshotStore([before, stored("z4"), stored("y3"), stored("x2"), stored("w1"), after])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let legacy = await queue.pending().filter { ["z4", "y3", "x2", "w1"].contains($0.id) }
        XCTAssertEqual(legacy.map(\.id), ["z4", "y3", "x2", "w1"])
        let times = legacy.map { $0.queuedAt! }
        XCTAssertEqual(times, times.sorted())
        XCTAssertEqual(Set(times).count, times.count)
    }

    private func readBack(_ times: [Double?]) async -> [PendingMutation] {
        let entries = times.enumerated().map { i, at -> PendingMutation in
            var m = stored("mut_\(String(repeating: "z", count: times.count - i))")
            m.queuedAt = at
            return m
        }
        let disk = GatedSnapshotStore(entries)
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        return await queue.pending()
    }

    /// Parity with "legacy entries share a time when op id order keeps
    /// them before a later stored entry": untimed entries go at the latest
    /// valid time before them, in stored order, ahead of a later stored
    /// entry with that time.
    func testUntimedEntriesGoBeforeALaterStoredEntryWithTheSameTime() async throws {
        func entry(_ id: String, _ at: Double?) -> PendingMutation {
            var m = stored(id)
            m.queuedAt = at
            return m
        }
        let disk = GatedSnapshotStore([entry("a", nil), entry("b", nil), entry("c", 1001), entry("d", 1000)])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let ids = await queue.pending().map(\.id)
        XCTAssertEqual(ids, ["a", "b", "d", "c"])
    }

    /// Parity with "a legacy entry goes before a later stored entry with an
    /// earlier time".
    func testAnUntimedEntryGoesBeforeALaterStoredEntryWithAnEarlierTime() async throws {
        func entry(_ id: String, _ at: Double?) -> PendingMutation {
            var m = stored(id)
            m.queuedAt = at
            return m
        }
        let disk = GatedSnapshotStore([entry("z", nil), entry("x", 1001), entry("a", 1000)])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let ids = await queue.pending().map(\.id)
        XCTAssertEqual(ids, ["z", "a", "x"])
    }

    /// Parity with "a legacy run that cannot go before a later stored time
    /// goes before the next entry".
    func testAnUntimedEntryStaysBeforeTheNextEntryWhenALaterOneIsEarlier() async throws {
        func entry(_ id: String, _ at: Double?) -> PendingMutation {
            var m = stored(id)
            m.queuedAt = at
            return m
        }
        let disk = GatedSnapshotStore([entry("a", 1000), entry("b", nil), entry("c", 1500), entry("d", 500)])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let ids = await queue.pending().map(\.id)
        XCTAssertEqual(ids, ["d", "a", "b", "c"])
    }

    /// Stored entries keep their stored order through ties and missing
    /// times, and get distinct, finite times in that order. Ids sort
    /// against stored order.
    func testStoredOrderSurvivesTiesAndMissingTimes() async throws {
        for times: [Double?] in [[7, nil, 7], [nil, nil, 0], [nil, .nan, 5], [nil, -1], [1_800_000_000_000, nil, 1_800_000_000_000 + 0.000244140625], [1_800_000_000_000, nil, nil, 1_800_000_000_000.001], [1_800_000_000_000, nil, nil, 1_800_000_000_000 + 0.00048828125]] {
            let read = await readBack(times)
            let ids = read.map(\.id)
            XCTAssertEqual(ids, ids.sorted(by: >), "stored order for \(times)")
            let at = read.map { $0.queuedAt! }
            XCTAssertTrue(at.allSatisfy(\.isFinite))
            XCTAssertEqual(Set(at).count, at.count, "distinct for \(times)")
        }
        // Timed entries go in time order; an untimed first entry stays first.
        let mixed = await readBack([nil, 100, 50])
        XCTAssertEqual(mixed.map(\.id), ["mut_zzz", "mut_z", "mut_zz"])
    }

    /// Parity with "queue times stay finite after the largest stored time".
    func testQueueTimesStayFiniteAfterTheLargestStoredTime() async throws {
        var huge = stored("huge")
        huge.queuedAt = .greatestFiniteMagnitude
        let disk = GatedSnapshotStore([huge])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let a = await queue.add(change("a"))
        let b = await queue.add(change("b"))
        let pending = await queue.pending()
        XCTAssertEqual(pending.map(\.id), ["huge", a, b])
        XCTAssertTrue(pending.allSatisfy { $0.queuedAt!.isFinite })
    }

    /// Ties at the top of the range, made distinct by one read, read back
    /// in the same order.
    func testTiesNearTwoToThe53ReadBackInTheSameOrder() async throws {
        let m = 9_007_199_254_740_991.0
        let top = Double.greatestFiniteMagnitude
        for times in [[m, m - 1, m - 1], [top, top.nextDown, top.nextDown]] {
            var entries: [PendingMutation] = []
            for (i, at) in times.enumerated() {
                var e = stored("mut_\(i)")
                e.queuedAt = at
                entries.append(e)
            }
            let disk = GatedSnapshotStore(entries)
            await disk.release()
            let first = MutationQueue()
            await first.attachPersistence(disk)
            await first.hydrate()
            let order = await first.pending().map(\.id)
            let saved = await disk.stored
            let again = GatedSnapshotStore(entries.map { e in saved.first { $0.id == e.id } ?? e })
            await again.release()
            let second = MutationQueue()
            await second.attachPersistence(again)
            await second.hydrate()
            let reread = await second.pending().map(\.id)
            XCTAssertEqual(reread, order, "\(times)")
        }
    }

    /// Parity with "stored queue times beyond ±2^52 ms count as missing".
    func testStoredQueueTimesBeyondTheBoundCountAsMissing() async throws {
        var entries: [PendingMutation] = []
        for (id, at) in [("z", 1e300), ("y", 2e300), ("x", -1e300), ("w", 1000.0)] {
            var e = stored(id)
            e.queuedAt = at
            entries.append(e)
        }
        let disk = GatedSnapshotStore(entries)
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let added = await queue.add(change("a"))
        // Entries without a valid time keep their stored place.
        let order = ["z", "y", "x", "w", added]
        let pending = await queue.pending()
        XCTAssertEqual(pending.map(\.id), order)
        let saved = await disk.stored
        XCTAssertTrue(saved.allSatisfy { $0.queuedAt!.magnitude <= MutationQueue.validWithin })
        // The next read keeps the order and the times.
        let again = GatedSnapshotStore(saved)
        await again.release()
        let reread = MutationQueue()
        await reread.attachPersistence(again)
        await reread.hydrate()
        let next = await reread.pending()
        XCTAssertEqual(next.map(\.id), order)
        XCTAssertEqual(next.map(\.queuedAt), pending.map(\.queuedAt))
    }

    /// Parity with "an untimed entry between two far-out stored times keeps
    /// its place" and "times given to out-of-range stored entries stay when
    /// earlier entries leave".
    func testOutOfRangeStoredTimesKeepOrderAndStay() async throws {
        let bound = MutationQueue.validWithin
        let between = await readBack([bound + 10, nil, bound + 20])
        XCTAssertEqual(between.map(\.id), ["mut_zzz", "mut_zz", "mut_z"])

        var entries: [PendingMutation] = []
        for (id, at) in [("p", bound + 1), ("q", bound + 2), ("r", bound + 3)] {
            var e = stored(id)
            e.queuedAt = at
            entries.append(e)
        }
        let disk = GatedSnapshotStore(entries)
        await disk.release()
        let first = MutationQueue()
        await first.attachPersistence(disk)
        await first.hydrate()
        _ = await first.add(change("after"))
        let saved = await disk.stored
        let time = saved.first { $0.id == "r" }!.queuedAt
        let rest = GatedSnapshotStore(saved.filter { $0.id != "p" && $0.id != "q" })
        await rest.release()
        let second = MutationQueue()
        await second.attachPersistence(rest)
        await second.hydrate()
        let r = await second.pending().first { $0.id == "r" }
        XCTAssertEqual(r?.queuedAt, time)
    }

    /// Parity with "queue times advance after a very large stored time".
    func testQueueTimesAdvanceAfterAVeryLargeStoredTime() async throws {
        var big = stored("big")
        big.queuedAt = 35_184_372_088_832 // 2^45
        let disk = GatedSnapshotStore([big])
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let added = await queue.add(change("next"))
        let pending = await queue.pending()
        XCTAssertEqual(pending.map(\.id), ["big", added])
        XCTAssertGreaterThan(pending[1].queuedAt!, big.queuedAt!)
    }

    /// Stored entries with equal times (saved that way by a build of this
    /// client) keep their stored order.
    func testStoredEntriesWithEqualTimesKeepTheirStoredOrder() async throws {
        var entries: [PendingMutation] = []
        for id in ["mut_z", "mut_a", "mut_m"] {
            var m = stored(id)
            m.queuedAt = 0
            entries.append(m)
        }
        let disk = GatedSnapshotStore(entries)
        await disk.release()
        let queue = MutationQueue()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        let pending = await queue.pending()
        XCTAssertEqual(pending.map(\.id), ["mut_z", "mut_a", "mut_m"])
        XCTAssertEqual(Set(pending.map { $0.queuedAt! }).count, 3)
    }

    /// Parity with "readers see the stored queue applied all at once".
    func testReadersSeeTheStoredQueueAppliedAllAtOnce() async throws {
        let store = LocalStore()
        let queue = MutationQueue()
        let del = await queue.add(ClientChange(entity: "Note", row_id: "n1", kind: .delete), onQueued: show(store))
        var insert = PendingMutation(
            id: "mut_0_insert",
            change: ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["title": "stored"], op_id: "mut_0_insert"))
        insert.queuedAt = 7
        let live = await queue.pending().first { $0.id == del }!
        let disk = GatedSnapshotStore([insert, live])
        await disk.release()
        await queue.attachPersistence(disk)
        await queue.hydrate()
        final class Seen: @unchecked Sendable { var rows: [Row?] = [] }
        let seen = Seen()
        _ = store.subscribe { seen.rows.append(store.get("Note", id: "n1")) }
        await showRead(queue, store)
        XCTAssertFalse(seen.rows.isEmpty)
        XCTAssertTrue(seen.rows.allSatisfy { $0 == nil })
    }

    /// Parity with "a store and a queue built separately keep the order
    /// writes were made in".
    func testAQueuedDeleteAfterAnOptimisticRowHidesIt() async throws {
        let store = LocalStore()
        let queue = MutationQueue()
        store.optimisticInsertWithId("Note", id: "b", ["title": "b"])
        _ = await queue.add(ClientChange(entity: "Note", row_id: "b", kind: .delete), onQueued: show(store))
        XCTAssertNil(store.get("Note", id: "b"))
    }

    func testTwoFailedWipesStillRemoveTheFirstWipesEntries() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        _ = await queue.add(change("old"), owner: "u1", ownerKnown: true)
        await store.fail(2)
        await queue.wipeAll()
        await queue.wipeAll()
        try await Task.sleep(nanoseconds: 1_200_000_000)
        let new = await queue.add(change("new"))
        let ids = await store.ids
        XCTAssertEqual(ids, [new])
    }

    func testAChangeMadeWhileStorageCouldNotBeReadIsSavedByTheNextRead() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        let id = await queue.add(change("a"))
        let failing = SlowStore()
        await queue.attachPersistence(failing)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(failing)
        await failing.finishLoad(.failure(NSError(domain: "read", code: 1)))
        await hydration.value
        await queue.markFailed(id, error: "denied")
        await queue.attachPersistence(store)
        await queue.hydrate()
        let status = await store.stored.first?.status
        XCTAssertEqual(status, .failed)
    }

    func testAWipeThatLandsAfterTheBackendChangesDoesNotUnlockTheNewOne() async throws {
        let first = GatedSnapshotStore()
        let second = GatedSnapshotStore([stored("theirs")])
        await second.release()
        let queue = MutationQueue()
        await queue.attachPersistence(first)
        await queue.hydrate()
        let wipe = Task { await queue.wipeAll() }
        try await Task.sleep(nanoseconds: 20_000_000)
        await queue.attachPersistence(second)
        await first.release()
        // Both wait for the second backend's read, which never comes here;
        // neither may save to it meanwhile.
        try await Task.sleep(nanoseconds: 20_000_000)
        let add = Task { await queue.add(self.change("new")) }
        try await Task.sleep(nanoseconds: 50_000_000)
        let ids = await second.ids
        XCTAssertEqual(ids, ["theirs"])
        // Release the waiting calls so the test leaves no task behind.
        await queue.releaseSaves()
        await wipe.value
        _ = await add.value
    }

    func testAReplacementBackendGetsMissingEntriesInQueueOrder() async throws {
        let old = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(old)
        await queue.hydrate()
        let insert = await queue.add(change("insert"))
        let replacement = OrderedStore()
        await replacement.slowRead(50_000_000)
        await queue.attachPersistence(replacement)
        let hydration = Task { await queue.hydrate() }
        try await Task.sleep(nanoseconds: 10_000_000)
        let update = Task { await queue.add(self.change("update")) }
        await hydration.value
        let updateId = await update.value
        let ids = await replacement.ids
        XCTAssertEqual(ids, [insert, updateId])
    }

    func testARemovalDuringTheFirstReadDeletesTheStoredEntry() async throws {
        let store = OrderedStore()
        await store.put(stored("stored"))
        await store.slowRead(50_000_000)
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await Task.sleep(nanoseconds: 10_000_000)
        let removal = Task { await queue.remove("stored") }
        await hydration.value
        await removal.value
        let left = await queue.all().count
        let ids = await store.ids
        XCTAssertEqual(left, 0)
        XCTAssertEqual(ids, [])
    }

    func testAWriteReturnsWhenItsOwnSaveFinishes() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        await store.slowWrites([100_000_000, 500_000_000])
        let started = Date()
        let first = Task { await queue.add(self.change("a")) }
        try await Task.sleep(nanoseconds: 10_000_000)
        let second = Task { await queue.add(self.change("b")) }
        _ = await first.value
        XCTAssertLessThan(Date().timeIntervalSince(started), 0.4)
        _ = await second.value
    }

    func testAStoppedQueueStaysStoppedThroughALateStartup() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.stop()
        // The engine's startup goes on after the stop.
        await queue.holdSavesForStorage()
        await queue.attachPersistence(store)
        await queue.hydrate()
        await store.fail(1)
        _ = await queue.add(change("a"))
        try await Task.sleep(nanoseconds: 1_200_000_000)
        let ids = await store.ids
        XCTAssertEqual(ids, [], "no retry after stop")
    }

    func testAStoppedQueueDoesNotRetryAFailedSaveAtOnce() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        await store.slowWrites([30_000_000])
        await store.fail(1)
        let first = Task { await queue.add(self.change("a")) }
        try await Task.sleep(nanoseconds: 5_000_000)
        let second = Task { await queue.add(self.change("b")) }
        try await Task.sleep(nanoseconds: 5_000_000)
        await queue.stop()
        _ = await first.value
        _ = await second.value
        try await Task.sleep(nanoseconds: 50_000_000)
        let writes = await store.writes
        XCTAssertEqual(writes, 1, "a newer engine may own the storage")
    }

    func testAWriteKeepsWaitingAcrossAReadThatStartsTheNextSave() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        let a = await queue.add(change("a"))
        await store.slowWrites([30_000_000])
        let b = Task { await queue.add(self.change("b")) }
        try await Task.sleep(nanoseconds: 5_000_000)
        let removal = Task { await queue.remove(a) }
        try await Task.sleep(nanoseconds: 5_000_000)
        let hydration = Task { await queue.hydrate() }
        await removal.value
        let ids = await store.ids
        XCTAssertFalse(ids.contains(a))
        _ = await b.value
        await hydration.value
    }

    func testAWriteMadeDuringTheReadReturnsAfterItsOwnAttempt() async throws {
        let store = OrderedStore()
        await store.slowRead(30_000_000)
        // The first save fails after 80 ms; the second takes 600 ms.
        await store.fail(1)
        await store.slowWrites([80_000_000, 600_000_000])
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await Task.sleep(nanoseconds: 5_000_000)
        let started = Date()
        let first = Task { await queue.add(self.change("a")) }
        // During the first save.
        try await Task.sleep(nanoseconds: 60_000_000)
        let second = Task { await queue.add(self.change("b")) }
        _ = await first.value
        XCTAssertLessThan(Date().timeIntervalSince(started), 0.4)
        _ = await second.value
        await hydration.value
    }

    func testASaveThatFailsWhileStoppedIsRetriedOnResume() async throws {
        let store = OrderedStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        await queue.hydrate()
        await store.slowWrites([20_000_000])
        await store.fail(1)
        let add = Task { await queue.add(self.change("a")) }
        try await Task.sleep(nanoseconds: 5_000_000)
        await queue.stop()
        _ = await add.value
        await queue.resume()
        try await Task.sleep(nanoseconds: 50_000_000)
        let count = await store.ids.count
        XCTAssertEqual(count, 1)
    }
}

