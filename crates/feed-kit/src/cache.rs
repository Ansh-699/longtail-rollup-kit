//! In-memory cache for API responses. CoinGecko's terms allow caching for
//! at most 24 hours, so no entry outlives that whatever TTL is asked for,
//! and nothing is written to disk.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The longest any entry is kept.
pub const MAX_TTL: Duration = Duration::from_secs(24 * 3600);

pub struct Cache<K, V> {
    ttl: Duration,
    entries: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Eq + Hash, V: Clone> Cache<K, V> {
    /// `ttl` above 24 hours is cut to 24 hours.
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl: ttl.min(MAX_TTL),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    pub fn insert(&self, key: K, value: V) {
        self.insert_at(key, value, Instant::now());
    }

    /// The value, unless it is older than the TTL (then it is dropped).
    pub fn get(&self, key: &K) -> Option<V> {
        self.get_at(key, Instant::now())
    }

    /// Drops every expired entry and returns how many are left.
    pub fn purge(&self) -> usize {
        self.purge_at(Instant::now())
    }

    fn insert_at(&self, key: K, value: V, now: Instant) {
        self.entries
            .lock()
            .expect("cache lock")
            .insert(key, (now, value));
    }

    fn get_at(&self, key: &K, now: Instant) -> Option<V> {
        let mut entries = self.entries.lock().expect("cache lock");
        match entries.get(key) {
            Some((at, value)) if now.saturating_duration_since(*at) <= self.ttl => {
                Some(value.clone())
            }
            Some(_) => {
                entries.remove(key);
                None
            }
            None => None,
        }
    }

    fn purge_at(&self, now: Instant) -> usize {
        let mut entries = self.entries.lock().expect("cache lock");
        entries.retain(|_, (at, _)| now.saturating_duration_since(*at) <= self.ttl);
        entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_lives_for_its_ttl() {
        let cache = Cache::new(Duration::from_secs(60));
        let start = Instant::now();
        cache.insert_at("sol", 61.64, start);
        assert_eq!(
            cache.get_at(&"sol", start + Duration::from_secs(60)),
            Some(61.64)
        );
        assert_eq!(cache.get_at(&"sol", start + Duration::from_secs(61)), None);
        // Expired entries are gone, not just hidden.
        assert_eq!(cache.get_at(&"sol", start), None);
        assert_eq!(cache.get_at(&"btc", start), None);
    }

    #[test]
    fn nothing_is_kept_longer_than_a_day() {
        let cache = Cache::new(Duration::from_secs(7 * 24 * 3600));
        assert_eq!(cache.ttl(), MAX_TTL);
        let start = Instant::now();
        cache.insert_at(1, "response", start);
        assert_eq!(cache.get_at(&1, start + MAX_TTL), Some("response"));
        assert_eq!(
            cache.get_at(&1, start + MAX_TTL + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn purge_drops_what_expired() {
        let cache = Cache::new(Duration::from_secs(10));
        let start = Instant::now();
        cache.insert_at("old", 1, start);
        cache.insert_at("new", 2, start + Duration::from_secs(8));
        assert_eq!(cache.purge_at(start + Duration::from_secs(11)), 1);
        assert_eq!(
            cache.get_at(&"new", start + Duration::from_secs(11)),
            Some(2)
        );
    }
}
