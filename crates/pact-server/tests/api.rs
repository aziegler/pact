//! Runs the real API against an in-memory database.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use pact_core::{generate_key, verify_config};
use pact_server::auth::Role;
use pact_server::{AppState, Shared, db, router};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

/// A push request as a push service would get it.
struct Sent {
    endpoint: String,
    request: axum::http::Request<Vec<u8>>,
}

struct Test {
    state: Shared,
    public: pact_core::signed_key::VerifyingKey,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Test {
    fn new() -> Test {
        let key = generate_key().unwrap();
        let public = key.verifying_key();
        let sent: Arc<Mutex<Vec<Sent>>> = Arc::default();
        let recorder = Arc::clone(&sent);
        // Push addresses containing "gone" answer as an unsubscribed browser.
        let deliver: pact_server::push::Deliver = Arc::new(move |target, _, request| {
            recorder.lock().unwrap().push(Sent {
                endpoint: target.endpoint.clone(),
                request,
            });
            Ok(if target.endpoint.contains("gone") {
                410
            } else {
                201
            })
        });
        let state = AppState::with_delivery(db::open_in_memory().unwrap(), key, deliver).unwrap();
        {
            let db = state.db();
            db::add_user(&db, "parent", PASSWORD, Role::Approver).unwrap();
            db::add_user(&db, "him", PASSWORD, Role::Member).unwrap();
        }
        Test {
            state,
            public,
            sent,
        }
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value, Option<String>) {
        let mut request = Request::builder().method(method).uri(path);
        match auth {
            Some(token) if token.starts_with("device:") => {
                request = request.header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", &token["device:".len()..]),
                );
            }
            Some(cookie) => request = request.header(header::COOKIE, cookie),
            None => {}
        }
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = router(self.state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        (status, value, cookie)
    }

    async fn login(&self, name: &str) -> String {
        let (status, _, cookie) = self
            .call(
                "POST",
                "/api/login",
                None,
                Some(json!({"name": name, "password": PASSWORD})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        cookie.unwrap()
    }
}

fn rules(daily_minutes: u32) -> Value {
    json!({
        "night": {
            "windows": [{"days": ["Mon"], "start": "22:30", "end": "06:30"}],
            "warn_minutes": [15, 5, 1],
            "relock_seconds": 60
        },
        "limits": {
            "groups": [{"name": "Games", "apps": ["Game.exe"], "daily_minutes": daily_minutes}]
        }
    })
}

#[tokio::test]
async fn login_requires_the_right_password_and_gives_a_session() {
    let t = Test::new();
    let (status, _, _) = t
        .call(
            "POST",
            "/api/login",
            None,
            Some(json!({"name": "him", "password": "wrong password"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = t
        .call(
            "POST",
            "/api/login",
            None,
            Some(json!({"name": "nobody", "password": PASSWORD})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = t.call("GET", "/api/me", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie = t.login("him").await;
    let (status, me, _) = t.call("GET", "/api/me", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["name"], "him");
    assert_eq!(me["role"], "member");

    let (status, _, _) = t.call("POST", "/api/logout", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = t.call("GET", "/api/me", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn session_cookie_is_locked_down() {
    let t = Test::new();
    let request = Request::builder()
        .method("POST")
        .uri("/api/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"name": "him", "password": PASSWORD}).to_string(),
        ))
        .unwrap();
    let response = router(t.state.clone()).oneshot(request).await.unwrap();
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    for part in ["HttpOnly", "Secure", "SameSite=Strict"] {
        assert!(cookie.contains(part), "{cookie}");
    }
}

#[tokio::test]
async fn members_cannot_change_rules_users_or_devices() {
    let t = Test::new();
    let him = t.login("him").await;
    for (method, path, body) in [
        ("PUT", "/api/config", Some(rules(60))),
        ("PUT", "/api/devices/1", Some(json!({"user": 2}))),
        (
            "POST",
            "/api/users",
            Some(json!({"name": "x", "password": PASSWORD, "role": "approver"})),
        ),
        ("POST", "/api/devices", Some(json!({"name": "PC"}))),
        ("POST", "/api/devices/1/revoke", None),
        ("POST", "/api/requests/1/approve", Some(json!({}))),
        ("POST", "/api/requests/1/reject", Some(json!({}))),
    ] {
        let (status, _, _) = t.call(method, path, Some(&him), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

#[tokio::test]
async fn approver_config_is_signed_and_versioned() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let (status, _, _) = t.call("GET", "/api/config", Some(&parent), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body, _) = t
        .call("PUT", "/api/config", Some(&parent), Some(rules(60)))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], 1);
    // Version 2 gave him the same groups. Versions count across people.
    let (_, body, _) = t
        .call("PUT", "/api/config?user=2", Some(&parent), Some(rules(90)))
        .await;
    assert_eq!(body["version"], 3);

    let him = t.login("him").await;
    let (status, body, _) = t.call("GET", "/api/config", Some(&him), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], 3);
    assert_eq!(body["user"], 2);
    assert_eq!(body["rules"]["limits"]["groups"][0]["daily_minutes"], 90);
    // Everyone sees everyone's.
    let (_, body, _) = t.call("GET", "/api/config?user=1", Some(&him), None).await;
    assert_eq!(body["rules"]["limits"]["groups"][0]["daily_minutes"], 60);

    let (_, history, _) = t.call("GET", "/api/configs", Some(&him), None).await;
    assert_eq!(history.as_array().unwrap().len(), 3);
    assert_eq!(history[0]["created_by"], "parent");
    assert_eq!(history[0]["user"], "him");
    let (_, history, _) = t.call("GET", "/api/configs?user=1", Some(&him), None).await;
    assert_eq!(history.as_array().unwrap().len(), 1);

    let (status, _, _) = t
        .call("PUT", "/api/config?user=9", Some(&parent), Some(rules(90)))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invalid_rules_are_refused() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let mut bad = rules(60);
    bad["night"]["relock_seconds"] = json!(1);
    let (status, body, _) = t
        .call("PUT", "/api/config", Some(&parent), Some(bad.clone()))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("relock_seconds"));

    let him = t.login("him").await;
    let (status, _, _) = t
        .call(
            "POST",
            "/api/requests",
            Some(&him),
            Some(json!({"rules": bad})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_member_request_applies_only_once_approved() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(rules(60)))
        .await;

    let (status, body, _) = t
        .call(
            "POST",
            "/api/requests",
            Some(&him),
            Some(json!({"rules": rules(120), "note": "tournament this weekend"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let id = body["id"].as_i64().unwrap();

    let (_, config, _) = t.call("GET", "/api/config", Some(&him), None).await;
    assert_eq!(config["version"], 1, "not applied before approval");

    let (_, requests, _) = t.call("GET", "/api/requests", Some(&parent), None).await;
    assert_eq!(requests[0]["status"], "pending");
    assert_eq!(requests[0]["proposed_by"], "him");
    assert_eq!(requests[0]["user"], "him");
    assert_eq!(requests[0]["note"], "tournament this weekend");

    // Only for your own rules.
    let (status, _, _) = t
        .call(
            "POST",
            "/api/requests",
            Some(&him),
            Some(json!({"rules": rules(0), "user": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let approve = format!("/api/requests/{id}/approve");
    let (status, body, _) = t
        .call("POST", &approve, Some(&parent), Some(json!({"note": "ok"})))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], 3);

    let (_, config, _) = t.call("GET", "/api/config", Some(&him), None).await;
    assert_eq!(config["rules"]["limits"]["groups"][0]["daily_minutes"], 120);

    let (status, _, _) = t
        .call("POST", &approve, Some(&parent), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "can't approve twice");
}

#[tokio::test]
async fn a_rejected_request_changes_nothing() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(rules(60)))
        .await;
    let (_, body, _) = t
        .call(
            "POST",
            "/api/requests",
            Some(&him),
            Some(json!({"rules": rules(600)})),
        )
        .await;
    let id = body["id"].as_i64().unwrap();

    let (status, _, _) = t
        .call(
            "POST",
            &format!("/api/requests/{id}/reject"),
            Some(&parent),
            Some(json!({"note": "too much"})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, config, _) = t.call("GET", "/api/config", Some(&him), None).await;
    assert_eq!(config["version"], 1);
    let (_, requests, _) = t.call("GET", "/api/requests", Some(&him), None).await;
    assert_eq!(requests[0]["status"], "rejected");
    assert_eq!(requests[0]["decision_note"], "too much");
}

async fn enrol(t: &Test, parent: &str) -> String {
    let (status, body, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(parent),
            Some(json!({"name": "PC"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    format!("device:{}", body["token"].as_str().unwrap())
}

#[tokio::test]
async fn devices_get_newer_configs_that_verify_with_the_public_key() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let device = enrol(&t, &parent).await;

    let (status, _, _) = t
        .call("GET", "/api/device/config?have=0", Some(&device), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "no config yet");

    t.call("PUT", "/api/config", Some(&parent), Some(rules(60)))
        .await;
    let (status, body, _) = t
        .call("GET", "/api/device/config?have=0", Some(&device), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let config = verify_config(&t.public, &body.to_string()).unwrap();
    assert_eq!(config.version, 1);
    assert_eq!(config.limits.groups[0].daily_minutes, 60);

    let (status, _, _) = t
        .call("GET", "/api/device/config?have=1", Some(&device), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "already up to date");

    let (_, devices, _) = t.call("GET", "/api/devices", Some(&parent), None).await;
    assert_eq!(devices[0]["config_version"], 1);
    assert!(devices[0]["last_seen"].is_i64());
}

#[tokio::test]
async fn device_tokens_are_checked_and_can_be_revoked() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let (status, _, _) = t
        .call("GET", "/api/device/config", Some("device:made-up"), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let device = enrol(&t, &parent).await;
    // A person's session is not a device.
    let (status, _, _) = t
        .call("GET", "/api/device/config", Some(&parent), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    t.call("POST", "/api/devices/1/revoke", Some(&parent), None)
        .await;
    let (status, _, _) = t
        .call("GET", "/api/device/config", Some(&device), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pairing_codes_give_a_new_token_once() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let (_, created, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(&parent),
            Some(json!({"name": "Gaming PC"})),
        )
        .await;
    let code = created["code"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 9, "{code}");
    let first_token = format!("device:{}", created["token"].as_str().unwrap());

    // Typed loosely: lower case, without the dash.
    let typed = code.replace('-', "").to_lowercase();
    let (status, paired, _) = t
        .call(
            "POST",
            "/api/device/pair",
            None,
            Some(json!({"code": typed})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{paired}");
    assert_eq!(paired["device"], "Gaming PC");
    let token = format!("device:{}", paired["token"].as_str().unwrap());
    let (status, _, _) = t
        .call("GET", "/api/device/config", Some(&token), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Pairing replaced the token shown when the device was added.
    let (status, _, _) = t
        .call("GET", "/api/device/config", Some(&first_token), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Once only.
    let (status, _, _) = t
        .call(
            "POST",
            "/api/device/pair",
            None,
            Some(json!({"code": code})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A new code for the same device, as for a reinstall.
    let (_, devices, _) = t.call("GET", "/api/devices", Some(&parent), None).await;
    assert!(devices[0]["pairing_until"].is_null());
    let him = t.login("him").await;
    let (status, _, _) = t
        .call("POST", "/api/devices/1/pair", Some(&him), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, again, _) = t
        .call("POST", "/api/devices/1/pair", Some(&parent), None)
        .await;
    let (_, devices, _) = t.call("GET", "/api/devices", Some(&parent), None).await;
    assert!(devices[0]["pairing_until"].is_i64());
    let (status, paired, _) = t
        .call(
            "POST",
            "/api/device/pair",
            None,
            Some(json!({"code": again["code"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paired["device"], "Gaming PC");

    // Revoked devices can't be paired.
    let (_, again, _) = t
        .call("POST", "/api/devices/1/pair", Some(&parent), None)
        .await;
    t.call("POST", "/api/devices/1/revoke", Some(&parent), None)
        .await;
    let (status, _, _) = t
        .call(
            "POST",
            "/api/device/pair",
            None,
            Some(json!({"code": again["code"]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = t
        .call("POST", "/api/devices/1/pair", Some(&parent), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn guessing_pairing_codes_is_slowed_down() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let (_, created, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(&parent),
            Some(json!({"name": "PC"})),
        )
        .await;
    for _ in 0..10 {
        let (status, _, _) = t
            .call(
                "POST",
                "/api/device/pair",
                None,
                Some(json!({"code": "2222-2222"})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // Even the right code waits now.
    let (status, body, _) = t
        .call(
            "POST",
            "/api/device/pair",
            None,
            Some(json!({"code": created["code"]})),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

#[tokio::test]
async fn reports_store_usage_and_events_and_flag_problems() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let device = enrol(&t, &parent).await;
    let now = chrono::Utc::now().timestamp();
    let today = chrono::Utc::now().date_naive().to_string();

    let (status, body, _) = t
        .call(
            "POST",
            "/api/device/report",
            Some(&device),
            Some(json!({
                "device_time": now,
                "usage": [{"day": today, "seconds": {"Games": 1800}}],
                "events": [{"at": now, "message": "service started"}]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!((body["server_time"].as_i64().unwrap() - now).abs() < 5);

    let (_, usage, _) = t.call("GET", "/api/usage", Some(&him), None).await;
    assert_eq!(usage[0]["group"], "Games");
    assert_eq!(usage[0]["seconds"], 1800);
    assert_eq!(usage[0]["device"], "PC");

    // The count going down and the clock being off are both flagged.
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(json!({
            "device_time": now + 3 * 3600,
            "usage": [{"day": today, "seconds": {"Games": 600}}]
        })),
    )
    .await;
    let (_, usage, _) = t.call("GET", "/api/usage", Some(&him), None).await;
    assert_eq!(usage[0]["seconds"], 1800, "the higher count is kept");
    // Still lower a minute later, as while a device catches up: said once.
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(json!({
            "device_time": now + 3 * 3600,
            "usage": [{"day": today, "seconds": {"Games": 660}}]
        })),
    )
    .await;

    let (_, events, _) = t.call("GET", "/api/events", Some(&him), None).await;
    let messages: Vec<&str> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["message"].as_str().unwrap())
        .collect();
    assert!(messages.contains(&"service started"), "{messages:?}");
    assert!(
        messages
            .iter()
            .any(|m| m.starts_with("clock is 180 minutes ahead")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.contains("went down from 30 to 10 minutes")),
        "{messages:?}"
    );

    // Recounted under new rules: a lower total is taken, without alarm.
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(json!({
            "device_time": now + 3 * 3600,
            "usage": [{"day": today, "seconds": {"Games": 300}, "recounts": 1}]
        })),
    )
    .await;
    let (_, usage, _) = t.call("GET", "/api/usage", Some(&him), None).await;
    assert_eq!(usage[0]["seconds"], 300, "a recounted day may go down");
    let (_, events, _) = t.call("GET", "/api/events", Some(&him), None).await;
    let downs = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["message"].as_str().unwrap().contains("went down"))
        .count();
    assert_eq!(downs, 1, "only the unexplained drop is flagged");

    // Still off: no second clock event. Back in tolerance: one more.
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(json!({"device_time": now + 3 * 3600})),
    )
    .await;
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(json!({"device_time": now})),
    )
    .await;
    let (_, events, _) = t.call("GET", "/api/events", Some(&him), None).await;
    let clock_events = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["message"].as_str().unwrap().starts_with("clock is"))
        .count();
    assert_eq!(clock_events, 2);
}

#[tokio::test]
async fn reports_answer_with_the_name_and_the_other_devices_usage() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let pc = enrol(&t, &parent).await;
    let (_, laptop, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(&parent),
            Some(json!({"name": "Laptop"})),
        )
        .await;
    let laptop = format!("device:{}", laptop["token"].as_str().unwrap());
    let now = chrono::Utc::now().timestamp();

    let report = async |device: &str, day: &str, games: u64, video: u64| {
        t.call(
            "POST",
            "/api/device/report",
            Some(device),
            Some(json!({
                "device_time": now,
                "usage": [{"day": day, "seconds": {"Games": games, "Video": video}}]
            })),
        )
        .await
    };
    report(&laptop, "2026-12-03", 999, 999).await;
    report(&laptop, "2026-12-04", 600, 0).await;
    let (status, body, _) = report(&pc, "2026-12-04", 1200, 60).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["device"], "PC");
    assert_eq!(
        body["others"],
        json!({"day": "2026-12-04", "seconds": {"Games": 600, "Video": 0}}),
        "only the other devices, only that day"
    );

    let (_, body, _) = report(&laptop, "2026-12-04", 900, 0).await;
    assert_eq!(body["device"], "Laptop");
    assert_eq!(
        body["others"]["seconds"],
        json!({"Games": 1200, "Video": 60})
    );

    // Nothing reported, nothing to compare with.
    let (_, body, _) = t
        .call(
            "POST",
            "/api/device/report",
            Some(&pc),
            Some(json!({"device_time": now})),
        )
        .await;
    assert_eq!(body["others"], Value::Null);
}

#[tokio::test]
async fn reports_store_time_per_program() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let pc = enrol(&t, &parent).await;
    let now = chrono::Utc::now().timestamp();
    let report = async |apps: Value| {
        t.call(
            "POST",
            "/api/device/report",
            Some(&pc),
            Some(json!({
                "device_time": now,
                "usage": [{"day": "2026-12-04", "seconds": {}, "apps": apps}]
            })),
        )
        .await
        .0
    };
    assert_eq!(
        report(json!({"firefox": 600, "Game.exe": 60})).await,
        StatusCode::OK
    );
    // Lower numbers don't replace higher ones.
    assert_eq!(
        report(json!({"firefox": 30, "Game.exe": 120})).await,
        StatusCode::OK
    );

    let (status, apps, _) = t
        .call(
            "GET",
            "/api/apps?from=2026-12-01&to=2026-12-31",
            Some(&him),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        apps,
        json!([
            {"device": "PC", "day": "2026-12-04", "app": "Game.exe", "group": null, "seconds": 120},
            {"device": "PC", "day": "2026-12-04", "app": "firefox", "group": null, "seconds": 600},
        ])
    );

    let too_many: serde_json::Map<String, Value> = (0..=pact_core::MAX_APPS_PER_DAY)
        .map(|i| (format!("app{i}"), json!(1)))
        .collect();
    assert_eq!(
        report(Value::Object(too_many)).await,
        StatusCode::BAD_REQUEST
    );
    let long_name = "x".repeat(pact_core::MAX_APP_NAME + 1);
    assert_eq!(
        report(json!({ long_name: 1 })).await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn health_answers_without_logging_in() {
    let t = Test::new();
    let (status, body, _) = t.call("GET", "/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
}

#[tokio::test]
async fn approver_can_add_users_with_decent_passwords() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let (status, _, _) = t
        .call(
            "POST",
            "/api/users",
            Some(&parent),
            Some(json!({"name": "other", "password": "short", "role": "member"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = t
        .call(
            "POST",
            "/api/users",
            Some(&parent),
            Some(json!({"name": "him", "password": PASSWORD, "role": "member"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _, _) = t
        .call(
            "POST",
            "/api/users",
            Some(&parent),
            Some(json!({"name": "other", "password": PASSWORD, "role": "member"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, users, _) = t.call("GET", "/api/users", Some(&parent), None).await;
    assert_eq!(users.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn members_can_change_their_own_password() {
    let t = Test::new();
    let him = t.login("him").await;
    let (status, _, _) = t
        .call(
            "POST",
            "/api/me/password",
            Some(&him),
            Some(json!({"current": "wrong password", "new": "another long one"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = t
        .call(
            "POST",
            "/api/me/password",
            Some(&him),
            Some(json!({"current": PASSWORD, "new": "another long one"})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = t
        .call(
            "POST",
            "/api/login",
            None,
            Some(json!({"name": "him", "password": "another long one"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

// ------------------------------------------------------------ notifications

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::elliptic_curve::sec1::ToEncodedPoint as _;

/// A browser: its push address and keys, as the Push API gives them.
struct Browser {
    endpoint: String,
    secret: p256::SecretKey,
    auth: [u8; 16],
}

impl Browser {
    fn new(n: u8) -> Browser {
        Browser {
            endpoint: format!("https://push.example.org/browser-{n}"),
            secret: p256::SecretKey::from_slice(&[n; 32]).unwrap(),
            auth: [n; 16],
        }
    }

    fn subscription(&self) -> Value {
        let public = self.secret.public_key().to_encoded_point(false);
        json!({
            "endpoint": self.endpoint,
            "keys": {
                "p256dh": URL_SAFE_NO_PAD.encode(public.as_bytes()),
                "auth": URL_SAFE_NO_PAD.encode(self.auth),
            },
            "label": "Firefox on Linux",
        })
    }

    /// What the service worker would get.
    fn read(&self, sent: &Sent) -> Value {
        let auth = web_push_native::Auth::clone_from_slice(&self.auth);
        let plain =
            web_push_native::decrypt(sent.request.body().clone(), &self.secret, &auth).unwrap();
        serde_json::from_slice(&plain).unwrap()
    }
}

impl Test {
    async fn subscribe(&self, who: &str, browser: &Browser) -> i64 {
        let (status, body, _) = self
            .call("POST", "/api/push", Some(who), Some(browser.subscription()))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["id"].as_i64().unwrap()
    }

    /// Waits for `count` push requests in all, sent from a background thread.
    async fn sent(&self, count: usize) -> std::sync::MutexGuard<'_, Vec<Sent>> {
        for _ in 0..200 {
            if self.sent.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let sent = self.sent.lock().unwrap();
        assert_eq!(sent.len(), count, "push requests sent");
        sent
    }

    /// Makes sure nothing more goes out.
    async fn no_more_than(&self, count: usize) {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(self.sent.lock().unwrap().len(), count, "push requests sent");
    }
}

#[tokio::test]
async fn push_subscriptions_are_checked_and_private() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;

    let mut bad = Browser::new(1).subscription();
    bad["endpoint"] = json!("https://192.168.1.1/push");
    let (status, _, _) = t.call("POST", "/api/push", Some(&him), Some(bad)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = t
        .call(
            "POST",
            "/api/push",
            None,
            Some(Browser::new(1).subscription()),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let his = t.subscribe(&him, &Browser::new(1)).await;
    let (_, list, _) = t.call("GET", "/api/push", Some(&him), None).await;
    // 65 bytes, base64url: the key browsers subscribe with.
    assert_eq!(list["public_key"].as_str().unwrap().len(), 87);
    assert_eq!(list["subscriptions"][0]["topics"], json!(["requests"]));
    assert_eq!(list["subscriptions"][0]["label"], "Firefox on Linux");

    let (_, list, _) = t.call("GET", "/api/push", Some(&parent), None).await;
    assert_eq!(list["subscriptions"], json!([]));
    assert_eq!(list["default_topics"], json!(["problems", "requests"]));
    for (method, path, body) in [
        (
            "PUT",
            format!("/api/push/{his}"),
            Some(json!({"topics": []})),
        ),
        ("DELETE", format!("/api/push/{his}"), None),
        ("POST", format!("/api/push/{his}/test"), None),
    ] {
        let (status, _, _) = t.call(method, &path, Some(&parent), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
    }

    let (status, _, _) = t
        .call(
            "PUT",
            &format!("/api/push/{his}"),
            Some(&him),
            Some(json!({"topics": ["limits", "requests"]})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list, _) = t.call("GET", "/api/push", Some(&him), None).await;
    assert_eq!(
        list["subscriptions"][0]["topics"],
        json!(["limits", "requests"])
    );

    // A test reaches only that browser, readable by it alone.
    let (status, _, _) = t
        .call("POST", &format!("/api/push/{his}/test"), Some(&him), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    {
        let sent = t.sent(1).await;
        assert_eq!(sent[0].endpoint, "https://push.example.org/browser-1");
        let headers = sent[0].request.headers();
        assert!(
            headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("vapid t=")
        );
        assert_eq!(headers["content-encoding"], "aes128gcm");
        assert_eq!(
            Browser::new(1).read(&sent[0])["body"],
            "Notifications work here."
        );
    }

    let (status, _, _) = t
        .call("DELETE", &format!("/api/push/{his}"), Some(&him), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list, _) = t.call("GET", "/api/push", Some(&him), None).await;
    assert_eq!(list["subscriptions"], json!([]));
}

#[tokio::test]
async fn requests_notify_approvers_and_decisions_notify_whoever_asked() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    t.call("PUT", "/api/config", Some(&parent), Some(rules(60)))
        .await;
    let parents_phone = Browser::new(1);
    let his_phone = Browser::new(2);
    t.subscribe(&parent, &parents_phone).await;
    t.subscribe(&him, &his_phone).await;

    let (_, request, _) = t
        .call(
            "POST",
            "/api/requests",
            Some(&him),
            Some(json!({"rules": rules(90), "note": "exam week is over"})),
        )
        .await;
    let id = request["id"].as_i64().unwrap();
    {
        let sent = t.sent(1).await;
        assert_eq!(sent[0].endpoint, parents_phone.endpoint);
        let message = parents_phone.read(&sent[0]);
        assert_eq!(message["title"], "him asks for a change");
        assert_eq!(message["body"], "exam week is over");
        assert_eq!(message["url"], "/requests");
    }

    t.call(
        "POST",
        &format!("/api/requests/{id}/approve"),
        Some(&parent),
        Some(json!({"note": "enjoy"})),
    )
    .await;
    {
        let sent = t.sent(2).await;
        assert_eq!(sent[1].endpoint, his_phone.endpoint);
        let message = his_phone.read(&sent[1]);
        assert_eq!(message["title"], "Your request was approved");
        assert_eq!(message["body"], "parent: enjoy");
    }

    // An approver's own changes need no notification.
    t.call("PUT", "/api/config", Some(&parent), Some(rules(30)))
        .await;
    t.no_more_than(2).await;
}

#[tokio::test]
async fn device_problems_and_fresh_limits_notify_who_asked_for_them() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let device = enrol(&t, &parent).await;
    let phone = Browser::new(1);
    let id = t.subscribe(&parent, &phone).await;
    let report = |events: Value| json!({"device_time": chrono::Utc::now().timestamp(), "usage": [], "events": events});
    let now = chrono::Utc::now().timestamp();

    // Problems by default, limits not.
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(report(json!([
            {"at": now, "message": "Pact started, rules version 1"},
            {"at": now, "kind": "problem", "message": "Pact stopped: asked to stop (systemctl stop or kill)"},
            {"at": now, "kind": "limit", "message": "Games: 5 minutes left today."},
        ]))),
    )
    .await;
    {
        let sent = t.sent(1).await;
        let message = phone.read(&sent[0]);
        assert_eq!(message["title"], "PC");
        assert_eq!(
            message["body"],
            "Pact stopped: asked to stop (systemctl stop or kill)"
        );
    }
    let (_, events, _) = t.call("GET", "/api/events", Some(&parent), None).await;
    let kinds: Vec<&str> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.iter().filter(|k| **k == "problem").count(), 1);
    assert_eq!(kinds.iter().filter(|k| **k == "limit").count(), 1);

    // With limits on: a stale notice stays quiet, a fresh one is sent.
    t.call(
        "PUT",
        &format!("/api/push/{id}"),
        Some(&parent),
        Some(json!({"topics": ["limits"]})),
    )
    .await;
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(report(json!([
            {"at": now - 3600, "kind": "limit", "message": "Games: today's limit is reached."},
        ]))),
    )
    .await;
    t.no_more_than(1).await;
    t.call(
        "POST",
        "/api/device/report",
        Some(&device),
        Some(report(json!([
            {"at": now, "kind": "limit", "message": "Games: 1 minute left today."},
        ]))),
    )
    .await;
    {
        let sent = t.sent(2).await;
        let message = phone.read(&sent[1]);
        assert_eq!(message["body"], "Games: 1 minute left today.");
        // The device enrolled by the parent is hers: the button opens her
        // Today page with more time for that group.
        assert_eq!(message["action"]["title"], "More time…");
        assert_eq!(message["action"]["url"], "/?user=1&more=Games");
    }
}

#[tokio::test]
async fn browsers_that_unsubscribed_are_forgotten() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let mut browser = Browser::new(1);
    browser.endpoint = "https://push.example.org/gone".into();
    let id = t.subscribe(&parent, &browser).await;
    t.call("POST", &format!("/api/push/{id}/test"), Some(&parent), None)
        .await;
    drop(t.sent(1).await);
    for _ in 0..100 {
        let (_, list, _) = t.call("GET", "/api/push", Some(&parent), None).await;
        if list["subscriptions"] == json!([]) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the subscription is still there");
}

impl Test {
    /// A login as if forwarded by the reverse proxy for `address`.
    async fn login_from(&self, address: &str, name: &str, password: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri("/api/login")
            .header("x-forwarded-for", address)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"name": name, "password": password}).to_string(),
            ))
            .unwrap();
        let response = router(self.state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test]
async fn guessing_passwords_is_slowed_down_and_reported() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let phone = Browser::new(7);
    t.subscribe(&parent, &phone).await;

    for _ in 0..5 {
        let (status, _) = t.login_from("203.0.113.9", "him", "not his password").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // Now even the right password waits, from that address.
    let (status, body) = t.login_from("203.0.113.9", "him", PASSWORD).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body["error"],
        "Too many wrong passwords: try again in 15 minutes."
    );
    // Not from elsewhere, and not for other accounts.
    let (status, _) = t.login_from("198.51.100.4", "him", PASSWORD).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = t.login_from("203.0.113.9", "parent", PASSWORD).await;
    assert_eq!(status, StatusCode::OK);

    let sent = t.sent(1).await;
    let message = phone.read(&sent[0]);
    assert_eq!(message["title"], "Wrong passwords for him");
}

#[tokio::test]
async fn guessing_names_that_dont_exist_reports_nothing() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let phone = Browser::new(8);
    t.subscribe(&parent, &phone).await;
    for _ in 0..5 {
        t.login_from("203.0.113.9", "nobody", "whatever it is")
            .await;
    }
    let (status, _) = t.login_from("203.0.113.9", "nobody", "whatever").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    t.no_more_than(0).await;
}

#[tokio::test]
async fn devices_follow_their_persons_rules_and_share_only_their_budgets() {
    let t = Test::new();
    let parent = t.login("parent").await;
    t.call("PUT", "/api/config", Some(&parent), Some(rules(60)))
        .await; // version 1, the parent's, and 2, his with the same group
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(rules(120)))
        .await; // version 3, his

    let add = |name: &'static str, user: i64| {
        let t = &t;
        let parent = parent.clone();
        async move {
            let (status, body, _) = t
                .call(
                    "POST",
                    "/api/devices",
                    Some(&parent),
                    Some(json!({"name": name, "user": user})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            (
                body["id"].as_i64().unwrap(),
                format!("device:{}", body["token"].as_str().unwrap()),
            )
        }
    };
    let (_, her_laptop) = add("Her laptop", 1).await;
    let (his_pc_id, his_pc) = add("His PC", 2).await;
    let (_, his_phone) = add("His phone", 2).await;

    let fetch = |token: String| {
        let t = &t;
        async move {
            let (status, body, _) = t
                .call("GET", "/api/device/config?have=0", Some(&token), None)
                .await;
            assert_eq!(status, StatusCode::OK);
            verify_config(&t.public, &body.to_string()).unwrap()
        }
    };
    assert_eq!(fetch(her_laptop.clone()).await.version, 1);
    let his = fetch(his_pc.clone()).await;
    assert_eq!(his.version, 3);
    assert_eq!(his.limits.groups[0].daily_minutes, 120);

    // Shared budgets: only his own devices count for his phone.
    let day = chrono::Utc::now().date_naive().to_string();
    let report = |token: String, seconds: u64| {
        let t = &t;
        let day = day.clone();
        async move {
            let (status, body, _) = t
                .call(
                    "POST",
                    "/api/device/report",
                    Some(&token),
                    Some(json!({
                        "device_time": chrono::Utc::now().timestamp(),
                        "usage": [{"day": day, "seconds": {"Games": seconds}}],
                        "events": [],
                    })),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }
    };
    report(her_laptop.clone(), 3000).await;
    report(his_pc.clone(), 600).await;
    let answer = report(his_phone.clone(), 60).await;
    assert_eq!(answer["others"]["seconds"]["Games"], 600);

    let (_, devices, _) = t.call("GET", "/api/devices", Some(&parent), None).await;
    assert_eq!(devices[1]["user"], "him");

    // Moving his PC to her: her rules again, as a newer version.
    let (status, _, _) = t
        .call(
            "PUT",
            &format!("/api/devices/{his_pc_id}"),
            Some(&parent),
            Some(json!({"user": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body, _) = t
        .call("GET", "/api/device/config?have=3", Some(&his_pc), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let moved = verify_config(&t.public, &body.to_string()).unwrap();
    assert_eq!(moved.version, 4);
    assert_eq!(moved.limits.groups[0].daily_minutes, 60);
    let answer = report(his_phone.clone(), 60).await;
    assert!(answer["others"]["seconds"]["Games"].is_null(), "{answer}");

    // Devices update themselves unless held at their build.
    assert_eq!(answer["updates"], true);
    let phone_id = devices[2]["id"].as_i64().unwrap();
    let (status, _, _) = t
        .call(
            "PUT",
            &format!("/api/devices/{phone_id}"),
            Some(&parent),
            Some(json!({"auto_update": false})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let answer = report(his_phone, 60).await;
    assert_eq!(answer["updates"], false);
    let (_, devices, _) = t.call("GET", "/api/devices", Some(&parent), None).await;
    assert_eq!(devices[2]["auto_update"], false);
    assert_eq!(devices[1]["auto_update"], true);
    assert_eq!(devices[2]["user"], "him", "the owner is unchanged");
}

#[tokio::test]
async fn more_time_reaches_the_persons_devices_for_that_day() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let (_, body, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(&parent),
            Some(json!({"name": "His PC", "user": 2})),
        )
        .await;
    let pc = format!("device:{}", body["token"].as_str().unwrap());
    let day = chrono::Utc::now().date_naive().to_string();

    let give = |who: String, body: Value| {
        let t = &t;
        async move {
            t.call("POST", "/api/extensions", Some(&who), Some(body))
                .await
        }
    };
    let (status, _, _) = give(
        him.clone(),
        json!({"day": day, "group": "Games", "minutes": 30}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no allowance yet");
    let (status, _, _) = give(
        him.clone(),
        json!({"user": 1, "day": day, "group": "Games", "minutes": 5}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only for himself");
    let (status, _, _) = give(
        parent.clone(),
        json!({"user": 2, "day": day, "group": "Games", "minutes": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for minutes in [30, 15] {
        let (status, _, _) = give(
            parent.clone(),
            json!({"user": 2, "day": day, "group": "Games", "minutes": minutes, "note": "homework done"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    // Her own: not his.
    give(
        parent.clone(),
        json!({"day": day, "group": "Games", "minutes": 60}),
    )
    .await;

    let (_, answer, _) = t
        .call(
            "POST",
            "/api/device/report",
            Some(&pc),
            Some(json!({
                "device_time": chrono::Utc::now().timestamp(),
                "usage": [{"day": day, "seconds": {"Games": 60}}],
                "events": [],
            })),
        )
        .await;
    assert_eq!(answer["extra"]["seconds"]["Games"], 45 * 60, "{answer}");

    let (_, list, _) = t
        .call("GET", "/api/extensions?user=2", Some(&him), None)
        .await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["by"], "parent");
    assert_eq!(list[0]["note"], "homework done");

    // Taking time away: only approvers, not night mode.
    let (status, _, _) = give(
        him.clone(),
        json!({"day": day, "group": "Games", "minutes": -15}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "he can't take time away");
    let (status, _, _) = give(
        parent.clone(),
        json!({"user": 2, "day": day, "group": pact_core::NIGHT_DELAY, "minutes": -30}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for (group, minutes) in [("Games", -60), ("Video", -15)] {
        let (status, _, _) = give(
            parent.clone(),
            json!({"user": 2, "day": day, "group": group, "minutes": minutes}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (_, answer, _) = t
        .call(
            "POST",
            "/api/device/report",
            Some(&pc),
            Some(json!({
                "device_time": chrono::Utc::now().timestamp(),
                "usage": [{"day": day, "seconds": {"Games": 60}}],
                "events": [],
            })),
        )
        .await;
    // 45 given, 60 taken: 15 less, and nothing extra.
    assert_eq!(answer["extra"]["seconds"]["Games"], 0, "{answer}");
    assert_eq!(answer["less"]["seconds"]["Games"], 15 * 60, "{answer}");
    assert_eq!(answer["less"]["seconds"]["Video"], 15 * 60, "{answer}");
}

#[tokio::test]
async fn time_taken_that_runs_into_night_mode_moves_it_along_once() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let local = chrono::Utc::now()
        .with_timezone(&chrono_tz::Europe::Paris)
        .naive_local();
    let night_in = |minutes: i64| {
        let start = local + chrono::Duration::minutes(minutes);
        let end = start + chrono::Duration::hours(3);
        let mut rules = rules(60);
        rules["night"]["windows"] = json!([{
            "days": ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
            "start": start.format("%H:%M").to_string(),
            "end": end.format("%H:%M").to_string(),
        }]);
        rules
    };
    t.call(
        "PUT",
        "/api/users/2/allowance",
        Some(&parent),
        Some(json!({"daily_minutes": 60})),
    )
    .await;
    let (_, body, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(&parent),
            Some(json!({"name": "PC", "user": 2})),
        )
        .await;
    let pc = format!("device:{}", body["token"].as_str().unwrap());
    // The budget day, which starts at 04:00: the night delay is for the
    // night that starts during it.
    let today = (local - chrono::Duration::hours(4)).date();
    // From 02:00 the nights below would start after 04:00, so on the next
    // budget day. The server's clock can't be set, so there's nothing to test.
    let hour = chrono::Timelike::hour(&local.time());
    if (2..4).contains(&hour) {
        return;
    }
    let take = async |minutes: u32| {
        let body = json!({"day": today, "group": "Games", "minutes": minutes});
        let (status, _, _) = t
            .call("POST", "/api/extensions", Some(&him), Some(body))
            .await;
        assert_eq!(status, StatusCode::OK);
    };
    let report = async || {
        let body = json!({
            "device_time": chrono::Utc::now().timestamp(),
            "usage": [{"day": today, "seconds": {}}],
        });
        t.call("POST", "/api/device/report", Some(&pc), Some(body))
            .await
            .1
    };

    // Night mode is 3 hours away, and Games' 60 + 15 minutes end long before:
    // only Games gets the time.
    t.call(
        "PUT",
        "/api/config?user=2",
        Some(&parent),
        Some(night_in(180)),
    )
    .await;
    take(15).await;
    let answer = report().await;
    assert_eq!(answer["extra"]["seconds"], json!({"Games": 900}));
    // His devices know when he took it, for sessions.
    assert_eq!(answer["taken"]["grants"][0]["group"], "Games");
    assert_eq!(answer["taken"]["grants"][0]["seconds"], 900);

    // 30 minutes away: the 60 + 35 minutes would run well into it, so night
    // mode moves along by the 20 taken, from the same allowance.
    t.call(
        "PUT",
        "/api/config?user=2",
        Some(&parent),
        Some(night_in(30)),
    )
    .await;
    take(20).await;
    let answer = report().await;
    assert_eq!(
        answer["extra"]["seconds"],
        json!({"Games": 2100, "Night mode": 1200})
    );
    assert_eq!(answer["taken"]["grants"].as_array().unwrap().len(), 2);
    // The day the grants were for: the server's own today is French time,
    // a day apart from UTC's for an hour each night.
    let (_, allowance, _) = t
        .call(
            "GET",
            &format!("/api/allowance?day={today}"),
            Some(&him),
            None,
        )
        .await;
    assert_eq!(allowance["used_minutes"], 35);

    // 100 minutes away, 20 of them already moved: Games' 60 + 45 minutes end
    // about 5 minutes into it, so only those.
    t.call(
        "PUT",
        "/api/config?user=2",
        Some(&parent),
        Some(night_in(80)),
    )
    .await;
    take(10).await;
    let night = report().await["extra"]["seconds"]["Night mode"]
        .as_i64()
        .unwrap();
    // The night's start is given to the minute.
    assert!((1500..=1560).contains(&night), "{night}");
}

#[tokio::test]
async fn members_take_more_time_from_their_daily_allowance() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let phone = Browser::new(1);
    t.subscribe(&parent, &phone).await;
    let today = chrono::Utc::now().date_naive();
    let take = |minutes: u32, day: chrono::NaiveDate| {
        let t = &t;
        let him = him.clone();
        async move {
            t.call(
                "POST",
                "/api/extensions",
                Some(&him),
                Some(json!({"day": day, "group": "Games", "minutes": minutes, "note": "one more match"})),
            )
            .await
        }
    };

    let (status, _, _) = t
        .call(
            "PUT",
            "/api/users/2/allowance",
            Some(&him),
            Some(json!({"daily_minutes": 600})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "he can't set his own");
    let (status, _, _) = t
        .call(
            "PUT",
            "/api/users/2/allowance",
            Some(&parent),
            Some(json!({"daily_minutes": 45})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    assert_eq!(take(30, today).await.0, StatusCode::OK);
    let (status, body, _) = take(30, today).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("15 minutes left"));
    let (status, _, _) = take(15, today + chrono::Duration::days(5)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "today only");
    // The allowance is per day: tomorrow has its own.
    let tomorrow = today + chrono::Duration::days(1);
    let (_, tomorrows, _) = t
        .call(
            "GET",
            &format!("/api/allowance?day={tomorrow}"),
            Some(&him),
            None,
        )
        .await;
    assert_eq!(tomorrows["left_minutes"], 45);
    assert_eq!(take(15, today).await.0, StatusCode::OK);

    // Time the parent gives doesn't use his allowance.
    t.call(
        "POST",
        "/api/extensions",
        Some(&parent),
        Some(json!({"user": 2, "day": today, "group": "Games", "minutes": 60})),
    )
    .await;
    // The day the grants were for: the server's own today is French time,
    // a day apart from UTC's for an hour each night.
    let (_, allowance, _) = t
        .call(
            "GET",
            &format!("/api/allowance?day={today}"),
            Some(&him),
            None,
        )
        .await;
    assert_eq!(allowance["daily_minutes"], 45);
    assert_eq!(allowance["used_minutes"], 45);
    assert_eq!(allowance["left_minutes"], 0);

    // The parent is told each time he takes some.
    let sent = t.sent(2).await;
    let mut titles: Vec<String> = sent
        .iter()
        .map(|s| phone.read(s)["title"].as_str().unwrap().to_owned())
        .collect();
    titles.sort();
    assert_eq!(
        titles,
        [
            "him took 15 more minutes for Games",
            "him took 30 more minutes for Games"
        ]
    );
    assert_eq!(phone.read(&sent[0])["body"], "one more match");
}

#[tokio::test]
async fn groups_are_shared_but_limits_are_each_persons() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let groups = async |user: i64| {
        let path = format!("/api/config?user={user}");
        let (_, body, _) = t.call("GET", &path, Some(&parent), None).await;
        (
            body["version"].as_i64().unwrap(),
            body["rules"]["limits"]["groups"].clone(),
        )
    };
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(rules(60)))
        .await;
    // Hers has the group too, only counted.
    let (_, hers) = groups(1).await;
    assert_eq!(hers[0]["name"], "Games");
    assert_eq!(hers[0]["apps"], json!(["Game.exe"]));
    assert_eq!(hers[0]["daily_minutes"], pact_core::NO_LIMIT);

    // He asks for a program to be added, from the rules as they are now.
    let mut his = rules(60);
    his["limits"]["groups"][0]["apps"] = json!(["Game.exe", "his.exe"]);
    let (_, body, _) = t
        .call(
            "POST",
            "/api/requests",
            Some(&him),
            Some(json!({"rules": his})),
        )
        .await;
    let request = body["id"].as_i64().unwrap();

    // Meanwhile she renames the group and adds another program, on her side.
    let (version, _) = groups(1).await;
    let mut mine = rules(45);
    mine["limits"]["groups"] = json!([
        {"name": "Play", "apps": ["Game.exe", "hers.exe"], "daily_minutes": 45},
    ]);
    let path = format!("/api/config?base={version}");
    let (status, _, _) = t.call("PUT", &path, Some(&parent), Some(mine)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, his) = groups(2).await;
    assert_eq!(his[0]["name"], "Play");
    assert_eq!(his[0]["daily_minutes"], 60, "his limit is his own");

    // Approving his older request adds to that, undoing nothing.
    let path = format!("/api/requests/{request}/approve");
    let (status, _, _) = t.call("POST", &path, Some(&parent), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    for (user, minutes) in [(1, 45), (2, 60)] {
        let (_, groups) = groups(user).await;
        assert_eq!(groups.as_array().unwrap().len(), 1);
        assert_eq!(groups[0]["name"], "Play");
        assert_eq!(
            groups[0]["apps"],
            json!(["Game.exe", "hers.exe", "his.exe"])
        );
        assert_eq!(groups[0]["daily_minutes"], minutes);
    }

    // A change of limits only is for one person.
    let (before, _) = groups(1).await;
    let (_, mut his) = groups(2).await;
    his[0]["daily_minutes"] = json!(10);
    let mut change = rules(10);
    change["limits"]["groups"] = his;
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(change))
        .await;
    assert_eq!(groups(1).await.0, before);

    // Someone new gets the groups too.
    let (_, body, _) = t
        .call(
            "POST",
            "/api/users",
            Some(&parent),
            Some(json!({"name": "new", "password": PASSWORD, "role": "member"})),
        )
        .await;
    let (_, theirs) = groups(body["id"].as_i64().unwrap()).await;
    assert_eq!(theirs[0]["name"], "Play");
}

#[tokio::test]
async fn websites_are_private_and_sorted_by_their_owner() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let mut all = rules(60);
    all["limits"]["groups"] = json!([
        {"name": "Games", "apps": ["Game.exe"], "daily_minutes": 60},
        {"name": "Music", "apps": ["spotify.exe"], "daily_minutes": pact_core::NO_LIMIT},
        {"name": "Work", "apps": ["wikipedia.org"], "daily_minutes": pact_core::NO_LIMIT, "public": true},
    ]);
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(all))
        .await;
    let (_, body, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(&parent),
            Some(json!({"name": "PC", "user": 2})),
        )
        .await;
    let pc = format!("device:{}", body["token"].as_str().unwrap());
    let report = async || {
        let body = json!({
            "device_time": chrono::Utc::now().timestamp(),
            "usage": [{"day": "2026-12-04", "seconds": {}, "apps":
                {"secret.com": 60, "other.org": 30, "wikipedia.org": 600, "Game.exe": 90}}],
        });
        t.call("POST", "/api/device/report", Some(&pc), Some(body))
            .await
            .1
    };
    report().await;
    let apps = async |who: &str| -> Vec<(String, Option<String>, i64)> {
        let path = "/api/apps?from=2026-12-01&to=2026-12-31&user=2";
        let (_, body, _) = t.call("GET", path, Some(who), None).await;
        body.as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["app"].as_str().unwrap().to_owned(),
                    r["group"].as_str().map(str::to_owned),
                    r["seconds"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    let row = |app: &str, group: Option<&str>, seconds| {
        (app.to_owned(), group.map(str::to_owned), seconds)
    };
    let seen = apps(&parent).await;
    assert!(seen.contains(&row("(websites)", None, 90)), "{seen:?}");
    assert!(seen.contains(&row("wikipedia.org", Some("Work"), 600)));
    assert!(seen.contains(&row("Game.exe", Some("Games"), 90)));
    assert_eq!(seen.len(), 3);
    assert!(apps(&him).await.contains(&row("secret.com", None, 60)));

    let sort = async |who: &str, site: &str, group: Value| {
        let body = json!({"site": site, "group": group});
        t.call("PUT", "/api/my-sites", Some(who), Some(body))
            .await
            .0
    };
    assert_eq!(
        sort(&him, "secret.com", json!("Games")).await,
        StatusCode::NO_CONTENT
    );
    // Not into groups without a limit, nor out of where the rules put it.
    for (site, group, status) in [
        ("other.org", "Work", StatusCode::BAD_REQUEST),
        ("other.org", "Music", StatusCode::BAD_REQUEST),
        ("other.org", "Nope", StatusCode::BAD_REQUEST),
        ("Game.exe", "Games", StatusCode::BAD_REQUEST),
        ("wikipedia.org", "Games", StatusCode::CONFLICT),
    ] {
        assert_eq!(
            sort(&him, site, json!(group)).await,
            status,
            "{site} {group}"
        );
    }
    assert!(
        apps(&him)
            .await
            .contains(&row("secret.com", Some("Games"), 60))
    );
    let seen = apps(&parent).await;
    assert!(
        seen.contains(&row("(websites)", Some("Games"), 60)),
        "{seen:?}"
    );
    assert!(seen.contains(&row("(websites)", None, 30)));

    // His devices are told; nobody else is, anywhere.
    assert_eq!(report().await["sites"], json!({"secret.com": "Games"}));
    for path in ["/api/names", "/api/config?user=2", "/api/events?user=2"] {
        let (_, body, _) = t.call("GET", path, Some(&parent), None).await;
        let text = body.to_string();
        assert!(
            !text.contains("secret") && !text.contains("other.org"),
            "{path}: {text}"
        );
    }
    let (_, names, _) = t.call("GET", "/api/names", Some(&him), None).await;
    assert!(names.to_string().contains("secret.com"));

    // Devices never hear about "public": older ones would refuse the rules.
    let (_, signed, _) = t
        .call("GET", "/api/device/config?have=0", Some(&pc), None)
        .await;
    let config = verify_config(&t.public, &signed.to_string()).unwrap();
    assert!(!config.limits.groups.iter().any(|g| g.public));

    // Once its group loses its limit, the website no longer counts there.
    let mut free = rules(60);
    free["limits"]["groups"] = json!([
        {"name": "Games", "apps": ["Game.exe"], "daily_minutes": pact_core::NO_LIMIT},
    ]);
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(free))
        .await;
    assert_eq!(report().await["sites"], json!({}));
}

#[tokio::test]
async fn groups_from_before_they_were_shared_are_shared_once() {
    let t = Test::new();
    let parent = t.login("parent").await;
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(rules(60)))
        .await;
    let db = t.state.db();
    db.execute("DELETE FROM configs WHERE user_id = 1", [])
        .unwrap();
    pact_server::api::share_groups(&db, t.state.key()).unwrap();
    let (version, text, _) = db::latest_config(&db, 1).unwrap().unwrap();
    assert!(text.contains("Game.exe"), "{text}");
    pact_server::api::share_groups(&db, t.state.key()).unwrap();
    assert_eq!(db::highest_version(&db).unwrap(), version);
}

#[tokio::test]
async fn removing_a_group_is_logged() {
    let t = Test::new();
    let parent = t.login("parent").await;
    t.call("PUT", "/api/config?user=2", Some(&parent), Some(rules(60)))
        .await;
    let mut without = rules(60);
    without["limits"]["groups"] = json!([]);
    let (status, _, _) = t
        .call("PUT", "/api/config?user=2", Some(&parent), Some(without))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, events, _) = t
        .call("GET", "/api/events?user=2", Some(&parent), None)
        .await;
    assert_eq!(
        events[0]["message"],
        "parent removed the group Games for everyone: its programs no longer have a limit of their own"
    );
    assert!(events[0]["device"].is_null());
}

#[tokio::test]
async fn devices_get_the_household_time_zone_that_approvers_choose() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let pc = enrol(&t, &parent).await;
    let report = async || {
        let body = json!({"device_time": chrono::Utc::now().timestamp()});
        t.call("POST", "/api/device/report", Some(&pc), Some(body))
            .await
            .1
    };

    let answer = report().await;
    assert_eq!(answer["time_zone"]["name"], "Europe/Paris");
    let offset = answer["time_zone"]["offset"].as_i64().unwrap();
    assert!(offset == 3600 || offset == 7200, "{offset}");
    assert!(answer["time_zone"]["next"]["at"].is_i64());

    let change = |who: String, name: &str| {
        let t = &t;
        let body = json!({ "name": name });
        async move {
            t.call("PUT", "/api/time-zone", Some(&who), Some(body))
                .await
                .0
        }
    };
    assert_eq!(change(him.clone(), "UTC").await, StatusCode::FORBIDDEN);
    assert_eq!(
        change(parent.clone(), "Paris").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        change(parent.clone(), "America/New_York").await,
        StatusCode::OK
    );

    let answer = report().await;
    assert_eq!(answer["time_zone"]["name"], "America/New_York");
    let offset = answer["time_zone"]["offset"].as_i64().unwrap();
    assert!(offset == -5 * 3600 || offset == -4 * 3600, "{offset}");
    let (_, zone, _) = t.call("GET", "/api/time-zone", Some(&him), None).await;
    assert_eq!(zone["name"], "America/New_York");
}

#[tokio::test]
async fn approvers_name_what_devices_record() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let him = t.login("him").await;
    let pc = enrol(&t, &parent).await;
    let body = json!({
        "device_time": chrono::Utc::now().timestamp(),
        "usage": [{"day": "2026-12-04", "seconds": {}, "apps": {"com.sbs.diet": 120, "league.exe": 60}}]
    });
    t.call("POST", "/api/device/report", Some(&pc), Some(body))
        .await;

    let name = |who: String, name: &str, label: &str| {
        let t = &t;
        let body = json!({ "name": name, "label": label });
        async move { t.call("PUT", "/api/names", Some(&who), Some(body)).await.0 }
    };
    assert_eq!(
        name(him.clone(), "com.sbs.diet", "Diet").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        name(parent.clone(), "com.sbs.diet", "Diet").await,
        StatusCode::NO_CONTENT
    );
    // Names ignore case, and a new label replaces the old one.
    assert_eq!(
        name(parent.clone(), "COM.SBS.DIET", "Diet tracker").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        name(parent.clone(), "league.exe", &"x".repeat(81)).await,
        StatusCode::BAD_REQUEST
    );

    let (status, names, _) = t.call("GET", "/api/names", Some(&him), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names["recorded"], json!(["com.sbs.diet", "league.exe"]));
    assert_eq!(names["labels"], json!({"com.sbs.diet": "Diet tracker"}));

    // An empty name goes back to the built-in one.
    assert_eq!(
        name(parent.clone(), "com.sbs.diet", " ").await,
        StatusCode::NO_CONTENT
    );
    let (_, names, _) = t.call("GET", "/api/names", Some(&him), None).await;
    assert_eq!(names["labels"], json!({}));
}

#[tokio::test]
async fn devices_share_their_sessions_with_the_owners_other_devices() {
    let t = Test::new();
    let parent = t.login("parent").await;
    let pc = enrol(&t, &parent).await;
    let (_, body, _) = t
        .call(
            "POST",
            "/api/devices",
            Some(&parent),
            Some(json!({"name": "Phone"})),
        )
        .await;
    let phone = format!("device:{}", body["token"].as_str().unwrap());
    let now = chrono::Utc::now().timestamp();
    let report = |token: String, sessions: Value| {
        let t = &t;
        async move {
            t.call(
                "POST",
                "/api/device/report",
                Some(&token),
                Some(json!({
                    "device_time": now,
                    "usage": [{"day": "2026-12-04", "seconds": {}, "sessions": sessions}]
                })),
            )
            .await
        }
    };
    // The PC ended its first session of Games.
    let (status, _, _) = report(
        pc.clone(),
        json!({"Games": {"number": 1, "used": 2700, "ended": now}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The phone hears of it with its next answer.
    let (_, answer, _) = report(phone.clone(), json!({})).await;
    assert_eq!(answer["sessions"]["day"], "2026-12-04");
    assert_eq!(answer["sessions"]["groups"]["Games"]["number"], 1);
    assert_eq!(answer["sessions"]["groups"]["Games"]["ended"], now);
    // Not its own: the PC's answer leaves the PC out.
    let (_, answer, _) = report(pc.clone(), json!({})).await;
    assert_eq!(answer["sessions"]["groups"], json!({}));

    // The dashboard sees the furthest along.
    report(phone.clone(), json!({"Games": {"number": 2, "used": 300}})).await;
    let (_, sessions, _) = t
        .call("GET", "/api/sessions?day=2026-12-04", Some(&parent), None)
        .await;
    assert_eq!(sessions["groups"]["Games"]["number"], 2);
    assert_eq!(sessions["groups"]["Games"]["used"], 300);
}
