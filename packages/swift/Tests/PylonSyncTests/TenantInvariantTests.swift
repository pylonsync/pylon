import XCTest
import PylonClient
@testable import PylonSync

/// The tenant rules of the write queue, checked as rules over many orders
/// of events, and one test per reported case.
///
/// - I1: a write made while the app was shown tenant A is never applied
///   by the server under tenant B.
/// - I2: every write made under the final tenant reaches the server once.
/// - I3: a caller is told "queued" (the insert returns) only for a write
///   that is still to be sent; a write the tenant change drops fails with
///   `DISCARDED`.
/// - I4: no automatic push runs after `stop()` or `enterBackground()`.
///
/// The fake server moves its session to a requested tenant when the
/// engine reads `/api/auth/me` after `notifySessionChanged`. A server
/// that moves before the app reports the change is outside what the
/// engine can see.
final class TenantInvariantTests: XCTestCase {
    typealias Server = SyncEngineParityP1Tests.Server

    /// A point a test stops the engine at. `wait()` suspends while armed
    /// until `release()`.
    final class Gate: @unchecked Sendable {
        private let lock = NSLock()
        private var armed = false
        private var reachedFlag = false
        private var waiting: [CheckedContinuation<Void, Never>] = []
        private func locked<T>(_ body: () -> T) -> T { lock.lock(); defer { lock.unlock() }; return body() }
        func arm() { locked { armed = true; reachedFlag = false } }
        var reached: Bool { locked { reachedFlag } }
        func release() {
            let all: [CheckedContinuation<Void, Never>] = locked {
                armed = false
                let w = waiting
                waiting = []
                return w
            }
            for c in all { c.resume() }
        }
        func wait() async {
            let hold = locked { () -> Bool in
                guard armed else { return false }
                reachedFlag = true
                return true
            }
            guard hold else { return }
            await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
                let resumeNow: Bool = locked {
                    if armed { waiting.append(c); return false }
                    return true
                }
                if resumeNow { c.resume() }
            }
        }
    }

    /// Persistence that can stop in `saveIdentity` and in `clearRows`.
    final class StagePersistence: SyncPersistence, @unchecked Sendable {
        let identity = Gate()
        let clear = Gate()
        func loadAllRows() async throws -> [String: [Row]] { [:] }
        func loadCursor() async throws -> SyncCursor? { nil }
        func saveCursor(_ cursor: SyncCursor) async throws {}
        func persist(_ change: ChangeEvent) async throws {}
        func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {}
        func clearRows() async throws { await clear.wait() }
        func saveIdentity(_ userId: String?) async throws { await identity.wait() }
        func loadIdentity() async throws -> (known: Bool, userId: String?) { (false, nil) }
        func saveAll(_ mutations: [PendingMutation]) async throws {}
        func loadAll() async throws -> [PendingMutation] { [] }
    }

    /// The server's tenant, the switch the next session read applies, and
    /// the tenant each pushed write was applied under (by its title).
    final class World: @unchecked Sendable {
        private let lock = NSLock()
        private var tenant: String
        private var requested: String?
        private var applied: [(title: String, tenant: String)] = []
        private var pushes = 0
        let meAnswer = Gate()
        init(tenant: String) { self.tenant = tenant }
        private func locked<T>(_ body: () -> T) -> T { lock.lock(); defer { lock.unlock() }; return body() }
        func requestSwitch(_ to: String) { locked { requested = to } }
        /// Applies a requested switch; returns the tenant to answer with.
        func readSession() -> String {
            locked {
                if let r = requested { tenant = r; requested = nil }
                return tenant
            }
        }
        func currentTenant() -> String { locked { tenant } }
        func recordPush(_ titles: [String]) {
            locked {
                pushes += 1
                for t in titles { applied.append((t, tenant)) }
            }
        }
        var pushCount: Int { locked { pushes } }
        private var pushDelay: UInt64 = 0
        /// The next push waits this many nanoseconds before the server
        /// handles it.
        func delayNextPush(_ nanos: UInt64) { locked { pushDelay = nanos } }
        func takePushDelay() -> UInt64 { locked { let d = pushDelay; pushDelay = 0; return d } }
        var appliedWrites: [(title: String, tenant: String)] { locked { applied } }
    }

    private func makeEngine(
        _ server: Server, world: World, persistence: SyncPersistence
    ) async -> SyncEngine {
        let mock = MockTransport()
        mock.setHandler { [server, world] req in
            let path = req.url?.path ?? ""
            if path == "/api/auth/me" {
                let tenant = world.readSession()
                await server.setMe(userId: "u1", tenantId: tenant)
                let answer = try await server.handle(req)
                await world.meAnswer.wait()
                return answer
            }
            if path == "/api/sync/push" {
                let delay = world.takePushDelay()
                if delay > 0 { try? await Task.sleep(nanoseconds: delay) }
                let answer = try await server.handle(req)
                if answer.0 == 200, let body = req.httpBody,
                   let push = try? JSONDecoder().decode(PushRequest.self, from: body) {
                    let titles = push.changes.compactMap { c -> String? in
                        if case .string(let t)? = c.data?["title"] { return t }
                        return nil
                    }
                    world.recordPush(titles)
                }
                return answer
            }
            return try await server.handle(req)
        }
        let client = PylonClient(
            config: PylonClientConfig(baseURL: URL(string: "http://test.invalid")!),
            storage: MemoryStorage(),
            transport: mock
        )
        await client.setSession(token: "tok1")
        let cfg = SyncEngineConfig(
            baseURL: URL(string: "http://test.invalid")!, transport: .poll, pollInterval: 60)
        let engine = await SyncEngine(config: cfg, client: client, persistence: persistence)
        await engine.refreshResolvedSession()
        await engine.pull()
        return engine
    }

    private func until(_ seconds: Double = 2, _ cond: () async -> Bool) async -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if await cond() { return true }
            try? await Task.sleep(nanoseconds: 2_000_000)
        }
        return await cond()
    }

    private func queued(_ engine: SyncEngine, _ title: String) async -> Bool {
        await engine.mutations.all().contains {
            if case .string(let t)? = $0.change.data?["title"] { return t == title }
            return false
        }
    }

    // MARK: - The rules over many orders of events

    enum Switch: CaseIterable { case sameTenant, newTenant, twoQuickChanges }
    enum Stage: CaseIterable { case sessionRead, identitySave, replicaClear }
    enum Action: CaseIterable { case write, push, writeAndPush, stop, background }

    /// One write, with what the test saw.
    private final class Made: @unchecked Sendable {
        let title: String
        /// The tenant the app was shown when the write was made; nil when
        /// the shown tenant changed while the write was being made.
        let madeUnder: String?
        /// The insert returned before the scenario's switch was requested
        /// (the write was then still to be sent).
        let releasedBeforeSwitch: Bool
        var result: Result<Void, Error>?
        init(title: String, madeUnder: String?, releasedBeforeSwitch: Bool) {
            self.title = title
            self.madeUnder = madeUnder
            self.releasedBeforeSwitch = releasedBeforeSwitch
        }
    }

    /// Runs one order of events and returns every rule it breaks.
    private func run(_ sw: Switch, _ stage: Stage, _ action: Action) async throws -> [String] {
        let label = "\(sw)/\(stage)/\(action)"
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)
        await engine.start()
        var made: [Made] = []
        var tasks: [(Made, Task<Void, Error>)] = []

        // A write for org A that waits in the queue (the server is
        // unavailable for its first push). Its insert returns.
        await server.primePush([503])
        _ = try await engine.insert("Note", ["title": .string("w0")])
        made.append(Made(title: "w0", madeUnder: "org-a", releasedBeforeSwitch: true))

        switch stage {
        case .sessionRead: world.meAnswer.arm()
        case .identitySave: persistence.identity.arm()
        case .replicaClear: persistence.clear.arm()
        }
        world.requestSwitch(sw == .sameTenant ? "org-a" : "org-b")
        let first = Task { await engine.notifySessionChanged() }
        let gate: Gate
        switch stage {
        case .sessionRead: gate = world.meAnswer
        case .identitySave: gate = persistence.identity
        case .replicaClear: gate = persistence.clear
        }
        let reached = await until(1) { gate.reached }

        var second: Task<Void, Never>?
        var stoppedAtPushCount: Int?
        if reached {
            if sw == .twoQuickChanges {
                world.requestSwitch("org-c")
                second = Task { await engine.notifySessionChanged() }
                // Its read reaches the server before the first answer ends.
                _ = await until(1) { world.currentTenant() == "org-c" }
            }
            if action == .write || action == .writeAndPush {
                let before = await engine.currentResolvedSession().tenantId
                let task = Task { _ = try await engine.insert("Note", ["title": .string("w1")]) }
                _ = await until(1) { await self.queued(engine, "w1") }
                let after = await engine.currentResolvedSession().tenantId
                let one = Made(title: "w1", madeUnder: before == after ? before : nil,
                               releasedBeforeSwitch: false)
                made.append(one)
                tasks.append((one, task))
            }
            if action == .push || action == .writeAndPush {
                Task { await engine.push() }
                try await Task.sleep(nanoseconds: 20_000_000)
            }
            if action == .stop {
                await engine.stop()
                stoppedAtPushCount = world.pushCount
            }
            if action == .background {
                await engine.enterBackground()
                stoppedAtPushCount = world.pushCount
            }
        }
        gate.release()
        await first.value
        await second?.value
        try await Task.sleep(nanoseconds: 300_000_000)

        var broken: [String] = []
        if let n = stoppedAtPushCount, world.pushCount != n {
            broken.append("\(label): I4 a push ran after \(action == .stop ? "stop()" : "enterBackground()")")
        }
        if stoppedAtPushCount != nil {
            if action == .stop { await engine.start() } else { await engine.enterForeground() }
        }
        // Writes made under the final tenant after the scenario.
        let after = await engine.currentResolvedSession().tenantId
        let w2 = Made(title: "w2", madeUnder: after, releasedBeforeSwitch: false)
        made.append(w2)
        tasks.append((w2, Task { _ = try await engine.insert("Note", ["title": .string("w2")]) }))
        await engine.push()
        for (m, t) in tasks {
            let done = await until(2) { await self.queued(engine, m.title) == false }
            if done {
                do { try await t.value; m.result = .success(()) } catch { m.result = .failure(error) }
            }
        }
        await engine.stop()

        let finalTenant = world.currentTenant()
        let applied = world.appliedWrites
        for m in made {
            let hits = applied.filter { $0.title == m.title }
            // I1
            if let under = m.madeUnder {
                for h in hits where h.tenant != under {
                    broken.append("\(label): I1 \(m.title) made under \(under) applied under \(h.tenant)")
                }
            }
            // I2
            if m.madeUnder == finalTenant, hits.count != 1 {
                broken.append("\(label): I2 \(m.title) made under \(finalTenant) applied \(hits.count) times")
            }
            if hits.count > 1 {
                broken.append("\(label): \(m.title) applied \(hits.count) times")
            }
            // I3
            if !m.releasedBeforeSwitch {
                switch m.result {
                case .success?:
                    if hits.isEmpty { broken.append("\(label): I3 \(m.title) reported sent but never applied") }
                case .failure(let e)?:
                    let code = (e as? MutationRejectedError)?.code
                    if code != "DISCARDED" { broken.append("\(label): I3 \(m.title) failed with \(e)") }
                    if !hits.isEmpty { broken.append("\(label): I3 \(m.title) failed but was applied") }
                case nil:
                    if hits.isEmpty, m.madeUnder == finalTenant {
                        broken.append("\(label): I3 \(m.title) never settled")
                    }
                }
            }
        }
        return broken
    }

    func testNoOrderOfEventsBreaksTheTenantRules() async throws {
        var broken: [String] = []
        for sw in Switch.allCases {
            for stage in Stage.allCases {
                for action in Action.allCases {
                    broken += try await run(sw, stage, action)
                }
            }
        }
        XCTAssertEqual(broken, [], broken.joined(separator: "\n"))
    }

    // MARK: - One test per reported case

    /// Callers that join a push which then ends, while a write queued
    /// during it waits, start a new push. They do not join the ended push
    /// again (that loop never yields the actor, and nothing is sent).
    func testCallersOfAnEndedPushSendTheWriteQueuedDuringIt() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let engine = await makeEngine(server, world: world, persistence: StagePersistence())
        _ = try await engine.insert("Note", ["title": .string("first")])
        for round in 0..<20 {
            world.delayNextPush(20_000_000)
            await engine.mutations.add(
                ClientChange(entity: "Note", row_id: "s\(round)", kind: .insert,
                             data: ["title": .string("slow \(round)")]),
                owner: "u1", ownerKnown: true)
            let starter = Task { await engine.push() }
            try await Task.sleep(nanoseconds: 2_000_000)
            let joiners = (0..<8).map { _ in Task { await engine.push() } }
            try await Task.sleep(nanoseconds: 2_000_000)
            await engine.mutations.add(
                ClientChange(entity: "Note", row_id: "q\(round)", kind: .insert,
                             data: ["title": .string("queued \(round)")]),
                owner: "u1", ownerKnown: true)
            let done = expectation(description: "the pushes end in round \(round)")
            Task {
                await starter.value
                for j in joiners { await j.value }
                done.fulfill()
            }
            await fulfillment(of: [done], timeout: 5)
        }
        let sent = world.appliedWrites.filter { $0.title.hasPrefix("queued") }.count
        let left = await engine.mutations.pending().map { "\($0.change.data?["title"] ?? .null)" }
        XCTAssertEqual(sent, 20, "still queued: \(left); applied: \(world.appliedWrites.map(\.title))")
    }

    /// Same user, org A to org B: the identity save waits. A push then must
    /// not send org A's write (it would reach org B).
    func testAPushWhileTheIdentityIsSavedSendsNoWriteOfThePreviousTenant() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)
        await server.primePush([503])
        _ = try await engine.insert("Note", ["title": .string("for org a")])

        persistence.identity.arm()
        world.requestSwitch("org-b")
        let reset = Task { await engine.notifySessionChanged() }
        let reached = await until { persistence.identity.reached }
        XCTAssertTrue(reached)
        await engine.push()
        persistence.identity.release()
        await reset.value
        try await Task.sleep(nanoseconds: 200_000_000)

        XCTAssertFalse(world.appliedWrites.contains { $0.title == "for org a" },
                       "a write made for org A must not reach org B")
    }

    /// A batch taken while the tenant reset runs is read again when the
    /// reset ends, so the wiped writes in it are not sent.
    func testAPushBatchTakenDuringTheResetIsNotSentAfterTheReset() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)
        await server.primePush([503])
        _ = try await engine.insert("Note", ["title": .string("a0")])
        // Many queued org A writes: the push checks them one by one.
        for i in 1..<400 {
            await engine.mutations.add(
                ClientChange(entity: "Note", row_id: "r\(i)", kind: .insert,
                             data: ["title": .string("a\(i)")]),
                owner: "u1", ownerKnown: true)
        }

        persistence.clear.arm()
        world.requestSwitch("org-b")
        let reset = Task { await engine.notifySessionChanged() }
        _ = await until { persistence.clear.reached }
        let push = Task { await engine.push() }
        await Task.yield()
        persistence.clear.release()
        await push.value
        await reset.value
        try await Task.sleep(nanoseconds: 200_000_000)

        let leaked = world.appliedWrites.filter { $0.title.hasPrefix("a") }
        XCTAssertEqual(leaked.count, 0, "org A writes sent after the reset: \(leaked.count)")
    }

    /// A second change (org B to org C) is reported while the org B reset
    /// runs, and its read waits. The end of the org B reset must not send
    /// the org B write: the server is on org C already.
    func testWritesStayHeldWhileANewerChangeWaitsForItsAnswer() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)

        persistence.clear.arm()
        world.requestSwitch("org-b")
        let first = Task { await engine.notifySessionChanged() }
        _ = await until { persistence.clear.reached }
        // A write for org B while the reset runs.
        let write = Task { _ = try await engine.insert("Note", ["title": .string("for org b")]) }
        _ = await until { await self.queued(engine, "for org b") }
        // The switch to org C: its answer waits.
        world.meAnswer.arm()
        world.requestSwitch("org-c")
        let second = Task { await engine.notifySessionChanged() }
        _ = await until { world.meAnswer.reached }
        persistence.clear.release()
        await first.value
        try await Task.sleep(nanoseconds: 300_000_000)

        XCTAssertFalse(world.appliedWrites.contains { $0.title == "for org b" },
                       "an org B write must not reach org C")
        world.meAnswer.release()
        await second.value
        let outcome = await Result { try await write.value }
        if case .failure(let e) = outcome {
            XCTAssertEqual((e as? MutationRejectedError)?.code, "DISCARDED")
        } else {
            XCTFail("the org C change drops the org B write")
        }
    }

    /// A write made while a tenant change is decided, before the new
    /// session is shown, is dropped by that change. Its caller gets
    /// `DISCARDED`, not a queued result.
    func testAWriteTheTenantChangeDropsIsNotReportedAsQueued() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)

        persistence.identity.arm()
        world.requestSwitch("org-b")
        let reset = Task { await engine.notifySessionChanged() }
        _ = await until { persistence.identity.reached }
        let shown = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(shown, "org-a")
        let write = Task { _ = try await engine.insert("Note", ["title": .string("made under a")]) }
        _ = await until { await self.queued(engine, "made under a") }
        persistence.identity.release()
        await reset.value

        let outcome = await Result { try await write.value }
        switch outcome {
        case .success:
            XCTFail("the insert reported the write as queued, and the change dropped it")
        case .failure(let e):
            XCTAssertEqual((e as? MutationRejectedError)?.code, "DISCARDED")
        }
        XCTAssertFalse(world.appliedWrites.contains { $0.title == "made under a" })
    }

    /// The push that follows a tenant reset is automatic: it does not run
    /// after `stop()`.
    func testThePushAfterATenantResetDoesNotRunAfterStop() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)
        await engine.start()

        persistence.clear.arm()
        world.requestSwitch("org-b")
        let reset = Task { await engine.notifySessionChanged() }
        _ = await until { persistence.clear.reached }
        let write = Task { _ = try await engine.insert("Note", ["title": .string("for org b")]) }
        _ = await until { await self.queued(engine, "for org b") }
        try await Task.sleep(nanoseconds: 50_000_000)
        await engine.stop()
        let pushesAtStop = world.pushCount
        let requestsAtStop = await server.pushCount()
        persistence.clear.release()
        await reset.value
        try await Task.sleep(nanoseconds: 300_000_000)

        let requests = await server.pushCount()
        XCTAssertEqual(world.pushCount, pushesAtStop)
        XCTAssertEqual(requests, requestsAtStop, "a push ran after stop()")
        write.cancel()
    }
}

private extension Result where Success == Void, Failure == Error {
    init(_ body: () async throws -> Void) async {
        do { try await body(); self = .success(()) } catch { self = .failure(error) }
    }
}
