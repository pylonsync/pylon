import Foundation
import PylonClient

/// Cursor-paginated accumulator. Mirrors the TS `createInfiniteQuery`
/// from `packages/sync/src/index.ts`. Calls `client.listCursor(...)`
/// page by page; appends to an in-memory buffer; notifies subscribers
/// after each successful append.
///
/// The rows are dropped, and subscribers called, when another user or
/// another organization is signed in. Reset state with `reset()` when the
/// underlying query changes.
public actor InfiniteQuery<T: Decodable & Sendable> {
    public let entity: String
    public let pageSize: Int
    private let client: PylonClient
    private let views: ReplicaViews
    private let onCursorRefused: @Sendable () -> Void

    /// The pages read for one view. A request that ends after its pages
    /// were dropped adds nothing.
    private final class Pages {
        let view: Int
        var rows: [T] = []
        var ids: Set<String> = []
        var cursor: String?
        var hasMore = true
        var loading = false
        /// The last request sent a cursor.
        var sentCursor = false
        init(view: Int) { self.view = view }
    }

    private var pages: Pages
    private var listeners: [UUID: @Sendable () -> Void] = [:]
    private var viewSubscription: UUID?

    init(
        client: PylonClient, views: ReplicaViews, entity: String, pageSize: Int,
        onCursorRefused: @escaping @Sendable () -> Void
    ) {
        self.client = client
        self.views = views
        self.entity = entity
        self.pageSize = max(1, pageSize)
        self.onCursorRefused = onCursorRefused
        self.pages = Pages(view: views.current)
    }

    deinit {
        if let viewSubscription { views.unsubscribe(viewSubscription) }
    }

    /// The pages read so far, unless they are another user's.
    private func current() -> Pages {
        if pages.view != views.current { pages = Pages(view: views.current) }
        return pages
    }

    public func data() -> [T] { current().rows }
    public func isLoading() -> Bool { current().loading }
    public func hasMorePages() -> Bool { current().hasMore }

    /// Rises when another user or organization is signed in, which drops
    /// the rows. Load the first page again then.
    public func generation() -> Int { views.current }

    /// Load the next page if any. Returns the page that was appended.
    /// No-op if a load is already in flight or all pages have been
    /// consumed.
    ///
    /// The server can answer with fewer rows than `pageSize`, or none,
    /// while more follow. This reads on until the page is full or the
    /// server has no more rows. A row that an earlier page held is not
    /// added again. Parity with the TS `createInfiniteQuery`.
    @discardableResult
    public func loadMore() async throws -> [T] {
        let into = current()
        if into.loading || !into.hasMore { return [] }
        let loaded: [T]
        do {
            loaded = try await read(into)
        } catch {
            guard current() === into else { return [] }
            guard let error = error as? PylonError, error.httpStatus == 410, into.sentCursor else {
                throw error
            }
            // The cursor is not this caller's: start again as the user who
            // is signed in now.
            let again = Pages(view: views.current)
            pages = again
            onCursorRefused()
            loaded = try await read(again)
        }
        notify()
        return loaded
    }

    private func read(_ into: Pages) async throws -> [T] {
        into.loading = true
        defer { into.loading = false }
        // Kept together at the end: a request that fails loses no row,
        // because the next call reads from the same place again.
        var loaded: [T] = []
        var ids = into.ids
        var cursor = into.cursor
        var hasMore = into.hasMore
        while hasMore, loaded.isEmpty || loaded.count < pageSize {
            let after = cursor
            into.sentCursor = after != nil
            let page: CursorPage<IdentifiedRow<T>> = try await client.listCursor(
                entity, after: after, limit: pageSize - loaded.count)
            guard current() === into else { return [] }
            for item in page.data {
                if let id = item.id, !ids.insert(id).inserted { continue }
                loaded.append(item.row)
            }
            // A page that does not move the cursor would repeat for ever.
            hasMore = page.has_more && page.next_cursor != nil && page.next_cursor != after
            cursor = page.next_cursor ?? after
        }
        into.ids = ids
        into.cursor = cursor
        into.hasMore = hasMore
        into.rows.append(contentsOf: loaded)
        return loaded
    }

    /// Drop accumulated rows and reset the cursor.
    public func reset() {
        pages = Pages(view: views.current)
        notify()
    }

    @discardableResult
    public func subscribe(_ listener: @escaping @Sendable () -> Void) -> () -> Void {
        let id = UUID()
        listeners[id] = listener
        if viewSubscription == nil {
            viewSubscription = views.subscribe { [weak self] in
                let query = self
                Task { await query?.notify() }
            }
        }
        return { [weak self] in
            // Immutable copy of the weak binding — Swift 6 strict
            // concurrency rejects capturing the mutable weak `self`
            // var directly in the Task closure.
            let query = self
            Task { await query?.removeListener(id: id) }
        }
    }

    private func removeListener(id: UUID) {
        listeners.removeValue(forKey: id)
    }

    private func notify() {
        for l in listeners.values { l() }
    }
}

/// A row with the id it had on the wire: `T` need not declare one.
private struct IdentifiedRow<T: Decodable & Sendable>: Decodable, Sendable {
    let id: String?
    let row: T

    private struct Keyed: Decodable { let id: String? }

    init(from decoder: Decoder) throws {
        row = try decoder.singleValueContainer().decode(T.self)
        id = (try? Keyed(from: decoder))?.id
    }
}
