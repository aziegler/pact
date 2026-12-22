//! Platform-independent rules for Pact: what the schedule means, and which
//! configuration a device is allowed to believe.

pub mod budget;
pub mod event;
pub mod names;
pub mod pairing;
pub mod sample;
pub mod schedule;
#[cfg(feature = "signing")]
pub mod signed;
pub mod site;

/// Key types, re-exported so other crates needn't depend on the crypto crate.
#[cfg(feature = "signing")]
pub mod signed_key {
    pub use ed25519_dalek::{SigningKey, VerifyingKey};
}

pub use budget::{
    ADD_TO_SESSION_FOR, Counting, DayRule, Group, Ledger, Limits, MAX_APP_NAME, MAX_APPS_PER_DAY,
    NIGHT_DELAY, NO_LIMIT, Notice, OTHER_APPS, OTHERS_GROUP, Others, Review, Session, Sessions,
    Taken, is_protected,
};
pub use event::EventKind;
pub use names::default_label;
pub use sample::Sample;
pub use schedule::{
    Config, ConfigError, Delay, NightWindow, Rules, Schedule, Warning, WarningTracker,
};
#[cfg(feature = "signing")]
pub use signed::{
    Release, ReleaseFile, SignedError, generate_key, public_key_from_text, public_key_to_text,
    sign_config, sign_release, sign_removal, signing_key_from_text, signing_key_to_text,
    verify_config, verify_release, verify_removal,
};
pub use site::{Kind, PRIVATE_SITES, covers, kind_of, site_of};
