//! Slows down password guessing: wrong passwords are counted per address and
//! name, per name, and per address, and past a limit logins are refused until
//! the oldest failure is old enough. Kept in memory; a restart forgets it.

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;

/// How many wrong passwords, within how many seconds.
struct Limit {
    count: usize,
    window: i64,
}

/// Someone at one address trying one account: a forgotten password, or a
/// guess. Tight, and it doesn't stop anyone else.
const ADDRESS_AND_NAME: Limit = Limit {
    count: 5,
    window: 15 * 60,
};
/// One account from anywhere: guessing spread over many addresses.
const NAME: Limit = Limit {
    count: 20,
    window: 3600,
};
/// One address trying many names.
const ADDRESS: Limit = Limit {
    count: 50,
    window: 3600,
};
/// Past this many keys, expired ones are swept.
const SWEEP_AT: usize = 10_000;

#[derive(Default)]
pub struct LoginThrottle {
    failures: HashMap<String, VecDeque<i64>>,
}

impl LoginThrottle {
    fn keys(address: &str, name: &str) -> [(String, &'static Limit); 3] {
        let name = name.trim().to_lowercase();
        [
            (format!("an {address} {name}"), &ADDRESS_AND_NAME),
            (format!("n {name}"), &NAME),
            (format!("a {address}"), &ADDRESS),
        ]
    }

    /// `Err` with the seconds to wait, if a limit is reached.
    pub fn check(&mut self, address: &str, name: &str, now: i64) -> Result<(), i64> {
        let mut wait = 0;
        for (key, limit) in Self::keys(address, name) {
            let Some(times) = self.failures.get_mut(&key) else {
                continue;
            };
            times.retain(|t| now - t < limit.window);
            if times.len() >= limit.count
                && let Some(oldest) = times.front()
            {
                wait = wait.max(oldest + limit.window - now);
            }
        }
        if wait > 0 { Err(wait) } else { Ok(()) }
    }

    /// Records a wrong password. Returns whether it made the account itself
    /// hit a limit just now, which is worth telling someone about.
    pub fn failed(&mut self, address: &str, name: &str, now: i64) -> bool {
        if self.failures.len() > SWEEP_AT {
            self.failures
                .retain(|_, times| times.back().is_some_and(|t| now - t < NAME.window));
        }
        let mut reached = false;
        for (key, limit) in Self::keys(address, name) {
            let times = self.failures.entry(key).or_default();
            times.retain(|t| now - t < limit.window);
            times.push_back(now);
            let is_account = !std::ptr::eq(limit, &ADDRESS);
            if is_account && times.len() == limit.count {
                reached = true;
            }
        }
        reached
    }

    /// The right password: that address starts afresh for that account.
    pub fn succeeded(&mut self, address: &str, name: &str) {
        let [(key, _), ..] = Self::keys(address, name);
        self.failures.remove(&key);
    }
}

/// The address a request came from. Behind the reverse proxy on this machine
/// it's the one the proxy forwards; otherwise the connection's own, so a
/// client can't choose its address by sending the header itself.
pub struct ClientAddress(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientAddress {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        // The proxy appends the address it saw, so the last one is the one
        // to trust.
        let forwarded = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.rsplit(',').next())
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let address = match (peer, forwarded) {
            (Some(peer), _) if !peer.is_loopback() => peer.to_string(),
            (_, Some(forwarded)) => forwarded,
            (Some(peer), None) => peer.to_string(),
            (None, None) => "unknown".to_owned(),
        };
        Ok(ClientAddress(address))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_wrong_passwords_lock_that_address_out_of_that_account() {
        let mut throttle = LoginThrottle::default();
        for i in 0..4 {
            assert!(throttle.check("1.1.1.1", "parent", 100 + i).is_ok());
            assert!(!throttle.failed("1.1.1.1", "parent", 100 + i));
        }
        assert!(
            throttle.failed("1.1.1.1", "Parent ", 104),
            "names match loosely"
        );
        assert_eq!(throttle.check("1.1.1.1", "parent", 110), Err(15 * 60 - 10));
        // Others aren't affected.
        assert!(throttle.check("2.2.2.2", "parent", 110).is_ok());
        assert!(throttle.check("1.1.1.1", "him", 110).is_ok());
        // Until the oldest failure is old enough.
        assert!(throttle.check("1.1.1.1", "parent", 100 + 15 * 60).is_ok());
    }

    #[test]
    fn guessing_one_account_from_many_addresses_is_limited_too() {
        let mut throttle = LoginThrottle::default();
        let mut reached = false;
        for i in 0..20 {
            reached |= throttle.failed(&format!("10.0.0.{i}"), "parent", 100);
        }
        assert!(reached);
        assert!(throttle.check("10.0.1.1", "parent", 200).is_err());
        assert!(throttle.check("10.0.1.1", "him", 200).is_ok());
    }

    #[test]
    fn one_address_trying_many_names_is_limited() {
        let mut throttle = LoginThrottle::default();
        for i in 0..50 {
            throttle.failed("3.3.3.3", &format!("user{i}"), 100);
        }
        assert!(throttle.check("3.3.3.3", "someone-new", 200).is_err());
    }

    #[test]
    fn the_right_password_clears_that_address_and_account() {
        let mut throttle = LoginThrottle::default();
        for _ in 0..4 {
            throttle.failed("1.1.1.1", "parent", 100);
        }
        throttle.succeeded("1.1.1.1", "parent");
        for _ in 0..4 {
            throttle.failed("1.1.1.1", "parent", 101);
        }
        assert!(throttle.check("1.1.1.1", "parent", 102).is_ok());
    }
}
