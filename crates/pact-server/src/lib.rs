//! The Pact server: accounts and rights, the signed config, change requests,
//! and what devices report.

pub mod api;
pub mod auth;
pub mod db;
pub mod error;
pub mod web;

use std::sync::{Arc, Mutex, MutexGuard};

use pact_core::signed_key::SigningKey;
use rusqlite::Connection;

pub use api::router;

pub struct AppState {
    db: Mutex<Connection>,
    /// Signs configs. Removal tokens use a different key that stays offline.
    key: SigningKey,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(db: Connection, key: SigningKey) -> Shared {
        Arc::new(AppState {
            db: Mutex::new(db),
            key,
        })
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
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
