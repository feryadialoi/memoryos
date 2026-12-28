//! Token buckets per key and per client address (SPEC section 9). In-process, so a limit applies per
//! server instance. The buckets of keys hold only keys that have authenticated, and those of addresses
//! are capped, so bad requests cannot grow either.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use uuid::Uuid;

struct Bucket {
    tokens: f64,
    updated: Instant,
}

pub struct RateLimiter {
    per_second: f64,
    buckets: Mutex<HashMap<Uuid, Bucket>>,
}

impl RateLimiter {
    /// The bucket holds one second of traffic.
    pub fn new(per_second: u32) -> Self {
        Self {
            per_second: f64::from(per_second),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// `Err` holds how long until one request would be allowed.
    pub fn check(&self, key: Uuid) -> Result<(), Duration> {
        self.check_at(key, Instant::now())
    }

    fn check_at(&self, key: Uuid, now: Instant) -> Result<(), Duration> {
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let bucket = buckets.entry(key).or_insert(Bucket {
            tokens: self.per_second,
            updated: now,
        });
        let elapsed = now.saturating_duration_since(bucket.updated).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.per_second).min(self.per_second);
        bucket.updated = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64(
                (1.0 - bucket.tokens) / self.per_second,
            ))
        }
    }
}

/// Tokens matching no key that one address may send at once, and how fast that budget returns.
/// Enough for a client with a stale token, far less than a guessing loop wants.
const FAILED_AUTH: Budget = Budget {
    burst: 100.0,
    per_second: 20.0,
};
/// Sign-ins and approvals of one address. Each writes a row, before anyone is known. An office behind
/// one address can still sign in together.
pub const SIGN_IN: Budget = Budget {
    burst: 60.0,
    per_second: 1.0,
};
/// Addresses remembered at once. One that spent nothing lately is forgotten first.
const MAX_ADDRESSES: usize = 10_000;

#[derive(Clone, Copy)]
pub struct Budget {
    burst: f64,
    per_second: f64,
}

/// One budget per client address.
pub struct AddressLimiter {
    budget: Budget,
    buckets: Mutex<HashMap<IpAddr, Bucket>>,
}

impl AddressLimiter {
    pub fn new(budget: Budget) -> Self {
        Self {
            budget,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Spends one, or says how long until there is one to spend.
    pub fn take(&self, address: IpAddr) -> Result<(), Duration> {
        let now = Instant::now();
        self.check_at(address, now)?;
        self.spend_at(address, now);
        Ok(())
    }

    fn check_at(&self, address: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut buckets = self.lock();
        let Some(bucket) = buckets.get_mut(&network(address)) else {
            return Ok(());
        };
        refill(bucket, self.budget, now);
        if bucket.tokens >= 1.0 {
            return Ok(());
        }
        Err(Duration::from_secs_f64(
            (1.0 - bucket.tokens) / self.budget.per_second,
        ))
    }

    fn spend_at(&self, address: IpAddr, now: Instant) {
        let mut buckets = self.lock();
        let address = network(address);
        if buckets.len() >= MAX_ADDRESSES && !buckets.contains_key(&address) {
            buckets.retain(|_, bucket| {
                refill(bucket, self.budget, now);
                bucket.tokens < self.budget.burst
            });
            // Ten thousand addresses at once is an attack from many places. Starting over costs a
            // burst each, and holding more would cost memory without end.
            if buckets.len() >= MAX_ADDRESSES {
                buckets.clear();
            }
        }
        let bucket = buckets.entry(address).or_insert(Bucket {
            tokens: self.budget.burst,
            updated: now,
        });
        refill(bucket, self.budget, now);
        // Requests already past the check can overdraw it, which only delays the refill.
        bucket.tokens = (bucket.tokens - 1.0).max(0.0);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, Bucket>> {
        self.buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One subscriber usually has a whole IPv6 /64, so its addresses share a budget.
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => {
            let [a, b, c, d, ..] = v6.segments();
            IpAddr::V6(Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// Spent only by tokens the database did not recognize.
pub struct FailedAuthLimiter {
    addresses: AddressLimiter,
    /// Hashes of tokens that have worked since start, at most one per key that exists. With the
    /// budget spent these still reach the database, so bad tokens cannot lock out working clients
    /// behind the same address.
    known: Mutex<HashSet<String>>,
}

impl FailedAuthLimiter {
    pub fn new() -> Self {
        Self {
            addresses: AddressLimiter::new(FAILED_AUTH),
            known: Mutex::new(HashSet::new()),
        }
    }

    /// Before the lookup. `Err` holds how long until the budget allows another unknown token.
    pub fn check(&self, address: IpAddr, token_hash: &str) -> Result<(), Duration> {
        self.check_at(address, token_hash, Instant::now())
    }

    pub fn failed(&self, address: IpAddr) {
        self.addresses.spend_at(address, Instant::now());
    }

    pub fn succeeded(&self, token_hash: &str) {
        let mut known = self.known();
        if !known.contains(token_hash) {
            known.insert(token_hash.to_owned());
        }
    }

    fn known(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.known
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn check_at(&self, address: IpAddr, token_hash: &str, now: Instant) -> Result<(), Duration> {
        if self.known().contains(token_hash) {
            return Ok(());
        }
        self.addresses.check_at(address, now)
    }
}

impl Default for FailedAuthLimiter {
    fn default() -> Self {
        Self::new()
    }
}

fn refill(bucket: &mut Bucket, budget: Budget, now: Instant) {
    let elapsed = now.saturating_duration_since(bucket.updated).as_secs_f64();
    bucket.tokens = (bucket.tokens + elapsed * budget.per_second).min(budget.burst);
    bucket.updated = now;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_a_burst_of_one_second_then_refuses() {
        let limiter = RateLimiter::new(3);
        let key = Uuid::now_v7();
        let now = Instant::now();
        for _ in 0..3 {
            assert!(limiter.check_at(key, now).is_ok());
        }
        let wait = limiter.check_at(key, now).expect_err("limited");
        assert!(wait > Duration::ZERO && wait <= Duration::from_secs(1));
    }

    #[test]
    fn refills_over_time_up_to_capacity() {
        let limiter = RateLimiter::new(2);
        let key = Uuid::now_v7();
        let now = Instant::now();
        limiter.check_at(key, now).expect("first");
        limiter.check_at(key, now).expect("second");
        assert!(limiter.check_at(key, now).is_err());
        let later = now + Duration::from_millis(500);
        assert!(limiter.check_at(key, later).is_ok());
        assert!(limiter.check_at(key, later).is_err());
        let much_later = later + Duration::from_secs(60);
        assert!(limiter.check_at(key, much_later).is_ok());
        assert!(limiter.check_at(key, much_later).is_ok());
        assert!(limiter.check_at(key, much_later).is_err());
    }

    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 7));
    const THERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 8));

    // spec: cloud-import.R-008 cloud-import.AC-008
    #[test]
    fn failed_tokens_spend_the_budget_of_their_address_alone() {
        let limiter = FailedAuthLimiter::new();
        let now = Instant::now();
        for _ in 0..100 {
            assert!(limiter.check_at(HERE, "bad", now).is_ok());
            limiter.addresses.spend_at(HERE, now);
        }
        assert!(limiter.check_at(HERE, "bad", now).is_err());
        // Any other unknown token from there shares it.
        assert!(limiter.check_at(HERE, "worse", now).is_err());
        assert!(limiter.check_at(THERE, "bad", now).is_ok());
        let later = now + Duration::from_millis(100);
        assert!(limiter.check_at(HERE, "bad", later).is_ok());
    }

    #[test]
    fn a_spent_budget_does_not_lock_out_a_token_that_has_worked() {
        let limiter = FailedAuthLimiter::new();
        limiter.succeeded("good");
        let now = Instant::now();
        for _ in 0..100 {
            limiter.addresses.spend_at(HERE, now);
        }
        assert!(limiter.check_at(HERE, "bad", now).is_err());
        assert!(limiter.check_at(HERE, "good", now).is_ok());
    }

    #[test]
    fn one_ipv6_subscriber_is_one_address() {
        let of = |text: &str| network(text.parse().expect("address"));
        assert_eq!(of("2001:db8:1:2::1"), of("2001:db8:1:2:ffff::9"));
        assert_ne!(of("2001:db8:1:2::1"), of("2001:db8:1:3::1"));
        assert_eq!(of("::ffff:203.0.113.7"), HERE);
    }

    #[test]
    fn remembered_addresses_are_bounded() {
        let limiter = AddressLimiter::new(SIGN_IN);
        let now = Instant::now();
        for number in 0..(MAX_ADDRESSES as u32 + 5) {
            limiter.spend_at(IpAddr::V4(number.into()), now);
        }
        assert!(limiter.lock().len() <= MAX_ADDRESSES);
    }

    #[test]
    fn keys_do_not_share_a_bucket() {
        let limiter = RateLimiter::new(1);
        let now = Instant::now();
        let first = Uuid::now_v7();
        limiter.check_at(first, now).expect("first key");
        assert!(limiter.check_at(first, now).is_err());
        assert!(limiter.check_at(Uuid::now_v7(), now).is_ok());
    }
}
