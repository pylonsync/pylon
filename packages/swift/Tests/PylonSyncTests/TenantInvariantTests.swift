import XCTest
import PylonClient
@testable import PylonSync

/// The tenant rules of the write queue, checked as rules over many orders
/// of events, and one test per case. Parity with the TS
/// `tenant-invariants.test.ts`.
///
/// - I1: a write made while the app was shown tenant A is never applied
///   by the server under tenant B.
/// - I2: every write made under the final tenant reaches the server once.
/// - I3: a write made under another tenant stays queued, is not reported as
///   failed, and reaches the server once, under its own tenant, after a
///   switch back to it.
/// - I4: no automatic push runs after `stop()` or `enterBackground()`.
///
/// The fake server checks each push's `expect` against its own session, as
/// the real one does (409 SESSION_CHANGED). Its session moves to a
/// requested tenant when the engine reads `/api/auth/me` after
/// `notifySessionChanged`, or at once when a test moves it without telling
/// the engine (a switch from another tab or device).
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

    /// Persistence that can stop in `saveIdentity` and in `clearRows`, and
    /// keeps the stored write queue in memory (a reload reads it back).
    final class StagePersistence: SyncPersistence, @unchecked Sendable {
        let identity = Gate()
        let clear = Gate()
        private let lock = NSLock()
        private var stored: [PendingMutation] = []
        func loadAllRows() async throws -> [String: [Row]] { [:] }
        func loadCursor() async throws -> SyncCursor? { nil }
        func saveCursor(_ cursor: SyncCursor) async throws {}
        func persist(_ change: ChangeEvent) async throws {}
        func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {}
        func clearRows() async throws { await clear.wait() }
        func saveIdentity(_ userId: String?) async throws { await identity.wait() }
        func loadIdentity() async throws -> (known: Bool, userId: String?) { (false, nil) }
        func saveAll(_ mutations: [PendingMutation]) async throws {
            lock.lock(); stored = mutations; lock.unlock()
        }
        func loadAll() async throws -> [PendingMutation] {
            lock.lock(); defer { lock.unlock() }; return stored
        }
    }

    /// Persistence whose write queue save can stop at `save`.
    final class SaveGatePersistence: SyncPersistence, @unchecked Sendable {
        let save = Gate()
        func loadAllRows() async throws -> [String: [Row]] { [:] }
        func loadCursor() async throws -> SyncCursor? { nil }
        func saveCursor(_ cursor: SyncCursor) async throws {}
        func persist(_ change: ChangeEvent) async throws {}
        func persistBatch(_ changes: [ChangeEvent], cursor: SyncCursor?) async throws {}
        func clearRows() async throws {}
        func saveIdentity(_ userId: String?) async throws {}
        func loadIdentity() async throws -> (known: Bool, userId: String?) { (false, nil) }
        func saveAll(_ mutations: [PendingMutation]) async throws { await save.wait() }
        func loadAll() async throws -> [PendingMutation] { [] }
    }

    /// How an insert ended: nil while it waits.
    final class Outcome: @unchecked Sendable {
        private let lock = NSLock()
        private var result: Result<Void, Error>?
        func set(_ r: Result<Void, Error>) { lock.lock(); result = r; lock.unlock() }
        var value: Result<Void, Error>? { lock.lock(); defer { lock.unlock() }; return result }
    }

    /// The server's tenant, the switch the next session read applies, and
    /// the tenant each pushed write was applied under (by its title).
    final class World: @unchecked Sendable {
        private let lock = NSLock()
        private var tenant: String
        private var requested: String?
        private var applied: [(title: String, tenant: String)] = []
        private var pushes = 0
        private var refusals = 0
        private var refuseEvery = false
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
        /// Moves the session without telling the engine (another tab).
        func moveTo(_ to: String) { locked { tenant = to } }
        /// Refuse every push that names a session, whatever it names (a
        /// server and a session read that disagree).
        func refuseAll() { locked { refuseEvery = true } }
        /// The session check: true when the push is refused.
        func refuses(_ expect: SessionExpect?) -> Bool {
            locked {
                guard let expect else { return false }
                let refused = refuseEvery || expect.user_id != "u1" || expect.tenant_id != tenant
                if refused { refusals += 1 }
                return refused
            }
        }
        var refusedCount: Int { locked { refusals } }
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
        _ server: Server, world: World, persistence: SyncPersistence, resolve: Bool = true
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
                if let body = req.httpBody,
                   let push = try? JSONDecoder().decode(PushRequest.self, from: body),
                   world.refuses(push.expect) {
                    return (409, Data(#"{"error":{"code":"SESSION_CHANGED","message":"The session changed."}}"#.utf8))
                }
                await server.setMe(userId: "u1", tenantId: world.currentTenant())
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
        guard resolve else { return engine }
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
        /// Each write's outcome, recorded in `Made.result` when it settles.
        func insert(_ title: String) -> Outcome {
            let outcome = Outcome()
            Task {
                do {
                    _ = try await engine.insert("Note", ["title": .string(title)])
                    outcome.set(.success(()))
                } catch {
                    outcome.set(.failure(error))
                }
            }
            return outcome
        }
        var outcomes: [(Made, Outcome)] = []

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
                let outcome = insert("w1")
                _ = await until(1) { await self.queued(engine, "w1") }
                let after = await engine.currentResolvedSession().tenantId
                let one = Made(title: "w1", madeUnder: before == after ? before : nil,
                               releasedBeforeSwitch: false)
                made.append(one)
                outcomes.append((one, outcome))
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
        outcomes.append((w2, insert("w2")))
        await engine.push()
        // Pushes refused twice in a row wait out a backoff (1 s) before the
        // final tenant's writes go.
        _ = await until(3) {
            outcomes.allSatisfy { $0.1.value != nil }
                && made.filter { $0.madeUnder == after }.allSatisfy { m in
                    world.appliedWrites.contains { $0.title == m.title }
                }
        }

        let finalTenant = world.currentTenant()
        // I1 and I2, before any switch back.
        for m in made {
            let hits = world.appliedWrites.filter { $0.title == m.title }
            if let under = m.madeUnder {
                for h in hits where h.tenant != under {
                    broken.append("\(label): I1 \(m.title) made under \(under) applied under \(h.tenant)")
                }
            }
            if m.madeUnder == finalTenant, hits.count != 1 {
                broken.append("\(label): I2 \(m.title) made under \(finalTenant) applied \(hits.count) times")
            }
        }
        // I3: switch back to each other tenant a write was made under; its
        // writes go then, once, under that tenant.
        let others = Set(made.compactMap(\.madeUnder)).subtracting([finalTenant]).sorted()
        for tenant in others {
            world.requestSwitch(tenant)
            await engine.notifySessionChanged()
            await engine.push()
            _ = await until(2) {
                made.filter { $0.madeUnder == tenant }.allSatisfy { m in
                    world.appliedWrites.contains { $0.title == m.title }
                }
            }
        }
        _ = await until(1) { outcomes.allSatisfy { $0.1.value != nil } }
        for (m, outcome) in outcomes { m.result = outcome.value }
        await engine.stop()

        let applied = world.appliedWrites
        for m in made {
            let hits = applied.filter { $0.title == m.title }
            if let under = m.madeUnder {
                for h in hits where h.tenant != under {
                    broken.append("\(label): I1 \(m.title) made under \(under) applied under \(h.tenant)")
                }
                if hits.count != 1 {
                    broken.append("\(label): I3 \(m.title) made under \(under) applied \(hits.count) times")
                }
            }
            switch m.result {
            case .failure(let e)?:
                broken.append("\(label): I3 \(m.title) failed with \(e)")
            case nil where !m.releasedBeforeSwitch:
                broken.append("\(label): I3 \(m.title) never settled")
            default:
                break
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

    /// Pushes until every write titled `titles` reached the server, or 2 s.
    private func sendAll(_ engine: SyncEngine, _ world: World, _ titles: [String]) async {
        await engine.push()
        _ = await until(2) { titles.allSatisfy { t in world.appliedWrites.contains { $0.title == t } } }
    }

    /// Same user, org A to org B: the identity save waits. A push then must
    /// not send org A's write to org B. It is held and goes after a switch
    /// back to org A.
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
        world.requestSwitch("org-a")
        await engine.notifySessionChanged()
        await sendAll(engine, world, ["for org a"])
        await engine.stop()
        XCTAssertEqual(world.appliedWrites.map(\.tenant), ["org-a"])
    }

    /// A batch taken while the tenant reset runs is checked against the
    /// session it was taken in. None of org A's writes reach org B; all of
    /// them go once after a switch back.
    func testAPushBatchTakenDuringTheResetIsNotSentAfterTheReset() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)
        await server.primePush([503])
        _ = try await engine.insert("Note", ["title": .string("a0")])
        // Many queued org A writes.
        for i in 1..<400 {
            await engine.mutations.add(
                ClientChange(entity: "Note", row_id: "r\(i)", kind: .insert,
                             data: ["title": .string("a\(i)")]),
                owner: "u1", ownerKnown: true, tenant: "org-a", tenantKnown: true)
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

        let leaked = world.appliedWrites.filter { $0.tenant != "org-a" }
        XCTAssertEqual(leaked.count, 0, "org A writes sent to another org: \(leaked.count)")
        world.requestSwitch("org-a")
        await engine.notifySessionChanged()
        await sendAll(engine, world, (0..<400).map { "a\($0)" })
        await engine.stop()
        XCTAssertEqual(world.appliedWrites.count, 400)
        XCTAssertEqual(Set(world.appliedWrites.map(\.title)).count, 400)
    }

    /// A second change (org B to org C) is reported while the org B reset
    /// runs, and its read waits. The org B write made then must not reach
    /// org C. It is held and goes after a switch back to org B.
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
        world.meAnswer.release()
        await second.value
        try await Task.sleep(nanoseconds: 100_000_000)

        XCTAssertFalse(world.appliedWrites.contains { $0.title == "for org b" && $0.tenant != "org-b" },
                       "an org B write must not reach org C")
        let outcome = await Result { try await write.value }
        if case .failure(let e) = outcome { XCTFail("the held write failed: \(e)") }
        world.requestSwitch("org-b")
        await engine.notifySessionChanged()
        await sendAll(engine, world, ["for org b"])
        await engine.stop()
        XCTAssertEqual(world.appliedWrites.filter { $0.title == "for org b" }.map(\.tenant), ["org-b"])
    }

    /// A write made while a tenant change is decided, before the new
    /// session is shown, is made in the tenant shown. Its insert returns
    /// (the write is queued), org B does not get it, and it goes after a
    /// switch back to org A.
    func testAWriteMadeWhileTheTenantChangeIsDecidedIsHeldNotDropped() async throws {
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
        if case .failure(let e) = outcome { XCTFail("the write was reported failed: \(e)") }
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertFalse(world.appliedWrites.contains { $0.title == "made under a" })
        let shownInB = await engine.store.list("Note").contains { $0["title"] == .string("made under a") }
        XCTAssertFalse(shownInB, "org B does not show the org A write")

        world.requestSwitch("org-a")
        await engine.notifySessionChanged()
        let shownInA = await engine.store.list("Note").contains { $0["title"] == .string("made under a") }
        XCTAssertTrue(shownInA, "org A shows it again")
        await sendAll(engine, world, ["made under a"])
        await engine.stop()
        XCTAssertEqual(world.appliedWrites.map(\.tenant), ["org-a"])
    }

    /// Another tab or device switches the session to org B and no change
    /// reaches this engine. The server refuses the org A write
    /// (`SESSION_CHANGED`); the engine reads the session and holds it.
    func testAWriteMadeBeforeAnUnreportedSwitchIsRefusedAndHeld() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let engine = await makeEngine(server, world: world, persistence: StagePersistence())
        await server.primePush([503])
        _ = try await engine.insert("Note", ["title": .string("made in a")])
        world.moveTo("org-b")
        await engine.push()
        _ = await until { await engine.currentResolvedSession().tenantId == "org-b" }
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertGreaterThanOrEqual(world.refusedCount, 1)
        XCTAssertTrue(world.appliedWrites.isEmpty)
        let held = await engine.mutations.pending().count
        XCTAssertEqual(held, 1)

        _ = try await engine.insert("Note", ["title": .string("made in b")])
        await sendAll(engine, world, ["made in b"])
        world.requestSwitch("org-a")
        await engine.notifySessionChanged()
        await sendAll(engine, world, ["made in a"])
        await engine.stop()
        XCTAssertEqual(world.appliedWrites.map(\.title), ["made in b", "made in a"])
        XCTAssertEqual(world.appliedWrites.map(\.tenant), ["org-b", "org-a"])
    }

    /// A server that refuses every push is asked again with backoff: the
    /// first refusal reads the session and pushes at once; the next waits.
    func testAServerThatKeepsRefusingIsAskedAgainWithBackoff() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let engine = await makeEngine(server, world: world, persistence: StagePersistence())
        await engine.start()
        world.refuseAll()
        Task { _ = try? await engine.insert("Note", ["title": .string("x")]) }
        try await Task.sleep(nanoseconds: 600_000_000)
        await engine.stop()
        XCTAssertGreaterThanOrEqual(world.refusedCount, 2)
        XCTAssertLessThanOrEqual(world.refusedCount, 3)
        XCTAssertTrue(world.appliedWrites.isEmpty)
    }

    /// A write made while the first session answer saves the identity gets
    /// the saved owner before the tenant is known. The answer stamps it with
    /// its tenant, so it is not sent in another one.
    func testAWriteMadeWhileTheFirstAnswerSavesTheIdentityGetsItsTenant() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence, resolve: false)
        persistence.identity.arm()
        let first = Task { await engine.refreshResolvedSession() }
        _ = await until { persistence.identity.reached }
        await server.primePush([503])
        let write = Task { _ = try await engine.insert("Note", ["title": .string("early")]) }
        _ = await until { await self.queued(engine, "early") }
        persistence.identity.release()
        await first.value
        _ = try? await write.value
        let m = await engine.mutations.pending().first
        XCTAssertEqual(m?.tenantKnown, true)
        XCTAssertEqual(m?.tenant, "org-a")

        world.moveTo("org-b")
        await engine.notifySessionChanged()
        await engine.push()
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertTrue(world.appliedWrites.isEmpty, "the org A write must not reach org B")
        await engine.stop()
    }

    /// A push that ends after `stop()` starts no other push, also when a
    /// session answer during it made the held writes sendable again.
    func testAPushThatEndsAfterStopStartsNoOther() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let engine = await makeEngine(server, world: world, persistence: StagePersistence())
        await engine.start()
        await server.primePush([503])
        _ = try await engine.insert("Note", ["title": .string("for org a")])
        world.requestSwitch("org-b")
        await engine.notifySessionChanged()

        world.delayNextPush(300_000_000)
        let inFlight = Task { _ = try? await engine.insert("Note", ["title": .string("for org b")]) }
        try await Task.sleep(nanoseconds: 50_000_000)
        world.requestSwitch("org-a")
        await engine.notifySessionChanged()
        await engine.stop()
        _ = await inFlight.value
        try await Task.sleep(nanoseconds: 500_000_000)
        XCTAssertFalse(world.appliedWrites.contains { $0.title == "for org a" }, "a push ran after stop()")
    }

    /// A write that joins a push after the push took its batch returns
    /// when `stop()` skips the push that would send it. It stays queued.
    func testAWriteThatJoinsAPushReturnsWhenStopSkipsItsPush() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let engine = await makeEngine(server, world: world, persistence: StagePersistence())
        await engine.start()
        world.delayNextPush(300_000_000)
        let first = Task { _ = try? await engine.insert("Note", ["title": .string("first")]) }
        try await Task.sleep(nanoseconds: 50_000_000)
        let returned = expectation(description: "the second insert returns")
        Task {
            _ = try? await engine.insert("Note", ["title": .string("second")])
            returned.fulfill()
        }
        try await Task.sleep(nanoseconds: 50_000_000)
        await engine.stop()
        _ = await first.value
        await fulfillment(of: [returned], timeout: 2)
        let queued = await engine.mutations.pending().contains { $0.change.data?["title"] == .string("second") }
        XCTAssertTrue(queued)
        XCTAssertFalse(world.appliedWrites.contains { $0.title == "second" })
    }

    /// A write still being saved when a push ends is not reported as
    /// applied by that push: its own push gets the server's rejection.
    func testAWriteStillBeingSavedWhenAPushEndsGetsItsOwnOutcome() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = SaveGatePersistence()
        let engine = await makeEngine(server, world: world, persistence: persistence)
        await engine.start()
        await engine.enterBackground()
        await server.primePush([503])
        world.delayNextPush(200_000_000)
        let first = Task { _ = try? await engine.insert("Note", ["title": .string("first")]) }
        try await Task.sleep(nanoseconds: 50_000_000)
        persistence.save.arm()
        let outcome = Outcome()
        let second = Task {
            do {
                _ = try await engine.insert("Note", ["title": .string("second")])
                outcome.set(.success(()))
            } catch {
                outcome.set(.failure(error))
            }
        }
        _ = await until { persistence.save.reached }
        _ = await first.value
        await server.deny("Note", code: "POLICY_DENIED", message: "denied")
        persistence.save.release()
        _ = await second.value
        guard case .failure(let error)? = outcome.value else {
            return XCTFail("the second insert was reported applied")
        }
        XCTAssertTrue(error is MutationRejectedError)
        await engine.stop()
    }

    /// A push refused in the background marks the session read as owed, so
    /// the next `syncNow` reads it.
    func testARefusalInTheBackgroundMakesSyncNowReadTheSession() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let engine = await makeEngine(server, world: world, persistence: StagePersistence())
        await engine.start()
        await engine.enterBackground()
        world.moveTo("org-b")
        _ = try? await engine.insert("Note", ["title": .string("made in a")])
        _ = await engine.syncNow()
        let tenant = await engine.currentResolvedSession().tenantId
        XCTAssertEqual(tenant, "org-b")
        XCTAssertTrue(world.appliedWrites.isEmpty)
        await engine.stop()
    }

    /// After a restart in org B, an org A write read from the stored queue
    /// is held and not shown; it shows and goes after a switch back.
    func testAWriteHeldForOrgAIsNotShownAfterARestartInOrgB() async throws {
        let server = Server()
        let world = World(tenant: "org-a")
        let persistence = StagePersistence()
        let first = await makeEngine(server, world: world, persistence: persistence)
        await first.start()
        await server.primePush([503])
        _ = try await first.insert("Note", ["title": .string("draft in a")])
        await first.stop()
        world.moveTo("org-b")

        let engine = await makeEngine(server, world: world, persistence: persistence)
        await engine.start()
        try await Task.sleep(nanoseconds: 100_000_000)
        let held = await engine.mutations.pending().count
        XCTAssertEqual(held, 1)
        let shownInB = await engine.store.list("Note").contains { $0["title"] == .string("draft in a") }
        XCTAssertFalse(shownInB)
        XCTAssertTrue(world.appliedWrites.isEmpty)

        world.requestSwitch("org-a")
        await engine.notifySessionChanged()
        let shownInA = await engine.store.list("Note").contains { $0["title"] == .string("draft in a") }
        XCTAssertTrue(shownInA)
        await sendAll(engine, world, ["draft in a"])
        await engine.stop()
        XCTAssertEqual(world.appliedWrites.map(\.tenant), ["org-a"])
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
