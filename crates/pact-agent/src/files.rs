//! Where the agent keeps its files, and how it writes them.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// The agent's folder. Each platform decides where it is.
#[derive(Clone, Debug)]
pub struct Paths {
    pub dir: PathBuf,
}

impl Paths {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Paths { dir: dir.into() }
    }

    /// The signed rules in force.
    pub fn active_config(&self) -> PathBuf {
        self.dir.join("active.signed.json")
    }

    /// Where a signed config can be dropped for the agent to pick up.
    pub fn incoming_config(&self) -> PathBuf {
        self.dir.join("incoming.signed.json")
    }

    /// The server's address and this device's token.
    pub fn settings(&self) -> PathBuf {
        self.dir.join("agent.json")
    }

    /// Today's usage, and what hasn't reached the server yet.
    pub fn state(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    pub fn log(&self) -> PathBuf {
        self.dir.join("agent.log")
    }
}

/// Writes through a temporary file, so a reader never sees half a file.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}

/// Appends a timestamped line, starting the file again past 1 MiB. Logging must
/// never stop enforcement, so failures are ignored.
pub fn log_to(path: &Path, message: &str) {
    if fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES) {
        let _ = fs::rename(path, path.with_extension("old.log"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(file, "{now} {message}");
    }
}
