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
/// The same for shortcuts in the Startup folder.
const APPROVED_FOLDER_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
pub const SHORTCUT_NAME: &str = "Pact.lnk";

/// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\Pact.lnk`.
pub fn startup_shortcut() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| local_app_data().join("..").join("Roaming"))
        .join(r"Microsoft\Windows\Start Menu\Programs\Startup")
        .join(SHORTCUT_NAME)
}

/// Removes an entry's "turned off" mark in Task Manager's Startup apps.
/// The first byte of the value is odd when off (03), even when on (02, 06);
/// no value at all means on. Says whether it was off.
#[cfg(windows)]
fn turn_back_on(key: &str, name: &str) -> std::io::Result<bool> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegDeleteKeyValueW, RegGetValueW,
    };
    use windows::core::PCWSTR;

    let key = crate::wide(key);
    let name = crate::wide(name);
    let mut flags = [0u8; 12];
    let mut size = flags.len() as u32;
    // SAFETY: the strings are NUL-terminated and outlive the calls; the
    // buffer's size is passed in bytes.
    unsafe {
        let found = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(flags.as_mut_ptr().cast()),
            Some(&mut size),
        );
        if found.is_err() || size == 0 || flags[0] & 1 == 0 {
            return Ok(false);
        }
        RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
        )
        .ok()
        .map_err(std::io::Error::other)?;
    }
    Ok(true)
}

/// Writes a shortcut at `at` that starts `exe`.
#[cfg(windows)]
pub fn create_shortcut(exe: &std::path::Path, at: &std::path::Path) -> std::io::Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};

    if let Some(dir) = at.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let target = crate::wide(&exe.to_string_lossy());
    let dir = crate::wide(
        &exe.parent()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let description = crate::wide("Pact: starts at login");
    let file = crate::wide(&at.to_string_lossy());
    // SAFETY: COM is set up on this thread first (a second call is
    // harmless); every string is NUL-terminated and outlives the calls.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(std::io::Error::other)?;
        link.SetPath(PCWSTR(target.as_ptr()))
            .map_err(std::io::Error::other)?;
        link.SetWorkingDirectory(PCWSTR(dir.as_ptr()))
            .map_err(std::io::Error::other)?;
        link.SetDescription(PCWSTR(description.as_ptr()))
            .map_err(std::io::Error::other)?;
        let persist: IPersistFile = link.cast().map_err(std::io::Error::other)?;
        persist
            .Save(PCWSTR(file.as_ptr()), true)
            .map_err(std::io::Error::other)?;
    }
    Ok(())
}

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
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
    };
    use windows::core::PCWSTR;

    let wanted = format!("\"{}\"", exe.display());
    let run_key = crate::wide(RUN_SUBKEY);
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

        if turn_back_on(APPROVED_KEY, RUN_VALUE)? {
            fixed = Startup::TurnedOff;
        }
    }

    // The second way: a shortcut in the Startup folder, which Windows
    // handles apart from the registry. Two copies can't run at once.
    let shortcut = startup_shortcut();
    // Put back quietly: installs from before it had none.
    if !shortcut.exists() {
        create_shortcut(exe, &shortcut)?;
    }
    if turn_back_on(APPROVED_FOLDER_KEY, SHORTCUT_NAME)? {
        fixed = Startup::TurnedOff;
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
