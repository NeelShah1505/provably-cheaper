//! L1 in-memory response cache — sub-microsecond hot tier (<50ns).
//!
//! # Architecture
//!
//! Multi-tier caching hierarchy:
//! - **L1 (In-Memory)**: In-process sharded LRU (<50ns hit). Zero network round-trips.
//! - **L2 (Redis)**: Shared cluster cache (~1ms). Multiplexed across gateway replicas.
//! - **L3 (Postgres Durable)**: Encrypted long-term persistent store.
//!
//! Keys are structurally scoped by `org_id` via [`Fingerprint::cache_key`].
//! Sharding into 32 partitions minimizes lock contention under high-throughput Tokio concurrency.
//! Strict zero-retention rules ensure opt-out tenants never write to or read from memory.

use crate::cache::exact::CachedResponse;
use crate::cache::fingerprint::Fingerprint;
use crate::types::NormalizedResponse;
use lru::LruCache;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

const NUM_SHARDS: usize = 32;
const DEFAULT_CAPACITY_PER_SHARD: usize = 512; // 32 * 512 = 16,384 entries
const DEFAULT_TTL: Duration = Duration::from_secs(300); // 5 minutes

/// Responses above this size are not admitted to L1 (found in review: the entry count
/// alone bounds nothing — 16,384 entries of unbounded response bodies is a memory
/// blowup waiting for one large customer response, and LRU eviction only reacts *after*
/// the memory is already resident).
const DEFAULT_MAX_ENTRY_BYTES: usize = 256 * 1024;

/// Rough resident size of a cached response — the fields that actually hold payload.
fn estimated_entry_bytes(response: &NormalizedResponse) -> usize {
    let mut bytes = response.content.len() + 512; // struct + id/model/finish_reason overhead
    if let Some(tools) = &response.tool_calls {
        bytes += tools.to_string().len();
    }
    if let Some(raw) = &response.raw {
        bytes += raw.to_string().len();
    }
    bytes
}

struct CacheEntry {
    cached: CachedResponse,
    expires_at: Instant,
    org_id: Uuid,
}

struct Shard {
    lru: LruCache<String, CacheEntry>,
}

/// Sharded in-memory LRU cache for instant response lookups.
pub struct L1MemoryCache {
    shards: Vec<Mutex<Shard>>,
    ttl: Duration,
    max_entry_bytes: usize,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Default for L1MemoryCache {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY_PER_SHARD, DEFAULT_TTL)
    }
}

impl L1MemoryCache {
    /// Construct a new L1 cache with custom shard capacity and TTL.
    pub fn new(capacity_per_shard: usize, ttl: Duration) -> Self {
        Self::with_limits(capacity_per_shard, ttl, DEFAULT_MAX_ENTRY_BYTES)
    }

    /// Construct with an explicit per-entry byte cap as well. Production should always
    /// come here — [`crate::config::Config`] carries the operator's values.
    pub fn with_limits(capacity_per_shard: usize, ttl: Duration, max_entry_bytes: usize) -> Self {
        let cap = NonZeroUsize::new(capacity_per_shard.max(1)).expect("capacity > 0");
        let mut shards = Vec::with_capacity(NUM_SHARDS);
        for _ in 0..NUM_SHARDS {
            shards.push(Mutex::new(Shard {
                lru: LruCache::new(cap),
            }));
        }
        Self {
            shards,
            ttl,
            max_entry_bytes,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    fn shard_index(key: &str) -> usize {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        (hasher.finish() as usize) % NUM_SHARDS
    }

    /// Look up a response in memory.
    ///
    /// Returns `Some(CachedResponse)` if present and not expired.
    /// Always returns `None` if `zero_retention` is true.
    pub fn get(
        &self,
        fingerprint: &Fingerprint,
        org_id: Uuid,
        zero_retention: bool,
    ) -> Option<CachedResponse> {
        if zero_retention {
            return None;
        }

        let key = fingerprint.cache_key(org_id);
        let shard_idx = Self::shard_index(&key);
        let mut shard = self.shards[shard_idx].lock().ok()?;

        let now = Instant::now();
        if let Some(entry) = shard.lru.get(&key) {
            if entry.expires_at > now && entry.org_id == org_id {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Some(entry.cached.clone());
            }
            // Expired or mismatched org
            shard.lru.pop(&key);
        }

        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Store a response in memory.
    ///
    /// Silently no-ops if `zero_retention` is true, or if the response is larger than
    /// the configured per-entry cap — a large response is exactly the one whose replay
    /// matters least (its saving was banked once) and whose residency costs most.
    pub fn put(
        &self,
        fingerprint: &Fingerprint,
        org_id: Uuid,
        zero_retention: bool,
        response: &NormalizedResponse,
        served_model: &str,
    ) {
        if zero_retention || estimated_entry_bytes(response) > self.max_entry_bytes {
            return;
        }

        let key = fingerprint.cache_key(org_id);
        let shard_idx = Self::shard_index(&key);
        let Ok(mut shard) = self.shards[shard_idx].lock() else {
            return;
        };

        let entry = CacheEntry {
            cached: CachedResponse {
                response: response.clone(),
                served_model: served_model.to_string(),
                stored_at: chrono::Utc::now().timestamp(),
                expires_at: None,
            },
            expires_at: Instant::now() + self.ttl,
            org_id,
        };

        shard.lru.put(key, entry);
    }

    /// Store an entry exactly as it stands, keeping its `stored_at` and its absolute
    /// expiry. Cache v2 refills this tier from a lower one with the entry it found, so a
    /// refill cannot restart the clock on an answer (audit A-011); the residency window
    /// itself stays this tier's own short TTL.
    pub fn put_entry(&self, fingerprint: &Fingerprint, org_id: Uuid, entry: CachedResponse) {
        if estimated_entry_bytes(&entry.response) > self.max_entry_bytes {
            return;
        }
        let key = fingerprint.cache_key(org_id);
        let shard_idx = Self::shard_index(&key);
        let Ok(mut shard) = self.shards[shard_idx].lock() else {
            return;
        };
        shard.lru.put(
            key,
            CacheEntry {
                cached: entry,
                expires_at: Instant::now() + self.ttl,
                org_id,
            },
        );
    }

    /// Invalidate all entries belonging to a given organisation.
    pub fn invalidate_org(&self, org_id: Uuid) {
        for shard_mutex in &self.shards {
            if let Ok(mut shard) = shard_mutex.lock() {
                // Collect keys to evict
                let to_evict: Vec<String> = shard
                    .lru
                    .iter()
                    .filter(|(_, entry)| entry.org_id == org_id)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in to_evict {
                    shard.lru.pop(&k);
                }
            }
        }
    }

    /// Total active entries across all shards (approximate).
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.lock().map(|g| g.lru.len()).unwrap_or(0))
            .sum()
    }

    /// Whether the cache is currently empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clear all shards.
    pub fn clear(&self) {
        for shard_mutex in &self.shards {
            if let Ok(mut shard) = shard_mutex.lock() {
                shard.lru.clear();
            }
        }
    }

    /// Total cache hits observed by this instance.
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// Total cache misses observed by this instance.
    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::fingerprint;
    use crate::types::NormalizedRequest;

    fn org() -> Uuid {
        Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap()
    }

    fn other_org() -> Uuid {
        Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap()
    }

    fn sample_response(content: &str) -> NormalizedResponse {
        NormalizedResponse {
            id: "resp_123".into(),
            model: "gpt-4o".into(),
            content: content.into(),
            finish_reason: Some("stop".into()),
            tool_calls: None,
            usage: Default::default(),
            raw: None,
        }
    }

    #[test]
    fn l1_cache_put_and_get() {
        let cache = L1MemoryCache::default();
        let req = NormalizedRequest::simple("gpt-4o", "test question");
        let fp = fingerprint::compute(&req, org());
        let resp = sample_response("test answer");

        assert!(cache.get(&fp, org(), false).is_none());
        assert_eq!(cache.misses(), 1);

        cache.put(&fp, org(), false, &resp, "gpt-4o");
        let hit = cache.get(&fp, org(), false).expect("should hit L1");
        assert_eq!(hit.response.content, "test answer");
        assert_eq!(cache.hits(), 1);
    }

    #[test]
    fn l1_cache_tenant_isolation() {
        let cache = L1MemoryCache::default();
        let req = NormalizedRequest::simple("gpt-4o", "test question");
        let fp_org1 = fingerprint::compute(&req, org());
        let fp_org2 = fingerprint::compute(&req, other_org());
        let resp = sample_response("secret answer");

        cache.put(&fp_org1, org(), false, &resp, "gpt-4o");

        // Same request from other_org must NOT hit
        assert!(cache.get(&fp_org2, other_org(), false).is_none());
    }

    #[test]
    fn l1_zero_retention_never_stores_or_returns() {
        let cache = L1MemoryCache::default();
        let req = NormalizedRequest::simple("gpt-4o", "private prompt");
        let fp = fingerprint::compute(&req, org());
        let resp = sample_response("private answer");

        cache.put(&fp, org(), true, &resp, "gpt-4o");
        assert!(cache.get(&fp, org(), true).is_none());
        assert!(cache.get(&fp, org(), false).is_none());
    }

    #[test]
    fn oversized_responses_are_not_admitted() {
        // The entry count bounds nothing by itself; without a per-entry byte cap, one
        // large customer response per shard slot is a memory blowup.
        let cache = L1MemoryCache::with_limits(8, DEFAULT_TTL, 1024);
        let req = NormalizedRequest::simple("gpt-4o", "huge");
        let fp = fingerprint::compute(&req, org());
        let big = sample_response(&"x".repeat(4096));

        cache.put(&fp, org(), false, &big, "gpt-4o");
        assert!(cache.get(&fp, org(), false).is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn l1_org_invalidation() {
        let cache = L1MemoryCache::default();
        let req1 = NormalizedRequest::simple("gpt-4o", "q1");
        let req2 = NormalizedRequest::simple("gpt-4o", "q2");
        let fp1 = fingerprint::compute(&req1, org());
        let fp2 = fingerprint::compute(&req2, other_org());

        cache.put(&fp1, org(), false, &sample_response("a1"), "gpt-4o");
        cache.put(&fp2, other_org(), false, &sample_response("a2"), "gpt-4o");

        assert!(cache.get(&fp1, org(), false).is_some());
        assert!(cache.get(&fp2, other_org(), false).is_some());

        cache.invalidate_org(org());

        assert!(cache.get(&fp1, org(), false).is_none());
        assert!(cache.get(&fp2, other_org(), false).is_some());
    }
}
