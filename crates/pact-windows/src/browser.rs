//! Firefox on Windows: telling it where Pact's program is, and, on a PC where
//! Pact is installed for everyone, having it install the extension.

use std::fs;
use std::io;
use std::path::Path;

use pact_agent::browser::{EXTENSION_ID, HOST_NAME, host_manifest, run_host, started_by_firefox};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_MULTI_SZ, REG_SZ, REG_VALUE_TYPE,
    RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::PCWSTR;

use crate::{data_dir, user, wide, write_atomic};

/// The signed extension's version; empty in builds without one.
const EXTENSION_VERSION: &str = env!("PACT_EXTENSION_VERSION");
const POLICY_KEY: &str = r"SOFTWARE\Policies\Mozilla\Firefox";
const POLICY_VALUE: &str = "ExtensionSettings";

/// When Firefox started this program for the extension, does that until it
/// closes. Says whether it did: the program must then end.
pub fn host() -> bool {
    if !started_by_firefox() {
        return false;
    }
    run_host(&user::data_dir(), &[user::data_dir(), data_dir()]);
    true
}

/// Tells this account's Firefox that `program` answers the extension.
pub fn register(program: &Path) -> io::Result<()> {
    let dir = user::data_dir();
    fs::create_dir_all(&dir)?;
    let file = dir.join("firefox-host.json");
    let manifest = host_manifest(program);
    if fs::read_to_string(&file).ok().as_ref() != Some(&manifest) {
        write_atomic(&file, &manifest)?;
    }
    let key = format!(r"Software\Mozilla\NativeMessagingHosts\{HOST_NAME}");
    set(
        HKEY_CURRENT_USER,
        &key,
        None,
        REG_SZ,
        &file.to_string_lossy(),
    )
}

/// Has every Firefox on this PC install the extension from `server`, where it
/// can't be removed. Leaves alone a policy someone else set. Needs
/// administrator rights, which the service has.
pub fn require_extension(server: &str) -> io::Result<()> {
    if EXTENSION_VERSION.is_empty() {
        return Ok(());
    }
    if let Some(current) = policy()
        && !current.trim().is_empty()
        && !current.contains(EXTENSION_ID)
    {
        return Err(io::Error::other(
            "Firefox already has an ExtensionSettings policy",
        ));
    }
    let server = server.trim_end_matches('/');
    let policy = serde_json::json!({
        EXTENSION_ID: {
            "installation_mode": "force_installed",
            // A new address makes Firefox install the new version.
            "install_url":
                format!("{server}/downloads/pact-firefox.xpi?v={EXTENSION_VERSION}"),
            "private_browsing": true,
        }
    });
    set(
        HKEY_LOCAL_MACHINE,
        POLICY_KEY,
        Some(POLICY_VALUE),
        REG_MULTI_SZ,
        &policy.to_string(),
    )
}

/// Takes the policy away, if it's Pact's.
pub fn forget_extension() {
    if policy().is_some_and(|p| p.contains(EXTENSION_ID)) {
        let (key, value) = (wide(POLICY_KEY), wide(POLICY_VALUE));
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let _ = unsafe {
            RegDeleteKeyValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
            )
        };
    }
}

fn policy() -> Option<String> {
    let (key, value) = (wide(POLICY_KEY), wide(POLICY_VALUE));
    let mut buffer = vec![0u16; 32 * 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the strings are NUL-terminated and outlive the call; the
    // buffer's size is passed in bytes.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_MULTI_SZ | RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    read.is_ok()
        .then(|| String::from_utf16_lossy(&buffer[..size as usize / 2]).replace('\0', "\n"))
}

/// Sets a text value; `None` is the key's own.
fn set(
    root: HKEY,
    key: &str,
    value: Option<&str>,
    kind: REG_VALUE_TYPE,
    text: &str,
) -> io::Result<()> {
    let key = wide(key);
    let value = value.map(wide);
    let mut data = wide(text);
    if kind == REG_MULTI_SZ {
        // A list ends with an empty string.
        data.push(0);
    }
    // SAFETY: the strings are NUL-terminated and outlive the call; the
    // data's size is passed in bytes.
    unsafe {
        RegSetKeyValueW(
            root,
            PCWSTR(key.as_ptr()),
            value
                .as_ref()
                .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            kind.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
    }
    .ok()
    .map_err(io::Error::other)
}
