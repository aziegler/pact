//! What the Pact service, helper and setup tool share on Windows.
#![cfg(windows)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use pact_core::signed_key::VerifyingKey;
use pact_core::{Config, public_key_from_text, verify_config};

pub const SERVICE_NAME: &str = "PactService";
pub const SERVICE_EXE: &str = "pact-service.exe";
pub const HELPER_EXE: &str = "pact-helper.exe";

const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Set at build time, so replacing a file on the PC can't swap the key.
const PUBLIC_KEY: &str = env!("PACT_PUBLIC_KEY");

pub fn public_key() -> VerifyingKey {
    public_key_from_text(PUBLIC_KEY).expect("PACT_PUBLIC_KEY was not a valid public key")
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

/// Where the data lives: `C:\ProgramData\Pact`.
pub fn data_dir() -> PathBuf {
    known_folder("ProgramData", r"C:\ProgramData").join("Pact")
}

/// The config in force. Only ever replaced after verification.
pub fn active_config_path() -> PathBuf {
    data_dir().join("active.signed.json")
}

/// Where setup drops a new config for the service to pick up.
pub fn incoming_config_path() -> PathBuf {
    data_dir().join("incoming.signed.json")
}

/// Where setup drops a removal token for the service to act on.
pub fn removal_token_path() -> PathBuf {
    data_dir().join("remove.token")
}

pub fn service_log_path() -> PathBuf {
    data_dir().join("service.log")
}

/// Today's usage per group, written by the service.
pub fn usage_path() -> PathBuf {
    data_dir().join("usage.json")
}

/// One line per finished day, for the history graph.
pub fn history_path() -> PathBuf {
    data_dir().join("history.jsonl")
}

/// The helpers report to the service through this pipe.
pub const SAMPLE_PIPE: &str = r"\\.\pipe\PactSamples";

pub use pact_core::Sample;

pub fn load_config(path: &std::path::Path) -> Result<Config, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    verify_config(&public_key(), &text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes through a temporary file, so a reader never sees half a config.
pub fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}

/// Appends a timestamped line, starting the file again past 1 MiB. Logging must
/// never stop enforcement, so failures are ignored.
pub fn log_to(path: &std::path::Path, message: &str) {
    if fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES) {
        let _ = fs::rename(path, path.with_extension("old.log"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(file, "{now} {message}");
    }
}

/// Encodes a string for Windows APIs, with the terminating NUL.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
