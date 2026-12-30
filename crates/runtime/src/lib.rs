pub mod account_backend;
pub mod after_edit;
pub mod api_key_backend;
pub mod app_api_keys;
pub mod app_audit;
pub mod app_auth_ops;
pub mod audit_backend;
mod auth_failures;
pub mod cache_handlers;
pub mod cache_server;
mod change_audience;
pub mod change_log_pruner;
pub mod change_log_store;
pub mod compress;
pub mod config;
pub mod connections;
pub mod crdt_cache;
mod crdt_privacy;
pub mod cron;
pub mod datastore;
pub mod db_copy;
pub mod dev_access;
pub mod dev_diagnostics;
pub mod disk;
mod email_queue;
pub mod encryption;
pub mod entity_writer;
pub mod file_urls;
pub mod fn_calls;
pub mod frontend;
mod http_conns;
pub mod http_transport;
pub mod image_optim;
mod io_runtime;
pub mod ip_limit;
mod job_identity;
pub mod job_store;
pub mod jobs;
pub mod leader;
pub mod listen;
pub mod live_connections;
pub mod live_dispatch;
pub mod llm;
pub mod log;
pub mod log_ring;
pub mod retention;
pub mod sealing_bus;
mod search_reconcile;
pub mod service_rows;
pub mod services;
mod url_fetch;

/// What [`Runtime::prune_crdt_snapshots`] removed, per entity.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CrdtPruneReport {
    pub deleted: usize,
    pub by_entity: Vec<(String, usize)>,
}

impl CrdtPruneReport {
    fn record(&mut self, entity: &str, n: usize) {
        if n == 0 {
            return;
        }
        self.deleted += n;
        match self.by_entity.iter_mut().find(|(e, _)| e == entity) {
            Some((_, total)) => *total += n,
            None => self.by_entity.push((entity.to_string(), n)),
        }
    }
}
pub mod code_failure_backend;
pub mod loro_store;
pub mod magic_code_backend;
pub mod markdown;
pub mod memory;
pub mod metrics;
pub mod oauth_backend;
pub mod oidc_token_backend;
pub mod openapi;
pub mod org_sso_backend;
pub mod passkey_backend;
pub mod pg_boot_guard;
pub mod pg_bus;
pub mod pg_job_store;
pub mod pg_loro_store;
pub mod pg_workflow_store;
pub mod phone_code_backend;
pub mod presence;
mod provisioned_accounts;
pub mod pubsub;
pub mod rate_limit;
pub mod reactive;
mod relay_access_end;
pub mod request_auth;
pub mod resp;
pub mod resp_server;
pub mod rooms;
pub mod saml_backend;
pub mod scheduler;
pub mod server;
pub mod session_backend;
pub mod session_handoff_backend;
pub mod shard_cluster;
pub mod shard_metrics;
pub mod shard_route;
pub mod shard_tickets;
pub mod shard_wasm;
pub mod shard_ws;
pub mod shard_wt;
pub mod siwe_backend;
mod sqlite_row_filter;
pub mod sse;
mod sse_frame;
mod sso_domain_claims;
pub mod ssr_cache;
pub mod stream_hub;
mod studio_changes;
mod studio_health;
mod studio_stats;
pub mod sync_relay;
pub mod tenant_hosts;
pub mod tinybird_logger;
pub mod tls;
pub mod trusted_device_backend;
pub mod verification_backend;
pub mod workflow_store;
pub mod workflows;
pub mod ws;
pub(crate) mod ws_admission;
pub mod ws_limits;

/// End-to-end lifecycle harness — boots the real runtime + change-log
/// wiring against a file-backed SQLite DB and drives it through
/// restart / reload / reconnect / sleep transitions. Test-only.
#[cfg(test)]
mod lifecycle_scenario;

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

/// Refuse a CRDT insert whose id is already taken, BEFORE the LoroDoc is
/// touched. The doc for that id belongs to the existing row; seeding it
/// with the insert payload would change that row's CRDT state (in the
/// cache at least, even when the SQL INSERT then fails), without any
/// policy check against it. Same error code as the SQL PK collision.
fn reject_taken_crdt_id(
    conn: &rusqlite::Connection,
    entity: &str,
    id: &str,
) -> Result<(), RuntimeError> {
    let sql = format!("SELECT 1 FROM {} WHERE \"id\" = ?1", quote_ident(entity));
    let taken = conn
        .query_row(&sql, [id], |_| Ok(()))
        .map(|_| true)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(false),
            other => Err(other),
        })
        .map_err(|e| RuntimeError {
            code: "INSERT_FAILED".into(),
            message: format!("Insert into {entity} failed: {e}"),
        })?;
    if taken {
        return Err(RuntimeError {
            code: "OPTIMISTIC_ID_CONFLICT".into(),
            message: format!("Insert into {entity} failed: id {id} is already taken"),
        });
    }
    Ok(())
}

/// The error of a failed SQLite insert into `entity`. A duplicate id (a
/// client-provided one, or a rare generator collision) is
/// `OPTIMISTIC_ID_CONFLICT`, so optimistic-mutation retry logic can send
/// it again with a new id or merge with the stored row. A duplicate of
/// another UNIQUE column (email, slug) keeps its own code: a new id
/// cannot resolve it.
fn sqlite_insert_error(entity: &str, e: &rusqlite::Error) -> RuntimeError {
    let code = if e
        .to_string()
        .contains(&format!("UNIQUE constraint failed: {entity}.id"))
    {
        "OPTIMISTIC_ID_CONFLICT"
    } else {
        sqlite_write_code(e, "INSERT_FAILED")
    };
    RuntimeError {
        code: code.into(),
        message: format!("Insert into {entity} failed: {e}"),
    }
}

/// Internal error code: a CRDT update found no row and rolled back. Never
/// leaves `Runtime::update`.
const NO_ROW_ROLLBACK: &str = "_PYLON_NO_ROW_ROLLBACK";

/// Bind a TCP listener that accepts BOTH IPv4 and IPv6 connections.
///
/// macOS resolves `localhost` to `::1` first (IPv6). A v4-only listener
/// at `0.0.0.0:port` would silently refuse those connects — the client
/// retries the next address (`127.0.0.1`) but applications that don't
/// retry (e.g. the Yapless Mac app's WebSocket connect) just see
/// "connection refused" with no useful diagnostic.
///
/// Pattern: try `[::]:port` first (dual-stack, the kernel maps v4
/// connections via IPv4-mapped IPv6 addresses), fall back to
/// `0.0.0.0:port` if v6 is unavailable. The fallback exists because some
/// sandboxed test environments and old Linux kernels disable IPv6
/// entirely; we don't want to refuse to start there.
///
/// `IPV6_V6ONLY` is set explicitly rather than inherited. Windows defaults
/// it to 1 and Linux reads it from `net.ipv6.bindv6only`, so a plain
/// `TcpListener::bind("[::]:port")` yields a v6-ONLY listener on Windows:
/// the server comes up, `::1` works, and every IPv4 client — `127.0.0.1`
/// included — is refused. That reads as "the server is broken" rather than
/// as an address-family problem.
pub fn bind_dual_stack_tcp(port: u16) -> Result<TcpListener, std::io::Error> {
    match bind_v6_dual_stack(port) {
        Ok(l) => Ok(l),
        Err(_) => TcpListener::bind(format!("0.0.0.0:{port}")),
    }
}

/// Bind `[::]:port` with IPv4-mapped connections explicitly enabled.
fn bind_v6_dual_stack(port: u16) -> Result<TcpListener, std::io::Error> {
    use socket2::{Domain, Protocol, Socket, Type};

    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    // libstd's TcpListener::bind sets SO_REUSEADDR on unix so a restart can
    // rebind a port still in TIME_WAIT, and deliberately does not on Windows,
    // where the option instead lets two live listeners share one port. Match
    // it on both counts.
    #[cfg(not(windows))]
    socket.set_reuse_address(true)?;
    let addr: std::net::SocketAddr = (std::net::Ipv6Addr::UNSPECIFIED, port).into();
    socket.bind(&addr.into())?;
    // Same backlog libstd uses.
    socket.listen(128)?;
    Ok(socket.into())
}

/// Accept one connection without tripping libstd's `sockaddr` assertion.
///
/// On macOS a dual-stack `[::]` listener (see [`bind_dual_stack_tcp`]) can
/// have `accept()` / `getpeername()` hand back an `AF_INET6` address whose
/// length is shorter than `sockaddr_in6` — a peer that RSTs between `listen`
/// and `accept`, and some v4-mapped cases. libstd's `sockaddr_to_addr` does
/// `assert!(len >= size_of::<sockaddr_in6>())`, which PANICS (not errors) and
/// kills the accept thread — the crash a fresh `pylon dev` hit on macOS.
/// `TcpListener::incoming()` builds that `SocketAddr` even though it discards
/// it, so the panic happens at accept time, before any `peer_addr()` guard.
///
/// We sidestep it: accept with a NULL address pointer (the kernel writes no
/// peer address, so there is nothing to parse or assert), then read the peer
/// IP via `getpeername` and decode it ourselves with an explicit length check
/// — an address we can't make sense of yields `None` instead of a panic.
///
/// Returns the accepted (blocking) stream plus a best-effort peer IP. Callers
/// enforcing a per-IP cap should bucket a `None` peer under a sentinel.
pub fn accept_tcp(
    listener: &TcpListener,
) -> Result<(std::net::TcpStream, Option<std::net::IpAddr>), std::io::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::io::{AsRawFd, FromRawFd};
        // A child process must not inherit the socket: the connection would
        // stay open after the server closes it.
        // SAFETY: `accept` with null addr/len pointers is explicitly valid —
        // it tells the kernel not to write a peer address. The returned fd is
        // owned by us; we hand it straight to `TcpStream::from_raw_fd`.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let fd = unsafe {
            libc::accept4(
                listener.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let fd = unsafe {
            libc::accept(
                listener.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let stream = unsafe { std::net::TcpStream::from_raw_fd(fd) };
        // SAFETY: `fd` is open and owned by `stream`.
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((stream, peer_ip_unix(fd)))
    }
    #[cfg(not(unix))]
    {
        // Other platforms (Windows): libstd's accept doesn't carry the Unix
        // sockaddr assertion, so the plain path is panic-safe.
        let (stream, addr) = listener.accept()?;
        Ok((stream, Some(addr.ip())))
    }
}

/// Best-effort peer IP for an accepted fd, decoded with a strict length
/// check so a truncated address (the very thing that panics libstd) returns
/// `None` instead of reading past what the kernel wrote.
#[cfg(unix)]
fn peer_ip_unix(fd: std::os::unix::io::RawFd) -> Option<std::net::IpAddr> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `storage` is a zeroed sockaddr_storage with `len` set to its
    // size; getpeername writes at most `len` bytes and updates `len`.
    let rc =
        unsafe { libc::getpeername(fd, &mut storage as *mut _ as *mut libc::sockaddr, &mut len) };
    if rc != 0 {
        return None;
    }
    let len = len as usize;
    match storage.ss_family as libc::c_int {
        libc::AF_INET if len >= std::mem::size_of::<libc::sockaddr_in>() => {
            // SAFETY: family is AF_INET and the kernel wrote at least a full
            // sockaddr_in, so this reinterpret reads only initialized bytes.
            let a = unsafe { &*(&storage as *const _ as *const libc::sockaddr_in) };
            // `s_addr` is network byte order; its in-memory bytes are the
            // dotted-quad octets, which `to_ne_bytes` returns verbatim.
            Some(IpAddr::V4(Ipv4Addr::from(a.sin_addr.s_addr.to_ne_bytes())))
        }
        libc::AF_INET6 if len >= std::mem::size_of::<libc::sockaddr_in6>() => {
            // SAFETY: family is AF_INET6 with a full sockaddr_in6 written.
            let a = unsafe { &*(&storage as *const _ as *const libc::sockaddr_in6) };
            Some(IpAddr::V6(Ipv6Addr::from(a.sin6_addr.s6_addr)))
        }
        _ => None,
    }
}

use pylon_kernel::util::generate_id;
use pylon_kernel::{AppManifest, ManifestEntity, ManifestField, StudioConfig};
use rusqlite::Connection;

// ---------------------------------------------------------------------------
// Encryption helpers — used by Runtime constructors + Runtime methods that
// touch encrypted fields (insert/update/get_by_id/list/list_after/lookup).
// ---------------------------------------------------------------------------

/// The most stored event data one range read of the change log returns. A read
/// always returns at least one event.
const MAX_LOG_PAGE_BYTES: i64 = 8 * 1024 * 1024;

/// Reads of the change log one redaction makes before it gives up.
const MAX_REDACT_PASSES: usize = 5;

/// Build `entity → [encrypted field names]` from the manifest. Called
/// once per `Runtime::open` and cached. Entities with no encrypted
/// fields don't appear; lookup is `Option<&Vec<String>>`.
fn encryption_field_map(
    entities: &HashMap<String, ManifestEntity>,
) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    for (name, entity) in entities {
        let enc: Vec<String> = entity
            .fields
            .iter()
            .filter(|f| f.encrypted)
            .map(|f| f.name.clone())
            .collect();
        if !enc.is_empty() {
            out.insert(name.clone(), enc);
        }
    }
    out
}

/// Load the `PYLON_ENCRYPTION_KEY` env. Returns:
/// - `Ok(None)` when the env is unset (apps without encrypted fields)
/// - `Ok(Some(key))` when the env decodes to a valid 32-byte key
/// - `Err(RuntimeError)` when the env is set but malformed —
///   FAILS BOOT. Codex called out that the previous "log + continue"
///   behavior shipped a process that looks healthy but rejects
///   every encrypted-field write at runtime.
fn load_encryption_key() -> Result<Option<encryption::EncryptionKey>, RuntimeError> {
    encryption::EncryptionKey::from_env().map_err(|e| RuntimeError {
        code: "ENCRYPTION_KEY_INVALID".into(),
        message: format!(
            "PYLON_ENCRYPTION_KEY is set but invalid: {e}. \
             Fix the env (32-byte hex or base64) or unset it."
        ),
    })
}

/// Inject the framework-managed `_Connection` entity into the
/// manifest when the app declares any `connections:`. Idempotent —
/// if an `_Connection` entity already exists (apps that want to
/// extend it shouldn't have to, but we don't fight them), we leave
/// it alone.
/// Force `server_only` on every `vector(dims)` field. The SDK's
/// `entitiesToManifest` already emits it, but a hand-written manifest
/// JSON could omit the flag — and then multi-KB embeddings would ride
/// HTTP entity reads, sync snapshots, and WS change events. The flag is
/// non-negotiable for vector fields, so normalize at load rather than
/// trusting the producer.
fn force_vector_fields_server_only(manifest: &mut AppManifest) {
    for entity in &mut manifest.entities {
        for field in &mut entity.fields {
            if pylon_storage::vector::vector_dims(&field.field_type).is_some() && !field.server_only
            {
                tracing::warn!(
                    "[manifest] {}.{} is vector-typed but not serverOnly; forcing serverOnly (embeddings never leave the server)",
                    entity.name,
                    field.name
                );
                field.server_only = true;
            }
        }
    }
}

fn ensure_connection_entity(manifest: &mut AppManifest) {
    if manifest.connections.is_empty() {
        return;
    }
    if manifest.entities.iter().any(|e| e.name == "_Connection") {
        return;
    }
    manifest.entities.push(connections::connection_entity());
}

/// Inject the framework-managed `_CronLease` entity when the app
/// declares any `crons:`. This entity backs the per-(cron, minute)
/// single-fire lease so an app scaled to N replicas runs each cron
/// exactly once per tick instead of N times. Default-deny (no
/// policy) keeps it server-only — it never syncs to clients.
/// Idempotent: leave any existing `_CronLease` alone.
fn ensure_cron_lease_entity(manifest: &mut AppManifest) {
    if manifest.crons.is_empty() {
        return;
    }
    if manifest.entities.iter().any(|e| e.name == "_CronLease") {
        return;
    }
    manifest
        .entities
        .push(crate::datastore::cron_lease_entity());
}

/// The framework entity that records, per agent run, the rights its current
/// generation executes with (packages/functions/src/agent-internals.ts).
/// Added next to `AgentRun`, so it also exists for an app whose manifest was
/// built by an older SDK or that declares its own `AgentRun`. It has no
/// policy, so no client can read or write it.
const AGENT_GENERATION_ENTITY: &str = "_AgentGeneration";

fn ensure_agent_generation_entity(manifest: &mut AppManifest) {
    let has = |name: &str| manifest.entities.iter().any(|e| e.name == name);
    if !has("AgentRun") || has(AGENT_GENERATION_ENTITY) {
        return;
    }
    let field = |name: &str, ty: &str, optional: bool| pylon_kernel::ManifestField {
        name: name.into(),
        field_type: ty.into(),
        optional,
        server_only: true,
        ..Default::default()
    };
    manifest.entities.push(ManifestEntity {
        name: AGENT_GENERATION_ENTITY.into(),
        fields: vec![
            field("runId", "string", false),
            field("streamId", "string", true),
            field("userId", "string", true),
            field("callerTenant", "string", true),
            field("isAdmin", "bool", false),
            field("roles", "json", true),
        ],
        indexes: vec![pylon_kernel::ManifestIndex {
            name: "_AgentGeneration_run".into(),
            fields: vec!["runId".into()],
            unique: true,
            where_clause: None,
        }],
        crdt: false,
        ..Default::default()
    });
}

/// Inject the entities the org surface keeps besides the app's own (see
/// `pylon_auth::org::framework_entities`). Idempotent.
fn ensure_org_entities(manifest: &mut AppManifest) {
    let entities = pylon_auth::org::framework_entities(manifest);
    manifest.entities.extend(entities);
}

/// Bootstrap a framework-injected entity's table on Postgres
/// (`_CronLease`, `_Connection`, `_OrgFormerMember`, `_OrgMirror`,
/// `_AgentGeneration`).
///
/// `open_postgres` deliberately does NOT auto-create app tables — schema is
/// applied from the app's `pylon.manifest.json` (`pylon start`, `pylon
/// migrate`). Injected entities never appear in that file, so nothing else
/// creates their tables. Run idempotent `CREATE TABLE / INDEX IF NOT EXISTS`
/// on every open, the same way the CRDT sidecar is bootstrapped. Without it
/// the cross-replica cron lease insert hits a missing relation and fails
/// open (every replica fires the cron), and every connection write fails.
/// Add the optional columns of a framework entity that an existing
/// SQLite table lacks.
fn add_missing_framework_columns_sqlite(
    conn: &rusqlite::Connection,
    entity: &ManifestEntity,
) -> Result<(), RuntimeError> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({})", quote_ident(&entity.name)))
        .map_err(|e| RuntimeError {
            code: "SCHEMA_INIT_FAILED".into(),
            message: format!("read columns of {}: {e}", entity.name),
        })?;
    let existing: std::collections::HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .and_then(|rows| rows.collect())
        .map_err(|e| RuntimeError {
            code: "SCHEMA_INIT_FAILED".into(),
            message: format!("read columns of {}: {e}", entity.name),
        })?;
    for f in entity
        .fields
        .iter()
        .filter(|f| f.optional && !existing.contains(&f.name))
    {
        let col_type = match f.field_type.as_str() {
            "int" => "INTEGER",
            "float" => "REAL",
            "bool" => "INTEGER",
            _ => "TEXT",
        };
        let sql = format!(
            "ALTER TABLE {} ADD COLUMN {} {col_type}",
            quote_ident(&entity.name),
            quote_ident(&f.name)
        );
        conn.execute(&sql, []).map_err(|e| RuntimeError {
            code: "SCHEMA_INIT_FAILED".into(),
            message: format!("add column {}.{}: {e}", entity.name, f.name),
        })?;
    }
    Ok(())
}

fn ensure_framework_table_pg(
    store: &pylon_storage::pg_datastore::PostgresDataStore,
    entity: &ManifestEntity,
) -> Result<(), RuntimeError> {
    let fields: Vec<pylon_storage::FieldSpec> = entity
        .fields
        .iter()
        .map(|f| pylon_storage::FieldSpec {
            name: f.name.clone(),
            field_type: f.field_type.clone(),
            optional: f.optional,
            unique: f.unique,
            default: None,
        })
        .collect();
    let mut stmts = vec![pylon_storage::postgres::create_table_sql(
        &entity.name,
        &fields,
    )];
    // CREATE TABLE IF NOT EXISTS leaves an existing table alone; add the
    // optional columns a later release introduced. Required columns were
    // all in the first version of every framework table.
    for f in fields.iter().filter(|f| f.optional) {
        stmts.push(
            pylon_storage::postgres::add_column_sql(&entity.name, f).replacen(
                " ADD COLUMN ",
                " ADD COLUMN IF NOT EXISTS ",
                1,
            ),
        );
    }
    for idx in &entity.indexes {
        stmts.push(pylon_storage::postgres::create_index_sql(
            &entity.name,
            &idx.name,
            &idx.fields,
            idx.unique,
            idx.where_clause.as_deref(),
        ));
    }
    store
        .with_client(|c| {
            for stmt in &stmts {
                c.execute(stmt.as_str(), &[])
                    .map_err(|e| pylon_http::DataError {
                        code: "PG_EXEC_FAILED".into(),
                        message: format!("{e}"),
                    })?;
            }
            Ok::<(), pylon_http::DataError>(())
        })
        .map_err(data_err_to_runtime)
}

/// When an app declares connections, `PYLON_ENCRYPTION_KEY` is
/// REQUIRED — refresh tokens never live in plaintext. Codex P2
/// fix: fail boot with a clear error rather than letting the
/// runtime serve broken auth-url calls.
fn validate_connection_encryption_present(
    manifest: &AppManifest,
    key: &Option<encryption::EncryptionKey>,
) -> Result<(), RuntimeError> {
    if !manifest.connections.is_empty() && key.is_none() {
        return Err(RuntimeError {
            code: "CONNECTIONS_REQUIRE_ENCRYPTION".into(),
            message: format!(
                "Manifest declares {} connection(s) but PYLON_ENCRYPTION_KEY is unset. \
                 Refresh tokens must be encrypted at rest.",
                manifest.connections.len()
            ),
        });
    }
    Ok(())
}

/// Validate that every manifest field marked `encrypted: true`
/// meets the documented restrictions:
/// - field type is `string` or `richtext` (random-nonce encryption
///   produces opaque bytes; numeric/bool columns would corrupt)
/// - `unique: true` is NOT set (random nonce defeats uniqueness)
/// - `server_only: true` is set (encrypted plaintext must never
///   reach the wire — without `serverOnly`, decrypted values would
///   ship over every public HTTP/WS surface)
///
/// Returns a `RuntimeError` listing every violation found. Boot
/// fails on the first violating manifest so deploys reject mis-
/// configurations instead of running with a silently-broken
/// invariant.
/// Refuse a connection declaration the runtime would misread: an
/// unknown `owner` or `kind`, `fields` on an OAuth connection, a
/// duplicate or empty field name, or a duplicate connection name.
fn validate_connections(manifest: &AppManifest) -> Result<(), RuntimeError> {
    let mut violations: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for c in &manifest.connections {
        if !seen.insert(c.name.as_str()) {
            violations.push(format!("connection \"{}\" is declared twice", c.name));
        }
        if connections::ConnectionOwner::parse(&c.owner).is_none() {
            violations.push(format!(
                "connection \"{}\": owner must be \"user\" or \"app\" (got \"{}\")",
                c.name, c.owner
            ));
        }
        match connections::ConnectionKind::parse(&c.kind) {
            None => violations.push(format!(
                "connection \"{}\": kind must be \"oauth\" or \"api_key\" (got \"{}\")",
                c.name, c.kind
            )),
            Some(connections::ConnectionKind::Oauth) if !c.fields.is_empty() => {
                violations.push(format!(
                    "connection \"{}\": fields apply to kind \"api_key\" only",
                    c.name
                ))
            }
            _ => {}
        }
        let mut field_names = std::collections::HashSet::new();
        for f in &c.fields {
            if f.is_empty() || !field_names.insert(f.as_str()) {
                violations.push(format!(
                    "connection \"{}\": field names must be non-empty and unique",
                    c.name
                ));
                break;
            }
        }
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(RuntimeError {
            code: "INVALID_CONNECTIONS".into(),
            message: violations.join("; "),
        })
    }
}

/// Rejects LLM settings the server cannot run with: an unknown
/// `PYLON_LLM_PROVIDER`, or a bad `llm({ providers })` declaration. See
/// [`llm::check_config`].
fn validate_llm(manifest: &AppManifest) -> Result<(), RuntimeError> {
    llm::check_config(&manifest.llm).map_err(|message| RuntimeError {
        code: "INVALID_LLM_CONFIG".into(),
        message,
    })
}

fn validate_encrypted_fields(manifest: &AppManifest) -> Result<(), RuntimeError> {
    let mut violations: Vec<String> = Vec::new();
    for entity in &manifest.entities {
        for field in &entity.fields {
            if !field.encrypted {
                continue;
            }
            let ent = &entity.name;
            let name = &field.name;
            let ftype = &field.field_type;
            // Only string-shaped types. The encryption pre-pass
            // always produces a base64 string on the wire; a column
            // typed `int`/`bool`/`datetime`/`float` either rejects
            // (Postgres) or silently corrupts (SQLite via type
            // affinity).
            if !matches!(ftype.as_str(), "string" | "richtext") {
                violations.push(format!(
                    "{ent}.{name}: encrypted() requires field type `string` or `richtext` (got `{ftype}`)"
                ));
            }
            if field.unique {
                violations.push(format!(
                    "{ent}.{name}: encrypted() cannot combine with unique() — random-nonce encryption defeats uniqueness"
                ));
            }
            if !field.server_only {
                violations.push(format!(
                    "{ent}.{name}: encrypted() requires serverOnly() — decrypted plaintext must never reach HTTP/WS responses"
                ));
            }
        }
    }
    if !violations.is_empty() {
        return Err(RuntimeError {
            code: "ENCRYPTION_MANIFEST_INVALID".into(),
            message: format!(
                "Manifest declares encrypted fields with invalid combinations:\n  - {}",
                violations.join("\n  - ")
            ),
        });
    }
    Ok(())
}

/// Fields whose values must never reach a search index or any other
/// copy a caller can query: `serverOnly` and encrypted fields, framework
/// fields (`_`-prefixed), the auth User row's hidden fields
/// (`passwordHash` and `auth.user.hide`), and credential hashes (`*Hash`).
/// `$search` matches any indexed column (FTS5 column filters such as
/// `passwordHash:abc`), so an indexed secret is a probe oracle.
pub(crate) fn is_secret_field(
    manifest: &AppManifest,
    entity: &ManifestEntity,
    field: &ManifestField,
) -> bool {
    let name = field.name.as_str();
    if field.server_only || field.encrypted || name.starts_with('_') {
        return true;
    }
    if name.ends_with("Hash") || name.ends_with("_hash") || name == "hash" {
        return true;
    }
    let user = &manifest.auth.user;
    entity.name == user.entity
        && (name == "passwordHash"
            || user.hide.iter().any(|h| h == name)
            || (!user.expose.is_empty() && !user.expose.iter().any(|field| field == name)))
}

/// The fields the automatic FTS5 table `<Entity>_fts` indexes: text
/// fields that are not secret (see [`is_secret_field`]) and not marked
/// `unsearchable()`. Empty means the entity has no FTS table.
pub(crate) fn auto_fts_fields<'a>(
    manifest: &AppManifest,
    entity: &'a ManifestEntity,
) -> Vec<&'a str> {
    entity
        .fields
        .iter()
        .filter(|f| matches!(f.field_type.as_str(), "string" | "richtext" | "text"))
        .filter(|f| !f.unsearchable && !is_secret_field(manifest, entity, f))
        .map(|f| f.name.as_str())
        .collect()
}

/// Search text, facet, and sort lists must not name a secret
/// field (see [`is_secret_field`]). Fails boot instead of indexing it.
fn validate_search_fields(manifest: &AppManifest) -> Result<(), RuntimeError> {
    let mut problems = Vec::new();
    for ent in &manifest.entities {
        let Some(search) = &ent.search else { continue };
        for name in search
            .text
            .iter()
            .chain(search.facets.iter())
            .chain(search.sortable.iter())
        {
            if let Some(f) = ent.fields.iter().find(|f| &f.name == name) {
                if is_secret_field(manifest, ent, f) {
                    problems.push(format!(
                        "{}.{name}: a serverOnly, encrypted, or credential field cannot be searchable",
                        ent.name
                    ));
                }
            } else if name != "id" {
                problems.push(format!("{}.{name}: search field is not declared", ent.name));
            }
        }
        for name in &search.text {
            if ent.fields.iter().any(|f| &f.name == name && f.unsearchable) {
                problems.push(format!(
                    "{}.{name}: the field is marked unsearchable(). Remove it from search.text or remove unsearchable()",
                    ent.name
                ));
            }
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(RuntimeError {
        code: "SEARCH_MANIFEST_INVALID".into(),
        message: format!("Invalid search config:\n  - {}", problems.join("\n  - ")),
    })
}

fn validate_manifest_org_roles(manifest: &AppManifest) -> Result<(), RuntimeError> {
    pylon_kernel::validate_org_roles(&manifest.auth.org_roles).map_err(|message| RuntimeError {
        code: "BAD_ORG_ROLE".into(),
        message,
    })?;
    pylon_kernel::validate_org_federation(manifest).map_err(|message| RuntimeError {
        code: "ORG_FEDERATION_FIELD_MISSING".into(),
        message,
    })
}

// ---------------------------------------------------------------------------
// Runtime errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RuntimeError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for RuntimeError {}

/// Lift a `DataError` (the cross-crate error type for PG `DataStore`
/// operations) into a `RuntimeError`. Used by `PostgresDataStore`
/// closure bounds (`with_client`, `with_transaction`) so callers in
/// the runtime can propagate PG errors with their native error type.
impl From<pylon_http::DataError> for RuntimeError {
    fn from(e: pylon_http::DataError) -> Self {
        RuntimeError {
            code: e.code,
            message: e.message,
        }
    }
}

// ---------------------------------------------------------------------------
// SQL safety helpers
// ---------------------------------------------------------------------------

pub(crate) use pylon_storage::sqlite::sqlite_write_code;

/// Start a write transaction on the SQLite write connection. It takes the
/// database's write lock at once (`BEGIN IMMEDIATE`), waiting out the busy
/// timeout for another connection's writer (the shard directory's). A
/// deferred `BEGIN` reads from a snapshot and takes the lock at its first
/// write; when another connection committed in between, that write fails
/// with `SQLITE_BUSY_SNAPSHOT` at once, with no wait.
pub(crate) fn begin_write(conn: &Connection) -> rusqlite::Result<()> {
    crate::loro_store::write_tx_began();
    conn.execute_batch("BEGIN IMMEDIATE")
}

#[cfg(test)]
mod begin_write_tests {
    /// Another connection cannot commit between a write transaction's
    /// first read and its first write, so the write never meets a newer
    /// snapshot.
    #[test]
    fn a_write_transaction_holds_the_write_lock_from_its_start() {
        let file = tempfile::tempdir().unwrap();
        let path = file.path().join("app.db");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            super::tune_runtime_connection(&conn, false).unwrap();
            conn.busy_timeout(std::time::Duration::from_millis(100))
                .unwrap();
            conn
        };
        let (mine, other) = (open(), open());
        mine.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1)")
            .unwrap();
        super::begin_write(&mine).unwrap();
        let n: i64 = mine
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        assert!(
            other.execute("INSERT INTO t VALUES (2)", []).is_err(),
            "another writer committed inside the transaction"
        );
        mine.execute("INSERT INTO t VALUES (3)", []).unwrap();
        mine.execute_batch("COMMIT").unwrap();
    }
}

#[cfg(test)]
mod sqlite_write_code_tests {
    use super::sqlite_write_code;

    fn failure(code: rusqlite::ffi::ErrorCode, extended: i32) -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code,
                extended_code: extended,
            },
            None,
        )
    }

    #[test]
    fn busy_and_io_failures_are_marked() {
        use rusqlite::ffi::ErrorCode;
        assert_eq!(
            sqlite_write_code(&failure(ErrorCode::DatabaseBusy, 5), "INSERT_FAILED"),
            "SQLITE_BUSY"
        );
        assert_eq!(
            sqlite_write_code(&failure(ErrorCode::DatabaseLocked, 6), "UPDATE_FAILED"),
            "SQLITE_BUSY"
        );
        assert_eq!(
            sqlite_write_code(&failure(ErrorCode::SystemIoFailure, 10), "DELETE_FAILED"),
            "SQLITE_IOERR"
        );
        assert_eq!(
            sqlite_write_code(
                &failure(ErrorCode::ConstraintViolation, 2067),
                "INSERT_FAILED"
            ),
            "INSERT_FAILED"
        );
    }
}

/// Quote a SQL identifier with double quotes to prevent injection.
/// Any embedded double quotes are escaped by doubling them (SQL standard).
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Validate that `name` is a known column on the given entity.
/// Always allows "id" (the primary key). Returns an error listing valid
/// columns when validation fails.
fn validate_column_name(name: &str, entity: &ManifestEntity) -> Result<(), RuntimeError> {
    if name == "id" {
        return Ok(());
    }
    if entity.fields.iter().any(|f| f.name == name) {
        return Ok(());
    }
    Err(RuntimeError {
        code: "INVALID_COLUMN".into(),
        message: format!(
            "Unknown column \"{}\" -- valid columns: id, {}",
            name,
            entity
                .fields
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

// ---------------------------------------------------------------------------
// Connection tuning
// ---------------------------------------------------------------------------

/// Apply the production pragma set on a SQLite connection. Identical
/// values to `pylon_storage::sqlite::tune_connection` — kept here too
/// because the Runtime opens its own connections directly (write +
/// read pool) without going through the storage adapter.
///
/// See `crates/storage/src/sqlite.rs` for the rationale on each
/// pragma. Skipping it on writes drops throughput by 5–10×.
///
/// Returns the first pragma that failed so the caller can decide
/// fatal-vs-lenient. Boot paths (every backend's `new()`, the main
/// runtime's open) MUST surface this error so a silent pragma miss
/// can't ever produce a half-tuned DB that hangs on the first
/// busy_timeout-less lock wait. Run-time / hot-path callers (read-
/// pool clones, etc.) can swallow with `let _ = ...` when the
/// failure mode is "log and proceed."
pub(crate) fn tune_runtime_connection(
    conn: &Connection,
    in_memory: bool,
) -> Result<(), rusqlite::Error> {
    let pragmas: &[(&str, &str)] = if in_memory {
        &[
            ("temp_store", "MEMORY"),
            ("cache_size", "-65536"),
            ("foreign_keys", "ON"),
        ]
    } else {
        &[
            ("journal_mode", "WAL"),
            ("synchronous", "NORMAL"),
            ("cache_size", "-65536"),
            ("mmap_size", "268435456"),
            ("temp_store", "MEMORY"),
            ("busy_timeout", "5000"),
            ("foreign_keys", "ON"),
            ("wal_autocheckpoint", "1000"),
        ]
    };
    for (key, value) in pragmas {
        conn.pragma_update(None, key, value)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Read connection guard
// ---------------------------------------------------------------------------

/// A guard that dereferences to a `Connection`, abstracting over whether
/// it came from the read pool or fell back to the write connection.
enum ReadConnGuard<'a> {
    Pooled(pylon_storage::pool::PooledConnection<'a, Connection>),
    Write(std::sync::MutexGuard<'a, Connection>),
}

impl<'a> std::ops::Deref for ReadConnGuard<'a> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match self {
            ReadConnGuard::Pooled(g) => g,
            ReadConnGuard::Write(g) => g,
        }
    }
}

fn graph_too_large(e: pylon_storage::StorageError) -> RuntimeError {
    RuntimeError {
        code: e.code,
        message: e.message,
    }
}

/// Longest a client query may read a SQLite database, when
/// `PYLON_QUERY_TIMEOUT_MS` is unset. The same time as the default Postgres
/// `statement_timeout`.
const DEFAULT_QUERY_TIMEOUT_MS: u64 = 60_000;

/// Database steps between two looks at the clock.
const TIME_CHECK_STEPS: std::ffi::c_int = 10_000;

/// The query time limit from `PYLON_QUERY_TIMEOUT_MS`. Read once. 0 and
/// unreadable values fall back to the default.
fn query_timeout() -> std::time::Duration {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    std::time::Duration::from_millis(*LIMIT.get_or_init(|| {
        std::env::var("PYLON_QUERY_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .unwrap_or(DEFAULT_QUERY_TIMEOUT_MS)
    }))
}

/// A read connection that stops a query after [`query_timeout`]. The limit
/// ends when the guard is dropped. An in-memory database has one connection
/// for reads and writes, which gets no limit.
pub(crate) struct TimedReadConn<'a> {
    conn: ReadConnGuard<'a>,
    expired: Arc<std::sync::atomic::AtomicBool>,
}

impl<'a> TimedReadConn<'a> {
    fn new(mut conn: ReadConnGuard<'a>, limit: std::time::Duration) -> Result<Self, RuntimeError> {
        let expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let ReadConnGuard::Pooled(pooled) = &mut conn {
            let started = std::time::Instant::now();
            let flag = Arc::clone(&expired);
            pooled
                .progress_handler(
                    TIME_CHECK_STEPS,
                    Some(move || {
                        let over = started.elapsed() >= limit;
                        if over {
                            flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        over
                    }),
                )
                .map_err(|e| RuntimeError {
                    code: "QUERY_FAILED".into(),
                    message: format!("Could not set the query time limit: {e}"),
                })?;
        }
        Ok(Self { conn, expired })
    }

    /// `result`, or `QUERY_TIMEOUT` when the time limit stopped the query. A
    /// stopped query can look like one with fewer rows, so check each result.
    pub(crate) fn within_time<T>(
        &self,
        result: Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        if self.expired.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(RuntimeError {
                code: "QUERY_TIMEOUT".into(),
                message: format!(
                    "The query took longer than {} ms. Add an index or a narrower filter, or raise PYLON_QUERY_TIMEOUT_MS.",
                    query_timeout().as_millis()
                ),
            });
        }
        result
    }
}

impl std::ops::Deref for TimedReadConn<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl Drop for TimedReadConn<'_> {
    fn drop(&mut self) {
        if let ReadConnGuard::Pooled(pooled) = &mut self.conn {
            if let Err(e) = pooled.progress_handler(0, None::<fn() -> bool>) {
                tracing::warn!("[sqlite] could not clear the query time limit: {e}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Runtime — the core execution engine
// ---------------------------------------------------------------------------

/// A manifest-driven runtime that executes CRUD operations against an
/// underlying data store. Two backends are supported:
///
/// - **SQLite** (default): single-process, file-or-memory, with a write
///   mutex + read pool, FTS5 search, and per-row LoroDoc CRDT snapshots.
/// - **Postgres**: live cluster, suitable for multi-replica deployments.
///   Routes entity CRUD through [`pylon_storage::pg_datastore::PostgresDataStore`].
///   CRDT mode and FTS5-shaped search are SQLite-only at this layer; the
///   Postgres backend returns `NOT_SUPPORTED` for those paths and the router
///   degrades to JSON change events (no binary CRDT broadcasts).
///
/// Pick a backend by passing a `postgres://` URL to [`Runtime::open`]; any
/// other string is treated as a SQLite filesystem path.
pub struct Runtime {
    backend: RuntimeBackend,
    /// `Arc` so the per-call clone on the transactional-function path is a
    /// refcount bump, not a deep copy of every entity/field/policy (see
    /// `manifest_arc`). Field access still derefs transparently to
    /// `&AppManifest`.
    manifest: Arc<AppManifest>,
    entities: HashMap<String, ManifestEntity>,
    crdt_fields: HashMap<String, Result<Vec<pylon_crdt::CrdtField>, RuntimeError>>,
    crdt_private_entities: std::collections::HashSet<String>,
    /// True only for the SQLite in-memory variant. Postgres mode reports false.
    /// Gates the test-reset endpoint — a false positive here would let
    /// `/api/__test__/reset` truncate real tables.
    is_in_memory: bool,
    /// Path to the user's `.pylon/studio.config.json`, populated by the
    /// CLI when `studio.config.ts` is present in the project. The
    /// `/studio` handler re-reads this file on every render so dev
    /// edits don't require a server restart. `None` means "no config
    /// authored — use defaults."
    ///
    /// Wrapped in a `RwLock` so the dev watch loop can swap the path
    /// without taking down the server (e.g. when the operator first
    /// adds a `studio.config.ts` to a running project). Reads are
    /// cheap; writes happen at most once per dev cycle.
    studio_config_path: RwLock<Option<PathBuf>>,
    /// Path to the bundled `.pylon/studio.entry.js` if the project
    /// ships custom Studio extensions. Same hot-swap semantics as
    /// `studio_config_path`.
    studio_entry_path: RwLock<Option<PathBuf>>,
    /// AEAD key for `field.encrypted()` fields. Loaded once at boot
    /// from `PYLON_ENCRYPTION_KEY` env. `None` means encryption is
    /// not configured — reads/writes to encrypted fields skip the
    /// crypto step but the runtime logs a warning per write when the
    /// manifest declares encrypted fields without a key (operator
    /// surface: see https://docs.pylonsync.com/concepts/encryption).
    encryption_key: Option<encryption::EncryptionKey>,
    /// Cached `entity → encrypted field names` map, computed once
    /// from the manifest. Per-row encrypt/decrypt looks the entity
    /// up here to avoid scanning the manifest on the hot path.
    encrypted_fields: HashMap<String, Vec<String>>,
    /// Shared ConnectionManager — `None` when the manifest declares
    /// no connections. Codex P1: this MUST be a single Arc shared
    /// across boot, HTTP routes, and the function hook, so the
    /// CSRF state token minted in /auth-url is observable from
    /// /callback. Per-call construction breaks the flow.
    connection_manager: std::sync::OnceLock<Option<std::sync::Arc<connections::ConnectionManager>>>,
    /// Set by a server: its writes outside a transaction store are logged
    /// and broadcast (see [`Runtime::capture_changes`]).
    change_capture: std::sync::OnceLock<ChangeCapture>,
    /// Entities whose search index is being built in the background (see
    /// `search_reconcile`). Search on them answers `SEARCH_INDEX_BUILDING`.
    search_builds: Mutex<std::collections::HashSet<String>>,
}

/// Backend storage for entity CRUD. SQLite variant owns the connection
/// pool and CRDT cache; Postgres variant wraps a `PostgresDataStore`.
enum RuntimeBackend {
    Sqlite(SqliteBackend),
    Postgres(PgBackend),
}

/// SQLite-backed entity store. WAL mode allows one writer and multiple
/// concurrent readers — the struct exploits this with a single write
/// connection behind a mutex plus a pool of read-only connections.
struct SqliteBackend {
    /// Write connection — single mutex, serializes writes.
    write_conn: Mutex<Connection>,
    /// Read connections — pool of connections for concurrent reads.
    /// `None` for in-memory databases where extra connections are not possible.
    read_pool: Option<pylon_storage::pool::ConnectionPool<Connection>>,
    /// Per-row LoroDoc cache + sidecar persistence. Used for entities with
    /// `crdt: true` (the default). Reads still hit SQLite directly via the
    /// read pool — the LoroDoc just produces the projected JSON that gets
    /// materialized into SQLite columns on every write.
    crdt: crate::loro_store::LoroStore,
    /// Path of the database file. `None` for in-memory databases. Kept
    /// here so callers such as `/metrics` do not lock `write_conn` to
    /// read it.
    path: Option<String>,
}

/// Postgres-backed entity store. Wraps `PostgresDataStore` from
/// pylon-storage and delegates the `DataStore` surface directly.
pub(crate) struct PgBackend {
    pub(crate) store: pylon_storage::pg_datastore::PostgresDataStore,
    /// Per-row LoroDoc snapshot store for entities with `crdt: true`.
    /// Arc'd so the runtime layer can hand a clone to PgCrdtHookImpl
    /// (the bridge that lets PgTxStore call back into CRDT machinery
    /// from inside a held tx).
    pub(crate) crdt: std::sync::Arc<crate::pg_loro_store::PgLoroStore>,
}

/// Number of read-only connections to open in the pool.
const READ_POOL_SIZE: usize = 4;

/// True iff `url` is a Postgres connection string. Treats `postgres://`,
/// `postgresql://`, and the ambient-credentials forms as PG; everything
/// else is interpreted as a SQLite filesystem path.
fn is_postgres_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("postgres://") || lower.starts_with("postgresql://")
}

/// Convert a `pylon_http::DataError` (returned by `PostgresDataStore`)
/// into the runtime's error type. The codes round-trip; only the type
/// changes.
fn data_err_to_runtime(e: pylon_http::DataError) -> RuntimeError {
    RuntimeError {
        code: e.code,
        message: e.message,
    }
}

fn resolve_crdt_fields(ent: &ManifestEntity) -> Result<Vec<pylon_crdt::CrdtField>, RuntimeError> {
    let mut out = Vec::with_capacity(ent.fields.len());
    for f in &ent.fields {
        // Skip the implicit `id` column — it's the row key, not a
        // CRDT-managed value. SQLite's PRIMARY KEY constraint owns it.
        if f.name == "id" {
            continue;
        }
        // Skip vector fields entirely: embeddings are server-only,
        // and the LoroDoc is a client-syncing structure — including
        // them would ship multi-KB vectors in every binary CRDT
        // frame AND let a peer's merge projection overwrite the
        // packed column. The embedding lives in the SQL column
        // only; CRDT merges never touch it.
        if pylon_storage::vector::vector_dims(&f.field_type).is_some() {
            continue;
        }
        let kind = pylon_crdt::field_kind(&f.field_type, f.crdt).map_err(|e| RuntimeError {
            code: "INVALID_CRDT_FIELD".into(),
            message: format!(
                "{}.{}: {e} (declared type={}, crdt={:?})",
                ent.name, f.name, f.field_type, f.crdt
            ),
        })?;
        out.push(pylon_crdt::CrdtField {
            name: f.name.clone(),
            kind,
        });
    }
    Ok(out)
}

fn change_kind_from_str(s: &str) -> Option<pylon_sync::ChangeKind> {
    match s {
        "insert" => Some(pylon_sync::ChangeKind::Insert),
        "update" => Some(pylon_sync::ChangeKind::Update),
        "delete" => Some(pylon_sync::ChangeKind::Delete),
        _ => None,
    }
}

/// Postgres row → `Option<ChangeEvent>`. Counterpart to the
/// rusqlite mapper below.
fn pg_row_to_change_event(row: &postgres::Row) -> Option<pylon_sync::ChangeEvent> {
    let seq: i64 = row.try_get(0).ok()?;
    let entity: String = row.try_get(1).ok()?;
    let row_id: String = row.try_get(2).ok()?;
    let kind_str: String = row.try_get(3).ok()?;
    let kind = change_kind_from_str(&kind_str)?;
    let data: Option<serde_json::Value> = row.try_get(4).ok()?;
    let prev_data: Option<serde_json::Value> = row.try_get(5).ok()?;
    let timestamp: String = row.try_get(6).ok()?;
    Some(pylon_sync::ChangeEvent {
        seq: seq as u64,
        entity,
        row_id,
        kind,
        data,
        prev_data,
        timestamp,
    })
}

/// rusqlite row → `ChangeEvent` mapper shared by the change-log
/// readers. `Ok(None)` is a malformed row: a column of the wrong type,
/// an unknown `kind`, or a `data`/`prev_data` value that is not JSON.
/// `Err` is a failure to read the row.
fn change_log_row_map(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Option<pylon_sync::ChangeEvent>> {
    use rusqlite::types::ValueRef;
    fn text(v: ValueRef<'_>) -> Option<String> {
        match v {
            ValueRef::Text(t) => String::from_utf8(t.to_vec()).ok(),
            _ => None,
        }
    }
    /// `Some(None)` for SQL NULL, `None` for a value that is not JSON.
    fn json(v: ValueRef<'_>) -> Option<Option<serde_json::Value>> {
        match v {
            ValueRef::Null => Some(None),
            ValueRef::Blob(b) | ValueRef::Text(b) => serde_json::from_slice(b).ok().map(Some),
            _ => None,
        }
    }
    let ValueRef::Integer(seq) = row.get_ref(0)? else {
        return Ok(None);
    };
    let (Some(entity), Some(row_id), Some(kind_str), Some(data), Some(prev_data), Some(timestamp)) = (
        text(row.get_ref(1)?),
        text(row.get_ref(2)?),
        text(row.get_ref(3)?),
        json(row.get_ref(4)?),
        json(row.get_ref(5)?),
        text(row.get_ref(6)?),
    ) else {
        return Ok(None);
    };
    let Some(kind) = change_kind_from_str(&kind_str) else {
        return Ok(None);
    };
    Ok(Some(pylon_sync::ChangeEvent {
        seq: seq as u64,
        entity,
        row_id,
        kind,
        data,
        prev_data,
        timestamp,
    }))
}

impl Runtime {
    /// Open a runtime against either a SQLite file path or a Postgres URL.
    ///
    /// Backend selection is by URL prefix:
    /// - `postgres://...` or `postgresql://...` → Postgres (requires the
    ///   `postgres-live` feature on `pylon-storage`, enabled by default).
    /// - Anything else → SQLite, treating the string as a filesystem path
    ///   (`":memory:"` works via `Runtime::in_memory` instead).
    pub fn open(url: &str, manifest: AppManifest) -> Result<Self, RuntimeError> {
        if is_postgres_url(url) {
            Self::open_postgres(url, manifest)
        } else {
            let conn = Connection::open(url).map_err(|e| RuntimeError {
                code: "RUNTIME_OPEN_FAILED".into(),
                message: format!("Failed to open database: {e}"),
            })?;
            Self::from_connection(conn, manifest, false)
        }
    }

    /// Open a runtime backed by a live Postgres cluster.
    ///
    /// Schema must be applied separately via `pylon migrate` / the
    /// storage adapter's plan apply path — Runtime does not auto-create
    /// tables on Postgres (in contrast to SQLite, where `from_connection`
    /// runs CREATE TABLE IF NOT EXISTS on every open). This matches how
    /// production Postgres deployments are typically managed: schema is
    /// migrated via a controlled, observable step, not as a side effect
    /// of the server starting up.
    pub fn open_postgres(url: &str, mut manifest: AppManifest) -> Result<Self, RuntimeError> {
        // Inject framework-managed entities BEFORE building the store. The
        // PostgresDataStore snapshots the manifest at construction and validates
        // every insert/query entity name against that snapshot — so anything
        // injected AFTER `connect` is invisible to the store, and every
        // `_Connection`/`_CronLease` op fails `ENTITY_NOT_FOUND`. For the cron
        // lease that's silent double-fire: the insert + the owner read-back both
        // error, and a non-conflict error fails open to `Run` on every replica.
        // (SQLite has no separate store snapshot — `from_connection` validates
        // against the runtime's own manifest — so this only bites Postgres.)
        ensure_connection_entity(&mut manifest);
        ensure_cron_lease_entity(&mut manifest);
        ensure_org_entities(&mut manifest);
        ensure_agent_generation_entity(&mut manifest);
        manifest.ensure_relation_indexes();
        force_vector_fields_server_only(&mut manifest);
        validate_manifest_org_roles(&manifest)?;
        // Serialize this machine's boot DDL against peers sharing the
        // database (see pg_boot_guard) — released by start_server once
        // every backend has bootstrapped its tables.
        crate::pg_boot_guard::acquire(url).map_err(|e| RuntimeError {
            code: "BOOT_DDL_GUARD_FAILED".into(),
            message: e,
        })?;
        let store = pylon_storage::pg_datastore::PostgresDataStore::connect(url, manifest.clone())
            .map_err(data_err_to_runtime)?;
        // The boot-DDL guard serializes this process against peers, but it
        // is held once per process, so two runtimes opened concurrently in
        // one process (tests, tools) would still run the CREATE TABLE IF NOT
        // EXISTS below at the same time and collide in the Postgres catalog
        // (duplicate `pg_type` key). Serialize them here too.
        static BOOTSTRAP_DDL: Mutex<()> = Mutex::new(());
        let _ddl = BOOTSTRAP_DDL.lock().unwrap_or_else(|p| p.into_inner());
        // Bootstrap the CRDT sidecar table on every open. Idempotent,
        // and race-free under the two guards above.
        store
            .with_client(|c| crate::pg_loro_store::ensure_sidecar(c))
            .map_err(|e| RuntimeError {
                code: "CRDT_SIDECAR_BOOTSTRAP_FAILED".into(),
                message: format!("ensure pg crdt sidecar: {e}"),
            })?;
        // The afterEdit outbox (see after_edit.rs), same as the sidecar.
        store
            .with_client(|c| crate::after_edit::ensure_table_pg(c))
            .map_err(|e| RuntimeError {
                code: "AFTER_EDIT_BOOTSTRAP_FAILED".into(),
                message: format!("ensure the pg afterEdit outbox: {e}"),
            })?;
        // Idempotent function calls (see fn_calls.rs), same as the sidecar.
        store
            .with_client(|c| crate::fn_calls::ensure_pg(c))
            .map_err(|e| RuntimeError {
                code: "FN_CALLS_BOOTSTRAP_FAILED".into(),
                message: format!("create _pylon_fn_calls: {e}"),
            })?;
        // The schema apply never sees the injected `_CronLease` and
        // `_Connection` (they're not in the app's manifest file), so create
        // their tables here, idempotently, the same way the CRDT sidecar is
        // bootstrapped above. SQLite gets them from `from_connection`'s
        // CREATE TABLE IF NOT EXISTS pass.
        if !manifest.crons.is_empty() {
            ensure_framework_table_pg(&store, &crate::datastore::cron_lease_entity())?;
        }
        if !manifest.connections.is_empty() {
            ensure_framework_table_pg(&store, &connections::connection_entity())?;
        }
        for entity in manifest.entities.iter().filter(|e| {
            [
                pylon_auth::org::FORMER_MEMBER_ENTITY,
                pylon_auth::org::ORG_MIRROR_ENTITY,
                AGENT_GENERATION_ENTITY,
            ]
            .contains(&e.name.as_str())
        }) {
            ensure_framework_table_pg(&store, entity)?;
        }
        validate_encrypted_fields(&manifest)?;
        validate_connections(&manifest)?;
        validate_llm(&manifest)?;
        retention::rules_from_manifest(&manifest)?;
        validate_search_fields(&manifest)?;
        // Encryption-key check happens after key load — see below.
        let entities: HashMap<String, ManifestEntity> = manifest
            .entities
            .iter()
            .map(|e| (e.name.clone(), e.clone()))
            .collect();
        let crdt_fields = entities
            .iter()
            .map(|(name, entity)| (name.clone(), resolve_crdt_fields(entity)))
            .collect();
        let encrypted_fields = encryption_field_map(&entities);
        let encryption_key = load_encryption_key()?;
        validate_connection_encryption_present(&manifest, &encryption_key)?;
        let crdt_private_entities = crdt_privacy::postgres(&store, &manifest)?;
        let rt = Self {
            backend: RuntimeBackend::Postgres(PgBackend {
                store,
                crdt: std::sync::Arc::new(crate::pg_loro_store::PgLoroStore::new()),
            }),
            manifest: Arc::new(manifest),
            entities,
            crdt_fields,
            crdt_private_entities,
            is_in_memory: false,
            studio_config_path: RwLock::new(None),
            studio_entry_path: RwLock::new(None),
            encryption_key,
            encrypted_fields,
            connection_manager: std::sync::OnceLock::new(),
            change_capture: std::sync::OnceLock::new(),
            search_builds: Mutex::new(std::collections::HashSet::new()),
        };
        // Every write logs its change in its own transaction, so the log
        // and its head must exist before the first write.
        rt.bootstrap_change_log()?;
        rt.reconcile_search_indexes_on_open();
        Ok(rt)
    }

    /// Returns true if this runtime is backed by an in-memory SQLite DB.
    ///
    /// Stored at open time rather than queried via `conn.path()` because
    /// the path-based check conflates "no filename" with "in-memory":
    /// `Connection::open("")` yields a file-backed DB with empty path,
    /// and would falsely pass as in-memory. Since we always know at
    /// construction time which constructor was used, track the bit.
    ///
    /// Gates the test-reset endpoint — a false positive here would let
    /// `/api/__test__/reset` truncate real tables.
    pub fn is_in_memory(&self) -> bool {
        self.is_in_memory
    }

    /// Number a SQLite write transaction's change events and log them,
    /// on `conn`, before COMMIT. An in-memory database only numbers them:
    /// it restarts empty, so nothing reads its log back, and the rows
    /// would grow for the life of the process.
    pub(crate) fn sqlite_log_changes(
        &self,
        conn: &rusqlite::Connection,
        events: &mut [pylon_sync::ChangeEvent],
    ) -> Result<(), pylon_http::DataError> {
        if self.is_in_memory {
            pylon_storage::change_log::sqlite_number(conn, events)
        } else {
            self.log_sealed(events, |events| {
                pylon_storage::change_log::sqlite_append(conn, events)
            })
        }
    }

    /// Log `events` through `append` with their encrypted fields sealed as
    /// the entity tables store them, so the log rows hold no plaintext the
    /// tables do not. `events` keep their plaintext (they are published)
    /// and get the numbers `append` assigned.
    pub(crate) fn log_sealed(
        &self,
        events: &mut [pylon_sync::ChangeEvent],
        append: impl FnOnce(&mut [pylon_sync::ChangeEvent]) -> Result<(), pylon_http::DataError>,
    ) -> Result<(), pylon_http::DataError> {
        if !events
            .iter()
            .any(|e| self.encrypted_fields.contains_key(&e.entity))
        {
            return append(events);
        }
        let mut sealed = events.to_vec();
        for event in &mut sealed {
            self.seal_event(event)?;
        }
        append(&mut sealed)?;
        for (event, logged) in events.iter_mut().zip(&sealed) {
            event.seq = logged.seq;
        }
        Ok(())
    }

    /// Whether any entity declares an `encrypted()` field.
    pub(crate) fn has_encrypted_fields(&self) -> bool {
        !self.encrypted_fields.is_empty()
    }

    /// Whether `entity`'s change events carry sealed fields.
    pub(crate) fn seals_entity(&self, entity: &str) -> bool {
        self.encrypted_fields.contains_key(entity)
    }

    /// Encrypt the encrypted fields of `event`'s rows in place, as the
    /// entity tables store them. Events of entities without encrypted
    /// fields are left as they are.
    pub(crate) fn seal_event(
        &self,
        event: &mut pylon_sync::ChangeEvent,
    ) -> Result<(), pylon_http::DataError> {
        if !self.encrypted_fields.contains_key(&event.entity) {
            return Ok(());
        }
        let fields = &self.encrypted_fields[&event.entity];
        for row in [event.data.as_mut(), event.prev_data.as_mut()]
            .into_iter()
            .flatten()
        {
            // A row with no encrypted value needs no key, as on a write.
            let has_value = fields
                .iter()
                .any(|f| row.get(f).is_some_and(|v| !v.is_null()));
            if !has_value {
                continue;
            }
            *row = self
                .maybe_encrypt_row(&event.entity, None, row)
                .map_err(|e| pylon_http::DataError {
                    code: e.code,
                    message: e.message,
                })?;
        }
        Ok(())
    }

    /// Decrypt the encrypted fields of an event read back from the log
    /// (see [`Runtime::log_sealed`]). `None` when a value does not
    /// decrypt: read rules run on the event's rows, and ciphertext in
    /// place of a value could change their result. Readers treat the log
    /// as unreadable from that event on.
    pub(crate) fn open_logged_event(
        &self,
        mut event: pylon_sync::ChangeEvent,
    ) -> Option<pylon_sync::ChangeEvent> {
        let Some(fields) = self.encrypted_fields.get(&event.entity) else {
            return Some(event);
        };
        let rows = [event.data.as_mut(), event.prev_data.as_mut()];
        let sealed = rows.iter().flatten().any(|row| {
            fields.iter().any(|f| {
                row.get(f)
                    .and_then(|v| v.as_str())
                    .is_some_and(encryption::looks_encrypted)
            })
        });
        if !sealed {
            return Some(event);
        }
        let Some(key) = &self.encryption_key else {
            tracing::error!(
                "[encryption] A logged {} event holds encrypted values, and no key is configured",
                event.entity
            );
            return None;
        };
        let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        for row in rows.into_iter().flatten() {
            if let Err(e) = encryption::decrypt_row_fields(key, &event.entity, row, &field_refs) {
                tracing::error!(
                    "[encryption] Cannot decrypt logged event {} of {}: {e}",
                    event.seq,
                    event.entity
                );
                return None;
            }
        }
        Some(event)
    }

    /// Create the durable change log and its head row if they are missing,
    /// and return the head. Idempotent: opening the runtime calls it, and
    /// the boot wiring calls it again to read the head.
    ///
    /// A new head starts at the highest number the previous allocator
    /// used: `_pylon_change_seq` on SQLite, the `pylon_change_seq` sequence
    /// on Postgres. That number becomes the gap floor (see
    /// [`pylon_storage::change_log::Head`]), so cursors from before the
    /// upgrade stay valid. A Postgres database that still has the sequence
    /// and no head fails with `CHANGE_LOG_CUTOVER_REQUIRED` until `pylon
    /// migrate change-log` runs (see
    /// [`pylon_storage::change_log::pg_bootstrap`]).
    pub fn bootstrap_change_log(&self) -> Result<pylon_storage::change_log::Head, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            return pg
                .store
                .with_client(|c| {
                    pylon_storage::change_log::pg_bootstrap(
                        c,
                        pylon_storage::change_log::PgLegacy::Refuse,
                    )
                })
                .map_err(data_err_to_runtime);
        }
        let conn = self.lock_conn_pub()?;
        let read_legacy = || -> rusqlite::Result<i64> {
            let exists: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master \
                 WHERE type = 'table' AND name = '_pylon_change_seq')",
                [],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(0);
            }
            conn.query_row(
                "SELECT COALESCE((SELECT value FROM _pylon_change_seq WHERE id = 1), 0)",
                [],
                |row| row.get(0),
            )
        };
        let legacy = read_legacy().map_err(|e| RuntimeError {
            code: "SQLITE_CHANGE_LOG_BOOTSTRAP_FAILED".into(),
            message: format!("read _pylon_change_seq: {e}"),
        })?;
        pylon_storage::change_log::sqlite_bootstrap(&conn, legacy.max(0) as u64)
            .map_err(data_err_to_runtime)
    }

    /// Read the newest events from `pylon_change_log` that fit
    /// `max_bytes` (at most `limit`), ordered ASC. Used at boot to hydrate
    /// the in-memory ring. Reads newest first in pages and stops at the
    /// budget, so it never decodes the events the ring would drop.
    pub fn pg_change_log_load_recent(
        &self,
        limit: usize,
        max_bytes: usize,
    ) -> Vec<pylon_sync::ChangeEvent> {
        const PAGE: i64 = 256;
        let RuntimeBackend::Postgres(pg) = &self.backend else {
            return Vec::new();
        };
        let result: Result<Vec<pylon_sync::ChangeEvent>, pylon_http::DataError> =
            pg.store.with_client(|c| {
                let mut newest_first = Vec::new();
                let mut bytes = 0usize;
                let mut before = i64::MAX;
                'pages: while newest_first.len() < limit {
                    let rows = c
                        .query(
                            "SELECT seq, entity, row_id, kind, data, prev_data, ts \
                             FROM pylon_change_log WHERE seq < $1 ORDER BY seq DESC LIMIT $2",
                            &[&before, &PAGE.min((limit - newest_first.len()) as i64)],
                        )
                        .map_err(|e| pylon_http::DataError {
                            code: "PG_CHANGE_LOG_LOAD_FAILED".into(),
                            message: e.to_string(),
                        })?;
                    let Some(last) = rows.last() else { break };
                    before = last.try_get(0).unwrap_or(i64::MIN);
                    // Newest first: an event that is malformed or does not
                    // decrypt ends the load, so the ring holds no event
                    // older than one it is missing. A pull that needs it
                    // reads the log and reports it unreadable.
                    for r in &rows {
                        let Some(ev) =
                            pg_row_to_change_event(r).and_then(|ev| self.open_logged_event(ev))
                        else {
                            break 'pages;
                        };
                        bytes += pylon_sync::event_bytes(&ev);
                        if bytes > max_bytes && !newest_first.is_empty() {
                            break 'pages;
                        }
                        newest_first.push(ev);
                    }
                }
                newest_first.reverse();
                Ok(newest_first)
            });
        result.unwrap_or_default()
    }

    /// Read events with `seq > since` from `pylon_change_log`, oldest
    /// first, at most `limit`, stopping before an event that is malformed
    /// or does not decrypt. A backend mismatch or query failure is
    /// `Unavailable`; such an event as the first one after `since` is
    /// `Unreadable`. See [`pylon_sync::ChangeLogStore::pull_range`].
    pub fn pg_change_log_pull_range(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<pylon_sync::ChangeEvent>, pylon_sync::StoreReadError> {
        use pylon_sync::StoreReadError;
        let RuntimeBackend::Postgres(pg) = &self.backend else {
            return Err(StoreReadError::Unavailable);
        };
        let mut unreadable = false;
        let result: Result<Vec<pylon_sync::ChangeEvent>, pylon_http::DataError> =
            pg.store.with_client(|c| {
                // The sizes come first, so a page of large rows is not read
                // whole. The first event is always in the page.
                let rows = c
                    .query(
                        "WITH page AS ( \
                             SELECT seq, ROW_NUMBER() OVER (ORDER BY seq) AS n, \
                                    SUM(COALESCE(pg_column_size(data), 0) \
                                        + COALESCE(pg_column_size(prev_data), 0)) \
                                        OVER (ORDER BY seq) AS running \
                             FROM (SELECT seq, data, prev_data FROM pylon_change_log \
                                   WHERE seq > $1 ORDER BY seq LIMIT $2) next \
                         ) \
                         SELECT l.seq, l.entity, l.row_id, l.kind, l.data, l.prev_data, l.ts \
                         FROM page JOIN pylon_change_log l USING (seq) \
                         WHERE page.n = 1 OR page.running <= $3 ORDER BY l.seq",
                        &[&(since as i64), &(limit as i64), &MAX_LOG_PAGE_BYTES],
                    )
                    .map_err(|e| pylon_http::DataError {
                        code: "PG_CHANGE_LOG_PULL_FAILED".into(),
                        message: e.to_string(),
                    })?;
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    let Some(event) =
                        pg_row_to_change_event(&r).and_then(|ev| self.open_logged_event(ev))
                    else {
                        // Serve the events before it; a read that starts
                        // at it reports it.
                        if !out.is_empty() {
                            break;
                        }
                        unreadable = true;
                        return Err(pylon_http::DataError {
                            code: "CHANGE_LOG_UNREADABLE".into(),
                            message: format!(
                                "logged event {} is malformed or does not decrypt",
                                r.try_get::<_, i64>(0).unwrap_or_default()
                            ),
                        });
                    };
                    out.push(event);
                }
                Ok(out)
            });
        result.map_err(|e| {
            tracing::error!("[change_log] range read failed: {}", e.message);
            if unreadable {
                StoreReadError::Unreadable
            } else {
                StoreReadError::Unavailable
            }
        })
    }

    /// Which rows the logged events after `since` changed. See
    /// [`pylon_sync::ChangeLogStore::pull_changed_rows`].
    pub fn pg_change_log_changed_rows(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<pylon_sync::ChangedRow>, pylon_sync::StoreReadError> {
        let RuntimeBackend::Postgres(pg) = &self.backend else {
            return Err(pylon_sync::StoreReadError::Unavailable);
        };
        let result: Result<_, pylon_http::DataError> = pg.store.with_client(|c| {
            let rows = c
                .query(
                    "SELECT seq, entity, row_id FROM pylon_change_log \
                     WHERE seq > $1 ORDER BY seq ASC LIMIT $2",
                    &[&(since as i64), &(limit as i64)],
                )
                .map_err(|e| pylon_http::DataError {
                    code: "PG_CHANGE_LOG_PULL_FAILED".into(),
                    message: e.to_string(),
                })?;
            Ok(rows
                .iter()
                .map(|r| pylon_sync::ChangedRow {
                    seq: r.get::<_, i64>(0) as u64,
                    entity: r.get(1),
                    row_id: r.get(2),
                })
                .collect())
        });
        result.map_err(|e| {
            tracing::error!("[change_log] range read failed: {}", e.message);
            pylon_sync::StoreReadError::Unavailable
        })
    }

    /// The key that seals page cursors. See
    /// [`pylon_sync::ChangeLogStore::cursor_key`].
    pub(crate) fn change_log_cursor_key(&self) -> Result<[u8; 32], RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            return pg
                .store
                .with_client(pylon_storage::change_log::pg_cursor_key)
                .map_err(data_err_to_runtime);
        }
        Ok(pylon_storage::change_log::sqlite_cursor_key(
            &*self.lock_read_conn()?,
        )?)
    }

    /// Remove the rows from the logged events of a purged user. See
    /// [`pylon_sync::ChangeLogStore::redact`].
    pub(crate) fn redact_change_log(
        &self,
        redaction: &pylon_sync::LogRedaction<'_>,
    ) -> Result<u64, RuntimeError> {
        use pylon_storage::change_log as log;
        let mut redacted = 0;
        // Again after each pass: a write that began before the purge can log
        // an event during one.
        for _ in 0..MAX_REDACT_PASSES {
            let found = match self.pg_backend() {
                Some(pg) => pg.store.with_client(|c| log::pg_redactable(c, redaction)),
                None => log::sqlite_redactable(&*self.lock_read_conn()?, redaction),
            }?;
            if found.is_empty() {
                return Ok(redacted);
            }
            match self.pg_backend() {
                Some(pg) => redacted += pg.store.with_client(|c| log::pg_redact(c, &found))?,
                None => {
                    for batch in found.chunks(log::REDACT_BATCH) {
                        redacted += log::sqlite_redact(&*self.lock_conn_pub()?, batch)?;
                    }
                }
            }
        }
        Err(RuntimeError {
            code: "CHANGE_LOG_REDACT_INCOMPLETE".into(),
            message: "new changes of the user kept arriving; run the purge again".into(),
        })
    }

    /// The last number any server committed to `pylon_change_log`, and how
    /// many redactions ran. `None` on a backend mismatch or a failed read.
    /// See [`pylon_sync::ChangeLogStore::head`].
    pub fn pg_change_log_head(&self) -> Option<(u64, u64)> {
        let RuntimeBackend::Postgres(pg) = &self.backend else {
            return None;
        };
        let result: Result<(i64, i64), pylon_http::DataError> = pg.store.with_client(|c| {
            c.query_one(
                "SELECT seq, COALESCE((SELECT redactions FROM pylon_change_state \
                 WHERE id = 1), 0) FROM pylon_change_head WHERE id = 1",
                &[],
            )
            .map(|row| (row.get(0), row.get(1)))
            .map_err(|e| pylon_http::DataError {
                code: "PG_CHANGE_HEAD_READ_FAILED".into(),
                message: e.to_string(),
            })
        });
        match result {
            Ok((seq, redactions)) => Some((seq.max(0) as u64, redactions.max(0) as u64)),
            Err(e) => {
                tracing::warn!("[change_log] head read failed: {}", e.message);
                None
            }
        }
    }

    /// Prune `pylon_change_log` to the newest events that fit both
    /// bounds in `retain`. Same semantics as
    /// [`Runtime::sqlite_change_log_prune`]. One statement: the CTE finds
    /// the cutoff with a running `SUM` over `seq DESC` (reading at most
    /// `retain.events + 1` rows) and the DELETE runs in the same
    /// statement. A row's size is its stored size: `pg_column_size` of
    /// the JSONB columns (after TOAST compression) plus `entity`,
    /// `row_id`, and `kind`, the same columns the SQLite prune counts.
    pub fn pg_change_log_prune(
        &self,
        retain: change_log_pruner::RetainBounds,
    ) -> Result<change_log_pruner::PruneOutcome, RuntimeError> {
        let RuntimeBackend::Postgres(pg) = &self.backend else {
            return Ok(Default::default());
        };
        let (max_events, max_bytes, scan) = retain.sql_params();
        pg.store
            .with_client(|c| {
                let row = c
                    .query_one(
                        "WITH recent AS ( \
                             SELECT seq, \
                                    SUM(size) OVER (ORDER BY seq DESC ROWS UNBOUNDED PRECEDING) AS running, \
                                    ROW_NUMBER() OVER (ORDER BY seq DESC) AS rn \
                             FROM ( \
                                 SELECT seq, \
                                        COALESCE(pg_column_size(data), 0) \
                                        + COALESCE(pg_column_size(prev_data), 0) \
                                        + octet_length(entity) + octet_length(row_id) \
                                        + octet_length(kind) AS size \
                                 FROM pylon_change_log ORDER BY seq DESC LIMIT $3 \
                             ) newest \
                         ), \
                         marked AS ( \
                             SELECT seq, running, \
                                    (rn > $1 OR (rn > 1 AND running > $2)) AS dropped \
                             FROM recent \
                         ), \
                         cut AS ( \
                             SELECT MAX(seq) FILTER (WHERE dropped) AS cutoff, \
                                    COUNT(*) FILTER (WHERE NOT dropped) AS kept_events, \
                                    COALESCE(MAX(running) FILTER (WHERE NOT dropped), 0)::BIGINT AS kept_bytes \
                             FROM marked \
                         ), \
                         deleted AS ( \
                             DELETE FROM pylon_change_log \
                             WHERE seq <= (SELECT cutoff FROM cut) \
                             RETURNING 1 \
                         ) \
                         SELECT (SELECT COUNT(*) FROM deleted), kept_events, kept_bytes FROM cut",
                        &[&max_events, &max_bytes, &scan],
                    )
                    .map_err(|e| pylon_http::DataError {
                        code: "PG_CHANGE_LOG_PRUNE_FAILED".into(),
                        message: e.to_string(),
                    })?;
                let deleted: i64 = row.get(0);
                let kept_events: i64 = row.get(1);
                let kept_bytes: i64 = row.get(2);
                Ok(change_log_pruner::PruneOutcome {
                    deleted: deleted.max(0) as u64,
                    kept_events: kept_events.max(0) as u64,
                    kept_bytes: kept_bytes.max(0) as u64,
                })
            })
            .map_err(data_err_to_runtime)
    }

    /// Has any event for the named entity been persisted?
    pub fn pg_change_log_has_entity(&self, entity: &str) -> bool {
        let RuntimeBackend::Postgres(pg) = &self.backend else {
            return false;
        };
        pg.store
            .with_client(|c| {
                let row = c
                    .query_opt(
                        "SELECT 1 FROM pylon_change_log WHERE entity = $1 LIMIT 1",
                        &[&entity],
                    )
                    .map_err(|e| pylon_http::DataError {
                        code: "PG_CHANGE_LOG_HAS_ENTITY_FAILED".into(),
                        message: e.to_string(),
                    })?;
                Ok::<bool, pylon_http::DataError>(row.is_some())
            })
            .unwrap_or(false)
    }

    /// Prune `_pylon_change_log` to the newest events that fit both
    /// bounds in `retain`: at most `retain.events` events, and at most
    /// `retain.bytes` bytes of stored event data. Whichever bound deletes
    /// more wins. The newest event is always kept, even when it alone is
    /// over the byte bound. Runs from the persister thread on a
    /// low-frequency tick.
    ///
    /// A row's size is the stored length of `data` and `prev_data` plus
    /// `entity`, `row_id`, and `kind`. `length()` of a column reads the
    /// size from the record header, so the scan does not read the
    /// payloads. `timestamp` is left out on purpose: it is stored after
    /// the payloads, and reading it walks their overflow pages (measured:
    /// 40x slower on 200 KB rows).
    ///
    /// The cutoff is found on a read connection (a WAL snapshot), so the
    /// scan does not block mutations. Only the `DELETE` takes
    /// `write_conn`. Events committed after the snapshot have higher
    /// seqs than the cutoff and are never deleted by this tick.
    ///
    /// Semantics: a client whose cursor falls behind the kept window
    /// gets `ResyncRequired` from `/api/sync/pull` and rehydrates from
    /// entity snapshots. Larger bounds trade disk for a longer
    /// disconnect window.
    pub fn sqlite_change_log_prune(
        &self,
        retain: change_log_pruner::RetainBounds,
    ) -> Result<change_log_pruner::PruneOutcome, RuntimeError> {
        let (max_events, max_bytes, scan) = retain.sql_params();
        let (cutoff, kept_events, kept_bytes): (Option<i64>, i64, i64) = {
            let conn = self.lock_read_conn()?;
            conn.query_row(
                "WITH recent AS ( \
                     SELECT seq, \
                            SUM(size) OVER (ORDER BY seq DESC ROWS UNBOUNDED PRECEDING) AS running, \
                            ROW_NUMBER() OVER (ORDER BY seq DESC) AS rn \
                     FROM ( \
                         SELECT seq, \
                                COALESCE(length(data), 0) + COALESCE(length(prev_data), 0) \
                                + length(entity) + length(row_id) + length(kind) AS size \
                         FROM _pylon_change_log ORDER BY seq DESC LIMIT ?3 \
                     ) \
                 ), \
                 marked AS ( \
                     SELECT seq, running, (rn > ?1 OR (rn > 1 AND running > ?2)) AS dropped \
                     FROM recent \
                 ) \
                 SELECT MAX(CASE WHEN dropped THEN seq END), \
                        COALESCE(SUM(CASE WHEN dropped THEN 0 ELSE 1 END), 0), \
                        COALESCE(MAX(CASE WHEN dropped THEN NULL ELSE running END), 0) \
                 FROM marked",
                rusqlite::params![max_events, max_bytes, scan],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| RuntimeError {
                code: "SQLITE_CHANGE_LOG_PRUNE_FAILED".into(),
                message: format!("find cutoff: {e}"),
            })?
        };
        let mut outcome = change_log_pruner::PruneOutcome {
            deleted: 0,
            kept_events: kept_events.max(0) as u64,
            kept_bytes: kept_bytes.max(0) as u64,
        };
        let Some(cutoff) = cutoff else {
            return Ok(outcome);
        };
        let sb = self.sqlite_backend()?;
        let conn = sb.write_conn.lock().map_err(|e| RuntimeError {
            code: "SQLITE_LOCK_FAILED".into(),
            message: format!("write_conn lock poisoned: {e}"),
        })?;
        let deleted = conn
            .execute(
                "DELETE FROM _pylon_change_log WHERE seq <= ?1",
                rusqlite::params![cutoff],
            )
            .map_err(|e| RuntimeError {
                code: "SQLITE_CHANGE_LOG_PRUNE_FAILED".into(),
                message: format!("DELETE: {e}"),
            })?;
        outcome.deleted = deleted as u64;
        Ok(outcome)
    }

    /// Page counts of the SQLite database file: `(file_bytes,
    /// free_bytes)`. `free_bytes` is space inside the file that pruned
    /// or deleted rows left behind. SQLite reuses it for new writes, but
    /// the file does not shrink without `VACUUM`. `None` for Postgres.
    pub fn sqlite_page_usage(&self) -> Option<(u64, u64)> {
        let conn = self.lock_read_conn().ok()?;
        let pragma = |name: &str| -> Option<u64> {
            conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, i64>(0))
                .ok()
                .map(|v| v.max(0) as u64)
        };
        let page_size = pragma("page_size")?;
        Some((
            pragma("page_count")? * page_size,
            pragma("freelist_count")? * page_size,
        ))
    }

    /// Return `true` when `_pylon_change_log` already has at least
    /// one event for the named entity. Used by the boot-time seed
    /// loop to decide PER ENTITY whether to skip seeding. A binary
    /// "any persisted event" gate (the original v0.3.224 shape)
    /// silently broke every entity added to the manifest after the
    /// database had any writes — the new entity's pre-existing rows
    /// never got Insert events into the log. Per-entity gating closes
    /// that gap.
    pub fn sqlite_change_log_has_entity(&self, entity: &str) -> bool {
        let conn = match self.lock_read_conn() {
            Ok(c) => c,
            Err(_) => return false,
        };
        conn.query_row(
            "SELECT 1 FROM _pylon_change_log WHERE entity = ?1 LIMIT 1",
            rusqlite::params![entity],
            |row| row.get::<_, i64>(0),
        )
        .is_ok()
    }

    /// Read the newest events from `_pylon_change_log` that fit
    /// `max_bytes` (at most `limit`), oldest-first. Used at boot to
    /// hydrate the in-memory ring buffer. Rows are decoded newest first
    /// and the read stops at the budget, so it never decodes the events
    /// the ring would drop.
    pub fn sqlite_change_log_load_recent(
        &self,
        limit: usize,
        max_bytes: usize,
    ) -> Vec<pylon_sync::ChangeEvent> {
        let conn = match self.lock_read_conn() {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        let mut stmt = match conn.prepare(
            "SELECT seq, entity, row_id, kind, data, prev_data, timestamp \
             FROM _pylon_change_log ORDER BY seq DESC LIMIT ?1",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map(rusqlite::params![limit as i64], change_log_row_map) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        // Newest first: an event that cannot be read or is malformed or
        // does not decrypt ends the load, as on Postgres.
        pylon_sync::newest_within(
            rows.map_while(|row| {
                row.ok()
                    .flatten()
                    .and_then(|event| self.open_logged_event(event))
            }),
            max_bytes,
        )
    }

    /// Read persisted change-log events with `seq > since`, oldest first,
    /// at most `limit`, stopping before an event that is malformed or does
    /// not decrypt. A query failure is `Unavailable`; such an event as the
    /// first one after `since` is `Unreadable`. See
    /// [`pylon_sync::ChangeLogStore::pull_range`].
    pub fn sqlite_change_log_pull_range(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<pylon_sync::ChangeEvent>, pylon_sync::StoreReadError> {
        use pylon_sync::StoreReadError;
        let unavailable = |e: &dyn std::fmt::Display| {
            tracing::error!("[change_log] range read failed: {e}");
            StoreReadError::Unavailable
        };
        let conn = self.lock_read_conn().map_err(|e| unavailable(&e.message))?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, entity, row_id, kind, data, prev_data, timestamp \
                 FROM _pylon_change_log WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
            )
            .map_err(|e| unavailable(&e))?;
        let rows = stmt
            .query_map(
                rusqlite::params![since as i64, limit as i64],
                change_log_row_map,
            )
            .map_err(|e| unavailable(&e))?;
        let mut out = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let Some(event) = row
                .map_err(|e| unavailable(&e))?
                .and_then(|event| self.open_logged_event(event))
            else {
                // Serve the events before it; a read that starts at it
                // reports it.
                if !out.is_empty() {
                    break;
                }
                tracing::error!(
                    "[change_log] the logged event after {since} is malformed or does not decrypt"
                );
                return Err(StoreReadError::Unreadable);
            };
            bytes += pylon_sync::event_bytes(&event) as i64;
            out.push(event);
            if bytes >= MAX_LOG_PAGE_BYTES {
                break;
            }
        }
        Ok(out)
    }

    /// Which rows the logged events after `since` changed. See
    /// [`pylon_sync::ChangeLogStore::pull_changed_rows`].
    pub fn sqlite_change_log_changed_rows(
        &self,
        since: u64,
        limit: usize,
    ) -> Result<Vec<pylon_sync::ChangedRow>, pylon_sync::StoreReadError> {
        let unavailable = |e: &dyn std::fmt::Display| {
            tracing::error!("[change_log] range read failed: {e}");
            pylon_sync::StoreReadError::Unavailable
        };
        let conn = self.lock_read_conn().map_err(|e| unavailable(&e.message))?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT seq, entity, row_id FROM _pylon_change_log \
                 WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
            )
            .map_err(|e| unavailable(&e))?;
        let rows = stmt
            .query_map(rusqlite::params![since as i64, limit as i64], |r| {
                Ok(pylon_sync::ChangedRow {
                    seq: r.get::<_, i64>(0)? as u64,
                    entity: r.get(1)?,
                    row_id: r.get(2)?,
                })
            })
            .map_err(|e| unavailable(&e))?;
        rows.collect::<Result<_, _>>().map_err(|e| unavailable(&e))
    }

    /// Filesystem path to the SQLite database, if this runtime is file-backed.
    /// Returns `None` for in-memory runtimes AND Postgres runtimes (no local
    /// file). Used by the server bootstrap to derive companion paths
    /// (session store, change log persistence) without requiring the caller
    /// to pass them in.
    pub fn db_path(&self) -> Option<String> {
        if self.is_in_memory {
            return None;
        }
        match &self.backend {
            RuntimeBackend::Sqlite(sb) => sb.path.clone(),
            RuntimeBackend::Postgres(_) => None,
        }
    }

    /// The shared Postgres connection pool, when this runtime is
    /// Postgres-backed. The auxiliary auth backends check connections out of
    /// this same pool instead of each opening a dedicated one, so an app's
    /// steady-state footprint is the pool size plus the scheduler-leader
    /// session, not the pool size plus one connection per auth backend.
    /// `None` for SQLite / in-memory runtimes.
    pub fn pg_shared_pool(&self) -> Option<std::sync::Arc<pylon_storage::pg_datastore::PgPool>> {
        match &self.backend {
            RuntimeBackend::Postgres(pg) => Some(pg.store.shared_pool()),
            RuntimeBackend::Sqlite(_) => None,
        }
    }

    /// Drop every row from every entity table. Intended for test harnesses
    /// that call `/api/__test__/reset` between cases; refuses to run on
    /// anything but an in-memory database.
    ///
    /// Does NOT drop the tables themselves — schema stays, indexes stay,
    /// triggers stay. Just truncates user data + the change log.
    pub fn reset_for_tests(&self) -> Result<(), RuntimeError> {
        if !self.is_in_memory() {
            return Err(RuntimeError {
                code: "RESET_REFUSED".into(),
                message: "reset_for_tests is only available on in-memory databases".into(),
            });
        }
        let conn = self.lock_write_conn()?;
        let entity_names: Vec<String> = self.entities.values().map(|e| e.name.clone()).collect();
        for name in entity_names {
            let sql = format!("DELETE FROM {}", quote_ident(&name));
            let _ = conn.execute(&sql, []);
            // Also clear any FTS5 shadow table if present.
            let fts_sql = format!("DELETE FROM {}", quote_ident(&format!("{name}_fts")));
            let _ = conn.execute(&fts_sql, []);
        }
        let _ = conn.execute("DELETE FROM _pylon_crdt_snapshots", []);
        for table in crate::loro_store::ROW_SIDE_TABLES {
            let _ = conn.execute(&format!("DELETE FROM {table}"), []);
        }
        self.crdt_store().clear_cache();
        Ok(())
    }

    /// Create an in-memory SQLite-backed runtime (useful for tests and
    /// benchmarks). For Postgres-backed equivalents, use `open_postgres`
    /// with a test-cluster URL.
    pub fn in_memory(manifest: AppManifest) -> Result<Self, RuntimeError> {
        let conn = Connection::open_in_memory().map_err(|e| RuntimeError {
            code: "RUNTIME_OPEN_FAILED".into(),
            message: format!("Failed to open in-memory database: {e}"),
        })?;
        Self::from_connection(conn, manifest, true)
    }

    fn from_connection(
        conn: Connection,
        mut manifest: AppManifest,
        is_in_memory: bool,
    ) -> Result<Self, RuntimeError> {
        // Apply the production pragma set on the write connection. Fatal
        // on boot — a silent pragma miss here means subsequent ops have
        // no busy_timeout and would hang on any lock contention.
        tune_runtime_connection(&conn, is_in_memory).map_err(|e| RuntimeError {
            code: "PRAGMA_INIT_FAILED".into(),
            message: format!("pragma init on write connection: {e}"),
        })?;

        ensure_connection_entity(&mut manifest);
        ensure_cron_lease_entity(&mut manifest);
        ensure_org_entities(&mut manifest);
        ensure_agent_generation_entity(&mut manifest);
        manifest.ensure_relation_indexes();
        force_vector_fields_server_only(&mut manifest);
        validate_manifest_org_roles(&manifest)?;
        validate_encrypted_fields(&manifest)?;
        validate_connections(&manifest)?;
        validate_llm(&manifest)?;
        retention::rules_from_manifest(&manifest)?;
        validate_search_fields(&manifest)?;
        // Encryption key + connections requirement check must run
        // BEFORE schema init — a manifest declaring connections
        // without a key shouldn't even reach the CREATE TABLE step.
        let encryption_key_early = load_encryption_key()?;
        validate_connection_encryption_present(&manifest, &encryption_key_early)?;
        // Build entity lookup map.
        let entities: HashMap<String, ManifestEntity> = manifest
            .entities
            .iter()
            .map(|e| (e.name.clone(), e.clone()))
            .collect();

        // Create tables for all entities.
        for entity in &manifest.entities {
            let fields: Vec<String> = entity
                .fields
                .iter()
                .map(|f| {
                    let col_type = match f.field_type.as_str() {
                        "int" => "INTEGER",
                        "float" => "REAL",
                        "bool" => "INTEGER",
                        _ => "TEXT",
                    };
                    let not_null = if f.optional { "" } else { " NOT NULL" };
                    let unique = if f.unique { " UNIQUE" } else { "" };
                    format!("{} {col_type}{not_null}{unique}", quote_ident(&f.name))
                })
                .collect();

            let mut cols = vec!["\"id\" TEXT PRIMARY KEY NOT NULL".to_string()];
            cols.extend(fields);
            let sql = format!(
                "CREATE TABLE IF NOT EXISTS {} ({})",
                quote_ident(&entity.name),
                cols.join(", ")
            );
            conn.execute(&sql, []).map_err(|e| RuntimeError {
                code: "SCHEMA_INIT_FAILED".into(),
                message: format!("Failed to create table {}: {e}", entity.name),
            })?;
            // Framework tables (`_Connection`, `_CronLease`) never go
            // through `pylon schema push`, so a column a later release
            // adds would be missing on an existing table.
            if entity.name.starts_with('_') {
                add_missing_framework_columns_sqlite(&conn, entity)?;
            }

            // Create indexes.
            for idx in &entity.indexes {
                let unique_kw = if idx.unique { "UNIQUE " } else { "" };
                let quoted_fields: Vec<String> =
                    idx.fields.iter().map(|f| quote_ident(f)).collect();
                let idx_sql = format!(
                    "CREATE {unique_kw}INDEX IF NOT EXISTS {} ON {} ({})",
                    quote_ident(&idx.name),
                    quote_ident(&entity.name),
                    quoted_fields.join(", ")
                );
                conn.execute(&idx_sql, []).ok();
            }

            // Create an FTS5 virtual table over all text-ish fields so clients
            // can do full-text search via the `$search` query operator.
            //
            // Fields that look like "string" / "richtext" / "text" are indexed,
            // except secret fields and fields marked `unsearchable()`.
            // The FTS table is a contentless external-content table pointed at
            // the entity table, so SQLite keeps it consistent via triggers we
            // install below.
            let text_fields = auto_fts_fields(&manifest, entity);
            let fts_name = format!("{}_fts", entity.name);
            // Columns of the FTS table as it exists on disk (empty = no
            // table). Migrations only ALTER the entity table, so when the
            // manifest's text-field set changes the FTS table keeps its old
            // shape — it must be rebuilt here or writes crash: a SQLite
            // table-rebuild migration drops the sync triggers with the
            // table, this startup path then recreates them against the
            // CURRENT field list, and the first INSERT dies with
            // "table <Entity>_fts has no column named <newField>"
            // (hit live: Batch gained `backgrounds`).
            let existing_fts_cols: Vec<String> = conn
                .prepare(&format!("PRAGMA table_info({})", quote_ident(&fts_name)))
                .ok()
                .map(|mut stmt| {
                    stmt.query_map([], |row| row.get::<_, String>(1))
                        .map(|rows| rows.filter_map(Result::ok).collect())
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            let drop_fts = |conn: &Connection| {
                for suffix in ["ai", "ad", "au"] {
                    let _ = conn.execute(
                        &format!(
                            "DROP TRIGGER IF EXISTS {}",
                            quote_ident(&format!("{fts_name}_{suffix}"))
                        ),
                        [],
                    );
                }
                let _ = conn.execute(
                    &format!("DROP TABLE IF EXISTS {}", quote_ident(&fts_name)),
                    [],
                );
            };
            if text_fields.is_empty() {
                // Entity no longer has text columns — retire any leftover
                // index so $search doesn't join (and triggers don't write) a
                // stale table.
                if !existing_fts_cols.is_empty() {
                    drop_fts(&conn);
                }
            } else {
                let mut desired_sorted: Vec<&str> = text_fields.clone();
                desired_sorted.sort_unstable();
                let mut existing_sorted: Vec<&str> =
                    existing_fts_cols.iter().map(String::as_str).collect();
                existing_sorted.sort_unstable();
                let stale = !existing_fts_cols.is_empty() && existing_sorted != desired_sorted;
                if stale {
                    drop_fts(&conn);
                }
                // Backfill whenever the table is (re)created this boot: after
                // a stale rebuild the index must reflect existing rows, and on
                // an empty fresh table the rebuild is a no-op.
                let needs_backfill = stale || existing_fts_cols.is_empty();

                let quoted_cols: Vec<String> = text_fields.iter().map(|f| quote_ident(f)).collect();
                let fts_sql = format!(
                    "CREATE VIRTUAL TABLE IF NOT EXISTS {} USING fts5({}, content={}, content_rowid='rowid')",
                    quote_ident(&fts_name),
                    quoted_cols.join(", "),
                    quote_ident(&entity.name),
                );
                // FTS5 may not be compiled in; ignore errors so those builds
                // still work (queries using $search will return empty).
                let fts_ok = conn.execute(&fts_sql, []).is_ok();

                if fts_ok {
                    if needs_backfill {
                        // External-content rebuild: repopulate the index from
                        // the entity table it points at.
                        let rebuild = format!(
                            "INSERT INTO {ftb}({ftb}) VALUES('rebuild')",
                            ftb = quote_ident(&fts_name),
                        );
                        if let Err(e) = conn.execute(&rebuild, []) {
                            tracing::warn!(
                                "[fts] failed to rebuild index for {}: {e}",
                                entity.name
                            );
                        }
                    }
                    // Sync triggers: keep FTS index current on INSERT/UPDATE/DELETE.
                    //
                    // Subtle bug fixed: the trigger NAME must be built from
                    // the raw `fts_name` + suffix and THEN quoted once.
                    // Previously this code quoted `fts_name` first and then
                    // appended `_ai`/`_ad`/`_au` AFTER the closing quote,
                    // producing invalid SQL like `"foo_fts"_ai`. The
                    // `.ok()` after execute silently ate the error, so the
                    // triggers were never created and FTS stayed out of
                    // sync on writes.
                    let tbl = quote_ident(&entity.name);
                    let ftb = quote_ident(&fts_name);
                    let cols_list = quoted_cols.join(", ");
                    let new_list: Vec<String> = text_fields
                        .iter()
                        .map(|f| format!("new.{}", quote_ident(f)))
                        .collect();
                    let old_list: Vec<String> = text_fields
                        .iter()
                        .map(|f| format!("old.{}", quote_ident(f)))
                        .collect();

                    let trigger_ai = quote_ident(&format!("{}_ai", fts_name));
                    let trigger_ad = quote_ident(&format!("{}_ad", fts_name));
                    let trigger_au = quote_ident(&format!("{}_au", fts_name));

                    // Triggers are DROPped and recreated every boot (not
                    // IF NOT EXISTS): their column lists are baked into the
                    // trigger body, so a leftover trigger from an older
                    // manifest silently stops indexing new text fields.
                    let trigger_ins = format!(
                        "CREATE TRIGGER {trigger_ai} AFTER INSERT ON {tbl} BEGIN \
                         INSERT INTO {ftb}(rowid, {cols_list}) VALUES (new.rowid, {new_vals}); END",
                        new_vals = new_list.join(", "),
                    );
                    let trigger_del = format!(
                        "CREATE TRIGGER {trigger_ad} AFTER DELETE ON {tbl} BEGIN \
                         INSERT INTO {ftb}({ftb}, rowid, {cols_list}) VALUES('delete', old.rowid, {old_vals}); END",
                        old_vals = old_list.join(", "),
                    );
                    let trigger_upd = format!(
                        "CREATE TRIGGER {trigger_au} AFTER UPDATE ON {tbl} BEGIN \
                         INSERT INTO {ftb}({ftb}, rowid, {cols_list}) VALUES('delete', old.rowid, {old_vals}); \
                         INSERT INTO {ftb}(rowid, {cols_list}) VALUES (new.rowid, {new_vals}); END",
                        new_vals = new_list.join(", "),
                        old_vals = old_list.join(", "),
                    );
                    // Log failures instead of silently dropping — FTS going
                    // stale should be visible to operators.
                    for (label, trigger_name, sql) in [
                        ("ai", &trigger_ai, &trigger_ins),
                        ("ad", &trigger_ad, &trigger_del),
                        ("au", &trigger_au, &trigger_upd),
                    ] {
                        let _ = conn.execute(&format!("DROP TRIGGER IF EXISTS {trigger_name}"), []);
                        if let Err(e) = conn.execute(sql, []) {
                            tracing::warn!(
                                "[fts] failed to create {label} trigger for {}: {e}",
                                entity.name
                            );
                        }
                    }
                }
            }
        }

        // Open read-only connection pool for file-backed databases.
        // In-memory databases cannot share connections, so the pool stays empty
        // and reads fall back to the write connection.
        let db_path = conn.path().filter(|p| !p.is_empty()).map(|p| p.to_string());

        let read_pool = if let Some(ref path) = db_path {
            let pool = pylon_storage::pool::ConnectionPool::new(READ_POOL_SIZE);
            for _ in 0..READ_POOL_SIZE {
                let read_conn = Connection::open_with_flags(
                    path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                        | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .map_err(|e| RuntimeError {
                    code: "POOL_OPEN_FAILED".into(),
                    message: format!("Failed to open read connection: {e}"),
                })?;
                // Read-pool connection: fatal on tune failure too. If
                // the write conn tuned cleanly but a read-pool conn
                // doesn't, we'd ship a partially-tuned pool where some
                // queries hang on busy and others don't — clearer to
                // fail boot than to debug at 3 AM.
                tune_runtime_connection(&read_conn, false).map_err(|e| RuntimeError {
                    code: "PRAGMA_INIT_FAILED".into(),
                    message: format!("pragma init on read pool connection: {e}"),
                })?;
                pool.add(read_conn);
            }
            Some(pool)
        } else {
            // In-memory DB — no separate read connections possible.
            None
        };

        // Sidecar table for CRDT snapshots — created always so toggling
        // `crdt: true` on an entity post-deploy doesn't need a migration.
        crate::loro_store::ensure_sidecar(&conn).map_err(|e| RuntimeError {
            code: "CRDT_SIDECAR_FAILED".into(),
            message: format!("create CRDT sidecar table: {e}"),
        })?;
        crate::fn_calls::ensure_sqlite(&conn).map_err(|e| RuntimeError {
            code: "FN_CALLS_BOOTSTRAP_FAILED".into(),
            message: format!("create _pylon_fn_calls: {e}"),
        })?;
        crate::after_edit::ensure_table_sqlite(&conn).map_err(|e| RuntimeError {
            code: "AFTER_EDIT_BOOTSTRAP_FAILED".into(),
            message: e,
        })?;

        let crdt_fields = entities
            .iter()
            .map(|(name, entity)| (name.clone(), resolve_crdt_fields(entity)))
            .collect();
        let encrypted_fields = encryption_field_map(&entities);
        let encryption_key = encryption_key_early;
        let crdt_private_entities = crdt_privacy::sqlite(&conn, &manifest)?;
        let rt = Self {
            backend: RuntimeBackend::Sqlite(SqliteBackend {
                write_conn: Mutex::new(conn),
                read_pool,
                crdt: crate::loro_store::LoroStore::new(),
                path: db_path,
            }),
            manifest: Arc::new(manifest),
            entities,
            crdt_fields,
            crdt_private_entities,
            is_in_memory,
            studio_config_path: RwLock::new(None),
            studio_entry_path: RwLock::new(None),
            encryption_key,
            encrypted_fields,
            connection_manager: std::sync::OnceLock::new(),
            change_capture: std::sync::OnceLock::new(),
            search_builds: Mutex::new(std::collections::HashSet::new()),
        };
        // Every write logs its change in its own transaction, so the log
        // and its head must exist before the first write.
        rt.bootstrap_change_log()?;
        rt.reconcile_search_indexes_on_open();
        Ok(rt)
    }

    /// Bring each CRDT row's doc in line with the row, once per SQLite
    /// database (the server runs it in the background after it starts).
    /// Server updates (`ctx.db.update`, a shard's entity writes) changed the
    /// row but not the doc until `update_with_conn` patched both, and a
    /// client's next push wrote the doc's older values over the row; rows
    /// from before inserts seeded a doc have none.
    ///
    /// - A row with no doc gets one from its values.
    /// - A row with a doc: a field the doc does not hold takes the row's
    ///   value; register, text, list, and tree fields take the row's values
    ///   where they differ; a counter the doc held writes its total into
    ///   the row (a server write stored its increment there).
    ///
    /// Each field applies on its own: one the doc cannot take is logged and
    /// skipped. Progress is recorded per entity after each page of rows, so
    /// a restart resumes; an entity that is not CRDT now loses its
    /// progress, so it is read again if it becomes CRDT later.
    pub fn reconcile_crdt_docs(&self) -> Result<(), RuntimeError> {
        self.reconcile_crdt_docs_in_pages(RECONCILE_BATCH)
    }

    fn reconcile_crdt_docs_in_pages(&self, page_size: usize) -> Result<(), RuntimeError> {
        if self.is_postgres() {
            return Ok(());
        }
        let crdt_entities: Vec<&ManifestEntity> =
            self.manifest.entities.iter().filter(|e| e.crdt).collect();
        let err = |what: &str, e: &dyn std::fmt::Display| RuntimeError {
            code: "CRDT_RECONCILE_FAILED".into(),
            message: format!("{what}: {e}"),
        };
        {
            let conn = self.lock_write_conn()?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS _pylon_crdt_reconcile (
                    entity TEXT PRIMARY KEY,
                    last_id TEXT NOT NULL,
                    done INTEGER NOT NULL DEFAULT 0,
                    version INTEGER NOT NULL DEFAULT 0
                )",
            )
            .map_err(|e| err("create _pylon_crdt_reconcile", &e))?;
            let has_version: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_info('_pylon_crdt_reconcile')
                                     WHERE name = 'version')",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| err("read _pylon_crdt_reconcile", &e))?;
            if !has_version {
                conn.execute_batch(
                    "ALTER TABLE _pylon_crdt_reconcile
                       ADD COLUMN version INTEGER NOT NULL DEFAULT 0",
                )
                .map_err(|e| err("add the reconcile version", &e))?;
            }
            // Progress from an earlier version of these rules: that entity
            // runs again from its first row.
            conn.execute(
                "DELETE FROM _pylon_crdt_reconcile WHERE version < ?1",
                [RECONCILE_VERSION],
            )
            .map_err(|e| err("clear _pylon_crdt_reconcile", &e))?;
            let recorded: Vec<String> = {
                let mut stmt = conn
                    .prepare("SELECT entity FROM _pylon_crdt_reconcile")
                    .map_err(|e| err("read _pylon_crdt_reconcile", &e))?;
                let rows = stmt
                    .query_map([], |r| r.get(0))
                    .map_err(|e| err("read _pylon_crdt_reconcile", &e))?;
                rows.collect::<Result<_, _>>()
                    .map_err(|e| err("read _pylon_crdt_reconcile", &e))?
            };
            for entity in recorded {
                if !crdt_entities.iter().any(|e| e.name == entity) {
                    conn.execute(
                        "DELETE FROM _pylon_crdt_reconcile WHERE entity = ?1",
                        [&entity],
                    )
                    .map_err(|e| err("clear _pylon_crdt_reconcile", &e))?;
                }
            }
        }
        let (mut seeded, mut fixed, mut skipped) = (0usize, 0usize, 0usize);
        for ent in &crdt_entities {
            let fields = self.crdt_fields_for(ent)?;
            // Text ids only (every id the runtime writes): the page moves
            // past each row it reads.
            let page = format!(
                "SELECT * FROM {} WHERE typeof(\"id\") = 'text' AND \"id\" > ?1
                 ORDER BY \"id\" LIMIT {page_size}",
                quote_ident(&ent.name)
            );
            loop {
                // The write lock is taken per page, so the app's own writes
                // go on between pages.
                let conn = self.lock_write_conn()?;
                let (mut last_id, done): (String, bool) = conn
                    .query_row(
                        "SELECT last_id, done FROM _pylon_crdt_reconcile WHERE entity = ?1",
                        [&ent.name],
                        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
                    )
                    .or_else(|e| match e {
                        rusqlite::Error::QueryReturnedNoRows => Ok((String::new(), false)),
                        e => Err(e),
                    })
                    .map_err(|e| err("read _pylon_crdt_reconcile", &e))?;
                if done {
                    break;
                }
                with_write_tx(self, &conn, || -> Result<(), RuntimeError> {
                    let rows: Vec<serde_json::Value> = {
                        let mut stmt = conn
                            .prepare_cached(&page)
                            .map_err(|e| err(&format!("read {}", ent.name), &e))?;
                        let rows = stmt
                            .query_map([&last_id], |r| Ok(row_to_json(r, &ent.fields)))
                            .map_err(|e| err(&format!("read {}", ent.name), &e))?;
                        rows.collect::<Result<_, _>>()
                            .map_err(|e| err(&format!("read {}", ent.name), &e))?
                    };
                    for mut row in rows {
                        let Some(id) = row.get("id").and_then(|v| v.as_str()).map(str::to_string)
                        else {
                            continue;
                        };
                        last_id = id.clone();
                        // The row as the doc holds it: JSON parsed, encrypted
                        // fields still encrypted.
                        parse_json_fields_in_row(ent, &mut row);
                        parse_crdt_containers_in_row(&fields, &mut row);
                        let has_doc = self
                            .crdt_store()
                            .has_snapshot(&conn, &ent.name, &id)
                            .map_err(|e| err("read snapshots", &e))?;
                        if has_doc {
                            let (changed, failed) =
                                self.reconcile_crdt_doc(&conn, ent, &id, &fields, &row)?;
                            fixed += changed as usize;
                            skipped += failed;
                        } else {
                            seeded += 1;
                            skipped += self.seed_crdt_doc(&conn, &ent.name, &id, &fields, &row);
                        }
                    }
                    let done = no_rows_after(&last_id, &conn, &page)?;
                    conn.execute(
                        "INSERT INTO _pylon_crdt_reconcile (entity, last_id, done, version)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (entity) DO UPDATE SET
                            last_id = excluded.last_id, done = excluded.done,
                            version = excluded.version",
                        rusqlite::params![ent.name, last_id, done as i64, RECONCILE_VERSION],
                    )
                    .map_err(|e| err("record the reconcile", &e))?;
                    Ok(())
                })?;
            }
        }
        if seeded + fixed + skipped > 0 {
            tracing::info!(
                "[crdt] {seeded} CRDT doc(s) created from their rows, {fixed} brought in line; \
                 {skipped} field(s) could not be"
            );
        }
        Ok(())
    }

    /// Whether the one-time reconcile has not yet reached row `id` of
    /// `entity` (its doc may still miss a server update).
    fn crdt_reconcile_pending(&self, conn: &Connection, entity: &str, id: &str) -> bool {
        // An in-memory database has no rows from before this build.
        if self.is_in_memory() {
            return false;
        }
        let progress = conn.query_row(
            "SELECT last_id, done FROM _pylon_crdt_reconcile
              WHERE entity = ?1 AND version >= ?2",
            rusqlite::params![entity, RECONCILE_VERSION],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)),
        );
        match progress {
            Ok((_, true)) => false,
            Ok((last_id, false)) => id > last_id.as_str(),
            // No progress yet, or no table yet: nothing reached.
            Err(_) => true,
        }
    }

    /// Before a client reads a CRDT row's doc: a row with no doc gets one
    /// from its values, a doc without a field the row holds takes the row's
    /// value, and a row the one-time reconcile has not reached has its
    /// register and text fields brought in line with the row. The client
    /// then starts from those values, so its own edits come after them. A
    /// write transaction only when something changes.
    pub(crate) fn prepare_crdt_doc_for_read(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
    ) -> Result<(), RuntimeError> {
        let has_doc = self
            .crdt_store()
            .has_snapshot(conn, &ent.name, id)
            .map_err(|e| RuntimeError {
                code: e.code_or("CRDT_SNAPSHOT_FAILED"),
                message: format!("read the snapshot of {} {id}: {e}", ent.name),
            })?;
        if has_doc && !self.crdt_reconcile_pending(conn, &ent.name, id) {
            let fields = self.crdt_fields_for(ent)?;
            let values = self.crdt_missing_values(conn, ent, id, &fields)?;
            if values.is_empty() {
                return Ok(());
            }
            return with_write_tx(self, conn, || {
                self.apply_fields(conn, &ent.name, id, &fields, values);
                Ok(())
            });
        }
        let fields = self.crdt_fields_for(ent)?;
        let Some(row) = self.crdt_row_for_doc(conn, ent, id, &fields)? else {
            return Ok(());
        };
        let values = if has_doc {
            // The fields the doc lacks, then the register and text fields
            // that differ from the row.
            let held = self
                .crdt_store()
                .held_fields(conn, &ent.name, id, &fields)
                .map_err(|e| RuntimeError {
                    code: e.code_or("CRDT_SNAPSHOT_FAILED"),
                    message: format!("read the doc of {} {id}: {e}", ent.name),
                })?;
            let mut values = missing_values(&fields, &held, &row);
            for (name, value) in
                self.crdt_doc_differences(conn, &ent.name, id, &fields, &row, false)?
            {
                if !values.iter().any(|(n, _)| *n == name) {
                    values.push((name, value));
                }
            }
            values
        } else {
            seed_values(&fields, &row)
        };
        if values.is_empty() {
            return Ok(());
        }
        with_write_tx(self, conn, || {
            self.apply_fields(conn, &ent.name, id, &fields, values);
            Ok(())
        })
    }

    /// Before a client reads a Postgres CRDT row's doc: the doc takes the
    /// row's values it lacks (a row with no doc gets one), so the client
    /// starts from them and its own edits come after (as on SQLite,
    /// `prepare_crdt_doc_for_read`). The values are read first; a write
    /// transaction only when the doc changes.
    pub(crate) fn pg_prepare_crdt_doc_for_read(
        &self,
        ent: &ManifestEntity,
        id: &str,
    ) -> Result<(), pylon_http::DataError> {
        let Some(pg) = self.pg_backend() else {
            return Ok(());
        };
        let fields = self
            .crdt_fields_for(ent)
            .map_err(|e| pylon_http::DataError {
                code: e.code,
                message: e.message,
            })?;
        let err = |e: loro_store::LoroStoreError| pylon_http::DataError {
            code: e.code_or("CRDT_SNAPSHOT_FAILED"),
            message: format!("read the doc of {} {id}: {e}", ent.name),
        };
        // The cached doc is checked against the stored version first (another
        // process may have written it), then its complete mark.
        let (needs_seed, token) =
            pg.store
                .with_client(|c| -> Result<(bool, _), pylon_http::DataError> {
                    let held = pg
                        .crdt
                        .held_fields(c, &ent.name, id, &fields)
                        .map_err(err)?;
                    let token = pg.crdt.cache_token(&ent.name, id);
                    if held.is_some() && pg.crdt.is_complete(&ent.name, id) {
                        return Ok((false, token));
                    }
                    if held.as_ref().is_some_and(|h| h.len() == fields.len()) {
                        return Ok((false, token));
                    }
                    let Some(mut row) = pylon_storage::pg_tx_store::tx_get_by_id(c, &ent.name, id)?
                    else {
                        return Ok((false, token));
                    };
                    parse_json_fields_in_row(ent, &mut row);
                    parse_crdt_containers_in_row(&fields, &mut row);
                    let needs_seed = match held {
                        None => true,
                        Some(held) => !missing_values(&fields, &held, &row).is_empty(),
                    };
                    Ok((needs_seed, token))
                })?;
        if !needs_seed {
            // Later reads skip the row until the doc leaves the cache.
            pg.crdt.mark_complete(&ent.name, id, token);
            return Ok(());
        }
        pg.store
            .with_transaction_raw(|tx| -> Result<bool, pylon_http::DataError> {
                pg.crdt
                    .seed_missing_fields(tx, &ent.name, id, &fields, |c| {
                        pg_row_for_doc(c, ent, &fields, id)
                    })
                    .map_err(|e| pylon_http::DataError {
                        code: e.code_or("CRDT_APPLY_FAILED"),
                        message: format!("seed the doc of {} {id}: {e}", ent.name),
                    })
            })?;
        // A read before the seed cached the doc as it was.
        pg.crdt.evict(&ent.name, id);
        Ok(())
    }

    /// Before a client's update is imported into a row's doc: whether the
    /// row has a doc, and, when the one-time reconcile has not reached the
    /// row, the doc's values now (see `reconcile_crdt_push`).
    pub(crate) fn prepare_crdt_doc_for_push(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
    ) -> Result<(bool, Option<serde_json::Value>), RuntimeError> {
        let has_doc = self
            .crdt_store()
            .has_snapshot(conn, &ent.name, id)
            .map_err(|e| RuntimeError {
                code: e.code_or("CRDT_APPLY_FAILED"),
                message: format!("read the snapshot of {} {id}: {e}", ent.name),
            })?;
        if has_doc {
            // A doc left partial by an older build takes the row's values
            // it lacks first, as a read does.
            let values = self.crdt_missing_values(conn, ent, id, fields)?;
            self.apply_fields(conn, &ent.name, id, fields, values);
        }
        if !has_doc || !self.crdt_reconcile_pending(conn, &ent.name, id) {
            return Ok((has_doc, None));
        }
        let before = self
            .crdt_store()
            .project(conn, &ent.name, id, fields)
            .map_err(|e| RuntimeError {
                code: e.code_or("CRDT_APPLY_FAILED"),
                message: format!("read the doc of {} {id}: {e}", ent.name),
            })?;
        Ok((has_doc, Some(before)))
    }

    /// After a client's update was imported into a row the one-time
    /// reconcile has not reached: the register and text fields the update
    /// left as they were (`before`) take the row's values where they
    /// differ. A field the client changed keeps the client's value.
    pub(crate) fn reconcile_crdt_push(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
        before: &serde_json::Value,
    ) -> Result<(), RuntimeError> {
        let Some(row) = self.crdt_row_for_doc(conn, ent, id, fields)? else {
            return Ok(());
        };
        let after = self
            .crdt_store()
            .project(conn, &ent.name, id, fields)
            .map_err(|e| RuntimeError {
                code: e.code_or("CRDT_APPLY_FAILED"),
                message: format!("read the doc of {} {id}: {e}", ent.name),
            })?;
        let null = serde_json::Value::Null;
        let values: Vec<(String, serde_json::Value)> = self
            .crdt_doc_differences(conn, &ent.name, id, fields, &row, false)?
            .into_iter()
            .filter(|(name, _)| {
                same_json_value(
                    before.get(name).unwrap_or(&null),
                    after.get(name).unwrap_or(&null),
                )
            })
            .collect();
        self.apply_fields(conn, &ent.name, id, fields, values);
        Ok(())
    }

    /// After a client's update was imported into a row that had no doc:
    /// the fields the update did not set take the row's values, and a
    /// counter adds the row's total (the client counted from an empty
    /// doc). `touched` is what the update set, when it could be read;
    /// otherwise a field the doc holds counts as set.
    pub(crate) fn fill_crdt_doc_from_row(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
        touched: Option<&[String]>,
    ) -> Result<(), RuntimeError> {
        let Some(row) = self.crdt_row_for_doc(conn, ent, id, fields)? else {
            return Ok(());
        };
        let set: Vec<String> = match touched {
            Some(touched) => touched.to_vec(),
            None => self
                .crdt_store()
                .held_fields(conn, &ent.name, id, fields)
                .map_err(|e| RuntimeError {
                    code: e.code_or("CRDT_APPLY_FAILED"),
                    message: format!("read the doc of {} {id}: {e}", ent.name),
                })?,
        };
        let values = fill_values(fields, &row, &set);
        self.apply_fields(conn, &ent.name, id, fields, values);
        Ok(())
    }

    /// Write `corrections` (see [`crdt_container_corrections`]) into the
    /// SQLite row, in the caller's transaction.
    fn write_crdt_corrections(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        corrections: &serde_json::Value,
    ) -> Result<(), RuntimeError> {
        let Some(obj) = corrections.as_object() else {
            return Ok(());
        };
        let mut sets = Vec::with_capacity(obj.len());
        let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::with_capacity(obj.len() + 1);
        for (i, (key, val)) in obj.iter().enumerate() {
            sets.push(format!("{} = ?{}", quote_ident(key), i + 1));
            values.push(json_to_sql_typed(ent, key, val));
        }
        values.push(Box::new(id.to_string()));
        let sql = format!(
            "UPDATE {} SET {} WHERE \"id\" = ?{}",
            quote_ident(&ent.name),
            sets.join(", "),
            values.len()
        );
        let params: Vec<&dyn rusqlite::types::ToSql> = values.iter().map(|v| v.as_ref()).collect();
        conn.execute(&sql, params.as_slice())
            .map(|_| ())
            .map_err(|e| RuntimeError {
                code: sqlite_write_code(&e, "UPDATE_FAILED").into(),
                message: format!("store the CRDT values of {} {id}: {e}", ent.name),
            })
    }

    /// Before a server write patches a row's CRDT doc: a row with no doc
    /// (from before inserts seeded one) gets one from its current values
    /// first, or the patch would make a doc holding only the written fields,
    /// and a client's next push would project the rest (a counter as 0, a
    /// list as empty) into the row; a doc without a field the row holds
    /// takes the row's value.
    fn seed_missing_crdt_doc(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
    ) -> Result<(), RuntimeError> {
        let has_doc = self
            .crdt_store()
            .has_snapshot(conn, &ent.name, id)
            .map_err(|e| RuntimeError {
                code: e.code_or("CRDT_APPLY_FAILED"),
                message: format!("read the snapshot of {} {id}: {e}", ent.name),
            })?;
        if !has_doc {
            if let Some(row) = self.crdt_row_for_doc(conn, ent, id, fields)? {
                self.seed_crdt_doc(conn, &ent.name, id, fields, &row);
            }
        } else {
            let values = self.crdt_missing_values(conn, ent, id, fields)?;
            self.apply_fields(conn, &ent.name, id, fields, values);
        }
        Ok(())
    }

    /// The row's values for the fields its doc does not hold (see
    /// [`missing_values`]); empty when the doc holds every field. The row
    /// is read only when the doc lacks a field.
    fn crdt_missing_values(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
    ) -> Result<Vec<(String, serde_json::Value)>, RuntimeError> {
        let store = self.crdt_store();
        if store.is_complete(&ent.name, id) {
            return Ok(Vec::new());
        }
        let token = store.cache_token(&ent.name, id);
        let held = store
            .held_fields(conn, &ent.name, id, fields)
            .map_err(|e| RuntimeError {
                code: e.code_or("CRDT_SNAPSHOT_FAILED"),
                message: format!("read the doc of {} {id}: {e}", ent.name),
            })?;
        let values = if held.len() == fields.len() {
            Vec::new()
        } else {
            self.crdt_row_for_doc(conn, ent, id, fields)?
                .map(|row| missing_values(fields, &held, &row))
                .unwrap_or_default()
        };
        // Nothing to take: later reads skip the row until the doc leaves
        // the cache.
        if values.is_empty() {
            store.mark_complete(&ent.name, id, token);
        }
        Ok(values)
    }

    /// A CRDT row as its doc holds it: JSON and list fields parsed,
    /// encrypted fields still encrypted. None when the row does not exist.
    pub(crate) fn crdt_row_for_doc(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        let sql = format!("SELECT * FROM {} WHERE \"id\" = ?1", quote_ident(&ent.name));
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("read {} {id}: {e}", ent.name),
        })?;
        let row = match stmt.query_row([id], |r| Ok(row_to_json(r, &ent.fields))) {
            Ok(row) => row,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(e) => {
                return Err(RuntimeError {
                    code: "QUERY_FAILED".into(),
                    message: format!("read {} {id}: {e}", ent.name),
                })
            }
        };
        let mut row = row;
        parse_json_fields_in_row(ent, &mut row);
        parse_crdt_containers_in_row(fields, &mut row);
        Ok(Some(row))
    }

    /// Create a row's CRDT doc from its values, one field at a time. Returns
    /// the number of fields the doc could not take (logged).
    pub(crate) fn seed_crdt_doc(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
        row: &serde_json::Value,
    ) -> usize {
        self.apply_fields(conn, entity, id, fields, seed_values(fields, row))
    }

    /// Bring a row and its CRDT doc in line where they differ. Register,
    /// text, list, and tree fields take the row's values in the doc (every
    /// server write stored the value it set in the row). A counter's total
    /// is the doc's, written into the row: a server write stored its
    /// increment there. Returns whether anything changed, and how many
    /// fields the doc could not take.
    fn reconcile_crdt_doc(
        &self,
        conn: &Connection,
        ent: &ManifestEntity,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
        row: &serde_json::Value,
    ) -> Result<(bool, usize), RuntimeError> {
        use pylon_crdt::CrdtFieldKind as K;
        // A field the doc does not hold (a doc an older build left partial)
        // takes the row's value; a counter's total is compared only for the
        // counters the doc held (one it lacks is 0 in the doc, not in the
        // row).
        let held = self
            .crdt_store()
            .held_fields(conn, &ent.name, id, fields)
            .map_err(|e| RuntimeError {
                code: "CRDT_RECONCILE_FAILED".into(),
                message: format!("read the doc of {} {id}: {e}", ent.name),
            })?;
        let mut values = missing_values(fields, &held, row);
        for (name, value) in self.crdt_doc_differences(conn, &ent.name, id, fields, row, true)? {
            if !values.iter().any(|(n, _)| *n == name) {
                values.push((name, value));
            }
        }
        let wanted = values.len();
        let failed = self.apply_fields(conn, &ent.name, id, fields, values);
        let doc = self
            .crdt_store()
            .project(conn, &ent.name, id, fields)
            .map_err(|e| RuntimeError {
                code: "CRDT_RECONCILE_FAILED".into(),
                message: format!("read the doc of {} {id}: {e}", ent.name),
            })?;
        let zero = serde_json::json!(0);
        let totals: serde_json::Map<String, serde_json::Value> = fields
            .iter()
            .filter(|f| f.kind == K::Counter && held.contains(&f.name))
            .filter_map(|f| {
                let in_row = row.get(&f.name).filter(|v| !v.is_null()).unwrap_or(&zero);
                let in_doc = doc.get(&f.name).filter(|v| !v.is_null()).unwrap_or(&zero);
                (!same_json_value(in_row, in_doc)).then(|| (f.name.clone(), in_doc.clone()))
            })
            .collect();
        let rows_changed = !totals.is_empty();
        if rows_changed {
            self.write_crdt_corrections(conn, ent, id, &serde_json::Value::Object(totals))?;
            // The row changed: the afterEdit outbox, in this transaction.
            crate::after_edit::record_sqlite(conn, &self.manifest, &ent.name, id).map_err(|e| {
                RuntimeError {
                    code: "AFTER_EDIT_FAILED".into(),
                    message: e,
                }
            })?;
        }
        Ok((wanted > failed || rows_changed, failed))
    }

    /// A row's register and text fields (and list and tree fields, with
    /// `lists_and_trees`) whose values differ from its CRDT doc's, as
    /// `(field, row value)`. A null row value is empty text or an empty
    /// list; tree nodes compare in id order.
    fn crdt_doc_differences(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
        row: &serde_json::Value,
        lists_and_trees: bool,
    ) -> Result<Vec<(String, serde_json::Value)>, RuntimeError> {
        use pylon_crdt::CrdtFieldKind as K;
        let doc = self
            .crdt_store()
            .project(conn, entity, id, fields)
            .map_err(|e| RuntimeError {
                code: "CRDT_RECONCILE_FAILED".into(),
                message: format!("read the doc of {entity} {id}: {e}"),
            })?;
        let null = serde_json::Value::Null;
        let empty_text = serde_json::json!("");
        let empty_list = serde_json::json!([]);
        let mut values = Vec::new();
        for f in fields {
            let (want, have) = (
                row.get(&f.name).unwrap_or(&null),
                doc.get(&f.name).unwrap_or(&null),
            );
            let differs = match f.kind {
                K::LwwString | K::LwwNumber | K::LwwBool | K::LwwJson => {
                    !same_json_value(want, have)
                }
                K::Text => !same_json_value(
                    if want.is_null() { &empty_text } else { want },
                    if have.is_null() { &empty_text } else { have },
                ),
                K::List | K::MovableList if lists_and_trees => !same_json_value(
                    if want.is_null() { &empty_list } else { want },
                    if have.is_null() { &empty_list } else { have },
                ),
                K::Tree if lists_and_trees => !same_json_value(
                    &tree_for_compare(if want.is_null() { &empty_list } else { want }),
                    &tree_for_compare(if have.is_null() { &empty_list } else { have }),
                ),
                K::ProseMirror if lists_and_trees => !same_json_value(want, have),
                K::Counter | K::List | K::MovableList | K::Tree | K::ProseMirror => false,
            };
            if differs {
                let value = match f.kind {
                    K::Text if want.is_null() => empty_text.clone(),
                    K::List | K::MovableList | K::Tree if want.is_null() => empty_list.clone(),
                    _ => want.clone(),
                };
                values.push((f.name.clone(), value));
            }
        }
        Ok(values)
    }

    /// Patch each `(field, value)` into the row's doc on its own; a value
    /// the doc cannot take is logged and skipped, and the doc is reloaded
    /// from its stored snapshot. Returns the number skipped.
    fn apply_fields(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
        fields: &[pylon_crdt::CrdtField],
        values: Vec<(String, serde_json::Value)>,
    ) -> usize {
        match self
            .crdt_store()
            .apply_seed_fields(conn, entity, id, fields, values)
        {
            Ok(failed) => {
                for (name, e) in &failed {
                    tracing::warn!("[crdt] {entity} {id}: field {name} not set in its doc: {e}");
                }
                if !failed.is_empty() {
                    // Reloaded from the stored snapshot, which holds the
                    // fields that went in.
                    self.crdt_store().evict(entity, id);
                }
                failed.len()
            }
            Err(e) => {
                self.crdt_store().evict(entity, id);
                tracing::warn!("[crdt] {entity} {id}: doc not brought in line with its row: {e}");
                1
            }
        }
    }

    /// Build the search index (`_facet_bitmap` rows, `_fts_<Entity>`, and
    /// an index for each sortable field) for every searchable entity whose
    /// index is missing or was built for a different `search:` config,
    /// from the rows already in its table. Opening a runtime does this;
    /// call it again after writing rows outside the runtime.
    pub fn ensure_search_indexes(&self) -> Result<(), RuntimeError> {
        self.reconcile_search_indexes().map(|_| ())
    }

    /// Return a reference to the app manifest.
    /// Encrypt every field in `data` declared `encrypted: true` for
    /// the given entity. Called on the WRITE side
    /// (insert/update) before the row hits the backend store.
    ///
    /// Returns an unmodified clone when the entity has no encrypted
    /// fields (the common case). On encryption failure (no key
    /// configured but encrypted fields present, or AEAD primitive
    /// rejection), returns a `RuntimeError` so the write surfaces
    /// `ENCRYPTION_FAILED` instead of silently writing plaintext.
    pub(crate) fn maybe_encrypt_row(
        &self,
        entity: &str,
        row_id: Option<&str>,
        data: &serde_json::Value,
    ) -> Result<serde_json::Value, RuntimeError> {
        let fields = match self.encrypted_fields.get(entity) {
            Some(f) => f,
            None => return Ok(data.clone()),
        };
        let key = match &self.encryption_key {
            Some(k) => k,
            None => {
                return Err(RuntimeError {
                    code: "ENCRYPTION_NOT_CONFIGURED".into(),
                    message: format!(
                        "Entity \"{entity}\" has encrypted fields but PYLON_ENCRYPTION_KEY is not set."
                    ),
                });
            }
        };
        let mut out = data.clone();
        let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        encryption::encrypt_row_fields(key, entity, row_id, &mut out, &field_refs).map_err(
            |e| RuntimeError {
                code: "ENCRYPTION_FAILED".into(),
                message: e.to_string(),
            },
        )?;
        Ok(out)
    }

    /// Canonical write-preprocessing pipeline shared across every runtime
    /// write entry point (SQLite direct/tx, Postgres direct/transact/tx):
    ///
    /// 1. Look up entity metadata (`ENTITY_NOT_FOUND` if `require_entity`
    ///    and unknown; otherwise pass `data` through untouched).
    /// 2. Validate `maxLength` against plaintext values before encryption.
    /// 1. Validate that every field name exists in the entity schema.
    /// 2. Refuse the NUL character, which Postgres cannot store, and
    ///    validate `maxLength` against plaintext UTF-8 lengths.
    /// 3. Canonicalize `datetime` fields to UTC RFC 3339.
    /// 4. Encrypt `encrypted: true` fields via AEAD.
    /// 5. Validate `vector(dims)` field shapes and finiteness.
    ///
    /// `row_id` is the row an update writes. An insert passes `None`; its
    /// row holds the id ([`Self::with_id_for_encryption`]).
    pub(crate) fn prepare_write_payload<'a>(
        &self,
        entity: &str,
        row_id: Option<&str>,
        data: &'a serde_json::Value,
        require_entity: bool,
    ) -> Result<std::borrow::Cow<'a, serde_json::Value>, RuntimeError> {
        let ent = if require_entity {
            self.require_entity(entity)?
        } else {
            match self.entities.get(entity) {
                Some(e) => e,
                None => return Ok(std::borrow::Cow::Borrowed(data)),
            }
        };
        if let Some(obj) = data.as_object() {
            for key in obj.keys() {
                if key != "id" {
                    validate_column_name(key, ent)?;
                }
            }
        }
        refuse_nul(ent, data)?;
        validate_field_lengths(ent, data)?;
        let mut current = match canonicalize_datetime_fields(ent, data) {
            Some(v) => std::borrow::Cow::Owned(v),
            None => std::borrow::Cow::Borrowed(data),
        };
        if self.encrypted_fields.contains_key(entity) {
            current = std::borrow::Cow::Owned(self.maybe_encrypt_row(entity, row_id, &current)?);
        }
        validate_vector_fields(ent, &current)?;
        Ok(current)
    }

    /// `data` with a new id, for an insert into an entity with encrypted
    /// fields: encryption binds each value to the id. `None` when nothing
    /// needs to change.
    pub(crate) fn with_id_for_encryption(
        &self,
        entity: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        if !self.encrypted_fields.contains_key(entity) || !data.is_object() {
            return Ok(None);
        }
        let id = resolve_or_generate_id(data)?;
        let mut row = data.clone();
        row["id"] = serde_json::Value::String(id);
        Ok(Some(row))
    }

    /// Read-boundary row normalization, called on every read path
    /// (get_by_id, list, list_after, lookup, query_filtered, transact
    /// pre-snapshots) for BOTH storage engines:
    ///
    ///  1. decrypt every field declared `encrypted: true` (plaintext
    ///     values without an `enc:` prefix pass through, so rows
    ///     written before the field gained `encrypted: true` stay
    ///     readable);
    ///  2. parse `json`-typed fields from their stored serialized TEXT
    ///     form back into the real JSON value — callers (functions,
    ///     entity endpoints, serverData, sync events) never see the
    ///     string form.
    pub(crate) fn normalize_row_on_read(&self, entity: &str, row: &mut serde_json::Value) {
        if let (Some(fields), Some(key)) = (self.encrypted_fields.get(entity), &self.encryption_key)
        {
            let field_refs: Vec<&str> = fields.iter().map(String::as_str).collect();
            if let Err(e) = encryption::decrypt_row_fields(key, entity, row, &field_refs) {
                tracing::warn!(
                    "[encryption] Failed to decrypt encrypted fields on {entity}: {e}. \
                     Ciphertext returned as-is."
                );
            }
        }
        self.parse_json_fields_on_read(entity, row);
    }

    fn parse_json_fields_on_read(&self, entity: &str, row: &mut serde_json::Value) {
        if let Some(ent) = self.entities.get(entity) {
            parse_json_fields_in_row(ent, row);
            parse_vector_fields_in_row(ent, row);
        }
    }

    /// Re-encrypt every encrypted field value that is not sealed with the
    /// current key (v1 values and values sealed with a previous key) or not
    /// bound to its row.
    /// Reads `batch` rows at a time per entity.
    ///
    /// Each value is replaced only if it still holds the ciphertext that
    /// was read, so a concurrent write to the same field is never
    /// overwritten. Values that fail to decrypt are counted and left as
    /// they are. Rotation writes bypass the change log: the plaintext is
    /// unchanged, and encrypted fields are server-only.
    pub fn rotate_encrypted_fields(
        &self,
        batch: usize,
    ) -> Result<encryption::RotationReport, RuntimeError> {
        let mut report = encryption::RotationReport::default();
        let Some(key) = self.encryption_key.clone() else {
            return Ok(report);
        };
        let batch = batch.clamp(1, 10_000);
        let mut entities: Vec<(&String, &Vec<String>)> = self.encrypted_fields.iter().collect();
        entities.sort();
        for (entity, fields) in entities {
            let mut after: Option<String> = None;
            loop {
                let rows = self.list_after_stored(entity, after.as_deref(), batch)?;
                let Some(last) = rows.last() else { break };
                after = last.get("id").and_then(|v| v.as_str()).map(str::to_string);
                for row in &rows {
                    report.rows_scanned += 1;
                    let Some(id) = row.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    for field in fields {
                        let Some(old) = row.get(field).and_then(|v| v.as_str()) else {
                            continue;
                        };
                        if !key.needs_reseal(old, entity, field, Some(id)) {
                            continue;
                        }
                        let plain = match key.decrypt(old, entity, field, Some(id)) {
                            Ok(p) => p,
                            Err(e) => {
                                tracing::warn!(
                                    "[encryption] cannot rotate {entity}.{field} on {id}: {e}"
                                );
                                report.failed += 1;
                                continue;
                            }
                        };
                        let new = key.encrypt(&plain, entity, field, Some(id)).map_err(|e| {
                            RuntimeError {
                                code: "ENCRYPTION_FAILED".into(),
                                message: e.to_string(),
                            }
                        })?;
                        if self.replace_stored_value(entity, id, field, old, &new)? {
                            report.rotated += 1;
                        } else {
                            // Written concurrently; the new value was sealed
                            // with the current key by that write.
                            report.skipped_changed += 1;
                        }
                    }
                }
                if rows.len() < batch {
                    break;
                }
            }
        }
        self.rotate_change_log(&key, batch, &mut report)?;
        Ok(report)
    }

    /// Re-encrypt the sealed fields of logged events (see
    /// [`Runtime::log_sealed`]) that are not sealed with the current key.
    /// A pass covers the events logged before it started; later events
    /// are sealed with the current key. A log row is replaced only if it
    /// still holds what the pass read, so two passes with different keys
    /// cannot overwrite each other's values, and a row pruned meanwhile
    /// is skipped.
    fn rotate_change_log(
        &self,
        key: &encryption::EncryptionKey,
        batch: usize,
        report: &mut encryption::RotationReport,
    ) -> Result<(), RuntimeError> {
        if self.encrypted_fields.is_empty() || self.is_in_memory {
            return Ok(());
        }
        let entities: Vec<String> = self.encrypted_fields.keys().cloned().collect();
        let through = self.change_log_last_seq()?;
        let mut after = 0i64;
        loop {
            let rows = self.change_log_payloads(&entities, after, through, batch)?;
            let Some(last) = rows.last() else {
                break;
            };
            after = last.seq;
            let read = rows.len();
            for mut logged in rows {
                report.log_events_scanned += 1;
                let Some(fields) = self.encrypted_fields.get(&logged.entity) else {
                    continue;
                };
                let mut rotated = 0;
                for row in [logged.data.as_mut(), logged.prev.as_mut()]
                    .into_iter()
                    .flatten()
                {
                    rotated += rotate_sealed_values(key, &logged.entity, fields, row, report)?;
                }
                if rotated == 0 {
                    continue;
                }
                if self.replace_change_log_payload(&logged)? {
                    report.rotated += rotated;
                } else {
                    report.skipped_changed += 1;
                }
            }
            if read < batch {
                break;
            }
        }
        Ok(())
    }

    /// The highest number in the durable change log; 0 when it is empty.
    fn change_log_last_seq(&self) -> Result<i64, RuntimeError> {
        let failed = |e: String| RuntimeError {
            code: "CHANGE_LOG_READ_FAILED".into(),
            message: e,
        };
        if let Some(pg) = self.pg_backend() {
            return pg
                .store
                .with_client(|c| {
                    c.query_one("SELECT COALESCE(MAX(seq), 0) FROM pylon_change_log", &[])
                        .map(|row| row.get::<_, i64>(0))
                        .map_err(|e| pylon_http::DataError {
                            code: "CHANGE_LOG_READ_FAILED".into(),
                            message: e.to_string(),
                        })
                })
                .map_err(data_err_to_runtime);
        }
        self.lock_read_conn()?
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM _pylon_change_log",
                [],
                |row| row.get(0),
            )
            .map_err(|e| failed(e.to_string()))
    }

    /// Logged events of `entities` with `after < seq <= through`, in
    /// order, as stored.
    fn change_log_payloads(
        &self,
        entities: &[String],
        after: i64,
        through: i64,
        limit: usize,
    ) -> Result<Vec<LoggedPayload>, RuntimeError> {
        let failed = |e: String| RuntimeError {
            code: "CHANGE_LOG_READ_FAILED".into(),
            message: e,
        };
        if let Some(pg) = self.pg_backend() {
            return pg
                .store
                .with_client(|c| {
                    c.query(
                        "SELECT seq, entity, data, prev_data FROM pylon_change_log \
                         WHERE seq > $1 AND seq <= $2 AND entity = ANY($3) \
                         ORDER BY seq LIMIT $4",
                        &[&after, &through, &entities, &(limit as i64)],
                    )
                    .map(|rows| {
                        rows.iter()
                            .map(|r| {
                                let data: Option<serde_json::Value> = r.get(2);
                                let prev: Option<serde_json::Value> = r.get(3);
                                LoggedPayload {
                                    seq: r.get(0),
                                    entity: r.get(1),
                                    stored: StoredPayload::Json(data.clone(), prev.clone()),
                                    data,
                                    prev,
                                }
                            })
                            .collect()
                    })
                    .map_err(|e| pylon_http::DataError {
                        code: "CHANGE_LOG_READ_FAILED".into(),
                        message: e.to_string(),
                    })
                })
                .map_err(data_err_to_runtime);
        }
        let conn = self.lock_read_conn()?;
        let placeholders = (0..entities.len())
            .map(|i| format!("?{}", i + 4))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT seq, entity, data, prev_data FROM _pylon_change_log \
             WHERE seq > ?1 AND seq <= ?2 AND entity IN ({placeholders}) \
             ORDER BY seq LIMIT ?3"
        );
        let limit = limit as i64;
        let mut params: Vec<&dyn rusqlite::types::ToSql> = vec![&after, &through, &limit];
        for entity in entities {
            params.push(entity);
        }
        let mut stmt = conn.prepare(&sql).map_err(|e| failed(e.to_string()))?;
        let decode = |bytes: &Option<Vec<u8>>| -> rusqlite::Result<Option<serde_json::Value>> {
            bytes
                .as_deref()
                .map(serde_json::from_slice)
                .transpose()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
        };
        let rows = stmt
            .query_map(params.as_slice(), |r| {
                let data: Option<Vec<u8>> = r.get(2)?;
                let prev: Option<Vec<u8>> = r.get(3)?;
                Ok(LoggedPayload {
                    seq: r.get(0)?,
                    entity: r.get(1)?,
                    data: decode(&data)?,
                    prev: decode(&prev)?,
                    stored: StoredPayload::Bytes(data, prev),
                })
            })
            .map_err(|e| failed(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| failed(e.to_string()))
    }

    /// Write `logged`'s payload to its log row if the row still holds the
    /// payload it was read with. Returns whether it did.
    fn replace_change_log_payload(&self, logged: &LoggedPayload) -> Result<bool, RuntimeError> {
        let failed = |e: String| RuntimeError {
            code: "CHANGE_LOG_WRITE_FAILED".into(),
            message: e,
        };
        match &logged.stored {
            StoredPayload::Json(data, prev) => {
                let pg = self
                    .pg_backend()
                    .ok_or_else(|| failed("not Postgres".into()))?;
                pg.store
                    .with_client(|c| {
                        c.execute(
                            "UPDATE pylon_change_log SET data = $2, prev_data = $3 \
                             WHERE seq = $1 AND data IS NOT DISTINCT FROM $4 \
                             AND prev_data IS NOT DISTINCT FROM $5",
                            &[&logged.seq, &logged.data, &logged.prev, data, prev],
                        )
                        .map(|n| n == 1)
                        .map_err(|e| pylon_http::DataError {
                            code: "CHANGE_LOG_WRITE_FAILED".into(),
                            message: e.to_string(),
                        })
                    })
                    .map_err(data_err_to_runtime)
            }
            StoredPayload::Bytes(data, prev) => {
                let encode = |v: &Option<serde_json::Value>| {
                    v.as_ref()
                        .map(serde_json::to_vec)
                        .transpose()
                        .map_err(|e| failed(e.to_string()))
                };
                let (new_data, new_prev) = (encode(&logged.data)?, encode(&logged.prev)?);
                self.lock_conn_pub()?
                    .execute(
                        "UPDATE _pylon_change_log SET data = ?2, prev_data = ?3 \
                         WHERE seq = ?1 AND data IS ?4 AND prev_data IS ?5",
                        rusqlite::params![logged.seq, new_data, new_prev, data, prev],
                    )
                    .map(|n| n == 1)
                    .map_err(|e| failed(e.to_string()))
            }
        }
    }

    /// Rows in id order as stored: encrypted fields stay ciphertext and
    /// `json` fields stay serialized.
    fn list_after_stored(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            return pylon_http::DataStore::list_after(&pg.store, entity, after, limit)
                .map_err(data_err_to_runtime);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_read_conn()?;
        let table = quote_ident(entity);
        let (sql, params): (String, Vec<Box<dyn rusqlite::types::ToSql>>) = match after {
            Some(cursor) => (
                format!("SELECT * FROM {table} WHERE \"id\" > ?1 ORDER BY \"id\" LIMIT ?2"),
                vec![Box::new(cursor.to_string()), Box::new(limit as i64)],
            ),
            None => (
                format!("SELECT * FROM {table} ORDER BY \"id\" LIMIT ?1"),
                vec![Box::new(limit as i64)],
            ),
        };
        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            params.iter().map(|v| v.as_ref()).collect();
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare query: {e}"),
        })?;
        let rows = stmt
            .query_map(param_refs.as_slice(), |row| {
                Ok(row_to_json(row, &ent.fields))
            })
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Query failed: {e}"),
            })?;
        Ok(rows.flatten().collect())
    }

    /// Set `field` of row `id` to `new` only if it still equals `old`.
    /// Returns whether the row changed. On a `crdt: true` entity the
    /// row's CRDT document is patched in the same transaction, so it does
    /// not keep the old ciphertext.
    fn replace_stored_value(
        &self,
        entity: &str,
        id: &str,
        field: &str,
        old: &str,
        new: &str,
    ) -> Result<bool, RuntimeError> {
        let ent = self.require_entity(entity)?;
        if !ent.fields.iter().any(|f| f.name == field) {
            return Err(RuntimeError {
                code: "UNKNOWN_FIELD".into(),
                message: format!("{entity} has no field {field}"),
            });
        }
        let patch = serde_json::json!({ field: new });
        let query_err = |e: String| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("rotate {entity}.{field}: {e}"),
        };
        if let Some(pg) = self.pg_backend() {
            let table = pylon_storage::postgres::quote_ident_pub(entity);
            let column = pylon_storage::postgres::quote_ident_pub(field);
            if !ent.crdt {
                let sql =
                    format!("UPDATE {table} SET {column} = $1 WHERE id = $2 AND {column} = $3");
                return pg
                    .store
                    .with_transaction_raw(|tx| -> Result<bool, RuntimeError> {
                        let changed = tx
                            .execute(&sql, &[&new, &id, &old])
                            .map(|n| n == 1)
                            .map_err(|e| query_err(e.to_string()))?;
                        if changed {
                            // The afterEdit outbox, like every row write.
                            pylon_storage::pg_tx_store::record_after_edit(
                                tx,
                                &self.manifest,
                                entity,
                                id,
                            )
                            .map_err(data_err_to_runtime)?;
                        }
                        Ok(changed)
                    });
            }
            let crdt_fields = self.crdt_fields_for(ent)?;
            let select = format!("SELECT {column} FROM {table} WHERE id = $1 FOR UPDATE");
            let result = pg
                .store
                .with_transaction_raw(|tx| -> Result<bool, RuntimeError> {
                    // The document before the row, as every CRDT write.
                    pylon_storage::pg_tx_store::lock_crdt_row(tx, entity, id)
                        .map_err(|e| query_err(e.to_string()))?;
                    let current: Option<Option<String>> = tx
                        .query_opt(&select, &[&id])
                        .map_err(|e| query_err(e.to_string()))?
                        .map(|row| row.get(0));
                    if current.flatten().as_deref() != Some(old) {
                        return Ok(false);
                    }
                    pg_crdt_patch(&pg.crdt, tx, ent, &crdt_fields, id, &patch)
                        .map_err(|e| query_err(e.to_string()))?;
                    pylon_storage::pg_tx_store::tx_update(tx, &self.manifest, entity, id, &patch)
                        .map_err(data_err_to_runtime)
                });
            // The next read hydrates the document from what committed.
            pg.crdt.evict(entity, id);
            return result;
        }
        let conn = self.lock_write_conn()?;
        with_write_tx(self, &conn, || -> Result<bool, RuntimeError> {
            let select = format!(
                "SELECT {} FROM {} WHERE \"id\" = ?1",
                quote_ident(field),
                quote_ident(entity)
            );
            let current: Option<String> =
                match conn.query_row(&select, rusqlite::params![id], |r| r.get(0)) {
                    Ok(v) => v,
                    // Deleted since the read: nothing to rotate.
                    Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(false),
                    Err(e) => return Err(query_err(e.to_string())),
                };
            if current.as_deref() != Some(old) {
                return Ok(false);
            }
            // The normal update path: the SQL row and, on a CRDT entity,
            // the document. `new` is already ciphertext, so it is stored
            // as given.
            self.update_prepared_with_conn(&conn, entity, id, &patch)
        })
    }

    /// The loaded field-encryption key set, if any.
    pub(crate) fn encryption_key_for_test(&self) -> Option<encryption::EncryptionKey> {
        self.encryption_key.clone()
    }

    /// Lazy-init the shared ConnectionManager and return it.
    /// Codex P1 fix: the manager owns the state-token SQLite backend,
    /// which MUST be the same instance across HTTP routes and the
    /// function hook — otherwise tokens minted on auth-url don't
    /// exist when /callback runs.
    pub fn connection_manager(
        self: &std::sync::Arc<Self>,
    ) -> Option<std::sync::Arc<connections::ConnectionManager>> {
        self.connection_manager
            .get_or_init(|| {
                if self.manifest.connections.is_empty() {
                    return None;
                }
                let defs: Vec<connections::ConnectionDef> = self
                    .manifest
                    .connections
                    .iter()
                    .map(|c| connections::ConnectionDef {
                        name: c.name.clone(),
                        provider: c.provider.clone(),
                        scopes: c.scopes.clone(),
                        // validate_connections refused bad values at boot.
                        owner: connections::ConnectionOwner::parse(&c.owner).unwrap_or_default(),
                        kind: connections::ConnectionKind::parse(&c.kind).unwrap_or_default(),
                        fields: c.fields.clone(),
                    })
                    .collect();
                let state_backend: std::sync::Arc<dyn pylon_auth::OAuthStateBackend> =
                    match crate::oauth_backend::SqliteOAuthBackend::in_memory() {
                        Ok(b) => std::sync::Arc::new(b),
                        Err(e) => {
                            tracing::error!("[connections] failed to init state backend: {e}");
                            return None;
                        }
                    };
                Some(std::sync::Arc::new(connections::ConnectionManager::new(
                    defs,
                    self.encryption_key.clone(),
                    state_backend,
                )))
            })
            .clone()
    }

    pub fn manifest(&self) -> &AppManifest {
        self.manifest.as_ref()
    }

    /// Cheap shared handle to the manifest — an `Arc` refcount bump, not a deep
    /// clone. Use this where a caller needs to OWN an `Arc<AppManifest>` (e.g.
    /// the transactional-function store).
    pub fn manifest_arc(&self) -> Arc<AppManifest> {
        Arc::clone(&self.manifest)
    }

    /// Point the runtime at a `studio.config.json` written by the CLI.
    /// Subsequent `/studio` renders re-read this file from disk so dev
    /// edits to `studio.config.ts` take effect on refresh — no server
    /// restart needed.
    pub fn set_studio_config_path(&self, path: Option<PathBuf>) {
        if let Ok(mut guard) = self.studio_config_path.write() {
            *guard = path;
        }
    }

    /// Point the runtime at a bundled `studio.entry.js`. The HTTP layer
    /// serves this file at `/studio/extensions.js` (see
    /// `crates/runtime/src/server.rs`).
    pub fn set_studio_entry_path(&self, path: Option<PathBuf>) {
        if let Ok(mut guard) = self.studio_entry_path.write() {
            *guard = path;
        }
    }

    /// Load the current studio config from disk. Returns the default
    /// (empty) config when no file is configured or the file fails to
    /// parse — the Studio web shell falls back to sensible defaults
    /// in that case rather than rendering a blank screen.
    pub fn studio_config(&self) -> StudioConfig {
        let path = self.studio_config_path.read().ok().and_then(|g| g.clone());
        match path {
            Some(p) => match std::fs::read_to_string(&p) {
                Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
                Err(_) => StudioConfig::default(),
            },
            None => StudioConfig::default(),
        }
    }

    /// Read the bundled extensions JS, or `None` if not configured /
    /// missing on disk.
    pub fn studio_entry_bytes(&self) -> Option<Vec<u8>> {
        let path = self.studio_entry_path.read().ok().and_then(|g| g.clone())?;
        std::fs::read(&path).ok()
    }

    /// Expose the write connection mutex for transactional operations.
    /// SQLite-only — Postgres mode returns `NOT_SQLITE_BACKEND`. Callers
    /// that need a transaction on Postgres should use [`Runtime::transact_ops`]
    /// (via the `DataStore` trait), which routes to a real Postgres
    /// transaction inside `PostgresDataStore`.
    pub fn lock_conn_pub(&self) -> Result<std::sync::MutexGuard<'_, Connection>, RuntimeError> {
        self.lock_write_conn()
    }

    /// Return the number of read connections in the pool. Always 0 for
    /// in-memory SQLite (pool is empty by design) and for Postgres mode
    /// (the pool concept doesn't apply — `PostgresDataStore` manages its
    /// own connection internally).
    pub fn read_pool_size(&self) -> usize {
        match &self.backend {
            RuntimeBackend::Sqlite(sb) => sb.read_pool.as_ref().map_or(0, |p| p.max_size()),
            RuntimeBackend::Postgres(_) => 0,
        }
    }

    /// Return true if this runtime is backed by Postgres. Useful for
    /// SQLite-only fast-paths to early-exit cleanly.
    pub fn is_postgres(&self) -> bool {
        matches!(self.backend, RuntimeBackend::Postgres(_))
    }

    // -----------------------------------------------------------------------
    // CRDT helpers
    // -----------------------------------------------------------------------

    /// Borrow the resolved mapping for this runtime's immutable entity schema.
    /// Invalid annotations keep their original error until a caller uses them.
    pub(crate) fn crdt_fields_for(
        &self,
        ent: &ManifestEntity,
    ) -> Result<&[pylon_crdt::CrdtField], RuntimeError> {
        self.crdt_fields
            .get(&ent.name)
            .ok_or_else(|| RuntimeError {
                code: "ENTITY_NOT_FOUND".into(),
                message: format!("Entity '{}' not found", ent.name),
            })?
            .as_ref()
            .map(Vec::as_slice)
            .map_err(Clone::clone)
    }

    /// Roll back the write transaction on the SQLite write connection
    /// `conn`, and drop the CRDT docs it changed from the cache.
    pub(crate) fn rollback_write(&self, conn: &Connection) -> rusqlite::Result<()> {
        let rolled_back = conn.execute_batch("ROLLBACK");
        if let RuntimeBackend::Sqlite(sb) = &self.backend {
            sb.crdt.rolled_back();
        }
        rolled_back
    }

    /// Borrow the CRDT store. SQLite-only — Postgres mode does not yet
    /// support per-row CRDT snapshots at the runtime layer (CRDT
    /// broadcasts degrade to JSON change events).
    ///
    /// # Panics
    /// Panics on Postgres backend. Call sites that may run under either
    /// backend should branch on `is_postgres()` first.
    pub fn crdt_store(&self) -> &crate::loro_store::LoroStore {
        match &self.backend {
            RuntimeBackend::Sqlite(sb) => &sb.crdt,
            RuntimeBackend::Postgres(_) => {
                panic!("crdt_store() called on Postgres-backed Runtime")
            }
        }
    }

    // -----------------------------------------------------------------------
    // CRUD operations
    // -----------------------------------------------------------------------

    /// Insert a new row. Returns the generated ID.
    ///
    /// For entities with `crdt: true` (the default) the LoroDoc snapshot
    /// + the SQLite materialized row are committed together in a single
    /// SQLite transaction so a crash between the two leaves neither.
    /// `crdt: false` entities skip the LoroDoc and use a direct write
    /// (legacy LWW path). Both produce the same on-disk row shape, so
    /// reads, indexes, FTS, and policies don't change between modes.
    pub fn insert(&self, entity: &str, data: &serde_json::Value) -> Result<String, RuntimeError> {
        if let Some(done) = self.captured(entity, |tx| tx.insert(entity, data)) {
            return done;
        }
        self.insert_direct(entity, data)
    }

    /// Log and broadcast this runtime's writes to `entity` rows from now
    /// on: [`Runtime::insert`], [`Runtime::update`], [`Runtime::delete`],
    /// links, conditional updates, `transact`, and CRDT merges, called on
    /// the runtime itself (auth routes, the org store, admin promotion).
    /// Each runs in a write transaction with its change-log rows, and its
    /// events then go to `log` and `notifier`, as a write through the
    /// entity API does. Writes through a transaction store are logged by
    /// whoever opened the transaction. A second call changes nothing.
    pub fn capture_changes(
        &self,
        log: &Arc<pylon_sync::ChangeLog>,
        notifier: &Arc<dyn pylon_router::ChangeNotifier>,
    ) {
        let _ = self.change_capture.set(ChangeCapture {
            log: Arc::downgrade(log),
            notifier: Arc::downgrade(notifier),
        });
    }

    /// Whether changes to `entity` go to the change log: a declared entity
    /// whose name does not start with `_`. Entities that do not replicate
    /// to clients are logged too, as access rules can depend on them.
    pub(crate) fn logs_entity(&self, entity: &str) -> bool {
        !entity.starts_with('_') && self.entities.contains_key(entity)
    }

    /// `events` without those of entities the change log does not keep.
    /// A transaction's writes to internal entities (`_Connection`,
    /// `_CronLease`) commit with it but are not numbered or delivered.
    pub(crate) fn logged_changes(
        &self,
        mut events: Vec<pylon_sync::ChangeEvent>,
    ) -> Vec<pylon_sync::ChangeEvent> {
        events.retain(|e| self.logs_entity(&e.entity));
        events
    }

    /// Run `write` with its change events in one write transaction, then
    /// publish and broadcast them. `None` when this runtime's writes to
    /// `entity` are not captured: the caller writes directly. Fails when
    /// the server that set the capture is gone.
    fn captured<T>(
        &self,
        entity: &str,
        write: impl FnMut(&dyn pylon_http::DataStore) -> Result<T, pylon_http::DataError>,
    ) -> Option<Result<T, RuntimeError>> {
        let result = self.capture_for(entity)?.and_then(|(log, notifier)| {
            let (value, events) = pylon_router::write_logged(self, &log, write)?;
            pylon_router::broadcast_events(notifier.as_ref(), self, &events);
            Ok(value)
        });
        Some(result.map_err(data_err_to_runtime))
    }

    /// The change log and notifier a write to `entity` goes to; `None`
    /// when it is not captured. Fails when the server that set the
    /// capture is gone.
    pub(crate) fn capture_for(
        &self,
        entity: &str,
    ) -> Option<Result<CaptureTargets, pylon_http::DataError>> {
        if !self.logs_entity(entity) {
            return None;
        }
        self.capture_targets()
    }

    /// The change log and notifier this runtime's writes go to; `None`
    /// when no server captures them. Fails when that server is gone.
    pub(crate) fn capture_targets(&self) -> Option<Result<CaptureTargets, pylon_http::DataError>> {
        let capture = self.change_capture.get()?;
        Some(match (capture.log.upgrade(), capture.notifier.upgrade()) {
            (Some(log), Some(notifier)) => Ok((log, notifier)),
            _ => Err(change_capture_closed()),
        })
    }

    fn insert_direct(
        &self,
        entity: &str,
        data: &serde_json::Value,
    ) -> Result<String, RuntimeError> {
        let ent = self.require_entity(entity)?;
        // Apply manifest-declared field defaults BEFORE any storage
        // backend sees the row. `field.X().defaultNow()` and
        // `.default(value)` both flow through here — without this
        // pass, the framework would reject inserts that omit
        // non-optional fields with defaults, defeating the whole
        // point of declaring the default.
        let data_owned;
        let data = if entity_has_any_default(&self.manifest, entity) {
            data_owned = apply_field_defaults(&self.manifest, entity, data);
            &data_owned
        } else {
            data
        };
        let with_id = self.with_id_for_encryption(entity, data)?;
        let data = with_id.as_ref().unwrap_or(data);
        let prepared = self.prepare_write_payload(entity, None, data, true)?;
        let data: &serde_json::Value = &prepared;
        if let Some(pg) = self.pg_backend() {
            // `json` fields: pre-serialize to TEXT for the PG SQL
            // builders (pylon_storage never sees the manifest). The
            // CRDT patch below keeps the PARSED `data` — only the
            // materialized row stores the serialized form.
            let pg_ser;
            let pg_data = match serialize_json_fields_for_storage(ent, data) {
                Some(s) => {
                    pg_ser = s;
                    &pg_ser
                }
                None => data,
            };
            // Both CRDT-mode and non-CRDT writes go through one
            // transaction so the row, the FTS shadow, and (for CRDT)
            // the LoroDoc snapshot either all commit or all roll back.
            // Pre-fix this was three separate autocommits and any
            // failure between them desynced the layers.
            if ent.crdt {
                let crdt_fields = self.crdt_fields_for(ent)?;
                let id = resolve_or_generate_id(data)?;
                // Inject the resolved id so build_insert_sql reuses
                // it — keeps the snapshot key and the row id aligned.
                let mut row = pg_data.clone();
                if let Some(obj) = row.as_object_mut() {
                    obj.insert("id".into(), serde_json::Value::String(id.clone()));
                }
                let result = pg
                    .store
                    .with_transaction_raw(|tx| -> Result<(), RuntimeError> {
                        pg.crdt
                            .apply_patch(tx, entity, &id, &crdt_fields, data)
                            .map_err(|e| RuntimeError {
                                code: e.code_or("CRDT_APPLY_FAILED"),
                                message: format!("crdt write {entity}/{id}: {e}"),
                            })?;
                        pylon_storage::pg_tx_store::tx_insert(tx, &self.manifest, entity, &row)
                            .map(|_| ())
                            .map_err(data_err_to_runtime)?;
                        Ok(())
                    });
                // The next read hydrates from what committed (a doc
                // cached inside the transaction could reach a reader
                // before a COMMIT that then failed).
                pg.crdt.evict(entity, &id);
                result?;
                return Ok(id);
            }
            // Non-CRDT path: still one tx — the typed `DataStore::insert`
            // already wraps in `with_transaction` internally for FTS
            // atomicity, so we can delegate straight through.
            return pylon_http::DataStore::insert(&pg.store, entity, pg_data)
                .map_err(data_err_to_runtime);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_write_conn()?;

        let id = resolve_or_generate_id(data)?;

        let obj = data.as_object().ok_or_else(|| RuntimeError {
            code: "INVALID_DATA".into(),
            message: "Insert data must be a JSON object".into(),
        })?;

        // Validate columns up-front so we don't even open a transaction
        // for a patch that the SQL INSERT will reject.
        for key in obj.keys() {
            if key != "id" {
                validate_column_name(key, ent)?;
            }
        }

        // SQLite-only path past this point — Postgres dispatch happened
        // at the top of `insert()`. Hoist the backend handle here so we
        // can reach the LoroStore from inside the tx closure without
        // a second runtime branch on every iteration.
        let sb = self.sqlite_backend()?;

        // Atomic block — CRDT sidecar snapshot + materialized SQL row +
        // search-index maintenance all land together or none does. SQLite's
        // rollback journal makes this crash-safe end-to-end.
        let result = with_write_tx(self, &conn, || {
            if ent.crdt {
                reject_taken_crdt_id(&conn, entity, &id)?;
                let crdt_fields = self.crdt_fields_for(ent)?;
                sb.crdt
                    .apply_patch(&conn, entity, &id, &crdt_fields, data)
                    .map_err(|e| RuntimeError {
                        code: e.code_or("CRDT_APPLY_FAILED"),
                        message: format!("crdt write {entity}/{id}: {e}"),
                    })?;
            }

            let mut col_names = vec![quote_ident("id")];
            let mut placeholders = vec!["?1".to_string()];
            let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = vec![Box::new(id.clone())];

            let mut idx = 2;
            for (key, val) in obj {
                if key == "id" {
                    continue;
                }
                col_names.push(quote_ident(key));
                placeholders.push(format!("?{idx}"));
                values.push(json_to_sql_typed(ent, key, val));
                idx += 1;
            }

            let sql = format!(
                "INSERT INTO {} ({}) VALUES ({})",
                quote_ident(entity),
                col_names.join(", "),
                placeholders.join(", ")
            );

            let params: Vec<&dyn rusqlite::types::ToSql> =
                values.iter().map(|v| v.as_ref()).collect();
            conn.execute(&sql, params.as_slice())
                .map_err(|e| sqlite_insert_error(entity, &e))?;

            // Search-index maintenance lives inside the same tx so a
            // crash between the row insert and the FTS update can't leave
            // the search index inconsistent with the row table.
            if let Some(cfg) = ent.search.as_ref() {
                if !cfg.is_empty() {
                    pylon_storage::search_maintenance::apply_insert(&conn, entity, &id, data, cfg)
                        .map_err(|e| RuntimeError {
                            code: "SEARCH_MAINTENANCE_FAILED".into(),
                            message: format!("search index update on insert {entity}: {e}"),
                        })?;
                }
            }
            // The afterEdit outbox, in the same tx (see after_edit.rs).
            crate::after_edit::record_sqlite(&conn, &self.manifest, entity, &id).map_err(|e| {
                RuntimeError {
                    code: "AFTER_EDIT_FAILED".into(),
                    message: e,
                }
            })?;
            Ok(())
        });
        if result.is_err() && ent.crdt {
            // The rollback drops the persisted snapshot, but apply_patch
            // changed the cached LoroDoc in place. Evict it, or the cache
            // keeps the rejected values: an insert that reuses another
            // row's id (OPTIMISTIC_ID_CONFLICT) would otherwise leave its
            // payload in that row's doc, to be broadcast and persisted by
            // the next write.
            sb.crdt.evict(entity, &id);
        }
        result?;

        Ok(id)
    }

    /// Get a single row by ID.
    pub fn get_by_id(
        &self,
        entity: &str,
        id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            let mut row = pylon_http::DataStore::get_by_id(&pg.store, entity, id)
                .map_err(data_err_to_runtime)?;
            if let Some(r) = row.as_mut() {
                self.normalize_row_on_read(entity, r);
            }
            return Ok(row);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_read_conn()?;

        let sql = format!("SELECT * FROM {} WHERE \"id\" = ?1", quote_ident(entity));
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare query: {e}"),
        })?;

        let fields = ent.fields.as_slice();

        let mut result = rusqlite::OptionalExtension::optional(
            stmt.query_row(rusqlite::params![id], |row| Ok(row_to_json(row, fields))),
        )
        .map_err(|e| RuntimeError {
            code: sqlite_write_code(&e, "QUERY_FAILED").into(),
            message: format!("Read of {entity}/{id} failed: {e}"),
        })?;
        if let Some(r) = result.as_mut() {
            self.normalize_row_on_read(entity, r);
        }
        Ok(result)
    }

    /// Read vector result documents without loading embeddings.
    fn vector_documents(
        &self,
        entity: &str,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        let ent = self.require_entity(entity)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(pg) = self.pg_backend() {
            let mut rows = pg
                .store
                .vector_documents(ent, ids)
                .map_err(data_err_to_runtime)?;
            for row in &mut rows {
                self.normalize_row_on_read(entity, row);
            }
            return Ok(rows);
        }
        let conn = self.lock_read_conn()?;
        self.vector_documents_with_conn(&conn, entity, ids)
    }

    fn vector_documents_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        let ent = self.require_entity(entity)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let columns = pylon_storage::vector::document_columns(ent)
            .into_iter()
            .map(quote_ident)
            .collect::<Vec<_>>()
            .join(", ");
        let marks = vec!["?"; ids.len()].join(", ");
        let sql = format!(
            "SELECT {columns} FROM {} WHERE \"id\" IN ({marks})",
            quote_ident(entity)
        );
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: e.to_string(),
        })?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(ids), |row| {
                Ok(row_to_json(row, &ent.fields))
            })
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: e.to_string(),
            })?;
        let mut documents = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: e.to_string(),
            })?;
        for row in &mut documents {
            self.normalize_row_on_read(entity, row);
        }
        Ok(documents)
    }

    /// List all rows for an entity.
    pub fn list(&self, entity: &str) -> Result<Vec<serde_json::Value>, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            let mut rows =
                pylon_http::DataStore::list(&pg.store, entity).map_err(data_err_to_runtime)?;
            for r in rows.iter_mut() {
                self.normalize_row_on_read(entity, r);
            }
            return Ok(rows);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_read_conn()?;

        let sql = format!("SELECT * FROM {} ORDER BY \"id\"", quote_ident(entity));
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare query: {e}"),
        })?;

        let fields = ent.fields.as_slice();

        let rows = stmt
            .query_map([], |row| Ok(row_to_json(row, fields)))
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Query failed: {e}"),
            })?;

        let mut result = Vec::new();
        for row in rows {
            if let Ok(mut val) = row {
                self.normalize_row_on_read(entity, &mut val);
                result.push(val);
            }
        }
        Ok(result)
    }

    /// List rows after a cursor ID (for cursor-based pagination).
    pub fn list_after(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        self.scan(entity, after, limit, None, false)
    }

    /// [`Runtime::list_after`], reading only rows that can pass `filter`
    /// (see [`pylon_http::DataStore::list_after_filtered`]).
    pub fn list_after_filtered(
        &self,
        entity: &str,
        after: Option<&str>,
        limit: usize,
        filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        self.scan(entity, after, limit, Some(filter), false)
    }

    /// Rows in DESCENDING id order (newest first), starting strictly below
    /// `before` when given. The mirror of [`Runtime::list_after`].
    ///
    /// Backs `sync_limit`. Ids are monotonic, so "highest ids" is "most
    /// recent". Paged rather than one fetch because the cap counts rows the
    /// CALLER can see and visibility is decided per row — a single fetch would
    /// take the newest N across all tenants and then filter, starving a quiet
    /// tenant on a busy table.
    pub fn list_last(
        &self,
        entity: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        self.scan(entity, before, limit, None, true)
    }

    /// [`Runtime::list_last`], reading only rows that can pass `filter`.
    pub fn list_last_filtered(
        &self,
        entity: &str,
        before: Option<&str>,
        limit: usize,
        filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        self.scan(entity, before, limit, Some(filter), true)
    }

    /// Up to `limit` rows in id order (`descending` or not) past the `from`
    /// id, keeping only rows that can pass `filter` when one is given.
    fn scan(
        &self,
        entity: &str,
        from: Option<&str>,
        limit: usize,
        filter: Option<&pylon_kernel::row_filter::RowFilter>,
        descending: bool,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            use pylon_http::DataStore as _;
            let mut rows = match (filter, descending) {
                (None, false) => pg.store.list_after(entity, from, limit),
                (Some(filter), false) => pg.store.list_after_filtered(entity, from, limit, filter),
                (None, true) => pg
                    .store
                    .list_last(entity, from, limit)
                    .map(Option::unwrap_or_default),
                (Some(filter), true) => pg
                    .store
                    .list_last_filtered(entity, from, limit, filter)
                    .map(Option::unwrap_or_default),
            }
            .map_err(data_err_to_runtime)?;
            for r in rows.iter_mut() {
                self.normalize_row_on_read(entity, r);
            }
            return Ok(rows);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_read_conn()?;
        let fields = ent.fields.as_slice();
        let table = quote_ident(entity);

        let mut params: Vec<rusqlite::types::Value> = Vec::new();
        let mut clauses = Vec::new();
        if let Some(cursor) = from {
            params.push(cursor.to_string().into());
            let op = if descending { "<" } else { ">" };
            clauses.push(format!("t.\"id\" {op} ?1"));
        }
        params.push((limit as i64).into());
        let limit_param = params.len();
        if let Some(filter) = filter {
            let mut values = Vec::new();
            let rendered = sqlite_row_filter::render(
                entity,
                filter,
                &self.entities,
                params.len() + 1,
                &mut values,
            );
            params.extend(values);
            if rendered.sql != "TRUE" {
                clauses.push(rendered.sql);
            }
        }
        let where_clause = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let direction = if descending { "DESC" } else { "ASC" };
        let sql = format!(
            "SELECT * FROM {table} t{where_clause} ORDER BY t.\"id\" {direction} LIMIT ?{limit_param}"
        );

        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare query: {e}"),
        })?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok(row_to_json(row, fields))
            })
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Query failed: {e}"),
            })?;

        let mut result = Vec::new();
        for row in rows {
            if let Ok(mut val) = row {
                self.normalize_row_on_read(entity, &mut val);
                result.push(val);
            }
        }
        Ok(result)
    }

    /// Update a row by ID. Returns true if a row was found and updated.
    ///
    /// For entities with `crdt: true` (the default) the LoroDoc receives
    /// the patch first; the SQLite UPDATE writes the same fields so the
    /// materialized view stays in lockstep with the doc state.
    pub fn update(
        &self,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
    ) -> Result<bool, RuntimeError> {
        self.update_checked(entity, id, data, None)
    }

    /// An update; with `expected`, only when the row's fields still hold
    /// those values, compared under the row's write lock.
    pub(crate) fn update_checked(
        &self,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
        expected: Option<&serde_json::Value>,
    ) -> Result<bool, RuntimeError> {
        let captured = self.captured(entity, |tx| match expected {
            Some(expected) => tx.update_if_matches(entity, id, expected, data),
            None => tx.update(entity, id, data),
        });
        if let Some(done) = captured {
            return done;
        }
        self.update_direct(entity, id, data, expected)
    }

    fn update_direct(
        &self,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
        expected: Option<&serde_json::Value>,
    ) -> Result<bool, RuntimeError> {
        let matches =
            |row: &serde_json::Value| expected.is_none_or(|expected| row_matches(row, expected));
        let prepared = self.prepare_write_payload(entity, Some(id), data, true)?;
        let data: &serde_json::Value = &prepared;
        if let Some(pg) = self.pg_backend() {
            let ent = self.require_entity(entity)?;
            // `json` fields: serialized for the PG row write, parsed
            // for the CRDT patch — same split as `insert()`.
            let pg_ser;
            let pg_data = match serialize_json_fields_for_storage(ent, data) {
                Some(s) => {
                    pg_ser = s;
                    &pg_ser
                }
                None => data,
            };
            if ent.crdt {
                // CRDT mode: snapshot apply + materialized update +
                // FTS shadow rebuild all share one tx. Pre-fix the
                // snapshot landed in autocommit and the row write in
                // a separate one — a mid-write crash desynced them.
                //
                // The row is locked and read before the doc is written,
                // so a missing row writes nothing: no snapshot can
                // commit against a row that doesn't exist. On rollback
                // the runtime evicts the cached LoroDoc so the next read
                // re-hydrates from the (unchanged) sidecar.
                let crdt_fields = self.crdt_fields_for(ent)?;
                let result = pg
                    .store
                    .with_transaction_raw(|tx| -> Result<bool, RuntimeError> {
                        // The doc's lock before the row's, as every CRDT
                        // write takes them.
                        pylon_storage::pg_tx_store::lock_crdt_row(tx, entity, id)
                            .map_err(pylon_storage::pg_tx_store::pg_err_to_data)
                            .map_err(data_err_to_runtime)?;
                        let Some(before) = pylon_storage::pg_tx_store::tx_lock_row(tx, entity, id)
                            .map_err(data_err_to_runtime)?
                        else {
                            return Ok(false);
                        };
                        let mut normalized = before.clone();
                        self.normalize_row_on_read(entity, &mut normalized);
                        if !matches(&normalized) {
                            return Ok(false);
                        }
                        let row = pg_row_as_doc_holds(ent, crdt_fields, before.clone());
                        let projected = pg
                            .crdt
                            .apply_patch_locked(tx, entity, id, crdt_fields, &row, data)
                            .map_err(|e| RuntimeError {
                                code: e.code_or("CRDT_APPLY_FAILED"),
                                message: format!("crdt update {entity}/{id}: {e}"),
                            })?;
                        let written = pylon_storage::pg_tx_store::tx_update_locked(
                            tx,
                            &self.manifest,
                            entity,
                            id,
                            pg_data,
                            &before,
                        )
                        .map_err(data_err_to_runtime)?;
                        if let (Some(written), Some(corrections)) = (
                            written,
                            crdt_container_corrections(crdt_fields, data, &projected),
                        ) {
                            let stored = serialize_json_fields_for_storage(ent, &corrections)
                                .unwrap_or(corrections);
                            pylon_storage::pg_tx_store::tx_update_locked(
                                tx,
                                &self.manifest,
                                entity,
                                id,
                                &stored,
                                &written,
                            )
                            .map_err(data_err_to_runtime)?;
                        }
                        Ok(true)
                    });
                // The next read hydrates from what committed.
                pg.crdt.evict(entity, id);
                return result;
            }
            if expected.is_some() {
                return pg
                    .store
                    .with_transaction_raw(|tx| -> Result<bool, RuntimeError> {
                        let Some(before) = pylon_storage::pg_tx_store::tx_lock_row(tx, entity, id)
                            .map_err(data_err_to_runtime)?
                        else {
                            return Ok(false);
                        };
                        let mut normalized = before.clone();
                        self.normalize_row_on_read(entity, &mut normalized);
                        if !matches(&normalized) {
                            return Ok(false);
                        }
                        pylon_storage::pg_tx_store::tx_update_locked(
                            tx,
                            &self.manifest,
                            entity,
                            id,
                            pg_data,
                            &before,
                        )
                        .map(|row| row.is_some())
                        .map_err(data_err_to_runtime)
                    });
            }
            return pylon_http::DataStore::update(&pg.store, entity, id, pg_data)
                .map_err(data_err_to_runtime);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_write_conn()?;

        let obj = data.as_object().ok_or_else(|| RuntimeError {
            code: "INVALID_DATA".into(),
            message: "Update data must be a JSON object".into(),
        })?;

        // Validate up-front and exit cheap if there's nothing to write.
        for key in obj.keys() {
            if key != "id" {
                validate_column_name(key, ent)?;
            }
        }
        let writable_keys: Vec<&String> = obj.keys().filter(|k| *k != "id").collect();
        if writable_keys.is_empty() {
            return Ok(false);
        }

        // SQLite-only path past this point — see note in `insert()`.
        let sb = self.sqlite_backend()?;

        // Atomic block — same shape as insert. CRDT snapshot, SQL UPDATE,
        // and FTS maintenance all commit together.
        let result = with_write_tx(self, &conn, || -> Result<i64, RuntimeError> {
            if expected.is_some() {
                let Some(before) = self.get_by_id_with_conn(&conn, entity, id)? else {
                    return Ok(0);
                };
                if !matches(&before) {
                    return Ok(0);
                }
            }
            let mut corrections = None;
            if ent.crdt {
                let crdt_fields = self.crdt_fields_for(ent)?;
                self.seed_missing_crdt_doc(&conn, ent, id, &crdt_fields)?;
                let projected = sb
                    .crdt
                    .apply_patch(&conn, entity, id, &crdt_fields, data)
                    .map_err(|e| RuntimeError {
                        code: e.code_or("CRDT_APPLY_FAILED"),
                        message: format!("crdt write {entity}/{id}: {e}"),
                    })?;
                corrections = crdt_container_corrections(&crdt_fields, data, &projected);
            }

            let mut set_clauses = Vec::new();
            let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
            let mut idx = 1;
            for key in &writable_keys {
                set_clauses.push(format!("{} = ?{idx}", quote_ident(key)));
                values.push(json_to_sql_typed(ent, key, &obj[key.as_str()]));
                idx += 1;
            }

            // Capture pre-UPDATE row for search-maintenance diff INSIDE the
            // tx. Matches the contract of search_maintenance::apply_update
            // — old state must be read before the UPDATE lands.
            let searchable = ent.search.as_ref().map(|c| !c.is_empty()).unwrap_or(false);
            let old_row = if searchable {
                self.get_by_id_with_conn(&conn, entity, id)?
            } else {
                None
            };

            values.push(Box::new(id.to_string()));
            let sql = format!(
                "UPDATE {} SET {} WHERE \"id\" = ?{idx}",
                quote_ident(entity),
                set_clauses.join(", ")
            );

            let params: Vec<&dyn rusqlite::types::ToSql> =
                values.iter().map(|v| v.as_ref()).collect();
            let affected = conn
                .execute(&sql, params.as_slice())
                .map_err(|e| RuntimeError {
                    code: sqlite_write_code(&e, "UPDATE_FAILED").into(),
                    message: format!("Update {entity}/{id} failed: {e}"),
                })? as i64;
            if let (true, Some(corrections)) = (affected > 0, &corrections) {
                self.write_crdt_corrections(&conn, ent, id, corrections)?;
            }

            if affected > 0 && searchable {
                if let (Some(cfg), Some(old)) = (ent.search.as_ref(), old_row) {
                    pylon_storage::search_maintenance::apply_update(
                        &conn, entity, id, &old, data, cfg,
                    )
                    .map_err(|e| RuntimeError {
                        code: "SEARCH_MAINTENANCE_FAILED".into(),
                        message: format!("search index update on update {entity}: {e}"),
                    })?;
                }
            }
            if affected > 0 {
                // The afterEdit outbox, in the same tx (see after_edit.rs).
                crate::after_edit::record_sqlite(&conn, &self.manifest, entity, id).map_err(
                    |e| RuntimeError {
                        code: "AFTER_EDIT_FAILED".into(),
                        message: e,
                    },
                )?;
            }
            if affected == 0 && ent.crdt {
                // No such row: roll back so no orphan snapshot is persisted
                // for an id a later insert could reuse.
                return Err(RuntimeError {
                    code: NO_ROW_ROLLBACK.into(),
                    message: String::new(),
                });
            }
            Ok(affected)
        });
        if ent.crdt && (result.is_err()) {
            // Same cache hygiene as `insert`: the cached doc absorbed the
            // patch before the rollback.
            sb.crdt.evict(entity, id);
        }
        let affected = match result {
            Err(e) if e.code == NO_ROW_ROLLBACK => 0,
            other => other?,
        };

        Ok(affected > 0)
    }

    /// Delete a row by ID. Returns true if a row was actually deleted.
    pub fn delete(&self, entity: &str, id: &str) -> Result<bool, RuntimeError> {
        if let Some(done) = self.captured(entity, |tx| tx.delete(entity, id)) {
            return done;
        }
        self.delete_direct(entity, id)
    }

    fn delete_direct(&self, entity: &str, id: &str) -> Result<bool, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            let ent = self.require_entity(entity)?;
            if ent.crdt {
                // Sidecar delete + entity delete + FTS shadow delete
                // share one tx. Eviction of the in-memory cache runs
                // AFTER commit so a rolled-back delete leaves the
                // cache valid (the snapshot is still on disk).
                let result = pg
                    .store
                    .with_transaction_raw(|tx| -> Result<bool, RuntimeError> {
                        pg_loro_store::delete_row_records(tx, entity, id).map_err(|e| {
                            RuntimeError {
                                code: e.code_or("CRDT_SIDECAR_DELETE_FAILED"),
                                message: format!("delete pg crdt snapshot {entity}/{id}: {e}"),
                            }
                        })?;
                        pylon_storage::pg_tx_store::tx_delete(tx, &self.manifest, entity, id)
                            .map_err(data_err_to_runtime)
                    });
                // Evict regardless of whether tx_delete found a row —
                // we issued the sidecar DELETE inside the same tx, so
                // any cached doc is now stale even if the entity row
                // was already gone (orphan sidecar case codex flagged).
                // Only skip eviction if the WHOLE tx rolled back.
                if result.is_ok() {
                    pg.crdt.evict(entity, id);
                }
                return result;
            }
            return pylon_http::DataStore::delete(&pg.store, entity, id)
                .map_err(data_err_to_runtime);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_write_conn()?;

        // One transaction: the search index, the row, its CRDT snapshot
        // and the afterEdit outbox change together.
        with_write_tx(self, &conn, || {
            // Apply search-maintenance BEFORE the DELETE — we still need
            // the row's facet values to clear the bitmap bits.
            let searchable = ent.search.as_ref().map(|c| !c.is_empty()).unwrap_or(false);
            if searchable {
                if let (Some(cfg), Ok(Some(row))) = (
                    ent.search.as_ref(),
                    self.get_by_id_with_conn(&conn, entity, id),
                ) {
                    pylon_storage::search_maintenance::apply_delete(&conn, entity, id, &row, cfg)
                        .map_err(|e| RuntimeError {
                        code: "SEARCH_MAINTENANCE_FAILED".into(),
                        message: format!("search index update on delete {entity}: {e}"),
                    })?;
                }
            }

            let sql = format!("DELETE FROM {} WHERE \"id\" = ?1", quote_ident(entity));
            let affected = conn
                .execute(&sql, rusqlite::params![id])
                .map_err(|e| RuntimeError {
                    code: sqlite_write_code(&e, "DELETE_FAILED").into(),
                    message: format!("Delete {entity}/{id} failed: {e}"),
                })?;
            if ent.crdt {
                self.delete_crdt_snapshot(&conn, entity, id)?;
            }
            if affected > 0 {
                crate::after_edit::record_sqlite(&conn, &self.manifest, entity, id).map_err(
                    |e| RuntimeError {
                        code: "AFTER_EDIT_FAILED".into(),
                        message: e,
                    },
                )?;
                crate::service_rows::queue_sqlite(&conn, &self.manifest, entity, id)?;
            }
            Ok(affected > 0)
        })
    }

    /// Remove CRDT snapshots nothing reads: those whose row was deleted
    /// (the SQLite delete paths left them behind before 0.11.5), and every
    /// snapshot of an entity that is no longer CRDT-backed or no longer in
    /// the manifest. Works in batches of `batch` rows, taking the write
    /// lock (SQLite) or a pooled client (Postgres) per batch and pausing
    /// between batches so live writes keep flowing. Idempotent; safe to run
    /// on several replicas at once.
    pub fn prune_crdt_snapshots(
        &self,
        batch: usize,
        pause: std::time::Duration,
    ) -> Result<CrdtPruneReport, RuntimeError> {
        use crate::loro_store::PruneScope;
        let storage_err = |e: String| RuntimeError {
            code: "CRDT_PRUNE_FAILED".into(),
            message: e,
        };
        let scope_for = |entity: &str| match self.entities.get(entity) {
            Some(e) if e.crdt => PruneScope::Orphans,
            _ => PruneScope::All,
        };
        let batch = batch.max(1);
        let mut report = CrdtPruneReport::default();

        if let Some(pg) = self.pg_backend() {
            let entities = pg
                .store
                .with_client(|c| crate::pg_loro_store::snapshot_entities(c))
                .map_err(|e: crate::loro_store::LoroStoreError| storage_err(e.to_string()))?;
            for entity in entities {
                let scope = scope_for(&entity);
                loop {
                    let n = pg
                        .store
                        .with_client(|c| {
                            crate::pg_loro_store::prune_batch(c, &entity, scope, batch as i64)
                        })
                        .map_err(|e: crate::loro_store::LoroStoreError| {
                            storage_err(e.to_string())
                        })? as usize;
                    report.record(&entity, n);
                    if n < batch {
                        break;
                    }
                    std::thread::sleep(pause);
                }
            }
            return Ok(report);
        }

        let entities = {
            let conn = self.lock_write_conn()?;
            crate::loro_store::snapshot_entities(&conn).map_err(|e| storage_err(e.to_string()))?
        };
        for entity in entities {
            let scope = scope_for(&entity);
            loop {
                let n = {
                    let conn = self.lock_write_conn()?;
                    crate::loro_store::prune_batch(&conn, &entity, scope, batch)
                        .map_err(|e| storage_err(e.to_string()))?
                };
                report.record(&entity, n);
                if n < batch {
                    break;
                }
                std::thread::sleep(pause);
            }
        }
        Ok(report)
    }

    /// Drop a deleted row's CRDT snapshot and cached doc, on the same
    /// connection as the row DELETE (so inside its transaction when there
    /// is one). The Postgres paths already did this; the SQLite ones left
    /// the snapshot behind, one orphan per deleted row.
    fn delete_crdt_snapshot(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
    ) -> Result<(), RuntimeError> {
        self.crdt_store()
            .delete_row(conn, entity, id)
            .map_err(|e| RuntimeError {
                code: e.code_or("CRDT_SIDECAR_DELETE_FAILED"),
                message: format!("delete crdt snapshot {entity}/{id}: {e}"),
            })
    }

    /// Lookup a single row by a field value (e.g., email).
    ///
    /// Encrypted fields are NOT queryable here — each write produces
    /// fresh ciphertext (random nonce), so a lookup by an encrypted
    /// field's plaintext value never matches anything. The caller
    /// will get `Ok(None)` even when the row exists. Document this
    /// constraint in your handler if it surprises a user.
    pub fn lookup(
        &self,
        entity: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            let mut row = pylon_http::DataStore::lookup(&pg.store, entity, field, value)
                .map_err(data_err_to_runtime)?;
            if let Some(r) = row.as_mut() {
                self.normalize_row_on_read(entity, r);
            }
            return Ok(row);
        }
        let ent = self.require_entity(entity)?;
        validate_column_name(field, ent)?;
        let conn = self.lock_read_conn()?;

        let sql = format!(
            "SELECT * FROM {} WHERE {} = ?1 LIMIT 1",
            quote_ident(entity),
            quote_ident(field)
        );
        let fields = ent.fields.as_slice();

        let mut result = conn
            .prepare_cached(&sql)
            .and_then(|mut stmt| {
                rusqlite::OptionalExtension::optional(
                    stmt.query_row(rusqlite::params![value], |row| Ok(row_to_json(row, fields))),
                )
            })
            .map_err(|e| RuntimeError {
                code: sqlite_write_code(&e, "QUERY_FAILED").into(),
                message: format!("Lookup of {entity} by {field} failed: {e}"),
            })?;
        if let Some(r) = result.as_mut() {
            self.normalize_row_on_read(entity, r);
        }
        Ok(result)
    }

    /// Link two entities by setting a foreign-key field.
    pub fn link(
        &self,
        entity: &str,
        id: &str,
        relation: &str,
        target_id: &str,
    ) -> Result<bool, RuntimeError> {
        let ent = self.require_entity(entity)?;

        // Find the relation definition to determine which field to set.
        let rel = ent
            .relations
            .iter()
            .find(|r| r.name == relation)
            .ok_or_else(|| RuntimeError {
                code: "RELATION_NOT_FOUND".into(),
                message: format!("Relation \"{relation}\" not found on entity \"{entity}\""),
            })?;

        let data = serde_json::json!({ rel.field.clone(): target_id });
        self.update(entity, id, &data)
    }

    /// Unlink a relation by setting the foreign-key field to null.
    pub fn unlink(&self, entity: &str, id: &str, relation: &str) -> Result<bool, RuntimeError> {
        let ent = self.require_entity(entity)?;

        let rel = ent
            .relations
            .iter()
            .find(|r| r.name == relation)
            .ok_or_else(|| RuntimeError {
                code: "RELATION_NOT_FOUND".into(),
                message: format!("Relation \"{relation}\" not found on entity \"{entity}\""),
            })?;

        let data = serde_json::json!({ rel.field.clone(): null });
        self.update(entity, id, &data)
    }

    /// Execute a filtered query with operators ($not, $gt, $in, $like, $order, $limit).
    pub fn query_filtered(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        self.query_filtered_inner(entity, filter, None, &mut |_| Ok(()))
    }

    /// [`Runtime::query_filtered`], pushing down an additional `RowFilter`
    /// predicate (e.g. compiled from `allowRead` / `syncScope` policies) into
    /// the SQL `WHERE` clause before `ORDER BY` / `LIMIT` / `OFFSET`.
    pub fn query_filtered_with_row_filter(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        row_filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        self.query_filtered_inner(entity, filter, Some(row_filter), &mut |_| Ok(()))
    }

    /// `take` gets each row as it is read, and an error of it ends the read.
    /// With a `row_filter` on Postgres it gets none.
    fn query_filtered_inner(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        row_filter: Option<&pylon_kernel::row_filter::RowFilter>,
        take: &mut dyn FnMut(&serde_json::Value) -> Result<(), pylon_storage::StorageError>,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        // `$search` reads the FTS index; while it is being built it would
        // miss rows.
        if filter.get("$search").is_some() {
            if let Some(e) = self.search_index_building(entity) {
                return Err(data_err_to_runtime(e));
            }
        }
        if let Some(pg) = self.pg_backend() {
            let mut rows = match row_filter {
                Some(rf) => pylon_http::DataStore::query_filtered_with_row_filter(
                    &pg.store, entity, filter, rf,
                ),
                None => pg.store.query_filtered_while(entity, filter, take),
            }
            .map_err(data_err_to_runtime)?;
            // Decrypt `field.encrypted()` columns, same as get_by_id/list/lookup
            // — a server-side ctx.db.query() must see plaintext, not ciphertext.
            for r in rows.iter_mut() {
                self.normalize_row_on_read(entity, r);
            }
            return Ok(rows);
        }
        let ent = self.require_entity(entity)?;
        self.require_auto_fts(ent, filter)?;
        let conn = self.lock_timed_read_conn()?;

        let fields = ent.fields.as_slice();
        let (sql, values) = build_filtered_sql_with_row_filter(
            entity,
            ent,
            filter,
            false,
            row_filter,
            &self.entities,
        )?;
        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            values.iter().map(|v| v.as_ref()).collect();

        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare filtered query: {e}"),
        })?;

        let query_err = |e: rusqlite::Error| RuntimeError {
            code: sqlite_write_code(&e, "QUERY_FAILED").into(),
            message: format!("Filtered query failed: {e}"),
        };
        let rows = stmt
            .query_map(param_refs.as_slice(), |row| Ok(row_to_json(row, fields)))
            .map_err(query_err)
            .and_then(|rows| {
                rows.map(|row| {
                    let row = row.map_err(query_err)?;
                    take(&row).map_err(graph_too_large)?;
                    Ok(row)
                })
                .collect::<Result<Vec<_>, RuntimeError>>()
            });
        let mut result = conn.within_time(rows)?;
        for row in &mut result {
            // Decrypt `field.encrypted()` columns — see the PG branch above
            // and get_by_id/list/lookup. normalize_row_on_read self-guards, so
            // entities with no encrypted fields pay nothing.
            self.normalize_row_on_read(entity, row);
        }
        Ok(result)
    }

    /// Count the same bounded result set as query_filtered without decoding rows.
    pub fn count_filtered(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<usize, RuntimeError> {
        self.count_filtered_inner(entity, filter, None)
    }

    /// [`Runtime::count_filtered`], pushing down an additional `RowFilter`
    /// predicate into the SQL `WHERE` clause.
    pub fn count_filtered_with_row_filter(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        row_filter: &pylon_kernel::row_filter::RowFilter,
    ) -> Result<usize, RuntimeError> {
        self.count_filtered_inner(entity, filter, Some(row_filter))
    }

    fn count_filtered_inner(
        &self,
        entity: &str,
        filter: &serde_json::Value,
        row_filter: Option<&pylon_kernel::row_filter::RowFilter>,
    ) -> Result<usize, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            return match row_filter {
                Some(rf) => pylon_http::DataStore::count_filtered_with_row_filter(
                    &pg.store, entity, filter, rf,
                ),
                None => pylon_http::DataStore::count_filtered(&pg.store, entity, filter),
            }
            .map_err(data_err_to_runtime);
        }
        let definition = self.require_entity(entity)?;
        self.require_auto_fts(definition, filter)?;
        let (sql, values) = build_filtered_sql_with_row_filter(
            entity,
            definition,
            filter,
            false,
            row_filter,
            &self.entities,
        )?;
        let params: Vec<&dyn rusqlite::types::ToSql> =
            values.iter().map(|value| value.as_ref()).collect();
        let conn = self.lock_timed_read_conn()?;
        let result = conn
            .prepare_cached(&format!("SELECT COUNT(*) FROM ({sql}) AS pylon_count"))
            .and_then(|mut statement| statement.query_row(params.as_slice(), |row| row.get(0)));
        conn.within_time(result.map_err(|error| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Filtered count failed: {error}"),
        }))
    }

    /// Return whether at least one row matches `filter`, without decoding or
    /// decrypting row columns.
    pub fn exists_matching(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<bool, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            self.refuse_search_while_index_builds(entity, filter)?;
            return pylon_http::DataStore::exists_matching(&pg.store, entity, filter)
                .map_err(data_err_to_runtime);
        }
        let conn = self.lock_timed_read_conn()?;
        conn.within_time(self.exists_matching_with_conn(&conn, entity, filter))
    }

    /// [`Runtime::exists_matching`] on a given SQLite connection, so an
    /// existence probe inside a transaction sees that transaction's writes.
    pub(crate) fn exists_matching_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<bool, RuntimeError> {
        self.refuse_search_while_index_builds(entity, filter)?;
        let definition = self.require_entity(entity)?;
        self.require_auto_fts(definition, filter)?;
        let mut limited = match filter.as_object() {
            Some(obj) => obj.clone(),
            None => serde_json::Map::new(),
        };
        limited
            .entry("$limit".to_string())
            .or_insert_with(|| serde_json::json!(1));
        let limited = serde_json::Value::Object(limited);
        let (sql, values) = build_filtered_query_sql(entity, definition, &limited)?;
        let exists_sql = rewrite_sqlite_select_star_to_one(entity, &sql);
        let params: Vec<&dyn rusqlite::types::ToSql> =
            values.iter().map(|value| value.as_ref()).collect();
        let found: i64 = conn
            .prepare_cached(&format!("SELECT EXISTS({exists_sql})"))
            .and_then(|mut statement| statement.query_row(params.as_slice(), |row| row.get(0)))
            .map_err(|error| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Filtered exists check failed: {error}"),
            })?;
        Ok(found != 0)
    }

    /// Count every row that matches `filter`. See
    /// [`pylon_http::DataStore::count_matching`].
    pub fn count_matching(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<u64, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            self.refuse_search_while_index_builds(entity, filter)?;
            return pylon_http::DataStore::count_matching(&pg.store, entity, filter)
                .map_err(data_err_to_runtime);
        }
        let conn = self.lock_timed_read_conn()?;
        conn.within_time(self.count_matching_with_conn(&conn, entity, filter))
    }

    /// `$search` reads the FTS index. While the index is being built it
    /// would miss rows, so the filter is refused.
    pub(crate) fn refuse_search_while_index_builds(
        &self,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<(), RuntimeError> {
        if filter.get("$search").is_some() {
            if let Some(e) = self.search_index_building(entity) {
                return Err(data_err_to_runtime(e));
            }
        }
        Ok(())
    }

    /// `$search` on SQLite joins `<Entity>_fts`, which exists only when
    /// the entity has a field to index. Without one, refuse with
    /// `SEARCH_NOT_CONFIGURED` instead of failing on the missing table, so
    /// callers can run the query without `$search`.
    fn require_auto_fts(
        &self,
        ent: &ManifestEntity,
        filter: &serde_json::Value,
    ) -> Result<(), RuntimeError> {
        if filter.get("$search").is_some() && auto_fts_fields(self.manifest(), ent).is_empty() {
            return Err(RuntimeError {
                code: "SEARCH_NOT_CONFIGURED".into(),
                message: format!(
                    "Entity \"{}\" has no searchable text field: each text field is secret or unsearchable()",
                    ent.name
                ),
            });
        }
        Ok(())
    }

    /// [`Runtime::count_matching`] on a given SQLite connection, so a count
    /// inside a transaction sees that transaction's writes.
    pub fn count_matching_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<u64, RuntimeError> {
        self.refuse_search_while_index_builds(entity, filter)?;
        let definition = self.require_entity(entity)?;
        self.require_auto_fts(definition, filter)?;
        let (sql, values) = build_filtered_sql(entity, definition, filter, true)?;
        let params: Vec<&dyn rusqlite::types::ToSql> =
            values.iter().map(|value| value.as_ref()).collect();
        let result = conn.prepare_cached(&sql).and_then(|mut statement| {
            statement.query_row(params.as_slice(), |row| row.get::<_, i64>(0))
        });
        result
            .map(|count| count.max(0) as u64)
            .map_err(|error| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Count failed: {error}"),
            })
    }

    /// Execute a graph-style query.
    ///
    /// Input: `{ "User": { "where": { "email": "..." }, "include": { "posts": {} } } }`
    /// Returns nested results following relations. An include that cannot be
    /// read fails the query.
    pub fn query_graph(
        &self,
        query: &serde_json::Value,
    ) -> Result<serde_json::Value, RuntimeError> {
        use pylon_storage::graph::is_misdeclared_relation;
        let obj = query.as_object().ok_or_else(|| RuntimeError {
            code: "INVALID_QUERY".into(),
            message: "Graph query must be a JSON object".into(),
        })?;

        let mut results = serde_json::Map::new();
        let mut budget = pylon_storage::graph::GraphBudget::from_env();

        for (entity_name, query_opts) in obj {
            let _ent = self.require_entity(entity_name)?;

            // Apply where clause if present.
            let filter = pylon_storage::graph::parent_filter(query_opts);
            let rows = self.query_filtered(entity_name, &filter)?;

            // Apply includes (relations) if present.
            let rows = if let Some(include) = query_opts.get("include").and_then(|v| v.as_object())
            {
                // Internal invariant: if query_filtered succeeded above, the
                // entity must exist. Previously this used .unwrap() which
                // would panic if the invariant broke — a panic inside the
                // handler path poisons the connection mutex and takes down
                // all subsequent reads. Fail the request cleanly instead.
                let ent = self.entities.get(entity_name).ok_or_else(|| RuntimeError {
                    code: "INVARIANT_BROKEN".into(),
                    message: format!(
                        "entity \"{entity_name}\" missing from registry during include expansion"
                    ),
                })?;
                // Expand each relation with ONE batched child query instead of
                // a separate query PER PARENT ROW (the old N+1). For M parents
                // we collect the M foreign-key values, fetch every matching
                // child in a single `$in` query, bucket them by the join key,
                // then hand each parent its bucket. M×K queries become K.
                //
                // Behavior note: the batched child query shares the standard
                // query LIMIT across ALL parents (vs. a per-parent limit
                // before), so an include that fans out to more than
                // `query_max_limit` total children is now capped in aggregate.
                // Only selected parents consume this cap. Parent limits apply
                // before expansion, so discarded parents cannot consume child
                // capacity. Child ordering remains the query's default order.
                let mut rows = rows;
                for (rel_name, _sub_query) in include {
                    let Some(rel) = ent.relations.iter().find(|r| r.name == *rel_name) else {
                        continue;
                    };
                    // Distinct foreign keys across all parents (first-seen
                    // order — keeps the `$in` list deterministic).
                    let mut fks: Vec<String> = Vec::new();
                    let mut seen: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    let parent_keys: Vec<Option<String>> = rows
                        .iter_mut()
                        .map(|row| {
                            let key = row
                                .get(&rel.field)
                                .and_then(|value| value.as_str())
                                .map(str::to_owned);
                            // A retained SQL column must never impersonate a relation.
                            if let Some(object) = row.as_object_mut() {
                                object.remove(rel_name);
                            }
                            if let Some(key) = &key {
                                if seen.insert(key.clone()) {
                                    fks.push(key.clone());
                                }
                            }
                            key
                        })
                        .collect();
                    if fks.is_empty() {
                        continue;
                    }

                    if rel.many {
                        // One-to-many: children whose `rel.field` matches the
                        // parent's `rel.field`. Bucket by that same join key.
                        let filter = serde_json::json!({ &rel.field: { "$in": &fks } });
                        let mut reader = budget.reader();
                        let related = match self.query_filtered_inner(
                            &rel.target,
                            &filter,
                            None,
                            &mut |row| reader.take(row),
                        ) {
                            Ok(r) => r,
                            Err(e) if is_misdeclared_relation(&e.code) => continue,
                            Err(e) => return Err(e),
                        };
                        let mut buckets: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
                        for child in related {
                            if let Some(k) = child
                                .get(&rel.field)
                                .and_then(|v| v.as_str())
                                .map(String::from)
                            {
                                buckets.entry(k).or_default().push(child);
                            }
                        }
                        let sizes: HashMap<&str, u64> = buckets
                            .iter()
                            .map(|(fk, children)| {
                                let size =
                                    children.iter().map(pylon_storage::graph::json_size).sum();
                                (fk.as_str(), size)
                            })
                            .collect();
                        for (row, fk) in rows.iter_mut().zip(&parent_keys) {
                            if let Some(fk) = fk {
                                let children =
                                    buckets.get(fk).map(Vec::as_slice).unwrap_or_default();
                                let size = sizes.get(fk.as_str()).copied().unwrap_or_default();
                                budget
                                    .charge(children.len() as u64, size)
                                    .map_err(graph_too_large)?;
                                row[rel_name.as_str()] =
                                    serde_json::Value::Array(children.to_vec());
                            }
                        }
                    } else {
                        // Many-to-one / one-to-one: child keyed by its `id`.
                        let filter = serde_json::json!({ "id": { "$in": &fks } });
                        let mut reader = budget.reader();
                        let related = match self.query_filtered_inner(
                            &rel.target,
                            &filter,
                            None,
                            &mut |row| reader.take(row),
                        ) {
                            Ok(r) => r,
                            Err(e) if is_misdeclared_relation(&e.code) => continue,
                            Err(e) => return Err(e),
                        };
                        let mut by_id: HashMap<String, (u64, serde_json::Value)> = HashMap::new();
                        for child in related {
                            if let Some(id) =
                                child.get("id").and_then(|v| v.as_str()).map(String::from)
                            {
                                by_id.insert(id, (pylon_storage::graph::json_size(&child), child));
                            }
                        }
                        for (row, fk) in rows.iter_mut().zip(&parent_keys) {
                            if let Some(fk) = fk {
                                if let Some((size, child)) = by_id.get(fk) {
                                    budget.charge(1, *size).map_err(graph_too_large)?;
                                    // Only assign on a match — same as the old
                                    // get_by_id, which left the field unset on None.
                                    row[rel_name.as_str()] = child.clone();
                                }
                            }
                        }
                    }
                }
                rows
            } else {
                rows
            };

            results.insert(entity_name.clone(), serde_json::Value::Array(rows));
        }

        Ok(serde_json::Value::Object(results))
    }

    // -----------------------------------------------------------------------
    // Transaction-safe variants (use a pre-held connection guard)
    // -----------------------------------------------------------------------

    /// Insert using an already-locked connection (for transactions).
    /// Fills static field defaults as [`Runtime::insert`] does.
    pub fn insert_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        data: &serde_json::Value,
    ) -> Result<String, RuntimeError> {
        let ent = self.require_entity(entity)?;
        let defaulted;
        let data = if entity_has_any_default(&self.manifest, entity) {
            defaulted = apply_field_defaults(&self.manifest, entity, data);
            &defaulted
        } else {
            data
        };
        let with_id = self.with_id_for_encryption(entity, data)?;
        let data = with_id.as_ref().unwrap_or(data);
        let prepared = self.prepare_write_payload(entity, None, data, true)?;
        let data: &serde_json::Value = &prepared;
        let id = resolve_or_generate_id(data)?;

        // Seed the per-row LoroDoc for CRDT entities, in the SAME transaction
        // as the SQL insert, so the CRDT sidecar and the materialized columns
        // agree from the very first write. `Runtime::insert` already does this;
        // the `*_with_conn` family — the transaction-bound store path behind
        // EVERY action/mutation `ctx.db.insert` — silently didn't. The gap was
        // invisible until a row inserted by a server function later received a
        // `/api/crdt/<entity>/<id>` update: with an empty LoroDoc, the
        // post-merge projection wrote NULLs over every non-CRDT column
        // (orgId, foreign keys, …), failing NOT NULL constraints and clobbering
        // data. Seeding here makes server-created rows first-class CRDT rows,
        // identical to client-sync inserts. SQLite-only path (rusqlite
        // Connection), so `crdt_store()` never hits its Postgres panic.
        if ent.crdt {
            reject_taken_crdt_id(conn, entity, &id)?;
            let crdt_fields = self.crdt_fields_for(ent)?;
            self.crdt_store()
                .apply_patch(conn, entity, &id, &crdt_fields, data)
                .map_err(|e| RuntimeError {
                    code: e.code_or("CRDT_APPLY_FAILED"),
                    message: format!("crdt seed {entity}/{id}: {e}"),
                })?;
        }

        let obj = data.as_object().ok_or_else(|| RuntimeError {
            code: "INVALID_DATA".into(),
            message: "Insert data must be a JSON object".into(),
        })?;

        let mut col_names = vec![quote_ident("id")];
        let mut placeholders = vec!["?1".to_string()];
        let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = vec![Box::new(id.clone())];
        let mut idx = 2;
        for (key, val) in obj {
            if key == "id" {
                continue;
            }
            validate_column_name(key, ent)?;
            col_names.push(quote_ident(key));
            placeholders.push(format!("?{idx}"));
            values.push(json_to_sql_typed(ent, key, val));
            idx += 1;
        }

        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({})",
            quote_ident(entity),
            col_names.join(", "),
            placeholders.join(", ")
        );
        let params: Vec<&dyn rusqlite::types::ToSql> = values.iter().map(|v| v.as_ref()).collect();
        conn.execute(&sql, params.as_slice())
            .map_err(|e| sqlite_insert_error(entity, &e))?;

        // Faceted-search maintenance in the same transaction. Skipped
        // for entities that don't declare `search:` in their schema.
        if let Some(cfg) = ent.search.as_ref() {
            if !cfg.is_empty() {
                pylon_storage::search_maintenance::apply_insert(conn, entity, &id, data, cfg)
                    .map_err(|e| RuntimeError {
                        code: "SEARCH_MAINTENANCE_FAILED".into(),
                        message: format!("search index update on insert {entity}: {e}"),
                    })?;
            }
        }
        // The afterEdit outbox, in the caller's transaction.
        crate::after_edit::record_sqlite(conn, &self.manifest, entity, &id).map_err(|e| {
            RuntimeError {
                code: "AFTER_EDIT_FAILED".into(),
                message: e,
            }
        })?;

        Ok(id)
    }

    /// Update using an already-locked connection (for transactions).
    pub fn update_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
    ) -> Result<bool, RuntimeError> {
        let prepared = self.prepare_write_payload(entity, Some(id), data, true)?;
        self.update_prepared_with_conn(conn, entity, id, &prepared)
    }

    /// [`Self::update_with_conn`] for data that went through
    /// [`Self::prepare_write_payload`].
    fn update_prepared_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
        data: &serde_json::Value,
    ) -> Result<bool, RuntimeError> {
        let ent = self.require_entity(entity)?;
        // The doc from the row as it is now, before the UPDATE changes it.
        let crdt_fields = if ent.crdt {
            let fields = self.crdt_fields_for(ent)?;
            self.seed_missing_crdt_doc(conn, ent, id, &fields)?;
            Some(fields)
        } else {
            None
        };
        let obj = data.as_object().ok_or_else(|| RuntimeError {
            code: "INVALID_DATA".into(),
            message: "Update data must be a JSON object".into(),
        })?;

        let mut set_clauses = Vec::new();
        let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        let mut idx = 1;
        for (key, val) in obj {
            if key == "id" {
                continue;
            }
            validate_column_name(key, ent)?;
            set_clauses.push(format!("{} = ?{idx}", quote_ident(key)));
            values.push(json_to_sql_typed(ent, key, val));
            idx += 1;
        }
        if set_clauses.is_empty() {
            return Ok(false);
        }

        // Capture the pre-UPDATE row if we need to diff facet values.
        // Read happens before the UPDATE so apply_update sees the OLD
        // state of any facet field. Cheap — single-row lookup on the
        // `id` primary-key index.
        let searchable = ent.search.as_ref().map(|c| !c.is_empty()).unwrap_or(false);
        let old_row = if searchable {
            self.get_by_id_with_conn(conn, entity, id)?
        } else {
            None
        };

        values.push(Box::new(id.to_string()));
        let sql = format!(
            "UPDATE {} SET {} WHERE \"id\" = ?{idx}",
            quote_ident(entity),
            set_clauses.join(", ")
        );
        let params: Vec<&dyn rusqlite::types::ToSql> = values.iter().map(|v| v.as_ref()).collect();
        let affected = conn
            .execute(&sql, params.as_slice())
            .map_err(|e| RuntimeError {
                code: sqlite_write_code(&e, "UPDATE_FAILED").into(),
                message: format!("Update {entity}/{id} failed: {e}"),
            })?;

        // The row's CRDT doc takes the same fields in the same transaction
        // (as in `update`), or the next projection from the doc undoes them.
        if let (true, Some(crdt_fields)) = (affected > 0, &crdt_fields) {
            let projected = self
                .crdt_store()
                .apply_patch(conn, entity, id, crdt_fields, data)
                .map_err(|e| RuntimeError {
                    code: e.code_or("CRDT_APPLY_FAILED"),
                    message: format!("crdt write {entity}/{id}: {e}"),
                })?;
            if let Some(corrections) = crdt_container_corrections(crdt_fields, data, &projected) {
                self.write_crdt_corrections(conn, ent, id, &corrections)?;
            }
        }

        if affected > 0 && searchable {
            if let (Some(cfg), Some(old)) = (ent.search.as_ref(), old_row) {
                pylon_storage::search_maintenance::apply_update(conn, entity, id, &old, data, cfg)
                    .map_err(|e| RuntimeError {
                        code: "SEARCH_MAINTENANCE_FAILED".into(),
                        message: format!("search index update on update {entity}: {e}"),
                    })?;
            }
        }
        if affected > 0 {
            // The afterEdit outbox, in the caller's transaction.
            crate::after_edit::record_sqlite(conn, &self.manifest, entity, id).map_err(|e| {
                RuntimeError {
                    code: "AFTER_EDIT_FAILED".into(),
                    message: e,
                }
            })?;
        }

        Ok(affected > 0)
    }

    /// Delete using an already-locked connection (for transactions).
    pub fn delete_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
    ) -> Result<bool, RuntimeError> {
        let ent = self.require_entity(entity)?;

        // Apply search maintenance BEFORE the DELETE so we still have
        // the row's facet values to diff against.
        let searchable = ent.search.as_ref().map(|c| !c.is_empty()).unwrap_or(false);
        if searchable {
            if let (Some(cfg), Ok(Some(row))) = (
                ent.search.as_ref(),
                self.get_by_id_with_conn(conn, entity, id),
            ) {
                pylon_storage::search_maintenance::apply_delete(conn, entity, id, &row, cfg)
                    .map_err(|e| RuntimeError {
                        code: "SEARCH_MAINTENANCE_FAILED".into(),
                        message: format!("search index update on delete {entity}: {e}"),
                    })?;
            }
        }

        let sql = format!("DELETE FROM {} WHERE \"id\" = ?1", quote_ident(entity));
        let affected = conn
            .execute(&sql, rusqlite::params![id])
            .map_err(|e| RuntimeError {
                code: sqlite_write_code(&e, "DELETE_FAILED").into(),
                message: format!("Delete {entity}/{id} failed: {e}"),
            })?;
        if ent.crdt {
            self.delete_crdt_snapshot(conn, entity, id)?;
        }
        if affected > 0 {
            // The afterEdit outbox, in the caller's transaction.
            crate::after_edit::record_sqlite(conn, &self.manifest, entity, id).map_err(|e| {
                RuntimeError {
                    code: "AFTER_EDIT_FAILED".into(),
                    message: e,
                }
            })?;
            crate::service_rows::queue_sqlite(conn, &self.manifest, entity, id)?;
        }
        Ok(affected > 0)
    }

    /// Read a row by id using a pre-held connection (for transactions).
    pub fn get_by_id_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        let ent = self.require_entity(entity)?;
        let sql = format!("SELECT * FROM {} WHERE \"id\" = ?1", quote_ident(entity));
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare query: {e}"),
        })?;
        let fields = ent.fields.as_slice();
        let mut row = rusqlite::OptionalExtension::optional(
            stmt.query_row(rusqlite::params![id], |row| Ok(row_to_json(row, fields))),
        )
        .map_err(|e| RuntimeError {
            code: sqlite_write_code(&e, "QUERY_FAILED").into(),
            message: format!("Read of {entity}/{id} failed: {e}"),
        })?;
        if let Some(r) = row.as_mut() {
            self.normalize_row_on_read(entity, r);
        }
        Ok(row)
    }

    /// List rows using a pre-held connection (for transactions).
    pub fn list_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        let ent = self.require_entity(entity)?;
        let sql = format!("SELECT * FROM {} ORDER BY \"id\"", quote_ident(entity));
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare query: {e}"),
        })?;
        let fields = ent.fields.as_slice();
        let rows = stmt
            .query_map([], |row| Ok(row_to_json(row, fields)))
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Query failed: {e}"),
            })?;
        let mut out = rows
            .collect::<Result<Vec<serde_json::Value>, _>>()
            .map_err(|e| RuntimeError {
                code: sqlite_write_code(&e, "QUERY_FAILED").into(),
                message: format!("Query failed: {e}"),
            })?;
        for r in out.iter_mut() {
            self.normalize_row_on_read(entity, r);
        }
        Ok(out)
    }

    /// List after cursor using a pre-held connection (for transactions).
    pub fn list_after_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        let ent = self.require_entity(entity)?;
        let fields = ent.fields.as_slice();
        let table = quote_ident(entity);
        let (sql, params): (String, Vec<Box<dyn rusqlite::types::ToSql>>) = match after {
            Some(cursor) => (
                format!("SELECT * FROM {table} WHERE \"id\" > ?1 ORDER BY \"id\" LIMIT ?2"),
                vec![Box::new(cursor.to_string()), Box::new(limit as i64)],
            ),
            None => (
                format!("SELECT * FROM {table} ORDER BY \"id\" LIMIT ?1"),
                vec![Box::new(limit as i64)],
            ),
        };
        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            params.iter().map(|v| v.as_ref()).collect();
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare: {e}"),
        })?;
        let rows = stmt
            .query_map(param_refs.as_slice(), |row| Ok(row_to_json(row, fields)))
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Query failed: {e}"),
            })?;
        let mut out: Vec<serde_json::Value> = rows.flatten().collect();
        for r in out.iter_mut() {
            self.normalize_row_on_read(entity, r);
        }
        Ok(out)
    }

    /// Lookup by field using a pre-held connection (for transactions).
    pub fn lookup_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        let ent = self.require_entity(entity)?;
        validate_column_name(field, ent)?;
        let sql = format!(
            "SELECT * FROM {} WHERE {} = ?1 LIMIT 1",
            quote_ident(entity),
            quote_ident(field)
        );
        let fields = ent.fields.as_slice();
        let mut row = conn
            .prepare_cached(&sql)
            .and_then(|mut stmt| {
                rusqlite::OptionalExtension::optional(
                    stmt.query_row(rusqlite::params![value], |row| Ok(row_to_json(row, fields))),
                )
            })
            .map_err(|e| RuntimeError {
                code: sqlite_write_code(&e, "QUERY_FAILED").into(),
                message: format!("Lookup of {entity} by {field} failed: {e}"),
            })?;
        if let Some(r) = row.as_mut() {
            self.normalize_row_on_read(entity, r);
        }
        Ok(row)
    }

    /// Link relation using a pre-held connection (for transactions).
    pub fn link_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
        relation: &str,
        target_id: &str,
    ) -> Result<bool, RuntimeError> {
        let ent = self.require_entity(entity)?;
        let rel = ent
            .relations
            .iter()
            .find(|r| r.name == relation)
            .ok_or_else(|| RuntimeError {
                code: "RELATION_NOT_FOUND".into(),
                message: format!("Relation \"{relation}\" not found on \"{entity}\""),
            })?;
        let data = serde_json::json!({ rel.field.clone(): target_id });
        self.update_with_conn(conn, entity, id, &data)
    }

    /// Unlink relation using a pre-held connection (for transactions).
    pub fn unlink_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        id: &str,
        relation: &str,
    ) -> Result<bool, RuntimeError> {
        let ent = self.require_entity(entity)?;
        let rel = ent
            .relations
            .iter()
            .find(|r| r.name == relation)
            .ok_or_else(|| RuntimeError {
                code: "RELATION_NOT_FOUND".into(),
                message: format!("Relation \"{relation}\" not found on \"{entity}\""),
            })?;
        let data = serde_json::json!({ rel.field.clone(): serde_json::Value::Null });
        self.update_with_conn(conn, entity, id, &data)
    }

    /// Query with filters using a pre-held connection (for transactions).
    pub fn query_filtered_with_conn(
        &self,
        conn: &Connection,
        entity: &str,
        filter: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>, RuntimeError> {
        let ent = self.require_entity(entity)?;
        let fields = ent.fields.as_slice();
        let (sql, values) = build_filtered_query_sql(entity, ent, filter)?;
        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            values.iter().map(|v| v.as_ref()).collect();
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare: {e}"),
        })?;
        let rows = stmt
            .query_map(param_refs.as_slice(), |row| Ok(row_to_json(row, fields)))
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Query failed: {e}"),
            })?;
        // Same read boundary as every other path: decrypt encrypted
        // fields, parse json and vector fields.
        let mut out: Vec<serde_json::Value> = rows.flatten().collect();
        for row in &mut out {
            self.normalize_row_on_read(entity, row);
        }
        Ok(out)
    }

    /// Graph query using a pre-held connection (for transactions).
    pub fn query_graph_with_conn(
        &self,
        conn: &Connection,
        query: &serde_json::Value,
    ) -> Result<serde_json::Value, RuntimeError> {
        let obj = query.as_object().ok_or_else(|| RuntimeError {
            code: "INVALID_QUERY".into(),
            message: "Graph query must be a JSON object".into(),
        })?;
        let mut results = serde_json::Map::new();
        for (entity_name, query_opts) in obj {
            let entity = self.require_entity(entity_name)?;
            let filter = pylon_storage::graph::parent_filter(query_opts);
            let mut rows = self.query_filtered_with_conn(conn, entity_name, &filter)?;
            // This adapter does not expand includes. Do not return retained
            // SQL columns as if they were relation results.
            if let Some(includes) = query_opts
                .get("include")
                .and_then(|value| value.as_object())
            {
                for relation in entity
                    .relations
                    .iter()
                    .filter(|relation| includes.contains_key(&relation.name))
                {
                    for row in &mut rows {
                        if let Some(object) = row.as_object_mut() {
                            object.remove(&relation.name);
                        }
                    }
                }
            }
            results.insert(entity_name.clone(), serde_json::Value::Array(rows));
        }
        Ok(serde_json::Value::Object(results))
    }

    // -----------------------------------------------------------------------
    // Aggregations — count, sum, avg, min, max, group by
    // -----------------------------------------------------------------------

    /// Run an aggregation query. See [`pylon_http::DataStore::aggregate`]
    /// for the spec shape.
    pub fn aggregate(
        &self,
        entity: &str,
        spec: &serde_json::Value,
    ) -> Result<serde_json::Value, RuntimeError> {
        if let Some(pg) = self.pg_backend() {
            return pylon_http::DataStore::aggregate(&pg.store, entity, spec)
                .map_err(data_err_to_runtime);
        }
        let ent = self.require_entity(entity)?;
        let conn = self.lock_timed_read_conn()?;
        let obj = spec.as_object().ok_or_else(|| RuntimeError {
            code: "INVALID_QUERY".into(),
            message: "aggregate spec must be an object".into(),
        })?;

        // Build the SELECT list.
        let mut select_parts: Vec<String> = Vec::new();
        let mut result_fields: Vec<String> = Vec::new();

        if let Some(count) = obj.get("count") {
            match count {
                serde_json::Value::String(s) if s == "*" => {
                    select_parts.push("COUNT(*) AS count".into());
                    result_fields.push("count".into());
                }
                serde_json::Value::String(field) => {
                    validate_column_name(field, ent)?;
                    let alias = format!("count_{field}");
                    select_parts.push(format!(
                        "COUNT({}) AS {}",
                        quote_ident(field),
                        quote_ident(&alias)
                    ));
                    result_fields.push(alias);
                }
                _ => {}
            }
        }

        for (fn_name, alias_prefix) in [
            ("sum", "sum_"),
            ("avg", "avg_"),
            ("min", "min_"),
            ("max", "max_"),
        ] {
            if let Some(fields) = obj.get(fn_name).and_then(|v| v.as_array()) {
                for field in fields {
                    if let Some(f) = field.as_str() {
                        validate_column_name(f, ent)?;
                        let alias = format!("{alias_prefix}{f}");
                        let sql_fn = fn_name.to_uppercase();
                        select_parts.push(format!(
                            "{}({}) AS {}",
                            sql_fn,
                            quote_ident(f),
                            quote_ident(&alias)
                        ));
                        result_fields.push(alias);
                    }
                }
            }
        }

        // countDistinct — separate handler because COUNT(DISTINCT) is a
        // distinct SQL form from COUNT(field). Lets dashboards ask "how
        // many unique customers placed orders this month" without a
        // client-side post-processing pass.
        if let Some(fields) = obj.get("countDistinct").and_then(|v| v.as_array()) {
            for field in fields {
                if let Some(f) = field.as_str() {
                    validate_column_name(f, ent)?;
                    let alias = format!("count_distinct_{f}");
                    select_parts.push(format!(
                        "COUNT(DISTINCT {}) AS {}",
                        quote_ident(f),
                        quote_ident(&alias)
                    ));
                    result_fields.push(alias);
                }
            }
        }

        // Group-by fields come first in the SELECT so each row is identifiable.
        // Each entry is either a plain column name (string) or a date-bucket
        // spec — `{ field: "createdAt", bucket: "day" }`. Buckets map to
        // SQLite strftime patterns so aggregation keys collapse to the
        // bucket boundary (hour / day / week / month / year).
        let mut group_by: Vec<String> = Vec::new();
        let mut group_select: Vec<String> = Vec::new();
        let mut group_field_names: Vec<String> = Vec::new();
        if let Some(groups) = obj.get("groupBy").and_then(|v| v.as_array()) {
            for g in groups {
                if let Some(f) = g.as_str() {
                    validate_column_name(f, ent)?;
                    let quoted = quote_ident(f);
                    group_by.push(quoted.clone());
                    group_select.push(quoted);
                    group_field_names.push(f.to_string());
                } else if let Some(spec) = g.as_object() {
                    let field =
                        spec.get("field")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| RuntimeError {
                                code: "INVALID_QUERY".into(),
                                message: "groupBy object spec requires `field`".into(),
                            })?;
                    validate_column_name(field, ent)?;
                    let bucket = spec.get("bucket").and_then(|v| v.as_str()).unwrap_or("day");
                    let fmt = match bucket {
                        "hour" => "%Y-%m-%d %H:00:00",
                        "day" => "%Y-%m-%d",
                        "month" => "%Y-%m",
                        "year" => "%Y",
                        "week" => "%Y-W%W",
                        _ => {
                            return Err(RuntimeError {
                                code: "INVALID_QUERY".into(),
                                message: format!(
                                    "bucket must be one of hour/day/week/month/year, got {bucket}"
                                ),
                            });
                        }
                    };
                    let alias = format!("{field}_{bucket}");
                    let expr = format!("strftime('{}', {})", fmt, quote_ident(field));
                    group_by.push(expr.clone());
                    group_select.push(format!("{} AS {}", expr, quote_ident(&alias)));
                    group_field_names.push(alias);
                }
            }
        }
        let mut full_select = group_select.clone();
        full_select.extend(select_parts.iter().cloned());
        if full_select.is_empty() {
            return Err(RuntimeError {
                code: "INVALID_QUERY".into(),
                message: "aggregate spec must include count/sum/avg/min/max/groupBy".into(),
            });
        }

        // WHERE clause (reuse filter syntax, but only simple equality for now).
        let mut where_clauses = Vec::new();
        let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        let mut idx = 1;
        if let Some(where_obj) = obj.get("where").and_then(|v| v.as_object()) {
            for (k, v) in where_obj {
                validate_column_name(k, ent)?;
                where_clauses.push(format!("{} = ?{idx}", quote_ident(k)));
                values.push(json_to_sql_typed(ent, k, v));
                idx += 1;
            }
        }
        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_clauses.join(" AND "))
        };

        let group_sql = if group_by.is_empty() {
            String::new()
        } else {
            format!(" GROUP BY {}", group_by.join(", "))
        };

        // One group over the limit is enough to know that there are too many.
        let sql = format!(
            "SELECT {} FROM {}{}{} LIMIT {}",
            full_select.join(", "),
            quote_ident(entity),
            where_sql,
            group_sql,
            pylon_kernel::util::query_max_limit().saturating_add(1)
        );

        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            values.iter().map(|v| v.as_ref()).collect();
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| RuntimeError {
            code: "QUERY_FAILED".into(),
            message: format!("Failed to prepare aggregate: {e}"),
        })?;

        let column_names: Vec<String> = {
            let mut v = group_field_names.clone();
            v.extend(result_fields.iter().cloned());
            v
        };

        let rows = stmt
            .query_map(param_refs.as_slice(), |row| {
                let mut obj = serde_json::Map::new();
                for (i, name) in column_names.iter().enumerate() {
                    // Try int first (counts/sums), then float, then string, then null.
                    if let Ok(n) = row.get::<_, i64>(i) {
                        obj.insert(name.clone(), serde_json::Value::Number(n.into()));
                    } else if let Ok(f) = row.get::<_, f64>(i) {
                        if let Some(num) = serde_json::Number::from_f64(f) {
                            obj.insert(name.clone(), serde_json::Value::Number(num));
                        } else {
                            obj.insert(name.clone(), serde_json::Value::Null);
                        }
                    } else if let Ok(s) = row.get::<_, String>(i) {
                        obj.insert(name.clone(), serde_json::Value::String(s));
                    } else {
                        obj.insert(name.clone(), serde_json::Value::Null);
                    }
                }
                Ok(serde_json::Value::Object(obj))
            })
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .map_err(|e| RuntimeError {
                code: "QUERY_FAILED".into(),
                message: format!("Aggregate failed: {e}"),
            });
        let result = conn.within_time(rows)?;
        pylon_kernel::util::check_group_count(result.len()).map_err(|message| RuntimeError {
            code: "TOO_MANY_GROUPS".into(),
            message,
        })?;
        Ok(serde_json::json!({ "rows": result }))
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn require_entity(&self, name: &str) -> Result<&ManifestEntity, RuntimeError> {
        self.entities.get(name).ok_or_else(|| RuntimeError {
            code: "ENTITY_NOT_FOUND".into(),
            message: format!("Unknown entity: \"{name}\""),
        })
    }

    /// Acquire the write connection. Used for INSERT, UPDATE, DELETE.
    /// SQLite-only — Postgres callers should never reach this (each
    /// public CRUD method branches at the top and dispatches to
    /// `PostgresDataStore` first). Returns `NOT_SQLITE_BACKEND` if
    /// invoked on a Postgres runtime, which indicates a missing dispatch.
    fn lock_write_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, RuntimeError> {
        let sb = self.sqlite_backend()?;
        sb.write_conn.lock().map_err(|e| RuntimeError {
            code: "LOCK_FAILED".into(),
            message: format!("Failed to acquire write connection lock: {e}"),
        })
    }

    /// Acquire a read connection. Checks out any idle connection from the read
    /// pool if available (file-backed databases), otherwise falls back to the
    /// write connection (in-memory). SQLite-only.
    pub(crate) fn lock_read_conn(&self) -> Result<ReadConnGuard<'_>, RuntimeError> {
        let sb = self.sqlite_backend()?;
        if let Some(pool) = &sb.read_pool {
            let guard = pool
                .get(std::time::Duration::from_secs(30))
                .map_err(|e| RuntimeError {
                    code: "LOCK_FAILED".into(),
                    message: format!("Failed to acquire read connection: {e}"),
                })?;
            Ok(ReadConnGuard::Pooled(guard))
        } else {
            // Fall back to write connection for in-memory DBs.
            let guard = sb.write_conn.lock().map_err(|e| RuntimeError {
                code: "LOCK_FAILED".into(),
                message: format!("Failed to acquire connection: {e}"),
            })?;
            Ok(ReadConnGuard::Write(guard))
        }
    }

    /// [`Self::lock_read_conn`] with the time limit for client queries. The
    /// wait for a free connection does not count.
    pub(crate) fn lock_timed_read_conn(&self) -> Result<TimedReadConn<'_>, RuntimeError> {
        TimedReadConn::new(self.lock_read_conn()?, query_timeout())
    }

    /// Force-flush + truncate the WAL on the main write connection. Called
    /// from the server's shutdown drain so the next boot doesn't have to
    /// recover a stale WAL. Postgres-backed runtimes are a no-op (the
    /// only auxiliary SQLite dbs Pylon owns are session/jobs/etc. — those
    /// have their own shutdown via SessionStore/JobQueue or just rely on
    /// auto-checkpoint).
    ///
    /// Errors are logged by the caller but not fatal — checkpointing is
    /// hygiene, not correctness; a missed checkpoint just means the next
    /// boot does the recovery itself (which now has busy_timeout=5s so
    /// it can't hang).
    pub fn checkpoint_wal(&self) -> Result<(), RuntimeError> {
        let sb = match self.sqlite_backend() {
            Ok(sb) => sb,
            Err(_) => return Ok(()), // Postgres or not-sqlite — nothing to do
        };
        let conn = sb.write_conn.lock().map_err(|e| RuntimeError {
            code: "LOCK_FAILED".into(),
            message: format!("Failed to acquire write conn for checkpoint: {e}"),
        })?;
        // wal_checkpoint(TRUNCATE) blocks until the WAL is fully merged
        // into the main DB AND truncated to zero bytes. Safe under
        // concurrent readers (they'll just retry); we drain HTTP
        // workers first so the only contender is the scheduler/job
        // worker tail which should also have stopped by this point.
        conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")
            .map_err(|e| RuntimeError {
                code: "WAL_CHECKPOINT_FAILED".into(),
                message: format!("wal_checkpoint(TRUNCATE) failed: {e}"),
            })
    }

    /// Borrow the SQLite backend, or fail with `NOT_SQLITE_BACKEND` if
    /// this runtime is Postgres-backed. Used by every SQLite-specific
    /// helper as a single point of dispatch.
    fn sqlite_backend(&self) -> Result<&SqliteBackend, RuntimeError> {
        match &self.backend {
            RuntimeBackend::Sqlite(sb) => Ok(sb),
            RuntimeBackend::Postgres(_) => Err(RuntimeError {
                code: "NOT_SQLITE_BACKEND".into(),
                message: "this operation requires a SQLite-backed Runtime".into(),
            }),
        }
    }

    /// Borrow the Postgres backend, or `None` for SQLite. Used by the
    /// per-method dispatch at the top of each entity-CRUD function
    /// AND by the `DataStore` impl in `datastore.rs` to reach the
    /// CRDT sidecar.
    pub(crate) fn pg_backend(&self) -> Option<&PgBackend> {
        match &self.backend {
            RuntimeBackend::Sqlite(_) => None,
            RuntimeBackend::Postgres(pg) => Some(pg),
        }
    }

    /// Borrow the underlying Postgres `DataStore` if this runtime is
    /// Postgres-backed. Used by the `DataStore` adapter in `datastore.rs`
    /// to delegate `transact`/`search` etc. without re-implementing them.
    /// Accessor for the underlying PostgresDataStore. Used by
    /// integration tests to exercise in-tx primitives directly
    /// without going through a TS function handler. Also useful for
    /// callers that need to drop down to raw PG (e.g. running an
    /// EXPLAIN against the live cluster from an admin tool).
    /// Returns None on SQLite-backed runtimes.
    pub fn pg_data_store_pub(&self) -> Option<&pylon_storage::pg_datastore::PostgresDataStore> {
        self.pg_data_store()
    }

    #[doc(hidden)]
    pub fn pg_data_store_for_tests(&self) -> &pylon_storage::pg_datastore::PostgresDataStore {
        self.pg_data_store().expect("pg backend")
    }

    /// Test-only: run a closure inside a PG mutation tx with the
    /// CRDT hook installed — same code path FnOpsImpl::call uses
    /// for `Mutation` handlers. Lets integration tests verify the
    /// hook without spinning up a Bun runtime.
    #[doc(hidden)]
    pub fn run_in_pg_mutation_tx_for_tests<F, T, E>(&self, body: F) -> Result<T, E>
    where
        F: FnOnce(&dyn pylon_http::DataStore) -> Result<T, E>,
        E: From<pylon_http::DataError>,
    {
        let pg_backend = self.pg_backend().expect("pg backend");
        let crdt_hook: std::sync::Arc<dyn pylon_storage::pg_tx_store::PgCrdtHook> =
            std::sync::Arc::new(crate::pg_loro_store::PgCrdtHookImpl {
                crdt: std::sync::Arc::clone(&pg_backend.crdt),
                manifest: Arc::clone(&self.manifest),
            });
        pg_backend.store.with_transaction_crdt(crdt_hook, body)
    }

    /// Test-only: run a closure inside a PG mutation tx wrapped with
    /// `PgBufferedTxStore` (and the CRDT hook) — mirrors the exact
    /// write-preprocessing & read-normalization boundary TS mutations use.
    #[doc(hidden)]
    pub fn run_in_pg_buffered_tx_for_tests<F, T, E>(&self, body: F) -> Result<T, E>
    where
        F: FnOnce(&dyn pylon_http::DataStore) -> Result<T, E>,
        E: From<pylon_http::DataError>,
    {
        let pg_backend = self.pg_backend().expect("pg backend");
        let crdt_hook: std::sync::Arc<dyn pylon_storage::pg_tx_store::PgCrdtHook> =
            std::sync::Arc::new(crate::pg_loro_store::PgCrdtHookImpl {
                crdt: std::sync::Arc::clone(&pg_backend.crdt),
                manifest: Arc::clone(&self.manifest),
            });
        pg_backend.store.with_transaction_crdt(crdt_hook, |inner| {
            let buffered = crate::datastore::PgBufferedTxStore::new(inner, self);
            body(&buffered)
        })
    }

    pub(crate) fn pg_data_store(&self) -> Option<&pylon_storage::pg_datastore::PostgresDataStore> {
        self.pg_backend().map(|pg| &pg.store)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Generate a lex-sortable, monotonic-ish unique ID.
///
/// Same shape as `pylon_storage::postgres::generate_id` — fixed-width hex
/// of nanoseconds + 8-hex per-process counter (40 chars total). The fixed
/// width is what makes `WHERE id > $1 ORDER BY id` correct for cursor
/// pagination: variable-width hex sorts incorrectly at width boundaries
/// (e.g. `"ff"` lex-sorts after `"100"`).
/// Run `body` inside a SQLite transaction on `conn`. Commits on `Ok`,
/// rolls back on `Err` (or if `body` panics).
///
/// Used to make the multi-statement CRDT write paths (LoroDoc snapshot
/// upsert into `_pylon_crdt_snapshots` + the materialized entity row
/// INSERT/UPDATE + FTS / facet maintenance) atomic so a crash mid-write
/// can never leave the materialized view stale relative to the CRDT
/// snapshot. Uses unmanaged BEGIN/COMMIT/ROLLBACK rather than rusqlite's
/// `Transaction` API because the existing call sites borrow `conn`
/// through inner closures and the lifetime juggling for a `Transaction`
/// guard would force more refactoring than the explicit BEGIN/COMMIT.
///
/// `BEGIN IMMEDIATE` (vs the default `BEGIN DEFERRED`) takes the SQLite
/// reserved lock on entry instead of escalating later — matches the
/// pattern in `datastore.rs::transact` and avoids a SQLITE_BUSY race
/// where a concurrent reader prevents the lock upgrade mid-write.
fn with_write_tx<T, F>(
    rt: &Runtime,
    conn: &rusqlite::Connection,
    body: F,
) -> Result<T, RuntimeError>
where
    F: FnOnce() -> Result<T, RuntimeError>,
{
    begin_write(conn).map_err(|e| RuntimeError {
        code: "TX_BEGIN_FAILED".into(),
        message: format!("BEGIN: {e}"),
    })?;
    match body() {
        Ok(v) => match conn.execute_batch("COMMIT") {
            Ok(()) => Ok(v),
            Err(e) => {
                // SQLite may have rolled back already (a full disk, an I/O
                // error) or kept the transaction open (busy): either way it
                // ends here, and the CRDT docs it changed leave the cache.
                let _ = rt.rollback_write(conn);
                Err(RuntimeError {
                    code: "TX_COMMIT_FAILED".into(),
                    message: format!("COMMIT: {e}"),
                })
            }
        },
        Err(e) => {
            // Best-effort rollback; if even ROLLBACK fails we surface
            // the *original* error since that's the more actionable one.
            let _ = rt.rollback_write(conn);
            Err(e)
        }
    }
}

/// Honor a caller-supplied `id` if it's well-formed, otherwise generate
/// one. This is the entry point for client-provided ids on optimistic
/// mutations: the React `useMutation({ optimistic })` hook generates a
/// Pylon-shaped id with `@pylonsync/sync`'s `generateId()`, threads it
/// through the mutation args, and the server function passes it on to
/// `ctx.db.insert("Entity", { id, ... })`. By accepting the id here the
/// optimistic ghost the client painted and the canonical row the WS
/// broadcast carries share the same `row_id`, so the local store's
/// merge is a no-op instead of a delete-then-replace flash.
///
/// Format check is conservative — exactly 40 lowercase hex chars, the
/// same shape `generate_id` produces. This rejects ULIDs, UUIDs, slugs,
/// and "user_42" style ids that would silently break cursor pagination
/// (which assumes lex-sortable fixed-width ids; see `generate_id`'s doc
/// comment for why).
/// Cheap pre-check: does this entity declare any field with a
/// `default` on it? If not, skip the clone in `insert()`. Most
/// app entities don't use defaults, so this keeps the hot path
/// allocation-free.
pub(crate) fn entity_has_any_default(manifest: &pylon_kernel::AppManifest, entity: &str) -> bool {
    manifest
        .entities
        .iter()
        .find(|e| e.name == entity)
        .map(|e| e.fields.iter().any(|f| f.default.is_some()))
        .unwrap_or(false)
}

/// Walk the entity's manifest fields; for each one with a `default`
/// declared, fill it in on the row if absent. Existing values in the
/// row always win — only TRULY absent or `null` slots get defaulted.
///
/// `"now"` is the special marker for `field.datetime().defaultNow()`;
/// any other literal is stamped as-is.
pub(crate) fn apply_field_defaults(
    manifest: &pylon_kernel::AppManifest,
    entity: &str,
    data: &serde_json::Value,
) -> serde_json::Value {
    let ent = match manifest.entities.iter().find(|e| e.name == entity) {
        Some(e) => e,
        None => return data.clone(),
    };
    let mut out = data.clone();
    let obj = match out.as_object_mut() {
        Some(o) => o,
        // Non-object payload (e.g. transact ops that already produced
        // a normalized row). Don't try to mutate — let the backend
        // handle the shape mismatch.
        None => return out,
    };
    for f in &ent.fields {
        let already_set = matches!(
            obj.get(&f.name),
            Some(v) if !v.is_null()
        );
        if already_set {
            continue;
        }
        let Some(default) = &f.default else { continue };
        // Dynamic, auth-derived defaults (e.g. `field.X().owner()` →
        // `{"$auth":"userId"}`) are filled by the auth-aware mutation
        // pipeline (OwnerStampPlugin), not here — this storage-layer
        // pass has no AuthContext, so stamping the literal sentinel
        // object as the value would both corrupt the row and defeat
        // the security guarantee. Skip them.
        if is_dynamic_default(default) {
            continue;
        }
        let value = if default == &serde_json::Value::String("now".to_string()) {
            serde_json::Value::String(crate::tinybird_logger::iso_now_ms())
        } else {
            default.clone()
        };
        obj.insert(f.name.clone(), value);
    }
    out
}

/// A manifest `default` is *dynamic* when its value can't be known
/// without request context — currently only the auth-derived owner
/// sentinel `{"$auth": "userId"}` emitted by `field.X().owner()`.
///
/// These are filled by the auth-aware plugin chain
/// ([`pylon_plugin::builtin::owner_stamp::OwnerStampPlugin`]), never by
/// the storage-layer `apply_field_defaults` pass. Keeping the predicate
/// here (next to the only consumer) means a new dynamic-default kind is
/// a one-line addition that automatically gets skipped at the storage
/// layer.
pub(crate) fn is_dynamic_default(default: &serde_json::Value) -> bool {
    default.as_object().and_then(|o| o.get("$auth")).is_some()
}

pub(crate) fn resolve_or_generate_id(data: &serde_json::Value) -> Result<String, RuntimeError> {
    let obj = match data.as_object() {
        Some(o) => o,
        None => return Ok(generate_id()),
    };
    match obj.get("id") {
        None | Some(serde_json::Value::Null) => Ok(generate_id()),
        Some(serde_json::Value::String(s)) => {
            if !is_valid_pylon_id(s) {
                return Err(RuntimeError {
                    code: "INVALID_ID".into(),
                    message: format!(
                        "client-provided `id` must be a 40-char lowercase hex string \
                         (use generateId() from @pylonsync/sync). Got: {s:?}"
                    ),
                });
            }
            Ok(s.clone())
        }
        Some(other) => Err(RuntimeError {
            code: "INVALID_ID".into(),
            message: format!(
                "Insert data carried a non-string `id` value: {other}. \
                 Pylon row ids are always 40-char hex strings."
            ),
        }),
    }
}

fn is_valid_pylon_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Field-aware variant of [`json_to_sql`]: a `json`-typed column ALWAYS
/// binds the serialized JSON TEXT of the value — `{"a":1}` binds as
/// `{"a":1}`, but so does the bare string `"42"` bind as `"\"42\""` —
/// so every JSON value round-trips exactly through the TEXT column and
/// `parse_json_fields_on_read`. Every other field keeps the
/// shape-driven binding. Applied at the SQL boundary only: the
/// in-memory row (change events, hooks, policies) always carries the
/// parsed value.
/// `data` with each `datetime` field's string value in its stored form
/// ([`pylon_kernel::util::canonical_datetime`]), or `None` when nothing
/// changes. Applied at every runtime write entry, so the SQL column, the
/// CRDT doc, and the change event all carry the same string on SQLite and
/// Postgres. Values that are not RFC 3339 timestamps pass through.
pub(crate) fn canonicalize_datetime_fields(
    ent: &pylon_kernel::ManifestEntity,
    data: &serde_json::Value,
) -> Option<serde_json::Value> {
    let obj = data.as_object()?;
    let mut out: Option<serde_json::Map<String, serde_json::Value>> = None;
    for f in ent.fields.iter().filter(|f| f.field_type == "datetime") {
        let Some(serde_json::Value::String(s)) = obj.get(&f.name) else {
            continue;
        };
        let Some(c) = pylon_kernel::util::canonical_datetime(s) else {
            continue;
        };
        if c != *s {
            out.get_or_insert_with(|| obj.clone())
                .insert(f.name.clone(), serde_json::Value::String(c));
        }
    }
    out.map(serde_json::Value::Object)
}

fn json_to_sql_typed(
    ent: &pylon_kernel::ManifestEntity,
    key: &str,
    val: &serde_json::Value,
) -> Box<dyn rusqlite::types::ToSql> {
    if entity_field_is_json(ent, key) {
        return Box::new(serde_json::to_string(val).unwrap_or_else(|_| "null".to_string()));
    }
    // A datetime value (a write, or a filter operand) in its stored form,
    // so comparisons are between like strings.
    if let serde_json::Value::String(s) = val {
        if ent
            .fields
            .iter()
            .any(|f| f.name == key && f.field_type == "datetime")
        {
            if let Some(c) = pylon_kernel::util::canonical_datetime(s) {
                return Box::new(c);
            }
        }
    }
    if let Some(dims) = entity_field_vector_dims(ent, key) {
        // `validate_vector_fields` already rejected malformed writes at
        // the mutation entry points; anything unpackable here (e.g. a
        // filter value of the wrong shape) binds NULL, which matches
        // nothing.
        return match pylon_storage::vector::json_to_f32s(val, dims) {
            Ok(f) => Box::new(pylon_storage::vector::pack_f32(&f)),
            Err(_) => Box::new(rusqlite::types::Null),
        };
    }
    json_to_sql(val)
}

/// Parse each `json`-typed field's stored TEXT back to the real value.
/// Idempotent: only `Value::String` cells are touched, so a row that
/// already carries parsed values (e.g. a Postgres JSONB read, or a
/// double-normalized path) passes through unchanged. Text that doesn't
/// parse (hand-written legacy rows) stays a string rather than erroring
/// the whole read.
/// Re-encrypt the values of `fields` in `row` that are not sealed with
/// the current key, binding them to `row`'s id as a write does. Returns
/// how many values changed. A value no configured key opens is counted
/// in `failed` and left as it is.
fn rotate_sealed_values(
    key: &encryption::EncryptionKey,
    entity: &str,
    fields: &[String],
    row: &mut serde_json::Value,
    report: &mut encryption::RotationReport,
) -> Result<u64, RuntimeError> {
    let id = row.get("id").and_then(|v| v.as_str()).map(str::to_string);
    let Some(obj) = row.as_object_mut() else {
        return Ok(0);
    };
    let mut rotated = 0;
    for field in fields {
        let Some(old) = obj.get(field).and_then(|v| v.as_str()) else {
            continue;
        };
        if !key.needs_reseal(old, entity, field, id.as_deref()) {
            continue;
        }
        let plain = match key.decrypt(old, entity, field, id.as_deref()) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("[encryption] cannot rotate a logged {entity}.{field}: {e}");
                report.failed += 1;
                continue;
            }
        };
        let new = key
            .encrypt(&plain, entity, field, id.as_deref())
            .map_err(|e| RuntimeError {
                code: "ENCRYPTION_FAILED".into(),
                message: e.to_string(),
            })?;
        obj.insert(field.clone(), serde_json::Value::String(new));
        rotated += 1;
    }
    Ok(rotated)
}

/// A change-log row read by key rotation: its payload, and the payload as
/// stored, which a replacement must still find.
struct LoggedPayload {
    seq: i64,
    entity: String,
    data: Option<serde_json::Value>,
    prev: Option<serde_json::Value>,
    stored: StoredPayload,
}

enum StoredPayload {
    /// SQLite stores the payload as JSON bytes.
    Bytes(Option<Vec<u8>>, Option<Vec<u8>>),
    /// Postgres stores it as JSONB.
    Json(Option<serde_json::Value>, Option<serde_json::Value>),
}

/// See [`Runtime::capture_changes`]. Weak, because the durable change log
/// holds the runtime.
struct ChangeCapture {
    log: std::sync::Weak<pylon_sync::ChangeLog>,
    notifier: std::sync::Weak<dyn pylon_router::ChangeNotifier>,
}

pub(crate) type CaptureTargets = (
    Arc<pylon_sync::ChangeLog>,
    Arc<dyn pylon_router::ChangeNotifier>,
);

fn change_capture_closed() -> pylon_http::DataError {
    pylon_http::DataError {
        code: "CHANGE_LOG_CLOSED".into(),
        message: "The server that logs this runtime's writes has stopped".into(),
    }
}

/// True when every field of the object `expected` has the same value in
/// `row`. A non-object `expected` matches nothing.
/// Whether `row` holds every field of `expected`. An expected null
/// matches a field the row does not have.
pub(crate) fn row_matches(row: &serde_json::Value, expected: &serde_json::Value) -> bool {
    expected.as_object().is_some_and(|fields| {
        fields
            .iter()
            .all(|(key, value)| row.get(key).unwrap_or(&serde_json::Value::Null) == value)
    })
}

pub(crate) fn parse_json_fields_in_row(
    ent: &pylon_kernel::ManifestEntity,
    row: &mut serde_json::Value,
) {
    if !ent.fields.iter().any(field_holds_json) {
        return;
    }
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    for f in &ent.fields {
        if !field_holds_json(f) {
            continue;
        }
        let Some(serde_json::Value::String(s)) = obj.get(&f.name) else {
            continue;
        };
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) {
            obj.insert(f.name.clone(), parsed);
        }
    }
}

fn entity_field_is_json(ent: &pylon_kernel::ManifestEntity, key: &str) -> bool {
    ent.fields
        .iter()
        .any(|f| f.name == key && field_holds_json(f))
}

/// Whether a field's column stores JSON text: a `json` field, and a
/// ProseMirror document (`crdt: "prosemirror"`, also on a `richtext`
/// field), which reads and writes as a JSON object.
pub(crate) fn field_holds_json(f: &pylon_kernel::ManifestField) -> bool {
    f.field_type == "json" || f.crdt == Some(pylon_kernel::CrdtAnnotation::ProseMirror)
}

/// Declared dims when `key` is a `vector(dims)` field, else `None`.
pub(crate) fn entity_field_vector_dims(
    ent: &pylon_kernel::ManifestEntity,
    key: &str,
) -> Option<u32> {
    ent.fields
        .iter()
        .find(|f| f.name == key)
        .and_then(|f| pylon_storage::vector::vector_dims(&f.field_type))
}

/// Reject writes whose string values are longer than their field's
/// `maxLength` (`field.string().max(n)`), counted in characters (Unicode
/// code points). Called with the plaintext at every mutation entry point
/// (insert / update, direct and in-transaction, Postgres transactions,
/// CRDT pushes), so no client can store more than the schema allows and
/// then have it synced to every other client. Fields the write omits,
/// `null`, and non-string values pass.
pub(crate) fn validate_field_lengths(
    ent: &pylon_kernel::ManifestEntity,
    data: &serde_json::Value,
) -> Result<(), RuntimeError> {
    match ent.max_length_violation(data) {
        Some(message) => Err(field_too_long(message)),
        None => Ok(()),
    }
}

/// Refuse a text or JSON value that holds the NUL character. Postgres
/// stores it in no text or JSON column, so SQLite refuses it too: an app
/// can then move its data to Postgres.
pub(crate) fn refuse_nul(
    ent: &pylon_kernel::ManifestEntity,
    data: &serde_json::Value,
) -> Result<(), RuntimeError> {
    let Some(obj) = data.as_object() else {
        return Ok(());
    };
    match obj
        .iter()
        .find(|(_, value)| pylon_kernel::util::holds_nul(value))
    {
        Some((field, _)) => Err(RuntimeError {
            code: "INVALID_TEXT".into(),
            message: format!(
                "\"{field}\" on \"{}\" holds the NUL character (U+0000). Remove it.",
                ent.name
            ),
        }),
        None => Ok(()),
    }
}

/// The `maxLength` check for one field's value. See
/// [`validate_field_lengths`].
pub(crate) fn check_field_length(
    ent: &pylon_kernel::ManifestEntity,
    field: &pylon_kernel::ManifestField,
    value: &serde_json::Value,
) -> Result<(), RuntimeError> {
    match field.max_length_violation(&ent.name, value) {
        Some(message) => Err(field_too_long(message)),
        None => Ok(()),
    }
}

fn field_too_long(message: String) -> RuntimeError {
    RuntimeError {
        code: "FIELD_TOO_LONG".into(),
        message,
    }
}

/// Reject writes whose vector-field values are not finite number
/// arrays of the declared dimension. Called at every mutation entry
/// point (insert / update, direct and in-transaction) so a bad
/// embedding fails loudly with a typed error instead of landing as an
/// unsearchable NULL blob. JSON `null` passes — that's how an optional
/// embedding is cleared.
pub(crate) fn validate_vector_fields(
    ent: &pylon_kernel::ManifestEntity,
    data: &serde_json::Value,
) -> Result<(), RuntimeError> {
    let Some(obj) = data.as_object() else {
        return Ok(());
    };
    for f in &ent.fields {
        let Some(dims) = pylon_storage::vector::vector_dims(&f.field_type) else {
            continue;
        };
        let Some(v) = obj.get(&f.name) else {
            continue;
        };
        if v.is_null() {
            continue;
        }
        if let Err(e) = pylon_storage::vector::json_to_f32s(v, dims) {
            return Err(RuntimeError {
                code: "VECTOR_INVALID".into(),
                message: format!("{}.{}: {}", ent.name, f.name, e),
            });
        }
    }
    Ok(())
}

/// Parse vector fields on a row read back from storage. SQLite rows
/// already carry decoded arrays (see `row_to_json`); Postgres BYTEA
/// columns surface as base64 strings, which this converts to number
/// arrays. Idempotent — non-string values pass through.
pub(crate) fn parse_vector_fields_in_row(
    ent: &pylon_kernel::ManifestEntity,
    row: &mut serde_json::Value,
) {
    use base64::Engine as _;
    if !ent
        .fields
        .iter()
        .any(|f| f.field_type.starts_with("vector("))
    {
        return;
    }
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    for f in &ent.fields {
        if pylon_storage::vector::vector_dims(&f.field_type).is_none() {
            continue;
        }
        let Some(serde_json::Value::String(s)) = obj.get(&f.name) else {
            continue;
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(s) else {
            continue;
        };
        if let Some(values) = pylon_storage::vector::unpack_f32(&bytes) {
            obj.insert(f.name.clone(), pylon_storage::vector::f32s_to_json(&values));
        }
    }
}

/// Postgres counterpart of [`json_to_sql_typed`]: the PG SQL builders
/// live in `pylon_storage` and never see the manifest, so `json` field
/// values are pre-serialized to `Value::String` in a CLONE of the row
/// right before the storage call. Returns `None` when the entity has no
/// json fields present in `data` (the common case — no clone).
pub(crate) fn serialize_json_fields_for_storage(
    ent: &pylon_kernel::ManifestEntity,
    data: &serde_json::Value,
) -> Option<serde_json::Value> {
    let obj = data.as_object()?;
    let needs_ser = |f: &pylon_kernel::ManifestField| {
        field_holds_json(f) || f.field_type.starts_with("vector(")
    };
    if !ent
        .fields
        .iter()
        .any(|f| needs_ser(f) && obj.contains_key(&f.name))
    {
        return None;
    }
    let mut out = obj.clone();
    for f in &ent.fields {
        if !needs_ser(f) {
            continue;
        }
        if let Some(v) = out.get(&f.name) {
            // Vector fields ride the same pre-serialize channel: the
            // JSON text of the number array. JsonParam's BYTEA arm
            // parses it back and packs LE f32 bytes at bind time.
            let ser = serde_json::to_string(v).unwrap_or_else(|_| "null".to_string());
            out.insert(f.name.clone(), serde_json::Value::String(ser));
        }
    }
    Some(serde_json::Value::Object(out))
}

/// Convert a `serde_json::Value` to a boxed `ToSql` for rusqlite.
fn json_to_sql(val: &serde_json::Value) -> Box<dyn rusqlite::types::ToSql> {
    match val {
        serde_json::Value::Null => Box::new(rusqlite::types::Null),
        serde_json::Value::Bool(b) => Box::new(*b as i32),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Box::new(i)
            } else if let Some(f) = n.as_f64() {
                Box::new(f)
            } else {
                Box::new(n.to_string())
            }
        }
        serde_json::Value::String(s) => Box::new(s.clone()),
        other => Box::new(other.to_string()),
    }
}

/// Convert a rusqlite row to a JSON value.
///
/// Reads columns by NAME (via the row's actual column metadata) rather
/// than by positional index. The previous implementation assumed the
/// SQLite table column order matched the manifest field order, which
/// silently breaks when a new field is inserted in the middle of the
/// manifest: SQLite's `ALTER TABLE ADD COLUMN` always appends to the
/// end of the table, so existing data lands in the wrong field on
/// every read.
///
/// `field_names` is still passed (unused in the body, kept for API
/// stability with callers that compute it from the manifest) — the
/// name set comes from the row itself now, which always matches the
/// SELECT's actual column shape.
/// After a CRDT update: the counter, list, and tree fields it set, with
/// the doc's values where they differ from what the write stored. A
/// counter's patch is an increment and the row stores the total; a list
/// or tree is stored as the doc holds it. None when there is nothing to
/// set.
pub(crate) fn crdt_container_corrections(
    fields: &[pylon_crdt::CrdtField],
    data: &serde_json::Value,
    projected: &serde_json::Value,
) -> Option<serde_json::Value> {
    use pylon_crdt::CrdtFieldKind as K;
    let null = serde_json::Value::Null;
    let out: serde_json::Map<String, serde_json::Value> = fields
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                K::Counter | K::List | K::MovableList | K::Tree | K::ProseMirror
            )
        })
        .filter_map(|f| {
            let written = data.get(&f.name)?;
            let value = projected.get(&f.name).unwrap_or(&null);
            (!same_json_value(written, value)).then(|| (f.name.clone(), value.clone()))
        })
        .collect();
    (!out.is_empty()).then_some(serde_json::Value::Object(out))
}

/// A tree value in a form that compares by content: nodes in id order,
/// with a missing parent as null (the doc returns nodes depth-first with
/// `parent: null` on roots; a stored value keeps the order it was sent in).
fn tree_for_compare(value: &serde_json::Value) -> serde_json::Value {
    let Some(nodes) = value.as_array() else {
        return value.clone();
    };
    let mut nodes: Vec<serde_json::Value> = nodes
        .iter()
        .map(|n| {
            let mut n = n.clone();
            if let Some(obj) = n.as_object_mut() {
                obj.entry("parent").or_insert(serde_json::Value::Null);
            }
            n
        })
        .collect();
    nodes.sort_by(|a, b| {
        let key = |n: &serde_json::Value| n.get("id").map(|v| v.to_string()).unwrap_or_default();
        key(a).cmp(&key(b))
    });
    serde_json::Value::Array(nodes)
}

/// A row's non-null CRDT field values, to create its doc from.
/// After a client's update made the doc of a row that had none: the values
/// that fill it from the row. A field the update did not set (`set`) takes
/// the row's value, and a counter adds the row's total (the client counted
/// from an empty doc).
pub(crate) fn fill_values(
    fields: &[pylon_crdt::CrdtField],
    row: &serde_json::Value,
    set: &[String],
) -> Vec<(String, serde_json::Value)> {
    fields
        .iter()
        .filter(|f| f.kind == pylon_crdt::CrdtFieldKind::Counter || !set.contains(&f.name))
        .filter_map(|f| {
            row.get(&f.name)
                .filter(|v| !v.is_null())
                .map(|v| (f.name.clone(), v.clone()))
        })
        .collect()
}

/// A Postgres row as its CRDT doc holds it (JSON and list fields parsed,
/// encrypted fields still encrypted), read in the caller's transaction with
/// the row locked until it ends: a concurrent delete waits, or has already
/// removed it (None). Take the row's CRDT advisory lock first.
pub(crate) fn pg_row_for_doc<C: pylon_storage::pg_exec::PgConn>(
    conn: &mut C,
    ent: &ManifestEntity,
    fields: &[pylon_crdt::CrdtField],
    id: &str,
) -> Result<Option<serde_json::Value>, loro_store::LoroStoreError> {
    let locked = conn
        .query_opt(
            &format!(
                "SELECT 1 FROM {} WHERE id = $1 FOR UPDATE",
                quote_ident(&ent.name)
            ),
            &[&id],
        )
        .map_err(|e| pg_loro_store::pg_err(&format!("lock {} {id}", ent.name), e))?;
    if locked.is_none() {
        return Ok(None);
    }
    let Some(row) = pylon_storage::pg_tx_store::tx_get_by_id(conn, &ent.name, id)
        .map_err(|e| loro_store::LoroStoreError::Storage(format!("[{}] {}", e.code, e.message)))?
    else {
        return Ok(None);
    };
    Ok(Some(pg_row_as_doc_holds(ent, fields, row)))
}

/// A Postgres row as its CRDT doc holds it: `json` fields and the stored
/// text of CRDT containers parsed.
pub(crate) fn pg_row_as_doc_holds(
    ent: &ManifestEntity,
    fields: &[pylon_crdt::CrdtField],
    mut row: serde_json::Value,
) -> serde_json::Value {
    parse_json_fields_in_row(ent, &mut row);
    parse_crdt_containers_in_row(fields, &mut row);
    row
}

/// A server write of a Postgres CRDT row: the doc takes the row's values it
/// lacks first (a row with no doc gets one; otherwise the patch would make
/// a doc holding only the written fields, and a client's next read would
/// start from nulls), then the patch. Returns the projection.
pub(crate) fn pg_crdt_patch<C: pylon_storage::pg_exec::PgConn>(
    crdt: &pg_loro_store::PgLoroStore,
    conn: &mut C,
    ent: &ManifestEntity,
    fields: &[pylon_crdt::CrdtField],
    id: &str,
    data: &serde_json::Value,
) -> Result<serde_json::Value, loro_store::LoroStoreError> {
    crdt.seed_missing_fields(conn, &ent.name, id, fields, |c| {
        pg_row_for_doc(c, ent, fields, id)
    })?;
    crdt.apply_patch(conn, &ent.name, id, fields, data)
}

/// The row's values for the fields a doc does not hold (`held`): what a doc
/// left partial by an older build takes from its row. A null is not a
/// value the doc lacks, and a value the doc cannot take (JSON nested past
/// its depth limit, a wrong shape) is left out: it would fail again on
/// every read.
pub(crate) fn missing_values(
    fields: &[pylon_crdt::CrdtField],
    held: &[String],
    row: &serde_json::Value,
) -> Vec<(String, serde_json::Value)> {
    let scratch = pylon_crdt::loro::LoroDoc::new();
    fields
        .iter()
        .filter(|f| !held.contains(&f.name))
        .filter_map(|f| {
            row.get(&f.name)
                .filter(|v| !v.is_null())
                .map(|v| (f.name.clone(), v.clone()))
        })
        .filter(|(name, value)| {
            pylon_crdt::apply_patch(&scratch, fields, &serde_json::json!({ name: value })).is_ok()
        })
        .collect()
}

pub(crate) fn seed_values(
    fields: &[pylon_crdt::CrdtField],
    row: &serde_json::Value,
) -> Vec<(String, serde_json::Value)> {
    fields
        .iter()
        .filter_map(|f| {
            row.get(&f.name)
                .filter(|v| !v.is_null())
                .map(|v| (f.name.clone(), v.clone()))
        })
        .collect()
}

/// The version of the CRDT reconcile's rules. Raise it when the rules
/// change: progress recorded under an earlier version is discarded, and
/// every entity runs again.
const RECONCILE_VERSION: i64 = 1;

/// Rows per transaction in the one-time CRDT reconcile.
const RECONCILE_BATCH: usize = 500;

/// JSON values equal as stored: numbers by value at any depth (a doc may
/// hold 5 where the row reads 5.0).
pub(crate) fn same_json_value(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value as V;
    match (a, b) {
        (V::Number(x), V::Number(y)) => x.as_f64() == y.as_f64(),
        (V::Array(x), V::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_json_value(x, y))
        }
        (V::Object(x), V::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| same_json_value(v, w)))
        }
        _ => a == b,
    }
}

/// Parse the stored text of list, tree and ProseMirror CRDT fields, whatever
/// the field's declared type (a `string` field can carry `.crdt("list")`, a
/// `richtext` field `.crdt("prosemirror")`).
pub(crate) fn parse_crdt_containers_in_row(
    fields: &[pylon_crdt::CrdtField],
    row: &mut serde_json::Value,
) {
    use pylon_crdt::CrdtFieldKind as K;
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    for f in fields {
        if !matches!(f.kind, K::List | K::MovableList | K::Tree | K::ProseMirror) {
            continue;
        }
        if let Some(serde_json::Value::String(text)) = obj.get(&f.name) {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) {
                obj.insert(f.name.clone(), parsed);
            }
        }
    }
}

/// Whether no row follows `last_id` in the reconcile's page query (the
/// entity is done).
fn no_rows_after(last_id: &str, conn: &Connection, page: &str) -> Result<bool, RuntimeError> {
    let mut stmt = conn.prepare_cached(page).map_err(|e| RuntimeError {
        code: "CRDT_RECONCILE_FAILED".into(),
        message: format!("read the next page: {e}"),
    })?;
    let more = stmt.exists([last_id]).map_err(|e| RuntimeError {
        code: "CRDT_RECONCILE_FAILED".into(),
        message: format!("read the next page: {e}"),
    })?;
    Ok(!more)
}

fn build_filtered_query_sql(
    entity: &str,
    ent: &ManifestEntity,
    filter: &serde_json::Value,
) -> Result<(String, Vec<Box<dyn rusqlite::types::ToSql>>), RuntimeError> {
    build_filtered_sql(entity, ent, filter, false)
}

/// Rewrite the leading `SELECT "entity".* FROM ` projection produced by
/// `build_filtered_query_sql` into `SELECT 1 FROM ` so an `EXISTS(...)` probe
/// avoids reading row columns and can use covering index-only scans.
fn rewrite_sqlite_select_star_to_one(entity: &str, sql: &str) -> String {
    let qualified_prefix = format!("SELECT {}.* FROM ", quote_ident(entity));
    if let Some(rest) = sql.strip_prefix(&qualified_prefix) {
        format!("SELECT 1 FROM {rest}")
    } else if let Some(rest) = sql.strip_prefix("SELECT * FROM ") {
        format!("SELECT 1 FROM {rest}")
    } else {
        sql.to_string()
    }
}

/// The statement for a filter. With `count`, it is `SELECT COUNT(*)` over
/// every matching row: no order, limit or offset. Otherwise it selects the
/// rows, ordered and bounded by the query row cap.
fn build_filtered_sql(
    entity: &str,
    ent: &ManifestEntity,
    filter: &serde_json::Value,
    count: bool,
) -> Result<(String, Vec<Box<dyn rusqlite::types::ToSql>>), RuntimeError> {
    let empty_entities = HashMap::new();
    build_filtered_sql_with_row_filter(entity, ent, filter, count, None, &empty_entities)
}

fn build_filtered_sql_with_row_filter(
    entity: &str,
    ent: &ManifestEntity,
    filter: &serde_json::Value,
    count: bool,
    row_filter: Option<&pylon_kernel::row_filter::RowFilter>,
    entities: &HashMap<String, ManifestEntity>,
) -> Result<(String, Vec<Box<dyn rusqlite::types::ToSql>>), RuntimeError> {
    let empty = serde_json::Map::new();
    let obj = filter.as_object().unwrap_or(&empty);
    let alias_t = row_filter.is_some();
    let col_ref = |col: &str| -> String {
        if alias_t {
            format!("t.{}", quote_ident(col))
        } else {
            quote_ident(col)
        }
    };

    let mut where_clauses = Vec::new();
    let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let mut order_clause = String::new();
    // Captured raw, then bounded after the loop (see query_max_limit):
    // a client $limit is clamped to the cap and a missing one defaults
    // to it, so an uncapped SELECT can't materialize a whole table.
    let mut client_limit: Option<u64> = None;
    let mut client_offset: Option<u64> = None;
    let mut join_clause = String::new();
    let mut fts_order = false;
    let mut idx = 1;

    for (key, val) in obj {
        match key.as_str() {
            "$order" => {
                if let Some(order_obj) = val.as_object() {
                    let mut parts: Vec<String> = Vec::new();
                    for (col, dir) in order_obj {
                        validate_column_name(col, ent)?;
                        let d = match dir.as_str().unwrap_or("asc") {
                            "desc" | "DESC" => "DESC",
                            _ => "ASC",
                        };
                        parts.push(format!("{} {d}", col_ref(col)));
                    }
                    if !parts.is_empty() {
                        order_clause = format!(" ORDER BY {}", parts.join(", "));
                    }
                }
            }
            "$limit" => {
                if let Some(n) = val.as_u64() {
                    client_limit = Some(n);
                }
            }
            "$offset" => {
                if let Some(n) = val.as_u64() {
                    client_offset = Some(n);
                }
            }
            "$search" => {
                if let Some(q) = val.as_str() {
                    // Join against the entity's FTS5 virtual table.
                    let fts = format!("{}_fts", entity);
                    let rowid_ref = if alias_t {
                        "t.rowid".to_string()
                    } else {
                        format!("{}.rowid", quote_ident(entity))
                    };
                    join_clause = format!(
                        " JOIN {fts} ON {rowid_ref} = {fts}.rowid",
                        fts = quote_ident(&fts),
                    );
                    where_clauses.push(format!("{} MATCH ?{idx}", quote_ident(&fts)));
                    values.push(Box::new(q.to_string()));
                    fts_order = true;
                    idx += 1;
                }
            }
            _ => {
                validate_column_name(key, ent)?;
                let quoted_key = col_ref(key);

                if entity_field_is_json(ent, key)
                    && val
                        .as_object()
                        .is_some_and(|o| !o.keys().any(|k| k.starts_with('$')))
                {
                    where_clauses.push(format!("{quoted_key} = ?{idx}"));
                    values.push(json_to_sql_typed(ent, key, val));
                    idx += 1;
                } else if let Some(op_obj) = val.as_object() {
                    pylon_kernel::util::check_filter_operators(key, op_obj).map_err(|message| {
                        RuntimeError {
                            code: "INVALID_FILTER".into(),
                            message,
                        }
                    })?;
                    for (op, op_val) in op_obj {
                        match op.as_str() {
                            "$not" if op_val.is_null() => {
                                where_clauses.push(format!("{quoted_key} IS NOT NULL"));
                            }
                            "$not" => {
                                where_clauses.push(format!("{quoted_key} != ?{idx}"));
                                values.push(json_to_sql_typed(ent, key, op_val));
                                idx += 1;
                            }
                            "$eq" if op_val.is_null() => {
                                where_clauses.push(format!("{quoted_key} IS NULL"));
                            }
                            "$eq" => {
                                where_clauses.push(format!("{quoted_key} = ?{idx}"));
                                values.push(json_to_sql_typed(ent, key, op_val));
                                idx += 1;
                            }
                            "$eqAll" => {
                                if let Some(arr) = op_val.as_array() {
                                    for v in arr {
                                        if v.is_null() {
                                            where_clauses.push(format!("{quoted_key} IS NULL"));
                                        } else {
                                            where_clauses.push(format!("{quoted_key} = ?{idx}"));
                                            values.push(json_to_sql_typed(ent, key, v));
                                            idx += 1;
                                        }
                                    }
                                }
                            }
                            "$distinct" if op_val.is_null() => {
                                where_clauses.push(format!("{quoted_key} IS NOT NULL"));
                            }
                            "$distinct" => {
                                where_clauses.push(format!("{quoted_key} IS NOT ?{idx}"));
                                values.push(json_to_sql_typed(ent, key, op_val));
                                idx += 1;
                            }
                            "$distinctAll" => {
                                if let Some(arr) = op_val.as_array() {
                                    for v in arr {
                                        if v.is_null() {
                                            where_clauses.push(format!("{quoted_key} IS NOT NULL"));
                                        } else {
                                            where_clauses
                                                .push(format!("{quoted_key} IS NOT ?{idx}"));
                                            values.push(json_to_sql_typed(ent, key, v));
                                            idx += 1;
                                        }
                                    }
                                }
                            }
                            "$gt" => {
                                where_clauses.push(format!("{quoted_key} > ?{idx}"));
                                values.push(json_to_sql_typed(ent, key, op_val));
                                idx += 1;
                            }
                            "$gte" => {
                                where_clauses.push(format!("{quoted_key} >= ?{idx}"));
                                values.push(json_to_sql_typed(ent, key, op_val));
                                idx += 1;
                            }
                            "$lt" => {
                                where_clauses.push(format!("{quoted_key} < ?{idx}"));
                                values.push(json_to_sql_typed(ent, key, op_val));
                                idx += 1;
                            }
                            "$lte" => {
                                where_clauses.push(format!("{quoted_key} <= ?{idx}"));
                                values.push(json_to_sql_typed(ent, key, op_val));
                                idx += 1;
                            }
                            "$like" => {
                                where_clauses.push(format!("{quoted_key} LIKE ?{idx}"));
                                let pattern = format!("%{}%", op_val.as_str().unwrap_or(""));
                                values.push(Box::new(pattern));
                                idx += 1;
                            }
                            "$in" => {
                                if let Some(arr) = op_val.as_array() {
                                    if arr.is_empty() {
                                        where_clauses.push("0".into());
                                    } else {
                                        let placeholders: Vec<String> = arr
                                            .iter()
                                            .map(|v| {
                                                let p = format!("?{idx}");
                                                values.push(json_to_sql_typed(ent, key, v));
                                                idx += 1;
                                                p
                                            })
                                            .collect();
                                        where_clauses.push(format!(
                                            "{quoted_key} IN ({})",
                                            placeholders.join(", ")
                                        ));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                } else if val.is_null() {
                    where_clauses.push(format!("{quoted_key} IS NULL"));
                } else {
                    where_clauses.push(format!("{quoted_key} = ?{idx}"));
                    values.push(json_to_sql_typed(ent, key, val));
                    idx += 1;
                }
            }
        }
    }

    if let Some(rf) = row_filter {
        let mut rf_values = Vec::new();
        let rendered = sqlite_row_filter::render(entity, rf, entities, idx, &mut rf_values);
        if rendered.sql != "TRUE" {
            where_clauses.push(format!("({})", rendered.sql));
            for v in rf_values {
                values.push(Box::new(v));
            }
        }
    }

    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", where_clauses.join(" AND "))
    };
    let from_sql = if alias_t {
        format!("{} t", quote_ident(entity))
    } else {
        quote_ident(entity)
    };

    if count {
        let sql = format!("SELECT COUNT(*) FROM {from_sql}{join_clause}{where_sql}");
        return Ok((sql, values));
    }

    if order_clause.is_empty() {
        order_clause = if fts_order {
            " ORDER BY bm25(".to_string() + &quote_ident(&format!("{}_fts", entity)) + ")"
        } else if alias_t {
            " ORDER BY t.\"id\"".to_string()
        } else {
            format!(" ORDER BY {}.\"id\"", quote_ident(entity))
        };
    }

    let effective_limit = pylon_kernel::util::effective_query_limit(client_limit);
    let limit_clause = match client_offset {
        Some(off) => format!(" LIMIT {effective_limit} OFFSET {off}"),
        None => format!(" LIMIT {effective_limit}"),
    };
    let select_prefix = if alias_t {
        "t.*".to_string()
    } else {
        format!("{}.*", quote_ident(entity))
    };
    let sql = format!(
        "SELECT {select_prefix} FROM {from_sql}{join_clause}{where_sql}{order_clause}{limit_clause}"
    );
    Ok((sql, values))
}

fn row_to_json(row: &rusqlite::Row<'_>, fields: &[ManifestField]) -> serde_json::Value {
    let mut obj = serde_json::Map::new();

    let stmt = row.as_ref();
    let count = stmt.column_count();
    for i in 0..count {
        // Column names are short string slices into the prepared
        // statement; copy out into owned Strings before inserting into
        // the map (the slice borrow can't outlive the row).
        let name = match stmt.column_name(i) {
            Ok(n) => n.to_string(),
            Err(_) => continue,
        };
        let value = match row.get_ref(i) {
            Ok(rusqlite::types::ValueRef::Text(text)) => std::str::from_utf8(text)
                .map(|text| serde_json::Value::String(text.to_owned()))
                .unwrap_or(serde_json::Value::Null),
            Ok(rusqlite::types::ValueRef::Integer(number)) => {
                // Only integer columns need the SQLite boolean conversion.
                let is_bool = fields
                    .iter()
                    .any(|field| field.name == name && field.field_type == "bool");
                if is_bool {
                    serde_json::Value::Bool(number != 0)
                } else {
                    serde_json::Value::Number(number.into())
                }
            }
            Ok(rusqlite::types::ValueRef::Real(number)) => serde_json::Number::from_f64(number)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Ok(rusqlite::types::ValueRef::Blob(bytes)) => {
                let is_vector = fields
                    .iter()
                    .any(|field| field.name == name && field.field_type.starts_with("vector("));
                if is_vector {
                    pylon_storage::vector::unpack_f32(bytes)
                        .map(|values| pylon_storage::vector::f32s_to_json(&values))
                        .unwrap_or(serde_json::Value::Null)
                } else {
                    serde_json::Value::Null
                }
            }
            _ => serde_json::Value::Null,
        };
        obj.insert(name, value);
    }

    serde_json::Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_kernel::{ManifestField, ManifestIndex};

    #[test]
    fn crdt_field_mappings_are_shared_and_keep_validation_and_exclusions() {
        let manifest = AppManifest {
            entities: vec![
                ManifestEntity {
                    name: "Record".into(),
                    fields: vec![
                        ManifestField {
                            name: "title".into(),
                            field_type: "string".into(),
                            ..Default::default()
                        },
                        ManifestField {
                            name: "embedding".into(),
                            field_type: "vector(3)".into(),
                            optional: true,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                ManifestEntity {
                    name: "Invalid".into(),
                    fields: vec![ManifestField {
                        name: "flag".into(),
                        field_type: "bool".into(),
                        crdt: Some(pylon_kernel::CrdtAnnotation::Text),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let rt = Runtime::in_memory(manifest).unwrap();
        let ent = rt.require_entity("Record").unwrap();
        let first = rt.crdt_fields_for(ent).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].name, "title");
        let mut with_id = ent.clone();
        with_id.fields.push(ManifestField {
            name: "id".into(),
            field_type: "string".into(),
            ..Default::default()
        });
        assert_eq!(resolve_crdt_fields(&with_id).unwrap().len(), 1);
        for _ in 0..1000 {
            assert!(std::ptr::eq(first, rt.crdt_fields_for(ent).unwrap()));
        }
        let invalid = rt.require_entity("Invalid").unwrap();
        let expected = resolve_crdt_fields(invalid).unwrap_err();
        for _ in 0..2 {
            let error = rt.crdt_fields_for(invalid).unwrap_err();
            assert_eq!(error.code, expected.code);
            assert_eq!(error.message, expected.message);
        }
    }

    fn test_manifest() -> AppManifest {
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "Test".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "User".into(),
                fields: vec![
                    ManifestField {
                        name: "email".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: true,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                    ManifestField {
                        name: "displayName".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: false,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                ],
                indexes: vec![ManifestIndex {
                    name: "user_email".into(),
                    fields: vec!["email".into()],
                    unique: true,
                    where_clause: None,
                }],
                relations: vec![],
                search: None,
                crdt: true,
                sync: true,
                ..Default::default()
            }],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    /// Boot creates an index on every relation join column (see
    /// `AppManifest::ensure_relation_indexes`): `include` filters the child
    /// table by that column, and without the index each batched child
    /// query scans the table.
    #[test]
    fn boot_creates_an_index_on_relation_join_columns() {
        let mut manifest = test_manifest();
        let mut post = manifest.entities[0].clone();
        post.name = "Post".into();
        post.fields = vec![
            ManifestField {
                name: "authorId".into(),
                field_type: "string".into(),
                optional: false,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
            ManifestField {
                name: "groupKey".into(),
                field_type: "string".into(),
                optional: true,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
        ];
        post.indexes = vec![];
        post.relations = vec![pylon_kernel::ManifestRelation {
            name: "author".into(),
            target: "User".into(),
            field: "authorId".into(),
            many: false,
        }];
        post.crdt = false;
        manifest.entities[0].relations = vec![pylon_kernel::ManifestRelation {
            name: "posts".into(),
            target: "Post".into(),
            field: "groupKey".into(),
            many: true,
        }];
        manifest.entities.push(post);

        let rt = Runtime::in_memory(manifest).unwrap();
        let conn = rt.lock_write_conn().unwrap();
        let mut stmt = conn.prepare("PRAGMA index_list(\"Post\")").unwrap();
        let names: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(
            names.contains(&"Post_rel_authorId".to_string()),
            "one-relation FK column must be indexed: {names:?}"
        );
        assert!(
            names.contains(&"Post_rel_groupKey".to_string()),
            "many-relation join column on the target must be indexed: {names:?}"
        );
    }

    /// A manifest field built with `field.X().owner()` serializes its
    /// default as `{"$auth":"userId"}`. The storage-layer
    /// `apply_field_defaults` pass must NOT stamp that sentinel object
    /// as the field value — it has no auth context, and writing the
    /// literal `{"$auth":"userId"}` into the row would both corrupt the
    /// data and silently defeat the owner-stamp security guarantee
    /// (the row would carry a fake "owner" that's actually a sentinel,
    /// not a user id). Static literal defaults and `"now"` still fill.
    #[test]
    fn apply_field_defaults_skips_the_owner_auth_sentinel() {
        let owner_sentinel = serde_json::json!({ "$auth": "userId" });
        assert!(
            is_dynamic_default(&owner_sentinel),
            "the owner sentinel must be recognized as a dynamic default"
        );
        assert!(
            !is_dynamic_default(&serde_json::json!("now")),
            "\"now\" is a static default, not dynamic"
        );
        assert!(
            !is_dynamic_default(&serde_json::json!("active")),
            "a literal string default is not dynamic"
        );

        let mut m = test_manifest();
        let ent = &mut m.entities[0];
        ent.fields.push(ManifestField {
            name: "ownerId".into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: true,
            default: Some(owner_sentinel),
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        });
        ent.fields.push(ManifestField {
            name: "status".into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: Some(serde_json::json!("active")),
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        });

        let row = serde_json::json!({ "email": "a@b.com", "displayName": "A" });
        let filled = apply_field_defaults(&m, "User", &row);

        // The literal default fills as usual...
        assert_eq!(filled["status"], serde_json::json!("active"));
        // ...but the owner sentinel is left absent for the auth-aware
        // OwnerStampPlugin to fill — it must NOT be stamped as a value.
        assert!(
            filled.get("ownerId").is_none(),
            "owner sentinel must not be materialized at the storage layer; got {:?}",
            filled.get("ownerId")
        );
    }

    #[test]
    fn reset_for_tests_wipes_in_memory() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
        )
        .unwrap();
        assert_eq!(rt.list("User").unwrap().len(), 1);
        rt.reset_for_tests().unwrap();
        assert_eq!(rt.list("User").unwrap().len(), 0);
    }

    #[test]
    fn reset_for_tests_refuses_file_db() {
        let dir = std::env::temp_dir().join("pylon-reset-refuse");
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("db.sqlite");
        let _ = std::fs::remove_file(&db_path);
        let rt = Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap();
        let err = rt.reset_for_tests().unwrap_err();
        assert_eq!(err.code, "RESET_REFUSED");
        let _ = std::fs::remove_file(&db_path);
    }

    fn logged_event(row_id: &str) -> pylon_sync::ChangeEvent {
        pylon_sync::ChangeEvent {
            seq: 0,
            entity: "User".into(),
            row_id: row_id.into(),
            kind: pylon_sync::ChangeKind::Insert,
            data: Some(serde_json::json!({ "id": row_id })),
            prev_data: None,
            timestamp: "1Z".into(),
        }
    }

    // The head starts at the old allocator's high-water mark, which
    // becomes the gap floor, and a restart keeps both.
    #[test]
    fn sqlite_change_log_head_starts_at_the_old_counter_and_survives_restart() {
        use pylon_http::DataStore as _;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("db.sqlite");
        // A database from before the head table: the old counter at 150.
        rusqlite::Connection::open(&db_path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE _pylon_change_seq (id INTEGER PRIMARY KEY CHECK (id = 1), value INTEGER NOT NULL);\
                 INSERT INTO _pylon_change_seq VALUES (1, 150);",
            )
            .unwrap();
        {
            let rt = Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap();
            let head = rt.bootstrap_change_log().unwrap();
            assert_eq!((head.seq, head.gap_floor), (150, 150));
            let mut events = vec![logged_event("u1")];
            rt.in_transaction(&mut |tx| tx.log_changes(&mut events))
                .unwrap();
            assert_eq!(events[0].seq, 151);
        }
        let rt = Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap();
        let head = rt.bootstrap_change_log().unwrap();
        assert_eq!((head.seq, head.gap_floor), (151, 150));
        assert_eq!(rt.sqlite_change_log_pull_range(150, 10).unwrap().len(), 1);
    }

    // A deploy with an older version pinned ran on the database: that server
    // moved the old counter and logged changes, and left the head behind. The
    // next start of this version must save changes again.
    #[test]
    fn sqlite_saves_again_after_an_older_server_used_higher_numbers() {
        use pylon_http::DataStore as _;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("db.sqlite");
        let save = |rt: &Runtime, id: &str| -> u64 {
            let mut events = vec![logged_event(id)];
            rt.in_transaction(&mut |tx| tx.log_changes(&mut events))
                .unwrap();
            events[0].seq
        };
        assert_eq!(
            save(
                &Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap(),
                "u1"
            ),
            1
        );
        rusqlite::Connection::open(&db_path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE _pylon_change_seq (id INTEGER PRIMARY KEY CHECK (id = 1), value INTEGER NOT NULL);\
                 INSERT INTO _pylon_change_seq VALUES (1, 1000);\
                 INSERT INTO _pylon_change_log SELECT 2, entity, 'u2', kind, data, prev_data, timestamp \
                 FROM _pylon_change_log WHERE seq = 1;",
            )
            .unwrap();
        let rt = Arc::new(Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap());
        let head = rt.bootstrap_change_log().unwrap();
        assert_eq!((head.seq, head.gap_floor), (1000, 0));
        let log = crate::server::build_persistent_change_log(&rt).unwrap();
        assert_eq!(log.durable_seq(), 1000);
        let mut events = vec![logged_event("u3")];
        rt.in_transaction(&mut |tx| tx.log_changes(&mut events))
            .unwrap();
        assert_eq!(events[0].seq, 1001);
        log.append_committed(events);

        // A client that took its snapshot after the restart gets the change.
        let pull = |last_seq| log.pull(&pylon_sync::SyncCursor { last_seq }, 10);
        let page = pull(1000).unwrap();
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.cursor.last_seq, 1001);
        // The numbers between 2 and 1001 may be events the older server sent
        // but did not log, or events retention removed: a client behind them
        // resyncs.
        assert!(matches!(
            pull(2),
            Err(pylon_sync::PullError::ResyncRequired { .. })
        ));
    }

    // A failed write takes no number and leaves no log row.
    #[test]
    fn sqlite_rolled_back_write_uses_no_number() {
        use pylon_http::DataStore as _;
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let err = rt
            .in_transaction(&mut |tx| {
                tx.log_changes(&mut [logged_event("u1")])?;
                Err(pylon_http::DataError {
                    code: "ABORT".into(),
                    message: "abort".into(),
                })
            })
            .unwrap_err();
        assert_eq!(err.code, "ABORT");
        let mut events = vec![logged_event("u2")];
        rt.in_transaction(&mut |tx| tx.log_changes(&mut events))
            .unwrap();
        assert_eq!(events[0].seq, 1);
        assert_eq!(rt.bootstrap_change_log().unwrap().seq, 1);
    }

    // An in-memory database numbers its events but keeps no log rows:
    // nothing reads them back, and they would grow for the process's life.
    // A file database keeps them.
    #[test]
    fn sqlite_in_memory_numbers_events_without_log_rows() {
        use pylon_http::DataStore as _;
        let log_rows = |rt: &Runtime| -> i64 {
            rt.lock_conn_pub()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM _pylon_change_log", [], |r| r.get(0))
                .unwrap()
        };
        let memory = Runtime::in_memory(test_manifest()).unwrap();
        for expected in 1..=3 {
            let mut events = vec![logged_event("u1")];
            memory
                .in_transaction(&mut |tx| tx.log_changes(&mut events))
                .unwrap();
            assert_eq!(events[0].seq, expected);
        }
        assert_eq!(log_rows(&memory), 0);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.sqlite");
        let file = Runtime::open(path.to_str().unwrap(), test_manifest()).unwrap();
        let mut events = vec![logged_event("u1")];
        file.in_transaction(&mut |tx| tx.log_changes(&mut events))
            .unwrap();
        assert_eq!(events[0].seq, 1);
        assert_eq!(log_rows(&file), 1);
    }

    #[test]
    fn insert_and_get() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
            )
            .unwrap();
        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(row["email"], "a@b.com");
    }

    /// Optimistic-mutation contract: a well-formed client-provided id
    /// is used verbatim for the inserted row, so the optimistic ghost
    /// the client painted and the canonical broadcast share the same
    /// `row_id` and the WS update is an in-place merge.
    #[test]
    fn insert_honors_client_provided_id() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let client_id = "0123456789abcdef0123456789abcdef01234567";
        let id = rt
            .insert(
                "User",
                &serde_json::json!({
                    "id": client_id,
                    "email": "client@example.com",
                    "displayName": "C",
                }),
            )
            .unwrap();
        assert_eq!(id, client_id, "runtime must echo client-provided id");
        let row = rt.get_by_id("User", client_id).unwrap().unwrap();
        assert_eq!(row["email"], "client@example.com");
    }

    /// A client-provided id that doesn't match Pylon's 40-char hex
    /// shape gets rejected before it touches the database. Without
    /// this guard, ULIDs and slugs would corrupt cursor pagination
    /// (which assumes lex-sortable fixed-width ids).
    #[test]
    fn insert_rejects_malformed_client_id() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let err = rt
            .insert(
                "User",
                &serde_json::json!({
                    "id": "01HX9YPK0V3J6Y0K7X2KZ8RQGT", // ULID — 26 chars
                    "email": "ulid@example.com",
                    "displayName": "U",
                }),
            )
            .expect_err("ULID must be rejected");
        assert_eq!(err.code, "INVALID_ID");
    }

    /// PK collision on a client-provided id surfaces as a typed
    /// OPTIMISTIC_ID_CONFLICT — distinct from a generic INSERT_FAILED
    /// — so retry logic on the client can mint a fresh id and re-issue
    /// instead of treating the collision as a fatal write error.
    #[test]
    fn insert_id_collision_returns_typed_error() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let client_id = "fedcba9876543210fedcba9876543210fedcba98";
        rt.insert(
            "User",
            &serde_json::json!({
                "id": client_id,
                "email": "first@example.com",
                "displayName": "First",
            }),
        )
        .unwrap();
        let err = rt
            .insert(
                "User",
                &serde_json::json!({
                    "id": client_id,
                    "email": "second@example.com",
                    "displayName": "Second",
                }),
            )
            .expect_err("duplicate id must fail");
        assert_eq!(err.code, "OPTIMISTIC_ID_CONFLICT");
    }

    /// Only a duplicate id is OPTIMISTIC_ID_CONFLICT, on the plain insert
    /// and on the transaction store the entity API writes through: a new
    /// id cannot resolve a duplicate email.
    #[test]
    fn only_a_duplicate_id_is_an_id_conflict_on_both_insert_paths() {
        use pylon_http::DataStore as _;
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let first = serde_json::json!({"email": "a@example.com", "displayName": "A"});
        let id = Runtime::insert(&rt, "User", &first).unwrap();
        let same_email = serde_json::json!({"email": "a@example.com", "displayName": "B"});
        let same_id = serde_json::json!({"id": id, "email": "b@example.com", "displayName": "B"});

        let plain = |data: &serde_json::Value| Runtime::insert(&rt, "User", data).unwrap_err().code;
        let in_tx = |data: &serde_json::Value| {
            rt.in_transaction(&mut |tx| tx.insert("User", data).map(|_| ()))
                .unwrap_err()
                .code
        };
        for code in [plain(&same_email), in_tx(&same_email)] {
            assert_ne!(code, "OPTIMISTIC_ID_CONFLICT");
        }
        for code in [plain(&same_id), in_tx(&same_id)] {
            assert_eq!(code, "OPTIMISTIC_ID_CONFLICT");
        }
    }

    /// Regression: when a new field is added in the middle of a manifest,
    /// SQLite ALTER TABLE ADD COLUMN appends it to the end of the table.
    /// The previous `row_to_json` read columns by positional index in
    /// manifest order, so existing data shifted into the wrong fields
    /// on every read (createdAt's value showed up as the new field's,
    /// and vice versa). row_to_json now reads by column name from the
    /// row's own metadata, so the bug can't recur regardless of
    /// migration order.
    #[test]
    fn row_decoding_preserves_sqlite_types_and_invalid_value_behavior() {
        let conn = Connection::open_in_memory().unwrap();
        let fields: Vec<_> = [
            ("flag", "bool"),
            ("real_flag", "bool"),
            ("vector", "vector(2)"),
            ("bad_vector", "vector(2)"),
        ]
        .into_iter()
        .map(|(name, field_type)| ManifestField {
            name: name.into(),
            field_type: field_type.into(),
            ..Default::default()
        })
        .collect();
        let sql = "SELECT 1 AS flag, 0.5 AS real_flag, 7 AS unknown_integer, 'text' AS text, NULL AS empty, CAST(x'ff' AS TEXT) AS invalid_text, x'0102' AS blob, x'0000803f00000040' AS vector, x'01' AS bad_vector";
        let value = conn
            .query_row(sql, [], |row| Ok(row_to_json(row, &fields)))
            .unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "flag": true, "real_flag": 0.5, "unknown_integer": 7, "text": "text", "empty": null,
                "invalid_text": null, "blob": null, "vector": [1.0, 2.0], "bad_vector": null,
            })
        );
    }

    #[test]
    fn row_to_json_handles_columns_added_out_of_manifest_order() {
        // Manifest: id, email, displayName, avatarColor, createdAt
        let mut manifest = test_manifest();
        manifest.entities[0].fields = vec![
            ManifestField {
                name: "email".into(),
                field_type: "string".into(),
                optional: false,
                unique: true,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
            ManifestField {
                name: "displayName".into(),
                field_type: "string".into(),
                optional: false,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
            ManifestField {
                name: "avatarColor".into(),
                field_type: "string".into(),
                optional: true,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
            ManifestField {
                name: "createdAt".into(),
                field_type: "datetime".into(),
                optional: true,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
        ];
        // Important: turn off CRDT mode for this test — CRDT mode writes
        // the projection back to SQLite explicitly per-field, so it
        // wouldn't exercise the column-order bug we're regressing
        // against. The bug bites the legacy path that still does
        // `INSERT (id, email, displayName, ...) VALUES (...)` and then
        // `SELECT * ... → row_to_json` to read it back.
        manifest.entities[0].crdt = false;
        let rt = Runtime::in_memory(manifest).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({
                    "email": "a@b.com",
                    "displayName": "Alice",
                    "avatarColor": "#abc",
                    "createdAt": "2026-01-01T00:00:00Z",
                }),
            )
            .unwrap();

        // Simulate an ALTER TABLE ADD COLUMN that appends a new field
        // at the end of the SQLite table even though the manifest
        // places it in the middle. This is the exact shape of what
        // happens when a user adds a new field between existing ones
        // and pylon dev migrates the table forward.
        {
            let conn = rt.lock_write_conn().unwrap();
            conn.execute("ALTER TABLE \"User\" ADD COLUMN \"passwordHash\" TEXT", [])
                .unwrap();
            conn.execute(
                "UPDATE \"User\" SET \"passwordHash\" = ?1 WHERE \"id\" = ?2",
                rusqlite::params!["hashed-password", &id],
            )
            .unwrap();
        }
        // Update the in-memory manifest to reflect the new field
        // sitting between avatarColor and createdAt — this is what the
        // regenerated manifest would look like.
        // (We mutate via the storage path to mirror the actual flow.)

        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        // The crucial assertions: each column maps to its own value,
        // not the value of whichever column happens to share its
        // SQLite position.
        assert_eq!(row["email"], "a@b.com");
        assert_eq!(row["displayName"], "Alice");
        assert_eq!(row["avatarColor"], "#abc");
        assert_eq!(row["createdAt"], "2026-01-01T00:00:00.000Z");
        assert_eq!(row["passwordHash"], "hashed-password");
    }

    /// Regression: when an entity's text-field set changes, its
    /// `<Entity>_fts` FTS5 table must be rebuilt at boot. Migrations only
    /// ALTER the entity table; before this fix the FTS table (created
    /// IF NOT EXISTS) kept its old columns while the sync triggers —
    /// dropped alongside a SQLite table-rebuild migration and recreated
    /// at boot from the CURRENT manifest — referenced the new field. The
    /// first INSERT then failed with "table <Entity>_fts has no column
    /// named <newField>" (hit live: Batch gained `backgrounds`).
    #[test]
    fn fts_table_rebuilt_when_entity_gains_a_text_field() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("app.db");
        let db = db_path.to_str().unwrap();

        // v1: User(email, displayName). Write one row and close.
        let old_id;
        {
            let mut manifest = test_manifest();
            manifest.entities[0].crdt = false;
            let rt = Runtime::open(db, manifest).unwrap();
            old_id = rt
                .insert(
                    "User",
                    &serde_json::json!({"email": "a@b.com", "displayName": "Alice Zephyr"}),
                )
                .unwrap();
        }

        // Simulate `pylon migrate` adding the new column — plus the trigger
        // loss that comes with a SQLite table-rebuild migration (dropping or
        // renaming a table drops its triggers).
        {
            let conn = Connection::open(db).unwrap();
            conn.execute("ALTER TABLE \"User\" ADD COLUMN \"bio\" TEXT", [])
                .unwrap();
            for t in ["User_fts_ai", "User_fts_ad", "User_fts_au"] {
                conn.execute(&format!("DROP TRIGGER IF EXISTS \"{t}\""), [])
                    .unwrap();
            }
        }

        // v2: the manifest now declares `bio`. Boot must reconcile the FTS
        // table with the new text-field set.
        let mut manifest = test_manifest();
        manifest.entities[0].crdt = false;
        manifest.entities[0].fields.push(ManifestField {
            name: "bio".into(),
            field_type: "string".into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        });
        let rt = Runtime::open(db, manifest).unwrap();

        // Pre-fix this insert crashed: the recreated AFTER INSERT trigger
        // wrote `bio` into an FTS table that didn't have the column.
        rt.insert(
            "User",
            &serde_json::json!({
                "email": "b@c.com",
                "displayName": "Bob",
                "bio": "quixotic wanderer",
            }),
        )
        .unwrap();

        // The new text field is searchable...
        let hits = rt
            .query_filtered("User", &serde_json::json!({"$search": "quixotic"}))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["email"], "b@c.com");
        // ...and the rebuild backfilled the row written under the old schema.
        let hits = rt
            .query_filtered("User", &serde_json::json!({"$search": "Zephyr"}))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["id"], serde_json::json!(old_id));
    }

    /// SQLite stores bool columns as INTEGER 0/1. Reads MUST map them back
    /// to JSON booleans per the schema: raw 0/1 breaks every typed client
    /// (Swift's `0 → Bool` decode throws, so rows silently vanish from
    /// generated-struct queries; strict JS `=== false` checks fail too).
    #[test]
    fn bool_fields_read_back_as_json_booleans_not_ints() {
        let mut manifest = test_manifest();
        manifest.entities[0].fields = vec![
            ManifestField {
                name: "email".into(),
                field_type: "string".into(),
                optional: false,
                unique: true,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
            ManifestField {
                name: "isWarmup".into(),
                field_type: "bool".into(),
                optional: false,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
            ManifestField {
                name: "isCompleted".into(),
                field_type: "bool".into(),
                optional: false,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
            ManifestField {
                name: "reps".into(),
                field_type: "int".into(),
                optional: true,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            },
        ];
        manifest.entities[0].crdt = false;
        let rt = Runtime::in_memory(manifest).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({
                    "email": "b@c.com",
                    "isWarmup": false,
                    "isCompleted": true,
                    "reps": 5,
                }),
            )
            .unwrap();

        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(
            row["isWarmup"],
            serde_json::Value::Bool(false),
            "bool false must read back as JSON false, not 0 — got {:?}",
            row["isWarmup"]
        );
        assert_eq!(row["isCompleted"], serde_json::Value::Bool(true));
        // Ints stay numbers — only schema-typed bools convert.
        assert_eq!(row["reps"], serde_json::Value::Number(5.into()));

        let listed = rt.list("User").unwrap();
        let listed_row = listed
            .iter()
            .find(|r| r["id"] == serde_json::Value::String(id.clone()))
            .unwrap();
        assert_eq!(listed_row["isCompleted"], serde_json::Value::Bool(true));
    }

    /// CRDT-mode entities (the default) populate the sidecar snapshot
    /// table on every write — the LoroDoc is the source of truth, the
    /// SQLite row is the materialized projection. This proves the CRDT
    /// branch in `insert` actually fires.
    #[test]
    fn crdt_default_writes_through_loro_store() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "x@y.com", "displayName": "Eric"}),
            )
            .unwrap();

        // Sidecar contains exactly one snapshot for the new row.
        let conn = rt.lock_write_conn().unwrap();
        let snap_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _pylon_crdt_snapshots
                 WHERE entity = ?1 AND row_id = ?2",
                rusqlite::params!["User", &id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(snap_count, 1, "sidecar should have one row after insert");

        // Loro doc is cached in memory after the write — proves
        // get_or_hydrate ran during apply_patch.
        assert!(rt.crdt_store().cached_rows() >= 1);

        // SQLite materialized view has the projected row.
        drop(conn);
        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(row["email"], "x@y.com");
        assert_eq!(row["displayName"], "Eric");
    }

    /// Updates write through the LoroDoc as well — verifies the sidecar
    /// snapshot grows (Loro tracks new ops) and the materialized row
    /// reflects the new value.
    #[test]
    fn crdt_update_persists_new_snapshot() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "x@y.com", "displayName": "Eric"}),
            )
            .unwrap();

        let snap_after_insert: Vec<u8> = {
            let conn = rt.lock_write_conn().unwrap();
            crate::loro_store::stored_snapshot_sqlite(&conn, "User", &id)
                .map(|s| s.unwrap())
                .unwrap()
        };

        rt.update("User", &id, &serde_json::json!({"displayName": "Eric C"}))
            .unwrap();

        let snap_after_update: Vec<u8> = {
            let conn = rt.lock_write_conn().unwrap();
            crate::loro_store::stored_snapshot_sqlite(&conn, "User", &id)
                .map(|s| s.unwrap())
                .unwrap()
        };

        assert_ne!(
            snap_after_insert, snap_after_update,
            "snapshot bytes should change after an update"
        );

        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(row["displayName"], "Eric C");
        assert_eq!(row["email"], "x@y.com");
    }

    /// Regression: the transaction-bound insert path (`insert_with_conn`, which
    /// sits behind EVERY server-function / action `ctx.db.insert`) must seed the
    /// row's LoroDoc the same way `Runtime::insert` does. Before the fix it did
    /// a raw SQL insert with no CRDT seeding, so a row created by a server
    /// function had an EMPTY LoroDoc — and the first `/api/crdt` update projected
    /// NULLs over every non-CRDT column (foreign keys, tenant scope, …), failing
    /// NOT NULL constraints and clobbering data. Asserting a sidecar snapshot
    /// exists after `insert_with_conn` fails loudly if the seeding regresses.
    #[test]
    fn insert_with_conn_seeds_crdt_sidecar() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = {
            let conn = rt.lock_write_conn().unwrap();
            with_write_tx(&rt, &conn, || {
                rt.insert_with_conn(
                    &conn,
                    "User",
                    &serde_json::json!({"email": "tx@y.com", "displayName": "Tx"}),
                )
            })
            .unwrap()
        };

        // A CRDT snapshot exists for the row → the LoroDoc was seeded in the
        // same transaction. Pre-fix this count was 0.
        let conn = rt.lock_write_conn().unwrap();
        let snap_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _pylon_crdt_snapshots
                 WHERE entity = 'User' AND row_id = ?1",
                rusqlite::params![&id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            snap_count, 1,
            "insert_with_conn must seed the CRDT sidecar (one snapshot row)"
        );

        // And the materialized row carries every field the seed captured.
        drop(conn);
        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(row["email"], "tx@y.com");
        assert_eq!(row["displayName"], "Tx");
    }

    /// The User row's CRDT doc as JSON: the cached doc when there is one.
    fn user_doc(rt: &Runtime, conn: &rusqlite::Connection, id: &str) -> serde_json::Value {
        let ent = rt.require_entity("User").unwrap();
        let fields = rt.crdt_fields_for(ent).unwrap();
        let bytes = rt.crdt_store().snapshot(conn, "User", id).unwrap();
        let doc = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&doc, &bytes).unwrap();
        pylon_crdt::project_doc_to_json(&doc, &fields)
    }

    /// A write through `update_with_conn` (a mutation's `ctx.db.update`, a
    /// shard's buffered write) changes the row's CRDT doc in the same
    /// transaction; a rollback leaves neither, in the database or in the
    /// doc cache.
    #[test]
    fn update_with_conn_changes_the_crdt_doc_and_a_rollback_undoes_it() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let conn = rt.lock_write_conn().unwrap();
        let id = with_write_tx(&rt, &conn, || {
            rt.insert_with_conn(
                &conn,
                "User",
                &serde_json::json!({"email": "u@y.com", "displayName": "Before"}),
            )
        })
        .unwrap();

        with_write_tx(&rt, &conn, || {
            rt.update_with_conn(
                &conn,
                "User",
                &id,
                &serde_json::json!({"displayName": "After"}),
            )
        })
        .unwrap();
        assert_eq!(user_doc(&rt, &conn, &id)["displayName"], "After");

        // Rolled back: the cached doc goes with it.
        begin_write(&conn).unwrap();
        rt.update_with_conn(
            &conn,
            "User",
            &id,
            &serde_json::json!({"displayName": "Gone"}),
        )
        .unwrap();
        assert_eq!(user_doc(&rt, &conn, &id)["displayName"], "Gone");
        rt.rollback_write(&conn).unwrap();
        assert_eq!(user_doc(&rt, &conn, &id)["displayName"], "After");
        drop(conn);
        assert_eq!(
            rt.get_by_id("User", &id).unwrap().unwrap()["displayName"],
            "After"
        );
    }

    /// The function-transaction path: a mutation's `ctx.db.update` goes
    /// through `TxStore` on the held write connection, and a handler error
    /// ends the transaction with `rollback_write`. A reader afterwards (the
    /// `crdt_snapshot` path WS subscribers and CRDT pulls use) gets the
    /// committed doc, not the rolled-back edit left in the doc cache.
    #[test]
    fn a_rolled_back_function_transaction_leaves_no_crdt_edit_in_the_cache() {
        use pylon_http::DataStore;
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "f@y.com", "displayName": "Committed"}),
            )
            .unwrap();
        let read = |rt: &Runtime| {
            let bytes = rt.crdt_snapshot("User", &id).unwrap().unwrap();
            let doc = pylon_crdt::loro::LoroDoc::new();
            pylon_crdt::apply_update(&doc, &bytes).unwrap();
            let fields = rt
                .crdt_fields_for(rt.require_entity("User").unwrap())
                .unwrap();
            pylon_crdt::project_doc_to_json(&doc, &fields)
        };
        // The doc is cached before the transaction, as on a live server.
        assert_eq!(read(&rt)["displayName"], "Committed");
        {
            let conn = rt.lock_conn_pub().unwrap();
            begin_write(&conn).unwrap();
            let tx = crate::datastore::TxStore::new(&rt, &conn);
            assert!(tx
                .update(
                    "User",
                    &id,
                    &serde_json::json!({"displayName": "RolledBack"})
                )
                .unwrap());
            drop(tx);
            rt.rollback_write(&conn).unwrap();
        }
        assert_eq!(read(&rt)["displayName"], "Committed");
        assert_eq!(
            rt.get_by_id("User", &id).unwrap().unwrap()["displayName"],
            "Committed"
        );
    }

    /// Review P3: SQLite stored a datetime string as written and Postgres
    /// formatted its own, so precision was mixed (`...34.500Z` sorts
    /// before `...34Z` as a string) and the backends disagreed. Every
    /// write now stores UTC with three fractional digits, the form
    /// Postgres returns, and filter operands are compared in that form.
    #[test]
    fn datetimes_are_stored_in_one_form() {
        let mut manifest = test_manifest();
        manifest.entities[0]
            .fields
            .push(pylon_kernel::ManifestField {
                name: "seenAt".into(),
                field_type: "datetime".into(),
                optional: true,
                unique: false,
                crdt: None,
                server_only: false,
                readonly: false,
                default: None,
                enum_values: None,
                encrypted: false,
                sync_omit: false,
                max_length: None,
                unsearchable: false,
            });
        let rt = Runtime::in_memory(manifest).unwrap();
        let insert = |email: &str, seen: &str| {
            rt.insert(
                "User",
                &serde_json::json!({"email": email, "displayName": "d", "seenAt": seen}),
            )
            .unwrap()
        };
        let whole = insert("a@x.com", "2026-04-29T14:28:34Z");
        let half = insert("b@x.com", "2026-04-29T16:28:34.5+02:00");
        let seen = |id: &str| rt.get_by_id("User", id).unwrap().unwrap()["seenAt"].clone();
        assert_eq!(seen(&whole), "2026-04-29T14:28:34.000Z");
        assert_eq!(seen(&half), "2026-04-29T14:28:34.500Z");
        assert!(seen(&whole).as_str() < seen(&half).as_str());
        rt.update(
            "User",
            &whole,
            &serde_json::json!({"seenAt": "2026-04-29T14:28:35.1Z"}),
        )
        .unwrap();
        assert_eq!(seen(&whole), "2026-04-29T14:28:35.100Z");
        // A filter written in another form matches the stored value.
        let found = pylon_http::DataStore::query_filtered(
            &rt,
            "User",
            &serde_json::json!({"seenAt": "2026-04-29T14:28:34.5Z"}),
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["id"], half);
    }

    /// A COMMIT that fails ends the transaction and drops the CRDT docs it
    /// changed from the cache, as a rollback does.
    #[test]
    fn a_failed_commit_drops_the_crdt_docs_it_changed() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let conn = rt.lock_write_conn().unwrap();
        let id = with_write_tx(&rt, &conn, || {
            rt.insert_with_conn(
                &conn,
                "User",
                &serde_json::json!({"email": "c@y.com", "displayName": "Kept"}),
            )
        })
        .unwrap();
        // A deferred foreign key fails at COMMIT, not at the insert.
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (
                 parent_id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED
             );",
        )
        .unwrap();
        let failed = with_write_tx(&rt, &conn, || {
            rt.update_with_conn(
                &conn,
                "User",
                &id,
                &serde_json::json!({"displayName": "Lost"}),
            )?;
            conn.execute("INSERT INTO child (parent_id) VALUES (42)", [])
                .map_err(|e| RuntimeError {
                    code: "TEST".into(),
                    message: e.to_string(),
                })?;
            Ok(())
        });
        assert_eq!(failed.unwrap_err().code, "TX_COMMIT_FAILED");
        assert!(conn.is_autocommit(), "the transaction was left open");
        assert_eq!(user_doc(&rt, &conn, &id)["displayName"], "Kept");
        drop(conn);
        assert_eq!(
            rt.get_by_id("User", &id).unwrap().unwrap()["displayName"],
            "Kept"
        );
    }

    /// A manifest with a `Doc` entity holding every CRDT field kind.
    fn doc_manifest(crdt: bool) -> AppManifest {
        let mut manifest = serde_json::to_value(test_manifest()).unwrap();
        let base = manifest["entities"][0]["fields"][1].clone();
        let field = |name: &str, ty: &str, crdt: Option<&str>, optional: bool| {
            let mut f = base.clone();
            let obj = f.as_object_mut().unwrap();
            obj.insert("name".into(), serde_json::json!(name));
            let type_key = obj
                .iter()
                .find(|(_, v)| v.as_str() == Some("string"))
                .map(|(k, _)| k.clone())
                .unwrap();
            obj.insert(type_key, serde_json::json!(ty));
            obj.insert("crdt".into(), serde_json::json!(crdt));
            obj.insert("optional".into(), serde_json::json!(optional));
            f
        };
        let mut doc = manifest["entities"][0].clone();
        doc["name"] = serde_json::json!("Doc");
        doc["crdt"] = serde_json::json!(crdt);
        doc["fields"] = serde_json::json!([
            field("title", "string", None, false),
            field("meta", "json", None, false),
            field("tags", "json", Some("list"), false),
            field("order", "json", Some("movable-list"), true),
            field("outline", "json", Some("tree"), true),
            field("likes", "int", Some("counter"), false),
            field("done", "bool", None, false),
            field("body", "richtext", None, true),
        ]);
        manifest["entities"].as_array_mut().unwrap().push(doc);
        serde_json::from_value(manifest).unwrap()
    }

    fn doc_values(rt: &Runtime, id: &str) -> serde_json::Value {
        let ent = rt.require_entity("Doc").unwrap();
        let fields = rt.crdt_fields_for(ent).unwrap();
        let conn = rt.lock_write_conn().unwrap();
        rt.crdt_store().project(&conn, "Doc", id, &fields).unwrap()
    }

    fn fresh_doc() -> serde_json::Value {
        serde_json::json!({
            "title": "a", "meta": {"k": 1}, "tags": ["x"], "order": ["m", "n"],
            "outline": [{"id": "root", "parent": null}], "likes": 3,
            "done": false, "body": "hello",
        })
    }

    /// The reconcile sets register, text, and list fields to the row where
    /// they differ (JSON parsed, a null text as empty), writes a counter's
    /// total from the doc into the row, gives a row with no doc one from
    /// its values, and leaves a row already in line unchanged, a tree
    /// stored in another node order included.
    #[test]
    fn the_crdt_reconcile_handles_every_field_kind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let path = path.to_str().unwrap();
        let rt = Runtime::open(path, doc_manifest(true)).unwrap();
        let stale = rt.insert("Doc", &fresh_doc()).unwrap();
        let in_line = rt.insert("Doc", &fresh_doc()).unwrap();
        let bare = rt.insert("Doc", &fresh_doc()).unwrap();
        // A tree stored in its own node order, a root with no parent key.
        let mut tree_row = fresh_doc();
        tree_row["outline"] = serde_json::json!([{"id": "b", "parent": "a"}, {"id": "a"}]);
        let tree = rt.insert("Doc", &tree_row).unwrap();
        let snapshot = |id: &str| -> Vec<u8> {
            crate::loro_store::stored_snapshot_sqlite(&rt.lock_write_conn().unwrap(), "Doc", id)
                .unwrap()
                .unwrap()
        };
        {
            let conn = rt.lock_write_conn().unwrap();
            conn.execute(
                "UPDATE \"Doc\" SET \"title\" = 'b', \"meta\" = '{\"k\":2}',
                        \"tags\" = '[\"x\",\"y\"]', \"likes\" = 10, \"done\" = 1,
                        \"body\" = NULL
                  WHERE \"id\" = ?1",
                [&stale],
            )
            .unwrap();
            // A row from before inserts seeded a doc: no snapshot.
            conn.execute(
                "DELETE FROM _pylon_crdt_snapshots WHERE entity = 'Doc' AND row_id = ?1",
                [&bare],
            )
            .unwrap();
        }
        rt.crdt_store().clear_cache();
        let before = snapshot(&in_line);
        let tree_before = snapshot(&tree);
        rt.reconcile_crdt_docs().unwrap();
        rt.crdt_store().clear_cache();

        let doc = doc_values(&rt, &stale);
        assert_eq!(doc["title"], "b");
        assert_eq!(doc["meta"], serde_json::json!({"k": 2}));
        assert_eq!(doc["done"], true);
        assert!(
            doc["body"].is_null() || doc["body"] == "",
            "{}",
            doc["body"]
        );
        // A list takes the row's value; a counter's total stays the doc's,
        // and the row takes it (a server write stored its increment).
        assert_eq!(doc["tags"], serde_json::json!(["x", "y"]));
        assert_eq!(doc["likes"].as_f64(), Some(3.0));
        assert_eq!(
            rt.get_by_id("Doc", &stale).unwrap().unwrap()["likes"].as_i64(),
            Some(3)
        );

        let seeded = doc_values(&rt, &bare);
        assert_eq!(seeded["title"], "a");
        assert_eq!(seeded["meta"], serde_json::json!({"k": 1}));
        assert_eq!(seeded["tags"], serde_json::json!(["x"]));
        assert_eq!(seeded["order"], serde_json::json!(["m", "n"]));
        assert_eq!(seeded["outline"][0]["id"], "root");
        assert_eq!(seeded["likes"].as_f64(), Some(3.0));
        assert_eq!(seeded["body"], "hello");

        assert_eq!(snapshot(&in_line), before);
        assert_eq!(snapshot(&tree), tree_before);
    }

    /// A field the doc cannot take is skipped on its own: the row's other
    /// fields still reach its doc.
    #[test]
    fn a_bad_field_does_not_keep_the_others_from_the_doc() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        {
            let conn = rt.lock_write_conn().unwrap();
            conn.execute(
                "UPDATE \"Doc\" SET \"likes\" = 'n/a', \"title\" = 'kept' WHERE \"id\" = ?1",
                [&id],
            )
            .unwrap();
            conn.execute(
                "DELETE FROM _pylon_crdt_snapshots WHERE entity = 'Doc' AND row_id = ?1",
                [&id],
            )
            .unwrap();
        }
        rt.crdt_store().clear_cache();
        rt.reconcile_crdt_docs().unwrap();
        rt.crdt_store().clear_cache();
        let doc = doc_values(&rt, &id);
        assert_eq!(doc["title"], "kept");
        assert_eq!(doc["meta"], serde_json::json!({"k": 1}));
    }

    /// The reconcile runs once per entity; an entity that stops being CRDT
    /// loses its progress, so it is read again when it is CRDT again.
    #[test]
    fn the_crdt_reconcile_runs_once_and_again_after_crdt_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let path = path.to_str().unwrap();
        let id = {
            let rt = Runtime::open(path, doc_manifest(true)).unwrap();
            let id = rt.insert("Doc", &fresh_doc()).unwrap();
            rt.reconcile_crdt_docs().unwrap();
            let conn = rt.lock_write_conn().unwrap();
            conn.execute(
                "UPDATE \"Doc\" SET \"title\" = 'later' WHERE \"id\" = ?1",
                [&id],
            )
            .unwrap();
            id
        };
        {
            // Done: a later difference is left alone.
            let rt = Runtime::open(path, doc_manifest(true)).unwrap();
            rt.reconcile_crdt_docs().unwrap();
            assert_eq!(doc_values(&rt, &id)["title"], "a");
        }
        {
            let rt = Runtime::open(path, doc_manifest(false)).unwrap();
            rt.reconcile_crdt_docs().unwrap();
        }
        let rt = Runtime::open(path, doc_manifest(true)).unwrap();
        rt.reconcile_crdt_docs().unwrap();
        assert_eq!(doc_values(&rt, &id)["title"], "later");
    }

    /// Progress recorded under an earlier version of the reconcile's rules
    /// is discarded: the entity runs again from its first row.
    #[test]
    fn the_crdt_reconcile_runs_again_under_new_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        rt.reconcile_crdt_docs().unwrap();
        {
            let conn = rt.lock_write_conn().unwrap();
            conn.execute(
                "UPDATE \"Doc\" SET \"title\" = 'newer' WHERE \"id\" = ?1",
                [&id],
            )
            .unwrap();
            conn.execute("UPDATE _pylon_crdt_reconcile SET version = 0", [])
                .unwrap();
        }
        rt.reconcile_crdt_docs().unwrap();
        assert_eq!(doc_values(&rt, &id)["title"], "newer");
    }

    /// The reconcile pages through the rows and resumes after the last row
    /// it recorded; rows before it are not read again.
    #[test]
    fn the_crdt_reconcile_pages_and_resumes_after_its_last_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let mut ids: Vec<String> = (0..5)
            .map(|_| rt.insert("Doc", &fresh_doc()).unwrap())
            .collect();
        ids.sort();
        let stale = |id: &str| {
            rt.lock_write_conn()
                .unwrap()
                .execute(
                    "UPDATE \"Doc\" SET \"title\" = 'row' WHERE \"id\" = ?1",
                    [id],
                )
                .unwrap();
        };
        // Pages of 2: all five rows, over three pages.
        for id in &ids {
            stale(id);
        }
        rt.reconcile_crdt_docs_in_pages(2).unwrap();
        for id in &ids {
            assert_eq!(doc_values(&rt, id)["title"], "row", "{id}");
        }
        // Cut off after the third row: only rows after it are read.
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "UPDATE _pylon_crdt_reconcile SET last_id = ?1, done = 0 WHERE entity = 'Doc'",
                [&ids[2]],
            )
            .unwrap();
        for id in &ids {
            rt.lock_write_conn()
                .unwrap()
                .execute(
                    "UPDATE \"Doc\" SET \"title\" = 'again' WHERE \"id\" = ?1",
                    [id],
                )
                .unwrap();
        }
        rt.reconcile_crdt_docs_in_pages(2).unwrap();
        assert_eq!(doc_values(&rt, &ids[1])["title"], "row");
        assert_eq!(doc_values(&rt, &ids[3])["title"], "again");
        assert_eq!(doc_values(&rt, &ids[4])["title"], "again");
    }

    /// A row whose id is not text (the runtime never writes one) does not
    /// hold the reconcile on one page.
    #[test]
    fn the_crdt_reconcile_finishes_past_a_non_text_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Arc::new(Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap());
        rt.insert("Doc", &fresh_doc()).unwrap();
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "INSERT INTO \"Doc\" (\"id\", \"title\", \"meta\", \"tags\", \"likes\", \"done\")
                 VALUES (X'00', 'blob', '{}', '[]', 0, 0)",
                [],
            )
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let rt = Arc::clone(&rt);
            std::thread::spawn(move || {
                let _ = tx.send(rt.reconcile_crdt_docs_in_pages(1).is_ok());
            });
        }
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
    }

    /// A manifest with a `Note` whose `body` is a ProseMirror document.
    fn note_manifest() -> AppManifest {
        let mut manifest = serde_json::to_value(doc_manifest(true)).unwrap();
        let mut note = manifest["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == "Doc")
            .unwrap()
            .clone();
        let mut body = note["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "body")
            .unwrap()
            .clone();
        body["crdt"] = serde_json::json!("prosemirror");
        let title = note["fields"][0].clone();
        note["name"] = serde_json::json!("Note");
        note["fields"] = serde_json::json!([title, body]);
        manifest["entities"].as_array_mut().unwrap().push(note);
        serde_json::from_value(manifest).unwrap()
    }

    /// A ProseMirror field stores the document a function writes, reads it
    /// back as JSON, and takes an editor's character-level edit through the
    /// same push path a browser uses.
    #[test]
    fn a_prosemirror_field_stores_reads_and_takes_an_editor_edit() {
        use pylon_crdt::loro::{Container, ValueOrContainer};
        use pylon_http::DataStore;
        let rt = Runtime::in_memory(note_manifest()).unwrap();
        let first = serde_json::json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [
                {"type": "text", "text": "Hello "},
                {"type": "text", "text": "world", "marks": [{"type": "bold"}]}
            ]}
        ]});
        let id = rt
            .insert("Note", &serde_json::json!({"title": "t", "body": first}))
            .unwrap();
        assert_eq!(rt.get_by_id("Note", &id).unwrap().unwrap()["body"], first);

        let second = serde_json::json!({"type": "doc", "content": [
            {"type": "heading", "attrs": {"level": 1}, "content": [{"type": "text", "text": "Plan"}]}
        ]});
        rt.update("Note", &id, &serde_json::json!({"body": second}))
            .unwrap();
        assert_eq!(rt.get_by_id("Note", &id).unwrap().unwrap()["body"], second);

        // An editor: load the row's doc, type into the heading, push the update.
        let snapshot: Vec<u8> =
            crate::loro_store::stored_snapshot_sqlite(&rt.lock_write_conn().unwrap(), "Note", &id)
                .unwrap()
                .unwrap();
        let editor = pylon_crdt::loro::LoroDoc::new();
        editor.import(&snapshot).unwrap();
        let from = editor.oplog_vv();
        let Some(ValueOrContainer::Container(Container::Map(body))) =
            pylon_crdt::root_map(&editor).get("body")
        else {
            panic!("no document under body");
        };
        let Some(ValueOrContainer::Container(Container::List(children))) = body.get("children")
        else {
            panic!("no children");
        };
        let Some(ValueOrContainer::Container(Container::Map(heading))) = children.get(0) else {
            panic!("no heading");
        };
        let Some(ValueOrContainer::Container(Container::List(runs))) = heading.get("children")
        else {
            panic!("no heading text");
        };
        let Some(ValueOrContainer::Container(Container::Text(text))) = runs.get(0) else {
            panic!("no text run");
        };
        text.insert(4, " v2").unwrap();
        editor.commit();
        let update = editor
            .export(pylon_crdt::loro::ExportMode::updates(&from))
            .unwrap();
        rt.crdt_apply_update("Note", &id, &update, &|_| Ok(()))
            .unwrap();
        let row = rt.get_by_id("Note", &id).unwrap().unwrap();
        assert_eq!(row["body"]["content"][0]["content"][0]["text"], "Plan v2");
        assert_eq!(row["title"], "t");

        // Null removes the document.
        rt.update("Note", &id, &serde_json::json!({"body": null}))
            .unwrap();
        assert!(rt.get_by_id("Note", &id).unwrap().unwrap()["body"].is_null());
    }

    /// A client can push any Loro update. A 10,000-deep chain of node maps
    /// in a ProseMirror field must not exhaust the stack when the server
    /// projects it into the row; the projection stops at the depth limit.
    #[test]
    fn a_deep_prosemirror_push_does_not_overflow_the_stack() {
        use pylon_http::DataStore;
        use std::io::Read;
        let mut update = Vec::new();
        flate2::read::GzDecoder::new(
            &include_bytes!("../../crdt/tests/fixtures/deep-chain.bin.gz")[..],
        )
        .read_to_end(&mut update)
        .unwrap();
        let rt = Runtime::in_memory(note_manifest()).unwrap();
        let id = rt
            .insert("Note", &serde_json::json!({"title": "t"}))
            .unwrap();
        // A small stack, as a busy server thread might have.
        let row = std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(1024 * 1024)
                .spawn_scoped(s, || {
                    rt.crdt_apply_update("Note", &id, &update, &|_| Ok(()))
                        .unwrap();
                    rt.get_by_id("Note", &id).unwrap().unwrap()
                })
                .unwrap()
                .join()
                .expect("the push overflowed the stack")
        });
        let mut depth = 0;
        let mut at = &row["body"];
        while let Some(child) = at.get("content").and_then(|c| c.get(0)) {
            depth += 1;
            at = child;
        }
        assert_eq!(depth, pylon_crdt::prosemirror::MAX_DEPTH - 1);
        assert_eq!(row["title"], "t");
    }

    /// A client push to a row with no doc keeps the row's other fields: the
    /// doc is seeded from the row before the update applies.
    #[test]
    fn a_push_to_a_row_with_no_doc_keeps_its_other_fields() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "DELETE FROM _pylon_crdt_snapshots WHERE entity = 'Doc' AND row_id = ?1",
                [&id],
            )
            .unwrap();
        rt.crdt_store().clear_cache();
        // A peer that knew only the title.
        let ent = rt.require_entity("Doc").unwrap();
        let fields = rt.crdt_fields_for(ent).unwrap();
        let peer = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_patch(&peer, &fields, &serde_json::json!({"title": "peer"})).unwrap();
        let update = peer
            .export(pylon_crdt::loro::ExportMode::all_updates())
            .unwrap();
        rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
            .unwrap();
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        // The pushed field stands; the others keep the row's values.
        assert_eq!(row["title"], "peer");
        assert_eq!(row["meta"], serde_json::json!({"k": 1}));
        assert_eq!(row["body"], "hello");
        assert_eq!(row["done"], false);
    }

    /// A counter update's value is an increment; the row stores the
    /// counter's total, as the doc holds it, through `update` and through
    /// a transaction's `update_with_conn`.
    #[test]
    fn counter_updates_store_the_total() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        let likes = |rt: &Runtime| rt.get_by_id("Doc", &id).unwrap().unwrap()["likes"].as_i64();
        rt.update("Doc", &id, &serde_json::json!({"likes": 2}))
            .unwrap();
        assert_eq!(likes(&rt), Some(5));
        {
            let conn = rt.lock_write_conn().unwrap();
            with_write_tx(&rt, &conn, || {
                rt.update_with_conn(&conn, "Doc", &id, &serde_json::json!({"likes": 4}))
            })
            .unwrap();
        }
        assert_eq!(likes(&rt), Some(9));
        assert_eq!(doc_values(&rt, &id)["likes"].as_f64(), Some(9.0));
    }

    /// A server update to a row with no doc keeps the row's other fields in
    /// the doc it creates: a counter and a list are not projected as 0 and
    /// empty by the next push.
    #[test]
    fn a_server_update_to_a_row_with_no_doc_keeps_its_other_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "DELETE FROM _pylon_crdt_snapshots WHERE entity = 'Doc' AND row_id = ?1",
                [&id],
            )
            .unwrap();
        rt.crdt_store().clear_cache();
        rt.update("Doc", &id, &serde_json::json!({"title": "b"}))
            .unwrap();
        let doc = doc_values(&rt, &id);
        assert_eq!(doc["title"], "b");
        assert_eq!(doc["likes"].as_f64(), Some(3.0));
        assert_eq!(doc["tags"], serde_json::json!(["x"]));
        assert_eq!(doc["body"], "hello");
    }

    /// A push to a row the one-time reconcile has not reached keeps the
    /// client's edit to a field a server write also changed: the client's
    /// value is the newer one.
    #[test]
    fn a_push_before_the_reconcile_keeps_the_clients_own_edit() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let ent = rt.require_entity("Doc").unwrap();
        let fields = rt.crdt_fields_for(ent).unwrap();
        for _ in 0..8 {
            let id = rt.insert("Doc", &fresh_doc()).unwrap();
            rt.lock_write_conn()
                .unwrap()
                .execute(
                    "UPDATE \"Doc\" SET \"title\" = 'server' WHERE \"id\" = ?1",
                    [&id],
                )
                .unwrap();
            let stored = {
                let conn = rt.lock_write_conn().unwrap();
                rt.crdt_store().snapshot(&conn, "Doc", &id).unwrap()
            };
            let client = pylon_crdt::loro::LoroDoc::new();
            pylon_crdt::apply_update(&client, &stored).unwrap();
            let before = client.oplog_vv();
            pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"title": "client"}))
                .unwrap();
            let update = client
                .export(pylon_crdt::loro::ExportMode::updates(&before))
                .unwrap();
            rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
                .unwrap();
            let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
            assert_eq!(row["title"], "client");
        }
    }

    /// A row with no doc, and the manifest's CRDT fields, for the push
    /// tests.
    fn bare_doc_row(rt: &Runtime) -> (String, Vec<pylon_crdt::CrdtField>) {
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "DELETE FROM _pylon_crdt_snapshots WHERE entity = 'Doc' AND row_id = ?1",
                [&id],
            )
            .unwrap();
        rt.crdt_store().clear_cache();
        let fields = rt
            .crdt_fields_for(rt.require_entity("Doc").unwrap())
            .unwrap();
        (id, fields.to_vec())
    }

    /// An update made on an empty doc (a client that cached one from an
    /// older server), as the bytes the client pushes.
    fn offline_edit(
        fields: &[pylon_crdt::CrdtField],
        patch: serde_json::Value,
        peer: u64,
    ) -> Vec<u8> {
        let client = pylon_crdt::loro::LoroDoc::new();
        client.set_peer_id(peer).unwrap();
        pylon_crdt::apply_patch(&client, fields, &patch).unwrap();
        client
            .export(pylon_crdt::loro::ExportMode::all_updates())
            .unwrap()
    }

    /// A client that edited an empty doc offline keeps its register value
    /// and its typed text when another client's read seeded the doc first:
    /// the seed's newer ops do not win over it.
    #[test]
    fn an_offline_edit_on_an_empty_doc_survives_a_seed() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        // Client peers below and above any server peer, for the ties.
        for peer in [1, u64::MAX - 1] {
            let (id, fields) = bare_doc_row(&rt);
            let update = offline_edit(
                &fields,
                serde_json::json!({"done": true, "body": "typed"}),
                peer,
            );
            // Another client's read seeds the doc from the row.
            rt.crdt_snapshot("Doc", &id).unwrap();
            rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
                .unwrap();
            let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
            assert_eq!(row["done"], true);
            assert_eq!(row["body"], "typed");
            assert_eq!(row["title"], "a");
        }
    }

    /// An offline update of several changes (the second depends on the
    /// first) still has its values applied again after a seed.
    #[test]
    fn an_offline_update_of_several_changes_survives_a_seed() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        for peer in [1, u64::MAX - 1] {
            let (id, fields) = bare_doc_row(&rt);
            let client = pylon_crdt::loro::LoroDoc::new();
            client.set_peer_id(peer).unwrap();
            pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"done": true})).unwrap();
            // Another peer's op in between starts a new change, which
            // depends on the first.
            let other = pylon_crdt::loro::LoroDoc::new();
            other.set_peer_id(7).unwrap();
            other.get_map("scratch").insert("k", 1).unwrap();
            other.commit();
            pylon_crdt::apply_update(
                &client,
                &other
                    .export(pylon_crdt::loro::ExportMode::all_updates())
                    .unwrap(),
            )
            .unwrap();
            pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"body": "typed"}))
                .unwrap();
            let update = client
                .export(pylon_crdt::loro::ExportMode::all_updates())
                .unwrap();
            assert!(
                pylon_crdt::loro::LoroDoc::decode_import_blob_meta(&update, false)
                    .unwrap()
                    .change_num
                    > 1,
                "one change only"
            );
            rt.crdt_snapshot("Doc", &id).unwrap();
            rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
                .unwrap();
            let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
            assert_eq!(row["done"], true);
            assert_eq!(row["body"], "typed");
        }
    }

    /// A counter a client made offline: its count is added to the seeded
    /// total whichever container takes the key, and the same push sent
    /// again adds nothing.
    #[test]
    fn an_offline_counter_adds_to_the_seed_once() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        // With no earlier ops the seed's counter wins the key; with many,
        // the client's counter does.
        for (peer, earlier_ops) in [(1u64, 0), (u64::MAX - 1, 0), (1, 40), (u64::MAX - 1, 40)] {
            let (id, fields) = bare_doc_row(&rt);
            let client = pylon_crdt::loro::LoroDoc::new();
            client.set_peer_id(peer).unwrap();
            let other = client.get_map("scratch");
            for i in 0..earlier_ops {
                other.insert(&i.to_string(), i).unwrap();
            }
            client.commit();
            pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"likes": 1})).unwrap();
            let update = client
                .export(pylon_crdt::loro::ExportMode::all_updates())
                .unwrap();
            rt.crdt_snapshot("Doc", &id).unwrap();
            rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
                .unwrap();
            assert_eq!(
                key_owner(&rt, &id, "likes") == peer,
                earlier_ops > 0,
                "which counter holds the key (peer {peer}, {earlier_ops} ops)"
            );
            rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
                .unwrap();
            let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
            assert_eq!(
                row["likes"].as_i64(),
                Some(4),
                "peer {peer}, {earlier_ops} ops"
            );
        }
    }

    /// The peer that made the container holding `field`'s key.
    fn key_owner(rt: &Runtime, id: &str, field: &str) -> u64 {
        use pylon_crdt::loro::{ContainerID, ContainerTrait, ValueOrContainer};
        let bytes = {
            let conn = rt.lock_write_conn().unwrap();
            rt.crdt_store().snapshot(&conn, "Doc", id).unwrap()
        };
        let doc = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&doc, &bytes).unwrap();
        match pylon_crdt::root_map(&doc).get(field) {
            Some(ValueOrContainer::Container(c)) => match c.id() {
                ContainerID::Normal { peer, .. } => peer,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    /// An offline client's increments count once, even when its second push
    /// repeats its first; an online client's increment to a counter an
    /// offline client's counter displaced still counts.
    #[test]
    fn counter_increments_count_once_wherever_they_land() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        for (peer, earlier_ops) in [(1u64, 0), (u64::MAX - 1, 40)] {
            let (id, fields) = bare_doc_row(&rt);
            let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
            // Online client R saw the seed.
            let online = pylon_crdt::loro::LoroDoc::new();
            online.set_peer_id(9).unwrap();
            pylon_crdt::apply_update(&online, &seeded).unwrap();
            // Offline client P counted from an empty doc, twice.
            let offline = pylon_crdt::loro::LoroDoc::new();
            offline.set_peer_id(peer).unwrap();
            let other = offline.get_map("scratch");
            for i in 0..earlier_ops {
                other.insert(&i.to_string(), i).unwrap();
            }
            pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"likes": 1})).unwrap();
            let first = offline
                .export(pylon_crdt::loro::ExportMode::all_updates())
                .unwrap();
            rt.crdt_apply_update("Doc", &id, &first, &|_| Ok(()))
                .unwrap();
            pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"likes": 1})).unwrap();
            // Sent again from the start (its first push's answer was lost):
            // it repeats the op the server holds.
            let second = offline
                .export(pylon_crdt::loro::ExportMode::all_updates())
                .unwrap();
            rt.crdt_apply_update("Doc", &id, &second, &|_| Ok(()))
                .unwrap();
            let likes = || rt.get_by_id("Doc", &id).unwrap().unwrap()["likes"].as_i64();
            assert_eq!(likes(), Some(5), "peer {peer}");
            // R increments the counter it knows (the seed's).
            let before = online.oplog_vv();
            pylon_crdt::apply_patch(&online, &fields, &serde_json::json!({"likes": 1})).unwrap();
            let update = online
                .export(pylon_crdt::loro::ExportMode::updates(&before))
                .unwrap();
            rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
                .unwrap();
            assert_eq!(likes(), Some(6), "peer {peer}");
        }
    }

    /// Text an offline client made on an empty doc, displaced by a seed
    /// another client has since edited: both sets of edits stay.
    #[test]
    fn offline_text_keeps_the_edits_others_made_since_the_seed() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
        let online = pylon_crdt::loro::LoroDoc::new();
        online.set_peer_id(9).unwrap();
        pylon_crdt::apply_update(&online, &seeded).unwrap();
        let before = online.oplog_vv();
        match pylon_crdt::root_map(&online).get("body") {
            Some(pylon_crdt::loro::ValueOrContainer::Container(
                pylon_crdt::loro::Container::Text(t),
            )) => t.insert(t.len_unicode(), " world").unwrap(),
            other => panic!("{other:?}"),
        }
        online.commit();
        let edit = online
            .export(pylon_crdt::loro::ExportMode::updates(&before))
            .unwrap();
        rt.crdt_apply_update("Doc", &id, &edit, &|_| Ok(()))
            .unwrap();
        // P typed on an empty doc, pushes, types more, pushes again.
        let offline = pylon_crdt::loro::LoroDoc::new();
        offline.set_peer_id(1).unwrap();
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"body": "typed"})).unwrap();
        rt.crdt_apply_update(
            "Doc",
            &id,
            &offline
                .export(pylon_crdt::loro::ExportMode::all_updates())
                .unwrap(),
            &|_| Ok(()),
        )
        .unwrap();
        let pushed = offline.oplog_vv();
        match pylon_crdt::root_map(&offline).get("body") {
            Some(pylon_crdt::loro::ValueOrContainer::Container(
                pylon_crdt::loro::Container::Text(t),
            )) => t.insert(t.len_unicode(), " more").unwrap(),
            other => panic!("{other:?}"),
        }
        offline.commit();
        rt.crdt_apply_update(
            "Doc",
            &id,
            &offline
                .export(pylon_crdt::loro::ExportMode::updates(&pushed))
                .unwrap(),
            &|_| Ok(()),
        )
        .unwrap();
        let body = rt.get_by_id("Doc", &id).unwrap().unwrap()["body"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(body, "hello worldtyped more");
    }

    /// Two offline clients' texts on a seed nobody else edited: the first
    /// replaces the seed's, and the second is added to it (it does not
    /// replace the first).
    #[test]
    fn a_second_offline_text_does_not_replace_the_first() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        rt.crdt_snapshot("Doc", &id).unwrap();
        for (peer, text) in [(1, "first"), (2, "second")] {
            let update = offline_edit(&fields, serde_json::json!({"body": text}), peer);
            rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
                .unwrap();
        }
        let body = rt.get_by_id("Doc", &id).unwrap().unwrap()["body"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(body, "firstsecond");
    }

    /// The text container holding `field`'s key in a client's doc.
    fn text_in(doc: &pylon_crdt::loro::LoroDoc, field: &str) -> pylon_crdt::loro::LoroText {
        match pylon_crdt::root_map(doc).get(field) {
            Some(pylon_crdt::loro::ValueOrContainer::Container(
                pylon_crdt::loro::Container::Text(t),
            )) => t,
            other => panic!("{other:?}"),
        }
    }

    /// A client doc with `earlier_ops` ops of its own first: enough raise
    /// its next ops' Lamport clock over the seed's, so its containers take
    /// their keys.
    fn client_doc(peer: u64, earlier_ops: i32) -> pylon_crdt::loro::LoroDoc {
        let doc = pylon_crdt::loro::LoroDoc::new();
        doc.set_peer_id(peer).unwrap();
        let scratch = doc.get_map("scratch");
        for i in 0..earlier_ops {
            scratch.insert(&i.to_string(), i).unwrap();
        }
        doc.commit();
        doc
    }

    fn push_since(
        rt: &Runtime,
        id: &str,
        doc: &pylon_crdt::loro::LoroDoc,
        since: &pylon_crdt::loro::VersionVector,
    ) {
        use pylon_http::DataStore;
        let update = doc
            .export(pylon_crdt::loro::ExportMode::updates(since))
            .unwrap();
        rt.crdt_apply_update("Doc", id, &update, &|_| Ok(()))
            .unwrap();
    }

    fn body_of(rt: &Runtime, id: &str) -> String {
        rt.get_by_id("Doc", id).unwrap().unwrap()["body"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// An online client edited the seed's text; an offline client's text
    /// then arrives. Whichever container takes the key, both edits stay.
    #[test]
    fn a_client_text_that_takes_the_key_keeps_the_edits_to_the_seed() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        for (peer, earlier_ops, want) in [
            (1u64, 0, "hello worldtyped"),
            (u64::MAX - 1, 40, "typedhello world"),
        ] {
            let (id, fields) = bare_doc_row(&rt);
            let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
            let online = client_doc(9, 0);
            pylon_crdt::apply_update(&online, &seeded).unwrap();
            let before = online.oplog_vv();
            let body = text_in(&online, "body");
            body.insert(body.len_unicode(), " world").unwrap();
            online.commit();
            push_since(&rt, &id, &online, &before);
            let offline = client_doc(peer, earlier_ops);
            pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"body": "typed"}))
                .unwrap();
            push_since(&rt, &id, &offline, &Default::default());
            assert_eq!(key_owner(&rt, &id, "body") == peer, earlier_ops > 0);
            assert_eq!(body_of(&rt, &id), want, "peer {peer}");
        }
    }

    /// A later push from an offline client whose text lost its key: an
    /// insert and a delete inside it reach the text holding the key where
    /// the client made them. A list the same.
    #[test]
    fn a_later_push_edits_the_merged_text_where_the_client_edited() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
        let online = client_doc(9, 0);
        pylon_crdt::apply_update(&online, &seeded).unwrap();
        let before = online.oplog_vv();
        let body = text_in(&online, "body");
        body.insert(body.len_unicode(), " world").unwrap();
        online.commit();
        push_since(&rt, &id, &online, &before);
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(
            &offline,
            &fields,
            &serde_json::json!({"body": "typed", "tags": ["a", "b"]}),
        )
        .unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        assert_eq!(body_of(&rt, &id), "hello worldtyped");
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["tags"], serde_json::json!(["a", "b"]));
        // The client, still offline, edits its own containers.
        let pushed = offline.oplog_vv();
        let body = text_in(&offline, "body");
        body.insert(0, "!").unwrap();
        body.delete(2, 1).unwrap();
        match pylon_crdt::root_map(&offline).get("tags") {
            Some(pylon_crdt::loro::ValueOrContainer::Container(
                pylon_crdt::loro::Container::List(l),
            )) => {
                l.delete(0, 1).unwrap();
                l.push("c").unwrap();
            }
            other => panic!("{other:?}"),
        }
        offline.commit();
        push_since(&rt, &id, &offline, &pushed);
        assert_eq!(body_of(&rt, &id), "hello world!tped");
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["tags"], serde_json::json!(["b", "c"]));
    }

    /// An offline client that pulled the server's doc before it pushed: its
    /// push holds its offline ops and ops made after the pull (which depend
    /// on the server's). Its offline increment counts, and its text stands.
    #[test]
    fn an_offline_client_that_pulled_before_pushing_keeps_its_edits() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
        let client = client_doc(1, 0);
        pylon_crdt::apply_patch(
            &client,
            &fields,
            &serde_json::json!({"likes": 1, "body": "typed"}),
        )
        .unwrap();
        pylon_crdt::apply_update(&client, &seeded).unwrap();
        let server_vv = {
            let doc = pylon_crdt::loro::LoroDoc::new();
            pylon_crdt::apply_update(&doc, &seeded).unwrap();
            doc.oplog_vv()
        };
        pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"likes": 1})).unwrap();
        push_since(&rt, &id, &client, &server_vv);
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["likes"], 5);
        // Nobody edited the seed's text: the client's replaces it.
        assert_eq!(row["body"], "typed");
    }

    /// A server write of a text is the value a client's text replaces while
    /// nobody has edited it since, whichever container takes the key.
    #[test]
    fn a_client_text_replaces_the_last_server_write() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        for (peer, earlier_ops) in [(1u64, 0), (u64::MAX - 1, 40)] {
            let (id, fields) = bare_doc_row(&rt);
            rt.crdt_snapshot("Doc", &id).unwrap();
            rt.update("Doc", &id, &serde_json::json!({"body": "server"}))
                .unwrap();
            let offline = client_doc(peer, earlier_ops);
            pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"body": "typed"}))
                .unwrap();
            push_since(&rt, &id, &offline, &Default::default());
            assert_eq!(key_owner(&rt, &id, "body") == peer, earlier_ops > 0);
            assert_eq!(body_of(&rt, &id), "typed", "peer {peer}");
        }
    }

    /// A later push that sets and inserts items in an offline client's
    /// movable list, merged into the one holding the key, after another
    /// client added to that one.
    #[test]
    fn a_later_push_sets_and_inserts_in_a_merged_movable_list() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        rt.crdt_snapshot("Doc", &id).unwrap();
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"order": ["p", "q"]}))
            .unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        let order = || rt.get_by_id("Doc", &id).unwrap().unwrap()["order"].clone();
        assert_eq!(order(), serde_json::json!(["p", "q"]));
        // An online client adds an item to the list holding the key.
        let online = client_doc(9, 0);
        pylon_crdt::apply_update(&online, &rt.crdt_snapshot("Doc", &id).unwrap().unwrap()).unwrap();
        let before = online.oplog_vv();
        match pylon_crdt::root_map(&online).get("order") {
            Some(pylon_crdt::loro::ValueOrContainer::Container(
                pylon_crdt::loro::Container::MovableList(l),
            )) => l.push("z").unwrap(),
            other => panic!("{other:?}"),
        }
        online.commit();
        push_since(&rt, &id, &online, &before);
        let pushed = offline.oplog_vv();
        match pylon_crdt::root_map(&offline).get("order") {
            Some(pylon_crdt::loro::ValueOrContainer::Container(
                pylon_crdt::loro::Container::MovableList(l),
            )) => {
                l.set(0, "P").unwrap();
                l.insert(1, "r").unwrap();
            }
            other => panic!("{other:?}"),
        }
        offline.commit();
        push_since(&rt, &id, &offline, &pushed);
        assert_eq!(order(), serde_json::json!(["P", "r", "q", "z"]));
    }

    /// An offline client's tree, on a seed another client added a node to:
    /// both sides' nodes stay. A later push that deletes one of its nodes
    /// and adds another reaches the tree holding the key.
    #[test]
    fn an_offline_tree_joins_the_seed_tree_by_node_id() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
        let online = client_doc(9, 0);
        pylon_crdt::apply_update(&online, &seeded).unwrap();
        let before = online.oplog_vv();
        pylon_crdt::apply_patch(
            &online,
            &fields,
            &serde_json::json!({"outline": [
                {"id": "root", "parent": null},
                {"id": "x", "parent": "root"},
            ]}),
        )
        .unwrap();
        push_since(&rt, &id, &online, &before);
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(
            &offline,
            &fields,
            &serde_json::json!({"outline": [{"id": "c", "parent": null}]}),
        )
        .unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        let ids = || -> Vec<String> {
            let mut ids: Vec<String> = rt.get_by_id("Doc", &id).unwrap().unwrap()["outline"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n["id"].as_str().unwrap().to_string())
                .collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(), ["c", "root", "x"]);
        let pushed = offline.oplog_vv();
        pylon_crdt::apply_patch(
            &offline,
            &fields,
            &serde_json::json!({"outline": [{"id": "d", "parent": null}]}),
        )
        .unwrap();
        push_since(&rt, &id, &offline, &pushed);
        assert_eq!(ids(), ["d", "root", "x"]);
    }

    /// An offline client's empty text and list (a create with no ops in it)
    /// replace a seed nobody edited.
    #[test]
    fn an_empty_client_value_replaces_the_seed() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        rt.crdt_snapshot("Doc", &id).unwrap();
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(
            &offline,
            &fields,
            &serde_json::json!({"body": "", "tags": []}),
        )
        .unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["body"], "");
        assert_eq!(row["tags"], serde_json::json!([]));
    }

    /// A seed movable list whose item another client set is not the server's
    /// write any more: an offline client's list is added to it, not put in
    /// its place.
    #[test]
    fn a_set_in_the_seed_movable_list_keeps_it() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
        let online = client_doc(9, 0);
        pylon_crdt::apply_update(&online, &seeded).unwrap();
        let before = online.oplog_vv();
        match pylon_crdt::root_map(&online).get("order") {
            Some(pylon_crdt::loro::ValueOrContainer::Container(
                pylon_crdt::loro::Container::MovableList(l),
            )) => l.set(0, "M").unwrap(),
            other => panic!("{other:?}"),
        }
        online.commit();
        push_since(&rt, &id, &online, &before);
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"order": ["p"]})).unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["order"], serde_json::json!(["M", "n", "p"]));
    }

    /// Many merging pushes from one offline client add one synthetic peer,
    /// not one per push.
    #[test]
    fn merging_pushes_share_one_synthetic_peer() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        rt.crdt_snapshot("Doc", &id).unwrap();
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"body": "a"})).unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        for _ in 0..20 {
            let pushed = offline.oplog_vv();
            let body = text_in(&offline, "body");
            body.insert(body.len_unicode(), "b").unwrap();
            offline.commit();
            push_since(&rt, &id, &offline, &pushed);
        }
        assert_eq!(body_of(&rt, &id), format!("a{}", "b".repeat(20)));
        let conn = rt.lock_write_conn().unwrap();
        assert_eq!(
            rt.crdt_store()
                .synthetic_peers(&conn, "Doc", &id)
                .unwrap()
                .len(),
            1
        );
        let bytes = rt.crdt_store().snapshot(&conn, "Doc", &id).unwrap();
        let doc = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&doc, &bytes).unwrap();
        assert!(doc.oplog_vv().len() <= 4, "{:?}", doc.oplog_vv());
    }

    /// A client can put any container under a field's key. A text under a
    /// tree or counter field is left as Loro merged it: the push does not
    /// panic, and the next write still works.
    #[test]
    fn a_container_of_the_wrong_type_under_a_key_does_not_panic() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        for field in ["outline", "likes"] {
            let (id, _) = bare_doc_row(&rt);
            rt.crdt_snapshot("Doc", &id).unwrap();
            for peer in [1u64, 2] {
                let client = client_doc(peer, 40);
                let t = pylon_crdt::root_map(&client)
                    .insert_container(field, pylon_crdt::loro::LoroText::new())
                    .unwrap();
                t.insert(0, "x").unwrap();
                client.commit();
                let _ = rt.crdt_apply_update(
                    "Doc",
                    &id,
                    &client
                        .export(pylon_crdt::loro::ExportMode::all_updates())
                        .unwrap(),
                    &|_| Ok(()),
                );
            }
            rt.update("Doc", &id, &serde_json::json!({"title": "still writes"}))
                .unwrap();
        }
    }

    /// Two increments near the f64 limit in a counter that lost its key
    /// overflow: the holder's total is left as it was, not reset to 0.
    #[test]
    fn an_overflowing_merged_increment_does_not_reset_the_counter() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        rt.crdt_snapshot("Doc", &id).unwrap();
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"likes": 1.5e308})).unwrap();
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"likes": 1.5e308})).unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        assert_ne!(key_owner(&rt, &id, "likes"), 1);
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["likes"], 3);
    }

    /// A register value of the wrong type that lost to a synthetic op is
    /// skipped; the push's other edits land.
    #[test]
    fn a_register_of_the_wrong_type_does_not_reject_the_push() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        rt.crdt_snapshot("Doc", &id).unwrap();
        let client = client_doc(1, 0);
        pylon_crdt::root_map(&client).insert("done", "yes").unwrap();
        pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"body": "typed"})).unwrap();
        let update = client
            .export(pylon_crdt::loro::ExportMode::all_updates())
            .unwrap();
        rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
            .unwrap();
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["body"], "typed");
    }

    /// Later pushes that delete much of a merged text whose images a server
    /// write already deleted, then insert between what is left: the merge
    /// reads the holder once, not once per deleted element, and finds each
    /// insert's place in one pass.
    #[test]
    fn a_merge_over_deleted_images_stays_fast() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let seeded = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
        // Another client edits the seed, so the offline text is added.
        let online = client_doc(9, 0);
        pylon_crdt::apply_update(&online, &seeded).unwrap();
        let before = online.oplog_vv();
        let t = text_in(&online, "body");
        t.insert(t.len_unicode(), "!").unwrap();
        online.commit();
        push_since(&rt, &id, &online, &before);
        let words: String = (0..1500).map(|i| format!("w{i:03} ")).collect();
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"body": words})).unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        rt.update("Doc", &id, &serde_json::json!({"body": "rewritten"}))
            .unwrap();
        let pushed = offline.oplog_vv();
        let t = text_in(&offline, "body");
        let mut pos = 0;
        while pos < t.len_unicode() {
            t.delete(pos, 1).unwrap();
            pos += 2;
        }
        offline.commit();
        // Debug builds on loaded CI runners (especially macOS arm64) can take
        // 4–6s for the linear O(N) pass, while the quadratic regression this
        // guards against takes >30s. Keep a tight 3s ceiling in release mode
        // and a flake-free 15s ceiling in debug builds.
        let budget = if cfg!(debug_assertions) {
            std::time::Duration::from_secs(15)
        } else {
            std::time::Duration::from_secs(3)
        };
        let started = std::time::Instant::now();
        push_since(&rt, &id, &offline, &pushed);
        let took = started.elapsed();
        assert_eq!(body_of(&rt, &id), "rewritten");
        assert!(took < budget, "{took:?} >= {budget:?}");
        // New characters between the ones whose images are gone: each run
        // of them finds its place without a scan of the whole text.
        let pushed = offline.oplog_vv();
        let t = text_in(&offline, "body");
        let mut pos = t.len_unicode();
        while pos > 0 {
            t.insert(pos, "+").unwrap();
            pos -= 1;
        }
        offline.commit();
        let started = std::time::Instant::now();
        push_since(&rt, &id, &offline, &pushed);
        let took = started.elapsed();
        assert_eq!(
            body_of(&rt, &id).matches('+').count(),
            text_in(&offline, "body").len_unicode() / 2
        );
        assert!(took < budget, "{took:?} >= {budget:?}");
    }

    /// A long text whose every line differs from the holder's still links
    /// on its first merge: the holder does not take a second copy of it.
    #[test]
    fn a_long_text_whose_every_line_changed_links_on_its_first_merge() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        rt.crdt_snapshot("Doc", &id).unwrap();
        let line = |i: usize, tag: &str| format!("line {i} of the document {tag}\n");
        let holder: String = (0..2000).map(|i| line(i, "")).collect();
        rt.update("Doc", &id, &serde_json::json!({"body": holder}))
            .unwrap();
        // Another client edits it, so it is not the server's write.
        let online = client_doc(9, 0);
        pylon_crdt::apply_update(&online, &rt.crdt_snapshot("Doc", &id).unwrap().unwrap()).unwrap();
        let before = online.oplog_vv();
        text_in(&online, "body").insert(0, "top\n").unwrap();
        online.commit();
        push_since(&rt, &id, &online, &before);
        let source: String = (0..2000).map(|i| line(i, "edited")).collect();
        let offline = client_doc(1, 0);
        pylon_crdt::apply_patch(&offline, &fields, &serde_json::json!({"body": source})).unwrap();
        push_since(&rt, &id, &offline, &Default::default());
        let body = body_of(&rt, &id);
        let limit = holder.chars().count() + 4 + 2000 * 6 + 16;
        assert!(body.chars().count() <= limit, "{}", body.chars().count());
        assert!(body.contains("line 8 of the document edited"));
    }

    /// A row value the doc cannot take is not a value the doc lacks: it is
    /// left out, so a read does not try it (and open a write) every time.
    #[test]
    fn missing_values_leaves_out_what_the_doc_cannot_take() {
        let fields = vec![
            pylon_crdt::CrdtField {
                name: "meta".into(),
                kind: pylon_crdt::CrdtFieldKind::LwwJson,
            },
            pylon_crdt::CrdtField {
                name: "title".into(),
                kind: pylon_crdt::CrdtFieldKind::LwwString,
            },
            pylon_crdt::CrdtField {
                name: "done".into(),
                kind: pylon_crdt::CrdtFieldKind::LwwBool,
            },
        ];
        let mut deep = serde_json::json!(1);
        for _ in 0..40 {
            deep = serde_json::json!({ "k": deep });
        }
        let row = serde_json::json!({"meta": deep, "title": "a", "done": null});
        assert_eq!(
            missing_values(&fields, &[], &row),
            vec![("title".to_string(), serde_json::json!("a"))]
        );
    }

    /// Pruning a row's snapshot removes its server-side records, and only
    /// its own.
    #[test]
    fn prune_removes_the_side_records_of_the_rows_it_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let gone = rt.insert("Doc", &fresh_doc()).unwrap();
        let kept = rt.insert("Doc", &fresh_doc()).unwrap();
        let conn = rt.lock_write_conn().unwrap();
        let count = |table: &str, id: &str| -> i64 {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE entity = 'Doc' AND row_id = ?1"),
                [id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(count("_pylon_crdt_base", &gone) > 0);
        conn.execute("DELETE FROM \"Doc\" WHERE \"id\" = ?1", [&gone])
            .unwrap();
        let pruned = crate::loro_store::prune_batch(
            &conn,
            "Doc",
            crate::loro_store::PruneScope::Orphans,
            10,
        )
        .unwrap();
        assert_eq!(pruned, 1);
        for table in
            std::iter::once("_pylon_crdt_snapshots").chain(crate::loro_store::ROW_SIDE_TABLES)
        {
            assert_eq!(count(table, &gone), 0, "{table}");
        }
        assert_eq!(count("_pylon_crdt_snapshots", &kept), 1);
        assert!(count("_pylon_crdt_base", &kept) > 0);
    }

    /// Synthetic writes take the process's synthetic peer (a new one per
    /// process, so a database restored from a backup cannot make a second
    /// op under an id clients already hold), recorded beside the snapshot
    /// where a client's update cannot change it. Writes in one process
    /// share it, so the row's version vector does not grow per write.
    #[test]
    fn synthetic_writes_share_the_process_peer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let conn = rt.lock_write_conn().unwrap();
        let peers = |conn: &rusqlite::Connection| -> Vec<u64> {
            rt.crdt_store()
                .synthetic_peers(conn, "Doc", &id)
                .unwrap()
                .into_iter()
                .collect()
        };
        let write = |title: &str| {
            rt.crdt_store()
                .apply_seed_fields(
                    &conn,
                    "Doc",
                    &id,
                    &fields,
                    vec![
                        ("title".into(), serde_json::json!(title)),
                        ("done".into(), serde_json::json!(true)),
                        ("likes".into(), serde_json::json!(1)),
                    ],
                )
                .unwrap()
        };
        assert!(write("one").is_empty());
        assert_eq!(
            peers(&conn).len(),
            1,
            "one peer for a write of three fields"
        );
        assert!(write("two").is_empty());
        assert_eq!(peers(&conn).len(), 1, "one peer per process");
        // A new process (the cache cleared) takes a new peer.
        rt.crdt_store().clear_cache();
        assert!(write("three").is_empty());
        let recorded = peers(&conn);
        assert_eq!(recorded.len(), 2);
        let bytes = rt.crdt_store().snapshot(&conn, "Doc", &id).unwrap();
        let doc = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&doc, &bytes).unwrap();
        for peer in recorded {
            assert!(doc.oplog_vv().get(&peer).is_some());
        }
    }

    /// A push writes only the fields it changed: a JSON value too deep for
    /// the doc keeps its value in the row when a client edits another field.
    #[test]
    fn a_push_keeps_a_value_the_doc_cannot_hold() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        let mut deep = serde_json::json!("leaf");
        for _ in 0..40 {
            deep = serde_json::json!({ "n": deep });
        }
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "UPDATE \"Doc\" SET \"meta\" = ?1 WHERE \"id\" = ?2",
                rusqlite::params![deep.to_string(), id],
            )
            .unwrap();
        let fields = rt
            .crdt_fields_for(rt.require_entity("Doc").unwrap())
            .unwrap();
        let stored = {
            let conn = rt.lock_write_conn().unwrap();
            rt.crdt_store().snapshot(&conn, "Doc", &id).unwrap()
        };
        let client = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&client, &stored).unwrap();
        let before = client.oplog_vv();
        pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"title": "edited"})).unwrap();
        let update = client
            .export(pylon_crdt::loro::ExportMode::updates(&before))
            .unwrap();
        rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
            .unwrap();
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["title"], "edited");
        assert_eq!(row["meta"], deep);
    }

    /// A first push to a row with no doc: a counter the client counted from
    /// an empty doc adds the row's total, and a field it deleted stays
    /// deleted.
    #[test]
    fn a_first_push_adds_a_counter_to_the_row_and_keeps_a_delete() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let (id, fields) = bare_doc_row(&rt);
        let client = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"likes": 1})).unwrap();
        pylon_crdt::root_map(&client).delete("body").unwrap();
        client.commit();
        let update = client
            .export(pylon_crdt::loro::ExportMode::all_updates())
            .unwrap();
        rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
            .unwrap();
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["likes"].as_i64(), Some(4));
        assert!(
            row["body"].is_null() || row["body"] == "",
            "{}",
            row["body"]
        );
        assert_eq!(row["title"], "a");
    }

    /// A client's first read of a row with no doc creates the doc from the
    /// row, so an edit the client makes to that doc lands.
    #[test]
    fn a_first_read_seeds_the_doc_and_the_edit_on_it_lands() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "DELETE FROM _pylon_crdt_snapshots WHERE entity = 'Doc' AND row_id = ?1",
                [&id],
            )
            .unwrap();
        rt.crdt_store().clear_cache();
        let snapshot = rt.crdt_snapshot("Doc", &id).unwrap().unwrap();
        let ent = rt.require_entity("Doc").unwrap();
        let fields = rt.crdt_fields_for(ent).unwrap();
        let client = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&client, &snapshot).unwrap();
        assert_eq!(
            pylon_crdt::project_doc_to_json(&client, &fields)["title"],
            "a"
        );
        let before = client.oplog_vv();
        pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"done": true})).unwrap();
        let update = client
            .export(pylon_crdt::loro::ExportMode::updates(&before))
            .unwrap();
        rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
            .unwrap();
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["done"], true);
        assert_eq!(row["title"], "a");
    }

    /// A push to a row the one-time reconcile has not reached does not
    /// write the doc's stale values over a newer server write.
    #[test]
    fn a_push_before_the_reconcile_keeps_a_server_write() {
        use pylon_http::DataStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let rt = Runtime::open(path.to_str().unwrap(), doc_manifest(true)).unwrap();
        let id = rt.insert("Doc", &fresh_doc()).unwrap();
        // A server write that reached the row and not the doc.
        rt.lock_write_conn()
            .unwrap()
            .execute(
                "UPDATE \"Doc\" SET \"title\" = 'server' WHERE \"id\" = ?1",
                [&id],
            )
            .unwrap();
        // A client holding the doc as it was edits another field.
        let ent = rt.require_entity("Doc").unwrap();
        let fields = rt.crdt_fields_for(ent).unwrap();
        let stored = {
            let conn = rt.lock_write_conn().unwrap();
            rt.crdt_store().snapshot(&conn, "Doc", &id).unwrap()
        };
        let client = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&client, &stored).unwrap();
        let before = client.oplog_vv();
        pylon_crdt::apply_patch(&client, &fields, &serde_json::json!({"done": true})).unwrap();
        let update = client
            .export(pylon_crdt::loro::ExportMode::updates(&before))
            .unwrap();
        rt.crdt_apply_update("Doc", &id, &update, &|_| Ok(()))
            .unwrap();
        let row = rt.get_by_id("Doc", &id).unwrap().unwrap();
        assert_eq!(row["title"], "server");
        assert_eq!(row["done"], true);
    }

    /// Regression: when the SQL INSERT step inside Runtime::insert fails
    /// (UNIQUE-constraint violation here), the LoroDoc snapshot must
    /// also roll back — neither half lands. Previously the LoroStore
    /// wrote first and committed independently, so a doomed INSERT left
    /// a sidecar row pointing at a doc that the materialized table
    /// never knew about.
    #[test]
    fn crdt_insert_rolls_back_when_sql_step_fails() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        // Seed a row.
        rt.insert(
            "User",
            &serde_json::json!({"email": "x@y.com", "displayName": "First"}),
        )
        .unwrap();

        // Snapshot the sidecar row count BEFORE the failing insert.
        let snap_count_before: i64 = {
            let conn = rt.lock_write_conn().unwrap();
            conn.query_row(
                "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = 'User'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };

        // Attempt a duplicate-email insert. SQL UNIQUE rejects.
        let err = rt
            .insert(
                "User",
                &serde_json::json!({"email": "x@y.com", "displayName": "Second"}),
            )
            .expect_err("duplicate email must fail");
        assert_eq!(err.code, "INSERT_FAILED");

        // Sidecar row count unchanged — the LoroDoc snapshot the CRDT
        // path wrote was rolled back along with the failed SQL INSERT.
        let snap_count_after: i64 = {
            let conn = rt.lock_write_conn().unwrap();
            conn.query_row(
                "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = 'User'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            snap_count_after, snap_count_before,
            "failed insert should not leave a sidecar snapshot behind"
        );
    }

    /// Entities with `crdt: false` skip the LoroDoc entirely — no sidecar
    /// row, no Loro cache entry. Proves the opt-out actually opts out.
    fn snapshot_count(rt: &Runtime, entity: &str, id: &str) -> i64 {
        let conn = rt.lock_write_conn().unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM _pylon_crdt_snapshots WHERE entity = ?1 AND row_id = ?2",
            rusqlite::params![entity, id],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// Deleting a CRDT row removes its snapshot and cached doc. The SQLite
    /// paths used to leave both behind; Stack0 Analytics collected 1.37M
    /// orphaned snapshots (95% of its database) before this.
    #[test]
    fn crdt_delete_removes_snapshot_and_cached_doc() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "d@y.com", "displayName": "D"}),
            )
            .unwrap();
        assert_eq!(snapshot_count(&rt, "User", &id), 1);
        let cached = rt.crdt_store().cached_rows();

        assert!(rt.delete("User", &id).unwrap());
        assert_eq!(snapshot_count(&rt, "User", &id), 0);
        assert_eq!(rt.crdt_store().cached_rows(), cached - 1);
    }

    /// Same for the connection-scoped delete that mutations use.
    #[test]
    fn crdt_delete_with_conn_removes_snapshot() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "t@y.com", "displayName": "T"}),
            )
            .unwrap();
        {
            let conn = rt.lock_write_conn().unwrap();
            assert!(rt.delete_with_conn(&conn, "User", &id).unwrap());
        }
        assert_eq!(snapshot_count(&rt, "User", &id), 0);
    }

    /// Prune removes snapshots of deleted rows, of entities that are no
    /// longer CRDT-backed, and of entities no longer in the manifest, and
    /// keeps the snapshots of live CRDT rows.
    #[test]
    fn prune_removes_only_unused_snapshots() {
        let mut manifest = test_manifest();
        let lww = {
            let mut e = manifest.entities[0].clone();
            e.name = "Lww".into();
            e.crdt = false;
            e
        };
        manifest.entities.push(lww);
        let rt = Runtime::in_memory(manifest).unwrap();
        let live = rt
            .insert(
                "User",
                &serde_json::json!({"email": "l@y.com", "displayName": "L"}),
            )
            .unwrap();
        {
            let conn = rt.lock_write_conn().unwrap();
            for (entity, row) in [
                ("User", "gone-1"),
                ("User", "gone-2"),
                ("Lww", "x"),
                ("Removed", "y"),
            ] {
                conn.execute(
                    "INSERT INTO _pylon_crdt_snapshots (entity, row_id, snapshot, updated_at)
                     VALUES (?1, ?2, x'00', '2026-09-23T00:00:00Z')",
                    rusqlite::params![entity, row],
                )
                .unwrap();
            }
        }

        // Batch of 1 exercises the loop.
        let report = rt
            .prune_crdt_snapshots(1, std::time::Duration::ZERO)
            .unwrap();
        assert_eq!(report.deleted, 4);
        assert_eq!(snapshot_count(&rt, "User", &live), 1);
        let conn = rt.lock_write_conn().unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM _pylon_crdt_snapshots", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(left, 1);
        drop(conn);

        // A second run finds nothing.
        assert_eq!(
            rt.prune_crdt_snapshots(100, std::time::Duration::ZERO)
                .unwrap()
                .deleted,
            0
        );
    }

    #[test]
    fn crdt_false_skips_loro_store() {
        let mut manifest = test_manifest();
        // Flip the User entity to LWW-only mode.
        manifest.entities[0].crdt = false;
        let rt = Runtime::in_memory(manifest).unwrap();

        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "lww@example.com", "displayName": "Plain"}),
            )
            .unwrap();

        let conn = rt.lock_write_conn().unwrap();
        let snap_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _pylon_crdt_snapshots
                 WHERE entity = 'User' AND row_id = ?1",
                rusqlite::params![&id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(snap_count, 0, "crdt:false should not touch the sidecar");
        assert_eq!(
            rt.crdt_store().cached_rows(),
            0,
            "crdt:false should not warm the cache"
        );

        // SQLite path still works — the row landed via the legacy
        // direct-write path.
        drop(conn);
        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(row["email"], "lww@example.com");
    }

    #[test]
    fn list_entities() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
        )
        .unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "b@c.com", "displayName": "B"}),
        )
        .unwrap();
        let rows = rt.list("User").unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn update_entity() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
            )
            .unwrap();
        let updated = rt
            .update("User", &id, &serde_json::json!({"displayName": "Updated"}))
            .unwrap();
        assert!(updated);
        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(row["displayName"], "Updated");
    }

    #[test]
    fn delete_entity() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
            )
            .unwrap();
        let deleted = rt.delete("User", &id).unwrap();
        assert!(deleted);
        assert!(rt.get_by_id("User", &id).unwrap().is_none());
    }

    #[test]
    fn lookup_by_field() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
        )
        .unwrap();
        let row = rt.lookup("User", "email", "a@b.com").unwrap().unwrap();
        assert_eq!(row["displayName"], "A");
    }

    #[test]
    fn unknown_entity_returns_error() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let err = rt.list("Nonexistent").unwrap_err();
        assert_eq!(err.code, "ENTITY_NOT_FOUND");
    }

    #[test]
    fn insert_rejects_unknown_column() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let err = rt
            .insert(
                "User",
                &serde_json::json!({"email": "a@b.com", "displayName": "A", "evil_col": "x"}),
            )
            .unwrap_err();
        assert_eq!(err.code, "INVALID_COLUMN");
    }

    #[test]
    fn update_rejects_unknown_column() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
            )
            .unwrap();
        let err = rt
            .update("User", &id, &serde_json::json!({"bad_field": "x"}))
            .unwrap_err();
        assert_eq!(err.code, "INVALID_COLUMN");
    }

    #[test]
    fn lookup_rejects_unknown_column() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let err = rt.lookup("User", "nonexistent", "val").unwrap_err();
        assert_eq!(err.code, "INVALID_COLUMN");
    }

    #[test]
    fn query_filtered_rejects_unknown_column() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let err = rt
            .query_filtered("User", &serde_json::json!({"bad_col": "x"}))
            .unwrap_err();
        assert_eq!(err.code, "INVALID_COLUMN");
    }

    #[test]
    fn count_matching_counts_every_match_and_ignores_paging() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        for i in 0..12 {
            rt.insert(
                "User",
                &serde_json::json!({
                    "email": format!("u{i:02}@b.com"),
                    "displayName": if i < 5 { "early" } else { "late" },
                }),
            )
            .unwrap();
        }
        let count = |filter: serde_json::Value| rt.count_matching("User", &filter).unwrap();
        assert_eq!(count(serde_json::json!({})), 12);
        assert_eq!(count(serde_json::json!({"displayName": "early"})), 5);
        assert_eq!(
            count(serde_json::json!({"email": {"$gte": "u10@b.com"}})),
            2
        );
        assert_eq!(
            count(serde_json::json!({"email": {"$in": ["u00@b.com", "u11@b.com", "x"]}})),
            2
        );
        assert_eq!(count(serde_json::json!({"displayName": "nobody"})), 0);
        // Paging and order belong to `query`. The count is of every match.
        assert_eq!(
            count(serde_json::json!({
                "displayName": "late",
                "$limit": 2,
                "$offset": 3,
                "$order": {"email": "desc"},
            })),
            7
        );
        assert_eq!(
            rt.query_filtered(
                "User",
                &serde_json::json!({"displayName": "late", "$limit": 2})
            )
            .unwrap()
            .len(),
            2
        );
        let err = rt
            .count_matching("User", &serde_json::json!({"bad_col": "x"}))
            .unwrap_err();
        assert_eq!(err.code, "INVALID_COLUMN");
        let err = rt
            .count_matching("Nope", &serde_json::json!({}))
            .unwrap_err();
        assert_eq!(err.code, "ENTITY_NOT_FOUND");
    }

    #[test]
    fn a_filter_in_a_transaction_reads_the_same_rows_as_outside_one() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        for name in ["A", "B"] {
            let email = format!("{name}@b.com");
            rt.insert(
                "User",
                &serde_json::json!({ "email": email, "displayName": name }),
            )
            .unwrap();
        }
        for (filter, rows) in [
            (serde_json::json!({ "displayName": { "$in": [] } }), 0),
            (serde_json::json!({ "displayName": { "$in": ["A"] } }), 1),
            (serde_json::json!({ "displayName": { "$not": "A" } }), 1),
            (serde_json::json!({}), 2),
        ] {
            assert_eq!(rt.query_filtered("User", &filter).unwrap().len(), rows);
            let conn = rt.lock_conn_pub().unwrap();
            let in_tx = rt.query_filtered_with_conn(&conn, "User", &filter).unwrap();
            assert_eq!(in_tx.len(), rows, "{filter}");
        }
        // An operator that would add no condition is an error, not every row.
        for filter in [
            serde_json::json!({ "displayName": { "$nin": ["A"] } }),
            serde_json::json!({ "displayName": { "$in": "A" } }),
        ] {
            assert_eq!(
                rt.query_filtered("User", &filter).unwrap_err().code,
                "INVALID_FILTER"
            );
            let conn = rt.lock_conn_pub().unwrap();
            let err = rt.query_filtered_with_conn(&conn, "User", &filter);
            assert_eq!(err.unwrap_err().code, "INVALID_FILTER");
        }
    }

    #[test]
    fn query_filtered_null_matches_missing_values() {
        // `{ field: null }` must mean IS NULL and `{ $not: null }` IS NOT
        // NULL. Bound as `= ?` the first matched nothing, which left a
        // billing push finding no unsent rows for weeks.
        let mut manifest = test_manifest();
        manifest.entities[0].fields.push(ManifestField {
            name: "nickname".into(),
            field_type: "string".into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        });
        manifest.entities[0].crdt = false;
        let rt = Runtime::in_memory(manifest).unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
        )
        .unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "b@b.com", "displayName": "B", "nickname": "bee"}),
        )
        .unwrap();

        let unset = rt
            .query_filtered("User", &serde_json::json!({"nickname": null}))
            .unwrap();
        assert_eq!(unset.len(), 1);
        assert_eq!(unset[0]["email"], "a@b.com");

        let set = rt
            .query_filtered("User", &serde_json::json!({"nickname": {"$not": null}}))
            .unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set[0]["email"], "b@b.com");

        let both = rt
            .query_filtered(
                "User",
                &serde_json::json!({"nickname": null, "displayName": "A"}),
            )
            .unwrap();
        assert_eq!(both.len(), 1);
    }

    #[test]
    fn query_filtered_rejects_unknown_order_column() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let err = rt
            .query_filtered("User", &serde_json::json!({"$order": {"bad_col": "asc"}}))
            .unwrap_err();
        assert_eq!(err.code, "INVALID_COLUMN");
    }

    #[test]
    fn query_filtered_sanitizes_order_direction() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
        )
        .unwrap();
        // Even a malicious direction value should be normalized to ASC.
        let rows = rt
            .query_filtered(
                "User",
                &serde_json::json!({"$order": {"email": "DROP TABLE User"}}),
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn query_filtered_and_graph_decrypt_encrypted_fields_like_get() {
        // #353: a server-side ctx.db.query() / queryGraph() must return
        // PLAINTEXT for field.encrypted() columns, exactly like ctx.db.get().
        // Before the fix query_filtered skipped read normalization and returned
        // the raw `enc:v2:...` ciphertext — so a function that queried then
        // read a "decrypted" SSN got garbage. CI runs --test-threads=1, so
        // mutating the key env here is safe.
        std::env::set_var(
            "PYLON_ENCRYPTION_KEY",
            "0000000000000000000000000000000000000000000000000000000000000000",
        );
        let mk_field = |name: &str, server_only: bool, encrypted: bool| ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "Test".into(),
            version: "0.1.0".into(),
            entities: vec![pylon_kernel::ManifestEntity {
                name: "Vault".into(),
                // encrypted() requires serverOnly() (validated at boot).
                fields: vec![
                    mk_field("label", false, false),
                    mk_field("secret", true, true),
                ],
                indexes: vec![],
                relations: vec![],
                search: None,
                crdt: false,
                sync: true,
                ..Default::default()
            }],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let rt = Runtime::in_memory(manifest).unwrap();
        // Guard against a vacuous pass: encryption must actually be configured.
        assert!(
            rt.encrypted_fields
                .get("Vault")
                .map(|v| v.iter().any(|f| f == "secret"))
                .unwrap_or(false),
            "Vault.secret must be a configured encrypted field"
        );

        let id = rt
            .insert(
                "Vault",
                &serde_json::json!({"label": "l1", "secret": "123-45-6789"}),
            )
            .unwrap();

        // Baseline: get_by_id already decrypts.
        let got = rt.get_by_id("Vault", &id).unwrap().unwrap();
        assert_eq!(got["secret"], "123-45-6789");

        // The fix: query_filtered must decrypt too (was leaking ciphertext).
        let rows = rt
            .query_filtered("Vault", &serde_json::json!({"label": "l1"}))
            .unwrap();
        assert_eq!(rows.len(), 1);
        let secret = rows[0]["secret"].as_str().unwrap();
        assert_eq!(
            secret, "123-45-6789",
            "query_filtered must return plaintext"
        );
        assert!(
            !secret.starts_with("enc:"),
            "query_filtered must not leak ciphertext: {secret}"
        );

        // query_graph routes through query_filtered → decrypts now too.
        let graph = rt
            .query_graph(&serde_json::json!({"Vault": {"where": {"label": "l1"}}}))
            .unwrap();
        assert_eq!(graph["Vault"][0]["secret"], "123-45-6789");

        std::env::remove_var("PYLON_ENCRYPTION_KEY");
    }

    #[test]
    fn manifest_arc_shares_one_allocation_not_a_deep_clone() {
        // #353: the transactional-function path takes an owned
        // Arc<AppManifest> via manifest_arc(). It must hand out the SAME
        // allocation (a refcount bump), not a fresh deep clone of every
        // entity/field/policy — two handles point at one buffer.
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        let a = rt.manifest_arc();
        let b = rt.manifest_arc();
        assert!(
            Arc::ptr_eq(&a, &b),
            "manifest_arc must share the allocation, not deep-clone"
        );
        // And it observes the same data the borrowing accessor returns.
        assert_eq!(a.entities.len(), rt.manifest().entities.len());
    }

    #[test]
    fn query_graph_include_batches_and_is_correct_across_parents() {
        // #349: include expansion fetches children in ONE batched `$in` query
        // per relation (not one per parent) and must still produce the right
        // nested results. Two parents — a many-relation with DIFFERENT bucket
        // sizes (2 vs 1) proves per-parent bucketing isn't cross-assigned; a
        // one-relation by id proves id-keyed assignment.
        use pylon_kernel::{ManifestEntity, ManifestField, ManifestRelation};
        let f = |name: &str| ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only: false,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        let ent = |name: &str, fields: Vec<ManifestField>, relations: Vec<ManifestRelation>| {
            ManifestEntity {
                name: name.into(),
                fields,
                indexes: vec![],
                relations,
                search: None,
                crdt: false,
                sync: true,
                ..Default::default()
            }
        };
        let manifest = AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "G".into(),
            version: "0".into(),
            entities: vec![
                ent(
                    "Parent",
                    vec![f("groupKey"), f("ownerId")],
                    vec![
                        ManifestRelation {
                            name: "members".into(),
                            target: "Child".into(),
                            field: "groupKey".into(),
                            many: true,
                        },
                        ManifestRelation {
                            name: "owner".into(),
                            target: "Owner".into(),
                            field: "ownerId".into(),
                            many: false,
                        },
                    ],
                ),
                ent("Child", vec![f("groupKey"), f("label")], vec![]),
                ent("Owner", vec![f("ownerName")], vec![]),
            ],
            routes: vec![],
            queries: vec![],
            actions: vec![],
            policies: vec![],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        };
        let rt = Runtime::in_memory(manifest).unwrap();
        let o1 = rt
            .insert("Owner", &serde_json::json!({"ownerName": "Alice"}))
            .unwrap();
        let o2 = rt
            .insert("Owner", &serde_json::json!({"ownerName": "Bob"}))
            .unwrap();
        // group A has two children, group B has one.
        rt.insert(
            "Child",
            &serde_json::json!({"groupKey": "A", "label": "a1"}),
        )
        .unwrap();
        rt.insert(
            "Child",
            &serde_json::json!({"groupKey": "A", "label": "a2"}),
        )
        .unwrap();
        rt.insert(
            "Child",
            &serde_json::json!({"groupKey": "B", "label": "b1"}),
        )
        .unwrap();
        rt.insert(
            "Parent",
            &serde_json::json!({"groupKey": "A", "ownerId": &o1}),
        )
        .unwrap();
        rt.insert(
            "Parent",
            &serde_json::json!({"groupKey": "B", "ownerId": &o2}),
        )
        .unwrap();

        let graph = rt
            .query_graph(&serde_json::json!({
                "Parent": { "include": { "members": {}, "owner": {} } }
            }))
            .unwrap();
        let parents = graph["Parent"].as_array().unwrap();
        assert_eq!(parents.len(), 2);
        let p_a = parents.iter().find(|p| p["groupKey"] == "A").unwrap();
        let p_b = parents.iter().find(|p| p["groupKey"] == "B").unwrap();

        // many: A's bucket has 2 members, B's has exactly 1 — no cross-bleed.
        assert_eq!(p_a["members"].as_array().unwrap().len(), 2);
        assert_eq!(p_b["members"].as_array().unwrap().len(), 1);
        assert_eq!(p_b["members"][0]["label"], "b1");
        // one: each parent's owner resolved by id.
        assert_eq!(p_a["owner"]["ownerName"], "Alice");
        assert_eq!(p_b["owner"]["ownerName"], "Bob");
    }

    #[test]
    fn graph_relation_drops_retained_private_column_with_no_join_key() {
        let runtime = Runtime::in_memory(AppManifest {
            entities: vec![ManifestEntity {
                name: "Doc".into(),
                fields: vec![ManifestField {
                    name: "parentId".into(),
                    field_type: "string".into(),
                    optional: true,
                    ..Default::default()
                }],
                relations: vec![pylon_kernel::ManifestRelation {
                    name: "parent".into(),
                    target: "Doc".into(),
                    field: "parentId".into(),
                    many: false,
                }],
                crdt: false,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        {
            let conn = runtime.lock_conn_pub().unwrap();
            conn.execute_batch("ALTER TABLE Doc ADD COLUMN parent TEXT; INSERT INTO Doc (id, parentId, parent) VALUES ('row', NULL, 'removed-private-value');").unwrap();
        }
        let result = runtime
            .query_graph(&serde_json::json!({"Doc":{"include":{"parent":{}}}}))
            .unwrap();
        assert_eq!(result["Doc"].as_array().unwrap().len(), 1);
        assert!(result["Doc"][0].get("parent").is_none());
        let conn = runtime.lock_conn_pub().unwrap();
        let result = runtime
            .query_graph_with_conn(&conn, &serde_json::json!({"Doc":{"include":{"parent":{}}}}))
            .unwrap();
        assert!(result["Doc"][0].get("parent").is_none());
    }

    #[test]
    fn query_graph_limits_parents_before_include_reads() {
        use serde_json::json;
        let mut manifest = test_manifest();
        manifest.entities[0].crdt = false;
        let mut child = manifest.entities[0].clone();
        child.name = "Child".into();
        child.indexes.clear();
        manifest.entities[0]
            .relations
            .push(pylon_kernel::ManifestRelation {
                name: "children".into(),
                target: "Child".into(),
                field: "displayName".into(),
                many: true,
            });
        manifest.entities.push(child);
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::open(dir.path().join("graph.db").to_str().unwrap(), manifest).unwrap();
        for key in ["A", "B", "C"] {
            rt.insert("User", &json!({"email": key, "displayName": key}))
                .unwrap();
        }
        // Discarded parent A has enough children to consume the whole child cap.
        // Its children must not take capacity from selected parent B.
        {
            let conn = rt.lock_write_conn().unwrap();
            conn.execute_batch("BEGIN").unwrap();
            for i in 0..pylon_kernel::util::query_max_limit() {
                conn.execute(
                    "INSERT INTO Child (id, email, displayName) VALUES (?1, ?1, 'A')",
                    [format!("a{i}")],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO Child (id, email, displayName) VALUES ('b', 'b', 'B')",
                [],
            )
            .unwrap();
            conn.execute_batch("COMMIT").unwrap();
        }
        let query = json!({"User": {
            "where": {"$order": {"displayName": "desc"}, "$offset": 1, "$limit": 2},
            "limit": 1,
            "include": {"children": {}}
        }});
        thread_local! {
            static READ_STMTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        let set_pool_trace = |enable: bool| {
            let pool = rt.sqlite_backend().unwrap().read_pool.as_ref().unwrap();
            let mut conns: Vec<_> = (0..pool.max_size())
                .map(|_| pool.get(std::time::Duration::from_secs(5)).unwrap())
                .collect();
            for conn in &mut conns {
                if enable {
                    conn.trace_v2(
                        rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                        Some(|event: rusqlite::trace::TraceEvent<'_>| {
                            if matches!(event, rusqlite::trace::TraceEvent::Stmt(_, _)) {
                                READ_STMTS.with(|n| n.set(n.get() + 1));
                            }
                        }),
                    )
                    .unwrap();
                } else {
                    conn.trace_v2(
                        rusqlite::trace::TraceEventCodes::empty(),
                        None::<fn(rusqlite::trace::TraceEvent<'_>)>,
                    )
                    .unwrap();
                }
            }
        };
        set_pool_trace(true);
        READ_STMTS.with(|n| n.set(0));
        let graph = rt.query_graph(&query).unwrap();
        assert_eq!(READ_STMTS.with(|n| n.get()), 2);
        assert_eq!(graph["User"].as_array().unwrap().len(), 1);
        assert_eq!(graph["User"][0]["displayName"], "B");
        assert_eq!(graph["User"][0]["children"].as_array().unwrap().len(), 1);
        assert_eq!(graph["User"][0]["children"][0]["id"], "b");

        let mut zero = query.clone();
        zero["User"]["limit"] = json!(0);
        READ_STMTS.with(|n| n.set(0));
        assert_eq!(rt.query_graph(&zero).unwrap(), json!({"User": []}));
        assert_eq!(READ_STMTS.with(|n| n.get()), 1);
        set_pool_trace(false);

        // A larger outer limit cannot relax the inner limit.
        let mut nested = query.clone();
        nested["User"]["where"]["$limit"] = json!(1);
        nested["User"]["limit"] = json!(3);
        assert_eq!(rt.query_graph(&nested).unwrap(), graph);

        // Transaction reads retain order and offset and use the same bounds.
        // This path does not support relation expansion.
        let conn = rt.lock_write_conn().unwrap();
        assert_eq!(
            rt.query_graph_with_conn(&conn, &zero).unwrap(),
            json!({"User": []})
        );
        for bounded in [&query, &nested] {
            let tx_graph = rt.query_graph_with_conn(&conn, bounded).unwrap();
            assert_eq!(tx_graph["User"].as_array().unwrap().len(), 1);
            assert_eq!(tx_graph["User"][0]["displayName"], "B");
        }
    }

    #[test]
    fn in_memory_has_no_read_pool() {
        let rt = Runtime::in_memory(test_manifest()).unwrap();
        assert_eq!(rt.read_pool_size(), 0);
    }

    #[test]
    fn open_creates_read_pool() {
        let dir = std::env::temp_dir().join(format!("pylon_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test_read_pool.db");

        let rt = Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap();
        assert_eq!(rt.read_pool_size(), READ_POOL_SIZE);

        // Write then read through the pool.
        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "pool@test.com", "displayName": "Pool"}),
            )
            .unwrap();
        let row = rt.get_by_id("User", &id).unwrap().unwrap();
        assert_eq!(row["email"], "pool@test.com");

        // Clean up.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_reads_dont_block_on_write() {
        use std::sync::Arc;

        let dir = std::env::temp_dir().join(format!("pylon_conc_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test_concurrent.db");

        let rt = Arc::new(Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap());

        // Seed some data so reads have something to return.
        rt.insert(
            "User",
            &serde_json::json!({"email": "a@b.com", "displayName": "A"}),
        )
        .unwrap();
        rt.insert(
            "User",
            &serde_json::json!({"email": "b@c.com", "displayName": "B"}),
        )
        .unwrap();

        // Hold the write lock to simulate a long write.
        let write_guard = rt.lock_write_conn().unwrap();

        // Spawn reader threads that should succeed despite the held write lock.
        let mut handles = Vec::new();
        for _ in 0..4 {
            let rt_clone = Arc::clone(&rt);
            handles.push(std::thread::spawn(move || {
                let rows = rt_clone.list("User").unwrap();
                assert_eq!(rows.len(), 2);
            }));
        }

        for h in handles {
            h.join().expect("reader thread panicked");
        }

        // Release the write lock.
        drop(write_guard);

        // Clean up.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sqlite_read_pool_skips_busy_connection_for_idle_readers() {
        use std::sync::{mpsc, Arc};

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test_idle_checkout.db");
        let rt = Arc::new(Runtime::open(db_path.to_str().unwrap(), test_manifest()).unwrap());
        assert_eq!(rt.read_pool_size(), READ_POOL_SIZE);

        let id = rt
            .insert(
                "User",
                &serde_json::json!({"email": "idle@test.com", "displayName": "Idle"}),
            )
            .unwrap();

        let (acquired_tx, acquired_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let rt_holder = Arc::clone(&rt);
        let holder = std::thread::spawn(move || {
            let _held = rt_holder.lock_read_conn().unwrap();
            acquired_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });

        acquired_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("holder thread should acquire a read connection");

        // Run 20 sequential reads while 1 of the 4 read connections stays pinned.
        // Round-robin (% 4) would have collided with the held slot and stalled.
        let started = std::time::Instant::now();
        for _ in 0..20 {
            let row = rt.get_by_id("User", &id).unwrap().unwrap();
            assert_eq!(row["email"], "idle@test.com");
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "reads stalled while idle pool connections were available: {:?}",
            started.elapsed()
        );

        let _ = release_tx.send(());
        holder.join().expect("holder thread panicked");
    }

    // ---- accept_tcp (#345: macOS dual-stack accept panic) -----------------

    #[test]
    fn accept_tcp_yields_a_live_stream_and_peer_ip() {
        use std::io::{Read, Write};
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(b"hi").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
        });

        let (mut stream, ip) = accept_tcp(&listener).expect("accept");
        // The peer IP is decoded (loopback), not dropped.
        assert!(
            ip.is_some(),
            "peer IP should decode for a normal connection"
        );
        assert!(ip.unwrap().is_loopback());
        // And it's a real, readable connection.
        let mut buf = [0u8; 2];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"hi");
        client.join().unwrap();
    }

    /// A child that starts while a connection is open does not keep the
    /// connection open after the server closes it.
    #[cfg(unix)]
    #[test]
    fn a_child_process_does_not_inherit_an_accepted_connection() {
        use std::io::Read;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let (stream, _) = accept_tcp(&listener).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        drop(stream);
        let end = client.read(&mut [0u8; 1]);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(end.unwrap(), 0);
    }

    /// The fix's core guarantee: an accept loop built on `accept_tcp` keeps
    /// running through a burst of connections that abort immediately — the
    /// exact churn that made libstd's asserting accept panic on macOS
    /// dual-stack `[::]`. We can't deterministically force the kernel to
    /// return a truncated sockaddr, but `accept_tcp` never parses one, so the
    /// A dual-stack listener must answer IPv4 clients.
    ///
    /// Windows defaults IPV6_V6ONLY to 1, so binding `[::]` without asking
    /// gives a v6-only socket: the server starts, `::1` works, and every
    /// connect to 127.0.0.1 is refused. `pylon dev` looked broken rather than
    /// v6-only. Linux can do the same via net.ipv6.bindv6only.
    #[test]
    fn dual_stack_listener_accepts_an_ipv4_client() {
        use std::io::{Read, Write};

        let listener = bind_dual_stack_tcp(0).expect("dual-stack bind");
        let bound = listener.local_addr().unwrap();
        // The v4 fallback path is already v4-only; this only has something to
        // prove when the v6 bind won.
        if bound.is_ipv4() {
            return;
        }
        let port = bound.port();

        let server = std::thread::spawn(move || {
            let (mut stream, _ip) = accept_tcp(&listener).expect("accept");
            let mut buf = [0u8; 4];
            let n = stream.read(&mut buf).unwrap_or(0);
            if &buf[..n] == b"ping" {
                let _ = stream.write_all(b"pong");
            }
        });

        let mut client = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .expect("an IPv4 client must reach a dual-stack listener");
        client.write_all(b"ping").unwrap();
        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).expect("server replied");
        assert_eq!(&resp, b"pong");
        server.join().unwrap();
    }

    /// loop must survive the burst and still serve a final good client.
    #[test]
    fn accept_tcp_loop_survives_aborted_connections() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        // Dual-stack bind — the configuration that triggered the crash.
        let listener = bind_dual_stack_tcp(0).expect("dual-stack bind");
        // Connect to loopback, not to the address the listener reports. That
        // is the wildcard (`[::]` or `0.0.0.0`), which Linux and macOS accept
        // as a connect target but Windows rejects with WSAEADDRNOTAVAIL. Pick
        // the loopback matching whichever family the bind settled on, since
        // `bind_dual_stack_tcp` falls back to v4.
        let bound = listener.local_addr().unwrap();
        let addr: std::net::SocketAddr = match bound {
            std::net::SocketAddr::V4(_) => (std::net::Ipv4Addr::LOCALHOST, bound.port()).into(),
            std::net::SocketAddr::V6(_) => (std::net::Ipv6Addr::LOCALHOST, bound.port()).into(),
        };
        let stop = Arc::new(AtomicBool::new(false));

        let stop_srv = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            // Mirror the production loops: accept_tcp + best-effort IP, never
            // panicking on a bad address.
            while !stop_srv.load(Ordering::Relaxed) {
                match accept_tcp(&listener) {
                    Ok((mut stream, _ip)) => {
                        let mut buf = [0u8; 4];
                        if stream
                            .read(&mut buf)
                            .map(|n| &buf[..n] == b"ping")
                            .unwrap_or(false)
                        {
                            let _ = stream.write_all(b"pong");
                        }
                    }
                    Err(_) => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }
        });

        // Burst of connect-then-immediately-drop clients — the dead-on-arrival
        // churn behind the macOS sockaddr truncation that panicked the old
        // accept path.
        for _ in 0..50 {
            if let Ok(s) = std::net::TcpStream::connect(addr) {
                drop(s);
            }
        }

        // The loop must still be alive: a real client round-trips.
        let mut good = std::net::TcpStream::connect(addr).expect("good connect");
        good.write_all(b"ping").unwrap();
        let mut resp = [0u8; 4];
        good.read_exact(&mut resp)
            .expect("server still serving after the burst");
        assert_eq!(&resp, b"pong");

        stop.store(true, Ordering::Relaxed);
        // Unblock the server's accept() so the thread can observe `stop`.
        let _ = std::net::TcpStream::connect(addr);
        server.join().unwrap();
    }
}

#[cfg(test)]
mod rotation_crdt_tests {
    //! Rotation on a `crdt: true` entity must update the row's CRDT
    //! document too, or merges keep the old key's ciphertext.
    use super::*;

    const OLD_KEY: &str = "4444444444444444444444444444444444444444444444444444444444444444";
    const NEW_KEY: &str = "5555555555555555555555555555555555555555555555555555555555555555";
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn manifest() -> AppManifest {
        let field = |name: &str, ty: &str, encrypted: bool| ManifestField {
            name: name.into(),
            field_type: ty.into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: encrypted,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        AppManifest {
            manifest_version: 1,
            name: "rotate-crdt".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "Note".into(),
                fields: vec![
                    field("title", "string", false),
                    field("secret", "string", true),
                    field("body", "richtext", true),
                ],
                indexes: vec![],
                relations: vec![],
                crdt: true,
                sync: true,
                search: None,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn with_keys<T>(current: &str, previous: &str, open: impl FnOnce() -> T) -> T {
        std::env::set_var("PYLON_ENCRYPTION_KEY", current);
        if previous.is_empty() {
            std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
        } else {
            std::env::set_var("PYLON_ENCRYPTION_PREVIOUS_KEYS", previous);
        }
        let out = open();
        std::env::remove_var("PYLON_ENCRYPTION_KEY");
        std::env::remove_var("PYLON_ENCRYPTION_PREVIOUS_KEYS");
        out
    }

    /// The persisted document's value for each encrypted field must be the
    /// same ciphertext as the stored column. `snapshot` reads the sidecar
    /// table directly, so no read-path reconciliation hides a stale doc.
    fn assert_doc_matches_row(
        rt: &Runtime,
        id: &str,
        snapshot: &dyn Fn(&Runtime, &str) -> Vec<u8>,
    ) {
        let ent = rt.require_entity("Note").unwrap().clone();
        let fields = rt.crdt_fields_for(&ent).unwrap();
        let doc = pylon_crdt::loro::LoroDoc::new();
        pylon_crdt::apply_update(&doc, &snapshot(rt, id)).unwrap();
        let projected = pylon_crdt::project_doc_to_json(&doc, &fields);
        let stored = rt.list_after_stored("Note", None, 10).unwrap();
        let row = stored.iter().find(|r| r["id"] == id).unwrap();
        let current = rt
            .encryption_key_for_test()
            .unwrap()
            .current_key_id()
            .to_string();
        for f in ["secret", "body"] {
            let raw = row[f].as_str().unwrap();
            assert!(raw.starts_with(&format!("enc:v2:{current}:")), "{f}: {raw}");
            assert_eq!(projected[f], row[f], "{f} in the persisted CRDT doc");
        }
    }

    fn exercise(
        open: impl Fn(&str, &str) -> Runtime,
        snapshot: &dyn Fn(&Runtime, &str) -> Vec<u8>,
    ) {
        let id = {
            let rt = open(OLD_KEY, "");
            rt.insert(
                "Note",
                &serde_json::json!({ "title": "t", "secret": "s-1", "body": "b-1" }),
            )
            .unwrap()
        };
        {
            let rt = open(NEW_KEY, OLD_KEY);
            let report = rt.rotate_encrypted_fields(10).unwrap();
            assert_eq!((report.rotated, report.failed), (2, 0), "{report:?}");
            assert_doc_matches_row(&rt, &id, snapshot);
        }
        // Old key gone: reads and a CRDT-merged update still work.
        let rt = open(NEW_KEY, "");
        let row = rt.get_by_id("Note", &id).unwrap().unwrap();
        assert_eq!(row["secret"], "s-1");
        assert_eq!(row["body"], "b-1");
        rt.update("Note", &id, &serde_json::json!({ "title": "t2" }))
            .unwrap();
        assert_eq!(rt.get_by_id("Note", &id).unwrap().unwrap()["secret"], "s-1");
    }

    #[test]
    fn sqlite_rotation_updates_the_crdt_document() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("pylon-rotate-crdt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app.db").to_str().unwrap().to_string();
        exercise(
            |cur, prev| with_keys(cur, prev, || Runtime::open(&path, manifest()).unwrap()),
            &|rt, id| {
                crate::loro_store::stored_snapshot_sqlite(&rt.lock_conn_pub().unwrap(), "Note", id)
                    .unwrap()
                    .unwrap()
            },
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn postgres_rotation_updates_the_crdt_document() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return;
        };
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let m = manifest();
        let mut adapter =
            pylon_storage::postgres::live::LivePostgresAdapter::connect(&url).unwrap();
        adapter
            .exec_raw("DROP TABLE IF EXISTS \"Note\" CASCADE")
            .unwrap();
        let plan = adapter.plan_from_live(&m).unwrap();
        adapter.apply_plan(&plan).unwrap();
        let snap_url = url.clone();
        exercise(
            |cur, prev| {
                with_keys(cur, prev, || {
                    Runtime::open_postgres(&url, manifest()).unwrap()
                })
            },
            &move |_rt, id| {
                let mut c = postgres::Client::connect(&snap_url, postgres::NoTls).unwrap();
                // The stored state: the snapshot with its update log.
                crate::pg_loro_store::PgLoroStore::read_snapshot_via_conn(&mut c, "Note", id)
                    .unwrap()
            },
        );
    }
}

#[cfg(test)]
mod search_secret_field_tests {
    //! Secret fields never reach the `$search` index: an indexed column is
    //! a probe oracle through FTS5 column filters.
    use super::*;

    fn field(name: &str, server_only: bool) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted: false,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        }
    }

    fn manifest() -> AppManifest {
        AppManifest {
            manifest_version: 1,
            name: "search-secrets".into(),
            version: "0.1.0".into(),
            entities: vec![
                ManifestEntity {
                    name: "User".into(),
                    fields: vec![
                        field("email", false),
                        field("passwordHash", false),
                        field("bio", false),
                    ],
                    crdt: false,
                    ..Default::default()
                },
                ManifestEntity {
                    name: "OrgInvite".into(),
                    fields: vec![
                        field("email", false),
                        field("tokenHash", false),
                        field("note", true),
                    ],
                    crdt: false,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    fn fts_columns(rt: &Runtime, entity: &str) -> Vec<String> {
        let conn = rt.lock_conn_pub().unwrap();
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info(\"{entity}_fts\")"))
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    #[test]
    fn secret_fields_are_not_indexed_or_searchable() {
        let rt = Runtime::in_memory(manifest()).unwrap();
        assert_eq!(fts_columns(&rt, "User"), vec!["email", "bio"]);
        assert_eq!(fts_columns(&rt, "OrgInvite"), vec!["email"]);

        rt.insert(
            "User",
            &serde_json::json!({ "email": "a@b.co", "passwordHash": "argon2secretvalue", "bio": "hi" }),
        )
        .unwrap();
        rt.insert(
            "OrgInvite",
            &serde_json::json!({ "email": "c@d.co", "tokenHash": "tokhashvalue", "note": "private" }),
        )
        .unwrap();
        for (entity, probe) in [
            ("User", "argon2secretvalue"),
            ("OrgInvite", "tokhashvalue"),
            ("OrgInvite", "private"),
        ] {
            let hits = rt
                .query_filtered(entity, &serde_json::json!({ "$search": probe }))
                .unwrap_or_default();
            assert!(hits.is_empty(), "{entity} matched {probe}");
        }
        let hits = rt
            .query_filtered("User", &serde_json::json!({ "$search": "hi" }))
            .unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn an_old_index_with_secret_columns_is_rebuilt_at_boot() {
        let dir = std::env::temp_dir().join(format!("pylon-fts-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app.db").to_str().unwrap().to_string();
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE \"User\" (id TEXT PRIMARY KEY, email TEXT, passwordHash TEXT, bio TEXT);
                 CREATE VIRTUAL TABLE \"User_fts\" USING fts5(email, passwordHash, bio, content='User', content_rowid='rowid');",
            )
            .unwrap();
        }
        let rt = Runtime::open(&path, manifest()).unwrap();
        assert_eq!(fts_columns(&rt, "User"), vec!["email", "bio"]);
        drop(rt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undeclared_search_fields_fail_boot() {
        for search in [
            pylon_kernel::ManifestSearchConfig {
                text: vec!["removedSecret".into()],
                ..Default::default()
            },
            pylon_kernel::ManifestSearchConfig {
                facets: vec!["removedSecret".into()],
                ..Default::default()
            },
            pylon_kernel::ManifestSearchConfig {
                sortable: vec!["removedSecret".into()],
                ..Default::default()
            },
        ] {
            let mut schema = manifest();
            schema.entities[0].search = Some(search);
            assert_eq!(
                Runtime::in_memory(schema).err().unwrap().code,
                "SEARCH_MANIFEST_INVALID"
            );
        }
    }

    #[test]
    fn private_sort_fields_and_user_expose_exclusions_fail_boot() {
        let mut schema = manifest();
        schema.entities[1].search = Some(pylon_kernel::ManifestSearchConfig {
            sortable: vec!["note".into()],
            ..Default::default()
        });
        assert_eq!(
            Runtime::in_memory(schema).err().unwrap().code,
            "SEARCH_MANIFEST_INVALID"
        );
        let mut schema = manifest();
        schema.auth.user.expose = vec!["email".into()];
        schema.entities[0].search = Some(pylon_kernel::ManifestSearchConfig {
            text: vec!["bio".into()],
            ..Default::default()
        });
        assert_eq!(
            Runtime::in_memory(schema).err().unwrap().code,
            "SEARCH_MANIFEST_INVALID"
        );
        let mut schema = manifest();
        schema.auth.user.expose = vec!["email".into()];
        let runtime = Runtime::in_memory(schema).unwrap();
        assert_eq!(fts_columns(&runtime, "User"), vec!["email"]);
    }

    #[test]
    fn search_config_naming_a_secret_fails_boot() {
        let mut m = manifest();
        m.entities[0].search = Some(pylon_kernel::ManifestSearchConfig {
            text: vec!["passwordHash".into()],
            ..Default::default()
        });
        let err = Runtime::in_memory(m).err().expect("boot must fail");
        assert_eq!(err.code, "SEARCH_MANIFEST_INVALID");
    }

    fn envelope_manifest(body_unsearchable: bool, subject_unsearchable: bool) -> AppManifest {
        AppManifest {
            manifest_version: 1,
            name: "unsearchable".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "Envelope".into(),
                fields: vec![
                    ManifestField {
                        unsearchable: subject_unsearchable,
                        ..field("subject", false)
                    },
                    ManifestField {
                        unsearchable: body_unsearchable,
                        ..field("body", false)
                    },
                ],
                crdt: false,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn fts_table_exists(rt: &Runtime, entity: &str) -> bool {
        let conn = rt.lock_conn_pub().unwrap();
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE name = ?1",
            [format!("{entity}_fts")],
            |_| Ok(()),
        )
        .is_ok()
    }

    /// A sorted search keeps its matches in a temporary table on a
    /// read-only connection, and runs while a writer holds the database.
    #[test]
    fn a_sorted_search_runs_beside_an_open_write_transaction() {
        use pylon_http::DataStore;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("search.db");
        let mut manifest = envelope_manifest(false, false);
        manifest.entities[0].search = Some(
            serde_json::from_value(serde_json::json!({
                "text": ["body"],
                "facets": ["subject"],
                "sortable": ["subject"],
            }))
            .unwrap(),
        );
        let rt = Runtime::open(path.to_str().unwrap(), manifest).unwrap();
        rt.ensure_search_indexes().unwrap();
        for subject in ["b", "c", "a"] {
            rt.insert(
                "Envelope",
                &serde_json::json!({ "subject": subject, "body": "letter" }),
            )
            .unwrap();
        }

        let writer = rt.lock_conn_pub().unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        for direction in ["asc", "desc"] {
            let found = DataStore::search(
                &rt,
                "Envelope",
                &serde_json::json!({ "query": "letter", "sort": ["subject", direction] }),
            )
            .unwrap();
            let mut subjects: Vec<_> = found["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|hit| hit["subject"].as_str().unwrap().to_string())
                .collect();
            if direction == "desc" {
                subjects.reverse();
            }
            assert_eq!(subjects, ["a", "b", "c"], "{direction}");
        }
        writer.execute_batch("COMMIT").unwrap();
    }

    #[test]
    fn unsearchable_fields_are_not_indexed() {
        let rt = Runtime::in_memory(envelope_manifest(true, false)).unwrap();
        assert_eq!(fts_columns(&rt, "Envelope"), vec!["subject"]);
        rt.insert(
            "Envelope",
            &serde_json::json!({ "subject": "hello", "body": "Y2lwaGVydGV4dA" }),
        )
        .unwrap();
        let hits = rt
            .query_filtered(
                "Envelope",
                &serde_json::json!({ "$search": "Y2lwaGVydGV4dA" }),
            )
            .unwrap();
        assert!(hits.is_empty());
        let hits = rt
            .query_filtered("Envelope", &serde_json::json!({ "$search": "hello" }))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["body"], "Y2lwaGVydGV4dA");
    }

    /// An existing index is rebuilt without the field once it is marked
    /// unsearchable, and dropped (with its triggers) once no searchable
    /// text field is left. Writes keep working after each boot.
    #[test]
    fn marking_fields_unsearchable_rebuilds_then_drops_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db").to_str().unwrap().to_string();

        {
            let rt = Runtime::open(&path, envelope_manifest(false, false)).unwrap();
            assert_eq!(fts_columns(&rt, "Envelope"), vec!["subject", "body"]);
            rt.insert(
                "Envelope",
                &serde_json::json!({ "subject": "first", "body": "b2xkY2lwaGVy" }),
            )
            .unwrap();
        }

        {
            let rt = Runtime::open(&path, envelope_manifest(true, false)).unwrap();
            assert_eq!(fts_columns(&rt, "Envelope"), vec!["subject"]);
            rt.insert(
                "Envelope",
                &serde_json::json!({ "subject": "second", "body": "bmV3Y2lwaGVy" }),
            )
            .unwrap();
            let hits = rt
                .query_filtered(
                    "Envelope",
                    &serde_json::json!({ "$search": "b2xkY2lwaGVy" }),
                )
                .unwrap();
            assert!(
                hits.is_empty(),
                "the rebuilt index must not hold the old body"
            );
            let hits = rt
                .query_filtered("Envelope", &serde_json::json!({ "$search": "first" }))
                .unwrap();
            assert_eq!(hits.len(), 1, "the rebuild backfills existing rows");
        }

        let rt = Runtime::open(&path, envelope_manifest(true, true)).unwrap();
        assert!(!fts_table_exists(&rt, "Envelope"));
        {
            let conn = rt.lock_conn_pub().unwrap();
            let triggers: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'Envelope_fts_%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(triggers, 0);
        }
        rt.insert(
            "Envelope",
            &serde_json::json!({ "subject": "third", "body": "dGhpcmQ" }),
        )
        .unwrap();
        assert_eq!(rt.list("Envelope").unwrap().len(), 3);
    }

    /// With no searchable text field left there is no `<Entity>_fts`
    /// table. `$search` is refused with `SEARCH_NOT_CONFIGURED` (which the
    /// router answers by running the query without `$search`), not a
    /// failed join on the missing table.
    #[test]
    fn search_without_an_index_is_not_configured() {
        let rt = Runtime::in_memory(envelope_manifest(true, true)).unwrap();
        assert!(!fts_table_exists(&rt, "Envelope"));
        rt.insert(
            "Envelope",
            &serde_json::json!({ "subject": "hello", "body": "Y2lwaGVydGV4dA" }),
        )
        .unwrap();
        let search = serde_json::json!({ "$search": "hello" });
        let refused =
            |e: RuntimeError| assert_eq!(e.code, "SEARCH_NOT_CONFIGURED", "{}", e.message);
        refused(rt.query_filtered("Envelope", &search).unwrap_err());
        refused(rt.count_filtered("Envelope", &search).unwrap_err());
        refused(rt.count_matching("Envelope", &search).unwrap_err());
        refused(rt.exists_matching("Envelope", &search).unwrap_err());
        // Without `$search` the same reads work.
        let all = serde_json::json!({});
        assert_eq!(rt.query_filtered("Envelope", &all).unwrap().len(), 1);
        assert_eq!(rt.count_matching("Envelope", &all).unwrap(), 1);
    }

    #[test]
    fn search_config_naming_an_unsearchable_field_fails_boot() {
        let mut m = envelope_manifest(true, false);
        m.entities[0].search = Some(pylon_kernel::ManifestSearchConfig {
            text: vec!["subject".into(), "body".into()],
            ..Default::default()
        });
        let err = Runtime::in_memory(m).err().expect("boot must fail");
        assert_eq!(err.code, "SEARCH_MANIFEST_INVALID");
        assert!(err.message.contains("Envelope.body"), "{}", err.message);
        assert!(err.message.contains("unsearchable()"), "{}", err.message);

        let mut m = envelope_manifest(true, false);
        m.entities[0].search = Some(pylon_kernel::ManifestSearchConfig {
            text: vec!["subject".into()],
            ..Default::default()
        });
        assert!(Runtime::in_memory(m).is_ok());
    }
}

#[cfg(test)]
mod write_preprocessing_tests {
    use super::*;
    use pylon_kernel::{AppManifest, ManifestEntity, ManifestField};

    fn field(name: &str, ty: &str, encrypted: bool, max_length: Option<u32>) -> ManifestField {
        ManifestField {
            name: name.into(),
            field_type: ty.into(),
            optional: true,
            unique: false,
            crdt: None,
            server_only: encrypted,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted,
            sync_omit: false,
            max_length,
            unsearchable: false,
        }
    }

    #[test]
    fn prepare_write_payload_validates_canonicalizes_and_encrypts_in_order() {
        let manifest = AppManifest {
            manifest_version: 1,
            name: "write-preprocess".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "Record".into(),
                fields: vec![
                    field("label", "string", false, Some(20)),
                    field("secret", "string", true, Some(10)),
                    field("occurredAt", "datetime", false, None),
                    field("embedding", "vector(2)", false, None),
                ],
                indexes: vec![],
                relations: vec![],
                crdt: false,
                sync: true,
                search: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut rt = Runtime::in_memory(manifest).unwrap();
        rt.encryption_key = Some(
            encryption::EncryptionKey::from_raw(
                "6666666666666666666666666666666666666666666666666666666666666666",
            )
            .unwrap(),
        );

        // 1. Unknown entity: rejected when require_entity=true, passed through when false.
        let payload = serde_json::json!({ "label": "ok" });
        let err = rt
            .prepare_write_payload("Missing", None, &payload, true)
            .unwrap_err();
        assert_eq!(err.code, "ENTITY_NOT_FOUND");
        let passthrough = rt
            .prepare_write_payload("Missing", None, &payload, false)
            .unwrap();
        assert_eq!(passthrough.as_ref(), &payload);

        // 1b. Unknown column rejected BEFORE touching storage (SQLite or Postgres),
        //     so Postgres transactions are never aborted by an unknown field.
        let unknown_field = serde_json::json!({
            "label": "ok",
            "updatedAt": "2026-04-29T16:28:34Z",
        });
        let err = rt
            .prepare_write_payload("Record", None, &unknown_field, true)
            .unwrap_err();
        assert_eq!(err.code, "INVALID_COLUMN");
        assert!(err.message.contains("updatedAt"), "got: {}", err.message);

        // 2. Over-length plaintext rejected BEFORE encryption (max_length=10).
        let over_length = serde_json::json!({
            "label": "normal",
            "secret": "12345678901",
            "occurredAt": "2026-04-29T16:28:34+02:00",
        });
        let err = rt
            .prepare_write_payload("Record", None, &over_length, true)
            .unwrap_err();
        assert_eq!(err.code, "FIELD_TOO_LONG");

        // 3. Valid plaintext passes max_length (even though ciphertext is much
        //    longer than 10 chars), +02:00 datetime canonicalizes to UTC Z,
        //    encrypted field is sealed with enc:v2:, normal field untouched.
        let valid = serde_json::json!({
            "label": "keep-me",
            "secret": "top-secret",
            "occurredAt": "2026-04-29T16:28:34+02:00",
            "embedding": [0.25, 0.75],
        });
        let prepared = rt
            .prepare_write_payload("Record", None, &valid, true)
            .unwrap();
        assert_eq!(prepared["label"], "keep-me");
        assert_eq!(prepared["occurredAt"], "2026-04-29T14:28:34.000Z");
        let ct = prepared["secret"].as_str().expect("encrypted string");
        assert!(
            ct.starts_with("enc:v2:"),
            "expected enc:v2: prefix, got {ct}"
        );
        assert_ne!(ct, "top-secret");

        // Decryption round-trip matches original plaintext.
        let mut roundtrip = prepared.into_owned();
        rt.normalize_row_on_read("Record", &mut roundtrip);
        assert_eq!(roundtrip["secret"], "top-secret");

        // 4. Invalid vector dims rejected after encryption.
        let bad_vec = serde_json::json!({
            "label": "ok",
            "secret": "short",
            "embedding": [1.0, 2.0, 3.0],
        });
        let err = rt
            .prepare_write_payload("Record", None, &bad_vec, true)
            .unwrap_err();
        assert_eq!(err.code, "VECTOR_INVALID");
    }
}

#[cfg(test)]
mod exists_matching_tests {
    use super::*;
    use pylon_kernel::ManifestField;

    #[test]
    fn exists_matching_returns_true_and_false_without_decrypting() {
        let mk_field = |name: &str, server_only: bool, encrypted: bool| ManifestField {
            name: name.into(),
            field_type: "string".into(),
            optional: false,
            unique: false,
            crdt: None,
            server_only,
            readonly: false,
            default: None,
            enum_values: None,
            encrypted,
            sync_omit: false,
            max_length: None,
            unsearchable: false,
        };
        let manifest = AppManifest {
            manifest_version: 1,
            name: "exists-test".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "OrgSecret".into(),
                fields: vec![
                    mk_field("orgId", false, false),
                    mk_field("secret", true, true),
                ],
                indexes: vec![pylon_kernel::ManifestIndex {
                    name: "idx_org_secret_org_id".into(),
                    fields: vec!["orgId".into()],
                    unique: false,
                    where_clause: None,
                }],
                relations: vec![],
                search: None,
                crdt: false,
                sync: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut rt = Runtime::in_memory(manifest).unwrap();
        rt.encryption_key = Some(
            encryption::EncryptionKey::from_raw(
                "0000000000000000000000000000000000000000000000000000000000000000",
            )
            .unwrap(),
        );

        let id = rt
            .insert(
                "OrgSecret",
                &serde_json::json!({"orgId": "org_1", "secret": "s3cr3t"}),
            )
            .unwrap();

        // Rewrite helper turns the entity-qualified SELECT * into SELECT 1.
        let ent = rt.require_entity("OrgSecret").unwrap();
        let (raw_sql, _) = build_filtered_query_sql(
            "OrgSecret",
            ent,
            &serde_json::json!({"orgId": "org_1", "$limit": 1}),
        )
        .unwrap();
        let rewritten = rewrite_sqlite_select_star_to_one("OrgSecret", &raw_sql);
        assert!(
            rewritten.starts_with("SELECT 1 FROM \"OrgSecret\""),
            "unexpected rewritten SQL: {rewritten}"
        );
        assert!(!rewritten.contains(".*"));

        assert!(rt
            .exists_matching("OrgSecret", &serde_json::json!({"orgId": "org_1"}))
            .unwrap());
        assert!(!rt
            .exists_matching("OrgSecret", &serde_json::json!({"orgId": "org_missing"}))
            .unwrap());

        // Corrupt the stored encrypted column with an undecryptable ciphertext
        // and rotate to a mismatched key so any read/decrypt attempt would fail.
        {
            let conn = rt.lock_conn_pub().unwrap();
            conn.execute(
                "UPDATE \"OrgSecret\" SET \"secret\" = 'enc:v2:corrupt:not-valid-aead' WHERE id = ?1",
                rusqlite::params![id],
            )
            .unwrap();
        }
        rt.encryption_key = Some(
            encryption::EncryptionKey::from_raw(
                "1111111111111111111111111111111111111111111111111111111111111111",
            )
            .unwrap(),
        );

        // exists_matching must still succeed without reading or decrypting `secret`.
        assert!(rt
            .exists_matching("OrgSecret", &serde_json::json!({"orgId": "org_1"}))
            .unwrap());
        assert!(!rt
            .exists_matching("OrgSecret", &serde_json::json!({"orgId": "org_missing"}))
            .unwrap());
    }

    #[test]
    fn query_filtered_with_row_filter_pushes_down_before_limit_and_offset() {
        use pylon_kernel::row_filter::{CompareAs, CompareOp, RowFilter};

        let manifest = AppManifest {
            manifest_version: 1,
            name: "row-filter-pushdown".into(),
            version: "0.1.0".into(),
            entities: vec![ManifestEntity {
                name: "Task".into(),
                fields: vec![
                    ManifestField {
                        name: "orgId".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: false,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                    ManifestField {
                        name: "status".into(),
                        field_type: "string".into(),
                        optional: false,
                        unique: false,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                    ManifestField {
                        name: "seq".into(),
                        field_type: "int".into(),
                        optional: false,
                        unique: false,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                    },
                ],
                ..Default::default()
            }],
            policies: vec![],
            ..Default::default()
        };

        let rt = Runtime::in_memory(manifest).unwrap();
        // Insert 10 rows for org_other with earlier seq/ids, followed by 5 rows for org_me.
        for i in 0..10 {
            rt.insert(
                "Task",
                &serde_json::json!({"orgId": "org_other", "status": "open", "seq": i}),
            )
            .unwrap();
        }
        for i in 0..5 {
            rt.insert(
                "Task",
                &serde_json::json!({
                    "orgId": "org_me",
                    "status": if i == 4 { "closed" } else { "open" },
                    "seq": 100 + i
                }),
            )
            .unwrap();
        }

        let tenant_filter = RowFilter::Compare {
            column: "orgId".into(),
            op: CompareOp::Eq,
            value: serde_json::json!("org_me"),
            compare_as: CompareAs::Text,
        };

        // Without pushdown, $limit: 2 would return only org_other rows (0 visible).
        // With pushdown, orgId = 'org_me' runs BEFORE ORDER BY / LIMIT / OFFSET.
        let page = rt
            .query_filtered_with_row_filter(
                "Task",
                &serde_json::json!({
                    "status": "open",
                    "$order": { "seq": "asc" },
                    "$limit": 2,
                    "$offset": 1
                }),
                &tenant_filter,
            )
            .unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(page[0]["orgId"], "org_me");
        assert_eq!(page[0]["seq"], 101);
        assert_eq!(page[1]["orgId"], "org_me");
        assert_eq!(page[1]["seq"], 102);

        let total = rt
            .count_filtered_with_row_filter(
                "Task",
                &serde_json::json!({ "status": "open" }),
                &tenant_filter,
            )
            .unwrap();
        assert_eq!(total, 4);

        let empty = rt
            .query_filtered_with_row_filter("Task", &serde_json::json!({}), &RowFilter::Nothing)
            .unwrap();
        assert!(empty.is_empty());
    }
}

#[cfg(test)]
mod counted_read_tests {
    use super::*;

    /// The reader of a query ends it, before the rest of the rows is in
    /// memory.
    fn check(rt: &Runtime) {
        for n in 0..10 {
            rt.insert("CountedRow", &serde_json::json!({ "n": n }))
                .unwrap();
        }
        let filter = serde_json::json!({ "$order": { "n": "asc" } });
        let read = |max: usize| {
            let mut seen = 0;
            let rows = rt.query_filtered_inner("CountedRow", &filter, None, &mut |row| {
                assert_eq!(row["n"], seen);
                seen += 1;
                if seen <= max {
                    return Ok(());
                }
                Err(pylon_storage::StorageError {
                    code: "GRAPH_TOO_LARGE".into(),
                    message: "full".into(),
                })
            });
            (rows.map(|rows| rows.len()).map_err(|e| e.code), seen)
        };
        assert_eq!(read(3), (Err("GRAPH_TOO_LARGE".into()), 4));
        assert_eq!(read(10), (Ok(10), 10));
    }

    fn manifest() -> AppManifest {
        AppManifest {
            entities: vec![ManifestEntity {
                name: "CountedRow".into(),
                fields: vec![ManifestField {
                    name: "n".into(),
                    field_type: "int".into(),
                    ..Default::default()
                }],
                crdt: false,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_reader_ends_a_sqlite_query() {
        check(&Runtime::in_memory(manifest()).unwrap());
    }

    #[test]
    fn a_reader_ends_a_postgres_query() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            return;
        };
        let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        client
            .batch_execute(
                "DROP TABLE IF EXISTS \"CountedRow\";
                 CREATE TABLE \"CountedRow\" (id TEXT PRIMARY KEY, n BIGINT);",
            )
            .unwrap();
        check(&Runtime::open_postgres(&url, manifest()).unwrap());
    }
}

#[cfg(test)]
mod change_log_rotation_tests {
    use super::*;
    use pylon_http::DataStore;

    const ENTITY: &str = "RotationCheck";

    fn log(rt: &Runtime, name: &str) -> u64 {
        let mut events = vec![pylon_sync::ChangeEvent {
            seq: 0,
            entity: ENTITY.into(),
            row_id: name.into(),
            kind: pylon_sync::ChangeKind::Insert,
            data: Some(serde_json::json!({ "id": name, "name": name })),
            prev_data: None,
            timestamp: "2026-12-12T00:00:00Z".into(),
        }];
        rt.in_transaction(&mut |tx| tx.log_changes(&mut events))
            .unwrap();
        events[0].seq
    }

    /// A pass reads only the events logged before it started, and replaces
    /// a row only if the row still holds what the pass read.
    fn check(rt: &Runtime, overwrite: impl Fn(i64)) {
        let first = log(rt, "a");
        log(rt, "b");
        let through = rt.change_log_last_seq().unwrap();
        log(rt, "c");
        let entities = vec![ENTITY.to_string()];
        let mut read = rt
            .change_log_payloads(&entities, first as i64 - 1, through, 10)
            .unwrap();
        assert_eq!(read.len(), 2, "events logged after the pass began");

        for logged in &mut read {
            logged.data = Some(serde_json::json!({ "id": "x", "name": "rotated" }));
        }
        // Another pass changed the first row after this pass read it.
        overwrite(read[0].seq);
        assert!(!rt.replace_change_log_payload(&read[0]).unwrap());
        assert!(rt.replace_change_log_payload(&read[1]).unwrap());

        let after = rt
            .change_log_payloads(&entities, first as i64 - 1, through, 10)
            .unwrap();
        assert_eq!(after[0].data.as_ref().unwrap()["name"], "other pass");
        assert_eq!(after[1].data.as_ref().unwrap()["name"], "rotated");
    }

    #[test]
    fn sqlite_rotation_replaces_only_unchanged_rows_logged_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rotation.db");
        let rt = Runtime::open(path.to_str().unwrap(), AppManifest::default()).unwrap();
        rt.bootstrap_change_log().unwrap();
        check(&rt, |seq| {
            rt.lock_conn_pub()
                .unwrap()
                .execute(
                    "UPDATE _pylon_change_log SET data = ?2 WHERE seq = ?1",
                    rusqlite::params![seq, br#"{"id":"x","name":"other pass"}"#.to_vec()],
                )
                .unwrap();
        });
    }

    #[test]
    fn postgres_rotation_replaces_only_unchanged_rows_logged_before_it() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            return;
        };
        let rt = Runtime::open_postgres(&url, AppManifest::default()).unwrap();
        rt.bootstrap_change_log().unwrap();
        let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        client
            .execute("DELETE FROM pylon_change_log WHERE entity = $1", &[&ENTITY])
            .unwrap();
        let client = Mutex::new(client);
        check(&rt, |seq| {
            client
                .lock()
                .unwrap()
                .execute(
                    "UPDATE pylon_change_log SET data = $2 WHERE seq = $1",
                    &[
                        &seq,
                        &serde_json::json!({ "id": "x", "name": "other pass" }),
                    ],
                )
                .unwrap();
        });
    }
}
