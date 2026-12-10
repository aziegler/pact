//! A fake platform and helpers shared by the agent's tests.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use chrono::{NaiveDate, NaiveDateTime};
use pact_agent::{Link, Platform, Process, Sample};
use pact_core::signed_key::SigningKey;
use pact_core::{Config, Rules, sign_config};

#[derive(Default)]
pub struct Fake {
    pub on_screen: Option<String>,
    pub idle_seconds: u64,
    pub running: Vec<Process>,
    pub terminated: Vec<String>,
    pub notices: Vec<String>,
    pub links: Vec<Link>,
    pub locks: u32,
    /// What `close` was given: the program, and the page to show instead.
    pub closed_with: Vec<(String, Option<String>)>,
    /// Programs playing sound.
    pub playing: Vec<String>,
}

impl Fake {
    pub fn showing(&mut self, exe: &str) {
        self.on_screen = Some(exe.to_owned());
        if !self.running.iter().any(|p| p.exe == exe) {
            let pid = 100 + self.running.len() as u32;
            self.running.push(Process {
                pid,
                exe: exe.to_owned(),
            });
        }
    }
}

impl Platform for Fake {
    fn samples(&mut self) -> Vec<Sample> {
        self.on_screen
            .iter()
            .map(|exe| Sample {
                foreground_exe: exe.clone(),
                idle_seconds: self.idle_seconds,
                playing: self.playing.clone(),
            })
            .chain(
                (self.on_screen.is_none() && !self.playing.is_empty()).then(|| Sample {
                    foreground_exe: String::new(),
                    idle_seconds: self.idle_seconds,
                    playing: self.playing.clone(),
                }),
            )
            .collect()
    }

    fn processes(&mut self) -> Vec<Process> {
        self.running.clone()
    }

    fn terminate(&mut self, process: &Process) -> bool {
        self.terminated.push(process.exe.clone());
        self.running.retain(|p| p.pid != process.pid);
        if self.on_screen.as_deref() == Some(process.exe.as_str()) {
            self.on_screen = None;
        }
        true
    }

    fn close(&mut self, process: &Process, page: Option<&str>) -> bool {
        self.closed_with
            .push((process.exe.clone(), page.map(str::to_owned)));
        self.terminate(process)
    }

    fn notify(&mut self, text: &str) {
        self.notices.push(text.to_owned());
    }

    fn notify_with_link(&mut self, text: &str, link: &Link) {
        self.notices.push(text.to_owned());
        self.links.push(link.clone());
    }

    fn lock(&mut self) {
        self.locks += 1;
    }
}

/// A fresh, empty folder for one test.
pub fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pact-agent-test-{}-{name}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 12, day)
        .unwrap()
        .and_hms_opt(hour, minute, 0)
        .unwrap()
}

/// Rules from JSON in the dashboard's format.
pub fn rules(json: serde_json::Value) -> Rules {
    let rules: Rules = serde_json::from_value(json).unwrap();
    rules.validate().unwrap();
    rules
}

pub fn signed(key: &SigningKey, rules: Rules, version: u64) -> String {
    let config: Config = rules.into_config(version);
    sign_config(key, &config).unwrap()
}
