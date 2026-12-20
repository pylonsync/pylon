import Foundation
import PylonClient

/// Thrown by `SyncEngine.insert` / `update` / `delete` when the server
/// rejects the write (policy denial, validation, conflict). The optimistic
/// change is rolled back before the call throws. Parity with the TS
/// `MutationRejectedError`.
///
/// `code` is the server's error code when it sent one (`POLICY_DENIED`,
/// `VALIDATION_FAILED`, ...). `DISCARDED` means the write never reached the
/// server: an identity change dropped it from the queue.
public struct MutationRejectedError: Error, Sendable, Equatable {
    public let code: String
    public let message: String
    public let opId: String
    public let entity: String
    public let rowId: String
    public let kind: ChangeKind

    public init(code: String?, message: String, opId: String, entity: String, rowId: String, kind: ChangeKind) {
        self.code = code ?? "REJECTED"
        self.message = message
        self.opId = opId
        self.entity = entity
        self.rowId = rowId
        self.kind = kind
    }
}

public struct PendingMutation: Sendable, Codable, Hashable {
    public var id: String
    public var change: ClientChange
    public var status: Status
    public var error: String?
    /// Server error code for a failed mutation, when the server sent one.
    public var errorCode: String?
    /// User id the write was made as (`nil` with `ownerKnown == true` =
    /// anonymous). Persisted with the queue so a write is only ever pushed
    /// as the user who made it. `ownerKnown` is nil/false for writes
    /// queued by an older client. Parity with TS `PendingMutation.owner`.
    public var owner: String?
    public var ownerKnown: Bool?
    /// Made before this run knew who is signed in: held until the first
    /// resolved session stamps `owner`. Parity with TS `ownerPending`.
    public var ownerPending: Bool?
    /// When the entry entered the queue (ms since the epoch; distinct, and
    /// later than every time the queue gave out or read). The stored queue
    /// reads back in this order. Missing on entries queued by an older client; reading
    /// the stored queue gives those the time of the stored entry before
    /// them. Parity with TS `PendingMutation.queuedAt`; unlike TS (several
    /// tabs write one stored queue), entries added this run always go
    /// after the stored ones.
    public var queuedAt: Double?
    /// The row as the app showed it before the write, for update/delete.
    /// `nil` for inserts and for writes on a row that was not shown.
    public var prevRow: Row?
    /// The order in which the write reached the queue (see
    /// `MutationQueue.replacements`). Persisted with the queue. Missing on
    /// entries stored by an older client. Parity with TS
    /// `PendingMutation.writeOrder`.
    public var writeOrder: Int?
    /// The fields of this update that later writes of the same row, made
    /// by the same owner, set when the server applied them while this write
    /// was queued. Persisted with the queue, so it holds after the later
    /// writes leave the queue. Parity with TS `PendingMutation.replacedFields`.
    public var replacedFields: [String]?
    /// Op id of the applied later write that completed `replacedFields`, or
    /// of an applied later insert or delete that replaces all of this write.
    /// Persisted with the queue. `MutationQueue.replacements()` gives the
    /// full answer, which also counts later writes still queued. Parity with
    /// TS `PendingMutation.replacedBy`.
    public var replacedBy: String?

    public enum Status: String, Sendable, Codable, Hashable {
        case pending
        case applied
        case failed
    }

    public init(
        id: String,
        change: ClientChange,
        status: Status = .pending,
        error: String? = nil,
        prevRow: Row? = nil
    ) {
        self.id = id
        self.change = change
        self.status = status
        self.error = error
        self.prevRow = prevRow
    }
}

/// Persistence backend for the mutation queue. Implement against SQLite,
/// the filesystem, or any KV store. The default sync engine swaps in
/// `SQLiteMutationPersistence` from this module.
public protocol MutationQueuePersistence: Sendable {
    func saveAll(_ mutations: [PendingMutation]) async throws
    func loadAll() async throws -> [PendingMutation]
}

/// A backend that also takes a delta. The queue then writes only what
/// changed, so a stored entry it did not touch (one written by another
/// process, or one it could not decode) stays stored. Parity with the TS
/// `saveChanges`.
public protocol IncrementalMutationQueuePersistence: MutationQueuePersistence {
    /// One ordered, atomic write: store `upserts` and delete `removedIds`.
    func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws
}

/// A backend that queues a delta write before the call returns and runs
/// writes in call order. The queue then saves each change at once, also
/// while an earlier save runs, so a process that ends during that save
/// still stores the change. Parity with the TS `ordered` backend.
public protocol OrderedMutationQueuePersistence: IncrementalMutationQueuePersistence {
    /// Queue one `saveChanges` write and return. `done` runs once, with
    /// nil after the write or with its error.
    func startSaveChanges(
        upserts: [PendingMutation],
        removedIds: [String],
        done: @escaping @Sendable (Error?) -> Void
    )
}

/// Offline-safe write queue. Mutations are minted with a stable `op_id`
/// that doubles as the server-side idempotency key — replays on retry are
/// short-circuited server-side.
///
/// Mirrors `MutationQueue` from `packages/sync/src/index.ts`. Failed
/// mutations are kept (not dropped) so the UI can surface them to the
/// user. Applied mutations are pruned by `clear()`.
public actor MutationQueue {
    private var queue: [PendingMutation] = []
    /// The `writeGeneration` each mutation was added with (see `add`).
    /// Kept in memory only: a mutation read from storage has none.
    private var writeGenerations: [String: UInt64] = [:]
    private var persistence: MutationQueuePersistence?
    private enum StorageState { case unread, reading, read }
    /// The backend's stored queue: unread until `hydrate()` has read it,
    /// reading during the read, read after. Saves run only once it is read
    /// (a save before could replace stored entries this queue has not
    /// seen), except a wipe's save, which replaces the whole table.
    private var storage: StorageState = .unread
    /// Entries whose stored copy may differ from memory: the entry to
    /// upsert, or nil for a removal, with the change count when each was
    /// last marked. `dirtyOrder` is the order ids were first marked, which
    /// keeps new entries in queue order; it may hold ids no longer dirty
    /// (or twice), which saves skip, and is compacted when it grows.
    private var dirty: [String: (count: Int, entry: PendingMutation?)] = [:]
    private var dirtyOrder: [String] = []
    private var changeCount = 0
    /// For tests: how many entries wait for a save.
    var dirtyCount: Int { dirty.count }
    /// Ids this queue made that no save has started writing: storage
    /// cannot hold them, so removing one needs no write.
    private var local = Set<String>()
    /// A wipe is waiting: the next save replaces the whole table with the
    /// queue. SQLite has one writer (this process), so nothing stored
    /// since belongs to anyone else. Counts wipes, so a save keeps a wipe
    /// asked for while it ran.
    private var wipeRequest = 0
    private var wipeSaved = 0
    /// The stored queue is being read (or is about to be). A change made
    /// meanwhile returns once the read and the save after it finish.
    private var hydrationPending = false
    private var hydrationWaiters: [CheckedContinuation<Void, Never>] = []
    /// Counts `holdSavesForStorage` calls. A `hydrate()` finishes only the
    /// hold it started: a later attach starts a new one, and the earlier
    /// call must not release the writes that wait on it.
    private var hydrationGeneration = 0
    /// The running save loop. Saves run one at a time; changes made during
    /// one go in the next.
    private var saving: Task<Void, Never>?
    /// Saves started at once on an ordered backend (`saveAtOnce`) that
    /// have not finished, by key.
    private var savesAtOnce: [Int: Task<Void, Never>] = [:]
    private var nextSaveKey = 0
    /// Per dirty entry, the change count an unfinished save at once
    /// writes. A later save skips an entry an earlier one writes at the
    /// same count.
    private var writing: [String: Int] = [:]
    private var retryTask: Task<Void, Never>?
    private var saveFailures = 0
    /// Set by `stop()`: no retries until `resume()`. Saves of changes
    /// already made still run.
    private var stopped = false
    /// The highest change count covered by a finished save attempt that
    /// every earlier attempt finished before.
    private var attempted = 0
    /// Save attempts in the order they started, until each one and every
    /// attempt before it has finished. Overlapping saves can finish out of
    /// order: a later one must not confirm the writes of an earlier one
    /// still running. TS `attempts`.
    private var attempts: [(key: Int, covered: Int, done: Bool)] = []
    private var nextAttemptKey = 0
    /// `flush` callers, each released once an attempt covers its count.
    private var saveWaiters: [(count: Int, continuation: CheckedContinuation<Void, Never>)] = []
    /// Counts `attachPersistence` calls: a save loop stops when it changes.
    private var attachment = 0
    /// Callers waiting for a mutation's outcome, by op id.
    private var waiters: [String: [CheckedContinuation<Void, Error>]] = [:]
    /// Mutations added with `trackOutcome: true` whose caller has not
    /// called `waitForOutcome` yet, with the outcome if it already landed.
    /// Lets the caller push first and wait after: the push can apply the
    /// mutation and prune it from the queue before the wait starts.
    private var tracked: [String: Result<Void, Error>?] = [:]

    /// Call `hydrate()` once at startup, before adding writes: with a
    /// backend that only takes full snapshots, a save before the read
    /// replaces what is stored.
    /// The last queue time this queue gave out or read.
    private var lastQueuedAt: Double = 0
    /// The highest `writeOrder` this queue gave out or read.
    private var lastWriteOrder = 0
    /// Ids the last read of the stored queue returned.
    private var lastRead: Set<String> = []

    /// Ids of the entries that came from the stored queue in the last read.
    public func storedIds() -> Set<String> { lastRead }

    public init(persistence: MutationQueuePersistence? = nil) {
        self.persistence = persistence
    }

    /// Queue times are valid within ±2^52 ms (about 142,000 years from
    /// 1970). Larger ones come from a clock far off or from bad data: near
    /// the largest double, later times cannot be told apart. A read saves
    /// no time above the bound. Mirrors the TS `validTime`.
    static let validWithin: Double = 4_503_599_627_370_496 // 2^52

    static func validTime(_ at: Double?) -> Double? {
        guard let at, at.isFinite, at.magnitude <= validWithin else { return nil }
        return at
    }

    /// 1 µs after `x`, or the next double when that does not change it. At
    /// the largest finite double it stays there, so a queue time is never
    /// infinite. Mirrors the TS `advance`.
    static func advance(_ x: Double) -> Double {
        let t = x + 0.001
        if t > x, t.isFinite { return t }
        return x.nextUp.isFinite ? x.nextUp : x
    }

    /// Queue time for an entry added here: later than every queue time this
    /// queue gave out or read, 1 µs apart. The store orders writes by this
    /// time, so it keeps rising past the highest valid time; a read gives
    /// such entries valid, distinct times below it, in stored (rowid)
    /// order, which is the order they were added in.
    private func nextQueuedAt() -> Double {
        lastQueuedAt = max(Date().timeIntervalSince1970 * 1000, Self.advance(lastQueuedAt))
        return lastQueuedAt
    }

    public func attachPersistence(_ p: MutationQueuePersistence) {
        self.persistence = p
        attachment += 1
        writing.removeAll()
        holdSavesForStorage()
    }

    /// Hold saves until the stored queue is read. The engine calls it at
    /// the start of `start()`: a write made while the replica loads is
    /// saved after `hydrate()`, and `add` returns only then.
    public func holdSavesForStorage() {
        if storage != .reading { storage = .unread }
        hydrationPending = true
        hydrationGeneration += 1
    }

    /// No storage came after `holdSavesForStorage()`: writes waiting on the
    /// read are released. Saves stay held until a read succeeds.
    public func releaseSaves() {
        finishHydration()
    }

    /// The engine stopped: cancel a pending retry and schedule none.
    public func stop() {
        stopped = true
        retryTask?.cancel()
        retryTask = nil
    }

    /// The engine started again: a save that failed is tried now.
    public func resume() {
        stopped = false
        if saveFailures > 0 { scheduleSave() }
    }

    /// Load any persisted mutations from the backend. Call once at startup.
    /// Stored entries go ahead of writes added while the read was out
    /// (they are older, and the queue sends in order); an entry in both
    /// keeps its live value.
    public func hydrate() async {
        guard let persistence else { return }
        holdSavesForStorage()
        let generation = hydrationGeneration
        storage = .reading
        defer { finishHydration(generation) }
        // A restart reads what this queue's earlier saves wrote.
        await awaitSaves()
        let loaded: [PendingMutation]
        do {
            loaded = try await persistence.loadAll()
        } catch {
            storage = .unread
            // A wipe's save replaces the table without a read.
            scheduleSave()
            return
        }
        if wipeRequest != wipeSaved {
            // Wiped before or during the read: nothing stored is kept.
            storage = .read
            scheduleSave()
            finishHydration(generation)
            await awaitSaves()
            return
        }
        let stored = Set(loaded.map(\.id))
        lastRead = stored
        var live: [String: PendingMutation] = [:]
        for m in queue where live[m.id] == nil { live[m.id] = m }
        // Stored entries come from earlier runs; they go first, in queue
        // time order. A time set or changed here is saved.
        var older: [PendingMutation] = []
        var seen = Set<String>()
        for m in loaded where seen.insert(m.id).inserted {
            let current = live[m.id]
            // Removed here while saves were held: the next save deletes it.
            if current == nil, dirty[m.id] != nil { continue }
            older.append(current ?? m)
        }
        // One writer stores this queue. An entry stored without a valid time
        // (by an older client, or out of range) takes the latest time before
        // it, or the earliest stored time when none is before it, so it
        // ties with a neighbour. Sorting keeps the stored order for equal times,
        // and equal times are then made distinct in that order: the store
        // orders writes by time, then id.
        var before = older.compactMap { Self.validTime($0.queuedAt) }.min() ?? 0
        for i in older.indices {
            if let at = Self.validTime(older[i].queuedAt) {
                before = max(before, at)
            } else {
                older[i].queuedAt = before
                mark(older[i].id, older[i])
            }
        }
        older = older.enumerated()
            .sorted { ($0.element.queuedAt!, $0.offset) < ($1.element.queuedAt!, $1.offset) }
            .map(\.element)
        for i in older.indices.dropFirst() where older[i].queuedAt! <= older[i - 1].queuedAt! {
            older[i].queuedAt = Self.advance(older[i - 1].queuedAt!)
            mark(older[i].id, older[i])
        }

        let latest = older.last?.queuedAt ?? 0
        // Entries added this run before or during the read follow, in the
        // order they were added. Each gets a time after the one before it
        // when it has none or an earlier one (the clock moved back since the
        // stored entries were made), so the stored queue reads back in this
        // order.
        var fresh: [PendingMutation] = []
        for m in queue where seen.insert(m.id).inserted {
            fresh.append(m)
        }
        var previous = latest
        for i in fresh.indices {
            let at = fresh[i].queuedAt.flatMap(Self.validTime) ?? previous
            if at <= previous {
                fresh[i].queuedAt = Self.advance(previous)
                mark(fresh[i].id, fresh[i])
            }
            previous = fresh[i].queuedAt!
        }
        for m in fresh {
            // Added before storage attached, during the read, or moved.
            if !stored.contains(m.id) { mark(m.id, m) }
        }
        queue = older + fresh
        // A time past the highest valid one, which a read would not keep,
        // moves down to just below the next entry's time (or to the
        // highest valid time for the last entry). The order and distinct
        // times stay.
        var above: Double? = nil
        for i in queue.indices.reversed() {
            let limit = above.map { $0.nextDown } ?? Self.validWithin
            guard queue[i].queuedAt! > limit else { break }
            queue[i].queuedAt = limit
            mark(queue[i].id, queue[i])
            above = limit
        }
        lastQueuedAt = max(lastQueuedAt, queue.last?.queuedAt ?? 0)
        numberWrites(stored: stored)

        // Removals first, then upserts in queue order, so the table's
        // rowids follow the queue.
        var ordered = Set<String>()
        var order: [String] = []
        for id in dirtyOrder where dirty[id]?.entry == nil && ordered.insert(id).inserted { order.append(id) }
        for m in queue where dirty[m.id] != nil && ordered.insert(m.id).inserted { order.append(m.id) }
        dirtyOrder = order
        storage = .read
        scheduleSave()
        // Writes waiting on the read now wait for their own save attempt.
        finishHydration(generation)
        await awaitSaves()
    }

    /// Wait for the save loop and the saves started at once that run now.
    /// Saves that start while this waits are not waited for: with writes
    /// arriving all the time, there would always be one more.
    private func awaitSaves() async {
        let loop = saving
        let bound = nextSaveKey
        await loop?.value
        while let save = savesAtOnce.first(where: { $0.key < bound })?.value {
            await save.value
        }
    }

    /// Ends the hold `generation` started, unless a later hold replaced it.
    private func finishHydration(_ generation: Int) {
        guard generation == hydrationGeneration else { return }
        finishHydration()
    }

    private func finishHydration() {
        guard hydrationPending else { return }
        hydrationPending = false
        let waiters = hydrationWaiters
        hydrationWaiters.removeAll()
        for w in waiters { w.resume() }
        // No save follows the read: release callers waiting for one.
        if saving == nil, savesAtOnce.isEmpty { releaseWaiters(Int.max) }
    }

    /// Append a mutation. Returns the `op_id` for caller bookkeeping.
    /// `prevRow` is the pre-mutation row snapshot (update/delete) used to
    /// roll back on a permanent push rejection.
    ///
    /// `trackOutcome: true` records the outcome until `waitForOutcome(id)`
    /// is called, so the caller can push before it waits. Every tracked id
    /// must be waited on once.
    ///
    /// `writeGeneration`: the caller's number for the tenant the write was
    /// made for. `wipe(madeBefore:)` keeps the mutations of a later one.
    @discardableResult
    public func add(
        _ change: ClientChange,
        prevRow: Row? = nil,
        trackOutcome: Bool = false,
        owner: String? = nil,
        ownerKnown: Bool = false,
        ownerPending: Bool = false,
        writeGeneration: UInt64? = nil,
        onQueued: (@Sendable (PendingMutation) -> Void)? = nil
    ) async -> String {
        let id = "mut_\(Int(Date().timeIntervalSince1970 * 1000))_\(UUID().uuidString.prefix(8))"
        var changeWithOp = change
        changeWithOp.op_id = id
        var entry = PendingMutation(id: id, change: changeWithOp, prevRow: prevRow)
        entry.queuedAt = nextQueuedAt()
        lastWriteOrder += 1
        entry.writeOrder = lastWriteOrder
        if ownerKnown {
            entry.owner = owner
            entry.ownerKnown = true
        } else if ownerPending {
            entry.ownerPending = true
        }
        queue.append(entry)
        if let writeGeneration { writeGenerations[id] = writeGeneration }
        local.insert(id)
        if trackOutcome { tracked[id] = .some(nil) }
        // Before the save: a push that runs during it can settle the write.
        onQueued?(entry)
        await flush(upserts: [entry])
        return id
    }

    /// Give write orders to the entries that need one, as TS
    /// `numberWrites` does: a stored entry without one (an older client's)
    /// goes before every numbered entry, in queue order, and drops the
    /// replacement records that client stored; an entry that is not
    /// stored goes after every stored entry, in queue order.
    private func numberWrites(stored: Set<String>) {
        var lowest = 1
        var high = 0
        var legacy = 0
        for m in queue where stored.contains(m.id) {
            if let order = m.writeOrder {
                lowest = min(lowest, order)
                high = max(high, order)
            } else {
                legacy += 1
            }
        }
        var low = lowest - legacy
        for i in queue.indices where stored.contains(queue[i].id) && queue[i].writeOrder == nil {
            queue[i].replacedFields = nil
            queue[i].replacedBy = nil
            queue[i].writeOrder = low
            low += 1
            mark(queue[i].id, queue[i])
        }
        for i in queue.indices where !stored.contains(queue[i].id) {
            if queue[i].writeOrder.map({ $0 <= high }) ?? true {
                queue[i].writeOrder = high + 1
                mark(queue[i].id, queue[i])
            }
            high = queue[i].writeOrder!
        }
        lastWriteOrder = max(lastWriteOrder, high)
    }

    /// For each queued write that is not applied and that a later write
    /// replaces, the op id of that write. Only writes of the same owner
    /// count, and only while they are queued unapplied or through what
    /// their apply recorded (`replacedFields`, `replacedBy`):
    ///
    /// - A later update replaces an earlier update once later updates set
    ///   every field the earlier one sends (in one write or in several).
    /// - A later delete replaces every earlier write of the row.
    /// - A later insert replaces an earlier insert or delete, not an update.
    /// - An update never replaces an insert or a delete.
    ///
    /// "Later" is write order (`writeOrder`), not the device clock. A write
    /// that is discarded, dismissed or wiped stops replacing at once. Parity
    /// with TS `MutationQueue.replacements` and `OutboxItem.replacedBy`.
    public func replacements() -> [String: String] {
        var rows: [String: [PendingMutation]] = [:]
        for m in queue { rows[Self.rowKey(m), default: []].append(m) }
        var result: [String: String] = [:]
        for var list in rows.values {
            if list.count < 2, list.first?.replacedBy == nil { continue }
            list.sort(by: Self.writeOrderPrecedes)
            for i in list.indices {
                if let by = Self.replaced(list, at: i) { result[list[i].id] = by }
            }
        }
        return result
    }

    static func rowKey(_ m: PendingMutation) -> String {
        "\(m.change.entity)\u{0}\(m.change.row_id)"
    }

    /// Write order, then op id.
    static func writeOrderPrecedes(_ a: PendingMutation, _ b: PendingMutation) -> Bool {
        let x = a.writeOrder ?? 0
        let y = b.writeOrder ?? 0
        return x != y ? x < y : a.id < b.id
    }

    /// Both writes go to the server as the same user. A write whose owner
    /// is not known yet goes as nobody known.
    static func sameOwner(_ a: PendingMutation, _ b: PendingMutation) -> Bool {
        a.ownerPending != true && b.ownerPending != true
            && (a.ownerKnown ?? false) == (b.ownerKnown ?? false) && a.owner == b.owner
    }

    /// The fields an update sends.
    static func sentFields(_ m: PendingMutation) -> Set<String> {
        Set((m.change.data ?? [:]).keys)
    }

    enum Cover { case all, fields(Set<String>) }

    /// What `later`, a later write of the same row, replaces of `earlier`.
    static func covers(_ earlier: PendingMutation, _ later: PendingMutation) -> Cover? {
        guard sameOwner(earlier, later) else { return nil }
        switch later.change.kind {
        case .delete: return .all
        case .insert: return earlier.change.kind == .update ? nil : .all
        case .update: return earlier.change.kind == .update ? .fields(sentFields(later)) : nil
        }
    }

    /// INVARIANT: an unapplied write is replaced iff what applied later
    /// writes covered of it when they were applied, together with what each
    /// later unapplied write of its row covers, is all of it. Returns the op
    /// id that completed the cover. `list` is one row's entries in write
    /// order.
    static func replaced(_ list: [PendingMutation], at i: Int) -> String? {
        let earlier = list[i]
        guard earlier.status != .applied else { return nil }
        if let by = earlier.replacedBy { return by }
        let own = earlier.change.kind == .update ? sentFields(earlier) : nil
        var covered = Set(earlier.replacedFields ?? [])
        for later in list[(i + 1)...] where later.status != .applied {
            switch covers(earlier, later) {
            case nil: continue
            case .all: return later.id
            case .fields(let fields):
                guard let own else { continue }
                covered.formUnion(fields)
                if !own.isEmpty, own.isSubset(of: covered) { return later.id }
            }
        }
        return nil
    }

    /// Record on `earlier` what `later`, a later write of its row that the
    /// server applied, replaces of it. Returns whether `earlier` changed.
    static func recordApplied(_ earlier: inout PendingMutation, by later: PendingMutation) -> Bool {
        guard earlier.replacedBy == nil, let cover = covers(earlier, later) else { return false }
        guard case .fields(let fields) = cover else {
            earlier.replacedBy = later.id
            return true
        }
        let own = sentFields(earlier)
        let known = Set(earlier.replacedFields ?? [])
        let added = fields.intersection(own).subtracting(known)
        guard !added.isEmpty else { return false }
        let all = known.union(added)
        earlier.replacedFields = all.sorted()
        if own.isSubset(of: all) { earlier.replacedBy = later.id }
        return true
    }

    public func pending() -> [PendingMutation] {
        queue.filter { $0.status == .pending }
    }

    public func all() -> [PendingMutation] { queue }

    /// Return once the server applies the mutation or the mutation is
    /// queued behind a transient failure (`settleQueued`); throw a
    /// `MutationRejectedError` once the server rejects it. Returns or
    /// throws at once when the mutation already reached a terminal state.
    public func waitForOutcome(_ id: String) async throws {
        if let entry = tracked.removeValue(forKey: id), let result = entry {
            try result.get()
            return
        }
        if let m = queue.first(where: { $0.id == id }) {
            if m.status == .applied { return }
            if m.status == .failed { throw Self.rejection(for: m) }
        }
        try await withCheckedThrowingContinuation { (c: CheckedContinuation<Void, Error>) in
            waiters[id, default: []].append(c)
        }
    }

    /// Release the waiters of a mutation that stays queued after a
    /// transient push failure (offline, 5xx). The mutation stays pending
    /// and is retried; a later rejection shows up as `status == .failed`.
    public func settleQueued(_ id: String) {
        resumeWaiters(id, with: .success(()))
    }

    public func markApplied(_ id: String) async {
        if let idx = queue.firstIndex(where: { $0.id == id }), queue[idx].status != .applied {
            queue[idx].status = .applied
            let later = queue[idx]
            var changed = [later]
            // What the applied write replaces of the earlier writes of its
            // row is saved with the apply: it holds after the write leaves
            // the queue.
            let key = Self.rowKey(later)
            for i in queue.indices
            where i != idx && queue[i].status != .applied && Self.rowKey(queue[i]) == key
                && Self.writeOrderPrecedes(queue[i], later) {
                if Self.recordApplied(&queue[i], by: later) { changed.append(queue[i]) }
            }
            await flush(upserts: changed)
        }
        resumeWaiters(id, with: .success(()))
    }

    public func markFailed(_ id: String, error: String, code: String? = nil) async {
        var failed: PendingMutation?
        if let idx = queue.firstIndex(where: { $0.id == id }) {
            queue[idx].status = .failed
            queue[idx].error = error
            queue[idx].errorCode = code
            failed = queue[idx]
            await flush(upserts: [queue[idx]])
        }
        let err = failed.map(Self.rejection(for:)) ?? MutationRejectedError(
            code: code, message: error, opId: id, entity: "", rowId: "", kind: .insert)
        resumeWaiters(id, with: .failure(err))
    }

    private func resumeWaiters(_ id: String, with result: Result<Void, Error>) {
        if tracked[id] != nil, waiters[id] == nil {
            // First outcome wins; the caller reads it in waitForOutcome.
            if case .some(.none) = tracked[id] { tracked[id] = .some(result) }
            return
        }
        guard let list = waiters.removeValue(forKey: id) else { return }
        for c in list { c.resume(with: result) }
    }

    private static func rejection(for m: PendingMutation) -> MutationRejectedError {
        MutationRejectedError(
            code: m.errorCode,
            message: m.error ?? "The server rejected the write.",
            opId: m.id,
            entity: m.change.entity,
            rowId: m.change.row_id,
            kind: m.change.kind
        )
    }

    /// Drop applied mutations. Failed ones are kept so the UI can ack/retry.
    public func clear() async {
        let applied = queue.filter { $0.status == .applied }.map(\.id)
        guard !applied.isEmpty else { return }
        queue.removeAll { $0.status == .applied }
        for id in applied { writeGenerations[id] = nil }
        await flush(upserts: [], removedIds: applied)
    }

    /// Drop EVERY queued mutation (pending + failed) and clear the persisted
    /// copy. Used on an identity flip: the outgoing identity's un-pushed
    /// writes must NOT be replayed under the incoming identity's token — the
    /// "cross-identity write leak" the TS client's `wipeMutations` prevents.
    public func wipeAll() async {
        await drop(queue)
    }

    /// Drop the queued mutations added with a `writeGeneration` lower than
    /// `generation`, and those added without one (read from storage).
    /// Used on a tenant change: the writes made for the new tenant stay.
    public func wipe(madeBefore generation: UInt64) async {
        await drop(queue.filter { writeGenerations[$0.id].map { $0 < generation } ?? true })
    }

    /// The `writeGeneration` each of `ids` was added with; 0 for one read
    /// from storage or added without one.
    public func writeGenerations(of ids: [String]) -> [String: UInt64] {
        var out: [String: UInt64] = [:]
        for id in ids { out[id] = writeGenerations[id] ?? 0 }
        return out
    }

    private func drop(_ dropped: [PendingMutation]) async {
        let ids = Set(dropped.map(\.id))
        queue.removeAll { ids.contains($0.id) }
        for m in dropped {
            writeGenerations[m.id] = nil
            mark(m.id, nil)
        }
        wipeRequest += 1
        changeCount += 1
        await flushAndWait()
        // Nobody will push these writes any more. Fail their waiters so a
        // caller awaiting the outcome does not hang.
        for m in dropped {
            let err = MutationRejectedError(
                code: "DISCARDED",
                message: "The write was discarded because the signed-in identity changed.",
                opId: m.id,
                entity: m.change.entity,
                rowId: m.change.row_id,
                kind: m.change.kind
            )
            resumeWaiters(m.id, with: .failure(err))
        }
    }

    /// Stamp every write whose owner was pending with the user the first
    /// resolved session names.
    public func stampPendingOwner(_ owner: String?) async {
        var changed: [PendingMutation] = []
        for i in queue.indices where queue[i].ownerPending == true {
            queue[i].owner = owner
            queue[i].ownerKnown = true
            queue[i].ownerPending = nil
            changed.append(queue[i])
        }
        if !changed.isEmpty { await flush(upserts: changed) }
    }

    /// Drop one mutation that must never be pushed (it belongs to another
    /// identity) and fail its waiters with code `DISCARDED`. Does not touch
    /// the local store. Parity with TS `MutationQueue.discard`.
    public func discard(_ id: String) async {
        let m = queue.first(where: { $0.id == id })
        queue.removeAll { $0.id == id }
        writeGenerations[id] = nil
        await flush(upserts: [], removedIds: [id])
        let err = MutationRejectedError(
            code: "DISCARDED",
            message: "The write was discarded because the signed-in identity changed.",
            opId: id,
            entity: m?.change.entity ?? "",
            rowId: m?.change.row_id ?? "",
            kind: m?.change.kind ?? .insert
        )
        resumeWaiters(id, with: .failure(err))
    }

    public func remove(_ id: String) async {
        queue.removeAll { $0.id == id }
        writeGenerations[id] = nil
        await flush(upserts: [], removedIds: [id])
    }

    private func waitForHydration() async {
        guard hydrationPending else { return }
        await withCheckedContinuation { hydrationWaiters.append($0) }
    }

    /// Record changed and removed entries, save them, and return once that
    /// save has finished (a failed save is retried; the entries stay
    /// queued in memory). While the stored queue is unread, returns once
    /// the read and the save after it finish.
    private func flush(upserts: [PendingMutation] = [], removedIds: [String] = []) async {
        for m in upserts { mark(m.id, m) }
        for id in removedIds { mark(id, nil) }
        await flushAndWait()
    }

    /// Save, and return once an attempt covered the changes made so far.
    private func flushAndWait() async {
        let count = changeCount
        scheduleSave()
        await waitForHydration()
        guard count > attempted, saving != nil || !savesAtOnce.isEmpty else { return }
        await withCheckedContinuation { saveWaiters.append((count, $0)) }
    }

    private func mark(_ id: String, _ entry: PendingMutation?) {
        if entry == nil, local.remove(id) != nil {
            // Never written: nothing to remove.
            dirty.removeValue(forKey: id)
            if dirtyOrder.count > 2 * dirty.count + 64 {
                dirtyOrder.removeAll { dirty[$0] == nil }
            }
            return
        }
        changeCount += 1
        if dirty[id] == nil { dirtyOrder.append(id) }
        dirty[id] = (changeCount, entry)
    }

    private var wipeWaiting: Bool { wipeRequest != wipeSaved }

    private func canSave() -> Bool {
        guard persistence != nil else { return false }
        switch storage {
        case .read: return !dirty.isEmpty || wipeWaiting
        case .unread: return wipeWaiting
        case .reading: return false
        }
    }

    private func scheduleSave() {
        guard canSave() else { return }
        // An ordered backend, a read queue and no wipe: a change needs no
        // earlier save to finish. A wipe and the changes after it run one
        // at a time in `runSaves`.
        if saving == nil, storage == .read, !wipeWaiting,
           let ordered = persistence as? OrderedMutationQueuePersistence {
            saveAtOnce(ordered)
            return
        }
        guard saving == nil else { return }
        saving = Task { await self.runSaves() }
    }

    /// Save the changes not on disk now, without waiting for a retry. The
    /// engine calls it when the app goes to the background: the process
    /// can end before the retry.
    public func saveNow() {
        retryTask?.cancel()
        retryTask = nil
        scheduleSave()
    }

    /// Start one save of the dirty entries no unfinished save writes. The
    /// write is queued before this returns, so it runs after every earlier
    /// save's write.
    private func saveAtOnce(_ persistence: OrderedMutationQueuePersistence) {
        var batch: [String: (count: Int, entry: PendingMutation?)] = [:]
        for (id, item) in dirty where writing[id] != item.count { batch[id] = item }
        // Every dirty entry is in an unfinished save at its current count.
        guard !batch.isEmpty else { return }
        for (id, item) in batch { writing[id] = item.count }
        var upserts: [PendingMutation] = []
        var removed: [String] = []
        var seen = Set<String>()
        for id in dirtyOrder where seen.insert(id).inserted {
            guard let item = batch[id] else { continue }
            if let entry = item.entry { upserts.append(entry) } else { removed.append(id) }
        }
        for m in upserts { local.remove(m.id) }
        let covered = changeCount
        let started = attachment
        let attempt = startAttempt()
        let key = nextSaveKey
        nextSaveKey += 1
        var finish: AsyncStream<Bool>.Continuation!
        let result = AsyncStream<Bool> { finish = $0 }
        persistence.startSaveChanges(upserts: upserts, removedIds: removed) { [finish] error in
            finish!.yield(error == nil)
            finish!.finish()
        }
        savesAtOnce[key] = Task { [weak self] in
            var ok = false
            for await value in result { ok = value }
            await self?.finishSaveAtOnce(
                key, attempt: attempt, batch: batch, covered: covered, attachment: started, ok: ok)
        }
    }

    private func finishSaveAtOnce(
        _ key: Int,
        attempt: Int,
        batch: [String: (count: Int, entry: PendingMutation?)],
        covered: Int,
        attachment started: Int,
        ok: Bool
    ) {
        savesAtOnce[key] = nil
        if attachment == started {
            for (id, item) in batch where writing[id] == item.count { writing[id] = nil }
        }
        // A save for a backend that was replaced meanwhile says nothing
        // about the current one.
        if ok, attachment == started {
            for (id, item) in batch where dirty[id]?.count == item.count {
                dirty.removeValue(forKey: id)
            }
            var seen = Set<String>()
            dirtyOrder = dirtyOrder.filter { dirty[$0] != nil && seen.insert($0).inserted }
            clearRetryUnlessFailedEntriesLeft()
        }
        finishAttempt(attempt, covered: covered)
        // A failed save leaves its entries dirty. A later change saves them
        // with it; the retry covers the case with no later change.
        if !ok, attachment == started { scheduleRetry() }
        releaseWhenIdle()
    }

    /// No save runs: release every `flush` caller. A pending read starts
    /// the next save, so its callers keep waiting. Otherwise nothing more
    /// is attempted until a change or a retry.
    private func releaseWhenIdle() {
        guard saving == nil, savesAtOnce.isEmpty else { return }
        if storage != .reading, !hydrationPending { releaseWaiters(Int.max) }
    }

    /// Save until nothing is left or the backend changes. After a failure,
    /// changes made during the failed attempt are tried at once; the rest
    /// wait for the retry.
    private func runSaves() async {
        let started = attachment
        while let current = persistence, attachment == started, canSave() {
            let covered = changeCount
            let attempt = startAttempt()
            let ok = await saveOnce(current, attachment: started)
            finishAttempt(attempt, covered: covered)
            // Changes made during a failed attempt are tried at once,
            // unless the engine stopped: a newer engine may own the
            // storage now.
            if !ok, stopped || changeCount == covered {
                scheduleRetry()
                break
            }
        }
        saving = nil
        releaseWhenIdle()
    }

    private func releaseWaiters(_ covered: Int) {
        let waiting = saveWaiters
        saveWaiters.removeAll()
        for w in waiting {
            if w.count <= covered { w.continuation.resume() } else { saveWaiters.append(w) }
        }
    }

    /// One save of the dirty entries (or the whole queue for a wipe or a
    /// backend without deltas).
    private func saveOnce(_ persistence: MutationQueuePersistence, attachment started: Int) async -> Bool {
        let wipe = wipeRequest
        let wiping = wipe != wipeSaved
        let batch = dirty
        let order = dirtyOrder
        do {
            if !wiping, let incremental = persistence as? IncrementalMutationQueuePersistence {
                var upserts: [PendingMutation] = []
                var removed: [String] = []
                var seen = Set<String>()
                for id in order where seen.insert(id).inserted {
                    guard let item = batch[id] else { continue }
                    if let entry = item.entry { upserts.append(entry) } else { removed.append(id) }
                }
                for m in upserts { local.remove(m.id) }
                try await incremental.saveChanges(upserts: upserts, removedIds: removed)
            } else {
                let snapshot = queue
                for m in snapshot { local.remove(m.id) }
                try await persistence.saveAll(snapshot)
            }
        } catch {
            return false
        }
        // The wipe is done (on the backend it was asked for).
        if wiping { wipeSaved = max(wipeSaved, wipe) }
        // A save for a backend that was replaced meanwhile says nothing
        // about the current one.
        guard attachment == started else { return true }
        // The table was replaced: its contents are known now.
        if wiping, storage == .unread { storage = .read }
        for (id, item) in batch where dirty[id]?.count == item.count {
            dirty.removeValue(forKey: id)
        }
        var seen = Set<String>()
        dirtyOrder = dirtyOrder.filter { dirty[$0] != nil && seen.insert($0).inserted }
        clearRetryUnlessFailedEntriesLeft()
        return true
    }

    /// A save succeeded. An overlapping save that failed may have left
    /// entries that no running save writes: their retry stays.
    private func clearRetryUnlessFailedEntriesLeft() {
        if saveFailures > 0, dirty.contains(where: { writing[$0.key] != $0.value.count }) { return }
        saveFailures = 0
        retryTask?.cancel()
        retryTask = nil
    }

    private func startAttempt() -> Int {
        let key = nextAttemptKey
        nextAttemptKey += 1
        attempts.append((key, 0, false))
        return key
    }

    /// An attempt finished. `attempted` moves past it once every attempt
    /// that started before it has finished too.
    private func finishAttempt(_ key: Int, covered: Int) {
        if let i = attempts.firstIndex(where: { $0.key == key }) {
            attempts[i].covered = covered
            attempts[i].done = true
        }
        while let first = attempts.first, first.done {
            attempted = max(attempted, first.covered)
            attempts.removeFirst()
        }
        releaseWaiters(attempted)
    }

    /// Retry after 1 s, doubling to 30 s. The entries stay queued in
    /// memory meanwhile, and a change before then saves them too.
    private func scheduleRetry() {
        // Counted even while stopped, so `resume()` retries.
        let delay = min(30.0, pow(2.0, Double(min(saveFailures, 5))))
        saveFailures += 1
        guard retryTask == nil, !stopped else { return }
        retryTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled else { return }
            await self?.retrySave()
        }
    }

    private func retrySave() {
        retryTask = nil
        scheduleSave()
    }
}
