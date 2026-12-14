import Foundation
import PylonClient

public typealias Row = [String: JSONValue]

/// In-memory replica of server state, with the local writes not yet on the
/// server applied over it. Mirrors `LocalStore` from
/// `packages/sync/src/local-store.ts`.
///
/// Two layers:
/// - server rows: what the server sent (change events, reconcile). Only
///   these are saved to disk (`persistFn`). Tombstones and row seqs
///   describe this layer.
/// - local writes: the writes not yet on the server, per row, in queue
///   order.
///
/// The rows a reader sees (`get`, `list`) are the server row with the row's
/// local writes applied. Rejecting a write removes it and recomputes the
/// row, so a rollback keeps every server change that arrived meanwhile.
///
/// Thread-safe via an internal lock. Listeners are invoked on the caller
/// thread that triggered the change — wrap in `Task { @MainActor in ... }`
/// when bridging to UI frameworks if you need main-thread guarantees.
public final class LocalStore: @unchecked Sendable {
    /// Where a queued write comes from. Mirrors the TS `WriteSource`.
    public enum WriteSource: Sendable {
        /// Made in this process, applied when it was made.
        case local
        /// Read from the stored queue, so made before the writes this store
        /// holds.
        case stored
        /// Made elsewhere and applied when the stored queue was read; it can
        /// be older or newer than the writes here.
        case forwarded
    }

    /// What `writeOrder` compares.
    private struct OrderKey {
        var at: Double
        var opId: String
        var seq: Int
        var untimed: Bool
    }

    /// A local write applied over a row. A row's writes apply in this order:
    /// - queued writes in queue order (`writeOrder`);
    /// - a write outside the queue after every queued write that was applied
    ///   before it (including ones that have left), and after every one
    ///   restored from storage unless that puts it after a queued write
    ///   made here after it (see `arrange`).
    private struct LocalWrite {
        var opId: String
        /// Queue time of a queued write (`PendingMutation.queuedAt`). For a
        /// write outside the queue, the store's clock when it was made.
        var at: Double
        /// Set when the write is first applied, and kept when it is applied
        /// again.
        var seq: Int = 0
        /// Where a queued write came from when first applied.
        var source: WriteSource = .local
        /// A queued write applied without a finite queue time: the store's
        /// clock gave `at`, and `seq` orders it among writes at the same
        /// time.
        var untimed = false
        var kind: ChangeKind
        var data: Row?
        /// In the mutation queue. Other writes last until the row's next
        /// server change.
        var queued: Bool
        /// The server applied the write at this seq. The write stays
        /// applied until the server row reaches the seq.
        var ackedSeq: Int64?
        /// A write outside the queue: the last, in queue order, of the
        /// queued writes applied before it that have left the row. It stays
        /// after the queued writes that sort before that one.
        var departed: OrderKey?
        /// The same for stored writes that have left; this holds as the
        /// stored writes do (see `arrange`).
        var departedStored: OrderKey?

        var key: OrderKey { OrderKey(at: at, opId: opId, seq: seq, untimed: untimed) }
    }

    private let lock = NSLock()
    /// Server rows.
    private var server: [String: [String: Row]] = [:]
    /// Rows as readers see them: the server row with its local writes.
    private var tables: [String: [String: Row]] = [:]
    /// Local writes per row, in the order they apply.
    private var writes: [String: [String: [LocalWrite]]] = [:]
    /// Source of `LocalWrite.seq`.
    private var writeSeq = 0
    /// The latest queue time of a queued write applied here.
    private var lastAt: Double = 0
    /// `entity -> row ids` with an acknowledged write, for `releaseAcked`.
    private var ackedRows: [String: Set<String>] = [:]

    /// Tombstones: `(entity, row_id) -> deletedAt seq`. A row whose id is
    /// here is considered deleted; any insert/update with `seq < tombSeq`
    /// is dropped so a delayed replay can't resurrect it.
    private var tombstones: [String: [String: Int64]] = [:]

    /// The seq of the last server change applied to each row. Mirrors the
    /// TS `rowSeqs`.
    private var rowSeqs: [String: [String: Int64]] = [:]

    /// The fetch cursor of the last reconcile that wrote each row. Kept
    /// apart from `rowSeqs`: the cursor can be past the row's real version.
    /// Mirrors the TS `reconciledAt`.
    private var reconciledAt: [String: [String: Int64]] = [:]

    private var listeners: [UUID: @Sendable () -> Void] = [:]

    /// Async persistence callback. Called from `applyChanges` /
    /// `applyChangesAsync` after merging into memory, with the whole server
    /// row. Use to write through to SQLite or another durable store.
    public var persistFn: (@Sendable (ChangeEvent) async -> Void)?

    public init() {
    }

    private func withLock<T>(_ body: () -> T) -> T {
        lock.lock(); defer { lock.unlock() }
        return body()
    }

    /// Run `body` under the lock, then notify every listener.
    private func mutate(_ body: () -> Void) {
        let listeners = withLock { () -> [@Sendable () -> Void] in
            body()
            return Array(self.listeners.values)
        }
        for l in listeners { l() }
    }

    // MARK: - Reads

    public func list(_ entity: String) -> [Row] {
        lock.lock(); defer { lock.unlock() }
        guard let table = tables[entity] else { return [] }
        return Array(table.values)
    }

    public func get(_ entity: String, id: String) -> Row? {
        lock.lock(); defer { lock.unlock() }
        return tables[entity]?[id]
    }

    /// The server's version of a row, without local writes.
    public func serverGet(_ entity: String, id: String) -> Row? {
        lock.lock(); defer { lock.unlock() }
        return server[entity]?[id]
    }

    /// Ids a reconcile of `entity` compares with the server's set: the
    /// server rows, and rows shown only by a write outside the mutation
    /// queue. Mirrors the TS `reconcileIds`.
    public func reconcileIds(_ entity: String) -> [String] {
        lock.lock(); defer { lock.unlock() }
        var ids = Set(server[entity]?.keys.map { $0 } ?? [])
        for (id, ws) in writes[entity] ?? [:] where ws.contains(where: { !$0.queued }) {
            ids.insert(id)
        }
        return Array(ids)
    }

    /// Entity names that currently have a local table. Reconcile unions this
    /// with the engine's observed-entity set so a server row in a
    /// never-cached entity is still swept in.
    public func entityNames() -> [String] {
        lock.lock(); defer { lock.unlock() }
        return Array(Set(tables.keys).union(server.keys))
    }

    /// The latest log position at which this client saw the server's
    /// version of the row: a change event or a reconcile fetch. 0 = none.
    /// Mirrors the TS `serverSeq`.
    public func serverSeq(_ entity: String, id: String) -> Int64 {
        withLock { serverSeqLocked(entity: entity, id: id) }
    }

    private func serverSeqLocked(entity: String, id: String) -> Int64 {
        max(rowSeqs[entity]?[id] ?? 0, reconciledAt[entity]?[id] ?? 0)
    }

    private func recordRowSeqLocked(entity: String, id: String, seq: Int64) {
        if let existing = rowSeqs[entity]?[id], existing >= seq { return }
        rowSeqs[entity, default: [:]][id] = seq
    }

    // MARK: - Visible rows

    /// Recompute the row readers see from the server row and the row's
    /// local writes.
    private func refreshLocked(entity: String, id: String) {
        var row = server[entity]?[id]
        for w in writes[entity]?[id] ?? [] { row = Self.apply(w, to: row, id: id) }
        showLocked(entity: entity, id: id, row)
    }

    /// The row with one local write applied.
    private static func apply(_ w: LocalWrite, to row: Row?, id: String) -> Row? {
        switch w.kind {
        case .delete:
            return nil
        case .update:
            guard var r = row else { return nil }
            for (k, v) in w.data ?? [:] { r[k] = v }
            r["id"] = .string(id)
            return r
        case .insert:
            var r = row ?? [:]
            for (k, v) in w.data ?? [:] { r[k] = v }
            r["id"] = .string(id)
            return r
        }
    }

    private func showLocked(entity: String, id: String, _ row: Row?) {
        if let row {
            tables[entity, default: [:]][id] = row
        } else {
            tables[entity]?.removeValue(forKey: id)
        }
    }

    /// Replace the row's writes. An empty list removes the entry.
    private func setWritesLocked(entity: String, id: String, _ ws: [LocalWrite]) {
        if ws.isEmpty {
            writes[entity]?.removeValue(forKey: id)
            if writes[entity]?.isEmpty == true { writes.removeValue(forKey: entity) }
        } else {
            writes[entity, default: [:]][id] = ws
        }
        if ws.contains(where: { $0.ackedSeq != nil }) {
            ackedRows[entity, default: []].insert(id)
        } else {
            ackedRows[entity]?.remove(id)
            if ackedRows[entity]?.isEmpty == true { ackedRows.removeValue(forKey: entity) }
        }
    }

    private func addWriteLocked(entity: String, id: String, _ write: LocalWrite) {
        if !write.queued {
            // A write outside the queue has a new op id, no acked seq, and
            // goes last: append it in place.
            var entry = write
            writeSeq += 1
            entry.seq = writeSeq
            writes[entity, default: [:]][id, default: []].append(entry)
            showLocked(entity: entity, id: id, Self.apply(entry, to: tables[entity]?[id], id: id))
            return
        }
        lastAt = max(lastAt, write.at)
        var ws = writes[entity]?[id] ?? []
        var entry = write
        if let same = ws.firstIndex(where: { $0.opId == write.opId }) {
            entry.seq = ws[same].seq
            entry.source = ws[same].source
            ws.remove(at: same)
        } else {
            writeSeq += 1
            entry.seq = writeSeq
        }
        let isNew = ws.count == (writes[entity]?[id]?.count ?? 0)
        // A new write goes last when it is queued after every queued write
        // (held or departed) and not stored (see `arrange`).
        let sortsAfter = { (w: LocalWrite) -> Bool in
            if w.queued { return Self.writeOrder(entry.key, w.key) }
            // A forwarded write queued before a write outside the queue was made.
            if entry.source == .forwarded && entry.at < w.at { return true }
            if w.departed.map({ Self.writeOrder(entry.key, $0) }) ?? false { return true }
            // A write made here later stays over the write outside the queue.
            return entry.source != .local && (w.departedStored.map { Self.writeOrder(entry.key, $0) } ?? false)
        }
        let last = isNew && entry.source != .stored && !ws.contains(where: sortsAfter)
        ws.append(entry)
        let arranged = last ? ws : Self.arrange(ws)
        setWritesLocked(entity: entity, id: id, arranged)
        if last {
            // Applies last and the rest keep their order: the row readers
            // see gets just this write.
            showLocked(entity: entity, id: id, Self.apply(entry, to: tables[entity]?[id], id: id))
        } else {
            refreshLocked(entity: entity, id: id)
        }
    }

    /// Queue order for held writes (`a` before `b`): by `at`; at the same
    /// time, writes with a queue time by `opId` (as the mutation queue
    /// orders them), then untimed writes in the order the store first
    /// applied them. Mirrors the TS `writeOrder`.
    private static func writeOrder(_ a: OrderKey, _ b: OrderKey) -> Bool {
        if a.at != b.at { return a.at < b.at }
        if a.untimed && b.untimed { return a.seq < b.seq }
        if a.untimed != b.untimed { return b.untimed }
        return a.opId < b.opId
    }

    /// The row's writes (`ws`, in order) without the ones `gone` picks, in
    /// order. A write outside the queue records, as `departed`, the last
    /// leaving queued write applied before it and, as `departedStored`, the
    /// last leaving stored write, so it keeps its place. Mirrors the TS
    /// `leave`.
    private static func leave(_ ws: [LocalWrite], _ gone: (LocalWrite) -> Bool) -> [LocalWrite] {
        // The leaving queued writes, in queue order, and by seq with the
        // latest in queue order among the first k. Every write applied
        // before a write outside the queue applies before it, so `departed`
        // is the latest of the leaving writes with a lower seq.
        var left: [LocalWrite] = []
        var kept: [LocalWrite] = []
        kept.reserveCapacity(ws.count)
        var outside = false
        for w in ws {
            if !gone(w) {
                kept.append(w)
                outside = outside || !w.queued
            } else if w.queued {
                left.append(w)
            }
        }
        // Without queued writes leaving, or without writes outside the
        // queue, the rest stay in order.
        if left.isEmpty || !outside { return kept }
        let bySeq = left.enumerated().map { (seq: $0.element.seq, rank: $0.offset) }.sorted { $0.seq < $1.seq }
        var latestUpTo: [Int] = []
        latestUpTo.reserveCapacity(bySeq.count)
        for (k, q) in bySeq.enumerated() { latestUpTo.append(max(q.rank, k > 0 ? latestUpTo[k - 1] : -1)) }
        // The later of `held` and `q` in queue order.
        func later(_ held: OrderKey?, _ q: LocalWrite?) -> OrderKey? {
            guard let q else { return held }
            if let held, writeOrder(q.key, held) { return held }
            return q.key
        }
        // Stored writes hold for every write outside the queue (see
        // `arrange`), also where a later local write kept it under them.
        let lastStored = left.last { $0.source == .stored }
        for i in kept.indices where !kept[i].queued {
            let w = kept[i]
            var lo = 0
            var hi = bySeq.count
            while lo < hi {
                let mid = (lo + hi) / 2
                if bySeq[mid].seq < w.seq { lo = mid + 1 } else { hi = mid }
            }
            kept[i].departed = later(w.departed, lo > 0 ? left[latestUpTo[lo - 1]] : nil)
            kept[i].departedStored = later(w.departedStored, lastStored)
        }
        return arrange(kept)
    }

    /// The order a row's writes apply in (see `LocalWrite`): queued writes
    /// in queue order, and each write outside the queue after the earlier
    /// writes outside the queue and after every queued write applied before
    /// it (those existed when it was made), or sorting before one that did
    /// and has left. It also goes after every stored queued write, but not
    /// past the first queued write made here after it (`local` and applied
    /// later). Mirrors the TS `arrange`.
    private static func arrange(_ ws: [LocalWrite]) -> [LocalWrite] {
        let queued = ws.filter(\.queued).sorted { writeOrder($0.key, $1.key) }
        let unqueued = ws.filter { !$0.queued }.sorted { $0.seq < $1.seq }
        if unqueued.isEmpty { return queued }
        // How many queued writes go before each write outside the queue:
        // past every one applied before it; past every stored one and
        // every forwarded one queued before it was made, but not past the
        // first one made here after it.
        let afterRestored = (queued.lastIndex { $0.source == .stored } ?? -1) + 1
        // Per k: the place after the last forwarded write among the first k
        // (empty without forwarded writes).
        var afterForwarded: [Int] = []
        if queued.contains(where: { $0.source == .forwarded }) {
            afterForwarded.reserveCapacity(queued.count + 1)
            afterForwarded.append(0)
            for (i, w) in queued.enumerated() { afterForwarded.append(w.source == .forwarded ? i + 1 : afterForwarded[i]) }
        }
        // How many of `queued` have a queue time before `at`.
        func queuedBefore(_ at: Double) -> Int {
            var lo = 0
            var hi = queued.count
            while lo < hi {
                let mid = (lo + hi) / 2
                if queued[mid].at < at { lo = mid + 1 } else { hi = mid }
            }
            return lo
        }
        let bySeq = queued.enumerated()
            .map { (seq: $0.element.seq, i: $0.offset, local: $0.element.source == .local) }
            .sorted { $0.seq < $1.seq }
        let localLater = bySeq.filter(\.local)
        // Largest position among the first k queued writes by seq; smallest
        // among the local writes from k on.
        var maxUpTo: [Int] = []
        maxUpTo.reserveCapacity(bySeq.count)
        for (k, q) in bySeq.enumerated() { maxUpTo.append(max(q.i, k > 0 ? maxUpTo[k - 1] : -1)) }
        var minFrom = [Int](repeating: queued.count, count: localLater.count)
        for k in stride(from: localLater.count - 1, through: 0, by: -1) {
            minFrom[k] = min(localLater[k].i, k + 1 < localLater.count ? minFrom[k + 1] : queued.count)
        }
        // How many of `queued` sort before `key`. Writes outside the queue
        // mostly share anchors: the last answer is kept.
        var lastKey: OrderKey?
        var lastPlace = 0
        func sortBefore(_ key: OrderKey) -> Int {
            if let lastKey, lastKey.opId == key.opId, lastKey.seq == key.seq { return lastPlace }
            let place = searchBefore(key)
            lastKey = key
            lastPlace = place
            return place
        }
        func searchBefore(_ key: OrderKey) -> Int {
            var lo = 0
            var hi = queued.count
            while lo < hi {
                let mid = (lo + hi) / 2
                if writeOrder(queued[mid].key, key) { lo = mid + 1 } else { hi = mid }
            }
            return lo
        }
        // How many entries of `sorted` (ascending by seq) have a seq below `seq`.
        func countBelow(_ sorted: [(seq: Int, i: Int, local: Bool)], _ seq: Int) -> Int {
            var lo = 0
            var hi = sorted.count
            while lo < hi {
                let mid = (lo + hi) / 2
                if sorted[mid].seq < seq { lo = mid + 1 } else { hi = mid }
            }
            return lo
        }
        var out: [LocalWrite] = []
        out.reserveCapacity(ws.count)
        var q = 0
        var floor = 0
        for u in unqueued {
            let applied = countBelow(bySeq, u.seq)
            let later = countBelow(localLater, u.seq)
            let appliedBefore = max(
                applied > 0 ? maxUpTo[applied - 1] + 1 : 0,
                u.departed.map { d in sortBefore(d) } ?? 0)
            let bound = later < localLater.count ? minFrom[later] : queued.count
            let afterStored = max(
                afterRestored,
                u.departedStored.map { d in sortBefore(d) } ?? 0,
                afterForwarded.isEmpty ? 0 : afterForwarded[queuedBefore(u.at)])
            floor = max(floor, max(appliedBefore, min(afterStored, bound)))
            while q < floor { out.append(queued[q]); q += 1 }
            out.append(u)
        }
        out.append(contentsOf: queued[q...])
        return out
    }

    /// Show a queued write over its row, in queue order (`queuedAt`, then
    /// the op id). Without a queue time it goes after every queued write so
    /// far, and a write that is not stored no earlier than now.
    /// Applying the same op id again replaces the earlier copy.
    /// `source`: where the write comes from; it has no effect on a write
    /// already applied. Mirrors the TS `applyPendingWrite`.
    public func applyPendingWrite(opId: String, change: ClientChange, queuedAt: Double? = nil, source: WriteSource = .local) {
        mutate {
            addQueuedLocked(opId: opId, change: change, queuedAt: queuedAt, source: source)
        }
    }

    /// `applyPendingWrite` with `restored` for `.stored` and not for
    /// `.local`.
    public func applyPendingWrite(opId: String, change: ClientChange, queuedAt: Double? = nil, restored: Bool) {
        applyPendingWrite(opId: opId, change: change, queuedAt: queuedAt, source: restored ? .stored : .local)
    }

    /// A write without a finite queue time is ordered by when the store first
    /// applied it: it gets a time from the store's clock and goes after the
    /// writes at that time (see `writeOrder`). Applied again without one, a
    /// write keeps the time and place it had. The engines give every queued
    /// write a time; this covers direct callers.
    private func addQueuedLocked(opId: String, change: ClientChange, queuedAt: Double?, source: WriteSource) {
        // The held write matters only to a write without a queue time.
        let held = queuedAt?.isFinite == true ? nil : heldLocked(change.entity, change.row_id, opId: opId)
        addWriteLocked(entity: change.entity, id: change.row_id, queuedWriteLocked(
            opId: opId, change: change, queuedAt: queuedAt, source: source, held: held))
    }

    /// The write for a queued write; `held` is the row's write with the
    /// same op id. Moves the store's clock to its time. Mirrors the TS
    /// `queuedWrite`.
    private func queuedWriteLocked(
        opId: String, change: ClientChange, queuedAt: Double?, source: WriteSource, held: LocalWrite?
    ) -> LocalWrite {
        // Any finite time orders writes here (the ±2^52 ms bound is for the
        // stored queue).
        let queuedAt = queuedAt.flatMap { $0.isFinite ? $0 : nil }
        let before = queuedAt == nil ? held : nil
        let fallback = source == .stored
            ? MutationQueue.advance(lastAt)
            : max(Date().timeIntervalSince1970 * 1000, MutationQueue.advance(lastAt))
        let at = queuedAt ?? before?.at ?? fallback
        lastAt = max(lastAt, at)
        return LocalWrite(
            opId: opId, at: at,
            source: source, untimed: queuedAt == nil && (before?.untimed ?? true), kind: change.kind,
            data: change.data, queued: true, ackedSeq: nil)
    }

    /// `applyPendingWrite` for each write under one lock, with one
    /// notification after all of them: readers never see a row with part
    /// of the queue applied. Mirrors the TS `applyPendingWrites`.
    public func applyPendingWrites(_ mutations: [PendingMutation], source: WriteSource = .local) {
        applyPendingWrites(mutations, source: { _ in source })
    }

    /// `applyPendingWrites` with `restored` for `.stored` and not for
    /// `.local`.
    public func applyPendingWrites(_ mutations: [PendingMutation], restored: Bool) {
        applyPendingWrites(mutations, source: { _ in restored ? .stored : .local })
    }

    /// `applyPendingWrites` with `restored` said per write.
    public func applyPendingWrites(_ mutations: [PendingMutation], restored: (PendingMutation) -> Bool) {
        applyPendingWrites(mutations, source: { restored($0) ? .stored : .local })
    }

    /// `applyPendingWrites` with `source` said per write.
    /// Mirrors the TS `applyPendingWrites`.
    public func applyPendingWrites(_ mutations: [PendingMutation], source: (PendingMutation) -> WriteSource) {
        // Called before the lock: the closure may read the store.
        let sources = mutations.map(source)
        mutate {
            func rowKey(_ m: PendingMutation) -> String { "\(m.change.entity)\u{0}\(m.change.row_id)" }
            // Per row: its writes with the batch's writes added (by op id,
            // as `addWriteLocked` does) and the batch's writes in order.
            // Times are worked out in batch order, as one write at a time
            // would. Mirrors the TS `applyPendingWrites`.
            struct Row {
                let entity: String
                let id: String
                var ws: [LocalWrite]
                var at: [String: Int]
                var added: [LocalWrite] = []
                var updatesOnly: Bool
            }
            var rows: [Row] = []
            var rowAt: [String: Int] = [:]
            var order: [Int] = []
            for (i, m) in mutations.enumerated() {
                let key = rowKey(m)
                let r: Int
                if let existing = rowAt[key] {
                    r = existing
                } else {
                    let ws = writes[m.change.entity]?[m.change.row_id] ?? []
                    var at: [String: Int] = [:]
                    for (k, w) in ws.enumerated() where at[w.opId] == nil { at[w.opId] = k }
                    rows.append(Row(
                        entity: m.change.entity, id: m.change.row_id, ws: ws, at: at,
                        updatesOnly: ws.allSatisfy { $0.kind == .update }))
                    r = rows.count - 1
                    rowAt[key] = r
                }
                order.append(r)
                let write = queuedWriteLocked(
                    opId: m.id, change: m.change, queuedAt: m.queuedAt, source: sources[i],
                    held: rows[r].at[m.id].map { rows[r].ws[$0] })
                rows[r].added.append(write)
                if write.kind != .update { rows[r].updatesOnly = false }
                if let same = rows[r].at[m.id] {
                    var replaced = write
                    replaced.seq = rows[r].ws[same].seq
                    replaced.source = rows[r].ws[same].source
                    rows[r].ws[same] = replaced
                } else {
                    rows[r].at[m.id] = rows[r].ws.count
                    rows[r].ws.append(write)
                }
            }
            // A row whose writes, before and during the batch, are all
            // updates is shown or not as its server row is, whatever the
            // order of its writes: it gets its writes at once and is
            // arranged and shown once. Other rows take their writes one at
            // a time, in batch order, so rows appear in the order one write
            // at a time gives.
            let once = Set(rows.indices.filter { rows[$0].added.count > 1 && rows[$0].updatesOnly })
            var nextOf = [Int](repeating: 0, count: rows.count)
            for r in order where !once.contains(r) {
                addWriteLocked(entity: rows[r].entity, id: rows[r].id, rows[r].added[nextOf[r]])
                nextOf[r] += 1
            }
            for r in once.sorted() {
                let row = rows[r]
                var ws = writes[row.entity]?[row.id] ?? []
                var index: [String: Int] = [:]
                for (k, w) in ws.enumerated() where index[w.opId] == nil { index[w.opId] = k }
                for var write in row.added {
                    if let same = index[write.opId] {
                        // Applied again: it keeps its seq and source.
                        write.seq = ws[same].seq
                        write.source = ws[same].source
                        ws[same] = write
                    } else {
                        writeSeq += 1
                        write.seq = writeSeq
                        index[write.opId] = ws.count
                        ws.append(write)
                    }
                }
                setWritesLocked(entity: row.entity, id: row.id, Self.arrange(ws))
                refreshLocked(entity: row.entity, id: row.id)
            }
        }
    }

    /// The write the store holds for `opId` on the row, if it applied it
    /// before. Caller holds the lock.
    private func heldLocked(_ entity: String, _ id: String, opId: String) -> LocalWrite? {
        writes[entity]?[id]?.first { $0.opId == opId }
    }

    /// Stop showing a write: the server rejected it, or it left the queue
    /// unsent. The row goes back to the server row with the other writes.
    public func dropWrite(_ entity: String, id: String, opId: String) {
        let listeners = withLock { () -> [@Sendable () -> Void] in
            dropWriteLocked(entity: entity, id: id, opId: opId) ? Array(self.listeners.values) : []
        }
        for l in listeners { l() }
    }

    /// Returns whether the write was there.
    private func dropWriteLocked(entity: String, id: String, opId: String) -> Bool {
        guard let ws = writes[entity]?[id], ws.contains(where: { $0.opId == opId }) else { return false }
        setWritesLocked(entity: entity, id: id, Self.leave(ws) { $0.opId == opId })
        refreshLocked(entity: entity, id: id)
        return true
    }

    /// The server applied a write at `seq`. It stays applied until the
    /// server row reaches `seq` (`applyChange` of its event, a reconcile at
    /// or past it, or `releaseAcked`). Without a seq it goes at once.
    public func ackWrite(_ entity: String, id: String, opId: String, seq: Int64?) {
        let listeners = withLock { () -> [@Sendable () -> Void] in
            guard var ws = writes[entity]?[id], let i = ws.firstIndex(where: { $0.opId == opId }) else {
                return []
            }
            guard let seq, serverSeqLocked(entity: entity, id: id) < seq else {
                _ = dropWriteLocked(entity: entity, id: id, opId: opId)
                return Array(self.listeners.values)
            }
            ws[i].ackedSeq = seq
            setWritesLocked(entity: entity, id: id, ws)
            return []
        }
        for l in listeners { l() }
    }

    /// The cursor reached `cursor`: every change up to it is in the server
    /// rows, so acknowledged writes at or before it stop being applied.
    public func releaseAcked(_ cursor: Int64) {
        let listeners = withLock { () -> [@Sendable () -> Void] in
            var changed = false
            for (entity, ids) in ackedRows {
                for id in ids where releaseRowAckedLocked(entity: entity, id: id, seq: cursor) {
                    changed = true
                }
            }
            return changed ? Array(self.listeners.values) : []
        }
        for l in listeners { l() }
    }

    /// Drop the row's acknowledged writes at or before `seq`. Returns
    /// whether any went.
    private func releaseRowAckedLocked(entity: String, id: String, seq: Int64) -> Bool {
        guard let ws = writes[entity]?[id] else { return false }
        let gone = { (w: LocalWrite) in w.ackedSeq.map { $0 <= seq } ?? false }
        if !ws.contains(where: gone) { return false }
        setWritesLocked(entity: entity, id: id, Self.leave(ws, gone))
        refreshLocked(entity: entity, id: id)
        return true
    }

    /// Writes outside the mutation queue last until the row's next server
    /// change.
    private func releaseUnqueuedLocked(entity: String, id: String) {
        guard let ws = writes[entity]?[id], ws.contains(where: { !$0.queued }) else { return }
        setWritesLocked(entity: entity, id: id, ws.filter { $0.queued })
    }

    private func addUnqueuedLocked(entity: String, id: String, kind: ChangeKind, data: Row?) {
        addWriteLocked(entity: entity, id: id, LocalWrite(
            opId: "local_\(UUID().uuidString)", at: max(Date().timeIntervalSince1970 * 1000, lastAt),
            kind: kind, data: data,
            queued: false, ackedSeq: nil))
    }

    /// Show an insert outside the mutation queue under a freshly minted
    /// Pylon id and return it. It lasts until the row's next server change.
    @discardableResult
    public func optimisticInsert(_ entity: String, _ data: Row) -> String {
        let id = PylonIds.generate()
        optimisticInsertWithId(entity, id: id, data)
        return id
    }

    /// Show an insert outside the mutation queue under a caller-chosen id.
    /// It lasts until the row's next server change, or
    /// `rollbackOptimisticInsert`. Mirrors the TS `optimisticInsertWithId`.
    public func optimisticInsertWithId(_ entity: String, id: String, _ data: Row) {
        mutate { addUnqueuedLocked(entity: entity, id: id, kind: .insert, data: data) }
    }

    /// Show an update outside the mutation queue. It lasts until the row's
    /// next server change.
    public func optimisticUpdate(_ entity: String, id: String, _ data: Row) {
        let listeners = withLock { () -> [@Sendable () -> Void] in
            guard tables[entity]?[id] != nil else { return [] }
            addUnqueuedLocked(entity: entity, id: id, kind: .update, data: data)
            return Array(self.listeners.values)
        }
        for l in listeners { l() }
    }

    /// Hide a row outside the mutation queue. It stays hidden until the
    /// row's next server change.
    public func optimisticDelete(_ entity: String, id: String) {
        mutate { addUnqueuedLocked(entity: entity, id: id, kind: .delete, data: nil) }
    }

    /// Remove the optimistic rows `optimisticInsertWithId` showed for `id`.
    /// Leaves no tombstone: a later insert of the id goes in.
    public func rollbackOptimisticInsert(_ entity: String, id: String) {
        let listeners = withLock { () -> [@Sendable () -> Void] in
            guard let ws = writes[entity]?[id], ws.contains(where: { !$0.queued && $0.kind == .insert }) else {
                return []
            }
            setWritesLocked(entity: entity, id: id, ws.filter { $0.queued || $0.kind != .insert })
            refreshLocked(entity: entity, id: id)
            return Array(self.listeners.values)
        }
        for l in listeners { l() }
    }

    // MARK: - Server rows

    /// Apply a single change event to the server rows. Tombstone-aware:
    /// insert/update events older than a recorded delete are dropped.
    public func applyChange(_ change: ChangeEvent) {
        lock.lock(); defer { lock.unlock() }
        applyChangeLocked(change)
    }

    /// Apply many changes and notify once. Persistence runs fire-and-forget
    /// — prefer `applyChangesAsync(_:)` if you'll advance a sync cursor
    /// after this call.
    public func applyChanges(_ changes: [ChangeEvent]) {
        lock.lock()
        for change in changes { applyChangeLocked(change) }
        let snapshot = changes.map { serverRowForLocked($0) }
        let listeners = Array(self.listeners.values)
        let persist = persistFn
        lock.unlock()

        for l in listeners { l() }
        if let persist {
            for change in snapshot {
                Task.detached { await persist(change) }
            }
        }
    }

    /// Apply many changes and `await` the persistence writes before
    /// returning. Use this whenever you'll save a cursor after — otherwise
    /// a crash between memory-apply and disk-write can persist a cursor
    /// ahead of the on-disk replica.
    public func applyChangesAsync(_ changes: [ChangeEvent]) async {
        // The lock is acquired and released in a synchronous helper so the
        // compiler doesn't flag an NSLock call across an await boundary.
        let (snapshot, listeners, persist) = withLock {
            for change in changes { applyChangeLocked(change) }
            let snap = changes.map { serverRowForLocked($0) }
            return (snap, Array(self.listeners.values), persistFn)
        }
        for l in listeners { l() }
        guard let persist else { return }
        await withTaskGroup(of: Void.self) { group in
            for change in snapshot {
                group.addTask { await persist(change) }
            }
        }
    }

    /// Apply to memory and notify once, WITHOUT persisting. Returns each
    /// change with `data` set to the full server row (deletes unchanged),
    /// ready to write to disk. The engine writes the batch itself, in one
    /// transaction (`SyncPersistence.persistBatch`).
    public func applyChangesInMemory(_ changes: [ChangeEvent]) -> [ChangeEvent] {
        let (snapshot, listeners) = withLock {
            for change in changes { applyChangeLocked(change) }
            return (changes.map { serverRowForLocked($0) }, Array(self.listeners.values))
        }
        for l in listeners { l() }
        return snapshot
    }

    private func applyChangeLocked(_ change: ChangeEvent) {
        let entity = change.entity, id = change.row_id
        if (change.kind == .insert || change.kind == .update),
           isTombstonedLocked(entity: entity, id: id, atSeq: change.seq) {
            return
        }
        switch change.kind {
        case .insert:
            guard let data = change.data else { break }
            // Spread first, then force authoritative id — mirrors the TS
            // safety against a buggy server event corrupting the primary key.
            var merged = data
            merged["id"] = .string(id)
            server[entity, default: [:]][id] = merged
        case .update:
            guard let data = change.data else { break }
            var existing = server[entity]?[id] ?? ["id": .string(id)]
            for (k, v) in data { existing[k] = v }
            existing["id"] = .string(id)
            server[entity, default: [:]][id] = existing
        case .delete:
            server[entity]?.removeValue(forKey: id)
            recordTombstoneLocked(entity: entity, id: id, seq: change.seq)
        }
        recordRowSeqLocked(entity: entity, id: id, seq: change.seq)
        if writes[entity]?[id] != nil {
            releaseUnqueuedLocked(entity: entity, id: id)
            _ = releaseRowAckedLocked(entity: entity, id: id, seq: serverSeqLocked(entity: entity, id: id))
        }
        refreshLocked(entity: entity, id: id)
    }

    /// The change with `data` set to the whole server row. Local writes are
    /// never part of it.
    private func serverRowForLocked(_ change: ChangeEvent) -> ChangeEvent {
        if change.kind == .delete { return change }
        guard let row = server[change.entity]?[change.row_id] else { return change }
        var copy = change
        copy.data = row
        return copy
    }

    private func isTombstonedLocked(entity: String, id: String, atSeq: Int64) -> Bool {
        guard let tombSeq = tombstones[entity]?[id] else { return false }
        return atSeq < tombSeq
    }

    private func recordTombstoneLocked(entity: String, id: String, seq: Int64) {
        if tombstones[entity] == nil { tombstones[entity] = [:] }
        let existing = tombstones[entity]?[id]
        if existing == nil || seq > (existing ?? 0) {
            tombstones[entity]?[id] = seq
        }
    }

    // MARK: - Listeners

    @discardableResult
    public func subscribe(_ listener: @escaping @Sendable () -> Void) -> () -> Void {
        let id = UUID()
        lock.lock()
        listeners[id] = listener
        lock.unlock()
        return { [weak self] in
            self?.lock.lock()
            self?.listeners.removeValue(forKey: id)
            self?.lock.unlock()
        }
    }

    /// Manually fire all listeners. Used by `SyncEngine` after side-channel
    /// updates (presence, resolved-session changes) so subscribers re-read.
    public func notify() {
        lock.lock()
        let listeners = Array(self.listeners.values)
        lock.unlock()
        for l in listeners { l() }
    }

    /// Drop every row, local write and tombstone in-place, then notify.
    /// Used on identity flip (token or tenant changed).
    public func clearAll() {
        mutate {
            server.removeAll()
            tables.removeAll()
            writes.removeAll()
            lastAt = 0
            ackedRows.removeAll()
            tombstones.removeAll()
            rowSeqs.removeAll()
            reconciledAt.removeAll()
        }
    }

    // MARK: - Reconcile + revocation (TS parity)

    /// Reconcile a freshly-fetched server snapshot for one entity: upsert the
    /// `upserts` into the server rows, and remove+tombstone every id in
    /// `removalIds`. Local writes stay applied over the rows. `tombstoneSeq`
    /// is the engine's cursor at fetch time, so a later re-creation (higher
    /// seq) bypasses the tombstone and re-adds still flow.
    public func applyReconcileBatch(
        _ entity: String,
        upserts: [Row],
        removalIds: [String],
        tombstoneSeq: Int64
    ) {
        let (snapshot, listeners, persist) = withLock {
            () -> ([ChangeEvent], [@Sendable () -> Void], (@Sendable (ChangeEvent) async -> Void)?) in
            var snaps: [ChangeEvent] = []
            for row in upserts {
                guard case let .string(id)? = row["id"], !id.isEmpty else { continue }
                // A row tombstoned at a HIGHER seq is fresher — the upsert is
                // a stale pre-delete view; skip it.
                if isTombstonedLocked(entity: entity, id: id, atSeq: tombstoneSeq + 1) { continue }
                var merged = row
                merged["id"] = .string(id)
                server[entity, default: [:]][id] = merged
                if (reconciledAt[entity]?[id] ?? -1) < tombstoneSeq {
                    reconciledAt[entity, default: [:]][id] = tombstoneSeq
                }
                if writes[entity]?[id] != nil {
                    releaseUnqueuedLocked(entity: entity, id: id)
                    _ = releaseRowAckedLocked(entity: entity, id: id, seq: tombstoneSeq)
                }
                refreshLocked(entity: entity, id: id)
                snaps.append(ChangeEvent(seq: tombstoneSeq, entity: entity, row_id: id, kind: .insert, data: merged, timestamp: ""))
            }
            for id in removalIds {
                let hadServerRow = server[entity]?[id] != nil
                let hadUnqueued = writes[entity]?[id]?.contains(where: { !$0.queued }) == true
                guard hadServerRow || hadUnqueued else { continue }
                server[entity]?.removeValue(forKey: id)
                if hadServerRow { recordTombstoneLocked(entity: entity, id: id, seq: tombstoneSeq) }
                releaseUnqueuedLocked(entity: entity, id: id)
                refreshLocked(entity: entity, id: id)
                snaps.append(ChangeEvent(seq: tombstoneSeq, entity: entity, row_id: id, kind: .delete, data: nil, timestamp: ""))
            }
            return (snaps, Array(self.listeners.values), persistFn)
        }
        guard !snapshot.isEmpty else { return }
        for l in listeners { l() }
        if let persist {
            for change in snapshot { Task.detached { await persist(change) } }
        }
    }

    /// Per-subscriber row revocation: the server signaled that this client
    /// lost read access to one row. ALWAYS records the tombstone (even when
    /// the row is not in memory) so a stale insert/update that arrives after
    /// the revocation cannot resurrect it. Returns whether the server row
    /// or the shown row went. Mirrors the TS `revokeRow`.
    public func revokeRow(_ entity: String, id: String, tombstoneSeq: Int64) -> Bool {
        lock.lock()
        let shown = tables[entity]?[id] != nil
        let hadServerRow = server[entity]?.removeValue(forKey: id) != nil
        recordTombstoneLocked(entity: entity, id: id, seq: tombstoneSeq)
        refreshLocked(entity: entity, id: id)
        let removed = hadServerRow || (shown && tables[entity]?[id] == nil)
        let listeners = removed ? Array(self.listeners.values) : []
        lock.unlock()
        for l in listeners { l() }
        return removed
    }
}
