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
    /// On the last page of a snapshot: the entities it covers. A local row
    /// of one of them that no page held is gone from the server.
    public var snapshot_entities: [String]?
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
    /// Whose writes these are. A server that resolves the request to
    /// another user answers 409 `SESSION_CHANGED` and applies nothing.
    /// `nil` leaves the check out; older servers ignore it.
    public var expected_user: ExpectedUser?

    public init(changes: [ClientChange], client_id: String, expected_user: ExpectedUser? = nil) {
        self.changes = changes
        self.client_id = client_id
        self.expected_user = expected_user
    }

    /// The user a request is meant for, sent as the id, or as JSON `null`
    /// for nobody signed in.
    public struct ExpectedUser: Sendable, Codable, Hashable {
        public var userId: String?

        public init(_ userId: String?) { self.userId = userId }

        public init(from decoder: Decoder) throws {
            let c = try decoder.singleValueContainer()
            userId = c.decodeNil() ? nil : try c.decode(String.self)
        }

        public func encode(to encoder: Encoder) throws {
            var c = encoder.singleValueContainer()
            if let userId { try c.encode(userId) } else { try c.encodeNil() }
        }
    }
}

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
    /// With "pending": a temporary server failure stopped the write. Send it
    /// again after this many milliseconds. Without it, send it again at once:
    /// another request with the same op id is still running, or the push had
    /// too many writes.
    public var retry_after_ms: Int64?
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
    /// The guest user that this session's sign-in merged into the account.
    /// `nil` when it merged none, and on older servers.
    public var mergedGuestId: String?
    /// Whether the server said which guest was merged, or that none was.
    /// False on older servers, which do not send the field.
    public let reportsMergedGuest: Bool

    public init(
        userId: String? = nil,
        tenantId: String? = nil,
        isAdmin: Bool = false,
        roles: [String] = [],
        avatarUrl: String? = nil,
        mergedGuestId: String? = nil
    ) {
        self.userId = userId
        self.tenantId = tenantId
        self.isAdmin = isAdmin
        self.roles = roles
        self.avatarUrl = avatarUrl
        self.mergedGuestId = mergedGuestId
        self.reportsMergedGuest = mergedGuestId != nil
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        userId = try c.decodeIfPresent(String.self, forKey: .userId)
        tenantId = try c.decodeIfPresent(String.self, forKey: .tenantId)
        isAdmin = try c.decode(Bool.self, forKey: .isAdmin)
        roles = try c.decode([String].self, forKey: .roles)
        avatarUrl = try c.decodeIfPresent(String.self, forKey: .avatarUrl)
        mergedGuestId = try c.decodeIfPresent(String.self, forKey: .mergedGuestId)
        reportsMergedGuest = c.contains(.mergedGuestId)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encodeIfPresent(userId, forKey: .userId)
        try c.encodeIfPresent(tenantId, forKey: .tenantId)
        try c.encode(isAdmin, forKey: .isAdmin)
        try c.encode(roles, forKey: .roles)
        try c.encodeIfPresent(avatarUrl, forKey: .avatarUrl)
        if reportsMergedGuest {
            try c.encode(mergedGuestId, forKey: .mergedGuestId)
        } else {
            try c.encodeIfPresent(mergedGuestId, forKey: .mergedGuestId)
        }
    }

    private enum CodingKeys: String, CodingKey {
        case userId = "user_id"
        case tenantId = "tenant_id"
        case isAdmin = "is_admin"
        case roles
        case avatarUrl = "avatar_url"
        case mergedGuestId = "merged_guest_id"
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
    /// Digits in the verification code that `registerWithPassword` made the
    /// server email. It is 6 unless the app sets another length, and 12 while
    /// someone is guessing codes for this address. Nil when no code was made,
    /// from other routes, and from an older server.
    public var codeLength: Int?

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
