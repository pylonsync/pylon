//! On-disk ISR cache for proven-anonymous SSR pages (#277 Stage 2).
//!
//! A render that proved itself anonymous-safe + opted into caching (#277
//! Stage 1, the `x-pylon-cacheable` proof) is teed to
//! `.pylon/.cache/ssr/<build>/<key>.html` + `<key>.meta`. A cookie-anonymous
//! request then serves it straight off disk — no Bun round trip — when fresh;
//! a stale or missing entry re-renders live (which rewrites the entry), and the
//! `stale-while-revalidate` Cache-Control from Stage 1 lets CloudFlare absorb
//! the tail at the edge.
//!
//! Keyed by `<build>/SHA-256(route_path, pathname, allowlisted search params)`.
//! The build dir is `PYLON_ARTIFACT_ID` (cloud) or `"dev"`, plus a hash of the
//! runtime version and the platform's page injections — a new deploy, runtime
//! or injection setting is a new namespace, so none can serve HTML rendered
//! before it, and stale namespaces are wiped at boot.
//!
//! SAFETY: only the host writes here, and only when the render emitted the
//! Stage-1 anonymity proof AND the request carried no resolving session cookie
//! AND no Set-Cookie was emitted — so a personalized/authed response can never
//! be stored or replayed.

use hashlink::LinkedHashMap;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Per-deploy namespace: the artifact id on cloud (`"dev"` otherwise), then
/// a short hash of what else goes into every page's HTML without being part
/// of the app: the runtime version and the platform's `</body>` injections
/// (`PYLON_CLOUD_BADGE`, `PYLON_CLOUD_REVIEW`, see `buildCloudBodyChunk`).
/// A runtime swap or a change to one of those settings keeps the artifact id,
/// so without the hash the cache would keep serving pages rendered before it.
/// A dev restart with the same settings keeps the namespace; entries TTL out.
fn build_namespace() -> String {
    let build = std::env::var("PYLON_ARTIFACT_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dev".to_string());
    let mut h = Sha256::new();
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    for key in ["PYLON_CLOUD_BADGE", "PYLON_CLOUD_REVIEW"] {
        h.update([0]);
        h.update(std::env::var(key).unwrap_or_default().as_bytes());
    }
    let digest = format!("{:x}", h.finalize());
    format!("{build}-{}", &digest[..12])
}

/// Root holding all build namespaces: `.pylon/.cache/ssr` under cwd (cwd is the
/// artifact root on cloud). `PYLON_SSR_CACHE_ROOT` overrides it — useful to
/// pin the cache to a specific volume path, and used by tests to avoid touching
/// the process cwd.
fn cache_base() -> PathBuf {
    if let Some(root) = std::env::var_os("PYLON_SSR_CACHE_ROOT").filter(|s| !s.is_empty()) {
        return PathBuf::from(root);
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".pylon")
        .join(".cache")
        .join("ssr")
}

/// `<base>/<build>` — the current deploy's namespace dir.
fn cache_dir() -> PathBuf {
    cache_base().join(build_namespace())
}

/// Canonicalize a pathname to the SAME form the route matcher keys on — collapse
/// empty/duplicate segments and any trailing slash (`.split('/').filter(!empty)`
/// then rejoin). Equivalent spellings (`/blog`, `//blog`, `/blog/`, `///blog//`)
/// then share ONE cache entry instead of minting a distinct key each — which an
/// attacker could spray to amplify live renders and evict the hot working set.
/// Not case-folded or percent-decoded (the router is case- and encoding-exact),
/// so `/Blog` and `/blog%2Fx` stay distinct, matching what actually renders.
pub fn normalize_pathname(pathname: &str) -> String {
    let segs: Vec<&str> = pathname.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return "/".to_string();
    }
    format!("/{}", segs.join("/"))
}

/// SHA-256 hex of (route_path, normalized pathname, sorted allowlisted params).
/// The build namespace lives in the dir, not the key.
pub fn cache_key(route_path: &str, pathname: &str, vary: &[(String, String)]) -> String {
    let mut h = Sha256::new();
    h.update(route_path.as_bytes());
    h.update([0]);
    h.update(normalize_pathname(pathname).as_bytes());
    let mut sorted: Vec<&(String, String)> = vary.iter().collect();
    sorted.sort();
    for (k, v) in sorted {
        h.update([0]);
        h.update(k.as_bytes());
        h.update(b"=");
        h.update(v.as_bytes());
    }
    format!("{:x}", h.finalize())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Meta {
    status: u16,
    revalidate_secs: u64,
    rendered_at: u64, // unix seconds
    headers: Vec<(String, String)>,
}

/// A cache entry read off disk.
pub struct CacheEntry {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// True when within the revalidate window.
    pub fresh: bool,
    /// Seconds since the page was rendered.
    pub age_secs: u64,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---- In-memory layer over the on-disk cache (hot-path latency) ----
//
// A cache HIT otherwise costs two `fs::read`s (`.html` + `.meta`) plus a JSON
// parse PER request. At the SSR cache's measured hit throughput (~23k rps on
// the Rust-only path) that syscall + parse tax is the dominant cost. This
// RwLock-fronted map sits in front of disk: a hit takes the READ lock and
// clones an `Arc<MemEntry>` (concurrent, no syscall) — only a miss-populate or
// an eviction takes the write lock. Entries are immutable per build + TTL'd, so
// there's deliberately NO recency-update on read (which would force a write and
// defeat the RwLock); eviction is oldest-inserted (FIFO) once over the byte
// budget. Freshness is recomputed per get from the stored `rendered_at`, so a
// stale entry is still surfaced (stale-on-error relies on that).
//
// Coherence: every write goes through `put()` (disk + mem together) and the
// build namespace is fixed for the process, so the key space is unambiguous and
// a new deploy is a new process with an empty map. Bounded by
// `PYLON_SSR_MEMCACHE_BYTES` (default 32 MiB; `0` disables → pure disk).
struct MemEntry {
    status: u16,
    headers: Vec<(String, String)>,
    body: Arc<Vec<u8>>,
    rendered_at: u64,
    revalidate_secs: u64,
}

struct MemInner {
    map: LinkedHashMap<String, Arc<MemEntry>>,
    bytes: usize,
}

struct MemCache {
    inner: RwLock<MemInner>,
    budget_bytes: usize,
}

impl MemCache {
    fn get(&self, key: &str) -> Option<Arc<MemEntry>> {
        self.inner.read().unwrap().map.get(key).cloned()
    }

    fn put(
        &self,
        key: &str,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
        rendered_at: u64,
        revalidate_secs: u64,
    ) {
        // Never let one oversized page evict the whole working set — it serves
        // from disk instead.
        if body.len() > self.budget_bytes {
            return;
        }
        // Copy the response before taking the write lock so readers can proceed.
        let entry = Arc::new(MemEntry {
            status,
            headers: headers.to_vec(),
            body: Arc::new(body.to_vec()),
            rendered_at,
            revalidate_secs,
        });
        let mut g = self.inner.write().unwrap();
        if let Some(old) = g.map.insert(key.to_string(), entry) {
            g.bytes = g.bytes.saturating_sub(old.body.len());
        }
        g.bytes += body.len();
        // Replacing a key moves it to the back. Reads leave its position intact.
        while g.bytes > self.budget_bytes {
            match g.map.pop_front() {
                Some((_, v)) => g.bytes = g.bytes.saturating_sub(v.body.len()),
                None => break,
            }
        }
    }

    /// [`MemCache::put`] for an entry read from disk, unless an entry left
    /// the disk after `generation` was read (see [`removals`]). The check is
    /// made under the write lock, so a removal counted later takes its memory
    /// entry out after this insert.
    #[allow(clippy::too_many_arguments)]
    fn promote(
        &self,
        key: &str,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
        rendered_at: u64,
        revalidate_secs: u64,
        generation: u64,
    ) {
        if body.len() > self.budget_bytes {
            return;
        }
        let entry = Arc::new(MemEntry {
            status,
            headers: headers.to_vec(),
            body: Arc::new(body.to_vec()),
            rendered_at,
            revalidate_secs,
        });
        let mut g = self.inner.write().unwrap();
        if removals().load(std::sync::atomic::Ordering::Acquire) != generation {
            return;
        }
        if let Some(old) = g.map.insert(key.to_string(), entry) {
            g.bytes = g.bytes.saturating_sub(old.body.len());
        }
        g.bytes += body.len();
        while g.bytes > self.budget_bytes {
            match g.map.pop_front() {
                Some((_, v)) => g.bytes = g.bytes.saturating_sub(v.body.len()),
                None => break,
            }
        }
    }

    fn remove(&self, key: &str) {
        let mut g = self.inner.write().unwrap();
        if let Some(old) = g.map.remove(key) {
            g.bytes = g.bytes.saturating_sub(old.body.len());
        }
    }

    fn clear(&self) {
        let mut g = self.inner.write().unwrap();
        g.map.clear();
        g.bytes = 0;
    }
}

/// What the page cache did since the process started. Each count is one
/// relaxed atomic add on a path that already reads or writes the cache.
pub mod stats {
    use std::sync::atomic::{AtomicU64, Ordering};

    static FRESH_HITS: AtomicU64 = AtomicU64::new(0);
    static STALE_SERVES: AtomicU64 = AtomicU64::new(0);
    static STALE_ON_ERROR: AtomicU64 = AtomicU64::new(0);
    static NO_PAGE: AtomicU64 = AtomicU64::new(0);
    static STORES: AtomicU64 = AtomicU64::new(0);

    /// A fresh stored page answered the request.
    pub fn fresh_hit() {
        FRESH_HITS.fetch_add(1, Ordering::Relaxed);
    }
    /// A stored page past its window answered, and a new render started.
    pub fn stale_serve() {
        STALE_SERVES.fetch_add(1, Ordering::Relaxed);
    }
    /// A render failed and a stored page answered in its place.
    pub fn stale_on_error() {
        STALE_ON_ERROR.fetch_add(1, Ordering::Relaxed);
    }
    /// A request that could read the cache found no page it could serve, so
    /// the page rendered.
    pub fn no_page() {
        NO_PAGE.fetch_add(1, Ordering::Relaxed);
    }
    pub(super) fn store() {
        STORES.fetch_add(1, Ordering::Relaxed);
    }

    pub fn json() -> serde_json::Value {
        let (entries, bytes, budget) = super::mem_cache()
            .map(|m| {
                let g = m.inner.read().unwrap();
                (g.map.len(), g.bytes, m.budget_bytes)
            })
            .unwrap_or((0, 0, 0));
        serde_json::json!({
            "fresh_hits": FRESH_HITS.load(Ordering::Relaxed),
            "stale_serves": STALE_SERVES.load(Ordering::Relaxed),
            "stale_on_error": STALE_ON_ERROR.load(Ordering::Relaxed),
            "no_page": NO_PAGE.load(Ordering::Relaxed),
            "stores": STORES.load(Ordering::Relaxed),
            "removals": super::removals().load(Ordering::Relaxed),
            "memory_entries": entries,
            "memory_bytes": bytes,
            "memory_budget_bytes": budget,
        })
    }
}

/// Count of entries removed from disk. A read that loads an entry from disk
/// notes the count first and copies the entry into memory only if the count
/// is unchanged, so it cannot put back a page that was removed while it read.
fn removals() -> &'static std::sync::atomic::AtomicU64 {
    static REMOVALS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    &REMOVALS
}

fn mem_cache() -> Option<&'static MemCache> {
    static MEM: std::sync::OnceLock<Option<MemCache>> = std::sync::OnceLock::new();
    MEM.get_or_init(|| {
        let budget = std::env::var("PYLON_SSR_MEMCACHE_BYTES")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(32 * 1024 * 1024);
        if budget == 0 {
            return None;
        }
        Some(MemCache {
            inner: RwLock::new(MemInner {
                map: LinkedHashMap::new(),
                bytes: 0,
            }),
            budget_bytes: budget,
        })
    })
    .as_ref()
}

/// Look up a cached render. Returns None on any miss / read error (the caller
/// then renders live — a corrupt or partial entry must never 500 the page).
/// Consults the in-memory layer first (no syscall); a disk hit is promoted into
/// it so the next request skips disk too (warm-after-restart).
pub fn get(route_path: &str, pathname: &str, vary: &[(String, String)]) -> Option<CacheEntry> {
    let key = cache_key(route_path, pathname, vary);
    if let Some(mem) = mem_cache() {
        if let Some(e) = mem.get(&key) {
            let age = now_secs().saturating_sub(e.rendered_at);
            return Some(CacheEntry {
                status: e.status,
                headers: e.headers.clone(),
                body: (*e.body).clone(),
                fresh: age < e.revalidate_secs,
                age_secs: age,
            });
        }
    }
    let generation = removals().load(std::sync::atomic::Ordering::Acquire);
    let dir = cache_dir();
    let body = std::fs::read(dir.join(format!("{key}.html"))).ok()?;
    let meta_raw = std::fs::read(dir.join(format!("{key}.meta"))).ok()?;
    let meta: Meta = serde_json::from_slice(&meta_raw).ok()?;
    let rendered_at = meta.rendered_at;
    let revalidate_secs = meta.revalidate_secs;
    let status = meta.status;
    let headers = meta.headers;
    if let Some(mem) = mem_cache() {
        mem.promote(
            &key,
            status,
            &headers,
            &body,
            rendered_at,
            revalidate_secs,
            generation,
        );
    }
    let age = now_secs().saturating_sub(rendered_at);
    Some(CacheEntry {
        status,
        headers,
        body,
        fresh: age < revalidate_secs,
        age_secs: age,
    })
}

/// Remove a stored render, from memory and from disk. For a page that a new
/// render showed is gone or no longer cacheable. Removing an entry that does
/// not exist does nothing, and so does a render that started before the one
/// that last stored or removed the entry.
pub fn remove(start: &RenderStart, route_path: &str, pathname: &str, vary: &[(String, String)]) {
    let key = cache_key(route_path, pathname, vary);
    let Some(_claim) = claim_write(&key, start) else {
        return;
    };
    let dir = cache_dir();
    // Most pages have no entry (every render of a page that is not cached
    // asks). Those return here and do not disturb reads in progress.
    let in_memory = mem_cache().is_some_and(|mem| mem.get(&key).is_some());
    if !in_memory && !dir.join(format!("{key}.meta")).exists() {
        return;
    }
    // The meta file first: a read needs both files, so it misses from here on.
    let _ = std::fs::remove_file(dir.join(format!("{key}.meta")));
    let _ = std::fs::remove_file(dir.join(format!("{key}.html")));
    // Counted after the files are gone and before the memory entry goes. A
    // read that loaded the files noted the count before this, so its copy
    // into memory either is refused or lands before the removal below.
    removals().fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    if let Some(mem) = mem_cache() {
        mem.remove(&key);
    }
}

/// Write a render to the cache (atomic: tmp + rename, so a reader never sees a
/// half-written file). `headers` are the FINAL response headers minus the
/// internal proof. Best-effort — a write failure is logged + ignored (the page
/// already streamed to the client).
///
/// The entry's age counts from the start of the render, when its data was
/// read: a visitor can take a long time to read the response before this
/// runs. A render that started before the one that last stored or removed the
/// entry changes nothing.
#[allow(clippy::too_many_arguments)]
pub fn put(
    start: &RenderStart,
    route_path: &str,
    pathname: &str,
    vary: &[(String, String)],
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    revalidate_secs: u64,
) {
    let key = cache_key(route_path, pathname, vary);
    let Some(_claim) = claim_write(&key, start) else {
        return;
    };
    let rendered_at = start.at;
    // Populate the in-memory layer too — the just-rendered page is hot, so the
    // first cookie-anonymous reader after this serves from RAM, not disk.
    if let Some(mem) = mem_cache() {
        mem.put(&key, status, headers, body, rendered_at, revalidate_secs);
    }
    let dir = cache_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let meta = Meta {
        status,
        revalidate_secs,
        rendered_at,
        headers: headers.to_vec(),
    };
    let meta_json = match serde_json::to_vec(&meta) {
        Ok(j) => j,
        Err(_) => return,
    };
    // Write body then meta, each atomically; meta last so a reader that sees
    // the meta is guaranteed the body is fully present.
    if atomic_write(&dir.join(format!("{key}.html")), body).is_err() {
        return;
    }
    if atomic_write(&dir.join(format!("{key}.meta")), &meta_json).is_ok() {
        stats::store();
    }
    // Keep the on-disk namespace bounded (throttled readdir-based eviction) so
    // path enumeration can't fill the disk.
    maybe_sweep_disk(&dir);
}

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!(
        "tmp.{}",
        // A per-write suffix so concurrent writers don't clobber each other's
        // tmp file. now-nanos is monotonic enough here (collisions just retry).
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// On-disk namespace bounds: `(max_entries, max_bytes)`. Without these, a
/// cacheable dynamic/catch-all route lets a client enumerate distinct paths and
/// write one `.html`+`.meta` pair each, forever — filling the disk and wedging
/// the machine (`wipe_stale_namespaces` only reclaims OTHER deploys). The
/// in-memory layer is already bounded; this mirrors that to disk. A bound of
/// `0` disables it. Read once.
fn disk_cache_limits() -> (usize, u64) {
    static LIMITS: std::sync::OnceLock<(usize, u64)> = std::sync::OnceLock::new();
    *LIMITS.get_or_init(|| {
        let entries = std::env::var("PYLON_SSR_DISK_CACHE_MAX_ENTRIES")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(4096);
        let bytes = std::env::var("PYLON_SSR_DISK_CACHE_MAX_BYTES")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(512 * 1024 * 1024);
        (entries, bytes)
    })
}

/// Run the disk sweep on roughly 1 write in `DISK_SWEEP_INTERVAL`. The sweep
/// does a readdir + stat, so amortize it rather than paying per write; between
/// sweeps the namespace can overshoot the cap by at most this many entries —
/// a bounded, negligible excess relative to the cap.
const DISK_SWEEP_INTERVAL: u64 = 64;

fn maybe_sweep_disk(dir: &Path) {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // n == 0 (first write) sweeps too, so the bound holds from the start.
    if n % DISK_SWEEP_INTERVAL != 0 {
        return;
    }
    let (max_entries, max_bytes) = disk_cache_limits();
    if max_entries == 0 && max_bytes == 0 {
        return; // both bounds disabled
    }
    sweep_disk_cache(dir, max_entries, max_bytes);
}

/// Evict oldest-by-mtime `.html`/`.meta` pairs until the namespace is within
/// BOTH `max_entries` and `max_bytes` (`0` = that bound disabled). Best-effort:
/// the cache is a perf layer, so any error just leaves the entry in place. A
/// concurrently-read victim degrades to a live re-render (get() returns None on
/// a missing `.meta`), never a 500.
fn sweep_disk_cache(dir: &Path, max_entries: usize, max_bytes: u64) {
    struct Entry {
        html: PathBuf,
        meta: PathBuf,
        mtime: SystemTime,
        bytes: u64,
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return,
    };
    // Orphaned `<key>.tmp.<nanos>` files are reclaimed if older than this — a
    // writer that crashed between File::create and rename leaks one, and it's
    // outside the `.html`/`.meta` byte accounting below so the size caps never
    // see it (a slow disk leak across crashes). The age floor keeps a
    // concurrent in-flight write (its tmp is seconds old) safe.
    const TMP_ORPHAN_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(300);
    let mut entries: Vec<Entry> = Vec::new();
    let mut total_bytes: u64 = 0;
    for ent in rd.flatten() {
        let path = ent.path();
        // Reclaim stale in-flight tmp files (named `<key>.tmp.<nanos>`, so the
        // final extension is the nanos, not "tmp" — match on the name).
        if ent.file_name().to_string_lossy().contains(".tmp.") {
            let stale = ent
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mt| SystemTime::now().duration_since(mt).ok())
                .map(|age| age >= TMP_ORPHAN_MAX_AGE)
                .unwrap_or(false);
            if stale {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        // One record per completed `.html`; `.meta` is counted with its pair.
        if path.extension().and_then(|e| e.to_str()) != Some("html") {
            continue;
        }
        let md = match ent.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let meta_path = path.with_extension("meta");
        let meta_bytes = std::fs::metadata(&meta_path).map(|m| m.len()).unwrap_or(0);
        let bytes = md.len() + meta_bytes;
        total_bytes += bytes;
        entries.push(Entry {
            html: path,
            meta: meta_path,
            mtime: md.modified().unwrap_or(UNIX_EPOCH),
            bytes,
        });
    }
    let over = (max_entries != 0 && entries.len() > max_entries)
        || (max_bytes != 0 && total_bytes > max_bytes);
    if !over {
        return;
    }
    entries.sort_by_key(|e| e.mtime); // oldest first
    let mut count = entries.len();
    for e in &entries {
        let within = (max_entries == 0 || count <= max_entries)
            && (max_bytes == 0 || total_bytes <= max_bytes);
        if within {
            break;
        }
        let _ = std::fs::remove_file(&e.html);
        let _ = std::fs::remove_file(&e.meta);
        count -= 1;
        total_bytes = total_bytes.saturating_sub(e.bytes);
    }
}

/// At boot, remove cache namespaces from previous deploys so old HTML can't be
/// served and the disk doesn't grow unbounded across deploys. Keeps only the
/// current build's dir. No-op when there's no cache yet.
pub fn wipe_stale_namespaces() {
    // Drop any in-memory entries too (defensive — at boot the map is empty, but
    // this keeps mem and disk in lockstep if ever called mid-process).
    if let Some(mem) = mem_cache() {
        mem.clear();
    }
    let root = cache_base();
    let current = build_namespace();
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy() != current {
            // Not the current deploy's namespace — drop it.
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// When a render started, for [`put`] and [`remove`]. Keep it until the
/// render's result is stored or dropped.
pub struct RenderStart {
    /// Unix seconds.
    at: u64,
    /// Place in the order of all render starts of this process.
    order: u64,
}

impl RenderStart {
    pub fn now() -> Self {
        let mut writes = writes().0.lock().unwrap();
        writes.last_order += 1;
        let order = writes.last_order;
        writes.in_flight.insert(order);
        Self {
            at: now_secs(),
            order,
        }
    }
}

impl Drop for RenderStart {
    fn drop(&mut self) {
        let mut writes = writes().0.lock().unwrap();
        writes.in_flight.remove(&self.order);
        // A key is remembered while a render that is older than its last write
        // can still finish.
        let oldest = writes.in_flight.first().copied().unwrap_or(u64::MAX);
        writes.keys.retain(|_, key| key.busy || key.newest > oldest);
    }
}

/// Which render wrote each entry last, so that renders that finish out of
/// order leave the newest result.
#[derive(Default)]
struct Writes {
    last_order: u64,
    in_flight: std::collections::BTreeSet<u64>,
    keys: std::collections::HashMap<String, KeyWrites>,
}

#[derive(Default)]
struct KeyWrites {
    /// The newest render that wrote the entry or waits to write it.
    newest: u64,
    /// A write is in progress.
    busy: bool,
}

fn writes() -> &'static (Mutex<Writes>, std::sync::Condvar) {
    static W: std::sync::OnceLock<(Mutex<Writes>, std::sync::Condvar)> = std::sync::OnceLock::new();
    W.get_or_init(Default::default)
}

/// Claim the entry `key` for the render `start`. Waits for a write in
/// progress. `None` when a newer render wrote the entry or is about to.
fn claim_write(key: &str, start: &RenderStart) -> Option<WriteClaim> {
    let (lock, released) = writes();
    let mut writes = lock.lock().unwrap();
    loop {
        let state = writes.keys.entry(key.to_string()).or_default();
        if start.order < state.newest {
            return None;
        }
        state.newest = start.order;
        if !state.busy {
            state.busy = true;
            return Some(WriteClaim {
                key: key.to_string(),
            });
        }
        writes = released.wait(writes).unwrap();
    }
}

/// Releases the entry on drop.
struct WriteClaim {
    key: String,
}

impl Drop for WriteClaim {
    fn drop(&mut self) {
        let (lock, released) = writes();
        if let Some(state) = lock.lock().unwrap().keys.get_mut(&self.key) {
            state.busy = false;
        }
        released.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The fs tests mutate process-global env (PYLON_SSR_CACHE_ROOT /
    // PYLON_ARTIFACT_ID); serialize them so cargo's parallel runner can't have
    // one clobber the other's namespace mid-test.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn fresh_mem(budget: usize) -> MemCache {
        MemCache {
            inner: RwLock::new(MemInner {
                map: LinkedHashMap::new(),
                bytes: 0,
            }),
            budget_bytes: budget,
        }
    }

    /// Run with `cargo test -p pylon-runtime --lib bench_mem_eviction -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_mem_eviction() {
        let mut samples = Vec::new();
        for _ in 0..9 {
            let m = fresh_mem(2048 * 128);
            for id in 0..2048 {
                m.put(&id.to_string(), 200, &[], &[0; 128], 1, 600);
            }
            let body = vec![1; 1024 * 128];
            let start = std::time::Instant::now();
            m.put("large", 200, &[], &body, 1, 600);
            samples.push(start.elapsed());
            assert!(m.get("0").is_none());
            assert!(m.get("1024").is_some());
            assert_eq!(m.inner.read().unwrap().bytes, 2048 * 128);
        }
        samples.sort_unstable();
        eprintln!("evict 1024 of 2048 SSR entries: {:?} median", samples[4]);
    }

    #[test]
    fn mem_layer_serves_recomputes_freshness_and_evicts_oldest() {
        let m = fresh_mem(1024);
        let h = vec![("content-type".to_string(), "text/html".to_string())];

        // Put a FRESH entry (large TTL) — get returns it, fresh, byte-identical.
        m.put("a", 200, &h, b"AAAA", now_secs(), 600);
        let e = m.get("a").expect("hit");
        assert_eq!(e.status, 200);
        assert_eq!(&*e.body, b"AAAA");

        // Freshness is recomputed PER get from rendered_at, so a TTL-0 entry
        // reads back STALE (stale-on-error depends on this) — but is still
        // present, not evicted.
        m.put("b", 200, &h, b"BB", now_secs(), 0);
        let b = m.get("b").expect("stale entry still cached");
        assert!(now_secs().saturating_sub(b.rendered_at) >= b.revalidate_secs);

        // A body larger than the whole budget is NOT cached (it would evict the
        // working set) — it serves from disk instead.
        m.put("huge", 200, &h, &vec![0u8; 2048], now_secs(), 600);
        assert!(m.get("huge").is_none());

        // Byte-budget eviction is oldest-inserted (FIFO): fill past 1024 with
        // 300-byte bodies; the earliest keys are evicted first.
        let m2 = fresh_mem(1024);
        for i in 0..5 {
            m2.put(&format!("k{i}"), 200, &h, &vec![b'x'; 300], now_secs(), 600);
        }
        // 5 * 300 = 1500 > 1024 → at most 3 survive (3*300=900 ≤ 1024).
        let survivors = (0..5)
            .filter(|i| m2.get(&format!("k{i}")).is_some())
            .count();
        assert!(survivors <= 3, "budget enforced (survivors={survivors})");
        assert!(m2.get("k4").is_some(), "newest survives");
        assert!(m2.get("k0").is_none(), "oldest evicted first");
    }

    #[test]
    fn memory_reads_preserve_fifo_and_replacements_update_order_and_bytes() {
        let m = fresh_mem(12);
        m.put("a", 200, &[], b"aaaa", 1, 600);
        m.put("b", 200, &[], b"bbbb", 1, 600);
        m.put("c", 200, &[], b"cccc", 1, 600);
        let a = m.get("a").unwrap();
        m.put("d", 200, &[], b"dddd", 1, 600);
        assert!(m.get("a").is_none(), "reads do not change FIFO order");
        assert_eq!(&*a.body, b"aaaa", "in-flight readers retain their response");
        m.put("b", 201, &[], b"BB", 2, 300);
        assert_eq!(m.inner.read().unwrap().bytes, 10);
        m.put("large", 200, &[], b"12345678", 2, 600);
        assert!(m.get("c").is_none());
        assert!(m.get("d").is_none());
        let b = m.get("b").unwrap();
        assert_eq!((b.status, b.rendered_at, b.revalidate_secs), (201, 2, 300));
        assert_eq!(&*b.body, b"BB");
        assert_eq!(m.inner.read().unwrap().bytes, 10);
        m.clear();
        assert!(m.inner.read().unwrap().map.is_empty());
        assert_eq!(m.inner.read().unwrap().bytes, 0);
    }

    #[test]
    fn key_is_deterministic_and_param_order_independent() {
        let a = cache_key(
            "/docs/:slug",
            "/docs/intro",
            &[("tab".into(), "x".into()), ("page".into(), "2".into())],
        );
        // Same params in a different order → same key (sorted).
        let b = cache_key(
            "/docs/:slug",
            "/docs/intro",
            &[("page".into(), "2".into()), ("tab".into(), "x".into())],
        );
        assert_eq!(a, b);
        // Different pathname → different key.
        let c = cache_key("/docs/:slug", "/docs/other", &[]);
        assert_ne!(a, c);
        // 64 hex chars (sha-256).
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|x| x.is_ascii_hexdigit()));
    }

    #[test]
    fn a_read_that_raced_a_removal_does_not_put_the_page_back() {
        let mem = fresh_mem(1024);
        let headers = vec![("content-type".to_string(), "text/html".to_string())];
        // The read noted the count, then an entry left the disk.
        let noted = removals().load(std::sync::atomic::Ordering::Acquire);
        removals().fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        mem.promote("raced", 200, &headers, b"old", 0, 60, noted);
        assert!(mem.get("raced").is_none());
        // With no removal in between, the entry is copied into memory.
        let noted = removals().load(std::sync::atomic::Ordering::Acquire);
        mem.promote("quiet", 200, &headers, b"page", 0, 60, noted);
        assert!(mem.get("quiet").is_some());
    }

    #[test]
    fn a_render_that_finishes_late_does_not_replace_a_newer_result() {
        let _env = ENV_LOCK.lock().unwrap();
        let tmp = unique_tmp("late");
        std::env::set_var("PYLON_SSR_CACHE_ROOT", &tmp);
        std::env::set_var("PYLON_ARTIFACT_ID", "late-test");
        let page = "/__late__";
        let store =
            |start: &RenderStart, body: &[u8]| put(start, page, page, &[], 200, &[], body, 60);
        let stored = || get(page, page, &[]).map(|e| e.body);

        let slow = RenderStart::now();
        let quick = RenderStart::now();
        store(&quick, b"new");
        drop(quick);
        store(&slow, b"old");
        assert_eq!(stored().unwrap(), b"new");
        remove(&slow, page, page, &[]);
        assert_eq!(stored().unwrap(), b"new", "nor does it remove the entry");

        // The page went away while the slow render was read.
        remove(&RenderStart::now(), page, page, &[]);
        store(&slow, b"old");
        assert!(stored().is_none());
        // Memory and disk agree.
        assert!(!cache_dir()
            .join(format!("{}.meta", cache_key(page, page, &[])))
            .exists());

        // The age counts from the start of the render.
        let mut early = RenderStart::now();
        early.at -= 30;
        store(&early, b"early");
        assert!(get(page, page, &[]).unwrap().age_secs >= 30);
        drop((slow, early));
        let key = cache_key(page, page, &[]);
        assert!(
            !writes().0.lock().unwrap().keys.contains_key(&key),
            "a key is forgotten when no older render is left"
        );

        std::env::remove_var("PYLON_SSR_CACHE_ROOT");
        std::env::remove_var("PYLON_ARTIFACT_ID");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_drops_the_entry_from_memory_and_disk() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("PYLON_SSR_CACHE_ROOT", tmp.path());
        std::env::remove_var("PYLON_ARTIFACT_ID");

        // A read loads an entry from disk, the entry is removed, and then
        // the read copies what it loaded into memory. The copy is refused,
        // whether the read began before the removal or while it ran: the
        // count moves only once the files are gone.
        {
            let headers = vec![("content-type".to_string(), "text/html".to_string())];
            put(
                &RenderStart::now(),
                "/__rm_race__",
                "/__rm_race__",
                &[],
                200,
                &headers,
                b"<html>old</html>",
                60,
            );
            let noted = removals().load(std::sync::atomic::Ordering::Acquire);
            remove(&RenderStart::now(), "/__rm_race__", "/__rm_race__", &[]);
            assert_ne!(removals().load(std::sync::atomic::Ordering::Acquire), noted);
            if let Some(mem) = mem_cache() {
                let key = cache_key("/__rm_race__", "/__rm_race__", &[]);
                mem.promote(&key, 200, &headers, b"<html>old</html>", 0, 60, noted);
            }
            assert!(get("/__rm_race__", "/__rm_race__", &[]).is_none());
            // A removal of a page with no entry does not move the count.
            let quiet = removals().load(std::sync::atomic::Ordering::Acquire);
            remove(&RenderStart::now(), "/__rm_never__", "/__rm_never__", &[]);
            assert_eq!(removals().load(std::sync::atomic::Ordering::Acquire), quiet);
        }
        let headers = vec![("content-type".to_string(), "text/html".to_string())];
        let vary = [("host".to_string(), "a.test".to_string())];
        put(
            &RenderStart::now(),
            "/__rm__",
            "/__rm__",
            &vary,
            200,
            &headers,
            b"<html>gone</html>",
            60,
        );
        put(
            &RenderStart::now(),
            "/__rm_keep__",
            "/__rm_keep__",
            &vary,
            200,
            &headers,
            b"<html>kept</html>",
            60,
        );
        assert!(get("/__rm__", "/__rm__", &vary).is_some());

        remove(&RenderStart::now(), "/__rm__", "/__rm__", &vary);
        assert!(get("/__rm__", "/__rm__", &vary).is_none());
        // Not served again from disk either, once memory is empty.
        if let Some(mem) = mem_cache() {
            mem.clear();
        }
        assert!(get("/__rm__", "/__rm__", &vary).is_none());
        assert!(get("/__rm_keep__", "/__rm_keep__", &vary).is_some());
        // Removing what is not there is fine.
        remove(&RenderStart::now(), "/__rm__", "/__rm__", &vary);
        std::env::remove_var("PYLON_SSR_CACHE_ROOT");
    }

    #[test]
    fn put_then_get_roundtrips_and_ttl_marks_stale() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Point the cache at a temp dir via the env override so the test never
        // mutates the process cwd (which would race parallel tests). The lock +
        // a fixed-name dir (removed at the end) keep this hermetic.
        let dir = std::env::temp_dir().join("pylon-ssr-cache-rt");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("PYLON_SSR_CACHE_ROOT", &dir);
        std::env::remove_var("PYLON_ARTIFACT_ID");

        let headers = vec![("content-type".to_string(), "text/html".to_string())];
        put(
            &RenderStart::now(),
            "/p",
            "/p",
            &[],
            200,
            &headers,
            b"<html>hi</html>",
            60,
        );
        let e = get("/p", "/p", &[]).expect("hit");
        assert_eq!(e.status, 200);
        assert_eq!(e.body, b"<html>hi</html>");
        assert!(e.fresh);
        assert_eq!(e.headers, headers);

        // A zero-TTL entry is immediately stale.
        put(&RenderStart::now(), "/q", "/q", &[], 200, &headers, b"x", 0);
        assert!(!get("/q", "/q", &[]).unwrap().fresh);

        // Miss for an unknown path.
        assert!(get("/nope", "/nope", &[]).is_none());

        std::env::remove_var("PYLON_SSR_CACHE_ROOT");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wipe_drops_prior_build_namespaces_only() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("pylon-ssr-cache-wipe");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("PYLON_SSR_CACHE_ROOT", &dir);
        std::env::set_var("PYLON_ARTIFACT_ID", "build-A");

        let headers = vec![("content-type".to_string(), "text/html".to_string())];
        put(
            &RenderStart::now(),
            "/p",
            "/p",
            &[],
            200,
            &headers,
            b"A",
            60,
        );
        assert!(get("/p", "/p", &[]).is_some());

        let ns_a = build_namespace();
        assert!(ns_a.starts_with("build-A-"));

        // A "new deploy" — bump the namespace, then wipe. The old build's dir
        // is removed; the current build's lookups simply miss (cold), and a
        // stray namespace from a third build is also dropped.
        std::fs::create_dir_all(dir.join("build-OLD")).unwrap();
        std::env::set_var("PYLON_ARTIFACT_ID", "build-B");
        wipe_stale_namespaces();
        assert!(!dir.join(&ns_a).exists(), "prior build dir wiped");
        assert!(!dir.join("build-OLD").exists(), "stray build dir wiped");
        // build-B is the current namespace; it's preserved (even if empty).
        put(
            &RenderStart::now(),
            "/p",
            "/p",
            &[],
            200,
            &headers,
            b"B",
            60,
        );
        assert_eq!(get("/p", "/p", &[]).unwrap().body, b"B");
        let ns_b = build_namespace();
        assert!(dir.join(&ns_b).exists(), "current build dir kept");

        // Same artifact, review notes turned on: a new namespace, so pages
        // rendered without the review loader are not served again.
        std::env::set_var(
            "PYLON_CLOUD_REVIEW",
            "https://board.example/api/fn/submitReviewNotes",
        );
        let ns_review = build_namespace();
        assert_ne!(ns_review, ns_b);
        wipe_stale_namespaces();
        assert!(!dir.join(&ns_b).exists(), "pages without the loader wiped");
        assert!(get("/p", "/p", &[]).is_none(), "the page renders again");
        std::env::remove_var("PYLON_CLOUD_REVIEW");
        assert_eq!(build_namespace(), ns_b, "same settings, same namespace");

        std::env::remove_var("PYLON_SSR_CACHE_ROOT");
        std::env::remove_var("PYLON_ARTIFACT_ID");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Unique temp dir for the sweep tests — they operate on a dir directly
    /// (no env / process-global state), so they need no ENV_LOCK.
    fn unique_tmp(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pylon_ssr_sweep_{tag}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn disk_sweep_evicts_oldest_until_within_entry_cap() {
        use std::time::Duration;
        let dir = unique_tmp("entries");
        // 10 entries with strictly increasing mtimes so eviction order is
        // deterministic (oldest = key0 ... newest = key9).
        let t0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for i in 0..10u64 {
            let html = dir.join(format!("key{i}.html"));
            std::fs::write(&html, vec![b'x'; 100]).unwrap();
            std::fs::write(dir.join(format!("key{i}.meta")), b"{}").unwrap();
            let f = std::fs::File::options().write(true).open(&html).unwrap();
            f.set_modified(t0 + Duration::from_secs(i)).unwrap();
        }

        // Cap at 4 entries; byte bound disabled.
        sweep_disk_cache(&dir, 4, 0);

        let remaining: Vec<u64> = (0..10)
            .filter(|i| dir.join(format!("key{i}.html")).exists())
            .collect();
        assert_eq!(
            remaining,
            vec![6, 7, 8, 9],
            "4 newest survive, oldest evicted"
        );
        assert!(
            !dir.join("key0.meta").exists(),
            "evicted entry's paired .meta is removed too"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_sweep_enforces_byte_cap_and_is_noop_under_cap() {
        let dir = unique_tmp("bytes");
        // 5 entries of ~1000 bytes each (html 1000 + meta 2).
        for i in 0..5u64 {
            std::fs::write(dir.join(format!("k{i}.html")), vec![b'x'; 1000]).unwrap();
            std::fs::write(dir.join(format!("k{i}.meta")), b"{}").unwrap();
        }
        // Byte cap ~2.5 entries; entry bound disabled. Must drop to <= cap.
        sweep_disk_cache(&dir, 0, 2500);
        let survivors = (0..5)
            .filter(|i| dir.join(format!("k{i}.html")).exists())
            .count();
        assert!(survivors <= 3, "byte cap enforced (survivors={survivors})");

        // Under cap → no-op.
        let dir2 = unique_tmp("under");
        for i in 0..3u64 {
            std::fs::write(dir2.join(format!("k{i}.html")), b"x").unwrap();
            std::fs::write(dir2.join(format!("k{i}.meta")), b"{}").unwrap();
        }
        sweep_disk_cache(&dir2, 4096, 512 * 1024 * 1024);
        let count = (0..3)
            .filter(|i| dir2.join(format!("k{i}.html")).exists())
            .count();
        assert_eq!(count, 3, "nothing evicted when under both caps");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn cache_key_collapses_equivalent_pathname_spellings() {
        // The route matcher keys on `.split('/').filter(!empty)`, so these all
        // hit the same route — they MUST share one cache key (else an attacker
        // sprays spellings to amplify renders + churn the working set).
        let k = |p: &str| cache_key("/blog", p, &[]);
        assert_eq!(k("/blog"), k("/blog/"));
        assert_eq!(k("/blog"), k("//blog"));
        assert_eq!(k("/blog"), k("///blog//"));
        assert_eq!(normalize_pathname("///blog//"), "/blog");
        assert_eq!(normalize_pathname("/"), "/");
        // NOT over-normalized: distinct routes stay distinct.
        assert_ne!(k("/blog"), k("/blog/x"));
        assert_ne!(k("/blog"), cache_key("/blog", "/Blog", &[])); // case-exact
    }

    #[test]
    fn disk_sweep_reclaims_stale_tmp_orphans() {
        use std::time::Duration;
        let dir = unique_tmp("tmp_orphans");
        // A crashed writer's orphan (old) + an in-flight tmp (fresh).
        let stale = dir.join("keyA.tmp.111");
        let fresh = dir.join("keyB.tmp.222");
        std::fs::write(&stale, b"partial").unwrap();
        std::fs::write(&fresh, b"partial").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(600))
            .unwrap();

        sweep_disk_cache(&dir, 4096, 0);

        assert!(!stale.exists(), "a >5min-old orphan tmp must be reclaimed");
        assert!(fresh.exists(), "a fresh in-flight tmp must be left alone");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
