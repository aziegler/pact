//! Installs and manages Pact on the PC. It holds no secrets: configs and removal
//! tokens must already be signed on the approver's machine.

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

    use pact_core::verify_removal;
    use pact_windows::{
        HELPER_EXE, SERVICE_EXE, SERVICE_NAME, active_config_path, data_dir, incoming_config_path,
        load_config, program_dir, public_key, removal_token_path, service_log_path, usage_path,
        write_atomic,
    };
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
        ServiceState, ServiceType,
    };
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

    const USAGE: &str = "\
usage (from a terminal opened as administrator):
  pact-setup install <config.signed.json>    install and start Pact
  pact-setup apply <config.signed.json>      apply a newer signed config
  pact-setup remove <removal.token>          uninstall with a signed token
  pact-setup status                          show the current state";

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

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = match args.as_slice() {
            ["install", config] => install(Path::new(config)),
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

    fn install(config_path: &Path) -> Result<(), Box<dyn Error>> {
        // Check everything that can fail before changing the machine.
        let config = load_config(config_path)?;
        let config_text = fs::read_to_string(config_path)?;
        let source = std::env::current_exe()?
            .parent()
            .ok_or("could not find the folder of pact-setup")?
            .to_path_buf();
        for exe in [SERVICE_EXE, HELPER_EXE] {
            if !source.join(exe).exists() {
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
            return Err("Pact is already installed".into());
        }

        let programs = program_dir();
        fs::create_dir_all(&programs)?;
        for exe in [SERVICE_EXE, HELPER_EXE] {
            fs::copy(source.join(exe), programs.join(exe))?;
        }

        let data = data_dir();
        fs::create_dir_all(&data)?;
        restrict_data_folder(&data)?;
        write_atomic(&active_config_path(), &config_text)?;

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

        println!(
            "installed config version {} and started Pact",
            config.version
        );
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
        let current = load_config(&active_config_path())
            .map(|c| c.version)
            .unwrap_or(0);
        if config.version <= current {
            return Err(format!(
                "version {} is not newer than the active version {current}",
                config.version
            )
            .into());
        }
        write_atomic(&incoming_config_path(), &fs::read_to_string(config_path)?)?;

        let deadline = Instant::now() + WAIT_FOR_SERVICE;
        while Instant::now() < deadline {
            if load_config(&active_config_path()).is_ok_and(|c| c.version == config.version) {
                println!("config version {} is active", config.version);
                return Ok(());
            }
            thread::sleep(Duration::from_millis(500));
        }
        Err("the service did not apply the config in time: check `pact-setup status`".into())
    }

    fn remove(token_path: &Path) -> Result<(), Box<dyn Error>> {
        let text = fs::read_to_string(token_path)?;
        verify_removal(&public_key(), &text, chrono::Utc::now().timestamp())?;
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

    /// Today's minutes per group, as last saved by the service (every 30
    /// seconds while something is counting).
    fn print_usage(limits: &pact_core::Limits) {
        if limits.groups.is_empty() {
            return;
        }
        let ledger = fs::read_to_string(usage_path())
            .ok()
            .and_then(|text| serde_json::from_str::<pact_core::Ledger>(&text).ok());
        println!("\ntoday's usage:");
        for group in &limits.groups {
            let used = ledger.as_ref().map_or(0, |l| l.used(&group.name)) / 60;
            println!(
                "  {}: {used} of {} minutes",
                group.name, group.daily_minutes
            );
        }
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

        match load_config(&active_config_path()) {
            Ok(config) => {
                let now = chrono::Local::now().naive_local();
                println!("config:  version {}", config.version);
                println!(
                    "night:   {}",
                    if config.night.is_night(now) {
                        "yes"
                    } else {
                        "no"
                    }
                );
                match config.night.next_start(now) {
                    Some(start) => println!("next:    {start}"),
                    None => println!("next:    none scheduled"),
                }
                print_usage(&config.limits);
            }
            Err(error) => println!("config:  {error}"),
        }

        if let Ok(log) = fs::read_to_string(service_log_path()) {
            println!("\nrecent log:");
            let lines: Vec<&str> = log.lines().collect();
            for line in &lines[lines.len().saturating_sub(15)..] {
                println!("  {line}");
            }
        }
        Ok(())
    }
}
