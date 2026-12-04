//! Counts time per group, saves it, warns, and closes apps that are over
//! their budget for the day.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant};

use pact_core::{Counting, Ledger, Limits, Notice};
use pact_windows::{history_path, usage_path, wide, write_atomic};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTSSendMessageW};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MESSAGEBOX_RESULT,
};
use windows::core::PCWSTR;

use crate::log;
use crate::samples::{Samples, foreground_programs};

const SAVE_EVERY: Duration = Duration::from_secs(30);
/// A longer gap between ticks means the PC slept or the service stalled, and
/// that time isn't counted.
const MAX_GAP: Duration = Duration::from_secs(10);
/// How often to say an app was closed, at most, per group.
const CLOSE_NOTICE_EVERY: Duration = Duration::from_secs(60);

pub struct Usage {
    ledger: Ledger,
    /// Time not yet counted because it's less than a whole second.
    carry: Duration,
    last_tick: Instant,
    last_save: Instant,
    unsaved: bool,
    last_close_notice: HashMap<String, Instant>,
}

impl Usage {
    /// Continues today's totals after a restart, if they were saved.
    pub fn load(limits: &Limits) -> Self {
        let today = limits.day_of(chrono::Local::now().naive_local());
        let ledger = match fs::read_to_string(usage_path()) {
            Ok(text) => match serde_json::from_str::<Ledger>(&text) {
                Ok(ledger) => ledger,
                Err(error) => {
                    log(&format!(
                        "usage file unreadable, starting from zero: {error}"
                    ));
                    Ledger::new(today)
                }
            },
            Err(_) => {
                log("no usage file, starting from zero");
                Ledger::new(today)
            }
        };
        let mut usage = Usage {
            ledger,
            carry: Duration::ZERO,
            last_tick: Instant::now(),
            last_save: Instant::now(),
            unsaved: false,
            last_close_notice: HashMap::new(),
        };
        // A saved ledger from an earlier day goes to the history.
        usage.roll(today);
        usage
    }

    /// `night` pauses counting: the PC is locked then, and an app left open
    /// shouldn't use up the next day's budget.
    pub fn tick(&mut self, limits: &Limits, samples: &Samples, sessions: &[u32], night: bool) {
        self.roll(limits.day_of(chrono::Local::now().naive_local()));

        let elapsed = self.last_tick.elapsed();
        self.last_tick = Instant::now();
        if elapsed <= MAX_GAP {
            self.carry += elapsed;
        }
        let whole = self.carry.as_secs();
        self.carry -= Duration::from_secs(whole);

        let processes = running_processes();
        let on_screen = foreground_programs(
            samples,
            Duration::from_secs(u64::from(limits.idle_minutes) * 60),
        );
        let active: BTreeSet<String> = limits
            .groups
            .iter()
            .filter(|group| match group.counting {
                Counting::Foreground => on_screen.iter().any(|exe| group.matches(exe)),
                Counting::Running => processes.iter().any(|(_, exe)| group.matches(exe)),
            })
            .map(|group| group.name.clone())
            .collect();

        let whole = if night { 0 } else { whole };
        for group in &active {
            self.ledger.add(group, whole);
        }
        if whole > 0 && !active.is_empty() {
            self.unsaved = true;
        }

        let review = self.ledger.review(limits, &active);
        if !review.notices.is_empty() {
            self.unsaved = true;
        }
        for notice in &review.notices {
            let text = match notice {
                Notice::Warning {
                    group,
                    minutes_left,
                } => format!(
                    "{group}: {minutes_left} {} left today.",
                    plural(*minutes_left)
                ),
                Notice::LimitReached {
                    group,
                    grace_minutes: 0,
                } => format!("{group}: today's limit is reached. The apps will close now."),
                Notice::LimitReached {
                    group,
                    grace_minutes,
                } => format!(
                    "{group}: today's limit is reached. You have {grace_minutes} more {}, \
                     then the apps will close.",
                    plural(*grace_minutes)
                ),
            };
            log(&text);
            show(sessions, &text);
        }

        for name in &review.closed {
            let Some(group) = limits.groups.iter().find(|g| &g.name == name) else {
                continue;
            };
            let targets: Vec<&(u32, String)> = processes
                .iter()
                .filter(|(_, exe)| group.matches(exe))
                .collect();
            if targets.is_empty() {
                continue;
            }
            let failed: Vec<&str> = targets
                .iter()
                .filter(|(pid, _)| !terminate(*pid))
                .map(|(_, exe)| exe.as_str())
                .collect();

            let quiet = self
                .last_close_notice
                .get(name)
                .is_some_and(|at| at.elapsed() < CLOSE_NOTICE_EVERY);
            if !quiet {
                self.last_close_notice.insert(name.clone(), Instant::now());
                let text = format!("{name}: today's limit is used up, so its apps were closed.");
                log(&text);
                if !failed.is_empty() {
                    log(&format!("could not close: {}", failed.join(", ")));
                }
                show(sessions, &text);
            }
        }

        if self.unsaved && self.last_save.elapsed() >= SAVE_EVERY {
            self.save();
        }
    }

    pub fn save(&mut self) {
        match serde_json::to_string_pretty(&self.ledger) {
            Ok(text) => {
                if let Err(error) = write_atomic(&usage_path(), &text) {
                    log(&format!("could not save usage: {error}"));
                    return;
                }
                self.unsaved = false;
                self.last_save = Instant::now();
            }
            Err(error) => log(&format!("could not encode usage: {error}")),
        }
    }

    fn roll(&mut self, today: chrono::NaiveDate) {
        let Some(finished) = self.ledger.roll_to(today) else {
            return;
        };
        let line = serde_json::json!({ "day": finished.day, "seconds": finished.seconds });
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .open(history_path())
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = appended {
            log(&format!(
                "could not save the history for {}: {error}",
                finished.day
            ));
        }
        self.save();
    }
}

fn plural(minutes: u32) -> &'static str {
    if minutes == 1 { "minute" } else { "minutes" }
}

/// Every running program's process id and file name, in all sessions.
fn running_processes() -> Vec<(u32, String)> {
    let mut found = Vec::new();
    // SAFETY: the snapshot handle is closed below, and `entry` has its size
    // set as the API requires.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let length = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            found.push((
                entry.th32ProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..length]),
            ));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    found
}

fn terminate(pid: u32) -> bool {
    // SAFETY: the handle is checked, used once and closed.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let closed = TerminateProcess(process, 1).is_ok();
        let _ = CloseHandle(process);
        closed
    }
}

/// Shows a message in every logged-in session without waiting for an answer.
/// It comes from the service, so it appears even if the helper isn't running.
fn show(sessions: &[u32], text: &str) {
    let title = wide("Pact");
    let message = wide(text);
    // Lengths are in bytes, without the terminating NUL.
    let title_bytes = ((title.len() - 1) * 2) as u32;
    let message_bytes = ((message.len() - 1) * 2) as u32;
    for &session in sessions {
        let mut response = MESSAGEBOX_RESULT::default();
        // SAFETY: both strings outlive the call, which doesn't wait.
        let _ = unsafe {
            WTSSendMessageW(
                Some(WTS_CURRENT_SERVER_HANDLE),
                session,
                PCWSTR(title.as_ptr()),
                title_bytes,
                PCWSTR(message.as_ptr()),
                message_bytes,
                MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
                0,
                &mut response,
                false,
            )
        };
    }
}
