use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use pact_core::signed_key::SigningKey;
use pact_core::{Config, Rules, sign_config};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{
    Approver, Device, MIN_PASSWORD, Role, SESSION_COOKIE, SESSION_DAYS, hash_password, new_token,
    token_hash, verify_password,
};
use crate::db::{self, User};
use crate::error::{ApiError, ApiResult};
use crate::{Shared, now};

/// A device's clock this far from the server's is reported as an event.
const CLOCK_TOLERANCE: i64 = 5 * 60;
const MAX_EVENTS_PER_REPORT: usize = 500;
const MAX_EVENT_LENGTH: usize = 1000;
const MAX_DAYS_PER_REPORT: usize = 31;

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/me/password", post(change_password))
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/configs", get(list_configs))
        .route("/api/requests", get(list_requests).post(create_request))
        .route("/api/requests/{id}/approve", post(approve_request))
        .route("/api/requests/{id}/reject", post(reject_request))
        .route("/api/devices", get(list_devices).post(create_device))
        .route("/api/devices/{id}/revoke", post(revoke_device))
        .route("/api/usage", get(get_usage))
        .route("/api/apps", get(get_apps))
        .route("/api/events", get(get_events))
        .route("/api/device/config", get(device_config))
        .route("/api/device/report", post(device_report))
        // Unknown API paths answer in JSON, not with the dashboard's page.
        .route("/api/{*rest}", any(|| async { ApiError::NotFound }))
        .with_state(state)
}

// ---------------------------------------------------------------- accounts

#[derive(Deserialize)]
struct Login {
    name: String,
    password: String,
}

async fn login(State(state): State<Shared>, Json(body): Json<Login>) -> ApiResult<Response> {
    let db = state.db();
    let found: Option<(i64, String)> = db
        .query_row(
            "SELECT id, password_hash FROM users WHERE name = ?1",
            [&body.name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    // The same answer whether the name or the password is wrong.
    let Some((id, _)) = found.filter(|(_, hash)| verify_password(&body.password, hash)) else {
        return Err(ApiError::Unauthenticated);
    };
    let (token, token_hash) = new_token()?;
    let max_age = SESSION_DAYS * 24 * 3600;
    db.execute(
        "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?1, ?2, ?3)",
        params![token_hash, id, now() + max_age],
    )?;
    db.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now()])?;
    let user = db::user_by_id(&db, id)?.ok_or(ApiError::NotFound)?;
    let cookie = format!(
        "{SESSION_COOKIE}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={max_age}"
    );
    Ok(([(SET_COOKIE, cookie)], Json(user)).into_response())
}

async fn logout(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Response> {
    let token = headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_owned());
    if let Some(token) = token {
        state.db().execute(
            "DELETE FROM sessions WHERE token_hash = ?1",
            [token_hash(&token)],
        )?;
    }
    let cookie = format!("{SESSION_COOKIE}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0");
    Ok(([(SET_COOKIE, cookie)], StatusCode::NO_CONTENT).into_response())
}

async fn me(user: User) -> Json<User> {
    Json(user)
}

#[derive(Deserialize)]
struct PasswordChange {
    current: String,
    new: String,
}

async fn change_password(
    State(state): State<Shared>,
    user: User,
    Json(body): Json<PasswordChange>,
) -> ApiResult<StatusCode> {
    let db = state.db();
    let hash: String = db.query_row(
        "SELECT password_hash FROM users WHERE id = ?1",
        [user.id],
        |row| row.get(0),
    )?;
    if !verify_password(&body.current, &hash) {
        return Err(ApiError::Forbidden);
    }
    let new_hash = hash_password(&body.new).map_err(ApiError::BadRequest)?;
    db.execute(
        "UPDATE users SET password_hash = ?1 WHERE id = ?2",
        params![new_hash, user.id],
    )?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewUser {
    name: String,
    password: String,
    role: Role,
}

async fn create_user(
    State(state): State<Shared>,
    _: Approver,
    Json(body): Json<NewUser>,
) -> ApiResult<Json<Value>> {
    if body.password.chars().count() < MIN_PASSWORD {
        return Err(ApiError::BadRequest(format!(
            "passwords need at least {MIN_PASSWORD} characters"
        )));
    }
    let id = db::add_user(&state.db(), &body.name, &body.password, body.role)
        .map_err(ApiError::Conflict)?;
    Ok(Json(json!({ "id": id })))
}

async fn list_users(State(state): State<Shared>, _: Approver) -> ApiResult<Json<Vec<User>>> {
    let db = state.db();
    let mut statement = db.prepare("SELECT id, name, role FROM users ORDER BY id")?;
    let users = statement
        .query_map([], db::user_from_row)?
        .collect::<Result<_, _>>()?;
    Ok(Json(users))
}

// ------------------------------------------------------------------ config

fn parse_config(text: &str) -> ApiResult<Config> {
    Ok(serde_json::from_str(text)?)
}

/// Signs `rules` as the next version and stores it.
fn apply_rules(
    db: &Connection,
    key: &SigningKey,
    rules: Rules,
    by: i64,
    request: Option<i64>,
) -> ApiResult<u64> {
    let version = db::latest_config(db)?.map_or(1, |(v, _, _)| v + 1);
    let config = rules.into_config(version);
    let signed = sign_config(key, &config)?;
    db.execute(
        "INSERT INTO configs (version, config_json, signed, created_at, created_by, request_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            version as i64,
            serde_json::to_string(&config)?,
            signed,
            now(),
            by,
            request
        ],
    )?;
    Ok(version)
}

async fn get_config(State(state): State<Shared>, _: User) -> ApiResult<Json<Value>> {
    let db = state.db();
    let (version, text, _) = db::latest_config(&db)?.ok_or(ApiError::NotFound)?;
    let config = parse_config(&text)?;
    Ok(Json(json!({
        "version": version,
        "rules": Rules::from(config),
    })))
}

async fn put_config(
    State(state): State<Shared>,
    Approver(user): Approver,
    Json(rules): Json<Rules>,
) -> ApiResult<Json<Value>> {
    let db = state.db();
    let version = apply_rules(&db, state.key(), rules, user.id, None)?;
    Ok(Json(json!({ "version": version })))
}

async fn list_configs(State(state): State<Shared>, _: User) -> ApiResult<Json<Vec<Value>>> {
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT c.version, c.created_at, u.name, c.request_id
         FROM configs c JOIN users u ON u.id = c.created_by ORDER BY c.version DESC",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(json!({
                "version": row.get::<_, i64>(0)?,
                "created_at": row.get::<_, i64>(1)?,
                "created_by": row.get::<_, String>(2)?,
                "request_id": row.get::<_, Option<i64>>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

// ---------------------------------------------------------------- requests

#[derive(Deserialize)]
struct NewRequest {
    rules: Rules,
    #[serde(default)]
    note: String,
}

async fn create_request(
    State(state): State<Shared>,
    user: User,
    Json(body): Json<NewRequest>,
) -> ApiResult<Json<Value>> {
    // Checked now, so an invalid request never reaches the approver.
    body.rules
        .validate()
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let db = state.db();
    let base = db::latest_config(&db)?.map(|(v, _, _)| v as i64);
    db.execute(
        "INSERT INTO requests (proposed_by, base_version, config_json, note, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            user.id,
            base,
            serde_json::to_string(&body.rules)?,
            body.note,
            now()
        ],
    )?;
    Ok(Json(json!({ "id": db.last_insert_rowid() })))
}

async fn list_requests(State(state): State<Shared>, _: User) -> ApiResult<Json<Vec<Value>>> {
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT r.id, p.name, r.base_version, r.config_json, r.note, r.status, r.created_at,
                d.name, r.decided_at, r.decision_note
         FROM requests r
         JOIN users p ON p.id = r.proposed_by
         LEFT JOIN users d ON d.id = r.decided_by
         ORDER BY r.id DESC",
    )?;
    let rows = statement
        .query_map([], |row| {
            let rules: String = row.get(3)?;
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "proposed_by": row.get::<_, String>(1)?,
                "base_version": row.get::<_, Option<i64>>(2)?,
                "rules": serde_json::from_str::<Value>(&rules).unwrap_or(Value::Null),
                "note": row.get::<_, String>(4)?,
                "status": row.get::<_, String>(5)?,
                "created_at": row.get::<_, i64>(6)?,
                "decided_by": row.get::<_, Option<String>>(7)?,
                "decided_at": row.get::<_, Option<i64>>(8)?,
                "decision_note": row.get::<_, String>(9)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

fn pending_request(db: &Connection, id: i64) -> ApiResult<Rules> {
    let found: Option<(String, String)> = db
        .query_row(
            "SELECT status, config_json FROM requests WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (status, rules) = found.ok_or(ApiError::NotFound)?;
    if status != "pending" {
        return Err(ApiError::Conflict(format!(
            "this request is already {status}"
        )));
    }
    Ok(serde_json::from_str(&rules)?)
}

#[derive(Deserialize, Default)]
struct Decision {
    #[serde(default)]
    note: String,
}

async fn approve_request(
    State(state): State<Shared>,
    Approver(user): Approver,
    Path(id): Path<i64>,
    Json(decision): Json<Decision>,
) -> ApiResult<Json<Value>> {
    let mut db = state.db();
    let transaction = db.transaction()?;
    let rules = pending_request(&transaction, id)?;
    let version = apply_rules(&transaction, state.key(), rules, user.id, Some(id))?;
    transaction.execute(
        "UPDATE requests SET status = 'approved', decided_by = ?1, decided_at = ?2,
         decision_note = ?3 WHERE id = ?4",
        params![user.id, now(), decision.note, id],
    )?;
    transaction.commit()?;
    Ok(Json(json!({ "version": version })))
}

async fn reject_request(
    State(state): State<Shared>,
    Approver(user): Approver,
    Path(id): Path<i64>,
    Json(decision): Json<Decision>,
) -> ApiResult<StatusCode> {
    let db = state.db();
    pending_request(&db, id)?;
    db.execute(
        "UPDATE requests SET status = 'rejected', decided_by = ?1, decided_at = ?2,
         decision_note = ?3 WHERE id = ?4",
        params![user.id, now(), decision.note, id],
    )?;
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------- devices

#[derive(Deserialize)]
struct NewDevice {
    name: String,
}

/// The token is shown once, here. Only its hash is stored.
async fn create_device(
    State(state): State<Shared>,
    _: Approver,
    Json(body): Json<NewDevice>,
) -> ApiResult<Json<Value>> {
    if body.name.trim().is_empty() {
        return Err(ApiError::BadRequest("the name can't be empty".into()));
    }
    let (token, hash) = new_token()?;
    let db = state.db();
    db.execute(
        "INSERT INTO devices (name, token_hash, created_at) VALUES (?1, ?2, ?3)",
        params![body.name, hash, now()],
    )
    .map_err(|_| ApiError::Conflict(format!("a device called {:?} exists", body.name)))?;
    Ok(Json(
        json!({ "id": db.last_insert_rowid(), "token": token }),
    ))
}

async fn list_devices(State(state): State<Shared>, _: User) -> ApiResult<Json<Vec<Value>>> {
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT id, name, revoked, created_at, last_seen, config_version, clock_offset
         FROM devices ORDER BY id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "name": row.get::<_, String>(1)?,
                "revoked": row.get::<_, bool>(2)?,
                "created_at": row.get::<_, i64>(3)?,
                "last_seen": row.get::<_, Option<i64>>(4)?,
                "config_version": row.get::<_, Option<i64>>(5)?,
                "clock_offset": row.get::<_, Option<i64>>(6)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

async fn revoke_device(
    State(state): State<Shared>,
    _: Approver,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let changed = state
        .db()
        .execute("UPDATE devices SET revoked = 1 WHERE id = ?1", [id])?;
    if changed == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------ usage, events

#[derive(Deserialize)]
struct Range {
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
}

async fn get_usage(
    State(state): State<Shared>,
    _: User,
    Query(range): Query<Range>,
) -> ApiResult<Json<Vec<Value>>> {
    let today = chrono::Utc::now().date_naive();
    let to = range.to.unwrap_or(today);
    let from = range
        .from
        .unwrap_or_else(|| to - chrono::Duration::days(30));
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT d.name, u.day, u.grp, u.seconds FROM usage u JOIN devices d ON d.id = u.device_id
         WHERE u.day >= ?1 AND u.day <= ?2 ORDER BY u.day, d.name, u.grp",
    )?;
    let rows = statement
        .query_map(params![from.to_string(), to.to_string()], |row| {
            Ok(json!({
                "device": row.get::<_, String>(0)?,
                "day": row.get::<_, String>(1)?,
                "group": row.get::<_, String>(2)?,
                "seconds": row.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

/// For deployments: answers once the server is up, with the commit it was
/// built from.
async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "commit": option_env!("PACT_COMMIT").unwrap_or("dev"),
    }))
}

/// Time per program, device and day.
async fn get_apps(
    State(state): State<Shared>,
    _: User,
    Query(range): Query<Range>,
) -> ApiResult<Json<Vec<Value>>> {
    let today = chrono::Utc::now().date_naive();
    let to = range.to.unwrap_or(today);
    let from = range
        .from
        .unwrap_or_else(|| to - chrono::Duration::days(30));
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT d.name, a.day, a.app, a.seconds FROM app_usage a JOIN devices d ON d.id = a.device_id
         WHERE a.day >= ?1 AND a.day <= ?2 ORDER BY a.day, d.name, a.app",
    )?;
    let rows = statement
        .query_map(params![from.to_string(), to.to_string()], |row| {
            Ok(json!({
                "device": row.get::<_, String>(0)?,
                "day": row.get::<_, String>(1)?,
                "app": row.get::<_, String>(2)?,
                "seconds": row.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
struct EventQuery {
    limit: Option<u32>,
}

async fn get_events(
    State(state): State<Shared>,
    _: User,
    Query(query): Query<EventQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT e.id, d.name, e.at, e.received_at, e.message
         FROM events e LEFT JOIN devices d ON d.id = e.device_id
         ORDER BY e.at DESC, e.id DESC LIMIT ?1",
    )?;
    let rows = statement
        .query_map([limit], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "device": row.get::<_, Option<String>>(1)?,
                "at": row.get::<_, i64>(2)?,
                "received_at": row.get::<_, i64>(3)?,
                "message": row.get::<_, String>(4)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

// ------------------------------------------------------- device endpoints

#[derive(Deserialize)]
struct Have {
    have: Option<u64>,
}

/// The signed config if it's newer than the one the device has, otherwise 204.
async fn device_config(
    State(state): State<Shared>,
    device: Device,
    Query(query): Query<Have>,
) -> ApiResult<Response> {
    let db = state.db();
    let have = query.have.unwrap_or(0);
    db.execute(
        "UPDATE devices SET last_seen = ?1, config_version = ?2 WHERE id = ?3",
        params![now(), have as i64, device.id],
    )?;
    match db::latest_config(&db)? {
        Some((version, _, signed)) if version > have => {
            Ok(([(CONTENT_TYPE, "application/json")], signed).into_response())
        }
        _ => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// The device's clock, in Unix seconds, when it sent the report.
    pub device_time: i64,
    #[serde(default)]
    pub usage: Vec<DayUsage>,
    #[serde(default)]
    pub events: Vec<DeviceEvent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DayUsage {
    pub day: NaiveDate,
    pub seconds: BTreeMap<String, u64>,
    /// Per program. Optional, for agents from before it existed.
    #[serde(default)]
    pub apps: BTreeMap<String, u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceEvent {
    pub at: i64,
    pub message: String,
}

async fn device_report(
    State(state): State<Shared>,
    device: Device,
    Json(report): Json<Report>,
) -> ApiResult<Json<Value>> {
    if report.events.len() > MAX_EVENTS_PER_REPORT
        || report.usage.len() > MAX_DAYS_PER_REPORT
        || report.usage.iter().any(|day| {
            day.apps.len() > pact_core::MAX_APPS_PER_DAY
                || day
                    .apps
                    .keys()
                    .any(|app| app.chars().count() > pact_core::MAX_APP_NAME)
        })
    {
        return Err(ApiError::BadRequest("report too large".into()));
    }
    let server_time = now();
    let mut db = state.db();
    let transaction = db.transaction()?;

    // Clock: an event when it goes out of tolerance, and when it comes back.
    let offset = report.device_time - server_time;
    let previous: Option<i64> = transaction.query_row(
        "SELECT clock_offset FROM devices WHERE id = ?1",
        [device.id],
        |row| row.get(0),
    )?;
    let was_off = previous.is_some_and(|p| p.abs() > CLOCK_TOLERANCE);
    let is_off = offset.abs() > CLOCK_TOLERANCE;
    if is_off && !was_off {
        let minutes = offset.abs() / 60;
        let direction = if offset > 0 { "ahead of" } else { "behind" };
        db::add_event(
            &transaction,
            Some(device.id),
            server_time,
            &format!("clock is {minutes} minutes {direction} the server"),
        )?;
    } else if was_off && !is_off {
        db::add_event(
            &transaction,
            Some(device.id),
            server_time,
            "clock is correct again",
        )?;
    }
    transaction.execute(
        "UPDATE devices SET last_seen = ?1, clock_offset = ?2 WHERE id = ?3",
        params![server_time, offset, device.id],
    )?;

    // Usage only goes up within a day. A lower number means the device lost
    // or reset its count, which is worth knowing; the higher one is kept.
    for day in &report.usage {
        let day_text = day.day.to_string();
        for (group, &seconds) in &day.seconds {
            let stored: Option<i64> = transaction
                .query_row(
                    "SELECT seconds FROM usage WHERE device_id = ?1 AND day = ?2 AND grp = ?3",
                    params![device.id, day_text, group],
                    |row| row.get(0),
                )
                .optional()?;
            let seconds = seconds.min(24 * 3600) as i64;
            if let Some(stored) = stored
                && seconds < stored
            {
                db::add_event(
                    &transaction,
                    Some(device.id),
                    server_time,
                    &format!(
                        "{group} on {day_text} went down from {} to {} minutes",
                        stored / 60,
                        seconds / 60
                    ),
                )?;
                continue;
            }
            transaction.execute(
                "INSERT INTO usage (device_id, day, grp, seconds) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (device_id, day, grp) DO UPDATE SET seconds = excluded.seconds",
                params![device.id, day_text, group, seconds],
            )?;
        }
    }

    // Programs: the highest count is kept, without fuss.
    for day in &report.usage {
        for (app, &seconds) in &day.apps {
            transaction.execute(
                "INSERT INTO app_usage (device_id, day, app, seconds) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (device_id, day, app) DO UPDATE SET seconds = max(seconds, excluded.seconds)",
                params![device.id, day.day.to_string(), app, seconds.min(24 * 3600) as i64],
            )?;
        }
    }

    for event in &report.events {
        let message: String = event.message.chars().take(MAX_EVENT_LENGTH).collect();
        db::add_event(&transaction, Some(device.id), event.at, &message)?;
    }

    // Budgets are shared: tell the device what the others used on its
    // latest day, so it can count that against the limits too.
    let others = match report.usage.iter().map(|u| u.day).max() {
        Some(day) => {
            let mut statement = transaction.prepare(
                "SELECT grp, SUM(seconds) FROM usage WHERE day = ?1 AND device_id != ?2 GROUP BY grp",
            )?;
            let seconds = statement
                .query_map(params![day.to_string(), device.id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<BTreeMap<_, _>, _>>()?;
            json!({ "day": day, "seconds": seconds })
        }
        None => Value::Null,
    };

    transaction.commit()?;
    Ok(Json(json!({
        "server_time": server_time,
        "device": device.name,
        "others": others,
    })))
}
