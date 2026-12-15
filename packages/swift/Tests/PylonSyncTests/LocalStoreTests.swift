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

    private func pending(_ store: LocalStore, _ opId: String, _ kind: ChangeKind, _ id: String, _ data: Row? = nil) {
        store.applyPendingWrite(opId: opId, change: ClientChange(entity: "Note", row_id: id, kind: kind, data: data))
    }

    /// Parity with "an acked delete keeps a row the server wrote after the
    /// delete" in conflict-detection.test.ts.
    func testAnAckedDeleteKeepsANewerRow() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1"]))
        pending(store, "op_d", .delete, "n1")
        store.applyChange(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .delete))
        store.applyChange(ChangeEvent(seq: 6, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "new"]))
        store.ackWrite("Note", id: "n1", opId: "op_d", seq: 5)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "new")
    }

    /// Parity with "an acked delete keeps a row a reconcile brought back".
    func testAnAckedDeleteKeepsARowAReconcileBroughtBack() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1"]))
        pending(store, "op_d", .delete, "n1")
        store.applyChange(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .delete))
        store.applyReconcileBatch("Note", upserts: [["id": "n1", "title": "re-created"]], removalIds: [], tombstoneSeq: 6)
        store.ackWrite("Note", id: "n1", opId: "op_d", seq: 5)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "re-created")
    }

    /// An acknowledged write stays shown until the server row reaches its
    /// seq: a change event, or the cursor passing it.
    func testAnAckedWriteStaysUntilItsSeqArrives() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a", "done": false]))
        pending(store, "op_u", .update, "n1", ["title": "mine"])
        store.ackWrite("Note", id: "n1", opId: "op_u", seq: 3)
        store.applyChange(ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["done": true]))
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "mine", "done": true])
        store.applyChange(ChangeEvent(seq: 3, entity: "Note", row_id: "n1", kind: .update, data: ["title": "mine"]))
        // Released: a later server change to the field shows.
        store.applyChange(ChangeEvent(seq: 4, entity: "Note", row_id: "n1", kind: .update, data: ["title": "theirs"]))
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "theirs")

        pending(store, "op_v", .update, "n1", ["title": "again"])
        store.ackWrite("Note", id: "n1", opId: "op_v", seq: 9)
        store.releaseAcked(8)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "again")
        store.releaseAcked(9)
        XCTAssertEqual(store.get("Note", id: "n1")?["title"]?.stringValue, "theirs")
    }

    /// Parity with "a rejected edit leaves a row the server re-created
    /// meanwhile".
    func testARejectedEditLeavesARowReCreatedMeanwhile() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "old"]))
        pending(store, "op_u", .update, "n1", ["title": "mine"])
        store.applyChange(ChangeEvent(seq: 5, entity: "Note", row_id: "n1", kind: .delete))
        store.applyChange(ChangeEvent(seq: 6, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "re-created"]))
        store.dropWrite("Note", id: "n1", opId: "op_u")
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "re-created"])
    }

    /// Parity with "a rejected edit leaves the fields the server changed
    /// while it was in flight".
    func testARejectedEditKeepsServerFieldsChangedAfterTheEdit() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a", "done": false]))
        pending(store, "op_u", .update, "n1", ["title": "mine"])
        store.applyChange(ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["done": true]))
        store.dropWrite("Note", id: "n1", opId: "op_u")
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "a", "done": true])
    }

    /// Parity with "a rejected delete brings back the row as the server
    /// changed it while the delete was in flight".
    func testARejectedDeleteBringsBackTheServersRow() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a"]))
        pending(store, "op_d", .delete, "n1")
        store.applyChange(ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["title": "b"]))
        XCTAssertNil(store.get("Note", id: "n1"))
        store.dropWrite("Note", id: "n1", opId: "op_d")
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "b"])
    }

    /// Parity with "a rejected edit keeps the other edits on the row still
    /// pending".
    func testARejectedEditKeepsTheOtherPendingEdits() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a", "body": "x"]))
        pending(store, "op_1", .update, "n1", ["title": "mine"])
        pending(store, "op_2", .update, "n1", ["body": "y"])
        store.dropWrite("Note", id: "n1", opId: "op_1")
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "a", "body": "y"])
    }

    /// Parity with "rows written to disk hold no local edits".
    func testRowsWrittenToDiskHoldNoLocalEdits() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a", "done": false]))
        pending(store, "op_u", .update, "n1", ["title": "mine"])
        let saved = store.applyChangesInMemory([
            ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["done": true]),
        ])
        XCTAssertEqual(saved.first?.data, ["id": "n1", "title": "a", "done": true])
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "mine", "done": true])
    }

    /// Parity with "a reconcile updates the server row under a pending
    /// write" in reconcile.test.ts.
    func testAReconcileUpdatesTheServerRowUnderAPendingWrite() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "a", "done": false]))
        pending(store, "op_u", .update, "n1", ["title": "mine"])
        store.applyReconcileBatch("Note", upserts: [["id": "n1", "title": "a", "done": true]], removalIds: [], tombstoneSeq: 1)
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "mine", "done": true])
        store.dropWrite("Note", id: "n1", opId: "op_u")
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "a", "done": true])
    }

    /// Parity with "an optimistic row from a server call goes when the
    /// server's row arrives".
    func testAnUnqueuedInsertGoesWhenTheServersRowArrives() {
        let store = LocalStore()
        store.optimisticInsertWithId("Note", id: "n1", ["title": "ghost"])
        store.applyChange(ChangeEvent(seq: 1, entity: "Note", row_id: "n1", kind: .insert, data: ["id": "n1", "title": "server"]))
        store.applyChange(ChangeEvent(seq: 2, entity: "Note", row_id: "n1", kind: .update, data: ["title": "edited"]))
        XCTAssertEqual(store.get("Note", id: "n1"), ["id": "n1", "title": "edited"])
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

    func testPendingDeleteThenServerInsertStaysGone() {
        let store = LocalStore()
        store.applyChange(ChangeEvent(seq: 5, entity: "Todo", row_id: "t1", kind: .insert, data: ["title": "x"]))
        store.applyPendingWrite(opId: "op_d", change: ClientChange(entity: "Todo", row_id: "t1", kind: .delete))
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
