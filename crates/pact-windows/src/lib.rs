//! What the Pact service, helper and setup tool share on Windows.
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};

use pact_agent::{Paths, State};
use pact_core::signed_key::VerifyingKey;
use pact_core::{Config, public_key_from_text, verify_config};

pub mod audio;
pub mod banner;
pub mod browser;
pub mod defender;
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

/// Where `pact-setup update` puts new programs for the service to swap in.
/// Inside the programs folder, which only administrators can write to.
pub fn update_dir() -> PathBuf {
    program_dir().join("update")
}

/// Written last by `pact-setup update`, once the programs are all there.
pub const UPDATE_READY: &str = "ready";
/// Written by the service if the swap failed, with the reason.
pub const UPDATE_FAILED: &str = "failed";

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
    agent_state()?.device_name
}

/// What the service's agent last saved: the device's name, owner and
/// nights moved later. Readable from the helpers.
pub fn agent_state() -> Option<State> {
    let text = fs::read_to_string(paths().state()).ok()?;
    serde_json::from_str::<State>(&text).ok()
}

/// Messages the service leaves for the helpers to show on their banner.
fn notices_path() -> PathBuf {
    data_dir().join("notices.json")
}

/// How many recent messages the file keeps, for a helper that was busy.
const KEPT_NOTICES: usize = 5;

/// A message left by the service: its number, text and button, if any.
pub struct Notice {
    pub id: u64,
    pub text: String,
    /// Label and address.
    pub link: Option<(String, String)>,
}

/// Leaves a message for the helpers. Each gets a number higher than the last.
pub fn post_notice(text: &str, link: Option<(String, String)>) -> std::io::Result<()> {
    let mut notices = read_notices();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let id = notices.last().map_or(now, |last| now.max(last.id + 1));
    notices.push(Notice {
        id,
        text: text.to_owned(),
        link,
    });
    let skip = notices.len().saturating_sub(KEPT_NOTICES);
    let list: Vec<serde_json::Value> = notices
        .into_iter()
        .skip(skip)
        .map(|notice| {
            let (label, url) = notice.link.unzip();
            serde_json::json!({
                "id": notice.id,
                "text": notice.text,
                "link_label": label,
                "link_url": url,
            })
        })
        .collect();
    write_atomic(&notices_path(), &serde_json::Value::Array(list).to_string())
}

/// The messages left by the service, oldest first.
pub fn read_notices() -> Vec<Notice> {
    let Ok(text) = fs::read_to_string(notices_path()) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str(&text) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|notice| {
            let text = |key: &str| Some(notice.get(key)?.as_str()?.to_owned());
            Some(Notice {
                id: notice.get("id")?.as_u64()?,
                text: text("text")?,
                link: text("link_label").zip(text("link_url")),
            })
        })
        .collect()
}

/// Encodes a string for Windows APIs, with the terminating NUL.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
