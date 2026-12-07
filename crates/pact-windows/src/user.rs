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

/// `HKCU\...\Explorer\StartupApproved\Run`: where Task Manager's "Startup
/// apps" tab and Settings record that an entry was turned off.
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// What was wrong with starting at login, if anything.
#[derive(Debug, PartialEq, Eq)]
pub enum Startup {
    Fine,
    /// The entry was missing or pointed elsewhere.
    Missing,
    /// It was turned off in Task Manager or Settings.
    TurnedOff,
}

/// Makes sure `exe` starts at this account's login: puts the entry back and
/// turns it back on, and says what had to be fixed.
#[cfg(windows)]
pub fn ensure_startup(exe: &std::path::Path) -> std::io::Result<Startup> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW,
        RegGetValueW, RegSetKeyValueW,
    };
    use windows::core::PCWSTR;

    let wanted = format!("\"{}\"", exe.display());
    let run_key = crate::wide(RUN_SUBKEY);
    let approved_key = crate::wide(APPROVED_KEY);
    let value = crate::wide(RUN_VALUE);
    let mut fixed = Startup::Fine;

    // SAFETY: every string is NUL-terminated and outlives the calls; the
    // buffers' sizes are passed in bytes.
    unsafe {
        let mut buffer = [0u16; 1024];
        let mut size = (buffer.len() * 2) as u32;
        let found = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(run_key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        );
        let current = found
            .is_ok()
            .then(|| String::from_utf16_lossy(&buffer[..(size as usize / 2).saturating_sub(1)]));
        if !current.is_some_and(|c| c.eq_ignore_ascii_case(&wanted)) {
            let data = crate::wide(&wanted);
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(run_key.as_ptr()),
                PCWSTR(value.as_ptr()),
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
            .ok()
            .map_err(std::io::Error::other)?;
            fixed = Startup::Missing;
        }

        // The first byte is odd when the entry is turned off (03), even
        // when on (02, 06). No value at all means on.
        let mut flags = [0u8; 12];
        let mut size = flags.len() as u32;
        let found = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(approved_key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(flags.as_mut_ptr().cast()),
            Some(&mut size),
        );
        if found.is_ok() && size > 0 && flags[0] & 1 == 1 {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(approved_key.as_ptr()),
                PCWSTR(value.as_ptr()),
            )
            .ok()
            .map_err(std::io::Error::other)?;
            fixed = Startup::TurnedOff;
        }
    }
    Ok(fixed)
}

/// Removes the "downloaded from the internet" mark a copy keeps from the
/// zip: with it, Windows may hold the program back at login.
pub fn unblock(file: &std::path::Path) {
    let mut stream = file.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let _ = std::fs::remove_file(stream);
}
