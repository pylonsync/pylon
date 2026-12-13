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
    /// Pre-mutation snapshot of the row, captured at queue time for
    /// update/delete. Used to restore the row if the push is permanently
    /// rejected (see `SyncEngine.failPushedMutation`). `nil` for inserts and
    /// for updates whose target was itself an un-acked insert.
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
    /// True from `attachPersistence()` or the start of `hydrate()` until the
    /// stored queue has been read: a save could replace stored entries the
    /// queue has not seen. `hydrate()` saves what changed in the meantime.
    /// After a failed read it stays true and the queue lives in memory
    /// only, leaving the stored entries for the next launch, until a wipe
    /// replaces them (`wipeAll`).
    private var savesBlocked = false
    /// Ids added, changed or removed while a read was pending.
    private var unsaved = Set<String>()
    /// For tests: how many ids wait for the read's save.
    var unsavedCount: Int { unsaved.count }
    /// Ids a failed save did not store (upserts or removals). The retry,
    /// or the next save, writes them again.
    private var retryIds = Set<String>()
    /// A full snapshot failed; the retry, or the next save, is a full
    /// snapshot.
    private var fullSaveNeeded = false
    private var saveRetryTask: Task<Void, Never>?
    private var saveFailures = 0
    /// The stored queue has been read at least once.
    private var storageRead = false
    /// `wipeAll` ran while saves were blocked: the stored entries go too.
    private var wipePending = false
    /// Ids the pending wipe drops from memory.
    private var wipedWhileBlocked = Set<String>()
    /// The stored queue is being read (or is about to be). A change made
    /// meanwhile returns once the read and the save after it finish.
    private var hydrationPending = false
    private var hydrationWaiters: [CheckedContinuation<Void, Never>] = []
    /// The newest save. Saves run one at a time, in order, so an older
    /// full snapshot cannot land after a newer one.
    private var lastSave: Task<Void, Never>?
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
    public init(persistence: MutationQueuePersistence? = nil) {
        self.persistence = persistence
    }

    public func attachPersistence(_ p: MutationQueuePersistence) {
        self.persistence = p
        savesBlocked = true
        hydrationPending = true
    }

    /// Hold saves until storage is attached and read. The engine calls it
    /// at the start of `start()`: a write made while the replica loads is
    /// saved by `hydrate()`, and `add` returns only then.
    public func holdSavesForStorage() {
        savesBlocked = true
        hydrationPending = true
    }

    /// No storage came after `holdSavesForStorage()`: the queue lives in
    /// memory, and writes waiting on the read are released. Saves stay
    /// blocked if a backend from an earlier start was never read.
    public func releaseSaves() {
        guard hydrationPending else { return }
        unsaved.removeAll()
        wipePending = false
        wipedWhileBlocked.removeAll()
        savesBlocked = persistence != nil && !storageRead
        finishHydration()
    }

    /// Load any persisted mutations from the backend. Call once at startup.
    /// Stored entries go ahead of writes added while the read was out
    /// (they are older, and the queue sends in order); an entry in both
    /// keeps its live value.
    public func hydrate() async {
        guard let persistence else { return }
        savesBlocked = true
        hydrationPending = true
        defer { finishHydration() }
        // A restart reads what this queue's earlier saves wrote.
        await lastSave?.value
        let loaded: [PendingMutation]
        do {
            loaded = try await persistence.loadAll()
        } catch {
            unsaved.removeAll()
            // A wipe asked for during the read still has to reach the disk.
            // What is stored is unknown, so it replaces everything.
            if wipePending { await saveWipe(nil) }
            return
        }
        storageRead = true
        if wipePending {
            await saveWipe(Set(loaded.map(\.id)).union(wipedWhileBlocked))
            return
        }
        var live: [String: PendingMutation] = [:]
        for m in queue where live[m.id] == nil { live[m.id] = m }
        let stored = Set(loaded.map(\.id))
        // A live entry missing from disk was added before storage attached
        // or during the read.
        unsaved.formUnion(live.keys.filter { !stored.contains($0) })
        var seen = Set<String>()
        var merged: [PendingMutation] = []
        for m in loaded where seen.insert(m.id).inserted {
            let current = live[m.id]
            // Removed while saves were held: the delta below deletes it.
            if current == nil, unsaved.contains(m.id) { continue }
            merged.append(current ?? m)
        }
        for m in queue where seen.insert(m.id).inserted {
            merged.append(m)
        }
        queue = merged
        savesBlocked = false
        // Save what changed during the read, as a delta where the backend
        // takes one.
        let ids = unsaved
        unsaved.removeAll()
        guard !ids.isEmpty || !retryIds.isEmpty || fullSaveNeeded else { return }
        if persistence is IncrementalMutationQueuePersistence {
            let queued = Set(queue.map(\.id))
            await flush(upserts: queue.filter { ids.contains($0.id) },
                        removedIds: ids.filter { !queued.contains($0) })
        } else {
            await flush()
        }
    }

    private func finishHydration() {
        hydrationPending = false
        let waiters = hydrationWaiters
        hydrationWaiters.removeAll()
        for w in waiters { w.resume() }
    }

    /// Replace the stored queue with this one (empty after a wipe). Needs
    /// no read: nothing stored is kept. Saves are unblocked after it.
    /// `wiped` names the stored entries the wipe removes (nil: unknown).
    private func saveWipe(_ wiped: Set<String>?) async {
        wipePending = false
        wipedWhileBlocked.removeAll()
        unsaved.removeAll()
        savesBlocked = false
        await flush(wiped: wiped)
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
        ownerPending: Bool = false
    ) async -> String {
        let id = "mut_\(Int(Date().timeIntervalSince1970 * 1000))_\(UUID().uuidString.prefix(8))"
        var changeWithOp = change
        changeWithOp.op_id = id
        var entry = PendingMutation(id: id, change: changeWithOp, prevRow: prevRow)
        if ownerKnown {
            entry.owner = owner
            entry.ownerKnown = true
        } else if ownerPending {
            entry.ownerPending = true
        }
        queue.append(entry)
        if trackOutcome { tracked[id] = .some(nil) }
        await flush(upserts: [entry])
        return id
    }

    public func pending() -> [PendingMutation] {
        queue.filter { $0.status == .pending }
    }

    public func all() -> [PendingMutation] { queue }

    /// `"{entity}/{row_id}"` keys for every pending OR failed mutation.
    /// Reconcile must NOT sweep or overwrite these rows — an offline insert
    /// that hasn't pushed yet would otherwise look like a phantom local row
    /// and get tombstoned before it ships. Mirrors TS `pendingRowKeys()`.
    public func pendingRowKeys() -> Set<String> {
        var keys = Set<String>()
        for m in queue where m.status == .pending || m.status == .failed {
            keys.insert("\(m.change.entity)/\(m.change.row_id)")
        }
        return keys
    }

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
        if savesBlocked {
            // Before or during the read, the wipe lands when the read
            // settles. After a failed read, nothing is pending: write it now.
            if hydrationPending {
                wipePending = true
                wipedWhileBlocked.formUnion(dropped.map(\.id))
                await waitForHydration()
            } else {
                await saveWipe(nil)
            }
        } else {
            await flush(wiped: Set(dropped.map(\.id)))
        }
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

    /// Save a change: `upserts` and `removedIds` as a delta when the
    /// backend takes one, else the whole queue. With no upserts, the whole
    /// queue (`wiped` names the stored entries a wipe removes). Returns
    /// once the write has finished; a failed write is retried (see
    /// `noteFailedSave`). While saves are blocked, records the ids and
    /// returns once the read and the save after it finish.
    private func flush(
        upserts: [PendingMutation]? = nil,
        removedIds: [String] = [],
        wiped: Set<String>? = nil
    ) async {
        if savesBlocked {
            // Only a pending read saves these later. After a failed read
            // the queue is memory-only and nothing is recorded.
            guard hydrationPending else { return }
            for m in upserts ?? [] { unsaved.insert(m.id) }
            for id in removedIds { unsaved.insert(id) }
            await waitForHydration()
            return
        }
        guard persistence != nil else { return }
        let previous = lastSave
        let save = Task {
            await previous?.value
            // Decided after the previous save: a failure it had is retried
            // here, in queue order.
            await self.write(upserts: upserts, removedIds: removedIds, wiped: wiped)
        }
        lastSave = save
        await save.value
    }

    /// One save, with what earlier failed saves did not store.
    private func write(upserts: [PendingMutation]?, removedIds: [String], wiped: Set<String>?) async {
        guard let persistence else { return }
        let incremental = persistence as? IncrementalMutationQueuePersistence
        var delta: [PendingMutation]? = nil
        var removed: [String] = []
        if let upserts, incremental != nil, !fullSaveNeeded {
            var ids = retryIds
            retryIds.removeAll()
            ids.formUnion(upserts.map(\.id))
            ids.formUnion(removedIds)
            let current = queue.filter { ids.contains($0.id) }
            let queued = Set(current.map(\.id))
            delta = current
            removed = ids.filter { !queued.contains($0) }
            if current.isEmpty, removed.isEmpty { return }
        } else {
            fullSaveNeeded = false
            retryIds.removeAll()
        }
        do {
            if let delta, let incremental {
                try await incremental.saveChanges(upserts: delta, removedIds: removed)
            } else {
                try await persistence.saveAll(queue)
            }
            saveFailures = 0
        } catch {
            noteFailedSave(delta: delta, removed: removed, wiped: wiped)
        }
    }

    /// Record what a failed save did not store, and schedule its retry.
    /// The entries stay queued in memory meanwhile.
    private func noteFailedSave(delta: [PendingMutation]?, removed: [String], wiped: Set<String>?) {
        let incremental = persistence is IncrementalMutationQueuePersistence
        if incremental, let delta {
            retryIds.formUnion(delta.map(\.id))
            retryIds.formUnion(removed)
        } else if incremental, let wiped {
            // Retry the wipe as removals of what it dropped (and upserts of
            // what is queued now), so a write another process stored since
            // stays.
            retryIds.formUnion(wiped)
            retryIds.formUnion(queue.map(\.id))
        } else {
            fullSaveNeeded = true
        }
        guard saveRetryTask == nil else { return }
        let delay = min(30.0, pow(2.0, Double(min(saveFailures, 5))))
        saveFailures += 1
        saveRetryTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            await self?.retrySave()
        }
    }

    private func retrySave() async {
        saveRetryTask = nil
        await flush(upserts: [])
    }
}
