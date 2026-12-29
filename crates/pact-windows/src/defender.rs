//! Microsoft Defender exclusions for Pact's folders.
//!
//! Defender's machine-learning detection has taken `pact-helper.exe` for a
//! trojan and deleted it: it watches the window in front and closes programs,
//! as spyware would, and each build is a new unsigned file. Only SYSTEM and
//! administrators can write to these folders, so excluding them doesn't let
//! anyone else slip a program past Defender.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The program folder, and the data folder where updates are downloaded.
pub fn folders() -> [PathBuf; 2] {
    [crate::program_dir(), crate::data_dir()]
}

/// Adds the exclusions, which needs administrator rights. Adding one that's
/// there already changes nothing. Fails if Defender isn't the antivirus in
/// use, or if a policy manages its exclusions.
pub fn exclude() -> Result<(), String> {
    let list = folders()
        .iter()
        .map(|folder| format!("'{}'", folder.display().to_string().replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &format!("Add-MpPreference -ExclusionPath {list} -ErrorAction Stop"),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run PowerShell: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    let first = error
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    Err(format!(
        "Defender didn't take the exclusions: {}",
        first.trim()
    ))
}
