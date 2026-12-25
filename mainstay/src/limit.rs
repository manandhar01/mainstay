//! Limits on attempts, such as sign-ins, per key. Counts are kept in memory by this one
//! process and start again when it does.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use crate::token::hash;

/// Keys counted at once. Past it, new keys share one count until old ones expire, so a
/// flood of keys can't use up the memory.
pub const MAX_KEYS: usize = 50_000;

const PRUNE_EVERY: Duration = Duration::from_secs(60);

/// The budget is used up; try again after the time given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("too many attempts")]
pub struct TooMany {
    pub retry_after: Duration,
}

/// So many hits per key in a window, which opens with the key's first hit.
pub struct Limiter {
    max: u32,
    window: Duration,
    counts: Mutex<Counts>,
}

struct Counts {
    /// By the key's hash, so a long key takes no more memory than a short one.
    keys: HashMap<[u8; 32], Count>,
    /// What keys past [`MAX_KEYS`] share.
    crowd: Option<Count>,
    pruned: Instant,
}

#[derive(Clone, Copy)]
struct Count {
    hits: u32,
    start: Instant,
}

impl Limiter {
    pub fn new(max: u32, window: Duration) -> Self {
        Self {
            max,
            window,
            counts: Mutex::new(Counts {
                keys: HashMap::new(),
                crowd: None,
                pruned: Instant::now(),
            }),
        }
    }

    /// Counts one attempt, or refuses it. Counting and checking are one step, so attempts
    /// sent together can't all pass on the last free one. To limit only failures, call
    /// [`Limiter::undo`] when the attempt succeeds.
    pub fn hit(&self, key: &str) -> Result<(), TooMany> {
        self.hit_at(key, Instant::now())
    }

    /// How long until `key` may try again, if its budget is used up. Counts nothing.
    pub fn wait(&self, key: &str) -> Option<Duration> {
        self.wait_at(key, Instant::now())
    }

    /// Gives back one hit.
    pub fn undo(&self, key: &str) {
        let mut counts = self.lock();
        let counts = &mut *counts;
        let full = counts.keys.len() >= MAX_KEYS;
        let count = match counts.keys.get_mut(&hash(key)) {
            None if full => counts.crowd.as_mut(),
            own => own,
        };
        if let Some(count) = count {
            count.hits = count.hits.saturating_sub(1);
        }
    }

    /// Forgets `key`'s hits.
    pub fn reset(&self, key: &str) {
        self.lock().keys.remove(&hash(key));
    }

    fn hit_at(&self, key: &str, now: Instant) -> Result<(), TooMany> {
        let key = hash(key);
        let mut counts = self.lock();
        let counts = &mut *counts;
        if now.saturating_duration_since(counts.pruned) >= PRUNE_EVERY {
            counts
                .keys
                .retain(|_, c| self.left(c, now) > Duration::ZERO);
            counts.pruned = now;
        }
        let fresh = Count {
            hits: 0,
            start: now,
        };
        let count = if counts.keys.len() >= MAX_KEYS && !counts.keys.contains_key(&key) {
            counts.crowd.get_or_insert(fresh)
        } else {
            counts.keys.entry(key).or_insert(fresh)
        };
        if self.left(count, now) == Duration::ZERO {
            *count = fresh;
        }
        if count.hits >= self.max {
            return Err(TooMany {
                retry_after: self.left(count, now),
            });
        }
        count.hits += 1;
        Ok(())
    }

    fn wait_at(&self, key: &str, now: Instant) -> Option<Duration> {
        let counts = self.lock();
        let count = match counts.keys.get(&hash(key)) {
            Some(count) => count,
            None if counts.keys.len() >= MAX_KEYS => counts.crowd.as_ref()?,
            None => return None,
        };
        let left = self.left(count, now);
        (count.hits >= self.max && left > Duration::ZERO).then_some(left)
    }

    /// What is left of the count's window.
    fn left(&self, count: &Count, now: Instant) -> Duration {
        self.window
            .saturating_sub(now.saturating_duration_since(count.start))
    }

    fn lock(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().keys.len()
    }
}

/// The key for a caller's address: an IPv4 address, or the /64 network of an IPv6 one,
/// since a home or phone can pick any address within its own.
pub fn visitor(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let [a, b, c, d, ..] = v6.segments();
            IpAddr::V6(Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn blocks_after_budget() {
        let l = Limiter::new(2, MINUTE);
        assert!(l.hit("a").is_ok());
        assert!(l.hit("a").is_ok());
        let e = l.hit("a").unwrap_err();
        assert!(e.retry_after <= MINUTE && e.retry_after > Duration::from_secs(50));
        assert!(l.hit("b").is_ok());
    }

    #[test]
    fn window_end_restores_budget() {
        let l = Limiter::new(1, MINUTE);
        let t = Instant::now();
        assert!(l.hit_at("a", t).is_ok());
        assert!(l.hit_at("a", t + MINUTE / 2).is_err());
        assert!(l.hit_at("a", t + MINUTE).is_ok());
    }

    #[test]
    fn reset_clears() {
        let l = Limiter::new(1, MINUTE);
        l.hit("a").unwrap();
        l.reset("a");
        assert!(l.hit("a").is_ok());
    }

    #[test]
    fn wait_does_not_count() {
        let l = Limiter::new(1, MINUTE);
        assert_eq!(l.wait("a"), None);
        assert_eq!(l.wait("a"), None);
        l.hit("a").unwrap();
        assert!(l.wait("a").is_some());
    }

    #[test]
    fn undo_gives_one_back() {
        let l = Limiter::new(1, MINUTE);
        l.undo("a");
        l.hit("a").unwrap();
        l.undo("a");
        l.undo("a");
        assert!(l.hit("a").is_ok());
        assert!(l.hit("a").is_err());
    }

    #[test]
    fn together_only_max_pass() {
        let l = Limiter::new(10, MINUTE);
        let passed: usize = std::thread::scope(|s| {
            let tries: Vec<_> = (0..100)
                .map(|_| s.spawn(|| l.hit("a").is_ok() as usize))
                .collect();
            tries.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(passed, 10);
    }

    #[test]
    fn full_map_shares_one_count() {
        let l = Limiter::new(1, MINUTE);
        let t = Instant::now();
        for i in 0..MAX_KEYS {
            l.hit_at(&i.to_string(), t).unwrap();
        }
        assert!(l.hit_at("new", t).is_ok());
        assert!(l.hit_at("newer", t).is_err());
        assert!(l.wait_at("newest", t).is_some());
        assert_eq!(l.len(), MAX_KEYS);
        // One new key's success must not clear what the others share.
        l.reset("new");
        assert!(l.hit_at("newer", t).is_err());
        // But an undone hit goes back to the shared count.
        l.undo("new");
        assert!(l.hit_at("newer", t).is_ok());
        let later = t + MINUTE;
        assert!(l.hit_at("new", later).is_ok());
        assert!(l.hit_at("newer", later).is_ok());
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn pruning_is_at_most_once_a_minute() {
        let short = Duration::from_secs(1);
        let l = Limiter::new(1, short);
        let t = Instant::now();
        l.hit_at("a", t).unwrap();
        l.hit_at("b", t + short * 30).unwrap();
        assert_eq!(l.len(), 2);
        l.hit_at("c", t + MINUTE).unwrap();
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn visitor_is_an_address_or_its_v6_network() {
        let v = |s: &str| visitor(s.parse().unwrap()).to_string();
        assert_eq!(v("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::");
        assert_eq!(v("::ffff:1.2.3.4"), "1.2.3.4");
        assert_eq!(v("1.2.3.4"), "1.2.3.4");
    }
}
