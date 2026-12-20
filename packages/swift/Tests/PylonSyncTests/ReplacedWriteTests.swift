import XCTest
import PylonClient
@testable import PylonSync

/// Replaced writes (`MutationQueue.replacements()`). The invariant the queue
/// keeps: an unapplied queued write X is replaced iff the later writes of its
/// row, made by the same owner, that are still queued unapplied or that the
/// server applied while X was queued, cover all of X. "Later" is write order.
/// Parity with TS `outbox-replaced.test.ts`.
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
        await q.replacements()[id]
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

    func testALaterDeleteReplacesEveryEarlierWriteAndALaterInsertReplacesAnInsertOrDeleteOnly() async {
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
        let after = await q.add(update("n1", ["title": .string("B")]))
        let deleteAfterUpdate = await replacedBy(q, del)
        XCTAssertNil(deleteAfterUpdate)
        let again = await q.add(ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1")]))
        let deleteBy = await replacedBy(q, del)
        let afterBy = await replacedBy(q, after)
        XCTAssertEqual(deleteBy, again)
        XCTAssertNil(afterBy)
    }

    func testAnInsertSentAgainDoesNotReplaceTheLaterRefusedUpdatesOfItsRow() async {
        // A new note and an edit of it, both refused; the app sends the
        // insert again as a new write.
        let q = await freshQueue(MemoryStore())
        let insert = await q.add(ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1")]))
        let edit = await q.add(update("n1", ["title": .string("Edited"), "body": .string("text")]))
        await q.markFailed(insert, error: "refused")
        await q.markFailed(edit, error: "refused")
        await q.remove(insert)
        let again = await q.add(ClientChange(entity: "Note", row_id: "n1", kind: .insert, data: ["id": .string("n1")]))
        let editBy = await replacedBy(q, edit)
        XCTAssertNil(editBy)
        await q.markFailed(again, error: "refused")
        let editByAfter = await replacedBy(q, edit)
        XCTAssertNil(editByAfter)
    }

    func testAWriteOfAnotherOwnerReplacesNothingAlsoAfterItIsDiscardedOrApplied() async {
        let store = MemoryStore()
        let q = await freshQueue(store)
        let bs = await q.add(update("n1", ["title": .string("B's")]), owner: "user-b", ownerKnown: true)
        await q.markFailed(bs, error: "refused")
        let asWrite = await q.add(update("n1", ["title": .string("A's")]), owner: "user-a", ownerKnown: true)
        let byA = await replacedBy(q, bs)
        XCTAssertNil(byA)
        let unknown = await q.add(update("n1", ["title": .string("owner not known yet")]), ownerPending: true)
        let byUnknown = await replacedBy(q, bs)
        XCTAssertNil(byUnknown)
        await q.discard(asWrite)
        await q.markApplied(unknown)
        await q.clear()
        let after = await replacedBy(q, bs)
        XCTAssertNil(after)
        let reloaded = await replacedBy(await freshQueue(store), bs)
        XCTAssertNil(reloaded)
    }

    func testAStoredQueueOfAnOlderClientGetsWriteOrdersAndItsStoredRecordsAreDropped() async {
        let store = MemoryStore()
        var seeded: [PendingMutation] = []
        for (id, at, title, by) in [("mut_old_a", 10.0, "A", nil), ("mut_old_b", 20.0, "B", "mut_gone_insert")] {
            var m = PendingMutation(
                id: id,
                change: ClientChange(entity: "Note", row_id: "n1", kind: .update, data: ["title": .string(title)], op_id: id),
                status: .failed,
                error: "refused"
            )
            m.queuedAt = at
            m.replacedBy = by
            seeded.append(m)
        }
        await store.seed(seeded)
        let q = await freshQueue(store)
        let byA = await replacedBy(q, "mut_old_a")
        let byB = await replacedBy(q, "mut_old_b")
        XCTAssertEqual(byA, "mut_old_b")
        XCTAssertNil(byB)
        _ = await q.add(update("n2", ["title": .string("C")]))
        let stored = await store.stored
        let a = stored.first { $0.id == "mut_old_a" }
        let b = stored.first { $0.id == "mut_old_b" }
        XCTAssertNil(b?.replacedBy)
        XCTAssertLessThan(a!.writeOrder!, b!.writeOrder!)
        XCTAssertLessThan(b!.writeOrder!, stored.last!.writeOrder!)
    }

    func testAddingWritesOfManyRowsTakesTimeInProportionToTheirNumber() async {
        func time(_ count: Int) async -> Double {
            let q = MutationQueue()
            let start = Date()
            for i in 0..<count { _ = await q.add(update("n\(i)", ["title": .string("x")])) }
            _ = await q.replacements()
            return Date().timeIntervalSince(start)
        }
        _ = await time(1000)
        let small = max(await time(2000), 0.001)
        let large = await time(8000)
        // 4x the writes: about 4x the time; a scan per add is about 16x.
        XCTAssertLessThan(large / small, 9)
    }

    // MARK: The invariant over random histories

    private struct RefWrite {
        var id: String
        var row: String
        var kind: ChangeKind
        var sent: Set<String>
        var owner: String?
        var ownerKnown: Bool
        var pending: Bool
        var order: Int
        /// What applied later writes covered of this one while it was queued.
        var applied: [(id: String, cover: Set<String>?)] = []
    }

    /// nil = all of it.
    private func refCovers(_ x: RefWrite, _ y: RefWrite) -> Set<String>?? {
        if x.pending || y.pending || x.ownerKnown != y.ownerKnown || x.owner != y.owner { return .none }
        switch y.kind {
        case .delete: return .some(nil)
        case .insert: return x.kind == .update ? .none : .some(nil)
        case .update: return x.kind == .update ? .some(y.sent) : .none
        }
    }

    private func refReplacers(_ x: RefWrite, _ queued: [RefWrite]) -> Set<String>? {
        var covers = x.applied
        for y in queued where y.row == x.row && y.order > x.order {
            if case .some(let cover) = refCovers(x, y) { covers.append((y.id, cover)) }
        }
        let ids = Set(covers.map(\.id))
        if covers.contains(where: { $0.cover == nil }) { return ids }
        guard x.kind == .update, !x.sent.isEmpty else { return nil }
        let fields = covers.reduce(into: Set<String>()) { $0.formUnion($1.cover ?? []) }
        return x.sent.isSubset(of: fields) ? ids : nil
    }

    /// mulberry32, as the TS test uses.
    private struct Random {
        var a: UInt32
        mutating func next() -> Double {
            a = a &+ 0x6d2b_79f5
            var t = a
            t = (t ^ (t >> 15)) &* (t | 1)
            t ^= t &+ ((t ^ (t >> 7)) &* (t | 61))
            return Double(t ^ (t >> 14)) / 4_294_967_296
        }
        mutating func pick<T>(_ list: [T]) -> T? {
            list.isEmpty ? nil : list[min(Int(next() * Double(list.count)), list.count - 1)]
        }
    }

    private func runHistory(seed: UInt32, steps: Int) async throws {
        var random = Random(a: seed)
        let store = MemoryStore()
        var q = await freshQueue(store)
        var ref: [String: RefWrite] = [:]
        var order = 0
        let rows = ["r1", "r2"]
        let owners: [String?] = ["a", "b", nil]
        let fields = ["title", "body", "pinned"]

        func queued() async -> [RefWrite] {
            await q.all().filter { $0.status != .applied }.map { ref[$0.id]! }
        }
        func check(_ label: String) async throws {
            let actual = await q.replacements()
            let all = await q.all()
            let refs = await queued()
            for x in refs {
                let expected = refReplacers(x, refs)
                let got = actual[x.id]
                if (expected == nil) != (got == nil) || (expected != nil && !expected!.contains(got!)) {
                    XCTFail("seed \(seed) \(label): \(x.id) expected \(expected.map { $0.sorted().joined(separator: ",") } ?? "none"), got \(got ?? "none")")
                    throw CancellationError()
                }
            }
            for m in all where m.status == .applied && actual[m.id] != nil {
                XCTFail("seed \(seed) \(label): applied \(m.id) has a mark")
                throw CancellationError()
            }
        }

        for step in 0..<steps {
            let r = random.next()
            if r < 0.35 {
                let row = random.pick(rows)!
                let k = random.next()
                var change: ClientChange
                var sent = Set<String>()
                if k < 0.15 {
                    change = ClientChange(entity: "Note", row_id: row, kind: .insert, data: ["id": .string(row)])
                } else if k < 0.25 {
                    change = ClientChange(entity: "Note", row_id: row, kind: .delete)
                } else {
                    var data: [String: JSONValue] = [:]
                    for f in fields where random.next() < 0.45 {
                        data[f] = .string("v\(Int(random.next() * 9))")
                        sent.insert(f)
                    }
                    change = ClientChange(entity: "Note", row_id: row, kind: .update, data: data)
                }
                let pending = random.next() < 0.1
                let owner = random.pick(owners)!
                let id = await q.add(change, owner: owner, ownerKnown: !pending, ownerPending: pending)
                order += 1
                ref[id] = RefWrite(
                    id: id, row: row, kind: change.kind, sent: sent,
                    owner: pending ? nil : owner, ownerKnown: !pending, pending: pending, order: order)
            } else if r < 0.5 {
                if let m = random.pick(await q.pending()) { await q.markFailed(m.id, error: "refused") }
            } else if r < 0.65 {
                if let m = random.pick(await q.pending()) {
                    let y = ref[m.id]!
                    for x in await queued() where x.id != y.id && x.row == y.row && x.order < y.order {
                        if case .some(let cover) = refCovers(x, y) { ref[x.id]!.applied.append((y.id, cover)) }
                    }
                    await q.markApplied(m.id)
                }
            } else if r < 0.72 {
                await q.clear()
            } else if r < 0.8 {
                if let m = random.pick(await q.all().filter { $0.status == .failed }) { await q.remove(m.id) }
            } else if r < 0.85 {
                if let m = random.pick(await q.all().filter { $0.status != .applied }) { await q.discard(m.id) }
            } else if r < 0.9 {
                let owner = random.pick(owners)!
                for m in await q.all() where m.ownerPending == true {
                    ref[m.id]!.owner = owner
                    ref[m.id]!.ownerKnown = true
                    ref[m.id]!.pending = false
                }
                await q.stampPendingOwner(owner)
            } else {
                // Reload: another queue reads what this one stored.
                q = await freshQueue(store)
                try await check("reload at \(step)")
            }
            try await check("step \(step)")
        }
    }

    func testEveryMarkMatchesTheReferenceOverRandomHistoriesAndReloads() async throws {
        for seed in UInt32(1)...200 { try await runHistory(seed: seed, steps: 60) }
    }
}
