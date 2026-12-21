//! Response security headers, canonical host redirects, WS/SSE origin checks, CSRF, and file authorization helpers.

use std::sync::Arc;

use crate::http_transport::{Header, Response};

/// Common security headers applied to every response.
///
/// `Referrer-Policy` and `Permissions-Policy` are defense-in-depth.
/// `Strict-Transport-Security` is intentionally NOT set here — Pylon
/// is typically reached through a TLS-terminating proxy (Fly LB,
/// CloudFront) that owns the HSTS decision; setting it from the
/// origin would force every plaintext-loopback test deploy to fight
/// the browser cache.
pub(super) fn security_headers() -> Vec<Header> {
    vec![
        Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap(),
        Header::from_bytes("X-Frame-Options", "DENY").unwrap(),
        Header::from_bytes("X-XSS-Protection", "1; mode=block").unwrap(),
        // Don't leak the full URL to cross-origin destinations on
        // navigation; same-origin still gets the path so internal
        // analytics keep working.
        Header::from_bytes("Referrer-Policy", "strict-origin-when-cross-origin").unwrap(),
        // Deny every powerful browser API by default. Apps that need
        // camera/mic/geolocation override per-route via their own
        // Permissions-Policy header.
        Header::from_bytes(
            "Permissions-Policy",
            "accelerometer=(), camera=(), geolocation=(), gyroscope=(), microphone=(), payment=(), usb=()",
        )
        .unwrap(),
    ]
}

/// Add security headers to a response.
pub(super) fn with_security_headers<R: std::io::Read>(response: Response<R>) -> Response<R> {
    let mut resp = response;
    for header in security_headers() {
        resp = resp.with_header(header);
    }
    resp
}

/// The opt-in canonical host (`PYLON_CANONICAL_HOST`), read + normalized once.
/// When set, a request arriving on the apex↔www counterpart of this host is
/// 308-redirected to it (Vercel-style "redirect non-primary domain to the
/// primary"). Pylon Cloud sets this from the project's canonical custom domain;
/// self-hosted apps that don't set it get no redirect. Lowercased, port
/// stripped; empty/unset → `None`.
pub(super) fn canonical_host() -> Option<&'static str> {
    static CANONICAL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CANONICAL
        .get_or_init(|| {
            std::env::var("PYLON_CANONICAL_HOST")
                .ok()
                .map(|s| {
                    s.trim()
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .split('/')
                        .next()
                        .unwrap_or("")
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                })
                .filter(|s| !s.is_empty() && s.contains('.'))
        })
        .as_deref()
}

/// True when `host` is the apex↔www counterpart of `canonical` (they differ
/// only by a leading `www.`), so it should redirect to `canonical`. Both must
/// already be lowercased + port-stripped. Returns false when `host` already IS
/// the canonical host, or is any unrelated host (so `<app>.fly.dev`,
/// `<slug>.pyln.dev`, the Fly health-check host, localhost, and other custom
/// domains are never redirected — only the exact www/apex sibling is).
pub(super) fn is_apex_www_counterpart(canonical: &str, host: &str) -> bool {
    if host.is_empty() || host == canonical {
        return false;
    }
    match canonical.strip_prefix("www.") {
        // canonical is the www host → redirect its bare apex.
        Some(apex) => host == apex,
        // canonical is the apex → redirect its www sibling.
        None => host.strip_prefix("www.") == Some(canonical),
    }
}

/// Compute the absolute `Location` for an apex↔www redirect, or `None` when no
/// redirect applies (`host` is already canonical or not the sibling). Pure +
/// testable. CRITICAL: `request.url()` is taken verbatim by tiny_http with no
/// leading-`/` guarantee, so a crafted path like `@evil.com/` would make
/// `https://{canonical}{url}` resolve to a FOREIGN host (CWE-601 open
/// redirect). We reuse the in-tree same-origin guard and fall back to the
/// canonical root for any path that isn't a safe relative path.
pub(super) fn canonical_redirect_target(canonical: &str, host: &str, url: &str) -> Option<String> {
    if !is_apex_www_counterpart(canonical, host) {
        return None;
    }
    let path = if crate::connections::is_safe_relative_redirect(url) {
        url
    } else {
        "/"
    };
    Some(format!("https://{canonical}{path}"))
}

/// Whether a WebSocket upgrade that authenticated via the AMBIENT session
/// cookie may proceed, given its `Origin` header. CSWSH defense: a browser
/// auto-attaches the victim's cookie to a cross-origin WS handshake, so a
/// cookie-authed upgrade must come from a trusted Origin or it could let any
/// website drive an authenticated socket as the victim. Mirrors the CORS
/// reflect allowlist (localhost OR explicit allowlist OR wildcard `*`).
///
/// Absent Origin → NOT trusted (fail closed): real browsers always send
/// Origin on a WS handshake, and this gates ONLY the ambient-cookie path —
/// non-browser/native clients authenticate with an explicit bearer token
/// (Authorization / `bearer.<token>` subprotocol), which is non-ambient and
/// never reaches this check. So a missing Origin on a cookie-authed upgrade
/// is a crafted client trying to dodge the gate, not a legitimate caller.
///
/// A `*` allowlist entry does not trust anything here: the cookie is a
/// credential, and `*` never carries credentials (see the CORS gate).
///
/// `same_host` (dev only) is the handshake's `Host` header. An Origin on the
/// same host, any port, is the app's own page: the WS server listens on
/// `port + 1`, so a page opened by LAN address is cross-port but not
/// cross-site.
pub(super) fn ws_cookie_origin_trusted(
    origin: Option<&str>,
    allowlist: &[String],
    same_host: Option<&str>,
) -> bool {
    match origin {
        Some(o) => {
            pylon_auth::is_localhost_origin(o)
                || allowlist.iter().any(|a| a == o)
                || same_host.is_some_and(|h| origin_host_matches(o, h))
                // Platform (tenant) custom domains — trusted dynamically from
                // the control plane so a tenant's browser can open a
                // cookie-authed sync WS without the host being in the boot
                // allowlist. Exact-host match only; empty set on self-host.
                || crate::tenant_hosts::is_trusted_origin(o)
        }
        None => false,
    }
}

/// The SSE port's [`crate::request_auth::CookieTrust`]. An EventSource
/// request is a GET the browser subjects to CORS, and a cross-site one
/// always carries `Origin`; a same-origin one (the port proxied under the
/// app's origin) may omit it. So a missing Origin trusts the cookie, and a
/// present one must pass [`ws_cookie_origin_trusted`]. The `Host` header
/// counts only in dev mode, as on the sync WebSocket.
pub(super) fn sse_cookie_trust(allowlist: Arc<Vec<String>>) -> crate::request_auth::CookieTrust {
    Arc::new(move |origin: Option<&str>, host: Option<&str>| {
        let host = host.filter(|_| crate::dev_access::dev_mode_enabled());
        origin.is_none() || ws_cookie_origin_trusted(origin, &allowlist, host)
    })
}

/// True when `origin`'s host equals the host part of the `Host` header value
/// `host`, ignoring ports.
pub(super) fn origin_host_matches(origin: &str, host: &str) -> bool {
    let Some(authority) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = authority.split('/').next().unwrap_or("");
    let origin_host = strip_port(authority);
    let host_name = strip_port(host.trim());
    !host_name.is_empty() && origin_host.eq_ignore_ascii_case(host_name)
}

/// `host[:port]` or `[v6][:port]` → the host, without brackets.
pub(super) fn strip_port(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split_once(']').map(|(h, _)| h).unwrap_or(rest);
    }
    match authority.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    }
}

/// Content type to serve a stored file with.
///
/// Three sources, in order of how much they can be trusted:
///
///   1. What the uploader declared, kept beside the bytes by the backend.
///   2. The extension embedded in the minted id. `local_mint_id` builds ids as
///      `file_<nanos>_<filename with dots replaced by underscores>`, so
///      `…_scene-3_mp3` still carries "mp3". This is what lets files uploaded
///      before the type was recorded serve correctly without re-uploading.
///   3. `application/octet-stream`, which is correct for a download and wrong
///      for anything a browser is meant to play.
pub(super) fn stored_content_type(
    storage: &dyn pylon_storage::files::FileStorage,
    id: &str,
) -> String {
    if let Some(declared) = storage.content_type(id) {
        return declared;
    }
    if let Some((_, tail)) = id.rsplit_once('_') {
        if !tail.is_empty() && tail.len() <= 5 && tail.chars().all(|c| c.is_ascii_alphanumeric()) {
            let guessed = crate::frontend::content_type_for(std::path::Path::new(&format!(
                "f.{}",
                tail.to_ascii_lowercase()
            )));
            if guessed != "application/octet-stream" {
                return guessed.to_string();
            }
        }
    }
    "application/octet-stream".to_string()
}

/// Global-admin gate for cross-tenant operator routes in `server.rs`
/// (`POST /api/admin/retention/run`, `GET /api/admin/audit`). Requires
/// `is_unscoped_admin()` so a tenant-scoped admin cannot sweep or inspect
/// across other tenants.
pub(super) fn require_unscoped_admin(auth_ctx: &pylon_auth::AuthContext) -> Option<(u16, String)> {
    if auth_ctx.is_unscoped_admin() {
        None
    } else {
        Some((
            403u16,
            json_error("FORBIDDEN", "this endpoint requires admin auth"),
        ))
    }
}

/// Ownership / scope gate for `GET /api/fn-streams/:id`.
///
/// Only an unscoped admin (`is_unscoped_admin()`) bypasses stream ownership
/// and tenant matching; a tenant-scoped admin is held to the same owner +
/// tenant checks as any other caller.
pub(super) fn fn_stream_read_authorized(
    auth_ctx: &pylon_auth::AuthContext,
    meta: &crate::stream_hub::StreamMeta,
) -> bool {
    if auth_ctx.is_unscoped_admin() {
        return true;
    }
    if let Some(owner) = &meta.user_id {
        if auth_ctx.user_id.as_deref() != Some(owner.as_str()) {
            return false;
        }
    }
    if let Some(tenant) = &meta.tenant_id {
        if auth_ctx.tenant_id.as_deref() != Some(tenant.as_str()) {
            return false;
        }
    }
    true
}

/// Authorization decision for `GET /api/files/<id>` on an ownership-tracking
/// backend. FAIL CLOSED: serve only when the asset has a recorded owner that
/// matches the caller's user + active tenant. A missing owner (`Ok(None)` — written-but-unconfirmed,
/// or a `store()`'d file with no sidecar) or an unreadable sidecar (`Err`)
/// must NOT serve the bytes (the IDOR this closes). Admin + non-ownership
/// backends are gated by the caller before this is consulted.
pub(super) fn file_read_authorized(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
    caller_user_id: Option<&str>,
    caller_tenant_id: Option<&str>,
) -> bool {
    matches!(owner, Ok(Some(o)) if file_owner_matches(o, caller_user_id, caller_tenant_id))
}

pub(super) fn file_owner_matches(
    owner: &pylon_storage::files::FileOwner,
    caller_user_id: Option<&str>,
    caller_tenant_id: Option<&str>,
) -> bool {
    Some(owner.user_id.as_str()) == caller_user_id && owner.tenant_id.as_deref() == caller_tenant_id
}

/// Authorization decision for `POST /api/files/confirm` on an ownership-
/// tracking backend. Confirmation is stricter than ordinary file access: the
/// caller must be the exact user + tenant that initialized the upload. There
/// is deliberately no admin bypass because confirmation must never double as
/// an implicit ownership-transfer operation.
pub(super) fn file_confirm_authorized(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
    caller_user_id: Option<&str>,
    caller_tenant_id: Option<&str>,
) -> bool {
    matches!(
        owner,
        Ok(Some(o)) if file_owner_matches(o, caller_user_id, caller_tenant_id)
    )
}

/// What `POST /api/files/confirm` does on an ownership-tracking backend.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum FileConfirmCheck {
    /// The caller initialized the upload: confirm it.
    Confirm,
    /// The backend could not say who owns the file for now: answer 503, so
    /// the client tries the confirm again.
    StorageBusy,
    /// Any other answer: 404.
    NotFound,
}

/// The confirm decision from the owner lookup (see
/// [`file_confirm_authorized`] and [`file_owner_unavailable`]).
pub(super) fn file_confirm_check(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
    caller_user_id: Option<&str>,
    caller_tenant_id: Option<&str>,
) -> FileConfirmCheck {
    if file_owner_unavailable(owner) {
        FileConfirmCheck::StorageBusy
    } else if file_confirm_authorized(owner, caller_user_id, caller_tenant_id) {
        FileConfirmCheck::Confirm
    } else {
        FileConfirmCheck::NotFound
    }
}

/// True when the owner lookup failed because the storage backend could not
/// answer for now. `GET /api/files/<id>` answers 503 then, not 404: the file
/// may exist, and a 404 tells the client to stop asking. No bytes are served
/// either way.
pub(super) fn file_owner_unavailable(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
) -> bool {
    matches!(owner, Err(e) if e.is_unavailable())
}

/// `visibility` on `POST /api/files/init`: absent or `"private"` keeps the
/// owner-only read rule; `"public"` lets anyone read the file. Anything else
/// is refused rather than guessed.
pub(super) fn parse_file_visibility(raw: &serde_json::Value) -> Result<bool, &'static str> {
    match raw {
        serde_json::Value::Null => Ok(false),
        serde_json::Value::String(v) if v == "private" => Ok(false),
        serde_json::Value::String(v) if v == "public" => Ok(true),
        _ => Err("visibility must be \"public\" or \"private\""),
    }
}

/// Whether `GET /api/files/<id>` may serve without a session or owner match:
/// only when the recorded owner marked the file public. A missing or
/// unreadable sidecar is private (fail closed).
pub(super) fn file_is_public(
    owner: &Result<Option<pylon_storage::files::FileOwner>, pylon_storage::files::FileStorageError>,
) -> bool {
    matches!(owner, Ok(Some(o)) if o.public)
}

/// Decide whether a `local-put` byte write must be REFUSED: the asset is
/// owned by another user or tenant, has no owner record, or its record is
/// unreadable. Only an unscoped admin bypasses the owner match.
pub(super) fn local_put_owned_by_other(
    prior_owner: &Result<
        Option<pylon_storage::files::FileOwner>,
        pylon_storage::files::FileStorageError,
    >,
    caller: &str,
    caller_tenant_id: Option<&str>,
    is_admin: bool,
) -> bool {
    match prior_owner {
        Ok(Some(owner)) => !is_admin && !file_owner_matches(owner, Some(caller), caller_tenant_id),
        // No owner record: a file server code saved with `store()` (init
        // always records one). Only an unscoped admin may replace it.
        Ok(None) => !is_admin,
        Err(_) => true,
    }
}

/// A seekable body for a file response.
pub(super) trait ReadSeek: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> ReadSeek for T {}

pub(super) const DEFAULT_UPLOAD_MAX_BYTES: usize = 200 * 1024 * 1024;

/// Seconds a browser or shared cache may keep a public file before it asks
/// again. A deleted or replaced public file can be served from a cache for
/// up to this long.
pub(super) const DEFAULT_PUBLIC_FILE_MAX_AGE_SECS: u64 = 3600;

pub(super) fn public_file_cache_control_from(value: Option<&str>) -> String {
    let seconds = value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_PUBLIC_FILE_MAX_AGE_SECS);
    format!("public, max-age={seconds}")
}

/// `Cache-Control` for a public file from `GET /api/files/<id>`.
/// `PYLON_PUBLIC_FILE_MAX_AGE_SECS` sets the lifetime.
pub(super) fn public_file_cache_control() -> String {
    let configured = std::env::var("PYLON_PUBLIC_FILE_MAX_AGE_SECS").ok();
    public_file_cache_control_from(configured.as_deref())
}

/// A room member with no join, presence update, or heartbeat for this
/// long is removed by the idle sweep.
pub(super) const ROOMS_IDLE_TIMEOUT_SECS: u64 = 120;

/// How often the idle room sweep runs.
pub(super) const ROOMS_SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

pub(super) fn upload_max_bytes_from(value: Option<&str>) -> usize {
    value
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_UPLOAD_MAX_BYTES)
}

pub(crate) fn upload_max_bytes() -> usize {
    let configured = std::env::var("PYLON_MAX_UPLOAD_BYTES").ok();
    upload_max_bytes_from(configured.as_deref())
}

pub(super) fn upload_size_allowed(actual: usize, maximum: usize) -> bool {
    actual <= maximum
}

#[cfg(test)]
mod file_auth_tests {
    use super::super::auth_stores::ephemeral_sessions_boot_check;
    use super::{
        file_confirm_authorized, file_confirm_check, file_is_public, file_owner_unavailable,
        file_read_authorized, local_put_owned_by_other, parse_file_visibility,
        upload_max_bytes_from, upload_size_allowed, FileConfirmCheck, DEFAULT_UPLOAD_MAX_BYTES,
    };
    use pylon_storage::files::{FileOwner, FileStorageError};

    fn owner(uid: &str) -> Result<Option<FileOwner>, FileStorageError> {
        Ok(Some(FileOwner {
            user_id: uid.into(),
            tenant_id: None,
            public: false,
        }))
    }

    fn tenant_owner(
        uid: &str,
        tenant: Option<&str>,
    ) -> Result<Option<FileOwner>, FileStorageError> {
        Ok(Some(FileOwner {
            user_id: uid.into(),
            tenant_id: tenant.map(str::to_owned),
            public: false,
        }))
    }

    #[test]
    fn file_visibility_parses_strictly() {
        assert_eq!(parse_file_visibility(&serde_json::Value::Null), Ok(false));
        assert_eq!(
            parse_file_visibility(&serde_json::json!("private")),
            Ok(false)
        );
        assert_eq!(
            parse_file_visibility(&serde_json::json!("public")),
            Ok(true)
        );
        assert!(parse_file_visibility(&serde_json::json!("PUBLIC")).is_err());
        assert!(parse_file_visibility(&serde_json::json!(true)).is_err());
        assert!(parse_file_visibility(&serde_json::json!("")).is_err());
    }

    #[test]
    fn only_a_recorded_public_owner_opens_a_file() {
        let public = Ok(Some(FileOwner {
            user_id: "u1".into(),
            tenant_id: None,
            public: true,
        }));
        assert!(file_is_public(&public));
        assert!(!file_is_public(&owner("u1")));
        // No sidecar, or an unreadable one: private.
        assert!(!file_is_public(&Ok(None)));
        assert!(!file_is_public(&Err(FileStorageError {
            code: "OWNERSHIP_READ_FAILED".into(),
            message: "io".into(),
        })));
        // Public never grants a write: the put gate ignores the flag.
        assert!(local_put_owned_by_other(&public, "u2", None, false));
    }

    #[test]
    fn busy_storage_is_unavailable_and_never_opens_a_file() {
        let busy: Result<Option<FileOwner>, FileStorageError> = Err(FileStorageError {
            code: pylon_storage::files::STORAGE_UNAVAILABLE.into(),
            message: "status code 429".into(),
        });
        assert!(file_owner_unavailable(&busy));
        assert!(!file_read_authorized(&busy, Some("u1"), None));
        assert!(!file_is_public(&busy));
        // An unreadable record is an answer: it stays a 404.
        assert!(!file_owner_unavailable(&Err(FileStorageError {
            code: "OWNERSHIP_READ_FAILED".into(),
            message: "io".into(),
        })));
        assert!(!file_owner_unavailable(&Ok(None)));
        assert!(!file_owner_unavailable(&owner("u1")));
    }

    #[test]
    fn a_confirm_answers_busy_when_storage_cannot_name_the_owner() {
        let busy: Result<Option<FileOwner>, FileStorageError> = Err(FileStorageError {
            code: pylon_storage::files::STORAGE_UNAVAILABLE.into(),
            message: "status code 503".into(),
        });
        assert_eq!(
            file_confirm_check(&busy, Some("u1"), None),
            FileConfirmCheck::StorageBusy
        );
        assert_eq!(
            file_confirm_check(&owner("u1"), Some("u1"), None),
            FileConfirmCheck::Confirm
        );
        assert_eq!(
            file_confirm_check(&owner("u2"), Some("u1"), None),
            FileConfirmCheck::NotFound
        );
        assert_eq!(
            file_confirm_check(&Ok(None), Some("u1"), None),
            FileConfirmCheck::NotFound
        );
        let unreadable: Result<Option<FileOwner>, FileStorageError> = Err(FileStorageError {
            code: "OWNERSHIP_READ_FAILED".into(),
            message: "io".into(),
        });
        assert_eq!(
            file_confirm_check(&unreadable, Some("u1"), None),
            FileConfirmCheck::NotFound
        );
    }

    #[test]
    fn legacy_owner_sidecars_read_as_private() {
        let owner: FileOwner = serde_json::from_str(r#"{"user_id":"u1"}"#).unwrap();
        assert!(!owner.public);
        let written = serde_json::to_string(&FileOwner {
            user_id: "u1".into(),
            tenant_id: None,
            public: false,
        })
        .unwrap();
        assert_eq!(written, r#"{"user_id":"u1"}"#);
    }

    #[test]
    fn file_confirm_authorized_requires_exact_initiator() {
        assert!(file_confirm_authorized(
            &tenant_owner("u1", Some("t1")),
            Some("u1"),
            Some("t1")
        ));
        assert!(file_confirm_authorized(
            &tenant_owner("u1", None),
            Some("u1"),
            None
        ));
        assert!(!file_confirm_authorized(
            &tenant_owner("u2", Some("t1")),
            Some("u1"),
            Some("t1")
        ));
        assert!(!file_confirm_authorized(
            &tenant_owner("u1", Some("t2")),
            Some("u1"),
            Some("t1")
        ));
        assert!(!file_confirm_authorized(
            &tenant_owner("u1", None),
            None,
            None
        ));
        assert!(!file_confirm_authorized(&Ok(None), Some("u1"), None));
        assert!(!file_confirm_authorized(
            &Err(FileStorageError {
                code: "IO".into(),
                message: "boom".into(),
            }),
            Some("u1"),
            None,
        ));
    }

    #[test]
    fn public_file_cache_lifetime_is_configurable() {
        use super::public_file_cache_control_from as cache;
        assert_eq!(cache(None), "public, max-age=3600");
        assert_eq!(cache(Some("86400")), "public, max-age=86400");
        assert_eq!(cache(Some(" 0 ")), "public, max-age=0");
        assert_eq!(cache(Some("-1")), "public, max-age=3600");
        assert_eq!(cache(Some("a day")), "public, max-age=3600");
    }

    #[test]
    fn upload_max_parser_preserves_default_and_valid_overrides() {
        assert_eq!(upload_max_bytes_from(None), DEFAULT_UPLOAD_MAX_BYTES);
        assert_eq!(upload_max_bytes_from(Some("123")), 123);
        assert_eq!(upload_max_bytes_from(Some("0")), 0);
        assert_eq!(
            upload_max_bytes_from(Some("invalid")),
            DEFAULT_UPLOAD_MAX_BYTES
        );
        assert_eq!(
            upload_max_bytes_from(Some("999999999999999999999999999999999999999")),
            DEFAULT_UPLOAD_MAX_BYTES
        );
    }

    #[test]
    fn upload_max_accepts_boundary_and_rejects_larger_actual_size() {
        assert!(upload_size_allowed(0, 0));
        assert!(upload_size_allowed(100, 100));
        assert!(!upload_size_allowed(101, 100));
    }

    #[test]
    fn file_get_fails_closed_on_missing_or_unreadable_owner() {
        // Owner present + matches → allowed.
        assert!(file_read_authorized(&owner("u1"), Some("u1"), None));
        // Owner present + mismatch → denied.
        assert!(!file_read_authorized(&owner("u2"), Some("u1"), None));
        // NO owner recorded (Ok(None)) → MUST deny (the IDOR — pre-fix served).
        assert!(!file_read_authorized(&Ok(None), Some("u1"), None));
        // Unreadable sidecar (Err) → MUST deny.
        assert!(!file_read_authorized(
            &Err(FileStorageError {
                code: "IO".into(),
                message: "boom".into(),
            }),
            Some("u1"),
            None,
        ));
        // Anonymous caller against an owned asset → denied.
        assert!(!file_read_authorized(&owner("u1"), None, None));
        // Anonymous caller against an unowned asset → still denied (no
        // `None == None` foot-gun serving ownerless files to anon).
        assert!(!file_read_authorized(&Ok(None), None, None));

        assert!(!file_read_authorized(
            &tenant_owner("u1", Some("tenant-a")),
            Some("u1"),
            Some("tenant-b"),
        ));
    }

    #[test]
    fn local_put_refuses_overwrite_of_another_users_asset() {
        // Owned by a DIFFERENT user → MUST refuse (the overwrite hole —
        // pre-fix local-put wrote bytes with no owner check at all).
        assert!(local_put_owned_by_other(
            &owner("victim"),
            "attacker",
            None,
            false
        ));
        // Owned by the caller → allowed (the legitimate upload completing).
        assert!(!local_put_owned_by_other(&owner("me"), "me", None, false));
        // Admin may overwrite anyone's asset (matches DELETE's admin bypass).
        assert!(!local_put_owned_by_other(
            &owner("victim"),
            "admin",
            None,
            true
        ));
        // Unowned (Ok(None), a `store()`d file) → refused; it used to be
        // claimed by whoever wrote first.
        assert!(local_put_owned_by_other(&Ok(None), "me", None, false));
        assert!(!local_put_owned_by_other(&Ok(None), "admin", None, true));
        // Unreadable sidecar (Err) → fail CLOSED, refuse the write.
        assert!(local_put_owned_by_other(
            &Err(FileStorageError {
                code: "IO".into(),
                message: "boom".into(),
            }),
            "me",
            None,
            false,
        ));

        assert!(local_put_owned_by_other(
            &tenant_owner("me", Some("tenant-a")),
            "me",
            Some("tenant-b"),
            false,
        ));
    }

    #[test]
    fn file_fences_scope_admin_acting_within_a_tenant() {
        // Regression for the #354/#355 class on the FILE paths: every file
        // owner-check fence (local-put WRITE, DELETE, GET — server.rs — and the
        // router get_file path) now consumes `is_unscoped_admin()`, NOT bare
        // `is_admin`. An admin with an active tenant must be held to the owner
        // check; only an admin with NO active tenant keeps the cross-owner
        // bypass. Pre-fix these fences used bare `is_admin`, letting an
        // admin-with-tenant read/overwrite/delete any user's file on the local
        // backend — bypassing the tenant-impersonation scoping #354 established.
        use pylon_auth::AuthContext;

        // Unscoped admin (no active tenant) — full bypass preserved.
        let admin = AuthContext::admin();
        assert!(admin.is_unscoped_admin());
        // WRITE: may overwrite anyone's asset.
        assert!(!local_put_owned_by_other(
            &owner("victim"),
            "anyone",
            None,
            admin.is_unscoped_admin()
        ));

        // Admin acting WITHIN a tenant — must be SCOPED like a normal user.
        let admin_scoped = AuthContext {
            tenant_id: Some("t-acme".into()),
            ..AuthContext::admin()
        };
        assert!(!admin_scoped.is_unscoped_admin());
        // WRITE: cannot overwrite a victim's asset.
        assert!(local_put_owned_by_other(
            &owner("victim"),
            admin_scoped.user_id.as_deref().unwrap_or_default(),
            admin_scoped.tenant_id.as_deref(),
            admin_scoped.is_unscoped_admin(),
        ));
        // READ: the GET gate is `requires_owner_check() && !is_unscoped_admin()`,
        // so with the tenant active the owner check runs and a non-owned asset
        // is denied.
        assert!(!file_read_authorized(
            &owner("victim"),
            admin_scoped.user_id.as_deref(),
            admin_scoped.tenant_id.as_deref(),
        ));
    }

    #[test]
    fn in_memory_sessions_refused_in_prod_allowed_in_dev_or_optin() {
        // Production boot (not dev) with NO persistent backend + no explicit
        // opt-in → MUST refuse (the silent footgun: sessions evaporate on
        // restart / aren't shared across replicas). Pre-fix this returned an
        // in-memory store with no warning.
        assert!(ephemeral_sessions_boot_check(false, false).is_err());
        // Dev boot → ephemeral is fine (matches the in-memory datastore).
        assert!(ephemeral_sessions_boot_check(false, true).is_ok());
        // Explicit opt-in (PYLON_SESSION_IN_MEMORY=1) → allowed even in prod.
        assert!(ephemeral_sessions_boot_check(true, false).is_ok());
        assert!(ephemeral_sessions_boot_check(true, true).is_ok());
    }
}

#[cfg(test)]
mod global_admin_gate_tests {
    use super::*;
    use crate::stream_hub::{StreamMeta, StreamStatus};
    use pylon_auth::AuthContext;

    #[test]
    fn retention_and_audit_gates_reject_tenant_scoped_admin() {
        let scoped_admin = AuthContext {
            is_admin: true,
            tenant_id: Some("org-a".into()),
            ..AuthContext::authenticated("u-org-admin".into())
        };
        let (status, body) = require_unscoped_admin(&scoped_admin)
            .expect("tenant-scoped admin must be denied on retention/audit routes");
        assert_eq!(status, 403);
        assert!(body.contains("FORBIDDEN"), "{body}");

        let member = AuthContext::authenticated("u-member".into());
        assert_eq!(require_unscoped_admin(&member).map(|(s, _)| s), Some(403));

        let anon = AuthContext::anonymous();
        assert_eq!(require_unscoped_admin(&anon).map(|(s, _)| s), Some(403));

        let global_admin = AuthContext::admin();
        assert!(require_unscoped_admin(&global_admin).is_none());
    }

    #[test]
    fn fn_stream_resume_denies_tenant_scoped_admin_across_tenants_or_users() {
        let scoped_admin = AuthContext {
            is_admin: true,
            tenant_id: Some("org-a".into()),
            ..AuthContext::authenticated("u-org-admin".into())
        };
        let global_admin = AuthContext::admin();

        let other_tenant_stream = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-victim".into()),
            tenant_id: Some("org-b".into()),
            status: StreamStatus::Live,
        };
        assert!(!fn_stream_read_authorized(
            &scoped_admin,
            &other_tenant_stream
        ));
        assert!(fn_stream_read_authorized(
            &global_admin,
            &other_tenant_stream
        ));

        let same_user_other_tenant = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-org-admin".into()),
            tenant_id: Some("org-b".into()),
            status: StreamStatus::Live,
        };
        assert!(!fn_stream_read_authorized(
            &scoped_admin,
            &same_user_other_tenant
        ));

        let same_tenant_other_user = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-victim".into()),
            tenant_id: Some("org-a".into()),
            status: StreamStatus::Live,
        };
        assert!(!fn_stream_read_authorized(
            &scoped_admin,
            &same_tenant_other_user
        ));

        let own_stream = StreamMeta {
            fn_name: "generate".into(),
            user_id: Some("u-org-admin".into()),
            tenant_id: Some("org-a".into()),
            status: StreamStatus::Live,
        };
        assert!(fn_stream_read_authorized(&scoped_admin, &own_stream));
    }
}

#[cfg(test)]
mod ws_origin_tests {
    use super::ws_cookie_origin_trusted;

    #[test]
    fn cookie_authed_ws_requires_a_trusted_origin() {
        let allow = vec!["https://app.example.com".to_string()];

        // Same-origin (in the allowlist) → trusted.
        assert!(ws_cookie_origin_trusted(
            Some("https://app.example.com"),
            &allow,
            None
        ));
        // Localhost dev origins → trusted (mirrors CORS reflection).
        assert!(ws_cookie_origin_trusted(
            Some("http://localhost:3000"),
            &allow,
            None
        ));
        assert!(ws_cookie_origin_trusted(
            Some("http://127.0.0.1:5173"),
            &allow,
            None
        ));

        // The CSWSH case: an attacker page's Origin is NOT in the allowlist
        // → rejected, so its (browser-attached) cookie can't drive the socket.
        assert!(!ws_cookie_origin_trusted(
            Some("https://evil.example"),
            &allow,
            None
        ));
        // A near-miss sibling subdomain is still untrusted unless allowlisted.
        assert!(!ws_cookie_origin_trusted(
            Some("https://evil.app.example.com"),
            &allow,
            None
        ));
        // Absent Origin on a cookie-authed upgrade → fail closed.
        assert!(!ws_cookie_origin_trusted(None, &allow, None));
    }

    #[test]
    fn wildcard_does_not_trust_cookie_authed_sockets() {
        // `*` never carries credentials, and the session cookie is one.
        let star = vec!["*".to_string()];
        assert!(!ws_cookie_origin_trusted(
            Some("https://anything.test"),
            &star,
            None
        ));
        assert!(!ws_cookie_origin_trusted(None, &star, None));
        // Loopback pages are still trusted.
        assert!(ws_cookie_origin_trusted(
            Some("http://localhost:4321"),
            &star,
            None
        ));
    }

    #[test]
    fn dev_same_host_origin_is_trusted() {
        // A page opened by LAN address connecting to its own server.
        assert!(ws_cookie_origin_trusted(
            Some("http://192.168.1.20:4321"),
            &[],
            Some("192.168.1.20:4321")
        ));
        assert!(ws_cookie_origin_trusted(
            Some("http://192.168.1.20:4321"),
            &[],
            Some("192.168.1.20:4322")
        ));
        assert!(ws_cookie_origin_trusted(
            Some("http://[fe80::1]:4321"),
            &[],
            Some("[fe80::1]:4321")
        ));
        // Another host is still cross-site.
        assert!(!ws_cookie_origin_trusted(
            Some("https://evil.example"),
            &[],
            Some("192.168.1.20:4321")
        ));
        assert!(!ws_cookie_origin_trusted(
            Some("http://192.168.1.200:4321"),
            &[],
            Some("192.168.1.20:4321")
        ));
    }
}

#[cfg(test)]
mod canonical_redirect_tests {
    use super::{canonical_redirect_target, is_apex_www_counterpart};

    #[test]
    fn apex_canonical_redirects_www_only() {
        let c = "notbehind.com";
        assert!(is_apex_www_counterpart(c, "www.notbehind.com"));
        assert!(!is_apex_www_counterpart(c, "notbehind.com")); // already canonical
        assert!(!is_apex_www_counterpart(c, "app.notbehind.com")); // other subdomain
        assert!(!is_apex_www_counterpart(c, "pylon-notbehind.fly.dev"));
        assert!(!is_apex_www_counterpart(c, "notbehind.pyln.dev"));
        assert!(!is_apex_www_counterpart(c, "evil.com"));
        assert!(!is_apex_www_counterpart(c, ""));
    }

    #[test]
    fn www_canonical_redirects_apex_only() {
        let c = "www.notbehind.com";
        assert!(is_apex_www_counterpart(c, "notbehind.com"));
        assert!(!is_apex_www_counterpart(c, "www.notbehind.com")); // already canonical
        assert!(!is_apex_www_counterpart(c, "app.notbehind.com"));
        assert!(!is_apex_www_counterpart(c, "www.evil.com"));
    }

    #[test]
    fn target_preserves_safe_path_and_query() {
        assert_eq!(
            canonical_redirect_target("notbehind.com", "www.notbehind.com", "/m/1?x=2"),
            Some("https://notbehind.com/m/1?x=2".to_string()),
        );
        assert_eq!(
            canonical_redirect_target("www.notbehind.com", "notbehind.com", "/"),
            Some("https://www.notbehind.com/".to_string()),
        );
    }

    #[test]
    fn target_none_when_not_sibling_or_already_canonical() {
        assert_eq!(
            canonical_redirect_target("notbehind.com", "notbehind.com", "/a"),
            None,
        );
        assert_eq!(
            canonical_redirect_target("notbehind.com", "app.notbehind.com", "/a"),
            None,
        );
    }

    #[test]
    fn target_blocks_open_redirect_paths_falling_back_to_root() {
        // CWE-601: a crafted path must NOT escape the canonical host.
        for evil in ["@evil.com/", "//evil.com", "/\\evil.com", "", "evil.com/"] {
            assert_eq!(
                canonical_redirect_target("notbehind.com", "www.notbehind.com", evil),
                Some("https://notbehind.com/".to_string()),
                "path {evil:?} must fall back to canonical root, not escape origin",
            );
        }
    }
}

/// The CSRF Origin/Referer check that a request authenticated by the
/// session cookie must pass. Safe methods (GET, HEAD, OPTIONS) pass. In dev,
/// an Origin that matches the Host also passes (see the CSRF allowlist
/// comment at boot).
pub(super) fn csrf_check(
    request: &crate::http_transport::Request,
    csrf: &pylon_plugin::builtin::csrf::CsrfPlugin,
    is_dev: bool,
) -> Result<(), pylon_plugin::PluginError> {
    let header = |name: &str| {
        request
            .headers()
            .iter()
            .find(|h| h.field.as_str().eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str().to_string())
    };
    let host = if is_dev { header("Host") } else { None };
    csrf.check_with_host(
        request.method().as_str(),
        header("Origin").as_deref(),
        header("Referer").as_deref(),
        host.as_deref(),
    )
}

pub(super) fn json_error(code: &str, message: &str) -> String {
    pylon_router::json_error(code, message)
}
