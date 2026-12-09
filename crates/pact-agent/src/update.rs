//! Automatic updates. CI publishes each build's device programs on the
//! server with a list of them, signed by a release key that only CI holds.
//! The agent takes a build only if that list is signed by the release key
//! built into it, is newer than its own build, and every file matches the
//! list. Whoever controls the server alone can't push a program.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use pact_core::signed_key::VerifyingKey;
use pact_core::{Release, ReleaseFile, public_key_from_text, verify_release};
use sha2::{Digest, Sha256};

/// This program's build number, counted up by CI; 0 for other builds.
pub fn build() -> u64 {
    option_env!("PACT_BUILD")
        .and_then(|build| build.parse().ok())
        .unwrap_or(0)
}

/// The key release lists must be signed with, if this build has one.
/// Builds without it never update themselves.
pub fn release_key() -> Option<VerifyingKey> {
    option_env!("PACT_RELEASE_KEY").and_then(|text| public_key_from_text(text).ok())
}

/// Where the list is, on the server.
const LIST: &str = "downloads/release.signed.json";
const FIRST_CHECK: Duration = Duration::from_secs(60);
/// The list is a small file, and checking only downloads programs when
/// there is a newer build: often enough that a fix arrives within minutes.
const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// Larger than any program here; a list can't make it fill the disk.
const MAX_SIZE: u64 = 200_000_000;

/// A newer build, downloaded and checked, ready to install.
#[derive(Clone, Debug)]
pub struct Update {
    pub release: Release,
    /// Holds the files this platform asked for, under their release names.
    pub dir: PathBuf,
}

impl Update {
    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

type Outcome = Result<Option<Update>, String>;

pub(crate) struct Updater {
    key: VerifyingKey,
    files: Vec<String>,
    dir: PathBuf,
    next: Instant,
    running: Option<Receiver<Outcome>>,
    /// The newest build handed to the platform, not to offer it twice.
    offered: u64,
}

impl Updater {
    /// None without a release key, or when the platform needs no files.
    pub fn new(key: Option<VerifyingKey>, files: &[&str], dir: PathBuf) -> Option<Self> {
        if files.is_empty() {
            return None;
        }
        Some(Updater {
            key: key?,
            files: files.iter().map(|name| (*name).to_owned()).collect(),
            dir,
            next: Instant::now() + FIRST_CHECK,
            running: None,
            offered: build(),
        })
    }

    /// Starts a check when one is due. Never blocks.
    pub fn poll(&mut self, server: Option<&str>, at: Instant) {
        let Some(server) = server else { return };
        if self.running.is_some() || at < self.next {
            return;
        }
        self.next = at + CHECK_EVERY;
        let (sender, receiver) = mpsc::channel();
        let (server, key, files, dir, have) = (
            server.to_owned(),
            self.key,
            self.files.clone(),
            self.dir.clone(),
            self.offered,
        );
        thread::spawn(move || {
            let _ = sender.send(check(&server, &key, &files, &dir, have));
        });
        self.running = Some(receiver);
    }

    /// A finished check: an update to offer, an error to log, or nothing.
    pub fn finished(&mut self) -> Option<Outcome> {
        let outcome = self.running.as_ref()?.try_recv().ok()?;
        self.running = None;
        if let Ok(Some(update)) = &outcome {
            self.offered = update.release.build;
        }
        Some(outcome)
    }

    /// Checks again soon, such as after a failed install.
    pub fn retry_soon(&mut self, at: Instant) {
        self.next = at + FIRST_CHECK;
        self.offered = build();
    }
}

fn check(server: &str, key: &VerifyingKey, files: &[String], dir: &Path, have: u64) -> Outcome {
    let http: ureq::Agent = crate::sync::http_agent(DOWNLOAD_TIMEOUT);
    let text = get(&http, &format!("{server}/{LIST}"), 1_000_000)?;
    let Some(text) = text else {
        // No list on this server: nothing to update to.
        return Ok(None);
    };
    let text = String::from_utf8(text).map_err(|_| "the release list isn't text".to_owned())?;
    // A server without one answers with the dashboard's page instead.
    if !text.trim_start().starts_with('{') {
        return Ok(None);
    }
    let release = verify_release(key, &text)
        .map_err(|e| format!("refused the release list from the server: {e}"))?;
    if release.build <= have {
        return Ok(None);
    }
    let wanted: Vec<&ReleaseFile> = files
        .iter()
        .map(|name| {
            release
                .file(name)
                .ok_or_else(|| format!("build {} has no {name}", release.build))
        })
        .collect::<Result<_, _>>()?;

    let target = dir.join(release.build.to_string());
    if !all_present(&target, &wanted) {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
        for file in &wanted {
            download(&http, server, file, &target)?;
        }
    }
    Ok(Some(Update {
        release,
        dir: target,
    }))
}

/// Whether an earlier check already downloaded these files intact.
fn all_present(dir: &Path, files: &[&ReleaseFile]) -> bool {
    files
        .iter()
        .all(|file| fs::read(dir.join(&file.name)).is_ok_and(|bytes| matches(&bytes, file).is_ok()))
}

fn download(
    http: &ureq::Agent,
    server: &str,
    file: &ReleaseFile,
    dir: &Path,
) -> Result<(), String> {
    if file.size > MAX_SIZE || file.name.contains(['/', '\\']) || file.name.starts_with('.') {
        return Err(format!("refused {}: not a plain program file", file.name));
    }
    let bytes = get(
        http,
        &format!("{server}/downloads/{}", file.name),
        file.size + 1,
    )?
    .ok_or_else(|| format!("{} isn't on the server", file.name))?;
    matches(&bytes, file)?;
    let part = dir.join(format!("{}.part", file.name));
    fs::write(&part, &bytes).map_err(|e| format!("{}: {e}", part.display()))?;
    fs::rename(&part, dir.join(&file.name)).map_err(|e| format!("{}: {e}", file.name))
}

fn matches(bytes: &[u8], file: &ReleaseFile) -> Result<(), String> {
    if bytes.len() as u64 != file.size {
        return Err(format!("{}: wrong size", file.name));
    }
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if digest != file.sha256 {
        return Err(format!("{}: doesn't match the signed list", file.name));
    }
    Ok(())
}

/// The body of a GET, at most `limit` bytes; None for 404.
fn get(http: &ureq::Agent, url: &str, limit: u64) -> Result<Option<Vec<u8>>, String> {
    let mut response = http.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    match response.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        status => return Err(format!("{url}: the server answered {status}")),
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{url}: {e}"))?;
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_must_match_the_list() {
        let bytes = b"program";
        let file = ReleaseFile {
            name: "p".into(),
            size: 7,
            sha256: Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        };
        assert!(matches(bytes, &file).is_ok());
        assert!(matches(b"progra!", &file).is_err());
        assert!(matches(b"prog", &file).is_err());
    }
}
