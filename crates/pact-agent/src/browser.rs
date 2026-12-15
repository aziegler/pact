//! Websites on a computer, from Pact's Firefox extension. Firefox starts this
//! program as the extension's "native messaging host": it gets the host names
//! of the tabs in use and leaves the sites in a file, which the agent reads
//! with each sample. Closing goes the other way, through a second file. No
//! network port is involved, and only the site's domain is ever written.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use pact_core::{Sample, site_of};
use serde::{Deserialize, Serialize};

use crate::clock::since_boot;
use crate::files::{Paths, write_atomic};
use crate::platform::Process;

pub const EXTENSION_ID: &str = "pact@aziegler.github.io";
/// What the extension asks Firefox to start.
pub const HOST_NAME: &str = "app.pact.sites";

const BROWSERS: [&str; 4] = ["firefox.exe", "firefox", "firefox-bin", "firefox-esr"];
/// The extension reports every 2 seconds; older reports don't count.
const FRESH: u64 = 6_000;
/// The agent asks again every second for as long as a site must stay closed.
const CLOSE_FOR: u64 = 4_000;
const TICK: Duration = Duration::from_millis(500);
const CHECK_PROGRAM: Duration = Duration::from_secs(10);
/// Far more than the extension ever sends.
const MAX_MESSAGE: u32 = 1024 * 1024;

fn now_ms() -> u64 {
    since_boot().map_or(0, |t| u64::try_from(t.as_millis()).unwrap_or(u64::MAX))
}

/// Whether something stamped `at` is at most `limit` milliseconds old. A
/// stamp from before a restart can be ahead of the counter.
fn recent(at: u64, limit: u64) -> bool {
    now_ms().checked_sub(at).is_some_and(|age| age <= limit)
}

fn is_browser(exe: &str) -> bool {
    BROWSERS.iter().any(|b| b.eq_ignore_ascii_case(exe))
}

// ------------------------------------------------------- what the agent reads

/// What one Firefox has open, left in `browser-<pid>.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Open {
    at_ms: u64,
    /// The site in the tab in front, when a Firefox window is in front.
    active: Option<String>,
    playing: Vec<String>,
}

fn is_report(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        n.strip_prefix("browser-")
            .and_then(|n| n.strip_suffix(".json"))
            .is_some_and(|pid| pid.parse::<u32>().is_ok())
    })
}

/// Puts sites in place of Firefox in `sample`, from the reports in `dir`.
/// Without a recent one, Firefox counts as itself.
pub fn name_sites(sample: &mut Sample, dir: &Path) {
    let in_front = is_browser(&sample.foreground_exe);
    if !in_front && !sample.playing.iter().any(|exe| is_browser(exe)) {
        return;
    }
    let reports: Vec<Open> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_report(path))
        .filter_map(|path| serde_json::from_str(&fs::read_to_string(path).ok()?).ok())
        .filter(|open: &Open| recent(open.at_ms, FRESH))
        .collect();
    if in_front && let Some(site) = reports.iter().find_map(|r| r.active.clone()) {
        sample.foreground_exe = site;
    }
    let playing: Vec<String> = reports.into_iter().flat_map(|r| r.playing).collect();
    if !playing.is_empty() {
        sample.playing.retain(|exe| !is_browser(exe));
        for site in playing {
            if !sample.playing.contains(&site) {
                sample.playing.push(site);
            }
        }
    }
}

/// Whether a name in a computer's sample is a site: programs there don't look
/// like domains.
fn is_site(name: &str) -> bool {
    site_of(name).as_deref() == Some(name)
}

/// The sites in `samples`, as programs the agent can ask to close. They have
/// no process of their own: their number is 0.
pub fn open_sites(samples: &[Sample]) -> Vec<Process> {
    let mut sites: Vec<Process> = Vec::new();
    for name in samples
        .iter()
        .flat_map(|s| std::iter::once(&s.foreground_exe).chain(&s.playing))
        .filter(|name| is_site(name))
    {
        if !sites.iter().any(|p| &p.exe == name) {
            sites.push(Process {
                pid: 0,
                exe: name.clone(),
            });
        }
    }
    sites
}

/// The sites to close, left in `browser-close.json` for the extension.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Closing {
    /// When it was last asked, and the page to open instead.
    sites: BTreeMap<String, (u64, Option<String>)>,
}

fn close_file(dir: &Path) -> PathBuf {
    dir.join("browser-close.json")
}

/// Asks the browsers to close sites.
pub struct Closer {
    file: PathBuf,
    closing: Closing,
}

impl Closer {
    pub fn new(dir: &Path) -> Self {
        Closer {
            file: close_file(dir),
            closing: Closing::default(),
        }
    }

    /// Asks for `process` to be closed if it's a site. `None` when it isn't.
    pub fn close(&mut self, process: &Process, page: Option<&str>) -> Option<bool> {
        if process.pid != 0 || !is_site(&process.exe) {
            return None;
        }
        self.closing
            .sites
            .retain(|_, (at, _)| recent(*at, CLOSE_FOR));
        self.closing
            .sites
            .insert(process.exe.clone(), (now_ms(), page.map(str::to_owned)));
        let text = serde_json::to_string(&self.closing).ok()?;
        Some(write_atomic(&self.file, &text).is_ok())
    }
}

// --------------------------------------------------- started by the extension

/// What Firefox reads to find this program.
pub fn host_manifest(program: &Path) -> String {
    serde_json::json!({
        "name": HOST_NAME,
        "description": "Pact: counts websites in the right group",
        "path": program,
        "type": "stdio",
        "allowed_extensions": [EXTENSION_ID],
    })
    .to_string()
}

/// Whether Firefox started this program for the extension: it gives the
/// manifest's path, then the extension's name.
pub fn started_by_firefox() -> bool {
    std::env::args().nth(2).as_deref() == Some(EXTENSION_ID)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Tab {
    id: i64,
    host: String,
}

#[derive(Debug, Default, Deserialize)]
struct Tabs {
    active: Option<Tab>,
    #[serde(default)]
    playing: Vec<Tab>,
}

impl Tabs {
    fn open(&self) -> Open {
        Open {
            at_ms: now_ms(),
            active: self.active.as_ref().and_then(|t| site_of(&t.host)),
            playing: self
                .playing
                .iter()
                .filter_map(|t| site_of(&t.host))
                .collect(),
        }
    }

    /// The message asking the extension to close what `closing` names.
    fn to_close(&self, closing: &Closing) -> Option<serde_json::Value> {
        let mut tabs: HashMap<i64, serde_json::Value> = HashMap::new();
        for tab in self.active.iter().chain(&self.playing) {
            if let Some(site) = site_of(&tab.host)
                && let Some((at, page)) = closing.sites.get(&site)
                && recent(*at, CLOSE_FOR)
            {
                tabs.insert(
                    tab.id,
                    serde_json::json!({ "id": tab.id, "host": tab.host, "url": page }),
                );
            }
        }
        (!tabs.is_empty())
            .then(|| serde_json::json!({ "close": tabs.into_values().collect::<Vec<_>>() }))
    }
}

/// One message: its length in 4 bytes, then JSON. `None` at the end.
fn read_message(input: &mut impl Read) -> Option<Tabs> {
    let mut length = [0; 4];
    input.read_exact(&mut length).ok()?;
    let length = u32::from_ne_bytes(length);
    if length > MAX_MESSAGE {
        return None;
    }
    let mut text = vec![0; length as usize];
    input.read_exact(&mut text).ok()?;
    serde_json::from_slice(&text).ok()
}

fn write_message(output: &mut impl Write, message: &serde_json::Value) -> io::Result<()> {
    let text = message.to_string();
    let length = u32::try_from(text.len()).map_err(io::Error::other)?;
    output.write_all(&length.to_ne_bytes())?;
    output.write_all(text.as_bytes())?;
    output.flush()
}

/// The build of the agent working in `dir`, as it last saved.
fn program_in(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(Paths::new(dir).state()).ok()?;
    let state: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(state.get("program")?.as_str()?.to_owned())
}

/// Passes messages between the extension and the agent until Firefox closes.
/// Reports go in `reports`; `agents` are the folders an agent may work in.
/// Also ends when an agent was updated, so the extension starts the new
/// program and the old one's file can be replaced.
pub fn run_host(reports: &Path, agents: &[PathBuf]) {
    let _ = fs::create_dir_all(reports);
    let file = reports.join(format!("browser-{}.json", std::process::id()));
    // Left by one that was killed.
    for entry in fs::read_dir(reports).into_iter().flatten().flatten() {
        let path = entry.path();
        let stale = || {
            let open: Option<Open> = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok();
            Some(!open.is_some_and(|o| recent(o.at_ms, 10 * FRESH)))
        };
        if is_report(&path) && stale() == Some(true) {
            let _ = fs::remove_file(&path);
        }
    }

    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Some(tabs) = read_message(&mut input) {
            if sender.send(tabs).is_err() {
                break;
            }
        }
    });
    let programs = || -> Vec<Option<String>> { agents.iter().map(|d| program_in(d)).collect() };
    let started_with = programs();
    let mut checked = Instant::now();
    let mut tabs = Tabs::default();
    loop {
        match messages.recv_timeout(TICK) {
            Ok(message) => {
                tabs = message;
                if let Ok(text) = serde_json::to_string(&tabs.open()) {
                    let _ = write_atomic(&file, &text);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        for dir in agents {
            let closing = fs::read_to_string(close_file(dir))
                .ok()
                .and_then(|text| serde_json::from_str::<Closing>(&text).ok());
            if let Some(message) = closing.and_then(|c| tabs.to_close(&c))
                && write_message(&mut io::stdout().lock(), &message).is_err()
            {
                let _ = fs::remove_file(&file);
                return;
            }
        }
        if checked.elapsed() >= CHECK_PROGRAM {
            checked = Instant::now();
            let updated = programs()
                .iter()
                .zip(&started_with)
                .any(|(now, then)| now.is_some() && then.is_some() && now != then);
            if updated {
                break;
            }
        }
    }
    let _ = fs::remove_file(&file);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pact-browser-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tabs(text: &str) -> Tabs {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn firefox_is_counted_as_the_site_it_shows() {
        let dir = folder("sample");
        let open = tabs(
            r#"{"active": {"id": 1, "host": "docs.rust-lang.org"},
                "playing": [{"id": 2, "host": "www.youtube.com"}]}"#,
        )
        .open();
        fs::write(
            dir.join("browser-7.json"),
            serde_json::to_string(&open).unwrap(),
        )
        .unwrap();

        let firefox = || Sample {
            foreground_exe: "firefox.exe".into(),
            idle_seconds: 0,
            playing: vec!["Firefox.exe".into(), "vlc.exe".into()],
        };
        let mut sample = firefox();
        name_sites(&mut sample, &dir);
        assert_eq!(sample.foreground_exe, "rust-lang.org");
        assert_eq!(sample.playing, ["vlc.exe", "youtube.com"]);
        let sites: Vec<String> = open_sites(&[sample]).into_iter().map(|p| p.exe).collect();
        assert_eq!(sites, ["rust-lang.org", "youtube.com"]);

        // Another program in front stays itself.
        let mut sample = Sample {
            foreground_exe: "game.exe".into(),
            ..Sample::default()
        };
        name_sites(&mut sample, &dir);
        assert_eq!(sample.foreground_exe, "game.exe");

        // An old report, as when the extension is turned off, doesn't count.
        let old = Open {
            at_ms: now_ms().saturating_sub(FRESH + 1000),
            ..open
        };
        fs::write(
            dir.join("browser-7.json"),
            serde_json::to_string(&old).unwrap(),
        )
        .unwrap();
        let mut sample = firefox();
        name_sites(&mut sample, &dir);
        assert_eq!(sample, firefox());
    }

    #[test]
    fn only_tabs_on_a_closed_site_are_closed() {
        let dir = folder("close");
        let mut closer = Closer::new(&dir);
        let process = |pid, exe: &str| Process {
            pid,
            exe: exe.into(),
        };
        // Real programs aren't its business.
        assert_eq!(closer.close(&process(12, "vlc"), None), None);
        let page = Some("https://pact.example/limit");
        assert_eq!(closer.close(&process(0, "youtube.com"), page), Some(true));

        let closing: Closing =
            serde_json::from_str(&fs::read_to_string(close_file(&dir)).unwrap()).unwrap();
        let open = tabs(
            r#"{"active": {"id": 1, "host": "m.youtube.com"},
                "playing": [{"id": 1, "host": "m.youtube.com"}, {"id": 3, "host": "bbc.co.uk"}]}"#,
        );
        assert_eq!(
            open.to_close(&closing).unwrap(),
            serde_json::json!({"close": [{"id": 1, "host": "m.youtube.com", "url": page}]})
        );
        assert!(Tabs::default().to_close(&closing).is_none());
    }

    #[test]
    fn messages_are_read_as_firefox_sends_them() {
        let text = br#"{"active":null,"playing":[]}"#;
        let mut bytes = (text.len() as u32).to_ne_bytes().to_vec();
        bytes.extend_from_slice(text);
        let mut input = bytes.as_slice();
        assert!(read_message(&mut input).is_some());
        assert!(read_message(&mut input).is_none(), "the end");
        assert!(read_message(&mut &u32::MAX.to_ne_bytes()[..]).is_none());
    }
}
