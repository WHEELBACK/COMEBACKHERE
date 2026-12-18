use dashmap::DashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A cached response stored against an idempotency key.
#[derive(Clone)]
pub struct CachedResponse {
    pub status: u16,
    pub body: serde_json::Value,
    pub recorded_at: Instant,
    /// Hash of the request payload to detect reuse with different payloads
    pub payload_hash: String,
}

/// Shared in-memory idempotency store.
///
/// Keys are scoped as `"{endpoint}:{invoice_id}:{idempotency_key}"` so the same
/// `Idempotency-Key` header value used on two different endpoints never collides.
///
/// Entries are evicted once their TTL has elapsed. Lookups evict lazily, and a
/// background task sweeps the store periodically so that entries which are never
/// looked up again still do not outlive their TTL — memory usage stays bounded
/// over the life of the process instead of growing without limit.
pub struct IdempotencyStore {
    inner: DashMap<String, CachedResponse>,
    ttl: Duration,
}

impl IdempotencyStore {
    /// Create a new store with the given TTL (recommended: 24 h for production,
    /// shorter for tests). A background task evicts expired entries roughly
    /// every `ttl / 2` (floored at 1 second so a short TTL cannot cause a
    /// busy-loop sweep), so no entry lives more than a bounded amount past its
    /// intended lifetime.
    pub fn new(ttl: Duration) -> Arc<Self> {
        Self::new_with_sweep_interval(ttl, (ttl / 2).max(Duration::from_secs(1)))
    }

    /// Create a store and sweep expired entries on an explicit interval.
    ///
    /// The interval is honoured as given, floored only at 1 millisecond so a
    /// zero interval cannot busy-loop. Tests typically pass a small interval
    /// (e.g. a fraction of the TTL) so the sweep is observable quickly.
    pub fn new_with_sweep_interval(ttl: Duration, sweep_interval: Duration) -> Arc<Self> {
        let store = Arc::new(Self {
            inner: DashMap::new(),
            ttl,
        });
        spawn_ttl_sweeper(store.clone(), sweep_interval.max(Duration::from_millis(1)));
        store
    }

    /// Build the namespaced key used for storage lookups.
    pub fn make_key(endpoint: &str, invoice_id: u64, idempotency_key: &str) -> String {
        format!("{endpoint}:{invoice_id}:{idempotency_key}")
    }

    /// Return the cached response if the key exists, has not expired, and matches the payload hash.
    /// Returns None if the key doesn't exist or has expired.
    /// Panics if the key exists but payload doesn't match (idempotency violation).
    pub fn get(&self, key: &str, payload_hash: &str) -> Result<Option<CachedResponse>, String> {
        if let Some(entry) = self.inner.get(key) {
            if entry.recorded_at.elapsed() < self.ttl {
                // Key exists and is fresh - validate payload matches
                if entry.payload_hash != payload_hash {
                    return Err("Idempotency-Key reused with different request payload".to_string());
                }
                return Ok(Some(entry.clone()));
            }
            // Expired — evict lazily.
            drop(entry);
            self.inner.remove(key);
        }
        Ok(None)
    }

    /// Insert a response into the store with payload hash for idempotency validation.
    pub fn insert(&self, key: String, status: u16, body: serde_json::Value, payload_hash: String) {
        self.inner.insert(
            key,
            CachedResponse {
                status,
                body,
                recorded_at: Instant::now(),
                payload_hash,
            },
        );
    }

    /// Compute a hash of the request payload for idempotency validation.
    /// This ensures the same Idempotency-Key isn't reused with different payloads.
    pub fn hash_payload(payload: &serde_json::Value) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        payload.to_string().hash(&mut hasher);
        format!("{:x}", hasher.finish())
    }

    /// Number of entries currently held by the store (live or not yet swept).
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether the store holds no entries at all.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Atomically claim a key for processing.
    ///
    /// Returns `true` if the caller now owns the key and should process the
    /// delivery, or `false` if the key is already present (a duplicate or a
    /// retried delivery) and the caller should skip processing. This is the
    /// primitive webhook receivers use to dedupe by delivery/event id so that
    /// retries do not double-process a payload.
    pub fn try_claim(&self, key: String) -> bool {
        use dashmap::mapref::entry::Entry;

        match self.inner.entry(key) {
            Entry::Occupied(mut occupied) => {
                let entry = occupied.get_mut();
                if entry.recorded_at.elapsed() >= self.ttl {
                    // Expired claim: reclaim it for the new delivery.
                    *entry = CachedResponse {
                        status: 0,
                        body: serde_json::Value::Null,
                        recorded_at: Instant::now(),
                        payload_hash: String::new(),
                    };
                    true
                } else {
                    // Live claim held by another delivery: dedupe it.
                    false
                }
            }
            Entry::Vacant(vacant) => {
                vacant.insert(CachedResponse {
                    status: 0,
                    body: serde_json::Value::Null,
                    recorded_at: Instant::now(),
                    payload_hash: String::new(),
                });
                true
            }
        }
    }

    /// Remove every entry whose TTL has elapsed. Called both lazily on lookup
    /// (via [`Self::get`]) and periodically by the background sweeper so that
    /// entries are evicted even when they are never looked up again.
    pub fn purge_expired(&self) {
        self.inner
            .retain(|_, entry| entry.recorded_at.elapsed() < self.ttl);
    }
}

/// Bounded background eviction: wake up on `interval` and purge expired
/// entries, guaranteeing that no key outlives its TTL by an unbounded amount
/// even if it is never looked up again. The task runs until the runtime drops,
/// at which point the store it holds is released as well.
fn spawn_ttl_sweeper(store: Arc<IdempotencyStore>, interval: Duration) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            store.purge_expired();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entries whose TTL has elapsed are removed even without a lookup.
    #[tokio::test]
    async fn test_purge_expired_removes_stale_entries_without_lookup() {
        let ttl = Duration::from_millis(150);
        let store = IdempotencyStore::new_with_sweep_interval(ttl, Duration::from_millis(40));

        // A fresh entry must survive until its TTL elapses.
        let fresh_key = "pay:1:fresh".to_string();
        let fresh_body = serde_json::json!({"ok": true});
        let fresh_hash = IdempotencyStore::hash_payload(&fresh_body);
        store.insert(fresh_key.clone(), 200, fresh_body, fresh_hash);
        assert!(store.inner.contains_key(&fresh_key));

        // Let a sweeper run past the TTL and confirm eviction happens on its
        // own, without any call to `get`.
        tokio::time::sleep(ttl + Duration::from_millis(120)).await;
        assert!(
            !store.inner.contains_key(&fresh_key),
            "expired entry should be swept without ever being looked up again"
        );
    }

    /// Purging must not remove entries that are still within their TTL.
    #[tokio::test]
    async fn test_purge_expired_keeps_live_entries() {
        let ttl = Duration::from_secs(60);
        let store = IdempotencyStore::new_with_sweep_interval(ttl, Duration::from_secs(3600));

        let live_body = serde_json::json!({"ok": true});
        let live_hash = IdempotencyStore::hash_payload(&live_body);
        store.insert("pay:2:live".to_string(), 200, live_body, live_hash);
        store.purge_expired();
        assert_eq!(store.inner.len(), 1);
    }

    /// Explicit purge makes eviction deterministic for callers, e.g. tests.
    #[tokio::test]
    async fn test_explicit_purge_expired() {
        let ttl = Duration::from_millis(20);
        let store = IdempotencyStore::new_with_sweep_interval(ttl, Duration::from_secs(3600));

        let stale_body = serde_json::json!({"ok": true});
        let stale_hash = IdempotencyStore::hash_payload(&stale_body);
        store.insert("pay:3:stale".to_string(), 200, stale_body, stale_hash);
        // Backdate the entry past its TTL.
        {
            let mut entry = store.inner.get_mut("pay:3:stale").unwrap();
            entry.recorded_at = Instant::now() - ttl - Duration::from_millis(10);
        }
        store.purge_expired();
        assert_eq!(store.inner.len(), 0);
    }

    /// A first delivery claims the key; a retried delivery is rejected.
    #[tokio::test]
    async fn test_try_claim_dedupes_retried_delivery() {
        let store = IdempotencyStore::new_with_sweep_interval(
            Duration::from_secs(60),
            Duration::from_secs(3600),
        );
        let key = IdempotencyStore::make_key("webhook", 0, "evt_123");

        assert!(
            store.try_claim(key.clone()),
            "first delivery should be claimed"
        );
        assert!(
            !store.try_claim(key.clone()),
            "retried delivery must be deduped"
        );
        assert!(
            !store.try_claim(key),
            "further retries must also be deduped"
        );
    }

    /// Distinct delivery ids are each claimed exactly once.
    #[tokio::test]
    async fn test_try_claim_distinct_ids() {
        let store = IdempotencyStore::new_with_sweep_interval(
            Duration::from_secs(60),
            Duration::from_secs(3600),
        );
        assert!(store.try_claim(IdempotencyStore::make_key("webhook", 0, "evt_a")));
        assert!(store.try_claim(IdempotencyStore::make_key("webhook", 0, "evt_b")));
    }

    /// An expired claim can be reclaimed, so a late retry after TTL is processed.
    #[tokio::test]
    async fn test_try_claim_reclaims_after_ttl() {
        let ttl = Duration::from_millis(20);
        let store = IdempotencyStore::new_with_sweep_interval(ttl, Duration::from_secs(3600));
        let key = IdempotencyStore::make_key("webhook", 0, "evt_exp");

        assert!(store.try_claim(key.clone()));
        {
            let mut entry = store.inner.get_mut(&key).unwrap();
            entry.recorded_at = Instant::now() - ttl - Duration::from_millis(10);
        }
        assert!(store.try_claim(key), "expired claim should be reclaimable");
    }
}
