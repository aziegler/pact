//! What the Pact service, helper and setup tool share on Windows.
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};

use pact_agent::{Paths, State};
use pact_core::signed_key::VerifyingKey;
use pact_core::{Config, public_key_from_text, verify_config};

pub mod processes;
pub mod session;
pub mod user;

pub use pact_agent::{log_to, write_atomic};
pub use pact_core::Sample;

pub const SERVICE_NAME: &str = "PactService";
pub const SERVICE_EXE: &str = "pact-service.exe";
pub const HELPER_EXE: &str = "pact-helper.exe";

/// The helpers report to the service through this pipe.
pub const SAMPLE_PIPE: &str = r"\\.\pipe\PactSamples";

/// Set at build time, so replacing a file on the PC can't swap the key.
const BUILT_IN_KEY: &str = env!("PACT_BUILT_IN_KEY");

/// The server to enroll with when none is typed; may be empty.
pub const BUILT_IN_SERVER: &str = env!("PACT_BUILT_IN_SERVER");

pub fn public_key() -> Result<VerifyingKey, String> {
    if BUILT_IN_KEY.is_empty() {
        return Err(
            "built without a public key: set PACT_PUBLIC_KEY or create keys/pact.pub, then rebuild"
                .into(),
        );
    }
    public_key_from_text(BUILT_IN_KEY)
        .map_err(|e| format!("the built-in public key is invalid: {e}"))
}

fn known_folder(variable: &str, fallback: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(fallback))
}

/// Where the programs live: `C:\Program Files\Pact`.
pub fn program_dir() -> PathBuf {
    known_folder("ProgramFiles", r"C:\Program Files").join("Pact")
}

/// Where the data lives: `C:\ProgramData\Pact`. The service's agent keeps its
/// rules, server settings, usage and log there.
pub fn data_dir() -> PathBuf {
    known_folder("ProgramData", r"C:\ProgramData").join("Pact")
}

pub fn paths() -> Paths {
    Paths::new(data_dir())
}

/// Where setup drops a removal token for the service to act on.
pub fn removal_token_path() -> PathBuf {
    data_dir().join("remove.token")
}

pub fn load_config(path: &Path) -> Result<Config, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    verify_config(&public_key()?, &text).map_err(|e| format!("{}: {e}", path.display()))
}

/// This PC's name on the server, as the service last saved it, for night
/// windows that name devices.
pub fn device_name() -> Option<String> {
    let text = fs::read_to_string(paths().state()).ok()?;
    serde_json::from_str::<State>(&text).ok()?.device_name
}

/// Encodes a string for Windows APIs, with the terminating NUL.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
