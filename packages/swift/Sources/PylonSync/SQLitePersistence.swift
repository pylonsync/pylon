import Foundation
import CSQLite
import PylonClient

/// SQLite-backed implementation of `SyncPersistence`. Stores entity rows,
/// the sync cursor, and the offline mutation queue in a single file.
/// Mirrors the IndexedDB schema (`packages/sync/src/persistence.ts`)
/// translated to SQL.
///
/// Schema (created on first open):
///   rows(entity TEXT, row_id TEXT, data TEXT, PRIMARY KEY(entity, row_id))
///   cursors(key TEXT PRIMARY KEY, last_seq INTEGER)
///   mutations(id TEXT PRIMARY KEY, payload TEXT)
///
/// All access funnels through a serial dispatch queue so calls from any
/// async context are safe without holding a sync lock across `await`.
public final class SQLitePersistence: SyncPersistence, OrderedMutationQueuePersistence, @unchecked Sendable {
    private var db: OpaquePointer?
    private let queue = DispatchQueue(label: "pylon.sync.sqlite")
    private let path: String
    private let encoder: JSONEncoder
    private let decoder: JSONDecoder

    public init(path: String) throws {
        self.path = path
        self.encoder = JSONEncoder()
        self.decoder = JSONDecoder()
        try open()
    }

    deinit {
        if let db = db { sqlite3_close(db) }
    }

    private func open() throws {
        var handle: OpaquePointer?
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX
        if sqlite3_open_v2(path, &handle, flags, nil) != SQLITE_OK {
            let msg = handle.flatMap { String(cString: sqlite3_errmsg($0)) } ?? "unknown"
            if let h = handle { sqlite3_close(h) }
            throw PylonError.io(NSError(domain: "PylonSync.SQLite", code: 1, userInfo: [NSLocalizedDescriptionKey: "sqlite3_open: \(msg)"]))
        }
        self.db = handle
        try exec("PRAGMA journal_mode=WAL;")
        try exec("PRAGMA synchronous=NORMAL;")
        try exec("""
            CREATE TABLE IF NOT EXISTS rows (
                entity TEXT NOT NULL,
                row_id TEXT NOT NULL,
                data TEXT NOT NULL,
                PRIMARY KEY (entity, row_id)
            );
        """)
        try exec("""
            CREATE TABLE IF NOT EXISTS cursors (
                key TEXT PRIMARY KEY,
                last_seq INTEGER NOT NULL
            );
        """)
        try exec("""
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT
            );
        """)
        try exec("""
            CREATE TABLE IF NOT EXISTS mutations (
                id TEXT PRIMARY KEY,
                payload TEXT NOT NULL
            );
        """)
    }

    private func exec(_ sql: String) throws {
        var err: UnsafeMutablePointer<CChar>?
        if sqlite3_exec(db, sql, nil, nil, &err) != SQLITE_OK {
            let msg = err.map { String(cString: $0) } ?? "unknown"
            sqlite3_free(err)
            throw PylonError.io(NSError(domain: "PylonSync.SQLite", code: 2, userInfo: [NSLocalizedDescriptionKey: msg]))
        }
    }

    // MARK: - SyncPersistence

    public func loadAllRows() async throws -> [String: [Row]] {
        try await withQueue {
            var stmt: OpaquePointer?
            guard sqlite3_prepare_v2(self.db, "SELECT entity, data FROM rows", -1, &stmt, nil) == SQLITE_OK else {
                throw self.lastError()
            }
            defer { sqlite3_finalize(stmt) }

            var result: [String: [Row]] = [:]
            while sqlite3_step(stmt) == SQLITE_ROW {
                guard let entityCStr = sqlite3_column_text(stmt, 0),
                      let dataCStr = sqlite3_column_text(stmt, 1) else { continue }
                let entity = String(cString: entityCStr)
                let raw = Data(String(cString: dataCStr).utf8)
                if let row = try? self.decoder.decode(Row.self, from: raw) {
                    result[entity, default: []].append(row)
                }
            }
            return result
        }
    }

    public func loadCursor() async throws -> SyncCursor? {
        try await withQueue {
            var stmt: OpaquePointer?
            guard sqlite3_prepare_v2(self.db, "SELECT last_seq FROM cursors WHERE key = 'cursor'", -1, &stmt, nil) == SQLITE_OK else {
                throw self.lastError()
            }
            defer { sqlite3_finalize(stmt) }
            if sqlite3_step(stmt) == SQLITE_ROW {
                return SyncCursor(last_seq: sqlite3_column_int64(stmt, 0))
            }
            return nil
        }
    }

    public func saveCursor(_ cursor: SyncCursor) async throws {
        try await withQueue {
            try self.execStatement(
                "INSERT OR REPLACE INTO cursors (key, last_seq) VALUES (?, ?)"
            ) { stmt in
                sqlite3_bind_text(stmt, 1, "cursor", -1, Self.SQLITE_TRANSIENT)
                sqlite3_bind_int64(stmt, 2, cursor.last_seq)
            }
        }
    }

    public func persist(_ change: ChangeEvent) async throws {
        try await withQueue {
            try self.writeRow(change)
        }
    }

    /// Write the rows in order plus the cursor in one transaction: they
    /// commit or roll back together, so the on-disk cursor never gets
    /// ahead of the on-disk rows.
    public func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {
        try await withQueue {
            try self.execStatement("BEGIN") { _ in }
            do {
                for change in changes { try self.writeRow(change) }
                if let cursor {
                    try self.execStatement(
                        "INSERT OR REPLACE INTO cursors (key, last_seq) VALUES (?, ?)"
                    ) { stmt in
                        sqlite3_bind_text(stmt, 1, "cursor", -1, Self.SQLITE_TRANSIENT)
                        sqlite3_bind_int64(stmt, 2, cursor.last_seq)
                    }
                }
                try self.execStatement("COMMIT") { _ in }
            } catch {
                try? self.execStatement("ROLLBACK") { _ in }
                throw error
            }
        }
    }

    private func writeRow(_ change: ChangeEvent) throws {
        switch change.kind {
        case .insert, .update:
            guard let data = change.data else { return }
            let json = try self.encoder.encode(data)
            guard let s = String(data: json, encoding: .utf8) else { return }
            try self.execStatement(
                "INSERT OR REPLACE INTO rows (entity, row_id, data) VALUES (?, ?, ?)"
            ) { stmt in
                sqlite3_bind_text(stmt, 1, change.entity, -1, Self.SQLITE_TRANSIENT)
                sqlite3_bind_text(stmt, 2, change.row_id, -1, Self.SQLITE_TRANSIENT)
                sqlite3_bind_text(stmt, 3, s, -1, Self.SQLITE_TRANSIENT)
            }
        case .delete:
            try self.execStatement(
                "DELETE FROM rows WHERE entity = ? AND row_id = ?"
            ) { stmt in
                sqlite3_bind_text(stmt, 1, change.entity, -1, Self.SQLITE_TRANSIENT)
                sqlite3_bind_text(stmt, 2, change.row_id, -1, Self.SQLITE_TRANSIENT)
            }
        }
    }

    /// Save which user the replica belongs to (`nil` = anonymous), with no
    /// tenant recorded.
    public func saveIdentity(_ userId: String?) async throws {
        try await withQueue {
            try self.inTransaction {
                try self.saveMeta("identity", userId)
                try self.execStatement("DELETE FROM meta WHERE key = 'identity_tenant'") { _ in }
            }
        }
    }

    /// Save the user and tenant the replica belongs to, in one transaction.
    public func saveStoredIdentity(_ identity: StoredIdentity) async throws {
        try await withQueue {
            try self.inTransaction {
                try self.saveMeta("identity", identity.userId)
                if identity.tenantKnown {
                    try self.saveMeta("identity_tenant", identity.tenantId)
                } else {
                    try self.execStatement("DELETE FROM meta WHERE key = 'identity_tenant'") { _ in }
                }
            }
        }
    }

    /// The saved user and tenant, or `nil` when none was saved.
    public func loadStoredIdentity() async throws -> StoredIdentity? {
        try await withQueue {
            guard let user = try self.loadMeta("identity") else { return nil }
            let tenant = try self.loadMeta("identity_tenant")
            return StoredIdentity(userId: user.value, tenantId: tenant?.value, tenantKnown: tenant != nil)
        }
    }

    /// Run `body` in one transaction. Runs on the serial queue.
    private func inTransaction(_ body: () throws -> Void) throws {
        try execStatement("BEGIN") { _ in }
        do {
            try body()
            try execStatement("COMMIT") { _ in }
        } catch {
            try? execStatement("ROLLBACK") { _ in }
            throw error
        }
    }

    private func saveMeta(_ key: String, _ value: String?) throws {
        try execStatement("INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)") { stmt in
            sqlite3_bind_text(stmt, 1, key, -1, Self.SQLITE_TRANSIENT)
            if let value {
                sqlite3_bind_text(stmt, 2, value, -1, Self.SQLITE_TRANSIENT)
            } else {
                sqlite3_bind_null(stmt, 2)
            }
        }
    }

    /// The row for `key`: nil when absent, `.value == nil` for a NULL value.
    private func loadMeta(_ key: String) throws -> (value: String?, Void)? {
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, "SELECT value FROM meta WHERE key = ?", -1, &stmt, nil) == SQLITE_OK else {
            throw lastError()
        }
        defer { sqlite3_finalize(stmt) }
        sqlite3_bind_text(stmt, 1, key, -1, Self.SQLITE_TRANSIENT)
        guard sqlite3_step(stmt) == SQLITE_ROW else { return nil }
        guard let c = sqlite3_column_text(stmt, 0) else { return (nil, ()) }
        return (String(cString: c), ())
    }

    /// The saved identity tag. `known == false` when none was saved.
    public func loadIdentity() async throws -> (known: Bool, userId: String?) {
        try await withQueue {
            var stmt: OpaquePointer?
            guard sqlite3_prepare_v2(self.db, "SELECT value FROM meta WHERE key = 'identity'", -1, &stmt, nil) == SQLITE_OK else {
                throw self.lastError()
            }
            defer { sqlite3_finalize(stmt) }
            guard sqlite3_step(stmt) == SQLITE_ROW else { return (false, nil) }
            guard let c = sqlite3_column_text(stmt, 0) else { return (true, nil) }
            return (true, String(cString: c))
        }
    }

    public func clearRows() async throws {
        try await withQueue {
            try self.execStatement("DELETE FROM rows") { _ in }
        }
    }

    // MARK: - MutationQueuePersistence

    public func saveAll(_ mutations: [PendingMutation]) async throws {
        try await withQueue {
            try self.exec("BEGIN")
            do {
                try self.exec("DELETE FROM mutations")
                for m in mutations {
                    // An entry JSON cannot hold (a NaN, say) stays in
                    // memory only: it must not fail the other entries.
                    guard let payload = try? self.encoder.encode(m),
                          let s = String(data: payload, encoding: .utf8) else { continue }
                    try self.execStatement(
                        "INSERT INTO mutations (id, payload) VALUES (?, ?)"
                    ) { stmt in
                        sqlite3_bind_text(stmt, 1, m.id, -1, Self.SQLITE_TRANSIENT)
                        sqlite3_bind_text(stmt, 2, s, -1, Self.SQLITE_TRANSIENT)
                    }
                }
                try self.exec("COMMIT")
            } catch {
                try? self.exec("ROLLBACK")
                throw error
            }
        }
    }

    public func saveChanges(upserts: [PendingMutation], removedIds: [String]) async throws {
        try await withQueue { try self.writeChanges(upserts: upserts, removedIds: removedIds) }
    }

    /// Queues the write on the serial queue before it returns, so writes
    /// run in call order.
    public func startSaveChanges(
        upserts: [PendingMutation],
        removedIds: [String],
        done: @escaping @Sendable (Error?) -> Void
    ) {
        queue.async {
            do {
                try self.writeChanges(upserts: upserts, removedIds: removedIds)
                done(nil)
            } catch {
                done(error)
            }
        }
    }

    /// One transaction: store `upserts` and delete `removedIds`. Runs on
    /// the serial queue.
    private func writeChanges(upserts: [PendingMutation], removedIds: [String]) throws {
        try exec("BEGIN")
        do {
            for m in upserts {
                // An entry JSON cannot hold (a NaN, say) stays in
                // memory only: it must not fail the other entries.
                guard let payload = try? encoder.encode(m),
                      let s = String(data: payload, encoding: .utf8) else { continue }
                try execStatement(
                    // Update in place: the row keeps its rowid, which
                    // is the queue's order.
                    "INSERT INTO mutations (id, payload) VALUES (?, ?) "
                        + "ON CONFLICT(id) DO UPDATE SET payload = excluded.payload"
                ) { stmt in
                    sqlite3_bind_text(stmt, 1, m.id, -1, Self.SQLITE_TRANSIENT)
                    sqlite3_bind_text(stmt, 2, s, -1, Self.SQLITE_TRANSIENT)
                }
            }
            for id in removedIds {
                try execStatement("DELETE FROM mutations WHERE id = ?") { stmt in
                    sqlite3_bind_text(stmt, 1, id, -1, Self.SQLITE_TRANSIENT)
                }
            }
            try exec("COMMIT")
        } catch {
            try? exec("ROLLBACK")
            throw error
        }
    }

    /// Every stored mutation this build can decode. A payload it cannot
    /// decode is skipped and stays stored: the queue saves deltas, so only
    /// a wipe deletes it. A read error throws rather than return part of
    /// the queue.
    public func loadAll() async throws -> [PendingMutation] {
        try await withQueue {
            var stmt: OpaquePointer?
            // Rowid order is the order the queue stored them in.
            guard sqlite3_prepare_v2(self.db, "SELECT payload FROM mutations ORDER BY rowid", -1, &stmt, nil) == SQLITE_OK else {
                throw self.lastError()
            }
            defer { sqlite3_finalize(stmt) }
            var result: [PendingMutation] = []
            while true {
                let step = sqlite3_step(stmt)
                if step == SQLITE_DONE { break }
                guard step == SQLITE_ROW else { throw self.lastError() }
                guard let cStr = sqlite3_column_text(stmt, 0) else { continue }
                let raw = Data(String(cString: cStr).utf8)
                if let m = try? self.decoder.decode(PendingMutation.self, from: raw) {
                    result.append(m)
                }
            }
            return result
        }
    }

    // MARK: - Helpers

    private func execStatement(_ sql: String, bind: (OpaquePointer?) -> Void) throws {
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK else {
            throw lastError()
        }
        defer { sqlite3_finalize(stmt) }
        bind(stmt)
        let result = sqlite3_step(stmt)
        guard result == SQLITE_DONE || result == SQLITE_ROW else {
            throw lastError()
        }
    }

    private func lastError() -> PylonError {
        let msg = String(cString: sqlite3_errmsg(db))
        return .io(NSError(domain: "PylonSync.SQLite", code: 3, userInfo: [NSLocalizedDescriptionKey: msg]))
    }

    /// Sentinel passed to `sqlite3_bind_text` instructing SQLite to copy
    /// the buffer immediately. Safer than `SQLITE_STATIC` for short-lived
    /// Swift `String` storage.
    private static let SQLITE_TRANSIENT = unsafeBitCast(
        OpaquePointer(bitPattern: -1),
        to: sqlite3_destructor_type.self
    )

    private func withQueue<T: Sendable>(_ body: @escaping () throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<T, Error>) in
            queue.async {
                do {
                    cont.resume(returning: try body())
                } catch {
                    cont.resume(throwing: error)
                }
            }
        }
    }
}
