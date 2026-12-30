//! Installs and manages Pact on the PC. It holds no secrets: rules come signed
//! from the server (or a file signed with pact-admin), and removal tokens are
//! signed on the approver's machine.

#[cfg(not(windows))]
fn main() {
    eprintln!("pact-setup only runs on Windows");
}

#[cfg(windows)]
fn main() {
    imp::main();
}

#[cfg(windows)]
mod imp {
    use std::error::Error;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{BufRead, Write};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    use pact_agent::Paths;
    use pact_agent::State;
    use pact_agent::sync::Settings;
    use pact_core::verify_removal;
    use pact_windows::{
        BUILT_IN_SERVER, HELPER_EXE, SERVICE_EXE, SERVICE_NAME, UPDATE_FAILED, UPDATE_READY,
        load_config, paths, program_dir, public_key, removal_token_path, update_dir, user, wide,
        write_atomic,
    };
    use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
        ServiceState, ServiceType,
    };
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

    const USAGE: &str = "\
usage (from a terminal opened as administrator):
  pact-setup                               asks for the server and code: for a double-click
  pact-setup install <server-url> <code>   install, and take the rules from the server
  pact-setup install <config.signed.json>  install with a signed config, without a server
  pact-setup enroll <server-url> <code>    report to a server, or another one
  pact-setup update                        update to the programs next to pact-setup
  pact-setup apply <config.signed.json>    apply a newer signed config
  pact-setup remove <removal.token>        uninstall with a signed token
  pact-setup status                        show the current state

Without administrator rights, for this Windows account only (easy to stop,
but stopping shows on the dashboard):
  pact-setup install --user <server-url> <code>
  pact-setup enroll --user <server-url> <code>
  pact-setup update --user
  pact-setup uninstall --user

<code> is the pairing code from the dashboard's Devices page, or a device token.";

    /// Who may do what to the service. SYSTEM has full control. Administrators
    /// can query it and change these permissions (WD), but can't stop or delete
    /// it (RP, WP, SD) without changing them first. That's the intended friction,
    /// and `sc sdset` remains the way out.
    const SERVICE_SDDL: &str = "D:(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)\
                                (A;;CCLCSWLOCRRCWD;;;BA)\
                                (A;;CCLCSWLOCRRC;;;IU)";

    /// The usual rights, plus starting it (RP) for administrators.
    const REPAIR_SDDL: &str = "D:(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)\
                               (A;;CCLCSWRPLOCRRCWD;;;BA)\
                               (A;;CCLCSWLOCRRC;;;IU)";

    // Well-known SIDs, because group names are translated on non-English Windows.
    const SID_SYSTEM: &str = "*S-1-5-18";
    const SID_ADMINISTRATORS: &str = "*S-1-5-32-544";
    const SID_USERS: &str = "*S-1-5-32-545";

    const WAIT_FOR_SERVICE: Duration = Duration::from_secs(20);
    const WAIT_FOR_RULES: Duration = Duration::from_secs(30);

    /// Where an installed PC gets its rules.
    enum Source<'a> {
        Server { server: &'a str, code: &'a str },
        File(&'a Path),
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if args.is_empty() {
            // Started by a double-click: the window closes when this ends.
            if let Err(error) = interactive() {
                eprintln!("\nerror: {error}");
            }
            pause();
            return;
        }
        let result = match args.as_slice() {
            ["install", "--user", server, code] => install_user(server, code),
            ["enroll", "--user", server, code] => enroll_user(server, code),
            ["uninstall", "--user"] => uninstall_user(),
            ["update", "--user"] => update_user(),
            ["update"] => update(),
            ["install", server, code] => install(Source::Server { server, code }),
            ["install", config] => install(Source::File(Path::new(config))),
            ["enroll", server, code] => enroll(server, code),
            ["apply", config] => apply(Path::new(config)),
            ["remove", token] => remove(Path::new(token)),
            ["status"] => status(),
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        };
        if let Err(error) = result {
            eprintln!("error: {error}");
            std::process::exit(1);
        }
    }

    /// Asks for administrator rights if needed, then for the server and the
    /// pairing code, and installs, or moves an installed PC to that server.
    fn interactive() -> Result<(), Box<dyn Error>> {
        // SAFETY: takes no arguments.
        let admin = unsafe { IsUserAnAdmin() }.as_bool();
        let installed = machine_installed();
        if !admin {
            println!("Pact setup\n");
            if user::installed() {
                if differs(&[user::USER_EXE], &user::program_dir())?
                    && ask_yes("This folder has another version of Pact. Update to it? [Y/n] ")?
                {
                    println!();
                    return update_user();
                }
                println!(
                    "Pact is installed for this Windows account. Enter a code to move it to a server.\n"
                );
                let (server, code) = ask_server_and_code()?;
                println!();
                return enroll_user(&server, &code);
            }
            if installed {
                // Only an administrator can change it.
                return run_as_administrator();
            }
            println!("How should Pact be installed?\n");
            println!("  1. For the whole PC. Needs an administrator's password once.");
            println!("     Hard to stop on a whim: the best choice when you can.");
            println!("  2. For this Windows account only. No administrator needed.");
            println!("     Can be ended from Task Manager, but that shows on the dashboard.\n");
            loop {
                match ask("Choose 1 or 2: ")?.as_str() {
                    "1" => return run_as_administrator(),
                    "2" => break,
                    _ => {}
                }
            }
            let (server, code) = ask_server_and_code()?;
            println!();
            return install_user(&server, &code);
        }
        println!("Pact setup\n");
        if installed && !service_alive()? {
            if ask_yes("Pact is installed but its service isn't running. Repair it? [Y/n] ")? {
                println!();
                return update();
            }
        } else if installed
            && differs(&[SERVICE_EXE, HELPER_EXE], &program_dir())?
            && ask_yes("This folder has another version of Pact. Update to it? [Y/n] ")?
        {
            println!();
            return update();
        }
        if installed {
            println!("Pact is already installed. Enter a code to move it to a server.\n");
        }
        let (server, code) = ask_server_and_code()?;
        println!();
        if installed {
            enroll(&server, &code)
        } else {
            install(Source::Server {
                server: &server,
                code: &code,
            })
        }
    }

    fn machine_installed() -> bool {
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .and_then(|m| m.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS))
            .is_ok()
    }

    fn ask_server_and_code() -> Result<(String, String), Box<dyn Error>> {
        let server = if BUILT_IN_SERVER.is_empty() {
            ask("Server address (https://...): ")?
        } else {
            let typed = ask(&format!("Server address [{BUILT_IN_SERVER}]: "))?;
            if typed.is_empty() {
                BUILT_IN_SERVER.to_owned()
            } else {
                typed
            }
        };
        let code = ask("Pairing code, from the dashboard's Devices page: ")?;
        Ok((server, code))
    }

    /// Yes unless the answer starts with n.
    fn ask_yes(question: &str) -> Result<bool, Box<dyn Error>> {
        Ok(!ask(question)?.to_lowercase().starts_with('n'))
    }

    /// The folder pact-setup runs from, where the programs to install are.
    fn here() -> Result<PathBuf, Box<dyn Error>> {
        Ok(std::env::current_exe()?
            .parent()
            .ok_or("could not find the folder of pact-setup")?
            .to_path_buf())
    }

    /// Whether any of `programs` next to pact-setup isn't the same file as
    /// the installed one in `installed`.
    fn differs(programs: &[&str], installed: &Path) -> Result<bool, Box<dyn Error>> {
        let here = here()?;
        Ok(programs.iter().any(|exe| match fs::read(here.join(exe)) {
            Ok(new) => fs::read(installed.join(exe)).map_or(true, |old| old != new),
            // Nothing to update to.
            Err(_) => false,
        }))
    }

    /// Hands the programs next to pact-setup to the service, which stops
    /// normally, swaps them in and is started again by Windows. The service
    /// can't be stopped from outside, so it does this itself. Settings,
    /// rules and usage stay.
    fn update() -> Result<(), Box<dyn Error>> {
        if !machine_installed() {
            return Err("Pact isn't installed for the whole PC: use `install`".into());
        }
        let here = here()?;
        for exe in [SERVICE_EXE, HELPER_EXE] {
            if !here.join(exe).exists() {
                return Err(format!("{exe} must be next to pact-setup").into());
            }
        }
        exclude_from_defender();
        if !service_alive()? {
            return repair(&here);
        }
        if !differs(&[SERVICE_EXE, HELPER_EXE], &program_dir())? {
            println!("Pact already runs these programs.");
            return Ok(());
        }
        let update = update_dir();
        let _ = fs::remove_dir_all(&update);
        fs::create_dir_all(&update)?;
        for exe in [SERVICE_EXE, HELPER_EXE] {
            fs::copy(here.join(exe), update.join(exe))?;
            user::unblock(&update.join(exe));
        }
        // Last: the service acts on this.
        fs::write(update.join(UPDATE_READY), "")?;
        println!("Updating: Pact stops, swaps in the new programs and starts again…");
        let deadline = Instant::now() + WAIT_FOR_SERVICE;
        while update.exists() && Instant::now() < deadline {
            if let Ok(reason) = fs::read_to_string(update.join(UPDATE_FAILED)) {
                let _ = fs::remove_dir_all(&update);
                return Err(format!("the update failed, Pact keeps its version: {reason}").into());
            }
            thread::sleep(Duration::from_millis(500));
        }
        if update.exists() {
            let _ = fs::remove_dir_all(&update);
            return Err(
                "Pact didn't take the update: is the service running? See `pact-setup status`"
                    .into(),
            );
        }
        keep_setup_copy(&here, &program_dir());
        // Windows starts it again 5 seconds after it ends.
        thread::sleep(Duration::from_secs(7));
        println!("Pact is updated and running again.");
        Ok(())
    }

    /// Defender has taken pact-helper for a trojan and deleted it. Not being
    /// able to add the exclusions isn't fatal: another antivirus, or a policy.
    fn exclude_from_defender() {
        match pact_windows::defender::exclude() {
            Ok(()) => println!("Defender leaves Pact's folders alone."),
            Err(error) => println!("note: {error}"),
        }
    }

    /// Running, or about to be. A service Windows has given up restarting,
    /// such as when its program was deleted, is neither.
    fn service_alive() -> Result<bool, Box<dyn Error>> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|e| {
            format!("could not reach the service manager (run as administrator): {e}")
        })?;
        let state = manager
            .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)?
            .query_status()?
            .current_state;
        Ok(matches!(
            state,
            ServiceState::Running | ServiceState::StartPending
        ))
    }

    /// Puts the programs back for a service that isn't running, and starts
    /// it. Settings, rules and usage stay. Administrators may start the
    /// service but not stop it, so the right to start it is given for the
    /// moment, then the usual ones put back.
    fn repair(here: &Path) -> Result<(), Box<dyn Error>> {
        println!("The Pact service isn't running: putting its programs back and starting it…");
        // Copies Firefox started for the extension keep the file in use, as
        // would a service program Windows lost track of.
        pact_windows::processes::end_all(HELPER_EXE);
        pact_windows::processes::end_all(SERVICE_EXE);
        let programs = program_dir();
        fs::create_dir_all(&programs)
            .map_err(|e| format!("could not create {}: {e}", programs.display()))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        for exe in [SERVICE_EXE, HELPER_EXE] {
            let source = here.join(exe);
            let target = programs.join(exe);
            if target.exists() {
                // A name of its own: an earlier one may still be locked, by
                // an antivirus for one. The service deletes these.
                let aside = programs.join(format!("{exe}.{stamp}.old"));
                if let Err(error) = fs::rename(&target, &aside) {
                    fs::remove_file(&target).map_err(|_| {
                        format!("could not move {} aside: {error}", target.display())
                    })?;
                }
            }
            fs::copy(&source, &target).map_err(|e| {
                format!(
                    "could not copy {} to {}: {e}",
                    source.display(),
                    target.display()
                )
            })?;
            user::unblock(&target);
        }
        let _ = fs::remove_dir_all(update_dir());
        keep_setup_copy(here, &programs);

        run("sc.exe", &["sdset", SERVICE_NAME, REPAIR_SDDL])?;
        let started = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .and_then(|manager| manager.open_service(SERVICE_NAME, ServiceAccess::START))
            .and_then(|service| service.start::<OsString>(&[]));
        let restored = run("sc.exe", &["sdset", SERVICE_NAME, SERVICE_SDDL]);
        started.map_err(|e| format!("could not start the service: {e}"))?;
        restored?;
        thread::sleep(Duration::from_secs(5));
        if !service_alive()? {
            return Err(
                format!("the service stopped again: see {}", paths().log().display()).into(),
            );
        }
        println!("Pact is repaired and running again.");
        Ok(())
    }

    /// Leaves a copy of this program next to the installed ones, so `status`
    /// and `update` are always at hand.
    fn keep_setup_copy(here: &Path, programs: &Path) {
        if here == programs {
            return;
        }
        let target = programs.join("pact-setup.exe");
        if let Ok(me) = std::env::current_exe()
            && fs::copy(me, &target).is_ok()
        {
            user::unblock(&target);
        }
    }

    /// Stops the account's program normally, replaces it and starts it again.
    fn update_user() -> Result<(), Box<dyn Error>> {
        not_as_administrator()?;
        if !user::installed() {
            return Err("Pact isn't installed for this account: use `install --user`".into());
        }
        let here = here()?;
        let new = here.join(user::USER_EXE);
        if !new.exists() {
            return Err(format!("{} must be next to pact-setup", user::USER_EXE).into());
        }
        if !differs(&[user::USER_EXE], &user::program_dir())? {
            println!("Pact already runs this program.");
            return Ok(());
        }
        let request = user::update_request();
        fs::write(&request, "update")?;
        let deadline = Instant::now() + WAIT_FOR_SERVICE;
        while request.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(500));
        }
        // It wasn't running, or didn't answer in time.
        let _ = fs::remove_file(&request);
        let exe = user::program_dir().join(user::USER_EXE);
        // Also the copy Firefox started for the extension.
        pact_windows::processes::end_all(user::USER_EXE);
        // The program may take a moment to let go of its file.
        let mut copied = fs::copy(&new, &exe);
        for _ in 0..10 {
            if copied.is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(500));
            copied = fs::copy(&new, &exe);
        }
        if copied.is_ok() {
            user::unblock(&exe);
        }
        copied.map_err(|e| {
            // Programs from before updates existed don't answer the request.
            format!(
                "could not replace {}: {e}. If Pact is still running, end pact-user.exe \
                 in Task Manager's Details tab and try again",
                exe.display()
            )
        })?;
        Command::new(&exe).spawn()?;
        println!("Pact is updated and running again for this account.");
        Ok(())
    }

    fn ask(question: &str) -> Result<String, Box<dyn Error>> {
        print!("{question}");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        Ok(answer.trim().to_owned())
    }

    fn pause() {
        print!("\nPress Enter to close.");
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().lock().read_line(&mut String::new());
    }

    /// Starts this program again with Windows' administrator prompt, in its
    /// own window.
    fn run_as_administrator() -> Result<(), Box<dyn Error>> {
        let exe = wide(&std::env::current_exe()?.to_string_lossy());
        // SAFETY: the strings are NUL-terminated and outlive the call.
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                PCWSTR(exe.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean it started.
        if result.0 as usize > 32 {
            // The new window takes over; this one has nothing more to say.
            std::process::exit(0);
        }
        Err(
            "Pact setup needs administrator rights: accept Windows' prompt, or \
             right-click it and choose Run as administrator"
                .into(),
        )
    }

    fn install(source: Source) -> Result<(), Box<dyn Error>> {
        // Check everything that can fail before changing the machine. The
        // pairing code is used up here, so nothing after can fail for
        // lack of rights.
        public_key()?;
        let manager = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
        )
        .map_err(|e| format!("could not reach the service manager (run as administrator): {e}"))?;
        if manager
            .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
            .is_ok()
        {
            return Err(
                "Pact is already installed: use `enroll` to change its server, or `status`".into(),
            );
        }
        if user::installed() {
            return Err(
                "Pact is installed for this Windows account: remove that first with \
                 `pact-setup uninstall --user`, so time isn't counted twice"
                    .into(),
            );
        }
        let here = std::env::current_exe()?
            .parent()
            .ok_or("could not find the folder of pact-setup")?
            .to_path_buf();
        for exe in [SERVICE_EXE, HELPER_EXE] {
            if !here.join(exe).exists() {
                return Err(format!("{exe} must be next to pact-setup").into());
            }
        }
        let (config_text, enrolled) = match &source {
            Source::File(path) => {
                load_config(path)?;
                (Some(fs::read_to_string(path)?), None)
            }
            Source::Server { server, code } => {
                (None, Some(pact_agent::sync::enroll(server, code)?))
            }
        };

        let programs = program_dir();
        fs::create_dir_all(&programs)?;
        fs::create_dir_all(&paths().dir)?;
        // Before the programs land, or Defender may delete them at once.
        exclude_from_defender();
        for exe in [SERVICE_EXE, HELPER_EXE] {
            fs::copy(here.join(exe), programs.join(exe))?;
            user::unblock(&programs.join(exe));
        }
        keep_setup_copy(&here, &programs);

        let paths = paths();
        fs::create_dir_all(&paths.dir)?;
        restrict_data_folder(&paths.dir)?;
        if let Some(text) = &config_text {
            write_atomic(&paths.active_config(), text)?;
        }
        if let Some((settings, name)) = &enrolled {
            write_settings(settings)?;
            // Saved now, so night windows meant for other devices never apply.
            let today = pact_core::Limits::default().day_of(chrono::Local::now().naive_local());
            let (mut state, _) = State::load(&paths.state(), today);
            state.device_name = Some(name.clone());
            state.save(&paths.state())?;
        }

        let service = manager.create_service(
            &ServiceInfo {
                name: OsString::from(SERVICE_NAME),
                display_name: OsString::from("Pact"),
                service_type: ServiceType::OWN_PROCESS,
                start_type: ServiceStartType::AutoStart,
                error_control: ServiceErrorControl::Normal,
                executable_path: programs.join(SERVICE_EXE),
                launch_arguments: vec![],
                dependencies: vec![],
                account_name: None,
                account_password: None,
            },
            ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS,
        )?;
        let restart = ServiceAction {
            action_type: ServiceActionType::Restart,
            delay: Duration::from_secs(5),
        };
        service.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart.clone(), restart.clone(), restart]),
        })?;
        service.start::<OsString>(&[])?;

        // Last, because it takes away the rights used above.
        run("sc.exe", &["sdset", SERVICE_NAME, SERVICE_SDDL])?;

        match enrolled {
            None => println!("Pact is installed and running, without a server."),
            Some((_, name)) => {
                println!("Pact is installed and running, as {name:?} on the server.");
                wait_for_rules(&paths);
            }
        }
        Ok(())
    }

    /// Waits a little for Pact to fetch its first rules.
    fn wait_for_rules(paths: &Paths) {
        let path = paths.active_config();
        let deadline = Instant::now() + WAIT_FOR_RULES;
        while Instant::now() < deadline {
            if let Ok(config) = load_config(&path) {
                println!(
                    "rules version {} from the server are in force.",
                    config.version
                );
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
        println!(
            "No rules from the server yet. If none are saved, save them on the dashboard's \
             Rules page: Pact checks every minute. See `pact-setup status`."
        );
    }

    /// Changes the server or token. The service notices within seconds.
    fn enroll(server: &str, code: &str) -> Result<(), Box<dyn Error>> {
        if !paths().dir.exists() {
            return Err("Pact isn't installed: use `install` instead".into());
        }
        let (settings, name) = pact_agent::sync::enroll(server, code)?;
        write_settings(&settings)?;
        println!(
            "Pact now reports to {} as {name:?}. It switches within 10 seconds.",
            settings.server
        );
        Ok(())
    }

    /// Account-only commands must run as the account Pact is for. Run as
    /// administrator, they would act on the administrator's account.
    fn not_as_administrator() -> Result<(), Box<dyn Error>> {
        // SAFETY: takes no arguments.
        if unsafe { IsUserAnAdmin() }.as_bool() {
            return Err(
                "for one account, run pact-setup from that account, without \
                 administrator rights: as administrator it would install for the \
                 administrator's account instead"
                    .into(),
            );
        }
        Ok(())
    }

    /// Installs `pact-user.exe` for this account: it starts at every login.
    fn install_user(server: &str, code: &str) -> Result<(), Box<dyn Error>> {
        not_as_administrator()?;
        public_key()?;
        if machine_installed() {
            return Err("Pact is already installed for the whole PC".into());
        }
        if user::installed() {
            return Err("Pact is already installed for this account: use `enroll --user`".into());
        }
        let here = std::env::current_exe()?
            .parent()
            .ok_or("could not find the folder of pact-setup")?
            .to_path_buf();
        if !here.join(user::USER_EXE).exists() {
            return Err(format!("{} must be next to pact-setup", user::USER_EXE).into());
        }
        let (settings, name) = pact_agent::sync::enroll(server, code)?;

        let programs = user::program_dir();
        fs::create_dir_all(&programs)?;
        let exe = programs.join(user::USER_EXE);
        fs::copy(here.join(user::USER_EXE), &exe)?;
        user::unblock(&exe);
        let paths = user::paths();
        fs::create_dir_all(&paths.dir)?;
        write_atomic(&paths.settings(), &serde_json::to_string_pretty(&settings)?)?;
        let today = pact_core::Limits::default().day_of(chrono::Local::now().naive_local());
        let (mut state, _) = State::load(&paths.state(), today);
        state.device_name = Some(name.clone());
        state.save(&paths.state())?;

        let command = format!("\"{}\"", exe.display());
        run(
            "reg.exe",
            &[
                "add",
                user::RUN_KEY,
                "/v",
                user::RUN_VALUE,
                "/t",
                "REG_SZ",
                "/d",
                &command,
                "/f",
            ],
        )?;
        // A second way to start at login, handled apart from the registry.
        if let Err(error) = user::create_shortcut(&exe, &user::startup_shortcut()) {
            println!("note: could not add Pact to the Startup folder: {error}");
        }
        Command::new(&exe).spawn()?;
        println!("Pact is installed for this account and running, as {name:?} on the server.");
        println!("It starts at every login.");
        wait_for_rules(&paths);
        Ok(())
    }

    fn enroll_user(server: &str, code: &str) -> Result<(), Box<dyn Error>> {
        not_as_administrator()?;
        if !user::installed() {
            return Err("Pact isn't installed for this account: use `install --user`".into());
        }
        let (settings, name) = pact_agent::sync::enroll(server, code)?;
        write_atomic(
            &user::paths().settings(),
            &serde_json::to_string_pretty(&settings)?,
        )?;
        println!(
            "Pact now reports to {} as {name:?}. It switches within 10 seconds.",
            settings.server
        );
        Ok(())
    }

    /// Asks the running program to report that it's stopping and end, then
    /// removes it from startup and deletes it. The data folder stays.
    fn uninstall_user() -> Result<(), Box<dyn Error>> {
        if !user::installed() {
            return Err("Pact isn't installed for this account".into());
        }
        let request = user::stop_request();
        fs::write(&request, "stop")?;
        let deadline = Instant::now() + WAIT_FOR_SERVICE;
        while request.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(500));
        }
        // It wasn't running, or didn't answer in time.
        let _ = fs::remove_file(&request);
        let _ = run(
            "reg.exe",
            &["delete", user::RUN_KEY, "/v", user::RUN_VALUE, "/f"],
        );
        let _ = fs::remove_file(user::startup_shortcut());
        // Also the copy Firefox started for the extension.
        pact_windows::processes::end_all(user::USER_EXE);
        // The program may take a moment to let go of its file.
        let mut removed = fs::remove_dir_all(user::program_dir());
        for _ in 0..10 {
            if removed.is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(500));
            removed = fs::remove_dir_all(user::program_dir());
        }
        removed.map_err(|e| format!("could not delete {}: {e}", user::program_dir().display()))?;
        println!(
            "Pact is removed for this account. Its data stays in {}.",
            user::data_dir().display()
        );
        Ok(())
    }

    /// Writes `agent.json`, readable only by SYSTEM and administrators: it
    /// holds the device token.
    fn write_settings(settings: &Settings) -> Result<(), Box<dyn Error>> {
        let path = paths().settings();
        let temporary = path.with_extension("new");
        fs::write(&temporary, serde_json::to_string_pretty(settings)?)?;
        let file = temporary
            .to_str()
            .ok_or("the data folder path is not valid text")?;
        run(
            "icacls.exe",
            &[
                file,
                "/inheritance:r",
                "/grant:r",
                &format!("{SID_SYSTEM}:F"),
                "/grant:r",
                &format!("{SID_ADMINISTRATORS}:F"),
            ],
        )?;
        // The rename keeps the file's permissions.
        fs::rename(&temporary, &path)?;
        Ok(())
    }

    /// Everyone can read (the helper runs as the user), only admins can write.
    fn restrict_data_folder(data: &Path) -> Result<(), Box<dyn Error>> {
        let folder = data
            .to_str()
            .ok_or("the data folder path is not valid text")?;
        let grant = |sid: &str, rights: &str| format!("{sid}:(OI)(CI){rights}");
        run(
            "icacls.exe",
            &[
                folder,
                "/inheritance:r",
                "/grant:r",
                &grant(SID_SYSTEM, "F"),
                "/grant:r",
                &grant(SID_ADMINISTRATORS, "F"),
                "/grant:r",
                &grant(SID_USERS, "RX"),
            ],
        )
    }

    fn run(program: &str, args: &[&str]) -> Result<(), Box<dyn Error>> {
        let output = Command::new(program).args(args).output()?;
        if output.status.success() {
            return Ok(());
        }
        Err(format!(
            "{program} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        )
        .into())
    }

    fn apply(config_path: &Path) -> Result<(), Box<dyn Error>> {
        let config = load_config(config_path)?;
        let paths = paths();
        let current = load_config(&paths.active_config())
            .map(|c| c.version)
            .unwrap_or(0);
        if config.version <= current {
            return Err(format!(
                "version {} is not newer than the active version {current}",
                config.version
            )
            .into());
        }
        write_atomic(&paths.incoming_config(), &fs::read_to_string(config_path)?)?;

        let deadline = Instant::now() + WAIT_FOR_SERVICE;
        while Instant::now() < deadline {
            if load_config(&paths.active_config()).is_ok_and(|c| c.version == config.version) {
                println!("config version {} is active", config.version);
                return Ok(());
            }
            thread::sleep(Duration::from_millis(500));
        }
        Err("the service did not apply the config in time: check `pact-setup status`".into())
    }

    fn remove(token_path: &Path) -> Result<(), Box<dyn Error>> {
        let text = fs::read_to_string(token_path)?;
        verify_removal(&public_key()?, &text, chrono::Utc::now().timestamp())?;
        write_atomic(&removal_token_path(), &text)?;

        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let deadline = Instant::now() + WAIT_FOR_SERVICE;
        while Instant::now() < deadline {
            if manager
                .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
                .is_err()
            {
                println!("Pact is removed. Its files are deleted a few seconds from now.");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(500));
        }
        Err("the service did not remove itself in time: check `pact-setup status`".into())
    }

    fn status() -> Result<(), Box<dyn Error>> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let state = manager
            .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
            .and_then(|service| service.query_status())
            .map(|status| status.current_state);
        let key = public_key()?;
        match state {
            Ok(state) => {
                match state {
                    ServiceState::Running => println!("for the whole PC: running"),
                    other => println!("for the whole PC: {other:?}"),
                }
                print_status(&paths(), &key);
            }
            Err(_) if user::installed() => {
                println!("for this Windows account only");
                print_status(&user::paths(), &key);
            }
            Err(_) => println!("Pact isn't installed"),
        }
        Ok(())
    }

    fn print_status(paths: &Paths, key: &pact_core::signed_key::VerifyingKey) {
        print!("{}", pact_agent::status_text(paths, key));
        if let Ok(log) = fs::read_to_string(paths.log()) {
            println!("\nrecent log ({}):", paths.log().display());
            let lines: Vec<&str> = log.lines().collect();
            for line in &lines[lines.len().saturating_sub(15)..] {
                println!("  {line}");
            }
        }
    }
}
