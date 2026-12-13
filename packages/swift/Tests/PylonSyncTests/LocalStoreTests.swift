import XCTest
import PylonClient
@testable import PylonSync

final class LocalStoreTests: XCTestCase {

    func testInsertUpdateDelete() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "do laundry", "done": false]))
        XCTAssertEqual(store.list("Todo").count, 1)
        XCTAssertEqual(store.get("Todo", id: "t1")?["title"]?.stringValue, "do laundry")

        store.applyChange(ChangeEvent(seq: 2, entity: "Todo", row_id: "t1", kind: .update, data: ["done": true]))
        XCTAssertEqual(store.get("Todo", id: "t1")?["done"]?.boolValue, true)
        XCTAssertEqual(store.get("Todo", id: "t1")?["title"]?.stringValue, "do laundry", "update should preserve unpatched fields")

        store.applyChange(ChangeEvent(seq: 3, entity: "Todo", row_id: "t1", kind: .delete))
        XCTAssertNil(store.get("Todo", id: "t1"))
    }

    /// Parity with "a late delete confirmation keeps a row the server wrote
    /// after the delete" in conflict-detection.test.ts.
    func testALateDeleteConfirmationKeepsANewerRow() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1"]))
        store.optimisticDelete("Note", id: "n1")
        store.applyChange(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .delete))
        store.applyChange(ChangeEvent(seq: 6, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "new"]))
        store.confirmDelete("Note", id: "n1", seq: 5)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "new")
    }

    /// Parity with "a delete confirmation for a row the server wrote later
    /// keeps out events older than the delete".
    func testADeleteConfirmationForANewerRowKeepsOutOlderEvents() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 6, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "new"]))
        store.confirmDelete("Note", id: "n1", seq: 5)
        store.applyChange(ChangeEvent(seq: 4, entity: "Note", row_id: "n1", kind: .update, data: ["title": "stale"]))
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "new")
    }

    /// A confirmed delete of a row with another delete still queued keeps
    /// the guard and records the server tombstone: rolling back the queued
    /// delete does not bring the row back.
    func testAConfirmedDeleteWithAnotherQueuedKeepsTheGuardAndTheTombstone() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1"]))
        store.optimisticDelete("Note", id: "n1")
        store.confirmDelete("Note", id: "n1", seq: 5, keepGuard: true)
        store.applyChange(ChangeEvent(seq: 6, entity: "Note", row_id: "n1", kind: .update, data: ["title": "edited"]))
        XCTAssertNil(store.get("Note", id: "n1"), "the queued delete's guard holds")
        store.restoreRow("Note", id: "n1", prev: ["id": "n1"])
        XCTAssertNil(store.get("Note", id: "n1"), "the server tombstone outranks the rollback")
    }

    /// Parity with "a rollback after a late delete confirmation keeps a row
    /// the server wrote after the delete".
    func testARollbackAfterALateDeleteConfirmationKeepsANewerRow() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 6, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "new"]))
        store.confirmDelete("Note", id: "n1", seq: 5)
        store.restoreRow("Note", id: "n1", prev: ["id": "n1", "title": "before edit"], prevSeq: 6)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "before edit")
    }

    /// Parity with "a late delete confirmation keeps a row a reconcile
    /// brought back".
    func testALateDeleteConfirmationKeepsARowAReconcileBroughtBack() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .delete))
        store.applyReconcileBatch("Note", upserts: [["id": "n1", "title": "re-created"]], removalIds: [], tombstoneSeq: 6)
        store.confirmDelete("Note", id: "n1", seq: 5)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "re-created")
    }

    /// Parity with "a rollback keeps a row the server re-created after the
    /// snapshot was taken".
    func testARollbackKeepsARowReCreatedAfterTheSnapshot() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "old"]))
        let prevSeq = store.serverSeq("Note", id: "n1")
        store.optimisticUpdate("Note", id: "n1", ["title": "mine"])
        store.applyChange(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .delete))
        store.applyChange(ChangeEvent(seq: 6, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "re-created"]))
        store.restoreRow("Note", id: "n1", prev: ["id": "n1", "title": "old"], prevSeq: prevSeq)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "re-created")
    }

    /// Parity with "a rejected edit leaves the fields the server changed
    /// while it was in flight".
    func testARebaseKeepsServerFieldsChangedAfterTheEdit() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a", "done": false]))
        store.optimisticUpdate("Note", id: "n1", ["title": "mine"])
        store.applyChange(ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["done": true]))
        XCTAssertTrue(store.rebaseRow("Note", id: "n1", pending: []))
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "a", "done": true])
    }

    /// Parity with "a rejected delete brings back the row as the server
    /// changed it while the delete was in flight".
    func testARebaseOfADeleteBringsBackTheServersRow() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a"]))
        store.optimisticDelete("Note", id: "n1")
        store.applyChange(ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["title": "b"]))
        XCTAssertNil(store.get("Note", id: "n1"))
        XCTAssertTrue(store.rebaseRow("Note", id: "n1", pending: []))
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "b"])
    }

    /// Parity with "a rejected edit keeps the other edits on the row still
    /// pending".
    func testARebaseKeepsTheOtherPendingEdits() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a", "body": "x"]))
        store.optimisticUpdate("Note", id: "n1", ["title": "mine"])
        store.optimisticUpdate("Note", id: "n1", ["body": "y"])
        let second = ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["body": "y"])
        XCTAssertTrue(store.rebaseRow("Note", id: "n1", pending: [second]))
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "a", "body": "y"])
    }

    func testTombstoneBlocksStaleResurrect() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 5, entity: "Todo", row_id: "t1", kind: .delete))
        // Older insert should be dropped.
        store.applyChange(ChangeEvent(seq: 3, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "stale"]))
        XCTAssertNil(store.get("Todo", id: "t1"), "delete should win over older insert")

        // Newer insert (post-tombstone) should land.
        store.applyChange(ChangeEvent(seq: 7, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "fresh"]))
        XCTAssertEqual(store.get("Todo", id: "t1")?["title"]?.stringValue, "fresh")
    }

    func testInsertEnforcesAuthoritativeId() {
        let store = LocalStore()
        // Server bug / hostile event — payload claims id="evil" but row_id is "t1".
        store.applyChange(ChangeEvent(seq: 1, entity: "Todo", row_id: "t1", kind: .insert, data: ["id": "evil", "title": "attempted overwrite"]))
        let row = store.get("Todo", id: "t1")
        XCTAssertEqual(row?["id"]?.stringValue, "t1", "row_id must override any id field in the payload")
    }

    func testOptimisticDeleteThenServerInsertStaysGone() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 5, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "x"]))
        store.optimisticDelete("Todo", id: "t1")
        // Concurrent server replay of the original insert (older seq) — must be ignored.
        store.applyChange(ChangeEvent(seq: 4, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "x-replay"]))
        XCTAssertNil(store.get("Todo", id: "t1"))
    }

    func testListenerFiresOnApply() {
        let store = LocalStore()
        // Reference-typed counter: a @Sendable listener can't mutate a
        // captured local var under Swift 6 strict concurrency. The
        // store fires listeners synchronously here, so no real race.
        final class Counter: @unchecked Sendable {
            private(set) var value = 0
            func bump() { value += 1 }
        }
        let calls = Counter()
        let unsubscribe = store.subscribe { calls.bump() }
        store.applyChanges([ChangeEvent(seq: 1, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "x"])])
        XCTAssertEqual(calls.value, 1)
        unsubscribe()
        store.applyChanges([ChangeEvent(seq: 2, entity: "Todo", row_id: "t2", kind: .insert, data: ["title": "y"])])
        XCTAssertEqual(calls.value, 1, "after unsubscribe, listener stops firing")
    }

    func testClearAllDropsRowsAndTombstones() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "x"]))
        store.applyChange(ChangeEvent(seq: 2, entity: "Todo", row_id: "t2", kind: .delete))
        store.clearAll()
        XCTAssertEqual(store.list("Todo").count, 0)
        // Post-clear, an old-seq insert that the tombstone would have blocked must now land.
        store.applyChange(ChangeEvent(seq: 1, entity: "Todo", row_id: "t2", kind: .insert, data: ["title": "y"]))
        XCTAssertEqual(store.get("Todo", id: "t2")?["title"]?.stringValue, "y")
    }
}
