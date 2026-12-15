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

use pact_agent::{Agent, Options, Paths, Settings, State, browser};
use pact_core::signed_key::VerifyingKey;
use pact_core::{public_key_from_text, verify_config};
use serde::{Deserialize, Serialize};

use crate::platform::Linux;

const BUILT_IN_KEY: &str = env!("PACT_BUILT_IN_KEY");
/// The server to enroll with when none is given; may be empty.
const BUILT_IN_SERVER: &str = env!("PACT_BUILT_IN_SERVER");
const TICK: Duration = Duration::from_secs(1);
const UNIT: &str = "pact.service";

const USAGE: &str = "\
usage:
  pact-linux install [<server-url>] <code>   enroll, then run at every login (systemd user service)
  pact-linux enroll [<server-url>] <code>    report to a server, or another one
  pact-linux apply <signed-config>           use a config signed with pact-admin
  pact-linux run                             run in this terminal
  pact-linux status                          rules, today's usage, sync
  pact-linux sample                          what's in front, for 10 seconds: names for groups
  pact-linux install                         run at every login, as already enrolled
  pact-linux uninstall                       stop it and remove the service

<code> is the pairing code from the dashboard's Devices page, or a device token.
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
    if browser::started_by_firefox() {
        if let Ok(dir) = data_dir() {
            browser::run_host(&dir, std::slice::from_ref(&dir));
        }
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["enroll", server, code] => enroll(server, code),
        ["enroll", code] => built_in_server().and_then(|server| enroll(&server, code)),
        ["apply", file] => apply(Path::new(file)),
        ["run"] => run(),
        ["status"] => status(),
        ["sample"] => sample(),
        ["install"] => install(),
        ["install", server, code] => enroll(server, code).and_then(|()| install()),
        ["install", code] => built_in_server()
            .and_then(|server| enroll(&server, code))
            .and_then(|()| install()),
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

fn built_in_server() -> Result<String, String> {
    if BUILT_IN_SERVER.is_empty() {
        return Err("this build has no server address: give it before the code".into());
    }
    Ok(BUILT_IN_SERVER.to_owned())
}

fn enroll(server: &str, code: &str) -> Result<(), String> {
    let paths = paths()?;
    let (settings, name) = pact_agent::sync::enroll(server, code)?;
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
        "enrolled with {} as {name:?}, saved to {}",
        all.server.as_ref().map_or("", |s| s.server.as_str()),
        paths.settings().display()
    );
    println!("if Pact is running, it switches within 10 seconds");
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

    let installed = installed_service();
    let options = Options {
        echo: true,
        update_files: if installed.is_some() {
            vec![PROGRAM]
        } else {
            Vec::new()
        },
        ..Options::default()
    };
    if let Err(error) = register_with_firefox() {
        eprintln!("could not set up the Firefox extension: {error}");
    }
    let linux = Linux::new(settings.lock_command, paths.dir.clone());
    let paths_for_stop = paths.clone();
    let mut agent = Agent::start(linux, paths, key, options);
    loop {
        agent.tick();
        if let Some(program) = &installed
            && let Some(update) = agent.take_update()
        {
            match replace_program(&update.file(PROGRAM), program) {
                Ok(()) => {
                    agent.stop(&format!("updating to build {}", update.release.build), true);
                    // systemd starts the new program within seconds.
                    return Ok(());
                }
                Err(error) => agent.update_failed(&error),
            }
        }
        let received = signal.load(Ordering::Relaxed);
        if received != 0 {
            let (reason, expected) = match received as i32 {
                signal_hook::consts::SIGINT => ("interrupted in its terminal".to_owned(), false),
                signal_hook::consts::SIGTERM => why_terminated(&paths_for_stop),
                other => (format!("signal {other}"), false),
            };
            agent.stop(&reason, expected);
            return Ok(());
        }
        std::thread::sleep(TICK);
    }
}

/// The program's name in a release, and where it's installed.
const PROGRAM: &str = "pact-linux";

/// This program's file, when it's the installed one started by systemd, which
/// starts it again after an update. A copy run by hand doesn't update itself.
fn installed_service() -> Option<PathBuf> {
    std::env::var_os("INVOCATION_ID")?;
    let program = home().ok()?.join(".local/lib/pact").join(PROGRAM);
    let same =
        fs::canonicalize(std::env::current_exe().ok()?).ok()? == fs::canonicalize(&program).ok()?;
    same.then_some(program)
}

/// Puts `new` in place of `program`, through a temporary file: `program` may
/// be running, and is never left half written.
fn replace_program(new: &Path, program: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let temporary = program.with_extension("new");
    fs::copy(new, &temporary)
        .and_then(|_| fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755)))
        .and_then(|()| fs::rename(&temporary, program))
        .map_err(|e| format!("{}: {e}", program.display()))
}

/// Left by `install` just before it restarts the service.
fn restart_request(paths: &Paths) -> PathBuf {
    paths.dir.join("restart.request")
}

/// How recent a restart request must be to count.
const RESTART_REQUEST_FOR: Duration = Duration::from_secs(60);

/// Why systemd sent SIGTERM: the computer shutting down, the session ending
/// or `install` restarting it are normal; otherwise someone stopped Pact.
fn why_terminated(paths: &Paths) -> (String, bool) {
    let request = restart_request(paths);
    let recent = fs::metadata(&request)
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < RESTART_REQUEST_FOR));
    let _ = fs::remove_file(&request);
    if recent {
        return (
            "restarted by pact-linux install (update or reinstall)".to_owned(),
            true,
        );
    }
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
    let mut linux = Linux::new(None, data_dir()?);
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
    print!("{}", pact_agent::status_text(&paths()?, &public_key()?));
    Ok(())
}

/// Where Firefox looks for the program the extension talks to.
fn firefox_manifest() -> Result<PathBuf, String> {
    Ok(home()?
        .join(".mozilla/native-messaging-hosts")
        .join(format!("{}.json", browser::HOST_NAME)))
}

fn register_with_firefox() -> Result<(), String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let file = firefox_manifest()?;
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(&file, browser::host_manifest(&program))
        .map_err(|e| format!("{}: {e}", file.display()))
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
    let program = program_dir.join(PROGRAM);
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    replace_program(&current, &program)?;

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
    // So the running one reports a normal stop, not someone stopping it.
    if let Ok(paths) = paths() {
        let _ = fs::write(restart_request(&paths), "");
    }
    systemctl(&["restart", UNIT])?;
    println!("installed and running. Follow it with: journalctl --user -u pact -f");
    Ok(())
}

fn uninstall() -> Result<(), String> {
    let home = home()?;
    let _ = systemctl(&["disable", "--now", UNIT]);
    let _ = fs::remove_file(home.join(".config/systemd/user").join(UNIT));
    let _ = fs::remove_dir_all(home.join(".local/lib/pact"));
    let _ = fs::remove_file(firefox_manifest()?);
    systemctl(&["daemon-reload"])?;
    println!(
        "removed. Data stays in {}; delete it if you want.",
        data_dir()?.display()
    );
    Ok(())
}
