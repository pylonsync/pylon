import Foundation
#if canImport(UIKit) && !os(watchOS)
import UIKit
#endif
#if os(watchOS)
import WatchKit
#endif
#if canImport(Network)
import Network
#endif

/// Connects a `SyncEngine` to the app lifecycle and to network changes.
/// The engine creates one in `start()` when `followsAppLifecycle` is on,
/// and cancels it in `stop()`.
///
/// - Background: the engine sends queued writes, saves its cursor and
///   closes the live connection. The work runs as an expiring activity,
///   so the system gives it time before it suspends the app.
/// - Foreground: the engine pulls and connects again at once.
/// - Network back: the engine reconnects at once instead of waiting out
///   its backoff.
final class AppLifecycleObserver: @unchecked Sendable {
    private let lock = NSLock()
    private var observers: [NSObjectProtocol] = []
    #if canImport(Network)
    private var pathMonitor: NWPathMonitor?
    #endif

    init(engine: SyncEngine) {
        weak var weakEngine = engine
        let center = NotificationCenter.default
        var tokens: [NSObjectProtocol] = []
        for name in Self.backgroundNotifications {
            tokens.append(center.addObserver(forName: name, object: nil, queue: nil) { _ in
                guard let engine = weakEngine else { return }
                Self.runBeforeSuspension("Pylon sync: send queued writes") {
                    await engine.enterBackground()
                }
            })
        }
        for name in Self.foregroundNotifications {
            tokens.append(center.addObserver(forName: name, object: nil, queue: nil) { _ in
                guard let engine = weakEngine else { return }
                Task { await engine.enterForeground() }
            })
        }
        observers = tokens

        #if canImport(Network)
        let monitor = NWPathMonitor()
        let wasSatisfied = LockedFlag()
        monitor.pathUpdateHandler = { path in
            let satisfied = path.status == .satisfied
            // Only a change from no network to a network reconnects. The
            // first update reports the current state.
            if wasSatisfied.swap(satisfied) == false, satisfied {
                guard let engine = weakEngine else { return }
                Task { await engine.networkBecameAvailable() }
            }
        }
        monitor.start(queue: DispatchQueue(label: "dev.pylon.sync.network"))
        pathMonitor = monitor
        #endif
    }

    func cancel() {
        lock.lock()
        let tokens = observers
        observers = []
        #if canImport(Network)
        let monitor = pathMonitor
        pathMonitor = nil
        #endif
        lock.unlock()
        for token in tokens {
            NotificationCenter.default.removeObserver(token)
        }
        #if canImport(Network)
        monitor?.cancel()
        #endif
    }

    deinit { cancel() }

    private static var backgroundNotifications: [Notification.Name] {
        #if canImport(UIKit) && !os(watchOS)
        return [UIApplication.didEnterBackgroundNotification]
        #elseif os(watchOS)
        return [WKApplication.didEnterBackgroundNotification]
        #else
        return []
        #endif
    }

    private static var foregroundNotifications: [Notification.Name] {
        #if canImport(UIKit) && !os(watchOS)
        return [UIApplication.willEnterForegroundNotification]
        #elseif os(watchOS)
        return [WKApplication.willEnterForegroundNotification]
        #else
        return []
        #endif
    }

    /// Run `work` and ask the system to keep the app running until it
    /// ends. Works in apps and app extensions. When the system takes the
    /// time back first, the app is suspended with the work unfinished:
    /// queued writes stay on disk and are sent on the next foreground.
    private static func runBeforeSuspension(
        _ reason: String,
        _ work: @escaping @Sendable () async -> Void
    ) {
        #if os(macOS)
        Task { await work() }
        #else
        ProcessInfo.processInfo.performExpiringActivity(withReason: reason) { expired in
            guard !expired else { return }
            let done = DispatchSemaphore(value: 0)
            Task {
                await work()
                done.signal()
            }
            // The activity ends when this block returns.
            _ = done.wait(timeout: .now() + 25)
        }
        #endif
    }
}

/// A Bool shared between network callbacks. `nil` until the first update.
private final class LockedFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var value: Bool?

    /// Store `new` and return the previous value.
    func swap(_ new: Bool) -> Bool? {
        lock.lock()
        defer { lock.unlock() }
        let old = value
        value = new
        return old
    }
}
