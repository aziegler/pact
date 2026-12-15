//! The Pact server: accounts and rights, the signed config, change requests,
//! and what devices report.

pub mod api;
pub mod auth;
pub mod db;
pub mod error;
pub mod groups;
pub mod limit_page;
pub mod push;
pub mod throttle;
pub mod web;
pub mod zone;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use pact_core::signed_key::SigningKey;
use rusqlite::Connection;

use crate::push::Push;
use crate::throttle::LoginThrottle;

pub use api::router;

pub struct AppState {
    db: Mutex<Connection>,
    /// Signs configs. Removal tokens use a different key that stays offline.
    key: SigningKey,
    push: Push,
    /// When wrong pairing codes were tried recently, to slow down guessing.
    pair_failures: Mutex<VecDeque<i64>>,
    logins: Mutex<LoginThrottle>,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(db: Connection, key: SigningKey) -> rusqlite::Result<Shared> {
        AppState::with_delivery(db, key, push::deliver_over_https())
    }

    /// With notifications going through `deliver`, for tests.
    pub fn with_delivery(
        db: Connection,
        key: SigningKey,
        deliver: push::Deliver,
    ) -> rusqlite::Result<Shared> {
        let push = Push::load_or_create(&db, deliver)?;
        // Households from before groups were shared, or with someone new.
        if let Err(error) = api::share_groups(&db, &key) {
            eprintln!("couldn't share the groups between people: {error:?}");
        }
        Ok(Arc::new(AppState {
            db: Mutex::new(db),
            key,
            push,
            pair_failures: Mutex::new(VecDeque::new()),
            logins: Mutex::new(LoginThrottle::default()),
        }))
    }

    /// Queries are short, so one connection behind a lock is plenty for a
    /// household.
    pub fn db(&self) -> MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn key(&self) -> &SigningKey {
        &self.key
    }

    pub fn push(&self) -> &Push {
        &self.push
    }

    pub fn logins(&self) -> MutexGuard<'_, LoginThrottle> {
        self.logins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn pair_failures(&self) -> MutexGuard<'_, VecDeque<i64>> {
        self.pair_failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
