//! The agent against a real pact-server on a local port.

mod common;

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use common::{Fake, temp_dir};
use pact_agent::{Agent, Options, Paths};
use pact_core::{generate_key, signed_key::VerifyingKey};
use pact_server::auth::Role;
use pact_server::{AppState, db, router};
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery";

struct Server {
    _runtime: tokio::runtime::Runtime,
    base: String,
    public: VerifyingKey,
    http: ureq::Agent,
    cookie: String,
}

impl Server {
    fn start() -> Server {
        Server::start_with(generate_key().unwrap())
    }

    /// Another server signing with the same key, as after moving the VPS.
    fn start_with(key: pact_core::signed_key::SigningKey) -> Server {
        let public = key.verifying_key();
        let state = AppState::new(db::open_in_memory().unwrap(), key).unwrap();
        db::add_user(&state.db(), "parent", PASSWORD, Role::Approver).unwrap();
        // Devices follow the server's time zone: UTC, as the tests reckon.
        pact_server::zone::set(&state.db(), "UTC").unwrap();

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        runtime.spawn(async move { axum::serve(listener, router(state)).await });

        let http: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let response = http
            .post(format!("{base}/api/login"))
            .send_json(json!({"name": "parent", "password": PASSWORD}))
            .unwrap();
        assert_eq!(response.status(), 200);
        let cookie = response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        Server {
            _runtime: runtime,
            base,
            public,
            http,
            cookie,
        }
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let url = format!("{}{path}", self.base);
        let mut response = match (method, body) {
            ("GET", _) => self.http.get(&url).header("cookie", &self.cookie).call(),
            ("PUT", Some(body)) => self
                .http
                .put(&url)
                .header("cookie", &self.cookie)
                .send_json(body),
            ("POST", Some(body)) => self
                .http
                .post(&url)
                .header("cookie", &self.cookie)
                .send_json(body),
            ("POST", None) => self
                .http
                .post(&url)
                .header("cookie", &self.cookie)
                .send_empty(),
            _ => unreachable!(),
        }
        .unwrap();
        assert!(
            response.status().is_success(),
            "{method} {path}: {}",
            response.status()
        );
        response.body_mut().read_json().unwrap_or(Value::Null)
    }

    /// A page, without signing in.
    fn get_text(&self, path: &str) -> String {
        let mut response = self
            .http
            .get(format!("{}{path}", self.base))
            .call()
            .unwrap();
        assert!(response.status().is_success(), "GET {path}");
        response.body_mut().read_to_string().unwrap()
    }
}

fn rules(daily_minutes: u32) -> Value {
    json!({
        "night": {"windows": [], "warn_minutes": [15], "relock_seconds": 60},
        "limits": {"groups": [{"name": "Games", "apps": ["game"], "daily_minutes": daily_minutes}]}
    })
}

/// Steps the agent with the real clock until `done` holds, or fails.
fn until(agent: &mut Agent<Fake>, what: &str, mut done: impl FnMut(&mut Agent<Fake>) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done(agent) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
        agent.tick();
    }
}

#[test]
fn fetches_rules_and_reports_usage_and_events() {
    let server = Server::start();
    server.call("PUT", "/api/config", Some(rules(60)));
    let device = server.call("POST", "/api/devices", Some(json!({"name": "Test PC"})));

    let paths = Paths::new(temp_dir("sync"));
    fs::write(
        paths.settings(),
        json!({"server": server.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    let options = Options {
        sync_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths.clone(), server.public, options);

    until(&mut agent, "rules version 1", |a| a.rules_version() == 1);
    agent.platform().showing("game");
    until(&mut agent, "two seconds of play", |a| {
        a.state().ledger.used("Games") >= 2
    });

    // A newer version reaches the device without anyone touching it.
    server.call("PUT", "/api/config", Some(rules(30)));
    until(&mut agent, "rules version 2", |a| a.rules_version() == 2);
    until(&mut agent, "every event sent", |a| {
        a.state().events.is_empty()
    });

    let events = server.call("GET", "/api/events?limit=50", None);
    let messages: Vec<&str> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["message"].as_str().unwrap())
        .collect();
    assert!(
        messages.contains(&"Pact started, rules version 0"),
        "{messages:?}"
    );
    assert!(
        messages.contains(&"rules version 1 applied, from the server"),
        "{messages:?}"
    );
    assert!(
        messages.contains(&"rules version 2 applied, from the server"),
        "{messages:?}"
    );

    let today = agent.state().ledger.day;
    let usage = server.call("GET", &format!("/api/usage?from={today}&to={today}"), None);
    let games = usage
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["group"] == "Games")
        .expect("usage for Games");
    assert_eq!(games["device"], "Test PC");
    assert!(games["seconds"].as_u64().unwrap() >= 2);
    let apps = server.call("GET", &format!("/api/apps?from={today}&to={today}"), None);
    assert_eq!(apps[0]["app"], "game", "{apps}");
    assert!(apps[0]["seconds"].as_u64().unwrap() >= 2);

    let devices = server.call("GET", "/api/devices", None);
    assert_eq!(devices[0]["config_version"], 2);
    // Which build it runs, for "update available" on the dashboard.
    assert_eq!(devices[0]["program_version"], pact_agent::VERSION);
    assert_eq!(devices[0]["program_os"], std::env::consts::OS);

    // Stopping is reported straight away.
    agent.stop("test over", false);
    let events = server.call("GET", "/api/events?limit=1", None);
    assert_eq!(events[0]["message"], "Pact stopped: test over");
}

#[test]
fn limit_messages_link_to_more_time_for_the_owner() {
    let server = Server::start();
    let rules = json!({
        "night": {"windows": [], "warn_minutes": [15], "relock_seconds": 60},
        "limits": {"groups": [{
            "name": "Big games", "apps": ["game"], "daily_minutes": 0, "grace_minutes": 0
        }]}
    });
    server.call("PUT", "/api/config", Some(rules));
    let device = server.call("POST", "/api/devices", Some(json!({"name": "PC"})));
    let owner = server.call("GET", "/api/devices", None)[0]["user_id"]
        .as_i64()
        .unwrap();

    let paths = Paths::new(temp_dir("link"));
    fs::write(
        paths.settings(),
        json!({"server": server.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    let options = Options {
        sync_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths, server.public, options);
    until(&mut agent, "rules and the owner", |a| {
        a.rules_version() == 1 && a.state().owner == Some(owner)
    });
    agent.platform().showing("game");
    until(&mut agent, "the limit message", |a| {
        !a.platform().links.is_empty()
    });

    let link = &agent.platform().links[0];
    assert_eq!(link.label, "More time…");
    assert_eq!(
        link.url,
        format!("{}/?user={owner}&more=Big%20games", server.base)
    );
}

#[test]
fn a_site_over_its_limit_gets_the_limit_page_and_pacts_own_site_is_only_recorded() {
    let server = Server::start();
    // The test server's site is 127.0.0.1, listed here to show it never
    // counts toward a group.
    let rules = json!({
        "night": {"windows": [], "warn_minutes": [15], "relock_seconds": 60},
        "limits": {"groups": [{
            "name": "Video", "apps": ["music.youtube.com", "127.0.0.1"],
            "daily_minutes": 0, "grace_minutes": 0
        }]}
    });
    server.call("PUT", "/api/config", Some(rules));
    let device = server.call("POST", "/api/devices", Some(json!({"name": "Phone"})));
    let owner = server.call("GET", "/api/devices", None)[0]["user_id"]
        .as_i64()
        .unwrap();

    let paths = Paths::new(temp_dir("site"));
    fs::write(
        paths.settings(),
        json!({"server": server.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    let options = Options {
        sync_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths, server.public, options);
    until(&mut agent, "rules and the owner", |a| {
        a.rules_version() == 1 && a.state().owner == Some(owner)
    });

    agent.platform().showing("127.0.0.1");
    for _ in 0..6 {
        agent.tick();
        thread::sleep(Duration::from_millis(400));
    }
    assert!(agent.platform().closed_with.is_empty());
    assert_eq!(agent.state().ledger.used("Video"), 0);
    // Recorded on its own, for History.
    assert!(
        agent
            .state()
            .ledger
            .apps
            .get("127.0.0.1")
            .is_some_and(|&s| s > 0)
    );

    agent.platform().on_screen = None;
    agent.platform().running.clear();
    agent.platform().showing("youtube.com");
    until(&mut agent, "the site closed", |a| {
        !a.platform().closed_with.is_empty()
    });
    assert_eq!(
        agent.platform().closed_with[0],
        (
            "youtube.com".to_owned(),
            Some(format!(
                "{}/limit?group=Video&site=youtube.com&user={owner}",
                server.base
            ))
        )
    );
    let page = server.get_text(&format!("/limit?group=Video&site=youtube.com&user={owner}"));
    assert!(page.contains("<b>youtube.com</b> is closed"), "{page}");
    assert!(
        page.contains(&format!("/?user={owner}&amp;more=Video")),
        "{page}"
    );
}

#[test]
fn no_more_time_button_without_an_allowance() {
    let server = Server::start();
    server.call(
        "POST",
        "/api/users",
        Some(json!({"name": "kid", "password": PASSWORD, "role": "member"})),
    );
    let kid = server
        .call("GET", "/api/users", None)
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["name"] == "kid")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let rules = json!({
        "night": {"windows": [], "warn_minutes": [15], "relock_seconds": 60},
        "limits": {"groups": [{
            "name": "Games", "apps": ["game"], "daily_minutes": 0, "grace_minutes": 0
        }]}
    });
    server.call("PUT", &format!("/api/config?user={kid}"), Some(rules));
    let device = server.call(
        "POST",
        "/api/devices",
        Some(json!({"name": "Kid PC", "user": kid})),
    );

    let paths = Paths::new(temp_dir("no-allowance"));
    fs::write(
        paths.settings(),
        json!({"server": server.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    let options = Options {
        sync_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths, server.public, options);
    // The first report has no usage yet; once there is some, the server
    // says whether the kid can take time.
    agent.platform().showing("game");
    until(&mut agent, "the limit message and the allowance", |a| {
        !a.platform().notices.is_empty() && a.state().more_time == Some(false)
    });
    assert!(agent.platform().links.is_empty());
    assert!(agent.state().later_tonight_url().is_none());
}

#[test]
fn enrolling_while_running_takes_effect_without_a_restart() {
    let server = Server::start();
    server.call("PUT", "/api/config", Some(rules(60)));
    let device = server.call("POST", "/api/devices", Some(json!({"name": "Late PC"})));

    let paths = Paths::new(temp_dir("late-enroll"));
    let options = Options {
        sync_every: Duration::from_millis(200),
        settings_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths.clone(), server.public, options);
    agent.tick();
    assert_eq!(agent.rules_version(), 0);

    fs::write(
        paths.settings(),
        json!({"server": server.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    until(&mut agent, "rules from the new server", |a| {
        a.rules_version() == 1
    });
    until(&mut agent, "the device's name", |a| {
        a.state().device_name.as_deref() == Some("Late PC")
    });
    let log = fs::read_to_string(paths.log()).unwrap();
    assert!(log.contains("reporting to the new server"), "{log}");
}

#[test]
fn enrolling_with_a_pairing_code() {
    let server = Server::start();
    let device = server.call("POST", "/api/devices", Some(json!({"name": "Paired PC"})));
    let code = device["code"].as_str().unwrap().to_lowercase();

    let (settings, name) = pact_agent::sync::enroll(&format!("{}/", server.base), &code).unwrap();
    assert_eq!(name, "Paired PC");
    assert_eq!(settings.server, server.base);
    assert_ne!(settings.token, device["token"].as_str().unwrap());
    let again = pact_agent::sync::enroll(&server.base, &code).unwrap_err();
    assert!(again.contains("unknown or expired code"), "{again}");

    // A token still works too.
    let other = server.call("POST", "/api/devices", Some(json!({"name": "Token PC"})));
    let (_, name) =
        pact_agent::sync::enroll(&server.base, other["token"].as_str().unwrap()).unwrap();
    assert_eq!(name, "Token PC");
}

#[test]
fn moving_to_another_server_takes_its_rules_even_if_numbered_lower() {
    let key = generate_key().unwrap();
    let old = Server::start_with(key.clone());
    for minutes in [10, 20, 30] {
        old.call("PUT", "/api/config", Some(rules(minutes)));
    }
    let device = old.call("POST", "/api/devices", Some(json!({"name": "PC"})));
    let paths = Paths::new(temp_dir("move"));
    fs::write(
        paths.settings(),
        json!({"server": old.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    let options = || Options {
        sync_every: Duration::from_millis(200),
        settings_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths.clone(), old.public, options());
    until(&mut agent, "version 3 from the old server", |a| {
        a.rules_version() == 3
    });

    let new = Server::start_with(key);
    new.call("PUT", "/api/config", Some(rules(90)));
    let device = new.call("POST", "/api/devices", Some(json!({"name": "PC"})));
    fs::write(
        paths.settings(),
        json!({"server": new.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    until(&mut agent, "version 1 from the new server", |a| {
        a.rules_version() == 1
    });

    // From then on, only newer ones, as usual; also after a restart.
    agent.stop("test", true);
    let mut agent = Agent::start(Fake::default(), paths.clone(), new.public, options());
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(50));
        agent.tick();
    }
    assert_eq!(agent.rules_version(), 1);
    let log = fs::read_to_string(paths.log()).unwrap();
    assert!(log.contains("give way to this server's"), "{log}");
    assert_eq!(log.matches("give way").count(), 1, "{log}");
}

#[test]
fn a_revoked_device_keeps_its_events_for_later() {
    let server = Server::start();
    server.call("PUT", "/api/config", Some(rules(60)));
    let device = server.call("POST", "/api/devices", Some(json!({"name": "Old PC"})));
    let id = device["id"].as_i64().unwrap();
    server.call("POST", &format!("/api/devices/{id}/revoke"), None);

    let paths = Paths::new(temp_dir("revoked"));
    fs::write(
        paths.settings(),
        json!({"server": server.base, "token": device["token"]}).to_string(),
    )
    .unwrap();
    let options = Options {
        sync_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths.clone(), server.public, options);
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(50));
        agent.tick();
    }
    assert_eq!(agent.rules_version(), 0);
    assert!(!agent.state().events.is_empty());
    let log = fs::read_to_string(paths.log()).unwrap();
    assert!(log.contains("was the device revoked?"), "{log}");
}

#[test]
fn budgets_are_shared_and_night_windows_can_be_per_device() {
    let server = Server::start();
    // Night for the laptop only, from a minute ago for an hour.
    let now = chrono::Utc::now();
    let start = (now - chrono::TimeDelta::minutes(1))
        .format("%H:%M")
        .to_string();
    let end = (now + chrono::TimeDelta::minutes(60))
        .format("%H:%M")
        .to_string();
    let mut rules = rules(2);
    rules["night"] = json!({
        "windows": [{
            "days": ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
            "start": start, "end": end, "devices": ["Laptop"]
        }],
        "warn_minutes": [15], "relock_seconds": 10
    });
    server.call("PUT", "/api/config", Some(rules));

    let mut agents = Vec::new();
    for name in ["PC", "Laptop"] {
        let device = server.call("POST", "/api/devices", Some(json!({"name": name})));
        let paths = Paths::new(temp_dir(name));
        fs::write(
            paths.settings(),
            json!({"server": server.base, "token": device["token"]}).to_string(),
        )
        .unwrap();
        let options = Options {
            sync_every: Duration::from_millis(200),
            ..Options::default()
        };
        agents.push(Agent::start(Fake::default(), paths, server.public, options));
    }
    let [pc, laptop] = &mut agents[..] else {
        unreachable!()
    };

    // Someone played 110 of the 120 seconds on a phone.
    let phone = server.call("POST", "/api/devices", Some(json!({"name": "Phone"})));
    let day = pact_core::Limits::default().day_of(now.naive_utc());
    let mut response = server
        .http
        .post(format!("{}/api/device/report", server.base))
        .header(
            "authorization",
            format!("Bearer {}", phone["token"].as_str().unwrap()),
        )
        .send_json(json!({
            "device_time": now.timestamp(),
            "usage": [{"day": day, "seconds": {"Games": 110}}]
        }))
        .unwrap();
    assert_eq!(
        response.status(),
        200,
        "{}",
        response.body_mut().read_to_string().unwrap()
    );

    until(pc, "the PC's name", |a| {
        a.state().device_name.as_deref() == Some("PC")
    });
    until(laptop, "the laptop's name", |a| {
        a.state().device_name.as_deref() == Some("Laptop")
    });

    // The laptop is in its night window; the PC isn't.
    let pc_locks = pc.platform().locks;
    laptop.platform().showing("game");
    pc.platform().showing("game");
    let started = Instant::now();
    until(pc, "the PC to close the game", |a| {
        laptop.tick();
        !a.platform().terminated.is_empty()
    });
    // About 10 seconds of the PC's own time were left.
    assert!(started.elapsed() < Duration::from_secs(14));
    assert!(
        pc.state().ledger.own("Games") <= 14,
        "{}",
        pc.state().ledger.own("Games")
    );
    assert_eq!(pc.platform().locks, pc_locks, "no night window for the PC");
    assert!(
        laptop.platform().locks >= 1,
        "the laptop is in its night window"
    );
    assert_eq!(laptop.state().ledger.own("Games"), 0, "nights don't count");
}

#[test]
fn coming_back_to_a_day_already_reported_carries_on_from_its_count() {
    let server = Server::start();
    server.call("PUT", "/api/config", Some(rules(60)));
    let device = server.call("POST", "/api/devices", Some(json!({"name": "PC"})));
    let token = device["token"].as_str().unwrap().to_owned();
    // This PC already reported 40 minutes today, then lost count, as after
    // its clock was set to another day and back.
    let day = pact_core::Limits::default().day_of(chrono::Utc::now().naive_utc());
    let response = server
        .http
        .post(format!("{}/api/device/report", server.base))
        .header("authorization", format!("Bearer {token}"))
        .send_json(json!({
            "device_time": chrono::Utc::now().timestamp(),
            "usage": [{"day": day, "seconds": {"Games": 2400}, "apps": {"game": 2400}}]
        }))
        .unwrap();
    assert_eq!(response.status(), 200);

    let paths = Paths::new(temp_dir("comeback"));
    fs::write(
        paths.settings(),
        json!({"server": server.base, "token": token}).to_string(),
    )
    .unwrap();
    let options = Options {
        sync_every: Duration::from_millis(200),
        ..Options::default()
    };
    let mut agent = Agent::start(Fake::default(), paths, server.public, options);
    until(&mut agent, "the server's count", |a| {
        a.state().ledger.seconds.get("Games").copied().unwrap_or(0) >= 2400
    });
    assert!(agent.state().ledger.apps["game"] >= 2400);
    // Not counted twice: the next reports keep the server at 40 minutes.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(50));
        agent.tick();
    }
    let usage = server.call("GET", &format!("/api/usage?from={day}&to={day}"), None);
    let games: u64 = usage
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["group"] == "Games")
        .map(|row| row["seconds"].as_u64().unwrap())
        .sum();
    assert!((2400..2460).contains(&games), "{games}");
}
