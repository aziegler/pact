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
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};

    use pact_core::{Config, Warning, WarningTracker};
    use pact_windows::{SAMPLE_PIPE, Sample, device_name, load_config, log_to, paths, wide};
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows::Win32::System::Shutdown::LockWorkStation;
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::System::Threading::{
        CreateMutexW, INFINITE, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW, WaitForSingleObject,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND,
        MB_TOPMOST, MessageBoxW,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    const TICK: Duration = Duration::from_secs(1);
    const CONFIG_RELOAD: Duration = Duration::from_secs(5);

    pub fn run() {
        wait_to_be_the_only_helper();

        let mut config: Option<Config> = None;
        let mut device: Option<String> = None;
        let mut last_reload: Option<Instant> = None;
        let mut last_lock: Option<Instant> = None;
        let mut tracker = WarningTracker::default();
        let mut reported_error: Option<String> = None;
        let mut reporter = Reporter::default();

        loop {
            reporter.send(&sample());

            if last_reload.is_none_or(|at| at.elapsed() >= CONFIG_RELOAD) {
                last_reload = Some(Instant::now());
                reload(&mut config, &mut reported_error);
                // Kept if the file can't be read for a moment.
                if let Some(name) = device_name() {
                    device = Some(name);
                }
            }

            if let Some(config) = &config {
                // Only the night windows meant for this PC.
                let night = config.night.for_device(device.as_deref());
                let now = chrono::Local::now().naive_local();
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
                        show_warning(warning);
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
    }

    impl Reporter {
        fn send(&mut self, sample: &Sample) {
            if self.pipe.is_none() {
                self.pipe = OpenOptions::new().write(true).open(SAMPLE_PIPE).ok();
            }
            if let Some(pipe) = &mut self.pipe
                && pipe.write_all(sample.encode().as_bytes()).is_err()
            {
                self.pipe = None;
            }
        }
    }

    fn sample() -> Sample {
        Sample {
            foreground_exe: foreground_exe().unwrap_or_default(),
            idle_seconds: idle_seconds(),
        }
    }

    /// The file name of the program whose window is in front.
    fn foreground_exe() -> Option<String> {
        // SAFETY: the window handle is only used to look up its process id,
        // the process handle is checked and closed, and the buffer and its
        // length match.
        unsafe {
            let window = GetForegroundWindow();
            if window.is_invalid() {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            let named = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            );
            let _ = CloseHandle(process);
            named.ok()?;
            let path = String::from_utf16_lossy(&buffer[..length as usize]);
            Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        }
    }

    /// Seconds since the last keyboard or mouse input in this session.
    fn idle_seconds() -> u64 {
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `info` is a valid, correctly sized out structure.
        unsafe {
            if !GetLastInputInfo(&mut info).as_bool() {
                return 0;
            }
            // Both are milliseconds since boot and wrap every 49.7 days.
            u64::from(GetTickCount().wrapping_sub(info.dwTime)) / 1000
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
        // SAFETY: LockWorkStation takes no arguments.
        if let Err(error) = unsafe { LockWorkStation() } {
            log(&format!("lock failed: {error}"));
        }
    }

    /// On its own thread: the dialog blocks until dismissed, and an ignored
    /// warning must not hold up the lock.
    fn show_warning(warning: Warning) {
        thread::spawn(move || {
            let minutes = warning.minutes_left;
            let unit = if minutes == 1 { "minute" } else { "minutes" };
            let text = wide(&format!(
                "Night mode starts in {minutes} {unit}, at {}.\n\nThis PC will lock then.",
                warning.starts_at.format("%H:%M"),
            ));
            // SAFETY: `text` and the title outlive the call, and both are
            // NUL-terminated.
            unsafe {
                // Dialogs can stay hidden behind full-screen games; sound can't.
                let _ = MessageBeep(MB_ICONWARNING);
                MessageBoxW(
                    None,
                    PCWSTR(text.as_ptr()),
                    w!("Pact"),
                    MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
                );
            }
        });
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
