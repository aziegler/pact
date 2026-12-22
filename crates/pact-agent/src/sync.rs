//! Talking to the server: fetching newer signed rules and reporting usage and
//! events. Runs on its own thread, so a slow network never delays enforcement.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use chrono::NaiveDate;
use pact_core::EventKind;
use serde::{Deserialize, Serialize};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Which server to use, and this device's token. Kept in `agent.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub server: String,
    pub token: String,
}

/// The body of `POST /api/device/report`.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub device_time: i64,
    pub usage: Vec<DayUsage>,
    pub events: Vec<ReportEvent>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DayUsage {
    pub day: NaiveDate,
    pub seconds: BTreeMap<String, u64>,
    pub apps: BTreeMap<String, u64>,
    /// Recounted under new rules that day: totals may have gone down.
    /// Left out when zero, for servers from before it existed.
    #[serde(skip_serializing_if = "is_zero")]
    pub recounts: u32,
    /// Where groups used in sessions are, so other devices follow.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub sessions: BTreeMap<String, pact_core::Session>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Serialize)]
pub struct ReportEvent {
    pub at: i64,
    #[serde(skip_serializing_if = "EventKind::is_info")]
    pub kind: EventKind,
    pub message: String,
}

/// The server's answer to a report.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Answer {
    /// This device's name, for night windows that name devices.
    #[serde(default)]
    pub device: Option<String>,
    /// The person this device belongs to, for links to their dashboard.
    #[serde(default)]
    pub owner: Option<i64>,
    /// What the other devices used, for shared budgets.
    #[serde(default)]
    pub others: Option<Others>,
    /// Extra time granted for the same day, per group.
    #[serde(default)]
    pub extra: Option<Others>,
    /// Time taken away for the same day, per group.
    #[serde(default)]
    pub less: Option<Others>,
    /// Whether the owner can take more time themselves today.
    #[serde(default)]
    pub more_time: Option<bool>,
    /// Whether this device may update itself; it may unless told otherwise.
    #[serde(default)]
    pub updates: Option<bool>,
    /// The server's clock when it answered, in Unix seconds.
    #[serde(default)]
    pub server_time: Option<i64>,
    /// The household's time zone, used instead of the device's.
    #[serde(default)]
    pub time_zone: Option<crate::clock::Zone>,
    /// What the server holds for this device on its latest day.
    #[serde(default)]
    pub own: Option<Own>,
    /// Sessions the other devices know of, for groups used in sessions.
    #[serde(default)]
    pub sessions: Option<SharedSessions>,
    /// Websites the owner sorted into groups themselves.
    #[serde(default)]
    pub sites: Option<BTreeMap<String, String>>,
    /// More time the owner took themselves, with when.
    #[serde(default)]
    pub taken: Option<TakenToday>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SharedSessions {
    pub day: NaiveDate,
    pub groups: BTreeMap<String, pact_core::Session>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Own {
    pub day: NaiveDate,
    pub seconds: BTreeMap<String, u64>,
    #[serde(default)]
    pub apps: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Others {
    pub day: NaiveDate,
    pub seconds: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TakenToday {
    pub day: NaiveDate,
    pub grants: Vec<pact_core::Taken>,
}

/// One round with the server.
pub struct Job {
    pub have: u64,
    pub report: Report,
    /// What to forget once the server confirms: finished days by date, and
    /// events up to this sequence number.
    pub days: Vec<NaiveDate>,
    pub last_event: Option<u64>,
    pub dropped: usize,
}

pub struct Done {
    /// A newer signed config, as text, if the server had one.
    pub config: Result<Option<String>, String>,
    pub report: Result<Answer, String>,
    pub days: Vec<NaiveDate>,
    pub last_event: Option<u64>,
    pub dropped: usize,
    /// The counter since the device started, when the answer came.
    pub answered_at: Option<std::time::Duration>,
}

#[derive(Clone)]
pub struct Server {
    http: ureq::Agent,
    base: String,
    token: String,
}

/// The server's address without a trailing slash. Refuses plain HTTP except
/// to this machine, so tokens aren't sent in the clear.
pub fn server_address(typed: &str) -> Result<String, String> {
    let base = typed.trim().trim_end_matches('/').to_owned();
    let local = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|prefix| {
            base.strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        });
    if !base.starts_with("https://") && !local {
        return Err(format!(
            "the server address must start with https:// (got {base})"
        ));
    }
    Ok(base)
}

/// Joins a server with a pairing code from the dashboard, or a device token.
/// Returns the settings to save and this device's name there.
pub fn enroll(server: &str, code_or_token: &str) -> Result<(Settings, String), String> {
    let base = server_address(server)?;
    let token = match pact_core::pairing::normalize(code_or_token) {
        Some(code) => pair(&base, &code)?,
        None => code_or_token.trim().to_owned(),
    };
    let settings = Settings {
        server: base,
        token,
    };
    let answer = Server::new(&settings, TIMEOUT)?.hello(chrono::Utc::now().timestamp())?;
    let name = answer
        .device
        .ok_or("the server didn't give this device's name")?;
    Ok((settings, name))
}

/// Trades a pairing code for a device token.
fn pair(base: &str, code: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Paired {
        token: String,
    }
    let mut response = http_agent(TIMEOUT)
        .post(format!("{base}/api/device/pair"))
        .send_json(serde_json::json!({ "code": code }))
        .map_err(|e| format!("could not reach the server: {e}"))?;
    match response.status().as_u16() {
        200 => response
            .body_mut()
            .read_json::<Paired>()
            .map(|p| p.token)
            .map_err(|e| format!("unexpected answer from the server: {e}")),
        status => Err(refusal(status, &mut response)),
    }
}

impl Server {
    /// Refuses plain HTTP except to this machine, so the token isn't sent in
    /// the clear.
    pub fn new(settings: &Settings, timeout: Duration) -> Result<Self, String> {
        let base = server_address(&settings.server)?;
        if settings.token.trim().is_empty() {
            return Err("the device token is empty".into());
        }
        Ok(Server {
            http: http_agent(timeout),
            base,
            token: settings.token.trim().to_owned(),
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// For the last report when stopping, which mustn't hold things up.
    pub fn shorten(&mut self, timeout: Duration) {
        self.http = http_agent(timeout);
    }

    fn authorization(&self) -> String {
        format!("Bearer {}", self.token)
    }

    /// A newer signed config than `have`, if there is one.
    pub fn fetch_config(&self, have: u64) -> Result<Option<String>, String> {
        let url = format!("{}/api/device/config?have={have}", self.base);
        let mut response = self
            .http
            .get(&url)
            .header("Authorization", self.authorization())
            .call()
            .map_err(|e| format!("could not reach the server: {e}"))?;
        match response.status().as_u16() {
            200 => response
                .body_mut()
                .read_to_string()
                .map(Some)
                .map_err(|e| format!("could not read the rules: {e}")),
            204 => Ok(None),
            status => Err(refusal(status, &mut response)),
        }
    }

    pub fn report(&self, report: &Report) -> Result<Answer, String> {
        let url = format!("{}/api/device/report", self.base);
        let mut response = self
            .http
            .post(&url)
            .header("Authorization", self.authorization())
            .send_json(report)
            .map_err(|e| format!("could not reach the server: {e}"))?;
        match response.status().as_u16() {
            // An older server answers with less; that's fine.
            200..=299 => Ok(response.body_mut().read_json().unwrap_or_default()),
            status => Err(refusal(status, &mut response)),
        }
    }

    /// An empty report, to check the token and learn this device's name.
    pub fn hello(&self, device_time: i64) -> Result<Answer, String> {
        self.report(&Report {
            device_time,
            usage: Vec::new(),
            events: Vec::new(),
        })
    }

    pub fn run(&self, job: Job) -> Done {
        let config = self.fetch_config(job.have);
        let report = self.report(&job.report);
        Done {
            config,
            report,
            answered_at: crate::clock::since_boot(),
            days: job.days,
            last_event: job.last_event,
            dropped: job.dropped,
        }
    }
}

pub(crate) fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        // Tells the server which build this is, for "update available". A
        // header rather than a field: older servers refuse unknown fields.
        .user_agent(format!(
            "pact-agent/{} ({})",
            crate::VERSION,
            std::env::consts::OS
        ))
        .build()
        .into()
}

fn refusal(status: u16, response: &mut ureq::http::Response<ureq::Body>) -> String {
    #[derive(Deserialize)]
    struct Error {
        error: String,
    }
    if status == 401 {
        return "the server refused this device's token: was the device revoked?".into();
    }
    let detail = response
        .body_mut()
        .read_json::<Error>()
        .map(|e| e.error)
        .unwrap_or_default();
    format!("the server answered {status} {detail}")
        .trim_end()
        .to_owned()
}

/// The sync thread, seen from the agent.
pub struct Worker {
    jobs: SyncSender<Job>,
    done: Receiver<Done>,
    busy: bool,
}

impl Worker {
    pub fn spawn(server: Server) -> Self {
        let (jobs, job_receiver) = mpsc::sync_channel::<Job>(1);
        let (done_sender, done) = mpsc::channel();
        thread::spawn(move || {
            for job in job_receiver {
                if done_sender.send(server.run(job)).is_err() {
                    break;
                }
            }
        });
        Worker {
            jobs,
            done,
            busy: false,
        }
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn send(&mut self, job: Job) {
        match self.jobs.try_send(job) {
            Ok(()) => self.busy = true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }

    pub fn poll(&mut self) -> Option<Done> {
        let done = self.done.try_recv().ok()?;
        self.busy = false;
        Some(done)
    }

    /// Waits up to `timeout` for a round under way to finish.
    pub fn wait(&mut self, timeout: Duration) -> Option<Done> {
        if !self.busy {
            return None;
        }
        let done = self.done.recv_timeout(timeout).ok()?;
        self.busy = false;
        Some(done)
    }
}

pub const DEFAULT_TIMEOUT: Duration = TIMEOUT;

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(server: &str) -> Settings {
        Settings {
            server: server.into(),
            token: "t".into(),
        }
    }

    #[test]
    fn only_https_or_this_machine() {
        for ok in [
            "https://pact.example.org",
            "https://pact.example.org/",
            "http://127.0.0.1:8080",
            "http://localhost:8080/",
            "http://localhost",
        ] {
            assert!(Server::new(&settings(ok), TIMEOUT).is_ok(), "{ok}");
        }
        for bad in [
            "http://pact.example.org",
            "http://localhost.example.org",
            "http://127.0.0.1.example.org",
            "ftp://x",
            "",
        ] {
            assert!(Server::new(&settings(bad), TIMEOUT).is_err(), "{bad}");
        }
    }

    #[test]
    fn report_matches_what_the_server_expects() {
        let report = Report {
            device_time: 5,
            usage: vec![DayUsage {
                day: NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(),
                seconds: BTreeMap::from([("Games".to_owned(), 60)]),
                apps: BTreeMap::from([("game".to_owned(), 60)]),
                recounts: 0,
                sessions: BTreeMap::new(),
            }],
            events: vec![
                ReportEvent {
                    at: 4,
                    kind: EventKind::Info,
                    message: "hi".into(),
                },
                ReportEvent {
                    at: 5,
                    kind: EventKind::Problem,
                    message: "oops".into(),
                },
            ],
        };
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::json!({
                "device_time": 5,
                "usage": [{"day": "2026-12-04", "seconds": {"Games": 60}, "apps": {"game": 60}}],
                "events": [
                    {"at": 4, "message": "hi"},
                    {"at": 5, "kind": "problem", "message": "oops"},
                ],
            })
        );
    }
}
