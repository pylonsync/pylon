import Foundation

/// Times for local writes, in ms since the epoch. `next()` is never earlier
/// than a time this clock gave out or saw, so writes keep the order they
/// were made in when the system clock moves back. Writes with equal times
/// apply in the order they were first applied. The engine gives one clock
/// to its store and its mutation queue, so queued writes and writes outside
/// the queue share one order; pass one clock to both when using them
/// without the engine. Mirrors the TS `WriteClock`.
public final class WriteClock: @unchecked Sendable {
    private let lock = NSLock()
    private var last: Double = 0

    public init() {}

    public func next() -> Double {
        lock.lock(); defer { lock.unlock() }
        last = max(Date().timeIntervalSince1970 * 1000, last)
        return last
    }

    /// A time made elsewhere (a stored write): later times come after it.
    public func observe(_ at: Double) {
        lock.lock(); defer { lock.unlock() }
        if at > last { last = at }
    }
}
