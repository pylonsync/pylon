import XCTest
import PylonClient
@testable import PylonSync

/// A queued write records which earlier writes of the same row it replaces,
/// in queue order, and the record stays with the stored queue. Parity with
/// TS `outbox-replaced.test.ts`.
final class ReplacedWriteTests: XCTestCase {
    actor MemoryStore: MutationQueuePersistence {
        var stored: [PendingMutation] = []
        func saveAll(_ mutations: [PendingMutation]) async throws {
            // Through JSON, as SQLitePersistence stores entries.
            let data = try JSONEncoder().encode(mutations)
            stored = try JSONDecoder().decode([PendingMutation].self, from: data)
        }
        func loadAll() async throws -> [PendingMutation] { stored }
        func seed(_ entries: [PendingMutation]) { stored = entries }
    }

    private func update(_ row: String, _ data: [String: JSONValue]) -> ClientChange {
        ClientChange(entity: "Note", row_id: row, kind: .update, data: data)
    }

    private func replacedBy(_ q: MutationQueue, _ id: String) async -> String? {
        await q.all().first { $0.id == id }?.replacedBy
    }

    private func freshQueue(_ store: MemoryStore) async -> MutationQueue {
        let q = MutationQueue(persistence: store)
        await q.hydrate()
        return q
    }

    func testALaterUpdateOfTheSameFieldReplacesAnEarlierUpdateAlsoAfterItIsApplied() async {
        let store = MemoryStore()
        let q = await freshQueue(store)
        let a = await q.add(update("n1", ["title": .string("A"), "updatedAt": .string("1")]))
        let other = await q.add(update("n2", ["title": .string("B"), "updatedAt": .string("1")]))
        let b = await q.add(update("n1", ["title": .string("B"), "updatedAt": .string("2")]))
        let byA = await replacedBy(q, a)
        let byOther = await replacedBy(q, other)
        let byB = await replacedBy(q, b)
        XCTAssertEqual(byA, b)
        XCTAssertNil(byOther)
        XCTAssertNil(byB)

        await q.markFailed(a, error: "too short", code: "VALIDATION_FAILED")
        await q.markApplied(b)
        await q.clear()
        let reloaded = await freshQueue(store)
        let ids = await reloaded.all().map(\.id)
        XCTAssertEqual(ids, [a, other])
        let stillReplaced = await replacedBy(reloaded, a)
        XCTAssertEqual(stillReplaced, b)
    }

    func testAnUpdateOfTwoFieldsIsReplacedOnceLaterUpdatesSetBoth() async {
        let q = await freshQueue(MemoryStore())
        let both = await q.add(update("n1", ["title": .string("A"), "body": .string("a"), "updatedAt": .string("1")]))
        _ = await q.add(update("n1", ["title": .string("B"), "updatedAt": .string("2")]))
        let afterTitle = await replacedBy(q, both)
        XCTAssertNil(afterTitle)
        let body = await q.add(update("n1", ["body": .string("b"), "updatedAt": .string("3")]))
        let afterBody = await replacedBy(q, both)
        XCTAssertEqual(afterBody, body)
    }

    func testAnUpdateOfAnotherFieldDoesNotReplaceAWrite() async {
        let q = await freshQueue(MemoryStore())
        let title = await q.add(update("n1", ["title": .string("A")]))
        _ = await q.add(update("n1", ["pinned": .bool(true)]))
        let by = await replacedBy(q, title)
        XCTAssertNil(by)
    }

    func testALaterDeleteOrInsertReplacesEveryEarlierWriteAndAnUpdateReplacesNoInsertOrDelete() async {
        let q = await freshQueue(MemoryStore())
        let insert = await q.add(ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1")]))
        let rename = await q.add(update("n1", ["title": .string("A")]))
        let insertAfterUpdate = await replacedBy(q, insert)
        XCTAssertNil(insertAfterUpdate)
        let del = await q.add(ClientChange(entity: "Note", row_id: "n1", kind: .delete))
        let insertBy = await replacedBy(q, insert)
        let renameBy = await replacedBy(q, rename)
        XCTAssertEqual(insertBy, del)
        XCTAssertEqual(renameBy, del)
        _ = await q.add(update("n1", ["title": .string("B")]))
        let deleteAfterUpdate = await replacedBy(q, del)
        XCTAssertNil(deleteAfterUpdate)
        let again = await q.add(ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1")]))
        let deleteBy = await replacedBy(q, del)
        XCTAssertEqual(deleteBy, again)
    }

    func testAStoredQueueWithoutReplacementRecordsGetsThemWhenItIsRead() async {
        let store = MemoryStore()
        var seeded: [PendingMutation] = []
        for (id, at, title) in [("mut_old_a", 10.0, "A"), ("mut_old_b", 20.0, "B")] {
            var m = PendingMutation(
                id: id,
                change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string(title)], op_id: id),
                status: .failed,
                error: "refused"
            )
            m.queuedAt = at
            seeded.append(m)
        }
        await store.seed(seeded)
        let q = await freshQueue(store)
        let byA = await replacedBy(q, "mut_old_a")
        let byB = await replacedBy(q, "mut_old_b")
        XCTAssertEqual(byA, "mut_old_b")
        XCTAssertNil(byB)
        // The read saves the record.
        _ = await q.add(update("n2", ["title": .string("C")]))
        let stored = await store.stored.first { $0.id == "mut_old_a" }?.replacedBy
        XCTAssertEqual(stored, "mut_old_b")
    }
}
