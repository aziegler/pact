//! The always-on part, running as SYSTEM. It runs the shared agent (rules
//! from the server, counting, warnings, closing apps, reports), keeps a helper
//! alive in every logged-in session to lock it at night, and carries out
//! signed removal.

#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod samples;

#[cfg(windows)]
fn log(message: &str) {
    pact_windows::log_to(&pact_windows::paths().log(), message);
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
    use std::collections::{HashMap, HashSet};
    use std::ffi::{OsString, c_void};
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::sync::Arc;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use pact_agent::{Agent, Options};
    use pact_core::verify_removal;
    use pact_windows::{
        HELPER_EXE, SERVICE_EXE, SERVICE_NAME, UPDATE_FAILED, UPDATE_READY, data_dir, paths,
        program_dir, public_key, removal_token_path, update_dir, wide,
    };

    use crate::log;
    use crate::platform::{Windows, active_sessions};
    use crate::samples::{self, Samples, fresh};
    use windows::Win32::Foundation::{CloseHandle, ERROR_NO_TOKEN, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TOKEN_ALL_ACCESS, TokenPrimary,
    };
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::RemoteDesktop::WTSQueryUserToken;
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

    const TICK: Duration = Duration::from_secs(1);
    const MAX_BACKOFF: Duration = Duration::from_secs(60);
    /// A helper that lived at least this long didn't fail on startup.
    const HEALTHY_RUN: Duration = Duration::from_secs(30);
    /// How long someone can be logged in without the service seeing their
    /// screen before it's reported.
    const BLIND_AFTER: Duration = Duration::from_secs(120);
    /// What stopping may take: the last report to the server.
    const STOP_HINT: Duration = Duration::from_secs(15);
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

    fn run() -> Result<(), String> {
        let key = public_key()?;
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
            })
            .map_err(|e| e.to_string())?;

        let report = |state, accepted, wait_hint| {
            status
                .set_service_status(ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: state,
                    controls_accepted: accepted,
                    exit_code: ServiceExitCode::Win32(0),
                    checkpoint: 0,
                    wait_hint,
                    process_id: None,
                })
                .map_err(|e| e.to_string())
        };
        report(
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            Duration::ZERO,
        )?;

        let paths = paths();
        let _ = fs::create_dir_all(&paths.dir);
        remove_old_programs();
        // For PCs installed before setup added them, and in case they were
        // removed. PowerShell takes a few seconds, so not on this thread.
        std::thread::spawn(|| {
            if let Err(error) = pact_windows::defender::exclude() {
                log(&format!("note: {error}"));
            }
        });
        match pact_agent_server(&paths) {
            Some(server) => {
                if let Err(error) = pact_windows::browser::require_extension(&server) {
                    log(&format!("could not set up the Firefox extension: {error}"));
                }
            }
            None => log("no server yet: the Firefox extension waits for the next start"),
        }
        let samples = Samples::default();
        samples::serve(Arc::clone(&samples));
        let seen = Arc::clone(&samples);
        let mut blind_since: Option<Instant> = None;
        let mut blind_reported = false;
        let options = Options {
            // The helpers warn and lock, in each session.
            enforce_night: false,
            update_files: vec![SERVICE_EXE, HELPER_EXE],
            ..Options::default()
        };
        let mut agent = Agent::start(Windows::new(samples), paths, key, options);
        let mut helpers = Helpers::default();

        loop {
            match receiver.recv_timeout(TICK) {
                Ok(Ending::Stop) => {
                    report(
                        ServiceState::StopPending,
                        ServiceControlAccept::empty(),
                        STOP_HINT,
                    )?;
                    // Administrators can't stop it without first changing
                    // its permissions, so this is deliberate.
                    agent.stop("the service was stopped", false);
                    helpers.terminate();
                    break;
                }
                Ok(Ending::Shutdown) => {
                    report(
                        ServiceState::StopPending,
                        ServiceControlAccept::empty(),
                        STOP_HINT,
                    )?;
                    agent.stop("Windows is shutting down", true);
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if update_dir().join(UPDATE_READY).exists() {
                agent.stop("updating to a new version", true);
                helpers.terminate();
                match swap_in_update() {
                    Ok(()) => log("updated: restarting with the new programs"),
                    Err(error) => {
                        log(&format!("update failed, keeping this version: {error}"));
                        let _ = fs::write(update_dir().join(UPDATE_FAILED), &error);
                    }
                }
                // Ending without reporting a stop has Windows start the
                // service again within seconds, from the new file.
                std::process::exit(1);
            }
            if removal_requested(&key) {
                agent.stop("removed with a signed removal token", true);
                helpers.terminate();
                uninstall();
                break;
            }
            helpers.supervise();
            agent.tick();
            // A newer build, checked: staged for the swap above, next round.
            if let Some(update) = agent.take_update()
                && let Err(error) = stage_update(&update)
            {
                log(&format!("could not stage the update: {error}"));
                agent.update_failed(&error);
            }

            // Someone is logged in but no helper tells what's on screen:
            // nothing is counted, so say so on the dashboard.
            if !helpers.sessions.is_empty() && fresh(&seen).is_empty() {
                let since = *blind_since.get_or_insert_with(Instant::now);
                if !blind_reported && since.elapsed() >= BLIND_AFTER {
                    blind_reported = true;
                    let why = if helpers.helpers.is_empty() {
                        "no helper is running in the logged-in session"
                    } else {
                        "the helper runs but its messages don't reach the service"
                    };
                    agent.report_problem(&format!(
                        "Pact can't see what's on screen, so nothing is counted: {why} \
                         (details in C:\\ProgramData\\Pact\\agent.log)"
                    ));
                }
            } else {
                if blind_reported {
                    log("the screen is visible again");
                }
                blind_since = None;
                blind_reported = false;
            }
        }

        report(
            ServiceState::Stopped,
            ServiceControlAccept::empty(),
            Duration::ZERO,
        )
    }

    /// The server in `agent.json`.
    fn pact_agent_server(paths: &pact_agent::Paths) -> Option<String> {
        let text = fs::read_to_string(paths.settings()).ok()?;
        serde_json::from_str::<pact_agent::Settings>(&text)
            .ok()
            .map(|settings| settings.server)
    }

    /// Puts a downloaded build where `pact-setup update` would, so the
    /// service swaps it in as for a manual update.
    fn stage_update(update: &pact_agent::Update) -> Result<(), String> {
        let staged = update_dir();
        let _ = fs::remove_dir_all(&staged);
        fs::create_dir_all(&staged).map_err(|e| format!("{}: {e}", staged.display()))?;
        for exe in [SERVICE_EXE, HELPER_EXE] {
            fs::copy(update.file(exe), staged.join(exe)).map_err(|e| format!("{exe}: {e}"))?;
        }
        // Last: the service acts on this.
        fs::write(staged.join(UPDATE_READY), "").map_err(|e| e.to_string())
    }

    /// Moves the new programs into place. Windows lets a running program's
    /// file be renamed but not replaced, so each is renamed aside first;
    /// a failure puts back what was moved.
    fn swap_in_update() -> Result<(), String> {
        let programs = program_dir();
        let update = update_dir();
        let aside = |exe: &str| programs.join(format!("{exe}.old"));
        let mut done: Vec<&str> = Vec::new();
        for exe in [SERVICE_EXE, HELPER_EXE] {
            let new = update.join(exe);
            if !new.exists() {
                continue;
            }
            let current = programs.join(exe);
            let _ = fs::remove_file(aside(exe));
            let step = fs::rename(&current, aside(exe)).and_then(|()| {
                fs::rename(&new, &current).inspect_err(|_| {
                    let _ = fs::rename(aside(exe), &current);
                })
            });
            if let Err(error) = step {
                for exe in done.iter().rev() {
                    let _ = fs::rename(programs.join(exe), update.join(exe));
                    let _ = fs::rename(aside(exe), programs.join(exe));
                }
                let _ = fs::remove_file(update.join(UPDATE_READY));
                return Err(format!("{exe}: {error}"));
            }
            done.push(exe);
        }
        let _ = fs::remove_dir_all(&update);
        Ok(())
    }

    /// The files an update renamed aside, once nothing runs from them.
    /// Also those a repair renamed aside, as `<exe>.<time>.old`.
    fn remove_old_programs() {
        let Ok(entries) = fs::read_dir(program_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.ends_with(".old")
                && [SERVICE_EXE, HELPER_EXE]
                    .iter()
                    .any(|exe| name.starts_with(&format!("{exe}.")))
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    fn removal_requested(key: &pact_core::signed_key::VerifyingKey) -> bool {
        let path = removal_token_path();
        let Ok(text) = fs::read_to_string(&path) else {
            return false;
        };
        let now = chrono::Utc::now().timestamp();
        match verify_removal(key, &text, now) {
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

    struct Helper {
        process: HANDLE,
        started: Instant,
    }

    #[derive(Default)]
    struct Respawn {
        not_before: Option<Instant>,
        backoff: Duration,
    }

    /// The helper in each session, restarted when it ends.
    #[derive(Default)]
    struct Helpers {
        helpers: HashMap<u32, Helper>,
        respawn: HashMap<u32, Respawn>,
        /// The active sessions found at the last check.
        sessions: Vec<u32>,
        /// What was already logged, so a lasting state is logged once.
        noted: HashSet<String>,
    }

    impl Helpers {
        fn supervise(&mut self) {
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

            self.sessions = active_sessions();
            if self.sessions.is_empty() {
                self.note("no active session: nobody is using the PC".into());
            } else {
                self.noted
                    .remove("no active session: nobody is using the PC");
            }
            for session in self.sessions.clone() {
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
                        self.noted
                            .retain(|note| !note.starts_with(&format!("session {session}:")));
                        self.helpers.insert(
                            session,
                            Helper {
                                process,
                                started: Instant::now(),
                            },
                        );
                    }
                    // Nobody is logged in to this session yet, which is normal.
                    Ok(None) => {
                        self.note(format!("session {session}: no signed-in user yet"));
                    }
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

        fn note(&mut self, note: String) {
            if self.noted.insert(note.clone()) {
                log(&note);
            }
        }

        fn terminate(&mut self) {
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
        pact_windows::browser::forget_extension();
        // Copies Firefox started for the extension keep the file in use.
        pact_windows::processes::end_all(HELPER_EXE);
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
