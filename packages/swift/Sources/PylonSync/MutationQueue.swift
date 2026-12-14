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

/// Offline-safe write queue. Mutations are minted with a stable `op_id`
/// that doubles as the server-side idempotency key — replays on retry are
/// short-circuited server-side.
///
/// Mirrors `MutationQueue` from `packages/sync/src/index.ts`. Failed
/// mutations are kept (not dropped) so the UI can surface them to the
/// user. Applied mutations are pruned by `clear()`.
public actor MutationQueue {
    private var queue: [PendingMutation] = []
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
    /// The running save loop. Saves run one at a time; changes made during
    /// one go in the next.
    private var saving: Task<Void, Never>?
    private var retryTask: Task<Void, Never>?
    private var saveFailures = 0
    /// Set by `stop()`: no retries until `resume()`. Saves of changes
    /// already made still run.
    private var stopped = false
    /// The highest change count a finished save attempt covered.
    private var attempted = 0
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

    public init(persistence: MutationQueuePersistence? = nil) {
        self.persistence = persistence
    }

    /// Queue times for stored entries, in stored order. An entry with a
    /// time keeps it. A run of entries without one (stored by an older
    /// client) gets strictly increasing times after every entry before it,
    /// 1 µs apart (from 0 when none). Before a later entry with a time, the
    /// ones that do not fit below it are fitted by `fitBelow`. Mirrors the
    /// TS `legacyTimes` (Swift entries have no `createdAt`).
    static func legacyTimes(_ entries: [Double?]) -> [Double] {
        var out: [Double] = []
        var latest: Double?
        var i = 0
        while i < entries.count {
            if let at = entries[i] {
                out.append(at)
                latest = max(latest ?? at, at)
                i += 1
                continue
            }
            var end = i
            while end < entries.count, entries[end] == nil { end += 1 }
            let count = end - i
            let next = end < entries.count ? entries[end] : nil
            var stepped: [Double] = []
            var previous = latest
            for _ in 0..<count {
                let t = previous.map { $0 + 0.001 } ?? 0
                stepped.append(t)
                previous = t
            }
            let times = next.map { fitBelow(stepped, latest: latest, next: $0) } ?? stepped
            out.append(contentsOf: times)
            latest = max(latest ?? times.last!, times.last!)
            i = end
        }
        return out
    }

    /// `stepped` (strictly increasing, after `latest`) fitted below `next`:
    /// the longest prefix below it is kept, and the rest are spread evenly
    /// between that prefix and `next`. When that gap does not hold strictly
    /// increasing values, the longest shorter prefix that leaves room for the
    /// rest is kept; when no prefix does, `stepped` is returned unchanged.
    /// Mirrors the TS `fitBelow`.
    static func fitBelow(_ stepped: [Double], latest: Double?, next: Double) -> [Double] {
        var keep = 0
        while keep < stepped.count, stepped[keep] < next { keep += 1 }
        if keep == stepped.count { return stepped }
        if let best = spread(stepped, keep: keep, latest: latest, next: next) { return best }
        // The longest shorter prefix that leaves room for the rest. `lo`
        // only moves to a prefix that fits.
        guard spread(stepped, keep: 0, latest: latest, next: next) != nil else { return stepped }
        var lo = 0
        var hi = keep - 1
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if spread(stepped, keep: mid, latest: latest, next: next) != nil { lo = mid } else { hi = mid - 1 }
        }
        return spread(stepped, keep: lo, latest: latest, next: next)!
    }

    /// The first `keep` of `stepped`, then the rest spread evenly below
    /// `next`; `nil` when the gap does not hold strictly increasing values.
    /// With nothing before the run (no prefix, nothing stored before it),
    /// the run goes just below `next` (`justBelow`). Mirrors the TS `spread`.
    private static func spread(_ stepped: [Double], keep: Int, latest: Double?, next: Double) -> [Double]? {
        if keep == 0, latest == nil { return justBelow(stepped.count, next: next) }
        let from = keep > 0 ? stepped[keep - 1] : latest!
        return spreadFrom(stepped, keep: keep, from: from, above: from, next: next)
    }

    /// `count` strictly increasing times just below `next`: `next - j * u`
    /// for j = count...1, with `u` the spacing of doubles over that range,
    /// so every value is exact and distinct. `nil` when `next` is not
    /// finite. Mirrors the TS `justBelow`.
    private static func justBelow(_ count: Int, next: Double) -> [Double]? {
        guard next.isFinite else { return nil }
        var u = next.magnitude.ulp
        for _ in 0..<3 { u = max(u, (next - Double(count + 1) * u).magnitude.ulp) }
        let out = stride(from: count, through: 1, by: -1).map { next - Double($0) * u }
        for k in out.indices.dropFirst() where !(out[k] > out[k - 1]) { return nil }
        guard let last = out.last, last < next else { return nil }
        return out
    }

    private static func spreadFrom(_ stepped: [Double], keep: Int, from: Double, above: Double, next: Double) -> [Double]? {
        let rest = stepped.count - keep
        var out = Array(stepped[..<keep])
        var previous = above
        for k in 1...rest {
            let t = from + (next - from) * Double(k) / Double(rest + 1)
            guard t > previous, t < next else { return nil }
            out.append(t)
            previous = t
        }
        return out
    }

    /// Queue time for an entry added here: later than every queue time this
    /// queue gave out or read, 1 µs apart.
    private func nextQueuedAt() -> Double {
        lastQueuedAt = max(Date().timeIntervalSince1970 * 1000, lastQueuedAt + 0.001)
        return lastQueuedAt
    }

    public func attachPersistence(_ p: MutationQueuePersistence) {
        self.persistence = p
        attachment += 1
        holdSavesForStorage()
    }

    /// Hold saves until the stored queue is read. The engine calls it at
    /// the start of `start()`: a write made while the replica loads is
    /// saved after `hydrate()`, and `add` returns only then.
    public func holdSavesForStorage() {
        if storage != .reading { storage = .unread }
        hydrationPending = true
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
        storage = .reading
        defer { finishHydration() }
        // A restart reads what this queue's earlier saves wrote.
        await saving?.value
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
            finishHydration()
            await saving?.value
            return
        }
        let stored = Set(loaded.map(\.id))
        var live: [String: PendingMutation] = [:]
        for m in queue where live[m.id] == nil { live[m.id] = m }
        // Stored entries come from earlier runs; they go first, in queue
        // time order. One stored without a time (by an older client) gets
        // one from `legacyTimes`. A time set or changed here is saved.
        var older: [PendingMutation] = []
        var seen = Set<String>()
        for m in loaded where seen.insert(m.id).inserted {
            let current = live[m.id]
            // Removed here while saves were held: the next save deletes it.
            if current == nil, dirty[m.id] != nil { continue }
            older.append(current ?? m)
        }
        // A stored time that is not finite counts as missing.
        for i in older.indices where older[i].queuedAt?.isFinite == false { older[i].queuedAt = nil }
        let times = Self.legacyTimes(older.map(\.queuedAt))
        for i in older.indices where older[i].queuedAt == nil {
            older[i].queuedAt = times[i]
            mark(older[i].id, older[i])
        }
        // One writer stores this queue, so equal times keep their stored
        // order, and get distinct times in it (1 µs apart): the store orders
        // writes by time, then id.
        older = older.enumerated()
            .sorted { ($0.element.queuedAt!, $0.offset) < ($1.element.queuedAt!, $1.offset) }
            .map(\.element)
        for i in older.indices.dropFirst() where older[i].queuedAt! <= older[i - 1].queuedAt! {
            older[i].queuedAt = older[i - 1].queuedAt! + 0.001
            mark(older[i].id, older[i])
        }
        let latest = older.last?.queuedAt ?? 0
        // Entries added this run before or during the read follow, in the
        // order they were added. When the clock moved back since the
        // stored entries were made, they all move later by the same amount,
        // so the stored queue reads back in this order.
        var fresh: [PendingMutation] = []
        for m in queue where seen.insert(m.id).inserted {
            fresh.append(m)
        }
        if let earliest = fresh.compactMap(\.queuedAt).min(), earliest <= latest {
            let by = latest - earliest + 0.001
            for i in fresh.indices { fresh[i].queuedAt = (fresh[i].queuedAt ?? earliest) + by }
        }
        for m in fresh {
            // Added before storage attached, during the read, or moved.
            if !stored.contains(m.id) { mark(m.id, m) }
        }
        queue = older + fresh
        lastQueuedAt = max(lastQueuedAt, queue.compactMap(\.queuedAt).max() ?? 0)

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
        finishHydration()
        await saving?.value
    }

    private func finishHydration() {
        guard hydrationPending else { return }
        hydrationPending = false
        let waiters = hydrationWaiters
        hydrationWaiters.removeAll()
        for w in waiters { w.resume() }
        // No save follows the read: release callers waiting for one.
        if saving == nil { releaseWaiters(Int.max) }
    }

    /// Append a mutation. Returns the `op_id` for caller bookkeeping.
    /// `prevRow` is the pre-mutation row snapshot (update/delete) used to
    /// roll back on a permanent push rejection.
    ///
    /// `trackOutcome: true` records the outcome until `waitForOutcome(id)`
    /// is called, so the caller can push before it waits. Every tracked id
    /// must be waited on once.
    @discardableResult
    public func add(
        _ change: ClientChange,
        prevRow: Row? = nil,
        trackOutcome: Bool = false,
        owner: String? = nil,
        ownerKnown: Bool = false,
        ownerPending: Bool = false,
        onQueued: (@Sendable (PendingMutation) -> Void)? = nil
    ) async -> String {
        let id = "mut_\(Int(Date().timeIntervalSince1970 * 1000))_\(UUID().uuidString.prefix(8))"
        var changeWithOp = change
        changeWithOp.op_id = id
        var entry = PendingMutation(id: id, change: changeWithOp, prevRow: prevRow)
        entry.queuedAt = nextQueuedAt()
        if ownerKnown {
            entry.owner = owner
            entry.ownerKnown = true
        } else if ownerPending {
            entry.ownerPending = true
        }
        queue.append(entry)
        local.insert(id)
        if trackOutcome { tracked[id] = .some(nil) }
        // Before the save: a push that runs during it can settle the write.
        onQueued?(entry)
        await flush(upserts: [entry])
        return id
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
        if let idx = queue.firstIndex(where: { $0.id == id }) {
            queue[idx].status = .applied
            await flush(upserts: [queue[idx]])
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
        await flush(upserts: [], removedIds: applied)
    }

    /// Drop EVERY queued mutation (pending + failed) and clear the persisted
    /// copy. Used on an identity flip: the outgoing identity's un-pushed
    /// writes must NOT be replayed under the incoming identity's token — the
    /// "cross-identity write leak" the TS client's `wipeMutations` prevents.
    public func wipeAll() async {
        let dropped = queue
        queue.removeAll()
        for m in dropped { mark(m.id, nil) }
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
        guard count > attempted, saving != nil else { return }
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
        guard saving == nil, canSave() else { return }
        saving = Task { await self.runSaves() }
    }

    /// Save until nothing is left or the backend changes. After a failure,
    /// changes made during the failed attempt are tried at once; the rest
    /// wait for the retry.
    private func runSaves() async {
        let started = attachment
        while let current = persistence, attachment == started, canSave() {
            let covered = changeCount
            let ok = await saveOnce(current, attachment: started)
            attempted = max(attempted, covered)
            releaseWaiters(covered)
            // Changes made during a failed attempt are tried at once,
            // unless the engine stopped: a newer engine may own the
            // storage now.
            if !ok, stopped || changeCount == covered {
                scheduleRetry()
                break
            }
        }
        saving = nil
        // A pending read starts the next save; its callers keep waiting.
        // Otherwise nothing more is attempted until a change or a retry.
        if storage != .reading, !hydrationPending { releaseWaiters(Int.max) }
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
        saveFailures = 0
        retryTask?.cancel()
        retryTask = nil
        return true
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
