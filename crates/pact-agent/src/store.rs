//! The config in force: only ever replaced by a verified, newer one, and put
//! back if its file is changed or deleted.

use std::fs;
use std::path::PathBuf;

use pact_core::signed_key::VerifyingKey;
use pact_core::{Config, verify_config};

use crate::files::write_atomic;

pub struct ConfigStore {
    key: VerifyingKey,
    path: PathBuf,
    current: Option<(Config, String)>,
    /// After moving to another server, whose versions count from its own
    /// start: its first signed rules are taken even if numbered lower.
    take_any_version: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Offer {
    Applied(u64),
    NotNewer { offered: u64, current: u64 },
}

impl ConfigStore {
    /// Loads the saved config. The message says what happened, for the log.
    pub fn load(key: VerifyingKey, path: PathBuf) -> (Self, String) {
        let mut store = ConfigStore {
            key,
            path,
            current: None,
            take_any_version: false,
        };
        let message = match fs::read_to_string(&store.path) {
            Err(_) => "no rules yet".to_owned(),
            Ok(text) => match verify_config(&store.key, &text) {
                Ok(config) => {
                    let message = format!("loaded rules version {}", config.version);
                    store.current = Some((config, text));
                    message
                }
                Err(error) => format!("saved rules rejected: {error}"),
            },
        };
        (store, message)
    }

    pub fn config(&self) -> Option<&Config> {
        self.current.as_ref().map(|(config, _)| config)
    }

    pub fn version(&self) -> u64 {
        self.config().map_or(0, |config| config.version)
    }

    /// The next rules from a server are taken whatever their version.
    pub fn take_any_version_once(&mut self) {
        self.take_any_version = true;
    }

    pub fn takes_any_version(&self) -> bool {
        self.take_any_version
    }

    /// Takes `text` if it's validly signed and newer than what's in force,
    /// or, with `from_new_server`, if it's validly signed.
    pub fn offer(&mut self, text: &str, from_new_server: bool) -> Result<Offer, String> {
        let config = verify_config(&self.key, text).map_err(|e| e.to_string())?;
        let current = self.version();
        let any = from_new_server && self.take_any_version;
        if config.version <= current && !any {
            return Ok(Offer::NotNewer {
                offered: config.version,
                current,
            });
        }
        write_atomic(&self.path, text).map_err(|e| format!("could not save the rules: {e}"))?;
        let version = config.version;
        self.current = Some((config, text.to_owned()));
        if from_new_server {
            self.take_any_version = false;
        }
        Ok(Offer::Applied(version))
    }

    /// Writes the config back if its file no longer holds it. Returns a message
    /// when it did.
    pub fn guard(&self) -> Option<String> {
        let (_, text) = self.current.as_ref()?;
        if fs::read_to_string(&self.path).ok().as_deref() == Some(text.as_str()) {
            return None;
        }
        Some(match write_atomic(&self.path, text) {
            Ok(()) => "the rules file was changed or deleted: restored it".to_owned(),
            Err(error) => {
                format!("the rules file was changed or deleted, and restoring it failed: {error}")
            }
        })
    }
}
