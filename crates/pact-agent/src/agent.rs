//! The agent's loop: takes new rules, counts time, warns, closes apps over
//! budget, locks at night, and keeps the server informed.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDateTime, Offset, Utc};
use pact_core::signed_key::VerifyingKey;
use pact_core::{Counting, EventKind, Limits, NIGHT_DELAY, Notice, OTHERS_GROUP};

/// How far the device's clock can be from the server's without a word.
const CLOCK_NOTICED: i64 = 120;
/// A night moved this many minutes later is skipped: the most "more time"
/// one grant can give.
const NIGHT_SKIPPED: u32 = 12 * 60;

use crate::clock::Clock;
use crate::files::{Paths, log_to};
use crate::night::{Night, NightStep};
use crate::platform::{Link, Platform, Process};
use crate::state::State;
use crate::store::{ConfigStore, Offer};
use crate::sync::{self, DayUsage, Job, Report, ReportEvent, Server, Settings, Worker};
use crate::update::{Update, Updater};

/// A longer gap between ticks means the device slept or the agent stalled,
/// and that time isn't counted.
const MAX_GAP: Duration = Duration::from_secs(10);
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// How often to say a group's apps were closed, at most.
const CLOSE_NOTICE_EVERY: Duration = Duration::from_secs(60);
/// Not running for longer than this is reported when the agent starts again.
const REPORTED_GAP: i64 = 3 * 60;
/// How long stopping waits for the server to take the last report.
const FINAL_REPORT_TIMEOUT: Duration = Duration::from_secs(4);

pub struct Options {
    /// Off on Windows, where a helper in each session warns and locks.
    pub enforce_night: bool,
    pub sync_every: Duration,
    /// How often `agent.json` is read again, so enrolling takes effect
    /// without a restart.
    pub settings_every: Duration,
    /// Also print log lines, when running in a terminal.
    pub echo: bool,
    /// The files under the server's `/downloads/` that make up this
    /// platform's programs. None: it doesn't update itself.
    pub update_files: Vec<&'static str>,
    /// The key release lists must be signed with; the built-in one by default.
    pub release_key: Option<VerifyingKey>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            enforce_night: true,
            sync_every: Duration::from_secs(60),
            settings_every: Duration::from_secs(10),
            echo: false,
            update_files: Vec::new(),
            release_key: crate::update::release_key(),
        }
    }
}

pub struct Agent<P: Platform> {
    platform: P,
    paths: Paths,
    options: Options,
    store: ConfigStore,
    state: State,
    night: Night,
    server: Option<Server>,
    worker: Option<Worker>,
    /// `agent.json` as last read, to notice when it changes.
    settings_text: Option<String>,
    settings_checked: Instant,
    /// Whether it was night at the previous step.
    was_night: bool,
    sync_error: Option<String>,
    last_sync: Option<Instant>,
    /// Time not yet counted because it's less than a whole second.
    carry: Duration,
    last_tick: Instant,
    last_save: Instant,
    close_notices: HashMap<String, Instant>,
    updater: Option<Updater>,
    /// Downloaded and checked, for the platform to install.
    update: Option<Update>,
    /// The time, from the server once it answers: changing the device's
    /// clock doesn't move it.
    clock: Clock,
    /// The device's own clock at the last tick, reported so the server can
    /// tell when it's wrong.
    device_clock: Option<i64>,
    /// The time zone's offset from UTC at the last tick, in seconds.
    utc_offset: Option<i32>,
}

impl<P: Platform> Agent<P> {
    /// Loads the saved rules and usage. `paths.dir` must exist.
    pub fn start(platform: P, paths: Paths, key: VerifyingKey, options: Options) -> Self {
        let (store, loaded) = ConfigStore::load(key, paths.active_config());
        let now = Local::now();
        let limits = store.config().map(|c| c.limits.clone()).unwrap_or_default();
        let today = limits.day_of(now.naive_local());
        let (state, unreadable) = State::load(&paths.state(), today);
        let clock = Clock::start(state.alive_at);
        let now = state.local(clock.now());
        let today = limits.day_of(now);
        let updater = Updater::new(
            options.release_key,
            &options.update_files,
            paths.dir.join("update"),
        );

        let mut agent = Agent {
            updater,
            update: None,
            clock,
            device_clock: None,
            utc_offset: None,
            platform,
            paths,
            options,
            store,
            state,
            night: Night::default(),
            server: None,
            worker: None,
            settings_text: None,
            settings_checked: Instant::now(),
            was_night: false,
            sync_error: None,
            last_sync: None,
            carry: Duration::ZERO,
            last_tick: Instant::now(),
            last_save: Instant::now(),
            close_notices: HashMap::new(),
        };
        let unix = agent.clock.now();
        agent.log(&loaded);
        if let Some(problem) = unreadable {
            agent.problem(unix, &problem);
        }
        if let Some(alive) = agent.state.alive_at
            && unix - alive > REPORTED_GAP
        {
            let message = format!(
                "Pact wasn't running from {} to {}",
                local_text(agent.state.local(alive)),
                local_text(agent.state.local(unix))
            );
            // After a normal stop the gap is the computer being off. Without
            // one, Pact was killed, or the power went.
            if agent.state.clean_stop {
                agent.event(unix, &message);
            } else {
                agent.problem(unix, &format!("{message}, without stopping normally"));
            }
        }
        agent.state.clean_stop = false;
        if let Some(before) = agent.state.program.clone()
            && before != crate::VERSION
        {
            agent.event(
                unix,
                &format!(
                    "program updated from {} to {}",
                    crate::status::short_commit(&before),
                    crate::status::short_commit(crate::VERSION)
                ),
            );
        }
        agent.state.program = Some(crate::VERSION.to_owned());
        agent.event(
            unix,
            &format!("Pact started, rules version {}", agent.store.version()),
        );
        agent.state.roll_to(today);
        agent.connect();
        agent.save(unix);
        agent
    }

    /// Reads `agent.json` and starts syncing if it names a server.
    fn connect(&mut self) {
        self.settings_text = fs::read_to_string(self.paths.settings()).ok();
        let settings = match &self.settings_text {
            None => {
                self.log("no server set up: working offline");
                return;
            }
            Some(text) => match serde_json::from_str::<Settings>(text) {
                Ok(settings) => settings,
                Err(error) => {
                    let unix = self.clock.now();
                    self.problem(unix, &format!("server settings unreadable: {error}"));
                    return;
                }
            },
        };
        match Server::new(&settings, sync::DEFAULT_TIMEOUT) {
            Ok(server) => {
                self.log(&format!("reporting to {}", settings.server));
                // Each server numbers its rules from 1, so the new one's may
                // be lower than these: its first signed rules replace them.
                if let Some(from) = &self.state.rules_from
                    && from != server.base()
                    && self.store.config().is_some()
                {
                    self.store.take_any_version_once();
                    let unix = self.clock.now();
                    self.event(
                        unix,
                        &format!(
                            "moved from {from}: the rules in force (version {}) give way to this server's",
                            self.store.version()
                        ),
                    );
                }
                self.worker = Some(Worker::spawn(server.clone()));
                self.server = Some(server);
            }
            Err(error) => {
                let unix = self.clock.now();
                self.problem(unix, &format!("server settings refused: {error}"));
            }
        }
    }

    pub fn platform(&mut self) -> &mut P {
        &mut self.platform
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn rules_version(&self) -> u64 {
        self.store.version()
    }

    /// One round, using the clock. Call it every second or two.
    pub fn tick(&mut self) {
        let elapsed = self.last_tick.elapsed();
        self.last_tick = Instant::now();
        let unix = self.clock.now();
        self.device_clock = Some(Utc::now().timestamp());
        // Until the server names the household's zone, the device's is
        // used, and changing it is worth seeing on the dashboard.
        let offset = DateTime::from_timestamp(unix, 0)
            .map(|t| t.with_timezone(&Local).offset().fix().local_minus_utc());
        if self.state.zone.is_none()
            && let (Some(before), Some(after)) = (self.utc_offset, offset)
            && before != after
        {
            self.event(
                unix,
                &format!(
                    "time zone changed from {} to {}",
                    utc_text(before),
                    utc_text(after)
                ),
            );
        }
        self.utc_offset = offset;
        self.step(self.state.local(unix), unix, elapsed, Instant::now());
    }

    /// Starts again with the server settings if `agent.json` changed, such as
    /// after enrolling with another server or token.
    fn reconnect_if_changed(&mut self, unix: i64, at: Instant) {
        if at.saturating_duration_since(self.settings_checked) < self.options.settings_every {
            return;
        }
        self.settings_checked = at;
        let text = fs::read_to_string(self.paths.settings()).ok();
        if text == self.settings_text {
            return;
        }
        // A round under way finishes with the old server; its answer is
        // dropped with the worker.
        self.worker = None;
        self.server = None;
        self.sync_error = None;
        self.last_sync = None;
        self.connect();
        let now_using = match &self.server {
            Some(_) => "server settings changed: reporting to the new server",
            None => "server settings changed: no longer reporting",
        };
        self.event(unix, now_using);
    }

    /// One round at a given time, `elapsed` after the previous one.
    pub fn step(&mut self, now: NaiveDateTime, unix: i64, elapsed: Duration, at: Instant) {
        self.reconnect_if_changed(unix, at);
        self.take_incoming(unix);
        if let Some(message) = self.store.guard() {
            self.problem(unix, &message);
        }
        self.collect_sync(unix);

        if self.state.roll_to(self.limits().day_of(now)) {
            self.save(unix);
        }
        // The rules for the day being counted, with its day rules applied.
        let limits = self.limits();
        // Only the night windows meant for this device, moved by any
        // "later tonight".
        let delays = self.state.delays(limits.day_starts);
        let schedule = self.store.config().map(|c| {
            c.night
                .for_device(self.state.device_name.as_deref())
                .delayed(delays)
        });
        let night = schedule.as_ref().is_some_and(|s| s.is_night(now));
        self.count(&limits, elapsed, night, unix, at);

        if self.options.enforce_night
            && let Some(schedule) = schedule
            && let NightStep::Warned(text) = {
                let later = self.later_tonight_link();
                self.night
                    .tick(&schedule, now, at, &mut self.platform, later.as_ref())
            }
        {
            self.log(&text);
        }
        // Reported here whoever locks: this agent, or Windows' helpers.
        if night && !self.was_night {
            self.event(unix, "night mode: screen locked");
        }
        self.was_night = night;

        if at.saturating_duration_since(self.last_save) >= SAVE_EVERY {
            self.save(unix);
        }
        if self
            .last_sync
            .is_none_or(|last| at.saturating_duration_since(last) >= self.options.sync_every)
        {
            self.start_sync(unix, at);
        }
        self.check_for_update(unix, at);
    }

    fn check_for_update(&mut self, unix: i64, at: Instant) {
        let Some(updater) = &mut self.updater else {
            return;
        };
        let server = self.server.as_ref().map(Server::base);
        if self.state.updates != Some(false) {
            updater.poll(server, at);
        }
        match updater.finished() {
            Some(Ok(Some(update))) => {
                let commit: String = update.release.commit.chars().take(7).collect();
                self.event(
                    unix,
                    &format!(
                        "downloaded build {} ({commit}): installing",
                        update.release.build
                    ),
                );
                self.update = Some(update);
            }
            Some(Err(error)) => self.log(&format!("update check failed: {error}")),
            Some(Ok(None)) | None => {}
        }
    }

    /// A newer build, downloaded and checked, once. The platform installs
    /// it, calling [`Agent::update_failed`] if it can't.
    pub fn take_update(&mut self) -> Option<Update> {
        self.update.take()
    }

    /// Reports a failed install; the check runs again in a minute.
    pub fn update_failed(&mut self, error: &str) {
        let unix = self.clock.now();
        self.problem(unix, &format!("couldn't install the update: {error}"));
        if let Some(updater) = &mut self.updater {
            updater.retry_soon(Instant::now());
        }
    }

    /// Saves, tells the server why, and waits a little for it to answer.
    /// Stops for `reason`, sending a last report. `expected` is for a normal
    /// shutdown or logout; anything else is worth a look.
    pub fn stop(&mut self, reason: &str, expected: bool) {
        let unix = self.clock.now();
        let message = format!("Pact stopped: {reason}");
        if expected {
            self.event(unix, &message);
        } else {
            self.problem(unix, &message);
        }
        self.state.clean_stop = true;
        self.save(unix);
        if let Some(worker) = &mut self.worker
            && let Some(done) = worker.wait(FINAL_REPORT_TIMEOUT)
        {
            self.apply_done(done, unix);
        }
        if let Some(server) = &self.server {
            let job = self.job(unix);
            let mut quick = server.clone();
            quick.shorten(FINAL_REPORT_TIMEOUT);
            let done = quick.run(job);
            self.apply_done(done, unix);
        }
        self.save(unix);
    }

    /// Records something worth a look that the platform noticed, such as
    /// Pact being taken out of startup. It's reported with the next sync.
    pub fn report_problem(&mut self, message: &str) {
        self.problem(self.clock.now(), message);
    }

    /// Offers a signed config directly, as `apply` does.
    pub fn offer(&mut self, text: &str, unix: i64, source: &str) {
        self.take(text, unix, source, false);
    }

    fn take(&mut self, text: &str, unix: i64, source: &str, from_server: bool) {
        match self.store.offer(text, from_server) {
            Ok(Offer::Applied(version)) => {
                // The whole day counts under the new groups.
                let limits = self.limits();
                self.state.ledger.regroup(&limits);
                if from_server {
                    self.state.rules_from = self.server.as_ref().map(|s| s.base().to_owned());
                }
                self.event(
                    unix,
                    &format!("rules version {version} applied, from {source}"),
                );
            }
            Ok(Offer::NotNewer { offered, current }) => self.log(&format!(
                "ignored rules version {offered} from {source}: not newer than {current}"
            )),
            Err(error) => self.problem(unix, &format!("rejected rules from {source}: {error}")),
        }
    }

    fn take_incoming(&mut self, unix: i64) {
        let path = self.paths.incoming_config();
        let Ok(text) = fs::read_to_string(&path) else {
            return;
        };
        let _ = fs::remove_file(&path);
        self.offer(&text, unix, "a file");
    }

    /// The limits for the day being counted, with its day rules applied.
    fn limits(&self) -> Limits {
        self.store
            .config()
            .map(|c| {
                c.limits
                    .on(self.state.ledger.day)
                    .with_own_sites(&self.state.sites)
            })
            .unwrap_or_default()
    }

    fn count(&mut self, limits: &Limits, elapsed: Duration, night: bool, unix: i64, at: Instant) {
        if elapsed <= MAX_GAP {
            self.carry += elapsed;
        }
        let whole = self.carry.as_secs();
        self.carry -= Duration::from_secs(whole);
        // Paused at night: the screen is locked, and an app left open
        // shouldn't use up the next day's budget.
        let whole = if night { 0 } else { whole };

        let idle_limit = u64::from(limits.idle_minutes) * 60;
        // Pact's own site, where the "limit reached" page and "More time…"
        // are, never counts toward a group and is never closed. Its time is
        // only recorded, to show in History.
        let own_site = self.own_site();
        let not_pact = |exe: &str| own_site.as_deref() != Some(exe);
        let samples = self.platform.samples();
        // Playing sound counts even without input: a video watched without
        // touching anything, behind another window, or on another screen.
        let playing: BTreeSet<String> = samples
            .iter()
            .flat_map(|sample| sample.playing.iter())
            .filter(|exe| !exe.is_empty() && not_pact(exe))
            .cloned()
            .collect();
        let (on_screen, pact_on_screen): (Vec<String>, Vec<String>) = samples
            .into_iter()
            .filter(|sample| sample.idle_seconds < idle_limit)
            .map(|sample| sample.foreground_exe)
            .filter(|exe| !exe.is_empty())
            .partition(|exe| not_pact(exe));
        let processes: Vec<Process> = if limits.groups.is_empty() && limits.others.is_none() {
            Vec::new()
        } else {
            self.platform.processes()
        }
        .into_iter()
        .filter(|p| not_pact(&p.exe))
        .collect();
        let mut active: BTreeSet<String> = limits
            .groups
            .iter()
            .filter(|group| match group.counting {
                Counting::Foreground => on_screen
                    .iter()
                    .chain(&playing)
                    .any(|exe| group.matches(exe)),
                Counting::Running => processes.iter().any(|p| group.matches(&p.exe)),
            })
            .map(|group| group.name.clone())
            .collect();
        // Programs in no group, on screen: one budget for all of them.
        let others_on_screen: Vec<&String> = on_screen
            .iter()
            .filter(|exe| limits.counts_as_other(exe))
            .collect();
        if !others_on_screen.is_empty() {
            active.insert(OTHERS_GROUP.to_owned());
        }
        self.state
            .ledger
            .track_sessions(limits, &active, whole, unix);
        for group in &active {
            self.state.ledger.add(group, whole);
        }
        // Per program: whatever is in use, programs of groups playing sound,
        // and programs of groups counted whenever open. Nothing else that
        // merely runs in the background.
        let mut programs: BTreeSet<&str> = on_screen
            .iter()
            .chain(&pact_on_screen)
            .map(String::as_str)
            .collect();
        // A group's second goes to one program only, so its programs add
        // up to the group (the day is recounted from them when the rules
        // change): the one on screen, or else one playing sound.
        for group in limits
            .groups
            .iter()
            .filter(|g| g.counting == Counting::Foreground)
        {
            if on_screen.iter().any(|exe| group.matches(exe)) {
                continue;
            }
            if let Some(exe) = playing.iter().find(|exe| {
                group.matches(exe) && limits.group_of(exe).map(|g| &g.name) == Some(&group.name)
            }) {
                programs.insert(exe);
            }
        }
        for group in limits
            .groups
            .iter()
            .filter(|g| g.counting == Counting::Running)
        {
            for process in processes.iter().filter(|p| group.matches(&p.exe)) {
                programs.insert(&process.exe);
            }
        }
        for program in programs {
            self.state.ledger.add_app(program, whole);
        }

        let review = self.state.ledger.review(limits, &active, unix);
        for notice in &review.notices {
            let text = notice_text(notice, self.state.zone.as_ref());
            let group = match notice {
                Notice::Warning { group, .. }
                | Notice::LimitReached { group, .. }
                | Notice::SessionWarning { group, .. }
                | Notice::SessionOver { group, .. }
                | Notice::BreakStarted { group, .. } => Some(group),
                // More time for this group wouldn't open it.
                Notice::ClosedForBreak { .. } => None,
            };
            self.tell(unix, &text, group.map(String::as_str));
        }
        for name in &review.closed {
            // Other programs: whichever of them is in front is closed.
            let targets: Vec<&Process> = if name == OTHERS_GROUP {
                processes
                    .iter()
                    .filter(|p| {
                        others_on_screen
                            .iter()
                            .any(|exe| exe.eq_ignore_ascii_case(&p.exe))
                    })
                    .collect()
            } else {
                let Some(group) = limits.groups.iter().find(|g| &g.name == name) else {
                    continue;
                };
                processes.iter().filter(|p| group.matches(&p.exe)).collect()
            };
            if targets.is_empty() {
                continue;
            }
            let closing: Vec<(&Process, Option<String>)> = targets
                .into_iter()
                .map(|process| (process, self.limit_page(name, &process.exe)))
                .collect();
            let failed: Vec<String> = closing
                .into_iter()
                .filter(|(process, page)| !self.platform.close(process, page.as_deref()))
                // Reported, so never with a website's name.
                .map(|(process, _)| match pact_core::kind_of(&process.exe) {
                    pact_core::Kind::Site => "a website".to_owned(),
                    _ => process.exe.clone(),
                })
                .collect();
            let quiet = self
                .close_notices
                .get(name)
                .is_some_and(|last| at.saturating_duration_since(*last) < CLOSE_NOTICE_EVERY);
            if !quiet {
                self.close_notices.insert(name.clone(), at);
                let during_break = review.for_break.get(name);
                self.tell(
                    unix,
                    &if let Some((during, until)) = during_break {
                        format!(
                            "{name}: closed during the {during} break, until {}.",
                            crate::clock::local(*until, self.state.zone.as_ref()).format("%H:%M")
                        )
                    } else if name == OTHERS_GROUP {
                        format!(
                            "{name}: today's limit is used up, so the program in front was closed."
                        )
                    } else {
                        format!("{name}: today's limit is used up, so its apps were closed.")
                    },
                    if during_break.is_some() {
                        None
                    } else {
                        Some(name)
                    },
                );
                if !failed.is_empty() {
                    self.problem(unix, &format!("could not close: {}", failed.join(", ")));
                }
            }
        }
    }

    fn job(&self, unix: i64) -> Job {
        let mut usage: Vec<DayUsage> = self
            .state
            .unsent_days
            .iter()
            .map(|ledger| DayUsage {
                day: ledger.day,
                seconds: ledger.seconds.clone(),
                apps: ledger.apps.clone(),
                recounts: ledger.recounts,
                sessions: ledger.sessions.clone(),
            })
            .collect();
        usage.push(DayUsage {
            day: self.state.ledger.day,
            seconds: self.state.ledger.seconds.clone(),
            apps: self.state.ledger.apps.clone(),
            recounts: self.state.ledger.recounts,
            sessions: self.state.ledger.sessions.clone(),
        });
        let mut events: Vec<ReportEvent> = self
            .state
            .events
            .iter()
            .map(|e| ReportEvent {
                at: e.at,
                kind: e.kind,
                message: e.message.clone(),
            })
            .collect();
        let dropped = self.state.dropped;
        if dropped > 0 {
            events.push(ReportEvent {
                at: unix,
                kind: EventKind::Problem,
                message: format!(
                    "{dropped} older events were lost while the server was out of reach"
                ),
            });
        }
        Job {
            // After a move, whatever the new server has.
            have: if self.store.takes_any_version() {
                0
            } else {
                self.store.version()
            },
            report: Report {
                device_time: self.device_clock.unwrap_or(unix),
                usage,
                events,
            },
            days: self.state.unsent_days.iter().map(|l| l.day).collect(),
            last_event: self.state.events.last().map(|e| e.seq),
            dropped,
        }
    }

    fn start_sync(&mut self, unix: i64, at: Instant) {
        let job = self.job(unix);
        let Some(worker) = &mut self.worker else {
            return;
        };
        if worker.busy() {
            return;
        }
        self.last_sync = Some(at);
        worker.send(job);
    }

    fn collect_sync(&mut self, unix: i64) {
        let Some(done) = self.worker.as_mut().and_then(Worker::poll) else {
            return;
        };
        self.apply_done(done, unix);
    }

    fn apply_done(&mut self, done: sync::Done, unix: i64) {
        let mut problem = None;
        match done.config {
            Ok(Some(text)) => self.take(&text, unix, "the server", true),
            Ok(None) => {}
            Err(error) => problem = Some(error),
        }
        match done.report {
            Ok(answer) => {
                if let Some(server) = answer.server_time {
                    self.take_server_time(server, done.answered_at, unix);
                }
                if let Some(zone) = &answer.time_zone
                    && self.state.zone.as_ref().map(|z| &z.name) != Some(&zone.name)
                {
                    self.log(&format!("using the time zone {}", zone.name));
                }
                self.state
                    .confirmed(&done.days, done.last_event, done.dropped);
                self.state.synced_at = Some(unix);
                self.take_answer(answer);
            }
            Err(error) => problem = problem.or(Some(error)),
        }
        // Logged when it changes, not every minute.
        if problem != self.sync_error {
            match &problem {
                Some(error) => self.log(&format!("sync failing: {error}")),
                None => self.log("sync working"),
            }
            self.sync_error = problem;
        }
    }

    /// Keeps time from the server from now on. The first time, says how far
    /// off the device's clock was, if by more than a couple of minutes.
    fn take_server_time(&mut self, server: i64, at: Option<Duration>, unix: i64) {
        let first = !self.clock.from_server();
        let moved = self.clock.set_from_server(server, at);
        if first && moved.abs() > CLOCK_NOTICED {
            let minutes = moved.abs() / 60;
            let direction = if moved < 0 { "ahead" } else { "behind" };
            self.event(
                unix,
                &format!(
                    "the device's clock was {minutes} minutes {direction}: using the server's time"
                ),
            );
        } else if moved.abs() > CLOCK_NOTICED {
            self.log(&format!(
                "clock corrected by {moved} seconds from the server"
            ));
        }
    }

    fn take_answer(&mut self, answer: sync::Answer) {
        if answer.updates.is_some() {
            self.state.updates = answer.updates;
        }
        if answer.time_zone.is_some() {
            self.state.zone = answer.time_zone;
        }
        if answer.more_time.is_some() {
            self.state.more_time = answer.more_time;
        }
        if let Some(sites) = answer.sites
            && sites != self.state.sites
        {
            self.state.sites = sites;
            // As for new rules, the whole day counts under the new groups.
            let limits = self.limits();
            self.state.ledger.regroup(&limits);
            self.log("websites sorted into groups by their owner: taken");
        }
        if answer.owner.is_some() {
            self.state.owner = answer.owner;
        }
        if let Some(name) = answer.device
            && self.state.device_name.as_ref() != Some(&name)
        {
            self.log(&format!("this device is {name:?} on the server"));
            self.state.device_name = Some(name);
        }
        // A day this device already reported, such as after its clock was
        // set to another date and back, carries on from what was reported,
        // never from less.
        if let Some(own) = answer.own
            && own.day == self.state.ledger.day
        {
            let mut raised = false;
            for (group, &seconds) in &own.seconds {
                let counted = self.state.ledger.seconds.get(group).copied().unwrap_or(0);
                if seconds > counted {
                    self.state.ledger.add(group, seconds - counted);
                    raised = true;
                }
            }
            for (app, &seconds) in &own.apps {
                let counted = self.state.ledger.apps.get(app).copied().unwrap_or(0);
                if seconds > counted {
                    self.state.ledger.add_app(app, seconds - counted);
                }
            }
            if raised {
                self.log("today's count raised to what the server already had");
            }
        }
        // Only for the day being counted: an answer about yesterday arriving
        // just after the day changed mustn't count against today.
        if let Some(others) = answer.others
            && others.day == self.state.ledger.day
        {
            self.state.ledger.others = others.seconds;
        }
        if let Some(shared) = answer.sessions
            && shared.day == self.state.ledger.day
        {
            self.state.ledger.merge_sessions(&shared.groups);
        }
        if let Some(taken) = answer.taken
            && taken.day == self.state.ledger.day
        {
            self.state.ledger.taken = taken.grants;
        }
        if let Some(mut extra) = answer.extra
            && extra.day == self.state.ledger.day
        {
            if let Some(seconds) = extra.seconds.remove(NIGHT_DELAY) {
                let minutes = u32::try_from(seconds / 60).unwrap_or(u32::MAX);
                let had = self
                    .state
                    .night_delays
                    .get(&extra.day)
                    .copied()
                    .unwrap_or(0);
                if minutes > had {
                    self.state.night_delays.insert(extra.day, minutes);
                    let text = if minutes >= NIGHT_SKIPPED {
                        "No night mode tonight.".to_owned()
                    } else {
                        format!("Night mode starts {} minutes later tonight.", minutes - had)
                    };
                    self.platform.notify(&text);
                    self.event(self.clock.now(), &text);
                }
            }
            // Only this night and the one before matter.
            if let Some(oldest) = extra.day.pred_opt() {
                self.state.night_delays.retain(|day, _| *day >= oldest);
            }
            for (group, &seconds) in &extra.seconds {
                if seconds > self.state.ledger.extra(group) {
                    self.log(&format!(
                        "{} more minutes for {group} today",
                        (seconds - self.state.ledger.extra(group)) / 60
                    ));
                }
            }
            self.state.ledger.set_extra(extra.seconds);
        }
        if let Some(less) = answer.less
            && less.day == self.state.ledger.day
        {
            for (group, &seconds) in &less.seconds {
                if seconds > self.state.ledger.less(group) {
                    let minutes = (seconds - self.state.ledger.less(group)) / 60;
                    let text = format!("{group}: {minutes} minutes less today.");
                    self.log(&text);
                    self.platform.notify(&text);
                }
            }
            self.state.ledger.set_less(less.seconds);
        }
    }

    fn save(&mut self, unix: i64) {
        self.state.alive_at = Some(unix);
        self.state.alive_boot_ms =
            crate::clock::since_boot().and_then(|boot| u64::try_from(boot.as_millis()).ok());
        if let Err(error) = self.state.save(&self.paths.state()) {
            self.log(&format!("could not save usage: {error}"));
        }
        self.last_save = Instant::now();
    }

    fn log(&self, message: &str) {
        if self.options.echo {
            eprintln!("{message}");
        }
        log_to(&self.paths.log(), message);
    }

    /// Logs and queues for the server.
    fn event(&mut self, unix: i64, message: &str) {
        self.record(unix, EventKind::Info, message);
    }

    /// Like `event`, flagged so the server can alert someone.
    fn problem(&mut self, unix: i64, message: &str) {
        self.record(unix, EventKind::Problem, message);
    }

    fn record(&mut self, unix: i64, kind: EventKind, message: &str) {
        self.log(message);
        self.state.push_event(unix, kind, message);
    }

    /// A budget notice: shown to whoever uses the device, and reported. With
    /// a group, and once the server has said whose device this is, it has a
    /// button to ask for more time.
    fn tell(&mut self, unix: i64, message: &str, group: Option<&str>) {
        self.record(unix, EventKind::Limit, message);
        match self.more_time_link(group) {
            Some(link) => self.platform.notify_with_link(message, &link),
            None => self.platform.notify(message),
        }
    }

    /// The dashboard's Today page for this device's owner, with "More time…"
    /// open for `group`: the same page as the phone notification's button.
    fn later_tonight_link(&self) -> Option<Link> {
        if !self.state.offers_more_time() {
            return None;
        }
        let base = self.server.as_ref()?.base().trim_end_matches('/');
        let owner = self.state.owner?;
        Some(Link {
            label: "Later tonight…".to_owned(),
            url: format!("{base}/?user={owner}&more={}", query_value(NIGHT_DELAY)),
        })
    }

    /// The site the server is on, as phones report sites.
    fn own_site(&self) -> Option<String> {
        pact_core::site_of(self.server.as_ref()?.base())
    }

    /// The dashboard's page saying `program` is closed because `group`'s
    /// limit is used up, with "More time…" when the owner can take some.
    /// It needs no sign-in.
    fn limit_page(&self, group: &str, program: &str) -> Option<String> {
        let base = self.server.as_ref()?.base().trim_end_matches('/');
        let mut url = format!(
            "{base}/limit?group={}&site={}",
            query_value(group),
            query_value(program)
        );
        if self.state.offers_more_time()
            && let Some(owner) = self.state.owner
        {
            url.push_str(&format!("&user={owner}"));
        }
        Some(url)
    }

    fn more_time_link(&self, group: Option<&str>) -> Option<Link> {
        if !self.state.offers_more_time() {
            return None;
        }
        let base = self.server.as_ref()?.base().trim_end_matches('/');
        let owner = self.state.owner?;
        let group = group?;
        Some(Link {
            label: "More time…".to_owned(),
            url: format!("{base}/?user={owner}&more={}", query_value(group)),
        })
    }
}

fn notice_text(notice: &Notice, zone: Option<&crate::clock::Zone>) -> String {
    let plural = |n: u32| if n == 1 { "minute" } else { "minutes" };
    match notice {
        Notice::Warning {
            group,
            minutes_left,
        } => format!(
            "{group}: {minutes_left} {} left today.",
            plural(*minutes_left)
        ),
        Notice::LimitReached {
            group,
            grace_minutes: 0,
        } => format!("{group}: today's limit is reached. The apps will close now."),
        Notice::LimitReached {
            group,
            grace_minutes,
        } => format!(
            "{group}: today's limit is reached. You have {grace_minutes} more {}, then the apps will close.",
            plural(*grace_minutes)
        ),
        Notice::SessionWarning {
            group,
            minutes_left,
        } => format!(
            "{group}: {minutes_left} {} left in this session.",
            plural(*minutes_left)
        ),
        Notice::SessionOver {
            group,
            grace_minutes: 0,
        } => format!("{group}: this session is over. The apps will close now."),
        Notice::SessionOver {
            group,
            grace_minutes,
        } => format!(
            "{group}: this session is over. You have {grace_minutes} more {} to finish, then the apps will close.",
            plural(*grace_minutes)
        ),
        Notice::BreakStarted {
            group,
            until: Some(until),
        } => format!(
            "{group}: break time. The apps open again at {}.",
            crate::clock::local(*until, zone).format("%H:%M")
        ),
        Notice::BreakStarted { group, until: None } => {
            format!("{group}: that was the last session today.")
        }
        Notice::ClosedForBreak {
            group,
            during,
            until,
        } => format!(
            "{group}: closed during the {during} break. It opens again at {}.",
            crate::clock::local(*until, zone).format("%H:%M")
        ),
    }
}

/// Such as "UTC+01:00".
fn utc_text(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = seconds.unsigned_abs() / 60;
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

fn local_text(local: NaiveDateTime) -> String {
    local.format("%a %-d %b %H:%M").to_string()
}

/// Encodes text for a URL's query string.
fn query_value(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
