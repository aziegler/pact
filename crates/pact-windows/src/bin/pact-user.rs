//! Pact for one Windows account, without administrator rights. Starts at
//! login, runs the shared agent (rules, counting, warnings, closing apps,
//! night locks, reports) and has no window. It can be ended from Task
//! Manager; the dashboard then shows the gap.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("pact-user only runs on Windows");
}

#[cfg(windows)]
fn main() {
    imp::main();
}

#[cfg(windows)]
mod imp {
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use pact_agent::{Agent, Link, Options, Platform, Process, Sample};
    use pact_windows::{log_to, processes, public_key, session, user};
    use windows::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostQuitMessage,
        RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY,
        WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
    };
    use windows::core::w;

    const TICK: Duration = Duration::from_secs(1);
    /// How often it checks that it still starts at login.
    const STARTUP_CHECK: Duration = Duration::from_secs(60);
    /// How long Windows' end of session may wait for the last report.
    const END_WAIT: Duration = Duration::from_secs(4);

    /// Why the agent should stop, set by the window or a stop request.
    static ENDING: AtomicU8 = AtomicU8::new(NONE);
    const NONE: u8 = 0;
    const SESSION_ENDING: u8 = 1;
    const CLOSED: u8 = 2;
    /// Set once the agent has saved and reported its stop.
    static STOPPED: AtomicBool = AtomicBool::new(false);

    struct User;

    impl Platform for User {
        fn samples(&mut self) -> Vec<Sample> {
            vec![session::sample()]
        }

        fn processes(&mut self) -> Vec<Process> {
            processes::running()
        }

        fn terminate(&mut self, process: &Process) -> bool {
            processes::terminate(process.pid)
        }

        fn notify(&mut self, text: &str) {
            session::show(text);
        }

        fn notify_with_link(&mut self, text: &str, link: &Link) {
            session::show_with_link(text, Some((link.label.clone(), link.url.clone())));
        }

        fn lock(&mut self) {
            if let Err(error) = session::lock() {
                log(&format!("lock failed: {error}"));
            }
        }
    }

    fn log(message: &str) {
        log_to(&user::paths().log(), message);
    }

    pub fn main() {
        // Written before anything else, to tell "Windows didn't start it"
        // from "it started and ended at once".
        let paths = user::paths();
        let _ = fs::create_dir_all(&paths.dir);
        log(&format!(
            "launched from {}",
            std::env::current_exe()
                .map(|exe| exe.display().to_string())
                .unwrap_or_default()
        ));
        std::panic::set_hook(Box::new(|info| log(&format!("crashed: {info}"))));
        // SAFETY: the name is a valid static string; the handle is kept for
        // the life of the process, since it marks that one is running.
        unsafe {
            if CreateMutexW(None, true, w!("Local\\PactUser")).is_ok()
                && GetLastError() == ERROR_ALREADY_EXISTS
            {
                log("already running in this session: this copy ends");
                return;
            }
        }
        let key = match public_key() {
            Ok(key) => key,
            Err(error) => {
                log(&error);
                return;
            }
        };
        thread::spawn(move || {
            let mut agent = Agent::start(User, paths, key, Options::default());
            let mut startup_checked: Option<Instant> = None;
            loop {
                let started = Instant::now();
                agent.tick();
                if startup_checked.is_none_or(|at| at.elapsed() >= STARTUP_CHECK) {
                    startup_checked = Some(Instant::now());
                    check_startup(&mut agent);
                }
                let stop = fs::read(user::stop_request()).is_ok();
                let update = fs::read(user::update_request()).is_ok();
                match ENDING.load(Ordering::SeqCst) {
                    SESSION_ENDING => {
                        agent.stop("Windows is logging out or shutting down", true);
                        STOPPED.store(true, Ordering::SeqCst);
                        return;
                    }
                    CLOSED => {
                        agent.stop("closed (End task or similar)", false);
                        std::process::exit(0);
                    }
                    _ if update => {
                        agent.stop("updating to a new version", true);
                        let _ = fs::remove_file(user::update_request());
                        std::process::exit(0);
                    }
                    _ if stop => {
                        agent.stop("uninstalled with pact-setup", false);
                        let _ = fs::remove_file(user::stop_request());
                        std::process::exit(0);
                    }
                    _ => {}
                }
                thread::sleep(TICK.saturating_sub(started.elapsed()));
            }
        });
        run_window();
    }

    /// Puts Pact back in startup if it was removed or turned off there, and
    /// reports it: otherwise it would quietly not start at the next login.
    fn check_startup(agent: &mut Agent<User>) {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        // Only the installed copy, not one started from the download folder.
        if !exe.parent().is_some_and(|dir| dir.eq(&user::program_dir())) {
            return;
        }
        // Copies from before setup removed it keep the download mark.
        user::unblock(&exe);
        match user::ensure_startup(&exe) {
            Ok(user::Startup::Fine) => {}
            Ok(user::Startup::Missing) => agent.report_problem(
                "Pact had been removed from startup apps: put back so it starts at login",
            ),
            Ok(user::Startup::TurnedOff) => agent.report_problem(
                "Pact had been turned off in startup apps (Task Manager or Settings): turned back on",
            ),
            Err(error) => agent.report_problem(&format!(
                "Pact may not start at the next login: could not check startup apps ({error})"
            )),
        }
    }

    /// A hidden window, only to hear that the session is ending or that
    /// someone asked the program to close.
    fn run_window() {
        // SAFETY: the class and window use static strings and a valid window
        // procedure; messages are pumped on this thread, which created them.
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return wait_forever();
            };
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: module.into(),
                lpszClassName: w!("PactUser"),
                ..Default::default()
            };
            RegisterClassW(&class);
            if CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("PactUser"),
                w!("Pact"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            )
            .is_err()
            {
                log("could not create the hidden window: logouts will look like stops");
                return wait_forever();
            }
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    fn wait_forever() {
        loop {
            thread::sleep(Duration::from_secs(3600));
        }
    }

    unsafe extern "system" fn window_procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION if wparam.0 != 0 => {
                // Report the stop before Windows ends the process.
                ENDING.store(SESSION_ENDING, Ordering::SeqCst);
                let deadline = Instant::now() + END_WAIT;
                while !STOPPED.load(Ordering::SeqCst) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(50));
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                ENDING.store(CLOSED, Ordering::SeqCst);
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: called on the window's own thread.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // SAFETY: the arguments are the ones Windows passed in.
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }
}
