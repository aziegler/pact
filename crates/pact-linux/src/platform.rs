//! The Linux side of the agent, for an X11 desktop: the window in front and
//! idle time from the X server, programs from /proc, signals to close them,
//! notify-send for messages and loginctl (or a chosen command) to lock.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pact_agent::browser::{self, Closer};
use pact_agent::{Link, Platform, Process, Sample};
use x11rb::connection::Connection;
use x11rb::protocol::screensaver::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

/// How often to try the X server again after losing it.
const RECONNECT_EVERY: Duration = Duration::from_secs(10);
/// A program still running this long after being asked to close is killed.
const KILL_AFTER: Duration = Duration::from_secs(3);

pub struct Linux {
    x: Option<X>,
    last_attempt: Option<Instant>,
    x_problem: Option<String>,
    /// Runs instead of `loginctl lock-session`, such as `["i3lock", "-n"]`.
    lock_command: Option<Vec<String>>,
    locker: Option<Child>,
    asked_to_close: HashMap<u32, Instant>,
    uid: u32,
    /// Programs playing sound, and when that was asked.
    playing: Option<(Instant, Vec<String>)>,
    /// Where the Firefox extension's reports are.
    dir: PathBuf,
    /// What was in front and playing at the last look.
    last: Vec<Sample>,
    closer: Closer,
}

/// How often to ask the sound server which programs play sound.
const PLAYING_EVERY: Duration = Duration::from_secs(5);

impl Linux {
    pub fn new(lock_command: Option<Vec<String>>, dir: PathBuf) -> Self {
        Linux {
            x: None,
            last_attempt: None,
            x_problem: None,
            lock_command,
            locker: None,
            asked_to_close: HashMap::new(),
            // SAFETY: getuid has no preconditions and can't fail.
            uid: unsafe { libc::getuid() },
            playing: None,
            closer: Closer::new(&dir),
            dir,
            last: Vec::new(),
        }
    }

    /// Programs playing sound, from PulseAudio or PipeWire, at most every
    /// few seconds.
    fn playing(&mut self) -> Vec<String> {
        if let Some((at, names)) = &self.playing
            && at.elapsed() < PLAYING_EVERY
        {
            return names.clone();
        }
        let names = Command::new("pactl")
            .args(["list", "sink-inputs"])
            .env("LC_ALL", "C")
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| playing_from(&String::from_utf8_lossy(&out.stdout)))
            .unwrap_or_default();
        self.playing = Some((Instant::now(), names.clone()));
        names
    }

    fn x(&mut self) -> Option<&X> {
        if self.x.is_none()
            && self
                .last_attempt
                .is_none_or(|at| at.elapsed() >= RECONNECT_EVERY)
        {
            self.last_attempt = Some(Instant::now());
            match X::connect() {
                Ok(x) => {
                    eprintln!("connected to the X server");
                    self.x = Some(x);
                    self.x_problem = None;
                }
                Err(error) => self.problem(error),
            }
        }
        self.x.as_ref()
    }

    /// Printed once per distinct problem, for the journal.
    fn problem(&mut self, error: String) {
        if self.x_problem.as_ref() != Some(&error) {
            eprintln!("X server: {error}");
            self.x_problem = Some(error);
        }
    }
}

impl Platform for Linux {
    fn samples(&mut self) -> Vec<Sample> {
        let Some(x) = self.x() else {
            return Vec::new();
        };
        match x.sample() {
            Ok(mut sample) => {
                sample.playing = self.playing();
                browser::name_sites(&mut sample, &self.dir);
                self.last = vec![sample];
                self.last.clone()
            }
            Err(error) => {
                self.x = None;
                self.problem(error);
                Vec::new()
            }
        }
    }

    fn processes(&mut self) -> Vec<Process> {
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
                // Others' programs can't be closed by this user anyway.
                if self.uid != 0 && entry.metadata().ok()?.uid() != self.uid {
                    return None;
                }
                Some(Process {
                    pid,
                    exe: exe_name(pid)?,
                })
            })
            .chain(browser::open_sites(&self.last))
            .collect()
    }

    fn close(&mut self, process: &Process, page: Option<&str>) -> bool {
        self.closer
            .close(process, page)
            .unwrap_or_else(|| self.terminate(process))
    }

    fn terminate(&mut self, process: &Process) -> bool {
        self.asked_to_close
            .retain(|_, at| at.elapsed() < Duration::from_secs(60));
        let signal = match self.asked_to_close.get(&process.pid) {
            Some(at) if at.elapsed() >= KILL_AFTER => libc::SIGKILL,
            Some(_) => return true,
            None => libc::SIGTERM,
        };
        self.asked_to_close.insert(process.pid, Instant::now());
        let Ok(pid) = libc::pid_t::try_from(process.pid) else {
            return false;
        };
        // SAFETY: kill only sends a signal; a pid that's gone just fails.
        unsafe { libc::kill(pid, signal) == 0 }
    }

    fn notify(&mut self, text: &str) {
        notify_plain(text);
    }

    /// With a button: notify-send waits for a click and prints the
    /// button's name. Older versions without buttons fail at once, and then
    /// the plain message is shown.
    fn notify_with_link(&mut self, text: &str, link: &Link) {
        let spawned = Command::new("notify-send")
            .args(["--app-name=Pact", "--urgency=critical"])
            .arg(format!("--action=more={}", link.label))
            .args(["Pact", text])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(child) = spawned else {
            return notify_plain(text);
        };
        let text = text.to_owned();
        let url = link.url.clone();
        thread::spawn(move || {
            let Ok(output) = child.wait_with_output() else {
                return;
            };
            if !output.status.success() {
                notify_plain(&text);
            } else if String::from_utf8_lossy(&output.stdout).trim() == "more"
                && (url.starts_with("https://") || url.starts_with("http://"))
            {
                let _ = Command::new("xdg-open")
                    .arg(&url)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        });
    }

    fn lock(&mut self) {
        // A locker that stays running until unlock, such as `i3lock -n`,
        // means the screen is still locked.
        if let Some(child) = &mut self.locker
            && matches!(child.try_wait(), Ok(None))
        {
            return;
        }
        let command = match &self.lock_command {
            Some(command) if !command.is_empty() => command.clone(),
            _ => match graphical_session() {
                Some(session) => vec!["loginctl".into(), "lock-session".into(), session],
                None => {
                    eprintln!("can't lock: no graphical session found");
                    return;
                }
            },
        };
        match Command::new(&command[0])
            .args(&command[1..])
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(child) => self.locker = Some(child),
            Err(error) => eprintln!("can't lock with {command:?}: {error}"),
        }
    }
}

/// The user's graphical login session, for loginctl.
fn graphical_session() -> Option<String> {
    if let Ok(id) = std::env::var("XDG_SESSION_ID")
        && !id.is_empty()
    {
        return Some(id);
    }
    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    let output = Command::new("loginctl")
        .args([
            "show-user",
            &uid.to_string(),
            "--property=Display",
            "--value",
        ])
        .output()
        .ok()?;
    let id = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!id.is_empty()).then_some(id)
}

/// The program's file name. Windows games under Wine are named after their
/// `.exe`, so groups can list the same name on Windows and Linux.
/// The programs of the streams that aren't paused ("corked"), from
/// `pactl list sink-inputs`.
fn playing_from(listing: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut corked = true;
    let mut pid: Option<u32> = None;
    let finish = |corked: bool, pid: Option<u32>, names: &mut Vec<String>| {
        if !corked
            && let Some(name) = pid.and_then(exe_name)
            && !names.contains(&name)
        {
            names.push(name);
        }
    };
    for line in listing.lines() {
        let line = line.trim();
        if line.starts_with("Sink Input #") {
            finish(corked, pid, &mut names);
            corked = true;
            pid = None;
        } else if let Some(value) = line.strip_prefix("Corked:") {
            corked = value.trim() != "no";
        } else if let Some(value) = line.strip_prefix("application.process.id = ") {
            pid = value.trim_matches('"').parse().ok();
        }
    }
    finish(corked, pid, &mut names);
    names
}

pub fn exe_name(pid: u32) -> Option<String> {
    let proc = Path::new("/proc").join(pid.to_string());
    let exe = fs::read_link(proc.join("exe"))
        .ok()
        .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        // The kernel adds " (deleted)" when the file was replaced while the
        // program runs, as when Firefox updates itself.
        .map(|name| {
            name.strip_suffix(" (deleted)")
                .map(str::to_owned)
                .unwrap_or(name)
        });
    let Some(exe) = exe else {
        // Not allowed to read the link, or a kernel thread.
        let comm = fs::read_to_string(proc.join("comm")).ok()?;
        let comm = comm.trim();
        return (!comm.is_empty()).then(|| comm.to_owned());
    };
    if exe.starts_with("wine")
        && let Some(windows_exe) = fs::read(proc.join("cmdline")).ok().and_then(|bytes| {
            let first = bytes.split(|&b| b == 0).next()?;
            let first = String::from_utf8_lossy(first).into_owned();
            let name = first.rsplit(['/', '\\']).next()?.to_owned();
            name.to_lowercase().ends_with(".exe").then_some(name)
        })
    {
        return Some(windows_exe);
    }
    Some(exe)
}

/// A desktop notification without buttons.
fn notify_plain(text: &str) {
    let spawned = Command::new("notify-send")
        .args(["--app-name=Pact", "--urgency=critical", "Pact", text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match spawned {
        // Reaped on another thread, so it never becomes a zombie.
        Ok(mut child) => {
            thread::spawn(move || child.wait());
        }
        Err(error) => eprintln!("could not show a notification: {error}"),
    }
}

struct X {
    connection: RustConnection,
    root: Window,
    active_window: u32,
    window_pid: u32,
}

impl X {
    fn connect() -> Result<X, String> {
        let (connection, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
        let root = connection.setup().roots[screen].root;
        let atom = |name: &[u8]| -> Result<u32, String> {
            Ok(connection
                .intern_atom(false, name)
                .map_err(|e| e.to_string())?
                .reply()
                .map_err(|e| e.to_string())?
                .atom)
        };
        let active_window = atom(b"_NET_ACTIVE_WINDOW")?;
        let window_pid = atom(b"_NET_WM_PID")?;
        connection
            .screensaver_query_version(1, 1)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| format!("no screen saver extension, so no idle time: {e}"))?;
        Ok(X {
            connection,
            root,
            active_window,
            window_pid,
        })
    }

    fn sample(&self) -> Result<Sample, String> {
        let idle = self
            .connection
            .screensaver_query_info(self.root)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .ms_since_user_input;
        let window = self.property(self.root, self.active_window, AtomEnum::WINDOW)?;
        let exe = window
            .filter(|&w| w != 0)
            .map(|w| self.property(w, self.window_pid, AtomEnum::CARDINAL))
            .transpose()?
            .flatten()
            .and_then(exe_name)
            .unwrap_or_default();
        Ok(Sample {
            foreground_exe: exe,
            idle_seconds: u64::from(idle) / 1000,
            playing: Vec::new(),
        })
    }

    /// A single 32-bit property, if the window has it.
    fn property(
        &self,
        window: Window,
        property: u32,
        kind: AtomEnum,
    ) -> Result<Option<u32>, String> {
        let reply = self
            .connection
            .get_property(false, window, property, kind, 0, 1)
            .map_err(|e| e.to_string())?
            .reply();
        // The window can close between the two requests.
        let Ok(reply) = reply else {
            return Ok(None);
        };
        Ok(reply.value32().and_then(|mut values| values.next()))
    }
}

#[test]
fn playing_streams_are_the_ones_not_corked() {
    let me = std::process::id();
    let listing = format!(
        "Sink Input #1\n\tCorked: yes\n\tProperties:\n\t\tapplication.process.id = \"{me}\"\n\
         Sink Input #2\n\tCorked: no\n\tProperties:\n\t\tapplication.process.id = \"{me}\"\n"
    );
    assert_eq!(playing_from(&listing), vec![exe_name(me).unwrap()]);
    let paused = "Sink Input #1\n\tCorked: yes\n\t\tapplication.process.id = \"1\"\n";
    assert!(playing_from(paused).is_empty());
}
