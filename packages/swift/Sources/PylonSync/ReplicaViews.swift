import Foundation

/// Counts the changes of whose rows this client may read: another user, or
/// another organization. Pages an app holds outside the replica are dropped
/// when the count rises. Mirrors the TS engine's `views`.
final class ReplicaViews: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    private var listeners: [UUID: @Sendable () -> Void] = [:]

    var current: Int { lock.withLock { count } }

    func reset() {
        let toCall = lock.withLock {
            count += 1
            return Array(listeners.values)
        }
        for listener in toCall { listener() }
    }

    func subscribe(_ listener: @escaping @Sendable () -> Void) -> UUID {
        let id = UUID()
        lock.withLock { listeners[id] = listener }
        return id
    }

    func unsubscribe(_ id: UUID) {
        lock.withLock { listeners[id] = nil }
    }
}
