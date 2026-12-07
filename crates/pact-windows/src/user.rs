//! Pact for one Windows account, without administrator rights: `pact-user.exe`
//! starts at that account's login. Easy to stop, but stopping is reported.

use std::path::PathBuf;

use pact_agent::Paths;

pub const USER_EXE: &str = "pact-user.exe";
/// Its value under `HKCU\...\CurrentVersion\Run`.
pub const RUN_VALUE: &str = "Pact";
pub const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `%LOCALAPPDATA%\Programs\Pact`.
pub fn program_dir() -> PathBuf {
    local_app_data().join("Programs").join("Pact")
}

/// `%LOCALAPPDATA%\Pact`: rules, server settings, usage and log.
pub fn data_dir() -> PathBuf {
    local_app_data().join("Pact")
}

pub fn paths() -> Paths {
    Paths::new(data_dir())
}

/// Dropped by `pact-setup uninstall --user`: the running program reports
/// that it's stopping, removes the file and ends.
pub fn stop_request() -> PathBuf {
    data_dir().join("stop.request")
}

/// Dropped by `pact-setup update --user`: the running program reports a
/// normal stop, removes the file and ends, so its file can be replaced.
pub fn update_request() -> PathBuf {
    data_dir().join("update.request")
}

pub fn installed() -> bool {
    program_dir().join(USER_EXE).exists()
}
