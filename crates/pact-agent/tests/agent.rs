//! The agent's loop with a fake platform and a made-up clock.

mod common;

use std::fs;
use std::time::{Duration, Instant};

use chrono::{NaiveDateTime, TimeDelta};
use common::{Fake, at, rules, signed, temp_dir};
use pact_agent::{Agent, Options, Paths};
use pact_core::generate_key;
use pact_core::signed_key::SigningKey;
use serde_json::json;

/// Drives an agent second by second from a starting time.
struct Run {
    agent: Agent<Fake>,
    paths: Paths,
    now: NaiveDateTime,
    instant: Instant,
}

impl Run {
    fn new(name: &str, key: &SigningKey, config: Option<String>, start: NaiveDateTime) -> Run {
        let paths = Paths::new(temp_dir(name));
        if let Some(text) = config {
            fs::write(paths.active_config(), text).unwrap();
        }
        Run::resume(paths, key, start)
    }

    fn resume(paths: Paths, key: &SigningKey, start: NaiveDateTime) -> Run {
        let agent = Agent::start(
            Fake::default(),
            paths.clone(),
            key.verifying_key(),
            Options::default(),
        );
        Run {
            agent,
            paths,
            now: start,
            instant: Instant::now(),
        }
    }

    fn seconds(&mut self, count: u64) {
        for _ in 0..count {
            self.now += TimeDelta::seconds(1);
            self.instant += Duration::from_secs(1);
            let unix = self.now.and_utc().timestamp();
            self.agent
                .step(self.now, unix, Duration::from_secs(1), self.instant);
        }
    }

    fn minutes(&mut self, count: u64) {
        self.seconds(count * 60);
    }

    fn fake(&mut self) -> &mut Fake {
        self.agent.platform()
    }

    fn used(&self, group: &str) -> u64 {
        self.agent.state().ledger.used(group)
    }

    fn events(&self) -> Vec<String> {
        self.agent
            .state()
            .events
            .iter()
            .map(|e| e.message.clone())
            .collect()
    }
}

fn games(daily_minutes: u32, grace_minutes: u32) -> serde_json::Value {
    json!({
        "night": {"windows": [], "warn_minutes": [15, 5, 1], "relock_seconds": 60},
        "limits": {"groups": [{
            "name": "Games", "apps": ["game.exe", "game"], "daily_minutes": daily_minutes,
            "warn_minutes": [5, 1], "grace_minutes": grace_minutes
        }]}
    })
}

#[test]
fn counts_warns_and_closes_at_the_limit() {
    let key = generate_key().unwrap();
    let config = signed(&key, rules(games(10, 0)), 1);
    let mut run = Run::new("limit", &key, Some(config), at(5, 14, 0));
    assert_eq!(run.agent.rules_version(), 1);

    run.fake().showing("Game.EXE");
    run.minutes(5);
    assert_eq!(run.used("Games"), 300);
    assert_eq!(run.fake().notices, ["Games: 5 minutes left today."]);

    run.minutes(4);
    assert_eq!(run.fake().notices.len(), 2);
    assert_eq!(run.fake().notices[1], "Games: 1 minute left today.");
    assert!(run.fake().terminated.is_empty());

    run.minutes(1);
    assert_eq!(run.fake().terminated, ["Game.EXE"]);
    let notices = &run.fake().notices;
    assert!(
        notices.contains(&"Games: today's limit is reached. The apps will close now.".to_owned())
    );
    assert!(
        notices.contains(&"Games: today's limit is used up, so its apps were closed.".to_owned())
    );

    // Opening it again closes it again, without counting more time.
    run.fake().showing("game");
    run.seconds(2);
    assert_eq!(run.fake().terminated, ["Game.EXE", "game"]);
    // A relaunched app counts the second or two before it's closed.
    assert!((600..=602).contains(&run.used("Games")));
    assert!(
        run.events()
            .iter()
            .any(|e| e.contains("its apps were closed"))
    );
}

#[test]
fn grace_minutes_delay_closing() {
    let key = generate_key().unwrap();
    let mut run = Run::new(
        "grace",
        &key,
        Some(signed(&key, rules(games(2, 3)), 1)),
        at(5, 14, 0),
    );
    run.fake().showing("game.exe");
    run.minutes(2);
    assert!(
        run.fake()
            .notices
            .iter()
            .any(|n| n.contains("You have 3 more minutes"))
    );
    run.minutes(2);
    assert!(run.fake().terminated.is_empty());
    run.minutes(1);
    assert_eq!(run.fake().terminated, ["game.exe"]);
}

#[test]
fn idle_time_and_other_apps_dont_count() {
    let key = generate_key().unwrap();
    let mut run = Run::new(
        "idle",
        &key,
        Some(signed(&key, rules(games(60, 0)), 1)),
        at(5, 14, 0),
    );
    run.fake().showing("editor");
    run.minutes(2);
    assert_eq!(run.used("Games"), 0);

    run.fake().showing("game");
    run.fake().idle_seconds = 5 * 60;
    run.minutes(2);
    assert_eq!(run.used("Games"), 0);

    run.fake().idle_seconds = 0;
    run.minutes(2);
    assert_eq!(run.used("Games"), 120);
}

#[test]
fn programs_playing_sound_count_behind_other_windows_and_when_idle() {
    let key = generate_key().unwrap();
    let mut run = Run::new(
        "playing",
        &key,
        Some(signed(&key, rules(games(60, 0)), 1)),
        at(5, 14, 0),
    );
    // The game plays behind the editor, with nobody touching anything.
    run.fake().showing("editor");
    run.fake().playing = vec!["game".into()];
    run.fake().idle_seconds = 10 * 60;
    run.minutes(2);
    assert_eq!(run.used("Games"), 120);

    // Sound from a program in no group doesn't count anywhere.
    run.fake().playing = vec!["music-player".into()];
    run.fake().idle_seconds = 0;
    run.minutes(2);
    assert_eq!(run.used("Games"), 120);

    // One game in front and another playing: the group counts once, and so
    // do its programs, which the day is recounted from when rules change.
    run.fake().showing("game");
    run.fake().playing = vec!["game.exe".into(), "game".into()];
    run.minutes(2);
    assert_eq!(run.used("Games"), 240);
    let apps = run.agent.state().ledger.apps.clone();
    let games: u64 = ["game", "game.exe"]
        .iter()
        .filter_map(|name| apps.get(*name))
        .sum();
    assert_eq!(games, 240, "{apps:?}");
}

#[test]
fn night_locks_repeatedly_warns_before_and_pauses_counting() {
    let key = generate_key().unwrap();
    let mut night = games(60, 0);
    night["night"]["windows"] = json!([{
        "days": ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"], "start": "22:00", "end": "06:00"
    }]);
    night["limits"]["groups"][0]["counting"] = json!("running");
    let mut run = Run::new(
        "night",
        &key,
        Some(signed(&key, rules(night), 1)),
        at(5, 21, 44),
    );
    run.fake().showing("game");

    run.minutes(1);
    assert_eq!(
        run.fake().notices,
        ["Night mode starts in 15 minutes, at 22:00. The screen will lock then."]
    );
    run.minutes(15);
    assert_eq!(run.fake().notices.len(), 3);
    let counted = run.used("Games");
    assert_eq!(run.fake().locks, 1);

    // Locks again every 60 seconds; the running game doesn't count.
    run.minutes(3);
    assert_eq!(run.fake().locks, 4);
    assert_eq!(run.used("Games"), counted);
    assert_eq!(
        run.events()
            .iter()
            .filter(|e| *e == "night mode: screen locked")
            .count(),
        1
    );
}

#[test]
fn without_enforcing_night_it_still_reports_it_and_pauses_counting() {
    // As on Windows, where the helpers warn and lock.
    let key = generate_key().unwrap();
    let mut night = games(60, 0);
    night["night"]["windows"] = json!([{
        "days": ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"], "start": "22:00", "end": "06:00"
    }]);
    let paths = Paths::new(temp_dir("night-elsewhere"));
    fs::write(paths.active_config(), signed(&key, rules(night), 1)).unwrap();
    let options = Options {
        enforce_night: false,
        ..Options::default()
    };
    let agent = Agent::start(Fake::default(), paths.clone(), key.verifying_key(), options);
    let mut run = Run {
        agent,
        paths,
        now: at(5, 21, 58),
        instant: Instant::now(),
    };
    run.fake().showing("game.exe");
    run.minutes(4);
    assert_eq!(run.fake().locks, 0);
    assert!(run.fake().notices.is_empty());
    // Counted up to 21:59:59, then paused.
    assert_eq!(run.used("Games"), 2 * 60 - 1);
    let nights = run
        .events()
        .iter()
        .filter(|e| *e == "night mode: screen locked")
        .count();
    assert_eq!(nights, 1);
}

#[test]
fn restarts_continue_the_day_and_report_the_gap() {
    let key = generate_key().unwrap();
    let start = at(5, 14, 0);
    let mut run = Run::new(
        "restart",
        &key,
        Some(signed(&key, rules(games(60, 0)), 1)),
        start,
    );
    run.fake().showing("game");
    run.minutes(1);
    run.agent.stop("test", false);
    let paths = run.paths.clone();

    // The state was saved with today's real clock, which is what the agent
    // compares against when it starts. Pretend it was saved an hour ago.
    let state_path = paths.state();
    let mut state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    // The budget day the agent will see, which starts at 04:00.
    let real_day = pact_core::Limits::default().day_of(chrono::Local::now().naive_local());
    state["ledger"]["day"] = json!(real_day);
    state["alive_at"] = json!(chrono::Utc::now().timestamp() - 3600);
    fs::write(&state_path, state.to_string()).unwrap();

    let run = Run::resume(paths, &key, start);
    assert_eq!(run.used("Games"), 60);
    let events = run.events();
    assert!(
        events.iter().any(|e| e == "Pact stopped: test"),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("Pact wasn't running from")),
        "{events:?}"
    );
    assert_eq!(events.last().unwrap(), "Pact started, rules version 1");
}

#[test]
fn a_new_day_queues_the_finished_one() {
    let key = generate_key().unwrap();
    let mut run = Run::new(
        "rollover",
        &key,
        Some(signed(&key, rules(games(60, 0)), 1)),
        at(5, 3, 57),
    );
    run.fake().showing("game");
    // The budget day starts at 04:00 by default.
    run.minutes(2);
    assert_eq!(run.agent.state().ledger.day, at(4, 0, 0).date());
    run.minutes(2);
    let state = run.agent.state();
    assert_eq!(state.ledger.day, at(5, 0, 0).date());
    assert_eq!(state.ledger.used("Games"), 61);
    let finished = state
        .unsent_days
        .iter()
        .find(|d| d.day == at(4, 0, 0).date())
        .unwrap();
    assert_eq!(finished.used("Games"), 179);
}

#[test]
fn takes_newer_signed_files_and_restores_the_rules_file() {
    let key = generate_key().unwrap();
    let mut run = Run::new(
        "files",
        &key,
        Some(signed(&key, rules(games(60, 0)), 2)),
        at(5, 14, 0),
    );

    fs::write(
        run.paths.incoming_config(),
        signed(&key, rules(games(30, 0)), 1),
    )
    .unwrap();
    run.seconds(1);
    assert_eq!(run.agent.rules_version(), 2);
    assert!(!run.paths.incoming_config().exists());

    let stranger = generate_key().unwrap();
    fs::write(
        run.paths.incoming_config(),
        signed(&stranger, rules(games(600, 0)), 9),
    )
    .unwrap();
    run.seconds(1);
    assert_eq!(run.agent.rules_version(), 2);
    assert!(
        run.events()
            .iter()
            .any(|e| e.starts_with("rejected rules from a file"))
    );

    fs::write(
        run.paths.incoming_config(),
        signed(&key, rules(games(30, 0)), 3),
    )
    .unwrap();
    run.seconds(1);
    assert_eq!(run.agent.rules_version(), 3);

    fs::write(run.paths.active_config(), "{}").unwrap();
    run.seconds(1);
    let restored = fs::read_to_string(run.paths.active_config()).unwrap();
    let config = pact_core::verify_config(&key.verifying_key(), &restored).unwrap();
    assert_eq!(config.version, 3);
    assert!(run.events().iter().any(|e| e.contains("restored it")));
}

#[test]
fn time_per_program_covers_what_is_in_use_and_running_groups() {
    let key = generate_key().unwrap();
    let mut config = games(60, 0);
    config["limits"]["groups"].as_array_mut().unwrap().push(
        json!({"name": "Music", "apps": ["player"], "daily_minutes": 600, "counting": "running"}),
    );
    let mut run = Run::new(
        "programs",
        &key,
        Some(signed(&key, rules(config), 1)),
        at(5, 14, 0),
    );
    run.fake().showing("editor");
    run.fake().showing("player");
    run.fake().running.push(pact_agent::Process {
        pid: 9,
        exe: "updater".into(),
    });
    run.fake().on_screen = Some("editor".into());
    run.seconds(30);

    // Idle: nothing in use, but the running group still counts.
    run.fake().idle_seconds = 10 * 60;
    run.seconds(20);

    let apps = &run.agent.state().ledger.apps;
    assert_eq!(apps.get("editor"), Some(&30));
    assert_eq!(apps.get("player"), Some(&50));
    assert_eq!(
        apps.get("updater"),
        None,
        "background programs aren't recorded"
    );
}

#[test]
fn programs_in_no_group_share_one_budget_and_the_one_in_front_closes() {
    let key = generate_key().unwrap();
    let mut rules_json = games(60, 0);
    rules_json["limits"]["others"] = json!({
        "daily_minutes": 2, "warn_minutes": [1], "allowed": ["terminal"]
    });
    let config = signed(&key, rules(rules_json), 1);
    let mut run = Run::new("others", &key, Some(config), at(5, 14, 0));

    // A group's app and an allowed one don't count as other programs, and
    // neither does what Windows needs.
    run.fake().showing("game.exe");
    run.minutes(1);
    run.fake().showing("Terminal");
    run.minutes(1);
    run.fake().showing("explorer.exe");
    run.minutes(1);
    assert_eq!(run.used("Other programs"), 0);
    assert_eq!(run.used("Games"), 60);

    run.fake().showing("browser");
    run.minutes(1);
    run.fake().showing("editor");
    run.seconds(30);
    assert_eq!(run.used("Other programs"), 90);
    assert!(
        run.fake()
            .notices
            .contains(&"Other programs: 1 minute left today.".to_owned())
    );
    run.seconds(30);
    assert_eq!(run.fake().terminated, ["editor"]);
    // The allowed one stays usable.
    run.fake().showing("terminal");
    run.minutes(1);
    assert_eq!(run.fake().terminated, ["editor"]);
    run.fake().showing("browser");
    run.seconds(1);
    assert_eq!(run.fake().terminated, ["editor", "browser"]);
}

#[test]
fn a_day_rule_sets_the_limit_on_its_days() {
    // 10 minutes on weekdays, 3 on Saturdays. 2026-12-12 is a Saturday.
    let mut config = games(10, 0);
    config["limits"]["groups"][0]["by_days"] = json!([{"days": ["Sat"], "daily_minutes": 3}]);
    let key = generate_key().unwrap();
    let signed_config = signed(&key, rules(config), 1);
    let mut run = Run::new("day-rule", &key, Some(signed_config), at(12, 14, 0));
    run.fake().showing("game");
    run.minutes(3);
    assert_eq!(run.fake().terminated, ["game"]);

    // On a Monday, the usual 10 minutes.
    let signed_config = signed(&key, rules(config_for_monday()), 1);
    let mut run = Run::new("day-rule-monday", &key, Some(signed_config), at(14, 14, 0));
    run.fake().showing("game");
    run.minutes(3);
    assert!(run.fake().terminated.is_empty());
}

fn config_for_monday() -> serde_json::Value {
    let mut config = games(10, 0);
    config["limits"]["groups"][0]["by_days"] = json!([{"days": ["Sat"], "daily_minutes": 3}]);
    config
}
