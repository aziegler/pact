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
    use std::path::Path;
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    use pact_agent::State;
    use pact_agent::sync::{Server, Settings};
    use pact_core::verify_removal;
    use pact_windows::{
        HELPER_EXE, SERVICE_EXE, SERVICE_NAME, data_dir, load_config, paths, program_dir,
        public_key, removal_token_path, write_atomic,
    };
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
        ServiceState, ServiceType,
    };
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

    const USAGE: &str = "\
usage (from a terminal opened as administrator):
  pact-setup install <server-url> <device-token>   install, and take the rules from the server
  pact-setup install <config.signed.json>          install with a signed config, without a server
  pact-setup enroll <server-url> <device-token>    report to a server, or another one
  pact-setup apply <config.signed.json>            apply a newer signed config
  pact-setup remove <removal.token>                uninstall with a signed token
  pact-setup status                                show the current state

The device token comes from the dashboard's Devices page.";

    /// Who may do what to the service. SYSTEM has full control. Administrators
    /// can query it and change these permissions (WD), but can't stop or delete
    /// it (RP, WP, SD) without changing them first. That's the intended friction,
    /// and `sc sdset` remains the way out.
    const SERVICE_SDDL: &str = "D:(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)\
                                (A;;CCLCSWLOCRRCWD;;;BA)\
                                (A;;CCLCSWLOCRRC;;;IU)";

    // Well-known SIDs, because group names are translated on non-English Windows.
    const SID_SYSTEM: &str = "*S-1-5-18";
    const SID_ADMINISTRATORS: &str = "*S-1-5-32-544";
    const SID_USERS: &str = "*S-1-5-32-545";

    const WAIT_FOR_SERVICE: Duration = Duration::from_secs(20);
    const WAIT_FOR_RULES: Duration = Duration::from_secs(30);
    const SERVER_TIMEOUT: Duration = Duration::from_secs(15);

    /// Where an installed PC gets its rules.
    enum Source<'a> {
        Server(Settings),
        File(&'a Path),
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = match args.as_slice() {
            ["install", server, token] => install(Source::Server(settings(server, token))),
            ["install", config] => install(Source::File(Path::new(config))),
            ["enroll", server, token] => enroll(settings(server, token)),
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

    fn settings(server: &str, token: &str) -> Settings {
        Settings {
            server: server.trim().trim_end_matches('/').to_owned(),
            token: token.trim().to_owned(),
        }
    }

    /// Checks the token with the server, and returns this PC's name there.
    fn check_with_server(settings: &Settings) -> Result<String, Box<dyn Error>> {
        let server = Server::new(settings, SERVER_TIMEOUT)?;
        let answer = server.hello(chrono::Utc::now().timestamp())?;
        Ok(answer
            .device
            .ok_or("the server didn't give this device's name")?)
    }

    fn install(source: Source) -> Result<(), Box<dyn Error>> {
        // Check everything that can fail before changing the machine.
        public_key()?;
        let (config_text, name) = match &source {
            Source::File(path) => {
                load_config(path)?;
                (Some(fs::read_to_string(path)?), None)
            }
            Source::Server(settings) => (None, Some(check_with_server(settings)?)),
        };
        let here = std::env::current_exe()?
            .parent()
            .ok_or("could not find the folder of pact-setup")?
            .to_path_buf();
        for exe in [SERVICE_EXE, HELPER_EXE] {
            if !here.join(exe).exists() {
                return Err(format!("{exe} must be next to pact-setup").into());
            }
        }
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

        let programs = program_dir();
        fs::create_dir_all(&programs)?;
        for exe in [SERVICE_EXE, HELPER_EXE] {
            fs::copy(here.join(exe), programs.join(exe))?;
        }

        let paths = paths();
        fs::create_dir_all(&paths.dir)?;
        restrict_data_folder(&paths.dir)?;
        if let Some(text) = &config_text {
            write_atomic(&paths.active_config(), text)?;
        }
        if let (Source::Server(settings), Some(name)) = (&source, &name) {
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

        match name {
            None => println!("Pact is installed and running, without a server."),
            Some(name) => {
                println!("Pact is installed and running, as {name:?} on the server.");
                wait_for_rules();
            }
        }
        Ok(())
    }

    /// Waits a little for the service to fetch its first rules.
    fn wait_for_rules() {
        let path = paths().active_config();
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
    fn enroll(settings: Settings) -> Result<(), Box<dyn Error>> {
        let name = check_with_server(&settings)?;
        if !paths().dir.exists() {
            return Err("Pact isn't installed: use `install` instead".into());
        }
        write_settings(&settings)?;
        println!(
            "Pact now reports to {} as {name:?}. It switches within 10 seconds.",
            settings.server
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
        match state {
            Ok(ServiceState::Running) => println!("service: running"),
            Ok(other) => println!("service: {other:?}"),
            Err(_) => println!("service: not installed"),
        }
        let paths = paths();
        print!("{}", pact_agent::status_text(&paths, &public_key()?));

        if let Ok(log) = fs::read_to_string(paths.log()) {
            println!("\nrecent log ({}):", data_dir().join("agent.log").display());
            let lines: Vec<&str> = log.lines().collect();
            for line in &lines[lines.len().saturating_sub(15)..] {
                println!("  {line}");
            }
        }
        Ok(())
    }
}
