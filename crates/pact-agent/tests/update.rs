//! Automatic updates against a small download server on a local port.

mod common;

use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use common::{Fake, temp_dir};
use pact_agent::{Agent, Options, Paths, Update};
use pact_core::signed_key::SigningKey;
use pact_core::{Release, ReleaseFile, generate_key, sign_release};
use sha2::{Digest, Sha256};

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

struct Downloads {
    _runtime: tokio::runtime::Runtime,
    base: String,
    files: Files,
}

impl Downloads {
    fn start() -> Downloads {
        let files: Files = Arc::default();
        let app = axum::Router::new()
            .route(
                "/downloads/{name}",
                get(
                    |State(files): State<Files>, Path(name): Path<String>| async move {
                        match files.lock().unwrap().get(&name) {
                            Some(bytes) => Ok(bytes.clone()),
                            None => Err(StatusCode::NOT_FOUND),
                        }
                    },
                ),
            )
            .with_state(files.clone());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        runtime.spawn(async move { axum::serve(listener, app).await });
        Downloads {
            _runtime: runtime,
            base,
            files,
        }
    }

    /// Publishes `program` as build `build`, with its list signed by `key`.
    fn publish(&self, key: &SigningKey, build: u64, program: &[u8]) {
        let release = Release {
            build,
            commit: format!("commit{build}"),
            files: vec![ReleaseFile {
                name: "program.bin".into(),
                size: program.len() as u64,
                sha256: Sha256::digest(program)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            }],
        };
        let mut files = self.files.lock().unwrap();
        files.insert("program.bin".into(), program.to_vec());
        files.insert(
            "release.signed.json".into(),
            sign_release(key, &release).unwrap().into_bytes(),
        );
    }

    fn tamper(&self, program: &[u8]) {
        self.files
            .lock()
            .unwrap()
            .insert("program.bin".into(), program.to_vec());
    }
}

fn agent(downloads: &Downloads, release_key: &SigningKey) -> Agent<Fake> {
    let dir = temp_dir("update");
    let paths = Paths::new(&dir);
    fs::write(
        paths.settings(),
        format!(r#"{{"server": "{}", "token": "t"}}"#, downloads.base),
    )
    .unwrap();
    let options = Options {
        update_files: vec!["program.bin"],
        release_key: Some(release_key.verifying_key()),
        sync_every: Duration::from_secs(3600),
        ..Options::default()
    };
    Agent::start(
        Fake::default(),
        paths,
        generate_key().unwrap().verifying_key(),
        options,
    )
}

/// Steps the agent as if `minutes` had passed, until an update arrives or
/// a few seconds go by without one.
fn wait_for_update(agent: &mut Agent<Fake>, minutes: u64) -> Option<Update> {
    let later = Instant::now() + Duration::from_secs(minutes * 60);
    let deadline = Instant::now() + Duration::from_secs(3);
    let now = chrono::Local::now();
    while Instant::now() < deadline {
        agent.step(
            now.naive_local(),
            now.timestamp(),
            Duration::from_millis(50),
            later,
        );
        if let Some(update) = agent.take_update() {
            return Some(update);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

#[test]
fn a_signed_newer_build_is_downloaded_and_checked() {
    let downloads = Downloads::start();
    let release_key = generate_key().unwrap();
    downloads.publish(&release_key, 7, b"new program");
    let mut agent = agent(&downloads, &release_key);

    assert!(
        wait_for_update(&mut agent, 0).is_none(),
        "not checked before the first minute"
    );
    let update = wait_for_update(&mut agent, 2).expect("an update");
    assert_eq!(update.release.build, 7);
    assert_eq!(
        fs::read(update.file("program.bin")).unwrap(),
        b"new program"
    );
    // Offered once.
    assert!(wait_for_update(&mut agent, 7 * 60).is_none());
}

#[test]
fn a_list_signed_with_another_key_is_refused() {
    let downloads = Downloads::start();
    let release_key = generate_key().unwrap();
    downloads.publish(&generate_key().unwrap(), 7, b"someone else's program");
    let mut agent = agent(&downloads, &release_key);
    assert!(wait_for_update(&mut agent, 2).is_none());
}

#[test]
fn a_file_that_differs_from_the_list_is_refused() {
    let downloads = Downloads::start();
    let release_key = generate_key().unwrap();
    downloads.publish(&release_key, 7, b"new program");
    downloads.tamper(b"bad program");
    let mut agent = agent(&downloads, &release_key);
    assert!(wait_for_update(&mut agent, 2).is_none());
}

#[test]
fn the_same_or_an_older_build_is_not_taken() {
    let downloads = Downloads::start();
    let release_key = generate_key().unwrap();
    // Tests are build 0, so build 0 is this program's own.
    downloads.publish(&release_key, 0, b"same build");
    let mut agent = agent(&downloads, &release_key);
    assert!(wait_for_update(&mut agent, 2).is_none());
}
