import XCTest
import PylonClient
@testable import PylonSync

/// A write is stored as early as possible. On an ordered backend (SQLite),
/// a change starts its save at once, also while an earlier save runs: a
/// process that ends during that save still stores the change. Parity with
/// the TS `queue-save-at-once.test.ts`.
final class MutationQueueSaveAtOnceTests: XCTestCase {

    /// A backend whose writes wait until the test ends them.
    final class HeldStore: OrderedMutationQueuePersistence, @unchecked Sendable {
        private let lock = NSLock()
        private var _calls: [[String]] = []
        private var finishers: [@Sendable (Error?) -> Void] = []
        var calls: [[String]] { lock.lock(); defer { lock.unlock() }; return _calls }

        func saveAll(_ mutations: [PendingMutation]) async throws {}
        func loadAll() async throws -> [PendingMutation] { [] }
        func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws {
            try await withCheckedThrowingContinuation { (c: CheckedContinuation<Void, Error>) in
                startSaveChanges(upserts: upserts, removedIds: removedIds) { error in
                    if let error { c.resume(throwing: error) } else { c.resume() }
                }
            }
        }
        func startSaveChanges(
            upserts: [PendingMutation],
            removedIds: [String],
            done: @escaping @Sendable (Error?) -> Void
        ) {
            lock.lock()
            _calls.append(upserts.map(\.change.row_id))
            finishers.append(done)
            lock.unlock()
        }
        /// End the write at `index`, with `error` when given.
        func finish(_ index: Int, error: Error? = nil) {
            lock.lock()
            let done = finishers[index]
            lock.unlock()
            done(error)
        }
    }

    private func change(_ row: String) -> ClientChange {
        ClientChange(entity: "A", row_id: row, kind: .delete)
    }

    private func waitUntil(
        _ what: String,
        timeout: TimeInterval = 2,
        _ condition: () async -> Bool
    ) async throws {
        let deadline = Date().addingTimeInterval(timeout)
        while !(await condition()) {
            if Date() > deadline { XCTFail("timed out: \(what)"); return }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
    }

    func testAChangeIsSavedWhileAnEarlierSaveRuns() async throws {
        let store = HeldStore()
        let queue = MutationQueue(persistence: store)
        await queue.hydrate()
        let first = Task { await queue.add(change("a")) }
        try await waitUntil("the first save starts") { store.calls.count == 1 }
        // The first save still runs. The process could end now.
        let second = Task { await queue.add(change("b")) }
        try await waitUntil("the second save starts before the first ends") { store.calls.count == 2 }
        XCTAssertEqual(store.calls, [["a"], ["b"]], "the second save writes only the new entry")

        store.finish(0)
        _ = await first.value
        store.finish(1)
        _ = await second.value
        let waiting = await queue.dirtyCount
        XCTAssertEqual(waiting, 0)
    }

    func testSQLiteKeepsTheNewestStateWhenSavesOverlap() async throws {
        let path = NSTemporaryDirectory() + "save-at-once-\(UUID().uuidString).sqlite"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let disk = try SQLitePersistence(path: path)
        let queue = MutationQueue(persistence: disk)
        await queue.hydrate()
        async let a = queue.add(change("a"))
        async let b = queue.add(change("b"))
        let ids = await [a, b]
        await queue.markApplied(ids[0])
        let stored = try await disk.loadAll()
        XCTAssertEqual(Set(stored.map(\.id)), Set(ids))
        XCTAssertEqual(stored.first { $0.id == ids[0] }?.status, .applied)
        XCTAssertEqual(stored.first { $0.id == ids[1] }?.status, .pending)
    }

    /// A backend whose first delta write fails.
    actor FailOnceStore: IncrementalMutationQueuePersistence {
        private(set) var calls = 0
        func saveAll(_ mutations: [PendingMutation]) async throws {}
        func loadAll() async throws -> [PendingMutation] { [] }
        func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws {
            calls += 1
            if calls == 1 { throw URLError(.cannotWriteToFile) }
        }
    }

    func testSaveNowRetriesAFailedSaveAtOnce() async throws {
        let store = FailOnceStore()
        let queue = MutationQueue(persistence: store)
        await queue.hydrate()
        _ = await queue.add(change("a"))
        let first = await store.calls
        XCTAssertEqual(first, 1)
        // The retry waits 1 s. The app goes to the background now.
        await queue.saveNow()
        try await waitUntil("the save runs again before the retry", timeout: 0.5) { await store.calls == 2 }
    }

    /// Parity with "a failed save is retried when a later overlapping save
    /// succeeds".
    func testAFailedSaveIsRetriedWhenALaterOverlappingSaveSucceeds() async throws {
        let store = HeldStore()
        let queue = MutationQueue(persistence: store)
        await queue.hydrate()
        let first = Task { await queue.add(change("a")) }
        try await waitUntil("the first save starts") { store.calls.count == 1 }
        let second = Task { await queue.add(change("b")) }
        try await waitUntil("the second save starts") { store.calls.count == 2 }
        // The first save fails, then the second succeeds.
        store.finish(0, error: URLError(.cannotWriteToFile))
        _ = await first.value
        store.finish(1)
        _ = await second.value
        // The retry after 1 s saves "a" again.
        try await waitUntil("the failed entry is saved again", timeout: 2) { store.calls.count == 3 }
        guard store.calls.count == 3 else { return }
        XCTAssertEqual(store.calls.last, ["a"])
        store.finish(2)
        try await waitUntil("nothing is left to save") { await queue.dirtyCount == 0 }
    }

    /// Parity with "saved() waits for an earlier save when a later one
    /// fails first".
    func testAWriteWaitsForItsSaveWhenALaterSaveFailsFirst() async throws {
        let store = HeldStore()
        let queue = MutationQueue(persistence: store)
        await queue.hydrate()
        let returned = Flag()
        let first = Task {
            await queue.add(change("a"))
            returned.set()
        }
        try await waitUntil("the first save starts") { store.calls.count == 1 }
        let second = Task { await queue.add(change("b")) }
        try await waitUntil("the second save starts") { store.calls.count == 2 }
        // The later save fails first. The earlier one has not finished.
        store.finish(1, error: URLError(.cannotWriteToFile))
        try await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertFalse(returned.isSet, "the first write returns only after its own save")
        store.finish(0)
        _ = await first.value
        _ = await second.value
        XCTAssertTrue(returned.isSet)
    }

    /// A read that finds entries added before storage attached saves them,
    /// and returns once that save is done.
    func testHydrationWaitsForTheSaveItStarts() async throws {
        let store = HeldStore()
        let queue = MutationQueue()
        _ = await queue.add(change("a"))
        await queue.attachPersistence(store)
        let done = Flag()
        let read = Task {
            await queue.hydrate()
            done.set()
        }
        try await waitUntil("the save after the read starts") { store.calls.count == 1 }
        try await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertFalse(done.isSet, "hydrate returns after its save")
        store.finish(0)
        await read.value
        XCTAssertTrue(done.isSet)
    }

    /// A read whose save is still running when a new backend attaches does
    /// not release the writes that wait for the new backend's read.
    func testAnEarlierReadDoesNotReleaseWritesWaitingForALaterRead() async throws {
        let first = HeldStore()
        let second = HeldStore()
        let queue = MutationQueue()
        _ = await queue.add(change("a"))
        await queue.attachPersistence(first)
        let read = Task { await queue.hydrate() }
        try await waitUntil("the first read's save starts") { first.calls.count == 1 }
        // A new backend attaches before the first read returns. A write
        // made now waits for the new backend's read and save.
        await queue.attachPersistence(second)
        let added = Flag()
        let write = Task {
            _ = await queue.add(self.change("b"))
            added.set()
        }
        try await waitUntil("the write is queued") { await queue.all().contains { $0.change.row_id == "b" } }
        first.finish(0)
        await read.value
        try await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertFalse(added.isSet, "the write returned before the new backend read or saved anything")
        XCTAssertEqual(second.calls.count, 0)
        let secondRead = Task { await queue.hydrate() }
        try await waitUntil("the new backend's save starts") { second.calls.count >= 1 }
        for i in second.calls.indices { second.finish(i) }
        await secondRead.value
        await write.value
        XCTAssertTrue(added.isSet)
    }

    /// A read waits for the save it starts, not for saves of writes that
    /// arrive after it.
    func testAReadReturnsWhileLaterWritesKeepSaving() async throws {
        let store = HeldStore()
        let queue = MutationQueue()
        _ = await queue.add(change("a"))
        await queue.attachPersistence(store)
        let done = Flag()
        let read = Task {
            await queue.hydrate()
            done.set()
        }
        try await waitUntil("the read's save starts") { store.calls.count == 1 }
        // A new write starts its own save before each earlier one ends.
        var writes: [Task<Void, Never>] = []
        for i in 0..<5 {
            writes.append(Task { _ = await queue.add(self.change("w\(i)")) })
            try await waitUntil("save \(i + 1) starts") { store.calls.count == i + 2 }
            store.finish(i)
        }
        try await waitUntil("the read returns while later saves run") { done.isSet }
        store.finish(5)
        await read.value
        for w in writes { await w.value }
    }

    final class Flag: @unchecked Sendable {
        private let lock = NSLock()
        private var value = false
        func set() { lock.lock(); value = true; lock.unlock() }
        var isSet: Bool { lock.lock(); defer { lock.unlock() }; return value }
    }
}
