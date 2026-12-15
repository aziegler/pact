//! The device agent, shared by every platform: it takes signed rules (from the
//! server or a file), counts time per group, warns, closes apps over budget,
//! locks at night, and reports usage and events. Each platform only supplies
//! a [`Platform`]: what's on screen, what's running, and how to close, notify
//! and lock.

mod agent;
pub mod browser;
pub mod clock;
pub mod files;
pub mod night;
pub mod platform;
pub mod state;
pub mod status;
pub mod store;
pub mod sync;
pub mod update;

pub use agent::{Agent, Options};

/// The commit this program was built from, set by CI; "dev" otherwise.
pub const VERSION: &str = match option_env!("PACT_COMMIT") {
    Some(commit) => commit,
    None => "dev",
};
pub use files::{Paths, log_to, write_atomic};
pub use platform::{Link, Platform, Process, Sample};
pub use state::State;
pub use status::status_text;
pub use sync::Settings;
pub use update::Update;
