//! Pact for a Linux desktop. Runs as a systemd user service in the graphical
//! session: easy to stop, but stopping shows on the dashboard.

mod platform;

use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pact_agent::{Agent, Options, Paths, Settings, State};
use pact_core::signed_key::VerifyingKey;
use pact_core::{public_key_from_text, verify_config};
use serde::{Deserialize, Serialize};

use crate::platform::Linux;

const BUILT_IN_KEY: &str = env!("PACT_BUILT_IN_KEY");
const TICK: Duration = Duration::from_secs(1);
const UNIT: &str = "pact.service";

const USAGE: &str = "\
usage:
  pact-linux enroll <server-url> <device-token>   report to a server (token from the dashboard)
  pact-linux apply <signed-config>                 use a config signed with pact-admin
  pact-linux run                                   run in this terminal
  pact-linux status                                rules, today's usage, sync
  pact-linux sample                                what's in front, for 10 seconds: names for groups
  pact-linux install                               run at login, as a systemd user service
  pact-linux uninstall                             stop it and remove the service

Files are in $PACT_DIR, else $XDG_STATE_HOME/pact, else ~/.local/state/pact.";

/// `agent.json`: the agent's settings, plus how to lock on this machine.
#[derive(Default, Serialize, Deserialize)]
struct LinuxSettings {
    #[serde(flatten)]
    server: Option<Settings>,
    /// Runs to lock the screen, instead of `loginctl lock-session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lock_command: Option<Vec<String>>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["enroll", server, token] => enroll(server, token),
        ["apply", file] => apply(Path::new(file)),
        ["run"] => run(),
        ["status"] => status(),
        ["sample"] => sample(),
        ["install"] => install(),
        ["uninstall"] => uninstall(),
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

fn public_key() -> Result<VerifyingKey, String> {
    if BUILT_IN_KEY.is_empty() {
        return Err(
            "built without a public key: set PACT_PUBLIC_KEY or create keys/pact.pub, then rebuild"
                .into(),
        );
    }
    public_key_from_text(BUILT_IN_KEY)
        .map_err(|e| format!("the built-in public key is invalid: {e}"))
}

fn data_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("PACT_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(state) = std::env::var_os("XDG_STATE_HOME") {
        return Ok(PathBuf::from(state).join("pact"));
    }
    let home = std::env::var_os("HOME").ok_or("HOME isn't set")?;
    Ok(PathBuf::from(home).join(".local/state/pact"))
}

fn paths() -> Result<Paths, String> {
    let dir = data_dir()?;
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    Ok(Paths::new(dir))
}

fn read_settings(paths: &Paths) -> LinuxSettings {
    fs::read_to_string(paths.settings())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn enroll(server: &str, token: &str) -> Result<(), String> {
    let paths = paths()?;
    let settings = Settings {
        server: server.trim_end_matches('/').to_owned(),
        token: token.trim().to_owned(),
    };
    let server = pact_agent::sync::Server::new(&settings, Duration::from_secs(15))?;
    let answer = server.hello(chrono::Utc::now().timestamp())?;
    let name = answer
        .device
        .ok_or("the server didn't give this device's name")?;
    // Saved now, so night windows meant for other devices never apply here.
    let today = pact_core::Limits::default().day_of(chrono::Local::now().naive_local());
    let (mut state, _) = State::load(&paths.state(), today);
    state.device_name = Some(name.clone());
    state.save(&paths.state())?;

    let mut all = read_settings(&paths);
    all.server = Some(settings);
    let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    // Only this user may read the token.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(paths.settings())
        .map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut file, text.as_bytes()).map_err(|e| e.to_string())?;
    println!(
        "enrolled as {name:?}, saved to {}",
        paths.settings().display()
    );
    println!("restart Pact to use it: systemctl --user restart pact (or run it again)");
    Ok(())
}

fn apply(file: &Path) -> Result<(), String> {
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let config = verify_config(&public_key()?, &text).map_err(|e| e.to_string())?;
    let paths = paths()?;
    fs::write(paths.incoming_config(), &text).map_err(|e| e.to_string())?;
    println!(
        "version {} handed over: Pact takes it within a few seconds if it's newer than what it has",
        config.version
    );
    Ok(())
}

fn run() -> Result<(), String> {
    let key = public_key()?;
    let paths = paths()?;
    let settings = read_settings(&paths);

    let signal = Arc::new(AtomicUsize::new(0));
    for number in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register_usize(number, Arc::clone(&signal), number as usize)
            .map_err(|e| e.to_string())?;
    }

    let options = Options {
        echo: true,
        ..Options::default()
    };
    let mut agent = Agent::start(Linux::new(settings.lock_command), paths, key, options);
    loop {
        agent.tick();
        let received = signal.load(Ordering::Relaxed);
        if received != 0 {
            let (reason, expected) = match received as i32 {
                signal_hook::consts::SIGINT => ("interrupted in its terminal".to_owned(), false),
                signal_hook::consts::SIGTERM => why_terminated(),
                other => (format!("signal {other}"), false),
            };
            agent.stop(&reason, expected);
            return Ok(());
        }
        std::thread::sleep(TICK);
    }
}

/// Why systemd sent SIGTERM: the computer shutting down or the session
/// ending are normal; otherwise someone stopped Pact.
fn why_terminated() -> (String, bool) {
    let stopping = |args: &[&str]| {
        std::process::Command::new("systemctl")
            .args(args)
            .arg("is-system-running")
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "stopping")
    };
    if stopping(&[]) {
        ("the computer is shutting down".to_owned(), true)
    } else if stopping(&["--user"]) {
        ("the session is ending".to_owned(), true)
    } else {
        ("asked to stop (systemctl stop or kill)".to_owned(), false)
    }
}

fn sample() -> Result<(), String> {
    use pact_agent::Platform;
    let mut linux = Linux::new(None);
    for _ in 0..10 {
        match linux.samples().first() {
            Some(sample) => println!(
                "in front: {:<24} idle: {} s",
                if sample.foreground_exe.is_empty() {
                    "(nothing)"
                } else {
                    &sample.foreground_exe
                },
                sample.idle_seconds
            ),
            None => println!("no X server: is DISPLAY set?"),
        }
        std::thread::sleep(TICK);
    }
    Ok(())
}

fn status() -> Result<(), String> {
    let paths = paths()?;
    let key = public_key()?;
    let config = fs::read_to_string(paths.active_config())
        .ok()
        .and_then(|text| verify_config(&key, &text).ok());
    match &config {
        Some(config) => println!("rules: version {}", config.version),
        None => println!("rules: none yet"),
    }
    let settings = read_settings(&paths);
    match &settings.server {
        Some(server) => println!("server: {}", server.server),
        None => println!("server: none, working offline"),
    }

    let Some(state) = fs::read_to_string(paths.state())
        .ok()
        .and_then(|text| serde_json::from_str::<State>(&text).ok())
    else {
        println!("usage: nothing recorded yet");
        return Ok(());
    };
    let local = |unix: i64| {
        chrono::DateTime::from_timestamp(unix, 0)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%a %-d %b %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default()
    };
    if let Some(alive) = state.alive_at {
        println!("last running: {}", local(alive));
    }
    match state.synced_at {
        Some(at) => println!("last report accepted: {}", local(at)),
        None if settings.server.is_some() => println!("last report accepted: never"),
        None => {}
    }
    println!(
        "waiting to be sent: {} events, {} finished days",
        state.events.len(),
        state.unsent_days.len()
    );
    println!("usage on {}:", state.ledger.day);
    let groups = config.map(|c| c.limits.groups).unwrap_or_default();
    for group in &groups {
        let used = state.ledger.used(&group.name);
        let others = used - state.ledger.own(&group.name);
        let shared = if others >= 60 {
            format!(" ({} on other devices)", others / 60)
        } else {
            String::new()
        };
        println!(
            "  {:<16} {:>3} of {} minutes{shared}",
            group.name,
            used / 60,
            group.daily_minutes
        );
    }
    for (name, seconds) in &state.ledger.seconds {
        if !groups.iter().any(|g| &g.name == name) {
            println!(
                "  {name:<16} {:>3} minutes (no longer a group)",
                seconds / 60
            );
        }
    }
    let mut programs: Vec<(&String, &u64)> = state.ledger.apps.iter().collect();
    programs.sort_by(|a, b| b.1.cmp(a.1));
    if !programs.is_empty() {
        println!("programs on {}:", state.ledger.day);
        for (name, seconds) in programs.iter().take(10) {
            println!("  {name:<24} {:>3} minutes", *seconds / 60);
        }
    }
    Ok(())
}

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME isn't set".to_owned())
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .map_err(|e| format!("systemctl: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("systemctl --user {} failed", args.join(" ")))
    }
}

/// Copies this program out of the build folder, and starts it at every login.
fn install() -> Result<(), String> {
    public_key()?;
    let home = home()?;
    let program_dir = home.join(".local/lib/pact");
    fs::create_dir_all(&program_dir).map_err(|e| e.to_string())?;
    let program = program_dir.join("pact-linux");
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    // Through a temporary file: the running service may be using the old one.
    let temporary = program.with_extension("new");
    fs::copy(&current, &temporary).map_err(|e| format!("copying the program: {e}"))?;
    fs::rename(&temporary, &program).map_err(|e| e.to_string())?;

    // A user service doesn't see the desktop's variables unless told.
    let mut environment = String::new();
    for name in ["DISPLAY", "XAUTHORITY"] {
        if let Ok(value) = std::env::var(name) {
            environment.push_str(&format!("Environment={name}={value}\n"));
        }
    }
    if !environment.contains("DISPLAY=") {
        return Err("DISPLAY isn't set: run install from a terminal in the desktop".into());
    }
    let mut dir = String::new();
    if let Some(value) = std::env::var_os("PACT_DIR") {
        dir = format!("Environment=PACT_DIR={}\n", Path::new(&value).display());
    }
    let unit = format!(
        "[Unit]\n\
         Description=Pact: shared screen-time rules\n\
         \n\
         [Service]\n\
         ExecStart={program} run\n\
         {environment}{dir}\
         Restart=always\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        program = program.display(),
    );
    let unit_dir = home.join(".config/systemd/user");
    fs::create_dir_all(&unit_dir).map_err(|e| e.to_string())?;
    fs::write(unit_dir.join(UNIT), unit).map_err(|e| e.to_string())?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    systemctl(&["restart", UNIT])?;
    println!("installed and running. Follow it with: journalctl --user -u pact -f");
    Ok(())
}

fn uninstall() -> Result<(), String> {
    let home = home()?;
    let _ = systemctl(&["disable", "--now", UNIT]);
    let _ = fs::remove_file(home.join(".config/systemd/user").join(UNIT));
    let _ = fs::remove_dir_all(home.join(".local/lib/pact"));
    systemctl(&["daemon-reload"])?;
    println!(
        "removed. Data stays in {}; delete it if you want.",
        data_dir()?.display()
    );
    Ok(())
}
