//! Runs inside the logged-in user's session, because only a process there can
//! lock that session: it tells the service what's on screen, and warns and
//! locks at night. The service restarts it if it's closed.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("pact-helper only runs on Windows");
}

#[cfg(windows)]
fn main() {
    imp::run();
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::thread;
    use std::time::{Duration, Instant};

    use pact_core::{Config, Warning, WarningTracker};
    use pact_windows::{
        SAMPLE_PIPE, agent_state, load_config, log_to, paths, read_notices, session,
    };
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::{CreateMutexW, INFINITE, WaitForSingleObject};
    use windows::core::w;

    const TICK: Duration = Duration::from_secs(1);
    const CONFIG_RELOAD: Duration = Duration::from_secs(5);

    pub fn run() {
        // Firefox starts a second copy for the extension.
        if pact_windows::browser::host() {
            return;
        }
        wait_to_be_the_only_helper();
        if let Ok(exe) = std::env::current_exe()
            && let Err(error) = pact_windows::browser::register(&exe)
        {
            log(&format!("could not set up the Firefox extension: {error}"));
        }

        let mut config: Option<Config> = None;
        let mut agent: Option<pact_agent::State> = None;
        let mut last_reload: Option<Instant> = None;
        let mut last_lock: Option<Instant> = None;
        let mut tracker = WarningTracker::default();
        let mut reported_error: Option<String> = None;
        let mut reporter = Reporter::default();
        // Messages from before this helper started were shown by another.
        let mut last_notice = read_notices().last().map_or(0, |notice| notice.id);

        loop {
            reporter.send(&session::sample());

            if last_reload.is_none_or(|at| at.elapsed() >= CONFIG_RELOAD) {
                last_reload = Some(Instant::now());
                reload(&mut config, &mut reported_error);
                // Kept if the file can't be read for a moment.
                if let Some(state) = agent_state() {
                    agent = Some(state);
                }
            }

            for notice in read_notices() {
                if notice.id > last_notice {
                    last_notice = notice.id;
                    session::show_with_link(&notice.text, notice.link);
                }
            }

            if let Some(config) = &config {
                // Only the night windows meant for this PC, moved by any
                // "later tonight".
                let device = agent.as_ref().and_then(|a| a.device_name.as_deref());
                let delays = agent
                    .as_ref()
                    .map(|a| a.delays(config.limits.day_starts))
                    .unwrap_or_default();
                let night = config.night.for_device(device).delayed(delays);
                // The service's time, which changing the PC's clock doesn't
                // move; the PC's clock only if the service hasn't saved yet.
                let unix = agent
                    .as_ref()
                    .and_then(pact_agent::State::now)
                    .unwrap_or_else(|| chrono::Utc::now().timestamp());
                // In the household's time zone, not the PC's.
                let now =
                    pact_agent::clock::local(unix, agent.as_ref().and_then(|a| a.zone.as_ref()));
                if night.is_night(now) {
                    let every = Duration::from_secs(u64::from(night.relock_seconds.max(1)));
                    if last_lock.is_none_or(|at| at.elapsed() >= every) {
                        last_lock = Some(Instant::now());
                        lock();
                    }
                } else {
                    // The next night should lock straight away.
                    last_lock = None;
                    if let Some(warning) = tracker.poll(&night, now) {
                        show_warning(warning, agent.as_ref());
                    }
                }
            }

            thread::sleep(TICK);
        }
    }

    /// Sends samples to the service, reconnecting whenever the pipe breaks, such
    /// as after the service restarts.
    #[derive(Default)]
    struct Reporter {
        pipe: Option<File>,
        /// The last error logged, so a lasting one is logged once.
        logged: Option<String>,
    }

    /// Only what the pipe grants logged-in users: write data, and wait on
    /// it. Asking for plain "write" would also ask for the right to create
    /// pipe instances, which the pipe refuses on purpose.
    const PIPE_ACCESS: u32 = 0x0002 /* FILE_WRITE_DATA */ | 0x0010_0000 /* SYNCHRONIZE */;

    impl Reporter {
        fn send(&mut self, sample: &pact_windows::Sample) {
            if self.pipe.is_none() {
                match OpenOptions::new()
                    .access_mode(PIPE_ACCESS)
                    .open(SAMPLE_PIPE)
                {
                    Ok(pipe) => {
                        if self.logged.take().is_some() {
                            log("connected to the service");
                        }
                        self.pipe = Some(pipe);
                    }
                    Err(error) => self.note(format!("could not reach the service: {error}")),
                }
            }
            if let Some(pipe) = &mut self.pipe
                && let Err(error) = pipe.write_all(sample.encode().as_bytes())
            {
                self.note(format!("lost the service: {error}"));
                self.pipe = None;
            }
        }

        fn note(&mut self, message: String) {
            if self.logged.as_ref() != Some(&message) {
                log(&message);
                self.logged = Some(message);
            }
        }
    }

    /// If another helper is alive in this session, waits for it to end and then
    /// takes over. Exiting instead would have the service respawn this forever.
    fn wait_to_be_the_only_helper() {
        // SAFETY: the name is a valid static string and the handle is held for
        // the life of the process on purpose, since it is what marks ownership.
        unsafe {
            let Ok(mutex) = CreateMutexW(None, true, w!("Local\\PactHelper")) else {
                return;
            };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                WaitForSingleObject(mutex, INFINITE);
            }
        }
    }

    /// Keeps the last good config if the file is missing or invalid, and never
    /// moves to a lower version.
    fn reload(config: &mut Option<Config>, reported_error: &mut Option<String>) {
        match load_config(&paths().active_config()) {
            Ok(loaded) => {
                *reported_error = None;
                if config.as_ref().is_none_or(|c| loaded.version >= c.version) {
                    *config = Some(loaded);
                }
            }
            Err(error) => {
                // Only once per distinct error: this runs every few seconds.
                if reported_error.as_ref() != Some(&error) {
                    log(&format!("config not loaded: {error}"));
                    *reported_error = Some(error);
                }
            }
        }
    }

    fn lock() {
        if let Err(error) = session::lock() {
            log(&format!("lock failed: {error}"));
        }
    }

    fn show_warning(warning: Warning, agent: Option<&pact_agent::State>) {
        let minutes = warning.minutes_left;
        let unit = if minutes == 1 { "minute" } else { "minutes" };
        let link = agent
            .and_then(pact_agent::State::later_tonight_url)
            .map(|url| ("Later tonight…".to_owned(), url));
        session::show_with_link(
            &format!(
                "Night mode starts in {minutes} {unit}, at {}.\n\nThis PC will lock then.",
                warning.starts_at.format("%H:%M"),
            ),
            link,
        );
    }

    /// The helper runs as the user and can't write to the service's folder.
    fn log(message: &str) {
        let Some(base) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let dir = PathBuf::from(base).join("Pact");
        let _ = std::fs::create_dir_all(&dir);
        log_to(&dir.join("helper.log"), message);
    }
}
