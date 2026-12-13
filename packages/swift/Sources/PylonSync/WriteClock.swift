import Foundation

/// Times for local writes, in ms since the epoch. Never earlier than a time
/// this clock gave out or saw, so writes keep the order they were made in
/// when the system clock moves back. The engine gives one clock to its
/// store and its mutation queue, so queued writes and writes outside the
/// queue share one order; pass one clock to both when using them without
/// the engine. Mirrors the TS `WriteClock`.
public final class WriteClock: @unchecked Sendable {
    private let lock = NSLock()
    private var last: Double = 0

    public init() {}

    /// A queue time: later than every time this clock gave out or saw, so
    /// a stored queue keeps its order when read again. 1 µs apart,
    /// distinct at current epoch-ms magnitudes.
    public func next() -> Double {
        lock.lock(); defer { lock.unlock() }
        last = max(Date().timeIntervalSince1970 * 1000, last + 0.001)
        return last
    }

    /// A time for a write outside the queue: no earlier than any time this
    /// clock gave out or saw. The store orders equal times by when each
    /// write was first applied.
    public func now() -> Double {
        lock.lock(); defer { lock.unlock() }
        last = max(Date().timeIntervalSince1970 * 1000, last)
        return last
    }

    /// A time made elsewhere (a stored write): later times come after it.
    public func observe(_ at: Double) {
        lock.lock(); defer { lock.unlock() }
        if at > last { last = at }
    }

    /// `observe(at)`, and returns the latest time before the call. Every
    /// time given out before the call is at or below the result, and every
    /// time after it is above.
    public func observeSplitting(_ at: Double) -> Double {
        lock.lock(); defer { lock.unlock() }
        let before = last
        last = max(at, before + 0.001)
        return before
    }
}
