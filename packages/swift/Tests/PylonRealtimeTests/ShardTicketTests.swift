import XCTest

@testable import PylonRealtime

/// A transfer's ticket that expired before the client got through.
final class ShardTicketTests: XCTestCase {
    struct Nothing: Codable, Sendable {}

    /// A ticket shaped like the server's, expiring at `exp` (Unix seconds).
    static func ticket(exp: Double) -> String {
        let json = try! JSONSerialization.data(withJSONObject: ["shard": "east", "sid": "p1", "exp": exp])
        let payload = json.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        return "v1.\(payload).sig"
    }

    /// A transfer frame (kind 4, JSON) to `shard` with `ticket`.
    static func transfer(to shard: String, ticket: String) -> Data {
        var d = Data([4, 0])
        d.append(contentsOf: [UInt8](repeating: 0, count: 16))
        d.append(try! JSONSerialization.data(withJSONObject: ["shard": shard, "ticket": ticket]))
        return d
    }

    func testARefusedTicketStopsOnlyWhenRetryingCannotHelp() {
        typealias C = ShardClient<Nothing, Nothing>
        let refused = "unauthorized: shard ticket signature does not verify"
        // A fixed ticket, or a transfer's: the same credentials fail again.
        XCTAssertTrue(
            C.refusedForGood(closeCode: 1008, reason: refused, hasTicketProvider: false, hasTransferTicket: false))
        XCTAssertTrue(
            C.refusedForGood(closeCode: 1008, reason: refused, hasTicketProvider: true, hasTransferTicket: true))
        // A provider gives a new ticket.
        XCTAssertFalse(
            C.refusedForGood(closeCode: 1008, reason: refused, hasTicketProvider: true, hasTransferTicket: false))
        // A shard not found yet, or any other close, is worth retrying.
        XCTAssertFalse(
            C.refusedForGood(
                closeCode: 1008, reason: "shard \"zone\" not found", hasTicketProvider: false,
                hasTransferTicket: false))
        XCTAssertFalse(
            C.refusedForGood(closeCode: 1013, reason: "client too slow", hasTicketProvider: false, hasTransferTicket: false))
    }

    func testTicketExpiredReadsExp() {
        let now = Date(timeIntervalSince1970: 1_000_000_000)
        XCTAssertFalse(ShardClient<Nothing, Nothing>.ticketExpired(Self.ticket(exp: 1_000_000_600), now: now))
        XCTAssertTrue(ShardClient<Nothing, Nothing>.ticketExpired(Self.ticket(exp: 999_999_999), now: now))
        XCTAssertTrue(ShardClient<Nothing, Nothing>.ticketExpired(Self.ticket(exp: 1_000_000_002), now: now))
        XCTAssertFalse(ShardClient<Nothing, Nothing>.ticketExpired("not-a-ticket", now: now))
    }

    func testAnExpiredTransferTicketGivesWayToTheProvider() async {
        let client = ShardClient<Nothing, Nothing>(
            shardId: "west",
            config: ShardClientConfig(
                baseURL: URL(string: "http://h")!, subscriberId: "p1",
                ticketProvider: { shard in "own-\(shard)" }))
        let stale = Self.ticket(exp: Date().timeIntervalSince1970 - 60)
        await client.handleFrame(Self.transfer(to: "east", ticket: stale))
        let next = await client.nextTicket()
        XCTAssertEqual(next, "own-east")
    }

    func testAnExpiredTransferTicketForAnotherShardWithAFixedTicketStops() async {
        let client = ShardClient<Nothing, Nothing>(
            shardId: "west",
            config: ShardClientConfig(baseURL: URL(string: "http://h")!, subscriberId: "p1", ticket: "for-west"))
        let stale = Self.ticket(exp: Date().timeIntervalSince1970 - 60)
        await client.handleFrame(Self.transfer(to: "east", ticket: stale))
        let next = await client.nextTicket()
        XCTAssertNil(next)
        let left = await client.transferTicket
        XCTAssertNil(left)
    }

    /// The failures a client reports when the ticket of its move to another
    /// shard has expired.
    private func failuresAfterAnExpiredMove(token: String?, ticket: String?) async -> [String] {
        let client = ShardClient<Nothing, Nothing>(
            shardId: "west",
            config: ShardClientConfig(
                baseURL: URL(string: "http://h")!, subscriberId: "p1", token: token, ticket: ticket))
        let states = await client.connectionStates()
        let stale = Self.ticket(exp: Date().timeIntervalSince1970 - 60)
        await client.handleFrame(Self.transfer(to: "east", ticket: stale))
        let next = await client.nextTicket()
        XCTAssertNil(next)
        await client.close()
        var failures: [String] = []
        for await case .failed(let reason) in states { failures.append(reason) }
        return failures
    }

    func testAnExpiredTransferTicketStopsOnlyAClientWithAFixedTicket() async {
        let session = await failuresAfterAnExpiredMove(token: "tok", ticket: nil)
        XCTAssertEqual(session, [])
        let fixed = await failuresAfterAnExpiredMove(token: nil, ticket: "for-west")
        XCTAssertEqual(
            fixed,
            ["the ticket for shard east expired before the client reconnected; set ticketProvider to get new ones"])
    }

    func testTheSameShardOnAnotherMachineUsesTheFixedTicketOnceItsOwnExpires() async {
        let client = ShardClient<Nothing, Nothing>(
            shardId: "west",
            config: ShardClientConfig(baseURL: URL(string: "http://h")!, subscriberId: "p1", ticket: "for-west"))
        let fresh = Self.ticket(exp: Date().timeIntervalSince1970 + 600)
        await client.handleFrame(Self.transfer(to: "west", ticket: fresh))
        var next = await client.nextTicket()
        XCTAssertEqual(next, fresh)
        let stale = Self.ticket(exp: Date().timeIntervalSince1970 - 60)
        await client.handleFrame(Self.transfer(to: "west", ticket: stale))
        next = await client.nextTicket()
        XCTAssertEqual(next, "for-west")
    }
}
