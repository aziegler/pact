//! Pact on Android: the shared agent (signed rules, budgets, night mode,
//! reports) behind a small interface the Kotlin app implements. Kotlin
//! knows what's on screen and can send someone home or lock the phone; this
//! decides when.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pact_agent::{Agent, Link, Options, Paths, Platform, Process, Sample, State, write_atomic};
use pact_core::public_key_from_text;
use pact_core::signed_key::VerifyingKey;

uniffi::setup_scaffolding!();

const BUILT_IN_KEY: &str = env!("PACT_BUILT_IN_KEY");
const BUILT_IN_SERVER: &str = env!("PACT_BUILT_IN_SERVER");

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum PactError {
    #[error("{0}")]
    Failed(String),
}

impl From<String> for PactError {
    fn from(message: String) -> Self {
        PactError::Failed(message)
    }
}

/// What the phone shows: the app in front, by package name ("" when
/// nothing counts, such as the home screen), and how long since the last
/// touch. The screen being off counts as idle.
#[derive(uniffi::Record)]
pub struct Screen {
    pub app: String,
    pub idle_seconds: u64,
    /// Apps playing outside the front: in picture-in-picture, or sound in
    /// the background. A site for a browser whose site is known.
    pub playing: Vec<String>,
}

/// What Kotlin does for the agent.
#[uniffi::export(callback_interface)]
pub trait Phone: Send + Sync {
    fn screen(&self) -> Screen;
    /// Leaves `app` if it's in front, back to the home screen. For a site
    /// in a browser, opens `page` in that browser instead, when given. Says
    /// whether it could.
    fn send_home(&self, app: String, page: Option<String>) -> bool;
    /// Pauses what `app` plays when it isn't in front. Says whether it could.
    fn stop_playing(&self, app: String) -> bool;
    /// A message, with a button opening `url` when there is one.
    fn notify(&self, text: String, label: Option<String>, url: Option<String>);
    fn lock(&self);
}

struct Bridge(Box<dyn Phone>);

impl Platform for Bridge {
    fn samples(&mut self) -> Vec<Sample> {
        let screen = self.0.screen();
        vec![Sample {
            foreground_exe: screen.app,
            idle_seconds: screen.idle_seconds,
            playing: screen.playing,
        }]
    }

    /// Android doesn't show other apps' processes: the one in front, and
    /// those playing, are what runs as far as Pact can tell. The one in
    /// front gets pid 0, the others 1.
    fn processes(&mut self) -> Vec<Process> {
        let screen = self.0.screen();
        let mut list = Vec::new();
        if !screen.app.is_empty() {
            list.push(Process {
                pid: 0,
                exe: screen.app.clone(),
            });
        }
        for app in screen.playing {
            if app != screen.app {
                list.push(Process { pid: 1, exe: app });
            }
        }
        list
    }

    fn terminate(&mut self, process: &Process) -> bool {
        self.close(process, None)
    }

    fn close(&mut self, process: &Process, page: Option<&str>) -> bool {
        if process.pid == 0 {
            self.0
                .send_home(process.exe.clone(), page.map(str::to_owned))
        } else {
            self.0.stop_playing(process.exe.clone())
        }
    }

    fn notify(&mut self, text: &str) {
        self.0.notify(text.to_owned(), None, None);
    }

    fn notify_with_link(&mut self, text: &str, link: &Link) {
        self.0.notify(
            text.to_owned(),
            Some(link.label.clone()),
            Some(link.url.clone()),
        );
    }

    fn lock(&mut self) {
        self.0.lock();
    }
}

fn public_key() -> Result<VerifyingKey, PactError> {
    if BUILT_IN_KEY.is_empty() {
        return Err(PactError::Failed(
            "built without a public key: set PACT_PUBLIC_KEY or create keys/pact.pub".into(),
        ));
    }
    public_key_from_text(BUILT_IN_KEY)
        .map_err(|e| PactError::Failed(format!("the built-in public key is invalid: {e}")))
}

fn paths(dir: &str) -> Paths {
    Paths::new(PathBuf::from(dir))
}

/// The agent, run by the app's service: `tick` once a second.
#[derive(uniffi::Object)]
pub struct PactAgent {
    agent: Mutex<Agent<Bridge>>,
}

#[uniffi::export]
impl PactAgent {
    /// Starts from the data in `dir`, the app's private files folder.
    #[uniffi::constructor]
    pub fn new(dir: String, phone: Box<dyn Phone>) -> Result<Arc<Self>, PactError> {
        let key = public_key()?;
        let paths = paths(&dir);
        std::fs::create_dir_all(&paths.dir).map_err(|e| PactError::Failed(e.to_string()))?;
        let options = Options {
            update_files: vec![APK],
            ..Options::default()
        };
        let agent = Agent::start(Bridge(phone), paths, key, options);
        Ok(Arc::new(PactAgent {
            agent: Mutex::new(agent),
        }))
    }

    pub fn tick(&self) {
        self.lock().tick();
    }

    /// Reports why it stops. `expected` is for a shutdown; anything else is
    /// a problem on the dashboard.
    pub fn stop(&self, reason: String, expected: bool) {
        self.lock().stop(&reason, expected);
    }

    /// Something the app noticed, such as a permission turned off.
    pub fn report_problem(&self, message: String) {
        self.lock().report_problem(&message);
    }

    /// A newer build, downloaded and checked against the signed release
    /// list, once. The app asks to install it.
    pub fn take_update(&self) -> Option<ReadyUpdate> {
        let update = self.lock().take_update()?;
        Some(ReadyUpdate {
            build: update.release.build,
            apk: update.file(APK).display().to_string(),
        })
    }

    /// The update couldn't be installed: reported, and tried again soon.
    pub fn update_failed(&self, message: String) {
        self.lock().update_failed(&message);
    }
}

/// The app's file under the server's `/downloads/`.
const APK: &str = "pact-android.apk";

#[derive(uniffi::Record)]
pub struct ReadyUpdate {
    pub build: u64,
    /// The checked APK, in the app's private files.
    pub apk: String,
}

impl PactAgent {
    fn lock(&self) -> std::sync::MutexGuard<'_, Agent<Bridge>> {
        self.agent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Pairs with the server using a code from the Devices page, or a token.
/// Returns the device's name on the server.
#[uniffi::export]
pub fn enroll(dir: String, server: String, code: String) -> Result<String, PactError> {
    let paths = paths(&dir);
    std::fs::create_dir_all(&paths.dir).map_err(|e| PactError::Failed(e.to_string()))?;
    let (settings, name) = pact_agent::sync::enroll(&server, &code)?;
    let today = pact_core::Limits::default().day_of(chrono::Local::now().naive_local());
    let (mut state, _) = State::load(&paths.state(), today);
    state.device_name = Some(name.clone());
    state.save(&paths.state())?;
    let text = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    write_atomic(&paths.settings(), &text).map_err(|e| e.to_string())?;
    Ok(name)
}

/// Whether the app was paired with a server.
#[uniffi::export]
pub fn is_enrolled(dir: String) -> bool {
    paths(&dir).settings().exists()
}

/// The server built in at compile time, to fill in the pairing form.
#[uniffi::export]
pub fn built_in_server() -> String {
    BUILT_IN_SERVER.to_owned()
}

/// The same summary as `pact-linux status`.
#[uniffi::export]
pub fn status(dir: String) -> String {
    match public_key() {
        Ok(key) => pact_agent::status_text(&paths(&dir), &key),
        Err(error) => error.to_string(),
    }
}

/// The site in what a browser's address bar shows, such as `youtube.com`
/// for `https://m.youtube.com/watch?v=…`; `None` when it shows no site.
#[uniffi::export]
pub fn site_of(address: String) -> Option<String> {
    pact_core::site_of(&address)
}

/// The build, for the app's About line.
#[uniffi::export]
pub fn version() -> String {
    pact_agent::VERSION.to_owned()
}

/// The build number CI gave this program; 0 for local builds.
#[uniffi::export]
pub fn build_number() -> u64 {
    pact_agent::update::build()
}
