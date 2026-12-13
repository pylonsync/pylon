import Foundation

/// Times for local writes, in ms since the epoch. Each `next()` is later
/// than every time this clock gave out or saw, so writes keep the order
/// they were made in when the system clock moves back. The engine gives
/// one clock to its store and its mutation queue: queued writes and writes
/// outside the queue then share one order. Mirrors the TS `WriteClock`.
public final class WriteClock: @unchecked Sendable {
    private let lock = NSLock()
    private var last: Double = 0

    public init() {}

    public func next() -> Double {
        lock.lock(); defer { lock.unlock() }
        // 1 µs apart: distinct at current epoch-ms magnitudes.
        last = max(Date().timeIntervalSince1970 * 1000, last + 0.001)
        return last
    }

    /// A time made elsewhere (a stored write): later times come after it.
    public func observe(_ at: Double) {
        lock.lock(); defer { lock.unlock() }
        if at > last { last = at }
    }
}
