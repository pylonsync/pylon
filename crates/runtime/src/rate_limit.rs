use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Number of independent shards the IP map is split across. A power of two so
/// the shard index is a cheap bit-mask of the IP hash. 16 keeps the per-shard
/// lock contention low under high concurrency without wasting memory on empty
/// maps.
const SHARD_COUNT: usize = 16;

/// The most keys one limiter keeps. The least recently used go first.
const MAX_BUCKETS: usize = 100_000;
const MAX_BUCKETS_PER_SHARD: usize = MAX_BUCKETS / SHARD_COUNT;

/// How often `check` removes the buckets of clients that stopped.
const CLEANUP_EVERY_SECS: u64 = 60;

type Bucket = HashMap<String, VecDeque<Instant>>;

/// Per-IP rate limiter using a sliding window.
///
/// Each IP address gets a bucket of timestamps. When a request arrives, expired
/// entries (older than `window`) are pruned, and the remaining count is checked
/// against `max_requests`. If the limit is exceeded, `check()` returns `Err`
/// with the number of seconds the caller should wait before retrying.
///
/// The IP→bucket map is SHARDED across [`SHARD_COUNT`] independently-locked
/// `HashMap`s, keyed by a hash of the IP. A single global `Mutex<HashMap>` was
/// a hard serialization point — every request funneled through one lock
/// regardless of client IP, which shows up immediately under `wrk -c 256`.
/// Sharding spreads that contention so requests from different IPs usually take
/// different locks.
pub struct RateLimiter {
    window: Duration,
    max_requests: u32,
    shards: Box<[Mutex<Bucket>]>,
    started: Instant,
    /// Seconds after `started` of the last cleanup.
    cleaned_at: AtomicU64,
}

impl RateLimiter {
    /// Create a new rate limiter.
    ///
    /// - `max_requests`: maximum number of requests allowed within the window.
    ///   Zero rejects every request.
    /// - `window_secs`: sliding window duration in seconds.
    pub fn new(max_requests: u32, window_secs: u64) -> Self {
        let shards = std::iter::repeat_with(|| Mutex::new(HashMap::new()))
            .take(SHARD_COUNT)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            window: Duration::from_secs(window_secs),
            max_requests,
            shards,
            started: Instant::now(),
            cleaned_at: AtomicU64::new(0),
        }
    }

    /// The shard that owns `ip`. `& (SHARD_COUNT - 1)` is a valid mask because
    /// `SHARD_COUNT` is a power of two.
    fn shard_for(&self, ip: &str) -> &Mutex<Bucket> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ip.hash(&mut hasher);
        &self.shards[(hasher.finish() as usize) & (SHARD_COUNT - 1)]
    }

    /// Check if a request from this IP is allowed.
    ///
    /// Returns `Ok(())` if the request is within limits, or `Err(retry_after)`
    /// with the number of seconds to wait before the next request will be
    /// accepted.
    pub fn check(&self, ip: &str) -> Result<(), u64> {
        if self.max_requests == 0 {
            return Err(self.window.as_secs().max(1));
        }
        self.cleanup_when_due();
        let mut buckets = self.shard_for(ip).lock().unwrap_or_else(|e| e.into_inner());
        // Timestamp under the lock so concurrent inserts stay in time order.
        let now = Instant::now();

        // Look up by &str first and only allocate an owned key on a genuine
        // miss. The `entry(ip.to_string())` form forced a fresh String on
        // EVERY request, including the common already-present-IP hit.
        if let Some(timestamps) = buckets.get_mut(ip) {
            // Remove entries outside the sliding window.
            self.expire(timestamps, now);
            if timestamps.len() as u32 >= self.max_requests {
                let oldest = timestamps.front().unwrap();
                let elapsed = now.duration_since(*oldest).as_secs();
                let retry_after = self.window.as_secs().saturating_sub(elapsed);
                // Ensure we always return at least 1 second.
                return Err(retry_after.max(1));
            }
            timestamps.push_back(now);
            return Ok(());
        }

        if buckets.len() >= MAX_BUCKETS_PER_SHARD {
            self.make_room(&mut buckets, now);
        }
        // First request from this IP (in this shard) — now we pay for the key.
        buckets.insert(ip.to_string(), VecDeque::from([now]));
        Ok(())
    }

    /// Whether `check` would refuse `ip` now. Counts nothing.
    pub(crate) fn is_limited(&self, ip: &str) -> bool {
        let mut buckets = self.shard_for(ip).lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        buckets.get_mut(ip).is_some_and(|timestamps| {
            self.expire(timestamps, now);
            timestamps.len() as u32 >= self.max_requests
        })
    }

    /// Remove the expired buckets of a full shard, then the least recently
    /// used eighth when that was not enough.
    fn make_room(&self, buckets: &mut Bucket, now: Instant) {
        buckets.retain(|_, timestamps| {
            self.expire(timestamps, now);
            !timestamps.is_empty()
        });
        if buckets.len() < MAX_BUCKETS_PER_SHARD {
            return;
        }
        let mut last_used: Vec<Instant> =
            buckets.values().filter_map(|t| t.back().copied()).collect();
        let excess = MAX_BUCKETS_PER_SHARD / 8;
        let cutoff = *last_used.select_nth_unstable(excess).1;
        let mut left = excess + 1;
        buckets.retain(|_, timestamps| {
            let old = left > 0 && timestamps.back().is_none_or(|t| *t <= cutoff);
            left -= old as usize;
            !old
        });
    }

    /// Run [`Self::cleanup`] when the last one is a minute old. One caller
    /// does it; the others continue.
    fn cleanup_when_due(&self) {
        let now = self.started.elapsed().as_secs();
        let last = self.cleaned_at.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= CLEANUP_EVERY_SECS
            && self
                .cleaned_at
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            self.cleanup();
        }
    }

    fn expire(&self, timestamps: &mut VecDeque<Instant>, now: Instant) {
        while timestamps
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.window)
        {
            timestamps.pop_front();
        }
    }

    /// Remove all expired entries from every bucket.
    ///
    /// `check` calls it once a minute.
    pub fn cleanup(&self) {
        for shard in self.shards.iter() {
            let mut buckets = shard.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            // Remove expired timestamps, then drop empty buckets entirely.
            buckets.retain(|_ip, timestamps| {
                self.expire(timestamps, now);
                !timestamps.is_empty()
            });
        }
    }

    /// Get the current request count for an IP within the active window.
    pub fn current_count(&self, ip: &str) -> u32 {
        let buckets = self.shard_for(ip).lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        match buckets.get(ip) {
            Some(timestamps) => {
                let expired = timestamps.partition_point(|t| now.duration_since(*t) >= self.window);
                (timestamps.len() - expired) as u32
            }
            None => 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn under_limit_passes() {
        let rl = RateLimiter::new(5, 60);
        for _ in 0..5 {
            assert!(rl.check("10.0.0.1").is_ok());
        }
    }

    #[test]
    fn over_limit_rejected() {
        let rl = RateLimiter::new(3, 60);
        for _ in 0..3 {
            assert!(rl.check("10.0.0.1").is_ok());
        }
        let err = rl.check("10.0.0.1").unwrap_err();
        assert!(err >= 1, "retry_after should be at least 1 second");
    }

    #[test]
    fn window_expiry_allows_new_requests() {
        // Use a very short window so the test finishes quickly.
        let rl = RateLimiter::new(2, 1);
        assert!(rl.check("10.0.0.1").is_ok());
        assert!(rl.check("10.0.0.1").is_ok());
        assert!(rl.check("10.0.0.1").is_err());

        // Wait for the window to expire.
        thread::sleep(Duration::from_millis(1100));

        // Should be allowed again.
        assert!(rl.check("10.0.0.1").is_ok());
    }

    #[test]
    fn different_ips_are_independent() {
        let rl = RateLimiter::new(2, 60);
        assert!(rl.check("10.0.0.1").is_ok());
        assert!(rl.check("10.0.0.1").is_ok());
        assert!(rl.check("10.0.0.1").is_err());

        // Different IP should still be allowed.
        assert!(rl.check("10.0.0.2").is_ok());
        assert!(rl.check("10.0.0.2").is_ok());
    }

    #[test]
    fn cleanup_removes_expired_buckets() {
        let rl = RateLimiter::new(10, 1);
        assert!(rl.check("10.0.0.1").is_ok());
        assert!(rl.check("10.0.0.2").is_ok());

        // Wait for expiry.
        thread::sleep(Duration::from_millis(1100));

        rl.cleanup();

        // After cleanup, counts should be zero (expired entries removed).
        assert_eq!(rl.current_count("10.0.0.1"), 0);
        assert_eq!(rl.current_count("10.0.0.2"), 0);
    }

    #[test]
    fn a_check_cleans_up_once_a_minute() {
        let mut rl = RateLimiter::new(10, 1);
        for i in 0..50 {
            rl.check(&format!("10.0.0.{i}")).unwrap();
        }
        thread::sleep(Duration::from_millis(1100));
        let held =
            |rl: &RateLimiter| -> usize { rl.shards.iter().map(|s| s.lock().unwrap().len()).sum() };
        rl.check("10.0.1.1").unwrap();
        assert_eq!(held(&rl), 51, "the last cleanup is under a minute old");
        rl.started = Instant::now() - Duration::from_secs(CLEANUP_EVERY_SECS);
        rl.check("10.0.1.1").unwrap();
        assert_eq!(held(&rl), 1);
    }

    #[test]
    fn a_full_shard_drops_the_least_recently_used_keys() {
        let rl = RateLimiter::new(10, 3600);
        let now = Instant::now();
        let mut buckets: Bucket = (0..MAX_BUCKETS_PER_SHARD)
            .map(|i| {
                let at = now - Duration::from_millis(i as u64);
                (i.to_string(), VecDeque::from([at]))
            })
            .collect();
        rl.make_room(&mut buckets, now);
        assert!(buckets.len() < MAX_BUCKETS_PER_SHARD);
        assert!(buckets.len() >= MAX_BUCKETS_PER_SHARD * 3 / 4);
        assert!(buckets.contains_key("0"), "the newest stays");
        assert!(!buckets.contains_key(&(MAX_BUCKETS_PER_SHARD - 1).to_string()));
    }

    #[test]
    fn many_distinct_ips_across_shards_are_independent() {
        // With SHARD_COUNT=16, exercise far more IPs than shards so multiple
        // IPs collide on the same shard — each must still get its own bucket
        // and its own independent limit (no cross-IP bleed from sharing a lock).
        let rl = RateLimiter::new(2, 60);
        for i in 0..200u32 {
            let ip = format!("10.0.{}.{}", i / 256, i % 256);
            assert!(rl.check(&ip).is_ok(), "1st for {ip}");
            assert!(rl.check(&ip).is_ok(), "2nd for {ip}");
            assert!(rl.check(&ip).is_err(), "3rd over limit for {ip}");
            assert_eq!(rl.current_count(&ip), 2, "count for {ip}");
        }
    }

    #[test]
    fn current_count_reflects_active_requests() {
        let rl = RateLimiter::new(10, 60);
        assert_eq!(rl.current_count("10.0.0.1"), 0);

        rl.check("10.0.0.1").unwrap();
        assert_eq!(rl.current_count("10.0.0.1"), 1);

        rl.check("10.0.0.1").unwrap();
        rl.check("10.0.0.1").unwrap();
        assert_eq!(rl.current_count("10.0.0.1"), 3);
    }

    #[test]
    fn zero_limit_rejects_without_creating_a_bucket() {
        for window in [0, 60] {
            let limiter = RateLimiter::new(0, window);
            for _ in 0..3 {
                assert_eq!(limiter.check("client"), Err(window.max(1)));
            }
            assert_eq!(limiter.current_count("client"), 0);
            assert!(limiter.shard_for("client").lock().unwrap().is_empty());
        }
    }

    #[test]
    fn expiry_removes_only_the_expired_prefix_including_the_boundary() {
        let limiter = RateLimiter::new(4, 10);
        let now = Instant::now();
        let active = now - Duration::from_secs(9);
        let mut timestamps = VecDeque::from([
            now - Duration::from_secs(11),
            now - Duration::from_secs(10),
            active,
            now,
        ]);
        limiter.expire(&mut timestamps, now);
        assert_eq!(timestamps, VecDeque::from([active, now]));
        limiter.expire(&mut timestamps, now + Duration::from_secs(10));
        assert!(timestamps.is_empty());
    }

    #[test]
    fn concurrent_requests_preserve_the_limit_and_timestamp_order() {
        let limiter = RateLimiter::new(128, 3600);
        let allowed = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    for _ in 0..100 {
                        if limiter.check("client").is_ok() {
                            allowed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert_eq!(allowed.load(std::sync::atomic::Ordering::Relaxed), 128);
        assert_eq!(limiter.current_count("client"), 128);
        let buckets = limiter.shard_for("client").lock().unwrap();
        let times = &buckets["client"];
        assert!(times.iter().zip(times.iter().skip(1)).all(|(a, b)| a <= b));
    }

    #[test]
    fn counts_and_admission_ignore_expired_requests_in_a_wrapped_queue() {
        let limiter = RateLimiter::new(3, 3600);
        let now = Instant::now();
        let old = now - Duration::from_secs(7200);
        let mut timestamps = VecDeque::with_capacity(4);
        timestamps.extend([old, old, old, now]);
        timestamps.pop_front();
        timestamps.pop_front();
        timestamps.push_back(now);
        limiter
            .shard_for("client")
            .lock()
            .unwrap()
            .insert("client".into(), timestamps);
        assert_eq!(limiter.current_count("client"), 2);
        assert!(limiter.check("client").is_ok());
        assert!(limiter.check("client").is_err());
        assert_eq!(limiter.current_count("client"), 3);
        limiter.cleanup();
        assert_eq!(limiter.current_count("client"), 3);
    }
}
