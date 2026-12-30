import Foundation

/// Pylon-shaped id generation. Mirrors `packages/sync/src/ids.ts`.
///
/// Ids are lex-sortable: a 32-char hex nanosecond timestamp followed by an
/// 8-char hex counter. Cursor pagination (`WHERE id > '<after>'`) relies
/// on that shape, and a 39-char id would sort ahead of a 40-char one.
/// The digits below a millisecond and the counter are random, so an id does
/// not tell what the ids made near it are.
public enum PylonIds {
    private static let lock = NSLock()
    private static let nanosPerMs: UInt64 = 1_000_000
    /// The last id's parts: its millisecond, the random digits below it,
    /// and its counter.
    private static var last: (ms: UInt64, nanos: UInt64, counter: UInt32) = (0, 0, 0)

    /// In the lower half, so the counter has room to rise.
    private static func counterStart() -> UInt32 { .random(in: 0...(UInt32.max >> 1)) }

    /// Mint a 40-hex-char id. `SyncEngine.insert` uses it so the optimistic
    /// ghost and the canonical server row share one id.
    public static func generate() -> String {
        generate(at: Date())
    }

    /// Ids rise in the order they are made, also within one millisecond
    /// and when the clock moves back.
    static func generate(at date: Date) -> String {
        let now = UInt64(max(0, date.timeIntervalSince1970 * 1000))
        lock.lock()
        if now > last.ms {
            last = (now, .random(in: 0..<nanosPerMs), counterStart())
        } else {
            let (counter, overflow) = last.counter.addingReportingOverflow(.random(in: 1...0x1_0000))
            if !overflow {
                last.counter = counter
            } else if last.nanos + 1 < nanosPerMs {
                last = (last.ms, last.nanos + 1, counterStart())
            } else {
                last = (last.ms + 1, 0, counterStart())
            }
        }
        let made = last
        lock.unlock()
        let head = String(made.ms * nanosPerMs + made.nanos, radix: 16)
        let tail = String(made.counter, radix: 16)
        return String(repeating: "0", count: max(0, 32 - head.count)) + head
            + String(repeating: "0", count: max(0, 8 - tail.count)) + tail
    }
}
