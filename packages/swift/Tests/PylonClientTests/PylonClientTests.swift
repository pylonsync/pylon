import XCTest
@testable import PylonClient

final class PylonClientTests: XCTestCase {
    func makeClient(transport: MockTransport, storage: PylonStorage = MemoryStorage()) -> PylonClient {
        let cfg = PylonClientConfig(baseURL: URL(string: "http://localhost:4321")!)
        return PylonClient(config: cfg, storage: storage, transport: transport)
    }

    // NOTE: every session-issuing route on the server returns the key
    // `token` (crates/router/src/routes/auth.rs) — these mocks mirror the
    // REAL wire shape. An earlier version of this test mocked
    // `session_token`, which encoded a decode bug instead of catching it.
    func testMagicCodeFlowStoresToken() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            // The routes are /api/auth/magic/send and /api/auth/magic/verify.
            // POST /api/auth/session is the dev-only session mint, and
            // /api/auth/verify does not exist.
            if req.url?.path == "/api/auth/magic/send" { return (200, Data("{\"sent\":true}".utf8)) }
            if req.url?.path == "/api/auth/magic/verify" {
                let body: [String: Any] = ["token": "tok_abc", "user_id": "u1", "expires_at": 1785864905]
                return try jsonResponse(body)
            }
            XCTFail("Unexpected path: \(req.url?.path ?? "")")
            return (404, Data())
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        try await client.startMagicCode(email: "alice@example.com")
        let resp = try await client.verifyMagicCode(email: "alice@example.com", code: "123456")
        XCTAssertEqual(resp.token, "tok_abc")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_abc")
    }

    func testAppleAndGoogleSignInUseTheNativeRoutes() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            let body = try JSONSerialization.jsonObject(with: req.httpBody ?? Data()) as? [String: Any]
            switch req.url?.path {
            case "/api/auth/native/apple":
                XCTAssertEqual(body?["id_token"] as? String, "apple-jwt")
                XCTAssertEqual(body?["name"] as? String, "Jane Doe")
                return try jsonResponse(["token": "tok_apple", "user_id": "u1"])
            case "/api/auth/native/google":
                XCTAssertEqual(body?["id_token"] as? String, "google-jwt")
                return try jsonResponse(["token": "tok_google", "user_id": "u1"])
            default:
                XCTFail("Unexpected path: \(req.url?.path ?? "")")
                return (404, Data())
            }
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        _ = try await client.signInWithApple(idToken: "apple-jwt", name: "Jane Doe")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_apple")
        _ = try await client.signInWithGoogle(idToken: "google-jwt")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_google")
    }

    func testExchangeSessionPostsAnRFC8693Form() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            XCTAssertEqual(req.url?.path, "/oidc/token")
            XCTAssertEqual(req.value(forHTTPHeaderField: "Content-Type"), "application/x-www-form-urlencoded")
            XCTAssertNil(req.value(forHTTPHeaderField: "Authorization"), "the session goes in the form, not a header")
            let form = String(data: req.httpBody ?? Data(), encoding: .utf8) ?? ""
            XCTAssertTrue(form.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange"), form)
            XCTAssertTrue(form.contains("client_id=agents"), form)
            XCTAssertTrue(form.contains("subject_token=tok_idp"), form)
            return try jsonResponse(["id_token": "jwt", "access_token": "at", "expires_in": 3600])
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        await client.setSession(token: "tok_idp")
        let exchanged = try await client.exchangeSession(forClient: "agents")
        XCTAssertEqual(exchanged.id_token, "jwt")
        XCTAssertEqual(exchanged.access_token, "at")
    }

    func testFederatedSignInStoresTheAppSession() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            XCTAssertEqual(req.url?.path, "/api/auth/federated/stack0")
            let body = try JSONSerialization.jsonObject(with: req.httpBody ?? Data()) as? [String: Any]
            XCTAssertEqual(body?["id_token"] as? String, "jwt")
            XCTAssertEqual(body?["access_token"] as? String, "at")
            return try jsonResponse(["token": "tok_app", "user_id": "u1"])
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        _ = try await client.signInFederated(provider: "stack0", idToken: "jwt", accessToken: "at")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_app")
    }

    func testLogoutRevokesTheSessionAndForgetsTheToken() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            // The server's sign-out route. /api/auth/logout does not exist.
            if req.url?.path == "/api/auth/session", req.httpMethod == "DELETE" {
                XCTAssertEqual(req.value(forHTTPHeaderField: "Authorization"), "Bearer tok_abc")
                return try jsonResponse(["revoked": true])
            }
            XCTFail("Unexpected request: \(req.httpMethod ?? "") \(req.url?.path ?? "")")
            return (404, Data())
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        await client.setSession(token: "tok_abc")
        try await client.logout()
        XCTAssertNil(storage.get(StorageKeys.token()))
    }

    func testGuestSignInStoresTokenAndRefreshReplacesIt() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            if req.url?.path == "/api/auth/guest", req.httpMethod == "POST" {
                let body: [String: Any] = ["token": "tok_guest", "user_id": "guest_1", "guest": true]
                return try jsonResponse(body)
            }
            if req.url?.path == "/api/auth/refresh", req.httpMethod == "POST" {
                XCTAssertEqual(req.value(forHTTPHeaderField: "Authorization"), "Bearer tok_guest")
                let body: [String: Any] = ["token": "tok_next", "user_id": "guest_1", "expires_at": 1785864905]
                return try jsonResponse(body)
            }
            XCTFail("Unexpected path: \(req.url?.path ?? "")")
            return (404, Data())
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        let guest = try await client.signInAsGuest()
        XCTAssertEqual(guest.guest, true)
        XCTAssertEqual(guest.user_id, "guest_1")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_guest")
        let next = try await client.refreshSession()
        XCTAssertEqual(next.token, "tok_next")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_next")
    }

    func testPasswordLoginHitsLoginRouteAndStoresToken() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            // The route is /api/auth/password/login — NOT /api/auth/password,
            // which the server 404s.
            if req.url?.path == "/api/auth/password/login", req.httpMethod == "POST" {
                let body: [String: Any] = ["token": "tok_pw", "user_id": "u2", "expires_at": 1785864905]
                return try jsonResponse(body)
            }
            XCTFail("Unexpected path: \(req.url?.path ?? "")")
            return (404, Data())
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        let resp = try await client.signInWithPassword(email: "a@b.c", password: "hunter2hunter2")
        XCTAssertEqual(resp.token, "tok_pw")
        XCTAssertEqual(resp.user_id, "u2")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_pw")
    }

    func testPasswordRegisterHitsRegisterRouteAndStoresToken() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            if req.url?.path == "/api/auth/password/register", req.httpMethod == "POST" {
                // Real register responses also carry extra keys the client
                // must tolerate (dev_code, verification_email_sent).
                let body: [String: Any] = [
                    "token": "tok_new", "user_id": "u3", "expires_at": 1785864905,
                    "dev_code": "411527", "verification_email_sent": true,
                ]
                return try jsonResponse(body)
            }
            XCTFail("Unexpected path: \(req.url?.path ?? "")")
            return (404, Data())
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        let resp = try await client.registerWithPassword(email: "new@b.c", password: "hunter2hunter2")
        XCTAssertEqual(resp.token, "tok_new")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_new")
    }

    func testLimitedSignUpThrowsSignupCodeSentThenRegistersWithTheCode() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            let body = String(data: req.httpBody ?? Data(), encoding: .utf8) ?? ""
            if body.contains("\"code\"") {
                return try jsonResponse(["token": "tok_new", "user_id": "u3"])
            }
            return try jsonResponse([
                "code_required": true, "email": "new@b.c", "codeLength": 6, "dev_code": "123456",
            ])
        }
        let storage = MemoryStorage()
        let client = makeClient(transport: transport, storage: storage)
        do {
            _ = try await client.registerWithPassword(email: "new@b.c", password: "hunter2hunter2")
            XCTFail("expected SignupCodeSent")
        } catch let sent as SignupCodeSent {
            XCTAssertEqual(sent.email, "new@b.c")
            XCTAssertEqual(sent.codeLength, 6)
            XCTAssertEqual(sent.devCode, "123456")
        }
        XCTAssertNil(storage.get(StorageKeys.token()))
        let resp = try await client.registerWithPassword(email: "new@b.c", password: "hunter2hunter2", code: "123456")
        XCTAssertEqual(resp.token, "tok_new")
        XCTAssertEqual(storage.get(StorageKeys.token()), "tok_new")
    }

    func testSyncPullPassesSnapshotAfterVerbatim() async throws {
        // The server issues snapshot_after ALREADY URL-encoded (opaque
        // cursor). Re-encoding it double-encodes → the server's parse fails →
        // it restarts the snapshot at page 1 → infinite pull loop. This test
        // pins the verbatim pass-through.
        let opaque = "%7B%22e%22%3A%22Todo%22%2C%22a%22%3A%22t9%22%2C%22s%22%3A42%7D"
        let transport = MockTransport()
        transport.setHandler { req in
            let body: [String: Any] = [
                "changes": [], "cursor": ["last_seq": 42],
                "has_more": false, "snapshot_after": NSNull(),
            ]
            return try jsonResponse(body)
        }
        let client = makeClient(transport: transport)
        _ = try await client.syncPull(since: 0, snapshotAfter: opaque)
        let sent = transport.lastRequest()?.url?.absoluteString ?? ""
        XCTAssertTrue(
            sent.contains("snapshot_after=\(opaque)"),
            "cursor must be appended verbatim, got: \(sent)"
        )
        XCTAssertFalse(sent.contains("%257B"), "double-encoded cursor detected")
    }

    func testAuthHeaderSentAfterSetSession() async throws {
        let transport = MockTransport()
        transport.setHandler { _ in
            let body: [String: Any] = [
                "user_id": "u1", "tenant_id": NSNull(), "is_admin": false, "roles": []
            ]
            return try jsonResponse(body)
        }
        let client = makeClient(transport: transport)
        await client.setSession(token: "tok_xyz")
        _ = try await client.me()
        XCTAssertEqual(transport.lastRequest()?.value(forHTTPHeaderField: "Authorization"), "Bearer tok_xyz")
    }

    func testEntityCRUDRoundTrip() async throws {
        struct Todo: Codable, Equatable {
            let id: String
            let title: String
            let done: Bool
        }
        let transport = MockTransport()
        transport.setHandler { req in
            switch (req.httpMethod, req.url?.path) {
            case ("GET", "/api/entities/Todo"):
                // Real servers wrap lists in {count, data, limit, offset}.
                return try jsonResponse([
                    "count": 1,
                    "data": [["id": "t1", "title": "ship swift sdk", "done": false]],
                    "limit": NSNull(),
                    "offset": 0,
                ] as [String: Any])
            case ("POST", "/api/entities/Todo"):
                return try jsonResponse(["id": "t2", "title": "review", "done": false])
            case ("DELETE", "/api/entities/Todo/t2"):
                return (200, Data("{}".utf8))
            default:
                XCTFail("Unexpected: \(req.httpMethod ?? "?") \(req.url?.path ?? "?")")
                return (404, Data())
            }
        }
        let client = makeClient(transport: transport)
        let list: [Todo] = try await client.list("Todo")
        XCTAssertEqual(list.first?.title, "ship swift sdk")

        struct NewTodo: Encodable { let title: String; let done: Bool }
        let created: Todo = try await client.create("Todo", NewTodo(title: "review", done: false))
        XCTAssertEqual(created.id, "t2")

        try await client.delete("Todo", id: "t2")
    }

    func testHttpErrorSurfacedWithCodeAndMessage() async throws {
        let transport = MockTransport()
        transport.setHandler { _ in
            let body: [String: Any] = ["code": "RATE_LIMITED", "message": "slow down"]
            return try jsonResponse(body, status: 429)
        }
        let client = makeClient(transport: transport)
        do {
            let _: ResolvedSession = try await client.me()
            XCTFail("Expected throw")
        } catch let error as PylonError {
            XCTAssertEqual(error.httpStatus, 429)
            XCTAssertEqual(error.code, "RATE_LIMITED")
        }
    }

    func testFileUploadIsMultipart() async throws {
        let transport = MockTransport()
        transport.setHandler { req in
            let ct = req.value(forHTTPHeaderField: "Content-Type") ?? ""
            XCTAssertTrue(ct.starts(with: "multipart/form-data; boundary=pylon-"))
            return try jsonResponse(["id": "file_xyz", "url": "/api/files/file_xyz", "size": 5])
        }
        let client = makeClient(transport: transport)
        let resp = try await client.uploadFile(data: Data("hello".utf8), filename: "x.txt", contentType: "text/plain")
        XCTAssertEqual(resp.id, "file_xyz")
    }

    func testStorageKeysRespectAppName() {
        XCTAssertEqual(StorageKeys.token(), "pylon_token")
        XCTAssertEqual(StorageKeys.token(appName: "myapp"), "pylon:myapp:token")
    }

    func testJSONValueRoundTrip() throws {
        let original: JSONValue = [
            "id": "u1",
            "active": true,
            "score": 3.14,
            "tags": ["red", "green"],
            "meta": ["count": 42]
        ]
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let data = try encoder.encode(original)
        let decoded = try JSONDecoder().decode(JSONValue.self, from: data)
        XCTAssertEqual(decoded["id"].stringValue, "u1")
        XCTAssertEqual(decoded["active"].boolValue, true)
        XCTAssertEqual(decoded["score"].doubleValue, 3.14)
        XCTAssertEqual(decoded["tags"][0].stringValue, "red")
        XCTAssertEqual(decoded["meta"]["count"].intValue, 42)
    }
}
