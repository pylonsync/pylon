//! `pylon cache` -- start a standalone cache server.
//!
//! This runs the pylon cache as an independent HTTP service, enabling
//! horizontal scaling by deploying the cache on a separate machine.
//!
//! Optionally starts a RESP-compatible TCP server alongside (or instead of)
//! the HTTP server. The RESP server speaks the Redis wire protocol, so any
//! `redis-cli` or Redis client library can connect directly.
//!
//! # Security defaults
//!
//! The RESP server binds to `127.0.0.1` by default and accepts unauthenticated
//! commands from loopback. To expose it on the network you MUST pair
//! `--bind` / `--bind-all` with `--requirepass` (or `PYLON_RESP_REQUIREPASS`).
//! The HTTP server listens on localhost unless `PYLON_CACHE_REQUIRE_TOKEN` is
//! set. With a token it listens on every interface, or on `--http-bind`, and
//! clients send `Authorization: Bearer <token>`.
//!
//! # Usage
//!
//! ```text
//! pylon cache [--port 6380] [--http-bind localhost] [--resp-port 6379] [--resp-only]
//!             [--bind 127.0.0.1] [--bind-all] [--requirepass <pw>]
//!             [--max-keys 100000] [--max-history 100]
//! ```

use crate::output::print_error;
use pylon_kernel::ExitCode;
use pylon_runtime::cache_server::{start_cache_server, CacheServerOptions};
use pylon_runtime::listen::ListenScope;

const DEFAULT_PORT: u16 = 6380;
const DEFAULT_RESP_PORT: u16 = 6379;
const DEFAULT_RESP_BIND: &str = "127.0.0.1";
const DEFAULT_MAX_KEYS: usize = 100_000;
const DEFAULT_MAX_HISTORY: usize = 100;

pub fn run(args: &[String], _json_mode: bool) -> ExitCode {
    if args.iter().any(|a| a == "--help") {
        print_usage();
        return ExitCode::Ok;
    }

    let port = parse_flag_u16(args, "--port").unwrap_or(DEFAULT_PORT);
    let max_keys = parse_flag_usize(args, "--max-keys").unwrap_or(DEFAULT_MAX_KEYS);
    let max_history = parse_flag_usize(args, "--max-history").unwrap_or(DEFAULT_MAX_HISTORY);
    let resp_only = args.iter().any(|a| a == "--resp-only");

    // --resp-port enables the RESP server. If --resp-only is set but
    // --resp-port is not explicitly provided, use the default Redis port.
    let resp_port: Option<u16> = if resp_only {
        Some(parse_flag_u16(args, "--resp-port").unwrap_or(DEFAULT_RESP_PORT))
    } else {
        parse_flag_u16(args, "--resp-port")
    };

    // --bind / --bind-all wire to the RESP server. Default is loopback.
    // --bind-all is a convenience for `--bind 0.0.0.0` (dual-stack v6+v4).
    let bind_all = args.iter().any(|a| a == "--bind-all");
    let resp_bind: Option<String> = if bind_all {
        Some("0.0.0.0".into())
    } else {
        parse_flag_string(args, "--bind").or_else(|| Some(DEFAULT_RESP_BIND.into()))
    };

    // --requirepass takes precedence over the env var. The env var lets
    // operators set the password without having it appear in `ps`.
    let resp_requirepass: Option<String> = parse_flag_string(args, "--requirepass")
        .or_else(|| std::env::var("PYLON_RESP_REQUIREPASS").ok())
        .filter(|s| !s.is_empty());

    let http_bind = match parse_flag_string(args, "--http-bind") {
        None => None,
        Some(v) => match ListenScope::parse(&v) {
            Ok(scope) => Some(scope),
            Err(_) => {
                print_error(&format!(
                    "--http-bind {v} is not a listen address. Use localhost, 0.0.0.0, or one IP address."
                ));
                return ExitCode::Usage;
            }
        },
    };
    let options = CacheServerOptions {
        http_bind,
        http_token: std::env::var("PYLON_CACHE_REQUIRE_TOKEN")
            .ok()
            .filter(|s| !s.is_empty()),
        resp_port,
        resp_only,
        resp_bind: resp_bind.clone(),
        resp_requirepass: resp_requirepass.clone(),
        ..CacheServerOptions::new(port, max_keys, max_history)
    };
    let http_host = if resp_only {
        None
    } else {
        match options.http_scope() {
            Ok(scope) => Some(scope.display_host()),
            Err(e) => {
                print_error(&e);
                return ExitCode::Usage;
            }
        }
    };

    eprintln!("Starting standalone cache server...");
    eprintln!("  port:        {port}");
    eprintln!("  max-keys:    {max_keys}");
    eprintln!("  max-history: {max_history}");
    if let Some(rp) = resp_port {
        let bind_display = resp_bind.as_deref().unwrap_or(DEFAULT_RESP_BIND);
        eprintln!("  resp-port:   {rp}");
        eprintln!("  resp-bind:   {bind_display}");
        eprintln!("  resp-only:   {resp_only}");
        eprintln!(
            "  auth:        {}",
            if resp_requirepass.is_some() {
                "requirepass set"
            } else {
                "NONE (loopback only)"
            }
        );
    }
    eprintln!();

    if let Some(host) = http_host {
        eprintln!("  HTTP:  http://{host}:{port}/cache");
    }
    if let Some(rp) = resp_port {
        let bind_display = resp_bind.as_deref().unwrap_or(DEFAULT_RESP_BIND);
        eprintln!("  RESP:  redis-cli -h {bind_display} -p {rp}");
    }
    eprintln!();

    match start_cache_server(options) {
        Ok(()) => ExitCode::Ok,
        Err(e) => {
            print_error(&e);
            ExitCode::Error
        }
    }
}

fn print_usage() {
    println!("pylon cache -- run a standalone cache server");
    println!();
    println!("Usage:");
    println!("  pylon cache [options]");
    println!();
    println!("Options:");
    println!("  --port <port>          HTTP listen port (default: {DEFAULT_PORT})");
    println!("  --http-bind <addr>     HTTP listen address (default: localhost without a token,");
    println!("                         every interface with one)");
    println!("  --resp-port <port>     RESP (Redis protocol) port (default: {DEFAULT_RESP_PORT})");
    println!("  --resp-only            Only start the RESP server, no HTTP");
    println!(
        "  --bind <addr>          RESP bind address (default: {DEFAULT_RESP_BIND}, loopback only)"
    );
    println!("  --bind-all             RESP listens on 0.0.0.0 (dual-stack v6+v4)");
    println!("  --requirepass <pw>     RESP password (also reads PYLON_RESP_REQUIREPASS)");
    println!("  --max-keys <n>         Maximum cached keys (default: {DEFAULT_MAX_KEYS})");
    println!(
        "  --max-history <n>      Max pub/sub history per channel (default: {DEFAULT_MAX_HISTORY})"
    );
    println!("  --help                 Show this message");
    println!();
    println!("Security:");
    println!("  The RESP server binds to {DEFAULT_RESP_BIND} by default. To expose it on the");
    println!("  network you MUST also set --requirepass (or PYLON_RESP_REQUIREPASS).");
    println!("  Without a password, anyone with network reach can run FLUSHALL,");
    println!("  KEYS *, etc., so the server does not start.");
    println!("  The HTTP server listens on localhost until you set");
    println!("  PYLON_CACHE_REQUIRE_TOKEN=<token>. Clients then send");
    println!("  `Authorization: Bearer <token>` on every endpoint (except /health).");
    println!("  It refuses requests that carry an Origin header.");
    println!();
    println!("HTTP endpoints:");
    println!("  POST /cache            Execute a cache command");
    println!("  GET  /cache/:key       Get a key");
    println!("  DELETE /cache/:key     Delete a key");
    println!("  POST /pubsub/publish   Publish a message");
    println!("  GET  /pubsub/channels  List channels");
    println!("  GET  /pubsub/history/* Channel history");
    println!("  GET  /health           Health check (no auth required)");
    println!();
    println!("RESP server (when --resp-port is set):");
    println!("  Compatible with redis-cli and any Redis client library.");
    println!("  Supports: GET, SET, DEL, EXISTS, INCR, DECR, EXPIRE, TTL,");
    println!("            LPUSH, RPUSH, LPOP, RPOP, LRANGE, SADD, SREM,");
    println!("            SMEMBERS, HSET, HGET, HGETALL, ZADD, ZRANGE,");
    println!("            KEYS, DBSIZE, FLUSHALL, INFO, PING, AUTH, and more.");
}

/// Parse a `--flag <value>` pair as u16.
fn parse_flag_u16(args: &[String], flag: &str) -> Option<u16> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

/// Parse a `--flag <value>` pair as usize.
fn parse_flag_usize(args: &[String], flag: &str) -> Option<usize> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

/// Parse a `--flag <value>` pair as a borrowed string.
fn parse_flag_string(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}
