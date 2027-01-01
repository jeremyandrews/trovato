//! Drop the entries of an in-process cache that a condition picks.
//!
//! Every removal is by key, so it has happened when [`drop_entries`] returns.
//! moka's own `invalidate_entries_if` only registers the condition: a read
//! checks it until a background scan has gone over the cache, and then it is
//! forgotten. An entry whose write moka had not yet put in its queue when the
//! scan ran is in neither, and was served until its time limit. `clippy.toml`
//! refuses that method for this reason.
//!
//! A load that read the old row before a write and stores it after the clear is
//! not caught here, nor was it before: the cache's time limit bounds it.

use std::hash::{BuildHasher, Hash};

use moka::sync::Cache;

/// Drop the entries of `cache` for which `goes` holds: when this returns, no
/// read finds one that was there when it was called.
///
/// It reads the whole cache, and clones each value to do so: keep what is
/// large behind an `Arc`.
pub(crate) fn drop_entries<K, V, S>(cache: &Cache<K, V, S>, goes: impl Fn(&K, &V) -> bool)
where
    K: Hash + Eq + Send + Sync + Clone + 'static,
    V: Clone + Send + Sync + 'static,
    S: BuildHasher + Clone + Send + Sync + 'static,
{
    for (key, value) in cache.iter() {
        if goes(&key, &value) {
            cache.invalidate(&*key);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    /// What was there is gone, and stays gone, while other readers fill and read
    /// the same cache: each round is one entry of site 1 written, dropped and read.
    #[test]
    fn what_is_dropped_is_not_read_again_while_others_use_the_cache() {
        let cache: Cache<u64, (Arc<String>, u32)> = Cache::builder()
            .max_capacity(10_000)
            .time_to_live(Duration::from_secs(300))
            .build();
        let stop = Arc::new(AtomicBool::new(false));
        let others: Vec<_> = (1..=4_u64)
            .map(|reader| {
                let (cache, stop) = (cache.clone(), Arc::clone(&stop));
                std::thread::spawn(move || {
                    for i in 0_u64.. {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let key = reader * 1_000 + i % 50;
                        if cache.get(&key).is_none() {
                            cache.insert(key, (Arc::new(String::new()), 2));
                        }
                        std::thread::sleep(Duration::from_micros(50));
                    }
                })
            })
            .collect();
        let mut read_again = 0;
        for round in 0..1_000_u64 {
            let key = round % 7;
            cache.insert(key, (Arc::new(String::new()), 1));
            drop_entries(&cache, |_, (_, site)| *site == 1);
            std::thread::sleep(Duration::from_micros(100));
            if cache.get(&key).is_some() {
                read_again += 1;
                cache.invalidate(&key);
            }
        }
        stop.store(true, Ordering::Relaxed);
        for other in others {
            other.join().expect("the other readers end");
        }
        assert_eq!(read_again, 0, "rounds that read a dropped entry");
    }

    /// Only what the condition picks goes.
    #[test]
    fn the_rest_stays() {
        let cache: Cache<u32, u32> = Cache::builder().max_capacity(100).build();
        for key in 0..10 {
            cache.insert(key, key % 2);
        }
        drop_entries(&cache, |_, site| *site == 1);
        let left: Vec<u32> = (0..10).filter(|key| cache.get(key).is_some()).collect();
        assert_eq!(left, [0, 2, 4, 6, 8]);
    }
}
