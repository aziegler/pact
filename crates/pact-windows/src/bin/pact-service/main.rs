//! The always-on part, running as SYSTEM. It keeps a helper alive in every
//! logged-in session, guards the active config, counts time against the daily
//! budgets and carries out signed removal.

#[cfg(windows)]
mod samples;
#[cfg(windows)]
mod usage;

#[cfg(windows)]
fn log(message: &str) {
    pact_windows::log_to(&pact_windows::service_log_path(), message);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("pact-service only runs on Windows");
}

#[cfg(windows)]
fn main() -> windows_service::Result<()> {
    imp::start()
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::{OsString, c_void};
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use std::sync::Arc;

    use pact_core::{Config, Limits, verify_removal};
    use pact_windows::{
        HELPER_EXE, SERVICE_NAME, active_config_path, data_dir, incoming_config_path, load_config,
        program_dir, public_key, removal_token_path, wide, write_atomic,
    };

    use crate::log;
    use crate::samples::{self, Samples};
    use crate::usage::Usage;
    use windows::Win32::Foundation::{CloseHandle, ERROR_NO_TOKEN, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TOKEN_ALL_ACCESS, TokenPrimary,
    };
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSActive, WTSEnumerateSessionsW,
        WTSFreeMemory, WTSQueryUserToken,
    };
    use windows::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetExitCodeProcess, PROCESS_INFORMATION,
        STARTUPINFOW, TerminateProcess, WaitForSingleObject,
    };
    use windows::core::{PCWSTR, PWSTR};
    use windows_service::service::{
        ServiceAccess, ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
        ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};

    const TICK: Duration = Duration::from_secs(2);
    const MAX_BACKOFF: Duration = Duration::from_secs(60);
    /// A helper that lived at least this long didn't fail on startup.
    const HEALTHY_RUN: Duration = Duration::from_secs(30);
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    define_windows_service!(ffi_service_main, service_main);

    pub fn start() -> windows_service::Result<()> {
        service_dispatcher::start(SERVICE_NAME, ffi_service_main)
    }

    fn service_main(_arguments: Vec<OsString>) {
        if let Err(error) = run() {
            log(&format!("service failed: {error}"));
            // Exiting without reporting Stopped makes Windows treat this as a
            // crash, which triggers the configured automatic restart.
            std::process::exit(1);
        }
    }

    enum Ending {
        Stop,
        Shutdown,
    }

    fn run() -> windows_service::Result<()> {
        let (sender, receiver) = mpsc::channel();
        let status =
            service_control_handler::register(SERVICE_NAME, move |control| match control {
                ServiceControl::Stop => {
                    let _ = sender.send(Ending::Stop);
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Shutdown => {
                    let _ = sender.send(Ending::Shutdown);
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            })?;

        let report = |state, accepted| {
            status.set_service_status(ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: state,
                controls_accepted: accepted,
                exit_code: ServiceExitCode::Win32(0),
                checkpoint: 0,
                wait_hint: Duration::default(),
                process_id: None,
            })
        };
        report(
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        )?;
        log("service started");

        let mut agent = Agent::new();
        samples::serve(Arc::clone(&agent.samples));
        loop {
            match receiver.recv_timeout(TICK) {
                Ok(Ending::Stop) => {
                    log("service stopped by a stop request");
                    agent.usage.save();
                    agent.terminate_helpers();
                    break;
                }
                Ok(Ending::Shutdown) => {
                    log("PC shutting down");
                    agent.usage.save();
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if agent.removal_requested() {
                agent.terminate_helpers();
                uninstall();
                break;
            }
            agent.guard_config();
            agent.supervise_helpers();
            agent.track_usage();
        }

        report(ServiceState::Stopped, ServiceControlAccept::empty())
    }

    struct Helper {
        process: HANDLE,
        started: Instant,
    }

    #[derive(Default)]
    struct Respawn {
        not_before: Option<Instant>,
        backoff: Duration,
    }

    struct Agent {
        /// The last config that passed verification.
        config: Option<(Config, String)>,
        helpers: HashMap<u32, Helper>,
        respawn: HashMap<u32, Respawn>,
        samples: Samples,
        usage: Usage,
    }

    impl Agent {
        fn new() -> Self {
            let path = active_config_path();
            let config = match (load_config(&path), fs::read_to_string(&path)) {
                (Ok(config), Ok(text)) => {
                    log(&format!("loaded config version {}", config.version));
                    Some((config, text))
                }
                (Err(error), _) => {
                    log(&format!("no valid config at startup: {error}"));
                    None
                }
                (_, Err(error)) => {
                    log(&format!("no valid config at startup: {error}"));
                    None
                }
            };
            let limits = config
                .as_ref()
                .map(|(config, _)| config.limits.clone())
                .unwrap_or_default();
            Agent {
                config,
                helpers: HashMap::new(),
                respawn: HashMap::new(),
                samples: Samples::default(),
                usage: Usage::load(&limits),
            }
        }

        fn limits(&self) -> Limits {
            self.config
                .as_ref()
                .map(|(config, _)| config.limits.clone())
                .unwrap_or_default()
        }

        fn track_usage(&mut self) {
            let limits = self.limits();
            let sessions = active_sessions();
            let now = chrono::Local::now().naive_local();
            let night = self
                .config
                .as_ref()
                .is_some_and(|(config, _)| config.night.is_night(now));
            self.usage.tick(&limits, &self.samples, &sessions, night);
        }

        /// Takes a new config if a valid, newer one was dropped off, and puts
        /// the known-good one back if the active file was changed or deleted.
        fn guard_config(&mut self) {
            let incoming = incoming_config_path();
            if incoming.exists() {
                match (load_config(&incoming), fs::read_to_string(&incoming)) {
                    (Ok(config), Ok(text)) => {
                        let current = self.config.as_ref().map_or(0, |(c, _)| c.version);
                        if config.version > current {
                            log(&format!("applied config version {}", config.version));
                            self.config = Some((config, text));
                        } else {
                            log(&format!(
                                "ignored config version {}: not newer than {current}",
                                config.version
                            ));
                        }
                    }
                    (Err(error), _) => log(&format!("rejected incoming config: {error}")),
                    (_, Err(error)) => log(&format!("could not read incoming config: {error}")),
                }
                let _ = fs::remove_file(&incoming);
            }

            let Some((_, good_text)) = &self.config else {
                return;
            };
            let path = active_config_path();
            if fs::read_to_string(&path).ok().as_ref() != Some(good_text) {
                log("active config was changed or missing: restoring it");
                if let Err(error) = write_atomic(&path, good_text) {
                    log(&format!("could not restore the config: {error}"));
                }
            }
        }

        fn removal_requested(&self) -> bool {
            let path = removal_token_path();
            let Ok(text) = fs::read_to_string(&path) else {
                return false;
            };
            let now = chrono::Utc::now().timestamp();
            match verify_removal(&public_key(), &text, now) {
                Ok(()) => {
                    log("valid removal token: uninstalling");
                    true
                }
                Err(error) => {
                    log(&format!("rejected removal token: {error}"));
                    let _ = fs::remove_file(&path);
                    false
                }
            }
        }

        fn supervise_helpers(&mut self) {
            self.helpers.retain(|session, helper| {
                // SAFETY: `process` stays open until the helper is removed here.
                let ended = unsafe { WaitForSingleObject(helper.process, 0) } == WAIT_OBJECT_0;
                if !ended {
                    return true;
                }
                let mut code = 0;
                // SAFETY: as above, and `code` is a valid out pointer.
                let _ = unsafe { GetExitCodeProcess(helper.process, &mut code) };
                log(&format!(
                    "helper in session {session} ended with code {code:#x}"
                ));
                let entry = self.respawn.entry(*session).or_default();
                if helper.started.elapsed() >= HEALTHY_RUN {
                    entry.backoff = Duration::ZERO;
                } else {
                    // Failing on startup: back off instead of looping, and of
                    // filling the log.
                    entry.backoff = (entry.backoff * 2).clamp(TICK, MAX_BACKOFF);
                    entry.not_before = Some(Instant::now() + entry.backoff);
                }
                // SAFETY: the handle is ours and isn't used again.
                let _ = unsafe { CloseHandle(helper.process) };
                false
            });

            for session in active_sessions() {
                if self.helpers.contains_key(&session) {
                    continue;
                }
                let entry = self.respawn.entry(session).or_default();
                if entry.not_before.is_some_and(|at| Instant::now() < at) {
                    continue;
                }
                match spawn_helper(session) {
                    Ok(Some(process)) => {
                        log(&format!("started helper in session {session}"));
                        self.helpers.insert(
                            session,
                            Helper {
                                process,
                                started: Instant::now(),
                            },
                        );
                    }
                    // Nobody is logged in to this session yet, which is normal.
                    Ok(None) => {}
                    Err(error) => {
                        log(&format!(
                            "could not start helper in session {session}: {error}"
                        ));
                        entry.backoff = (entry.backoff * 2).clamp(TICK, MAX_BACKOFF);
                        entry.not_before = Some(Instant::now() + entry.backoff);
                    }
                }
            }
        }

        fn terminate_helpers(&mut self) {
            for (_, helper) in self.helpers.drain() {
                // SAFETY: the handle is open and isn't used after this.
                unsafe {
                    let _ = TerminateProcess(helper.process, 0);
                    WaitForSingleObject(helper.process, 5000);
                    let _ = CloseHandle(helper.process);
                }
            }
        }
    }

    fn active_sessions() -> Vec<u32> {
        let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count = 0;
        // SAFETY: both out pointers are valid. On success `info` points to
        // `count` entries, which are copied out before being freed.
        unsafe {
            if let Err(error) =
                WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut info, &mut count)
            {
                log(&format!("could not list sessions: {error}"));
                return Vec::new();
            }
            let sessions = std::slice::from_raw_parts(info, count as usize)
                .iter()
                .filter(|session| session.State == WTSActive)
                .map(|session| session.SessionId)
                .collect();
            WTSFreeMemory(info.cast::<c_void>());
            sessions
        }
    }

    /// Closes the wrapped handle when dropped.
    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle is owned and isn't used after this.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// Starts the helper as the session's user. Returns `Ok(None)` if the session
    /// has no logged-in user.
    fn spawn_helper(session: u32) -> windows::core::Result<Option<HANDLE>> {
        let exe = program_dir().join(HELPER_EXE);
        let exe_wide = wide(&exe.to_string_lossy());
        let dir_wide = wide(&program_dir().to_string_lossy());
        let mut command_line = wide(&format!("\"{}\"", exe.display()));
        let mut desktop = wide("winsta0\\default");

        // SAFETY: all pointers refer to locals that outlive the calls, the
        // strings are NUL-terminated and the handles are valid when used.
        unsafe {
            let mut user_token = HANDLE::default();
            if let Err(error) = WTSQueryUserToken(session, &mut user_token) {
                return if error.code() == ERROR_NO_TOKEN.to_hresult() {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
            let user_token = OwnedHandle(user_token);

            let mut primary = HANDLE::default();
            DuplicateTokenEx(
                user_token.0,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )?;
            let primary = OwnedHandle(primary);

            let mut environment: *mut c_void = std::ptr::null_mut();
            CreateEnvironmentBlock(&mut environment, Some(primary.0), false)?;

            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                ..Default::default()
            };
            let mut process = PROCESS_INFORMATION::default();
            let created = CreateProcessAsUserW(
                Some(primary.0),
                PCWSTR(exe_wide.as_ptr()),
                Some(PWSTR(command_line.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_UNICODE_ENVIRONMENT,
                Some(environment),
                PCWSTR(dir_wide.as_ptr()),
                &startup,
                &mut process,
            );
            let _ = DestroyEnvironmentBlock(environment);
            created?;

            let _ = CloseHandle(process.hThread);
            Ok(Some(process.hProcess))
        }
    }

    /// Deletes the service, and leaves a background command to remove the files
    /// once this program has exited and they're no longer in use.
    fn uninstall() {
        let cleanup = format!(
            "ping -n 6 127.0.0.1 >nul & rmdir /s /q \"{}\" & rmdir /s /q \"{}\"",
            program_dir().display(),
            data_dir().display(),
        );
        if let Err(error) = std::process::Command::new("cmd.exe")
            .raw_arg("/c")
            .raw_arg(&cleanup)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            log(&format!("could not start file cleanup: {error}"));
        }

        let deleted = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .and_then(|manager| manager.open_service(SERVICE_NAME, ServiceAccess::DELETE))
            .and_then(|service| service.delete());
        if let Err(error) = deleted {
            log(&format!("could not delete the service: {error}"));
        }
    }
}
