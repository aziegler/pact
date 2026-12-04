//! Runs the real API against an in-memory database.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use pact_core::{generate_key, verify_config};
use pact_server::auth::Role;
use pact_server::{AppState, Shared, db, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

struct Test {
    state: Shared,
    public: pact_core::signed_key::VerifyingKey,
}

impl Test {
    fn new() -> Test {
        let key = generate_key().unwrap();
        let public = key.verifying_key();
        let state = AppState::new(db::open_in_memory().unwrap(), key);
        {
            let db = state.db();
            db::add_user(&db, "parent", PASSWORD, Role::Approver).unwrap();
            db::add_user(&db, "him", PASSWORD, Role::Member).unwrap();
        }
        Test { state, public }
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
        ("GET", "/api/users", None),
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
    let (_, body, _) = t
        .call("PUT", "/api/config", Some(&parent), Some(rules(90)))
        .await;
    assert_eq!(body["version"], 2);

    let him = t.login("him").await;
    let (status, body, _) = t.call("GET", "/api/config", Some(&him), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], 2);
    assert_eq!(body["rules"]["limits"]["groups"][0]["daily_minutes"], 90);

    let (_, history, _) = t.call("GET", "/api/configs", Some(&him), None).await;
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert_eq!(history[0]["created_by"], "parent");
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
    t.call("PUT", "/api/config", Some(&parent), Some(rules(60)))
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
    assert_eq!(requests[0]["note"], "tournament this weekend");

    let approve = format!("/api/requests/{id}/approve");
    let (status, body, _) = t
        .call("POST", &approve, Some(&parent), Some(json!({"note": "ok"})))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], 2);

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
    t.call("PUT", "/api/config", Some(&parent), Some(rules(60)))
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
            {"device": "PC", "day": "2026-12-04", "app": "Game.exe", "seconds": 120},
            {"device": "PC", "day": "2026-12-04", "app": "firefox", "seconds": 600},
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
