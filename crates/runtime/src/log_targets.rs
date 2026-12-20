//! Tracing targets for log lines that `pylon dev` hides by default.
//!
//! A production server logs them at `info`. `pylon dev` sets its default
//! filter to `warn` for these targets, so a developer sees requests, reloads,
//! warnings and errors. `RUST_LOG` brings them back, for example
//! `RUST_LOG=info`.
//!
//! The targets sit under `pylon_runtime::`, so a filter on the crate
//! (`RUST_LOG=warn,pylon_runtime=info`) applies to them as it does to the
//! crate's other lines.

/// Startup detail: listeners, pools, stores, warm-up timings.
pub const STARTUP: &str = "pylon_runtime::startup";

/// The line logged when a request arrives. The line logged when it
/// completes has the method, path, status and time.
pub const REQUEST_START: &str = "pylon_runtime::request_start";

/// The per-render SSR cache verdict, for a page that did not opt into
/// caching. A page that opted in logs its verdict at the normal target.
pub const SSR_UNCACHED: &str = "pylon_runtime::ssr_uncached";
