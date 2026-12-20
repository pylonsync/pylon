import Foundation

// ---------------------------------------------------------------------------
// Sync wire types
//
// Mirrors the Rust router shape (snake_case JSON). Decoded and encoded
// with the framework-default JSONDecoder/JSONEncoder (no key strategy)
// so the field names below need to match the wire exactly.
// ---------------------------------------------------------------------------

/// Server-emitted change event delivered over `/api/sync/pull` and the
/// real-time WebSocket stream.
public struct ChangeEvent: Sendable, Codable, Hashable {
    public var seq: Int64
    public var entity: String
    public var row_id: String
    public var kind: ChangeKind
    public var data: [String: JSONValue]?
    public var timestamp: String

    public init(
        seq: Int64,
        entity: String,
        row_id: String,
        kind: ChangeKind,
        data: [String: JSONValue]? = nil,
        timestamp: String = ""
    ) {
        self.seq = seq
        self.entity = entity
        self.row_id = row_id
        self.kind = kind
        self.data = data
        self.timestamp = timestamp
    }
}

public enum ChangeKind: String, Sendable, Codable, Hashable {
    case insert
    case update
    case delete
}

/// Cursor position for the sync pull stream.
public struct SyncCursor: Sendable, Codable, Hashable {
    public var last_seq: Int64

    public init(last_seq: Int64 = 0) {
        self.last_seq = last_seq
    }
}

/// `GET /api/sync/pull?since={seq}` response shape.
public struct PullResponse: Sendable, Codable {
    public var changes: [ChangeEvent]
    public var cursor: SyncCursor
    public var has_more: Bool
    /// Opaque continuation token for a cold (since=0) snapshot that the
    /// server paginated. While present, the engine must keep fetching with
    /// `?snapshot_after=<token>` so a fresh client gets a CONSISTENT full
    /// snapshot rather than a partial prefix. Absent on delta pulls and on
    /// the final snapshot page.
    public var snapshot_after: String?
    /// True for pages of current rows, including rows at sequence zero.
    public var snapshot: Bool?
}

/// Outgoing mutation in `POST /api/sync/push`.
public struct ClientChange: Sendable, Codable, Hashable {
    public var entity: String
    public var row_id: String
    public var kind: ChangeKind
    public var data: [String: JSONValue]?
    /// Client-minted idempotency key. Server tracks recently-seen op_ids
    /// and returns a no-op success for replays.
    public var op_id: String?

    public init(
        entity: String,
        row_id: String,
        kind: ChangeKind,
        data: [String: JSONValue]? = nil,
        op_id: String? = nil
    ) {
        self.entity = entity
        self.row_id = row_id
        self.kind = kind
        self.data = data
        self.op_id = op_id
    }
}

public struct PushRequest: Sendable, Codable {
    public var changes: [ClientChange]
    public var client_id: String
    /// The session the writes were checked against. The server refuses the
    /// whole batch with `409 SESSION_CHANGED` when the request's session is
    /// another one. `nil`: no check.
    public var expect: SessionExpect?

    public init(changes: [ClientChange], client_id: String, expect: SessionExpect? = nil) {
        self.changes = changes
        self.client_id = client_id
        self.expect = expect
    }
}

/// The user and tenant a client expects a request to act as. Parity with
/// the server's `pylon_sync::SessionExpect`.
public struct SessionExpect: Sendable, Codable, Hashable {
    /// `nil`: no user signed in.
    public var user_id: String?
    /// `nil`: no tenant selected.
    public var tenant_id: String?

    public init(user_id: String?, tenant_id: String?) {
        self.user_id = user_id
        self.tenant_id = tenant_id
    }

    // Both keys are always sent: `null` names "no user" / "no tenant".
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(user_id, forKey: .user_id)
        try c.encode(tenant_id, forKey: .tenant_id)
    }
}

/// The error code the server answers with (status 409) when a request's
/// `expect` names another session than the request's.
public let sessionChangedCode = "SESSION_CHANGED"

/// A per-op push error. The server emits this as an OBJECT `{code, message}`
/// (current) — older builds used a bare string. Decode BOTH: with a plain
/// `String?`, the object form throws while decoding the whole `PushResponse`,
/// which the engine then misreads as a TRANSIENT failure → rejected mutations
/// retry forever and optimistic rollback never runs (the TS client handles
/// both shapes; this MUST match).
public struct PushOpError: Sendable, Codable {
    public var code: String?
    public var message: String

    public init(code: String? = nil, message: String) {
        self.code = code
        self.message = message
    }

    public init(from decoder: Decoder) throws {
        if let s = try? decoder.singleValueContainer().decode(String.self) {
            self.code = nil
            self.message = s
            return
        }
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.code = try c.decodeIfPresent(String.self, forKey: .code)
        self.message = (try? c.decode(String.self, forKey: .message)) ?? "rejected"
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encodeIfPresent(code, forKey: .code)
        try c.encode(message, forKey: .message)
    }

    enum CodingKeys: String, CodingKey { case code, message }
}

/// Per-op result in a push response (servers ≥ 0.3.188). The engine maps
/// these by `op_id` so a partial batch failure (op 1 applied, op 2 rejected,
/// op 3 applied) lands on the right mutations — positional mapping
/// misaligns. Falls back to the legacy `applied`/`errors` shape when absent.
public struct PushOpResult: Sendable, Codable {
    public var op_id: String?
    /// "applied" | "replayed" | "deduped" (success) | "pending" (retry) |
    /// "error" (failure).
    public var status: String?
    public var seq: Int64?
    public var error: PushOpError?
}

public struct PushResponse: Sendable, Codable {
    public var applied: Int
    public var errors: [String]
    public var cursor: SyncCursor
    /// Per-op results keyed by op_id (servers ≥ 0.3.188). Optional for
    /// backward compatibility with the legacy positional format.
    public var results: [PushOpResult]?
    /// Highest seq the server applied for this push. When it's ahead of the
    /// local cursor, the engine fires a catch-up pull to fetch server-side
    /// defaults / linked-row side effects without waiting for the WS
    /// rebroadcast.
    public var max_applied_seq: Int64?
}

// ---------------------------------------------------------------------------
// Auth wire types
// ---------------------------------------------------------------------------

/// `/api/auth/me` response. `userId == nil` means anonymous.
public struct ResolvedSession: Sendable, Codable, Hashable {
    public var userId: String?
    public var tenantId: String?
    public var isAdmin: Bool
    public var roles: [String]
    /// Provider profile picture (OAuth `picture` claim). `nil` for
    /// password/magic-link users and on servers older than 0.4.2.
    public var avatarUrl: String?

    public init(
        userId: String? = nil,
        tenantId: String? = nil,
        isAdmin: Bool = false,
        roles: [String] = [],
        avatarUrl: String? = nil
    ) {
        self.userId = userId
        self.tenantId = tenantId
        self.isAdmin = isAdmin
        self.roles = roles
        self.avatarUrl = avatarUrl
    }

    private enum CodingKeys: String, CodingKey {
        case userId = "user_id"
        case tenantId = "tenant_id"
        case isAdmin = "is_admin"
        case roles
        case avatarUrl = "avatar_url"
    }
}

/// Entity list responses arrive as `{count, data, limit, offset}` from the
/// server; decode that envelope, tolerating a bare array for back-compat.
public struct ListEnvelope<T: Decodable>: Decodable {
    public var rows: [T]

    private struct Keyed: Decodable {
        let data: [T]
    }

    public init(from decoder: Decoder) throws {
        if let single = try? decoder.singleValueContainer(),
           let bare = try? single.decode([T].self) {
            rows = bare
            return
        }
        rows = try Keyed(from: decoder).data
    }
}

/// Session issued by any auth exchange (`/api/auth/guest`,
/// `/api/auth/magic/verify`, `/api/auth/password/*`, `/api/auth/refresh`,
/// OAuth). The server's key is `token` on every session-issuing route.
public struct SessionResponse: Sendable, Codable {
    public var token: String
    public var user_id: String?
    public var expires_at: Double?
    /// True for a guest session (`/api/auth/guest`).
    public var guest: Bool?

    /// Historical alias — earlier SDK versions (incorrectly) modeled the
    /// server key as `session_token`.
    @available(*, deprecated, renamed: "token")
    public var session_token: String { token }
}

public struct StartMagicCodeRequest: Sendable, Codable {
    public var email: String
    public init(email: String) { self.email = email }
}

public struct VerifyMagicCodeRequest: Sendable, Codable {
    public var email: String
    public var code: String
    public init(email: String, code: String) {
        self.email = email
        self.code = code
    }
}

public struct PasswordSignInRequest: Sendable, Codable {
    public var email: String
    public var password: String
    public init(email: String, password: String) {
        self.email = email
        self.password = password
    }
}

/// Body of `POST /api/auth/password/register`. `code` is the emailed code
/// on the second request of a limited sign-up.
public struct PasswordRegisterRequest: Sendable, Codable {
    public var email: String
    public var password: String
    public var code: String?
    public init(email: String, password: String, code: String? = nil) {
        self.email = email
        self.password = password
        self.code = code
    }
}

/// Answer of `POST /api/auth/password/register`: a session, or, on an app
/// that limits sign-up, `code_required` after the server emailed a code.
struct PasswordRegisterResponse: Sendable, Decodable {
    var token: String?
    var user_id: String?
    var expires_at: Double?
    var code_required: Bool?
    var email: String?
    var codeLength: Int?
    var dev_code: String?
}

/// Thrown by `registerWithPassword` when the app limits sign-up: the server
/// emailed a code to `email` and created no account. Call
/// `registerWithPassword` again with the code.
public struct SignupCodeSent: Error, Sendable, CustomStringConvertible {
    public let email: String
    /// Digits in the emailed code.
    public let codeLength: Int
    /// The code itself, only from a dev server (`PYLON_DEV_MODE`).
    public let devCode: String?
    public var description: String {
        "We sent a code to \(email). Enter it to create the account."
    }
}

/// Body of `POST /api/auth/native/<apple|google>`.
public struct NativeIdTokenRequest: Sendable, Codable {
    public var id_token: String
    public var name: String?
    public init(id_token: String, name: String? = nil) {
        self.id_token = id_token
        self.name = name
    }
}

/// Body of `POST /api/auth/federated/<provider>`.
public struct FederatedSignInRequest: Sendable, Codable {
    public var id_token: String
    public var access_token: String?
    public init(id_token: String, access_token: String? = nil) {
        self.id_token = id_token
        self.access_token = access_token
    }
}

/// An IdP's answer to a token exchange at `/oidc/token`.
public struct TokenExchangeResponse: Sendable, Codable {
    public var id_token: String
    /// Reads the IdP's `/oidc/userinfo`. Lasts an hour.
    public var access_token: String
    public var expires_in: Int?
    public var scope: String?
    public var issued_token_type: String?
}

// ---------------------------------------------------------------------------
// Files wire types
// ---------------------------------------------------------------------------

public struct FileUploadResponse: Sendable, Codable {
    public var id: String
    public var url: String?
    public var size: Int?
}

// ---------------------------------------------------------------------------
// Hydration / SSR
// ---------------------------------------------------------------------------

/// Bundle handed from server to client to skip the initial pull.
public struct HydrationData: Sendable, Codable {
    public var entities: [String: [[String: JSONValue]]]
    public var cursor: SyncCursor?

    public init(
        entities: [String: [[String: JSONValue]]] = [:],
        cursor: SyncCursor? = nil
    ) {
        self.entities = entities
        self.cursor = cursor
    }
}
