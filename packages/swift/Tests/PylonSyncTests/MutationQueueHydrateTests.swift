import XCTest
import PylonClient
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

    private func waitForLoad(_ store: SlowStore) async throws {
        for _ in 0..<200 where !(await store.loading) { try await Task.sleep(nanoseconds: 5_000_000) }
    }

    func testAWriteAddedDuringTheReadIsSavedAfterTheStoredOnes() async throws {
        let store = SlowStore()
        let queue = MutationQueue()
        await queue.attachPersistence(store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        let added = await queue.add(ClientChange(entity: "A", row_id: "new", kind: .delete))
        let early = await store.saves
        XCTAssertEqual(early, [], "nothing is saved before the stored queue is read")
        await store.finishLoad(.success([stored("old")]))
        await hydration.value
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
        let added = await queue.add(ClientChange(entity: "A", row_id: "new", kind: .delete))
        await store.finishLoad(.success([]))
        await hydration.value
        let last = await store.saves.last
        XCTAssertEqual(last, [added])
    }

    func testAFailedReadLeavesTheStoredQueueAlone() async throws {
        let store = SlowStore()
        let queue = MutationQueue(persistence: store)
        let hydration = Task { await queue.hydrate() }
        try await waitForLoad(store)
        await store.finishLoad(.failure(URLError(.cannotOpenFile)))
        await hydration.value
        _ = await queue.add(ClientChange(entity: "A", row_id: "new", kind: .delete))
        let saves = await store.saves
        XCTAssertEqual(saves, [])
    }
}
