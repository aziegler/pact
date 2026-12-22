use std::collections::{BTreeMap, BTreeSet};

use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use chrono::NaiveDate;
use pact_core::signed_key::SigningKey;
use pact_core::{
    Config, EventKind, Kind, Limits, PRIVATE_SITES, Rules, Schedule, kind_of, sign_config, site_of,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{
    Approver, Device, MIN_PASSWORD, Role, SESSION_COOKIE, SESSION_DAYS, hash_password, new_token,
    token_hash, verify_password, verify_password_or_waste_time,
};
use crate::db::{self, User};
use crate::error::{ApiError, ApiResult};
use crate::push::{self, Audience, Message, Topic};
use crate::throttle::ClientAddress;
use crate::{Shared, groups, now};

/// A device's clock this far from the server's is reported as an event.
const CLOCK_TOLERANCE: i64 = 5 * 60;
const MAX_EVENTS_PER_REPORT: usize = 500;
const MAX_EVENT_LENGTH: usize = 1000;
const MAX_DAYS_PER_REPORT: usize = 31;

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/limit", get(crate::limit_page::page))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/me/password", post(change_password))
        .route("/api/time-zone", get(get_time_zone).put(put_time_zone))
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/configs", get(list_configs))
        .route("/api/requests", get(list_requests).post(create_request))
        .route("/api/requests/{id}/approve", post(approve_request))
        .route("/api/requests/{id}/reject", post(reject_request))
        .route("/api/devices", get(list_devices).post(create_device))
        .route("/api/devices/{id}", put(move_device))
        .route("/api/extensions", get(list_extensions).post(add_extension))
        .route("/api/allowance", get(get_allowance))
        .route("/api/users/{id}/allowance", put(set_allowance))
        .route("/api/devices/{id}/revoke", post(revoke_device))
        .route("/api/devices/{id}/pair", post(pair_again))
        .route("/api/usage", get(get_usage))
        .route("/api/apps", get(get_apps))
        .route("/api/my-sites", put(put_my_site))
        .route("/api/sessions", get(get_sessions))
        .route("/api/names", get(get_names).put(put_name))
        .route("/api/events", get(get_events))
        .route("/api/push", get(list_push).post(subscribe_push))
        .route("/api/push/{id}", put(update_push).delete(delete_push))
        .route("/api/push/{id}/test", post(test_push))
        .route("/api/device/config", get(device_config))
        .route("/api/device/report", post(device_report))
        .route("/api/device/pair", post(device_pair))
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

async fn login(
    State(state): State<Shared>,
    ClientAddress(address): ClientAddress,
    Json(body): Json<Login>,
) -> ApiResult<Response> {
    let at = now();
    // Before looking at the password, so a blocked guesser learns nothing.
    if let Err(wait) = state.logins().check(&address, &body.name, at) {
        let minutes = (wait + 59) / 60;
        let unit = if minutes == 1 { "minute" } else { "minutes" };
        return Err(ApiError::TooManyRequests(format!(
            "Too many wrong passwords: try again in {minutes} {unit}."
        )));
    }
    let found: Option<(i64, String)> = state
        .db()
        .query_row(
            "SELECT id, password_hash FROM users WHERE name = ?1",
            [&body.name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let right = verify_password_or_waste_time(
        &body.password,
        found.as_ref().map(|(_, hash)| hash.as_str()),
    );
    // The same answer whether the name or the password is wrong.
    let Some((id, _)) = found.filter(|_| right) else {
        let reached = state.logins().failed(&address, &body.name, at);
        if reached {
            eprintln!(
                "login: too many wrong passwords for {:?}, last from {address}",
                body.name
            );
            warn_about_guessing(&state, &body.name);
        }
        return Err(ApiError::Unauthenticated);
    };
    state.logins().succeeded(&address, &body.name);
    let db = state.db();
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

/// Tells approvers someone keeps getting an account's password wrong, if the
/// account exists.
fn warn_about_guessing(state: &Shared, name: &str) {
    let exists = state
        .db()
        .query_row("SELECT 1 FROM users WHERE name = ?1", [name], |_| Ok(()))
        .optional()
        .ok()
        .flatten()
        .is_some();
    if !exists {
        return;
    }
    // Ids start at 1, so nobody is left out.
    let audience = Audience::Approvers { except: 0 };
    let Ok(targets) = push::targets(&state.db(), Topic::Problems, audience) else {
        return;
    };
    push::send(
        state,
        targets,
        Message {
            title: format!("Wrong passwords for {name}"),
            body: "Several wrong passwords in a row: logins for this account are slowed down for a while."
                .into(),
            url: "/".into(),
            tag: format!("login-{name}"),
            action: None,
        },
    );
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

async fn get_time_zone(State(state): State<Shared>, _: User) -> Json<Value> {
    Json(json!({ "name": crate::zone::get(&state.db()).name() }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TimeZoneChange {
    name: String,
}

/// Approvers only: it moves night mode and the day's limits on every device.
async fn put_time_zone(
    State(state): State<Shared>,
    approver: Approver,
    Json(body): Json<TimeZoneChange>,
) -> ApiResult<Json<Value>> {
    let db = state.db();
    let before = crate::zone::get(&db);
    let zone = crate::zone::set(&db, body.name.trim()).map_err(ApiError::BadRequest)?;
    if zone != before {
        db::add_event(
            &db,
            None,
            now(),
            EventKind::Info,
            &format!(
                "{} set the time zone to {} (was {})",
                approver.0.name,
                zone.name(),
                before.name()
            ),
        )?;
    }
    Ok(Json(json!({ "name": zone.name() })))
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
    let db = state.db();
    let id =
        db::add_user(&db, &body.name, &body.password, body.role).map_err(ApiError::Conflict)?;
    share_groups(&db, state.key())?;
    Ok(Json(json!({ "id": id })))
}

/// Everyone sees who's in the household: rules and devices belong to people.
async fn list_users(State(state): State<Shared>, _: User) -> ApiResult<Json<Vec<User>>> {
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

/// What a change to someone's rules started from, so a change made from an
/// older version doesn't undo what happened to the groups since.
enum Base {
    Current,
    Version(Option<i64>),
}

/// Signs `rules` as `owner`'s next version and stores it. The groups' names
/// and programs are shared: everyone else's rules follow, keeping their own
/// limits. Call it in a transaction.
fn apply_rules(
    db: &Connection,
    key: &SigningKey,
    owner: i64,
    mut rules: Rules,
    base: Base,
    by: i64,
    request: Option<i64>,
) -> ApiResult<u64> {
    rules
        .validate()
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let current = rules_of(db, owner)?.map(|r| r.limits).unwrap_or_default();
    let base = match base {
        Base::Current => current.clone(),
        Base::Version(None) => Limits::default(),
        Base::Version(Some(version)) => db
            .query_row(
                "SELECT config_json FROM configs WHERE version = ?1 AND user_id = ?2",
                [version, owner],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|text| parse_config(&text))
            .transpose()?
            .map_or_else(|| current.clone(), |c| c.limits),
    };
    // Someone with no rules yet still sees the household's groups.
    let people = people(db)?;
    let mut shared = groups::listed(&current);
    if shared.is_empty() {
        for &person in &people {
            if let Some(theirs) = rules_of(db, person)? {
                shared = groups::listed(&theirs.limits);
                if !shared.is_empty() {
                    break;
                }
            }
        }
    }
    let change = groups::change(&groups::listed(&base), &mut rules.limits, &shared);
    groups::adopt(&mut rules.limits, &change.groups, &[], Some(&current));

    let who: String = db.query_row("SELECT name FROM users WHERE id = ?1", [by], |row| {
        row.get(0)
    })?;
    for group in change.removed(&shared) {
        db::add_event(
            db,
            None,
            now(),
            EventKind::Info,
            &format!(
                "{who} removed the group {group} for everyone: its programs no longer have a limit of their own"
            ),
        )?;
    }
    for (old, new) in &change.renamed {
        db.execute("UPDATE own_sites SET grp = ?2 WHERE grp = ?1", [old, new])?;
    }
    for group in change.removed(&shared) {
        db.execute("DELETE FROM own_sites WHERE grp = ?1", [group])?;
    }
    let version = store_rules(db, key, owner, rules, by, request)?;
    for person in people.into_iter().filter(|&id| id != owner) {
        let before = rules_of(db, person)?;
        let mut after = before.clone().unwrap_or_else(first_rules);
        groups::adopt(&mut after.limits, &change.groups, &change.renamed, None);
        let same = match &before {
            Some(before) => *before == after,
            None => after.limits.groups.is_empty(),
        };
        if !same {
            store_rules(db, key, person, after, by, request)?;
        }
    }
    Ok(version)
}

/// Signs and stores a version of one person's rules, as given.
fn store_rules(
    db: &Connection,
    key: &SigningKey,
    owner: i64,
    rules: Rules,
    by: i64,
    request: Option<i64>,
) -> ApiResult<u64> {
    let version = db::highest_version(db)? + 1;
    let config = rules.into_config(version);
    // Devices don't need to know which groups are public, and older ones
    // refuse fields they don't know.
    let mut for_devices = config.clone();
    for group in &mut for_devices.limits.groups {
        group.public = false;
    }
    let signed = sign_config(key, &for_devices)?;
    db.execute(
        "INSERT INTO configs (version, config_json, signed, created_at, created_by, request_id, user_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            version as i64,
            serde_json::to_string(&config)?,
            signed,
            now(),
            by,
            request,
            owner
        ],
    )?;
    Ok(version)
}

fn rules_of(db: &Connection, person: i64) -> ApiResult<Option<Rules>> {
    Ok(match db::latest_config(db, person)? {
        Some((_, text, _)) => Some(Rules::from(parse_config(&text)?)),
        None => None,
    })
}

fn people(db: &Connection) -> ApiResult<Vec<i64>> {
    Ok(db
        .prepare("SELECT id FROM users ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?)
}

/// Rules for someone who has none: no night mode, no limits.
fn first_rules() -> Rules {
    Rules {
        night: Schedule {
            windows: Vec::new(),
            warn_minutes: vec![15, 5, 1],
            relock_seconds: 60,
            delays: Vec::new(),
        },
        limits: Limits::default(),
    }
}

/// Gives everyone the same groups, where they differ: each person's are put
/// together, and the ones someone didn't have come without a limit. Changes
/// nothing once they're shared.
pub fn share_groups(db: &Connection, key: &SigningKey) -> ApiResult<()> {
    let by: Option<i64> = db.query_row(
        "SELECT min(id) FROM users WHERE role = 'approver'",
        [],
        |row| row.get(0),
    )?;
    let Some(by) = by else {
        return Ok(());
    };
    let transaction = db.unchecked_transaction()?;
    let mut everyone = Vec::new();
    for person in people(db)? {
        everyone.push((person, rules_of(db, person)?));
    }
    let shared = groups::together(
        everyone
            .iter()
            .filter_map(|(_, rules)| rules.as_ref().map(|r| &r.limits)),
    );
    if shared.is_empty() {
        return Ok(());
    }
    for (person, before) in everyone {
        let mut after = before.clone().unwrap_or_else(first_rules);
        groups::adopt(&mut after.limits, &shared, &[], None);
        if before.as_ref() != Some(&after) {
            store_rules(db, key, person, after, by, None)?;
        }
    }
    transaction.commit()?;
    Ok(())
}

/// `?user=ID`: whose rules. Without it, your own.
#[derive(Deserialize)]
struct Whose {
    user: Option<i64>,
}

impl Whose {
    fn or(&self, user: &User) -> i64 {
        self.user.unwrap_or(user.id)
    }
}

async fn get_config(
    State(state): State<Shared>,
    user: User,
    Query(whose): Query<Whose>,
) -> ApiResult<Json<Value>> {
    let owner = whose.or(&user);
    let db = state.db();
    let (version, text, _) = db::latest_config(&db, owner)?.ok_or(ApiError::NotFound)?;
    let config = parse_config(&text)?;
    Ok(Json(json!({
        "version": version,
        "user": owner,
        "rules": Rules::from(config),
    })))
}

#[derive(Deserialize)]
struct Change {
    user: Option<i64>,
    /// The version the change started from. Without it, the current one.
    base: Option<i64>,
}

/// Approvers change anyone's rules directly; members ask with a request.
async fn put_config(
    State(state): State<Shared>,
    Approver(user): Approver,
    Query(change): Query<Change>,
    Json(rules): Json<Rules>,
) -> ApiResult<Json<Value>> {
    let owner = change.user.unwrap_or(user.id);
    let base = change
        .base
        .map_or(Base::Current, |version| Base::Version(Some(version)));
    let mut db = state.db();
    if !db::user_exists(&db, owner)? {
        return Err(ApiError::NotFound);
    }
    let transaction = db.transaction()?;
    let version = apply_rules(&transaction, state.key(), owner, rules, base, user.id, None)?;
    transaction.commit()?;
    Ok(Json(json!({ "version": version })))
}

/// Every version, newest first, for everyone or for `?user=ID`.
async fn list_configs(
    State(state): State<Shared>,
    _: User,
    Query(whose): Query<Whose>,
) -> ApiResult<Json<Vec<Value>>> {
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT c.version, c.created_at, u.name, c.request_id, c.user_id, o.name
         FROM configs c
         JOIN users u ON u.id = c.created_by
         LEFT JOIN users o ON o.id = c.user_id
         WHERE ?1 IS NULL OR c.user_id = ?1
         ORDER BY c.version DESC",
    )?;
    let rows = statement
        .query_map([whose.user], |row| {
            Ok(json!({
                "version": row.get::<_, i64>(0)?,
                "created_at": row.get::<_, i64>(1)?,
                "created_by": row.get::<_, String>(2)?,
                "request_id": row.get::<_, Option<i64>>(3)?,
                "user_id": row.get::<_, Option<i64>>(4)?,
                "user": row.get::<_, Option<String>>(5)?,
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
    /// Whose rules; only your own. Without it, your own.
    #[serde(default)]
    user: Option<i64>,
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
    // Requests are for your own rules; approvers change others' directly.
    if body.user.is_some_and(|owner| owner != user.id) {
        return Err(ApiError::Forbidden);
    }
    let db = state.db();
    let base = db::latest_config(&db, user.id)?.map(|(v, _, _)| v as i64);
    db.execute(
        "INSERT INTO requests (proposed_by, base_version, config_json, note, created_at, user_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            user.id,
            base,
            serde_json::to_string(&body.rules)?,
            body.note,
            now(),
            user.id
        ],
    )?;
    let id = db.last_insert_rowid();
    let targets = push::targets(
        &db,
        Topic::Requests,
        Audience::Approvers { except: user.id },
    )?;
    drop(db);
    push::send(
        &state,
        targets,
        Message {
            title: format!("{} asks for a change", user.name),
            body: if body.note.trim().is_empty() {
                "Open it to see what would change.".into()
            } else {
                body.note.trim().to_owned()
            },
            url: "/requests".into(),
            tag: format!("request-{id}"),
            action: None,
        },
    );
    Ok(Json(json!({ "id": id })))
}

async fn list_requests(State(state): State<Shared>, _: User) -> ApiResult<Json<Vec<Value>>> {
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT r.id, p.name, r.base_version, r.config_json, r.note, r.status, r.created_at,
                d.name, r.decided_at, r.decision_note, r.user_id, o.name
         FROM requests r
         JOIN users p ON p.id = r.proposed_by
         LEFT JOIN users d ON d.id = r.decided_by
         LEFT JOIN users o ON o.id = r.user_id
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
                "user_id": row.get::<_, Option<i64>>(10)?,
                "user": row.get::<_, Option<String>>(11)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

/// A pending request.
struct Pending {
    rules: Rules,
    proposer: i64,
    /// Whose rules it changes.
    owner: i64,
    /// Their version when it was sent.
    base: Option<i64>,
}

fn pending_request(db: &Connection, id: i64) -> ApiResult<Pending> {
    type Row = (String, String, i64, Option<i64>, Option<i64>);
    let found: Option<Row> = db
        .query_row(
            "SELECT status, config_json, proposed_by, user_id, base_version FROM requests WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let (status, rules, proposer, owner, base) = found.ok_or(ApiError::NotFound)?;
    if status != "pending" {
        return Err(ApiError::Conflict(format!(
            "this request is already {status}"
        )));
    }
    Ok(Pending {
        rules: serde_json::from_str(&rules)?,
        proposer,
        owner: owner.unwrap_or(proposer),
        base,
    })
}

/// Tells whoever asked what was decided, unless they decided it themselves.
fn tell_decision(
    state: &Shared,
    db: &Connection,
    id: i64,
    proposer: i64,
    decider: &User,
    message: Message,
) -> ApiResult<()> {
    if proposer != decider.id {
        let targets = push::targets(db, Topic::Requests, Audience::User(proposer))?;
        push::send(
            state,
            targets,
            Message {
                tag: format!("request-{id}"),
                ..message
            },
        );
    }
    Ok(())
}

fn decision_body(decider: &User, note: &str, otherwise: String) -> String {
    match note.trim() {
        "" => otherwise,
        note => format!("{}: {note}", decider.name),
    }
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
    let Pending {
        rules,
        proposer,
        owner,
        base,
    } = pending_request(&transaction, id)?;
    let version = apply_rules(
        &transaction,
        state.key(),
        owner,
        rules,
        Base::Version(base),
        user.id,
        Some(id),
    )?;
    transaction.execute(
        "UPDATE requests SET status = 'approved', decided_by = ?1, decided_at = ?2,
         decision_note = ?3 WHERE id = ?4",
        params![user.id, now(), decision.note, id],
    )?;
    transaction.commit()?;
    let message = Message {
        title: "Your request was approved".into(),
        body: decision_body(
            &user,
            &decision.note,
            format!("Rules version {version} is on its way to the devices."),
        ),
        url: "/requests".into(),
        tag: String::new(),
        action: None,
    };
    tell_decision(&state, &db, id, proposer, &user, message)?;
    Ok(Json(json!({ "version": version })))
}

async fn reject_request(
    State(state): State<Shared>,
    Approver(user): Approver,
    Path(id): Path<i64>,
    Json(decision): Json<Decision>,
) -> ApiResult<StatusCode> {
    let db = state.db();
    let Pending { proposer, .. } = pending_request(&db, id)?;
    db.execute(
        "UPDATE requests SET status = 'rejected', decided_by = ?1, decided_at = ?2,
         decision_note = ?3 WHERE id = ?4",
        params![user.id, now(), decision.note, id],
    )?;
    let message = Message {
        title: "Your request was rejected".into(),
        body: decision_body(&user, &decision.note, "The rules stay as they are.".into()),
        url: "/requests".into(),
        tag: String::new(),
        action: None,
    };
    tell_decision(&state, &db, id, proposer, &user, message)?;
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------- devices

#[derive(Deserialize)]
struct NewDevice {
    name: String,
    /// Whose rules it follows. Without it, the approver adding it.
    #[serde(default)]
    user: Option<i64>,
}

/// How long a pairing code can be used.
const PAIRING_LIFETIME: i64 = 15 * 60;
/// Wrong pairing codes allowed per minute, from anyone, before refusing all
/// tries for a while. With 30^8 possible codes, guessing one is hopeless.
const PAIR_FAILURES_PER_MINUTE: usize = 10;

/// Gives the device a new pairing code, replacing any earlier one.
fn new_pairing(db: &Connection, device: i64) -> ApiResult<(String, i64)> {
    let mut random = [0u8; pact_core::pairing::LENGTH];
    getrandom::fill(&mut random).map_err(|e| ApiError::Internal(e.to_string()))?;
    let code = pact_core::pairing::from_random(&random);
    let expires = now() + PAIRING_LIFETIME;
    db.execute(
        "UPDATE devices SET pair_hash = ?1, pair_expires = ?2 WHERE id = ?3",
        params![token_hash(&code), expires, device],
    )?;
    Ok((pact_core::pairing::display(&code), expires))
}

/// The token and a pairing code are shown once, here. Only hashes are
/// stored. Pairing gives the device a new token, so either works, not both.
async fn create_device(
    State(state): State<Shared>,
    Approver(approver): Approver,
    Json(body): Json<NewDevice>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("the name can't be empty".into()));
    }
    let (token, hash) = new_token()?;
    let owner = body.user.unwrap_or(approver.id);
    let db = state.db();
    if !db::user_exists(&db, owner)? {
        return Err(ApiError::BadRequest("no such person".into()));
    }
    db.execute(
        "INSERT INTO devices (name, token_hash, created_at, user_id) VALUES (?1, ?2, ?3, ?4)",
        params![name, hash, now(), owner],
    )
    .map_err(|_| ApiError::Conflict(format!("a device called {name:?} exists")))?;
    let id = db.last_insert_rowid();
    let (code, expires) = new_pairing(&db, id)?;
    Ok(Json(json!({
        "id": id,
        "token": token,
        "code": code,
        "code_expires": expires,
    })))
}

/// A new pairing code, such as when the last one expired or a PC is
/// reinstalled. The device's current token stops working once it's used.
async fn pair_again(
    State(state): State<Shared>,
    _: Approver,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let db = state.db();
    let revoked: bool = db
        .query_row("SELECT revoked FROM devices WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?
        .ok_or(ApiError::NotFound)?;
    if revoked {
        return Err(ApiError::Conflict("this device is revoked".into()));
    }
    let (code, expires) = new_pairing(&db, id)?;
    Ok(Json(json!({ "code": code, "code_expires": expires })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pairing {
    code: String,
}

/// Trades a pairing code for a new device token. No login: the code is the
/// proof, and it works once.
async fn device_pair(
    State(state): State<Shared>,
    Json(body): Json<Pairing>,
) -> ApiResult<Json<Value>> {
    let at = now();
    {
        let mut failures = state.pair_failures();
        while failures.front().is_some_and(|t| at - t >= 60) {
            failures.pop_front();
        }
        if failures.len() >= PAIR_FAILURES_PER_MINUTE {
            return Err(ApiError::TooManyRequests(
                "too many wrong codes: wait a minute and try again".into(),
            ));
        }
    }
    let wrong = |state: &Shared| {
        state.pair_failures().push_back(at);
        ApiError::BadRequest("unknown or expired code: make a new one on the Devices page".into())
    };
    let Some(code) = pact_core::pairing::normalize(&body.code) else {
        return Err(wrong(&state));
    };
    let (token, hash) = new_token()?;
    let device = {
        let db = state.db();
        let found: Option<(i64, String)> = db
            .query_row(
                "SELECT id, name FROM devices
                 WHERE pair_hash = ?1 AND pair_expires > ?2 AND revoked = 0",
                params![token_hash(&code), at],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((id, _)) = &found {
            db.execute(
                "UPDATE devices SET token_hash = ?1, pair_hash = NULL, pair_expires = NULL
                 WHERE id = ?2",
                params![hash, id],
            )?;
        }
        found
    };
    let Some((_, name)) = device else {
        return Err(wrong(&state));
    };
    Ok(Json(json!({ "token": token, "device": name })))
}

async fn list_devices(State(state): State<Shared>, _: User) -> ApiResult<Json<Vec<Value>>> {
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT d.id, d.name, d.revoked, d.created_at, d.last_seen, d.config_version,
                d.clock_offset, d.pair_expires, d.user_id, u.name, d.program_version,
                d.program_os, d.auto_update
         FROM devices d LEFT JOIN users u ON u.id = d.user_id ORDER BY d.id",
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
                "pairing_until": row.get::<_, Option<i64>>(7)?.filter(|t| *t > now()),
                "user_id": row.get::<_, Option<i64>>(8)?,
                "user": row.get::<_, Option<String>>(9)?,
                "program_version": row.get::<_, Option<String>>(10)?,
                "program_os": row.get::<_, Option<String>>(11)?,
                "auto_update": row.get::<_, bool>(12)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveDevice {
    user: Option<i64>,
    auto_update: Option<bool>,
}

/// Turns automatic updates on or off for a device, and/or gives it to
/// another person. Their rules are signed again as a new
/// version, so the device takes them at its next check: versions count
/// across people, and a device only takes newer ones.
async fn move_device(
    State(state): State<Shared>,
    Approver(approver): Approver,
    Path(id): Path<i64>,
    Json(body): Json<MoveDevice>,
) -> ApiResult<StatusCode> {
    let mut db = state.db();
    let transaction = db.transaction()?;
    if let Some(on) = body.auto_update {
        let changed = transaction.execute(
            "UPDATE devices SET auto_update = ?1 WHERE id = ?2",
            params![on, id],
        )?;
        if changed == 0 {
            return Err(ApiError::NotFound);
        }
    }
    let Some(user) = body.user else {
        transaction.commit()?;
        return Ok(StatusCode::NO_CONTENT);
    };
    if !db::user_exists(&transaction, user)? {
        return Err(ApiError::BadRequest("no such person".into()));
    }
    let current: Option<i64> = transaction
        .query_row("SELECT user_id FROM devices WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?
        .ok_or(ApiError::NotFound)?;
    if current == Some(user) {
        return Ok(StatusCode::NO_CONTENT);
    }
    transaction.execute(
        "UPDATE devices SET user_id = ?1 WHERE id = ?2",
        params![user, id],
    )?;
    // Someone without rules gets empty ones: no night windows, no limits.
    let rules = match db::latest_config(&transaction, user)? {
        Some((_, text, _)) => Rules::from(parse_config(&text)?),
        None => first_rules(),
    };
    apply_rules(
        &transaction,
        state.key(),
        user,
        rules,
        Base::Current,
        approver.id,
        None,
    )?;
    transaction.commit()?;
    Ok(StatusCode::NO_CONTENT)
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
    /// Only this person's devices.
    user: Option<i64>,
}

async fn get_usage(
    State(state): State<Shared>,
    _: User,
    Query(range): Query<Range>,
) -> ApiResult<Json<Vec<Value>>> {
    let today = crate::zone::today(crate::zone::get(&state.db()));
    let to = range.to.unwrap_or(today);
    let from = range
        .from
        .unwrap_or_else(|| to - chrono::Duration::days(30));
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT d.name, u.day, u.grp, u.seconds FROM usage u JOIN devices d ON d.id = u.device_id
         WHERE u.day >= ?1 AND u.day <= ?2 AND (?3 IS NULL OR d.user_id = ?3)
         ORDER BY u.day, d.name, u.grp",
    )?;
    let rows = statement
        .query_map(
            params![from.to_string(), to.to_string(), range.user],
            |row| {
                Ok(json!({
                    "device": row.get::<_, String>(0)?,
                    "day": row.get::<_, String>(1)?,
                    "group": row.get::<_, String>(2)?,
                    "seconds": row.get::<_, i64>(3)?,
                }))
            },
        )?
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
    viewer: User,
    Query(range): Query<Range>,
) -> ApiResult<Json<Vec<Value>>> {
    let today = crate::zone::today(crate::zone::get(&state.db()));
    let to = range.to.unwrap_or(today);
    let from = range
        .from
        .unwrap_or_else(|| to - chrono::Duration::days(30));
    let db = state.db();
    type Row = (String, String, String, i64, Option<i64>);
    let rows: Vec<Row> = db
        .prepare(
            "SELECT d.name, a.day, a.app, a.seconds, d.user_id
             FROM app_usage a JOIN devices d ON d.id = a.device_id
             WHERE a.day >= ?1 AND a.day <= ?2 AND (?3 IS NULL OR d.user_id = ?3)
             ORDER BY a.day, d.name, a.app",
        )?
        .query_map(
            params![from.to_string(), to.to_string(), range.user],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?
        .collect::<Result<_, _>>()?;

    let mut sorted: BTreeMap<Option<i64>, Sorted> = BTreeMap::new();
    // Added up, since a person's websites share one line per group for others.
    let mut totals: BTreeMap<(String, String, String, Option<String>), i64> = BTreeMap::new();
    for (device, day, app, seconds, owner) in rows {
        let groups = match sorted.entry(owner) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(match owner {
                Some(owner) => Sorted::of(&db, owner)?,
                None => Sorted::default(),
            }),
        };
        let hidden =
            owner != Some(viewer.id) && kind_of(&app) == Kind::Site && !groups.is_public(&app);
        let group = groups.group_of(&app);
        let app = if hidden { PRIVATE_SITES.into() } else { app };
        *totals.entry((day, device, app, group)).or_default() += seconds;
    }
    Ok(Json(
        totals
            .into_iter()
            .map(|((day, device, app, group), seconds)| {
                json!({
                    "device": device,
                    "day": day,
                    "app": app,
                    "group": group,
                    "seconds": seconds,
                })
            })
            .collect(),
    ))
}

/// Someone's groups, with the websites they sorted themselves.
#[derive(Default)]
struct Sorted {
    limits: Limits,
}

impl Sorted {
    fn of(db: &Connection, person: i64) -> ApiResult<Sorted> {
        let limits = rules_of(db, person)?.map(|r| r.limits).unwrap_or_default();
        Ok(Sorted {
            limits: limits.with_own_sites(&own_sites(db, person)?),
        })
    }

    fn group_of(&self, app: &str) -> Option<String> {
        self.limits.group_of(app).map(|g| g.name.clone())
    }

    fn is_public(&self, app: &str) -> bool {
        self.limits.group_of(app).is_some_and(|g| g.public)
    }
}

/// The websites someone sorted into groups themselves. One put in a group
/// that has since become public, or lost its limit, no longer counts there.
fn own_sites(db: &Connection, person: i64) -> ApiResult<BTreeMap<String, String>> {
    let limits = rules_of(db, person)?.map(|r| r.limits).unwrap_or_default();
    let approver = db::user_by_id(db, person)?.is_some_and(|u| u.role == Role::Approver);
    let allowed: BTreeSet<&str> = limits
        .groups
        .iter()
        .filter(|g| g.takes_own_sites() || (approver && !g.public))
        .map(|g| g.name.as_str())
        .collect();
    Ok(db
        .prepare("SELECT site, grp FROM own_sites WHERE user_id = ?1")?
        .query_map([person], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|(_, group)| allowed.contains(group.as_str()))
        .collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SortSite {
    site: String,
    /// None takes it out of its group.
    group: Option<String>,
}

/// How many websites one person can sort.
const MAX_OWN_SITES: i64 = 5000;

/// Sorts one of your own websites, seen by nobody else. Members only use
/// groups that limit them, so this can't give them more time than the rules
/// already do.
async fn put_my_site(
    State(state): State<Shared>,
    user: User,
    Json(body): Json<SortSite>,
) -> ApiResult<StatusCode> {
    let site =
        site_of(&body.site).ok_or_else(|| ApiError::BadRequest("that isn't a website".into()))?;
    let db = state.db();
    let Some(name) = body.group else {
        db.execute(
            "DELETE FROM own_sites WHERE user_id = ?1 AND site = ?2",
            params![user.id, site],
        )?;
        return Ok(StatusCode::NO_CONTENT);
    };
    let limits = rules_of(&db, user.id)?
        .map(|r| r.limits)
        .unwrap_or_default();
    if let Some(shared) = limits.group_of(&site) {
        return Err(ApiError::Conflict(format!(
            "the rules put it in {} for everyone: ask to move it",
            shared.name
        )));
    }
    let group = limits
        .groups
        .iter()
        .find(|g| g.name == name)
        .ok_or_else(|| ApiError::BadRequest(format!("there's no group {name}")))?;
    if group.public {
        return Err(ApiError::BadRequest(format!(
            "{name} shows its websites to everyone: add it through the rules"
        )));
    }
    if user.role != Role::Approver && !group.takes_own_sites() {
        return Err(ApiError::BadRequest(format!(
            "{name} has no limit: ask an approver to add it"
        )));
    }
    let count: i64 = db.query_row(
        "SELECT count(*) FROM own_sites WHERE user_id = ?1",
        [user.id],
        |row| row.get(0),
    )?;
    if count >= MAX_OWN_SITES {
        return Err(ApiError::BadRequest("too many websites sorted".into()));
    }
    db.execute(
        "INSERT INTO own_sites (user_id, site, grp) VALUES (?1, ?2, ?3)
         ON CONFLICT (user_id, site) DO UPDATE SET grp = excluded.grp",
        params![user.id, site, name],
    )?;
    Ok(StatusCode::NO_CONTENT)
}

/// The longest name an approver can give.
const MAX_LABEL: usize = 80;
/// The longest raw name a label can be set for.
const MAX_RAW_NAME: usize = 300;

/// Every name devices have recorded, and the names approvers gave them.
async fn get_names(State(state): State<Shared>, user: User) -> ApiResult<Json<Value>> {
    let db = state.db();
    let groups = Sorted::of(&db, user.id)?;
    let own: BTreeSet<String> = db
        .prepare(
            "SELECT DISTINCT a.app FROM app_usage a JOIN devices d ON d.id = a.device_id
             WHERE d.user_id = ?1",
        )?
        .query_map([user.id], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    // Others' websites stay theirs, except in public groups.
    let visible =
        |name: &str| kind_of(name) != Kind::Site || own.contains(name) || groups.is_public(name);
    let recorded: Vec<String> = db
        .prepare("SELECT DISTINCT app FROM app_usage ORDER BY app COLLATE NOCASE")?
        .query_map([], |row| row.get::<_, String>(0))?
        .filter(|name| name.as_ref().map_or(true, |name| visible(name)))
        .collect::<Result<_, _>>()?;
    let labels: serde_json::Map<String, Value> = db
        .prepare("SELECT name, label FROM program_names")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, Value::String(row.get(1)?)))
        })?
        .filter(|entry| entry.as_ref().map_or(true, |(name, _)| visible(name)))
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({ "recorded": recorded, "labels": labels })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameChange {
    name: String,
    /// Empty goes back to the built-in name, or the raw one.
    label: String,
}

/// Approvers only. Names are shared by the household, as the dashboard is.
async fn put_name(
    State(state): State<Shared>,
    _: Approver,
    Json(body): Json<NameChange>,
) -> ApiResult<StatusCode> {
    let name = body.name.trim();
    let label = body.label.trim();
    if name.is_empty() || name.chars().count() > MAX_RAW_NAME {
        return Err(ApiError::BadRequest("unknown program name".into()));
    }
    if label.chars().count() > MAX_LABEL {
        return Err(ApiError::BadRequest(format!(
            "names are at most {MAX_LABEL} characters"
        )));
    }
    let db = state.db();
    if label.is_empty() {
        db.execute("DELETE FROM program_names WHERE name = ?1", [name])?;
    } else {
        db.execute(
            "INSERT INTO program_names (name, label) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET label = excluded.label",
            [name, label],
        )?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct EventQuery {
    limit: Option<u32>,
    /// Only this person's devices, and the server's own events.
    user: Option<i64>,
}

async fn get_events(
    State(state): State<Shared>,
    _: User,
    Query(query): Query<EventQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT e.id, d.name, e.at, e.received_at, e.message, e.kind
         FROM events e LEFT JOIN devices d ON d.id = e.device_id
         WHERE ?2 IS NULL OR d.id IS NULL OR d.user_id = ?2
         ORDER BY e.at DESC, e.id DESC LIMIT ?1",
    )?;
    let rows = statement
        .query_map(params![limit, query.user], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "device": row.get::<_, Option<String>>(1)?,
                "at": row.get::<_, i64>(2)?,
                "received_at": row.get::<_, i64>(3)?,
                "message": row.get::<_, String>(4)?,
                "kind": row.get::<_, String>(5)?,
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
    match db::latest_config(&db, device.owner)? {
        Some((version, _, signed)) if version > have => {
            Ok(([(CONTENT_TYPE, "application/json")], signed).into_response())
        }
        _ => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

/// The build a device runs, from its `User-Agent`:
/// `pact-agent/<commit> (<os>)`. Anything else is ignored.
fn program(headers: &HeaderMap) -> Option<(String, String)> {
    let agent = headers.get("user-agent")?.to_str().ok()?;
    let (version, os) = agent.strip_prefix("pact-agent/")?.split_once(" (")?;
    let os = os.strip_suffix(')')?;
    let plain = |text: &str, max: usize| {
        !text.is_empty()
            && text.len() <= max
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
    };
    (plain(version, 64) && plain(os, 16)).then(|| (version.to_owned(), os.to_owned()))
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
    /// How often the device recounted the day under new rules: totals can
    /// then move from one group to another, and go down.
    #[serde(default)]
    pub recounts: u32,
    /// Groups used in sessions: where each is, as the device knows.
    #[serde(default)]
    pub sessions: BTreeMap<String, pact_core::Session>,
}

/// Groups with sessions a report may carry per day, and their longest name.
const MAX_SESSIONS_PER_DAY: usize = 50;
const MAX_SESSION_GROUP: usize = 120;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceEvent {
    pub at: i64,
    /// Absent from agents that predate it: then it's info.
    #[serde(default)]
    pub kind: EventKind,
    pub message: String,
}

async fn device_report(
    State(state): State<Shared>,
    device: Device,
    headers: HeaderMap,
    Json(report): Json<Report>,
) -> ApiResult<Json<Value>> {
    if report.events.len() > MAX_EVENTS_PER_REPORT
        || report.usage.len() > MAX_DAYS_PER_REPORT
        || report.usage.iter().any(|day| {
            day.sessions.len() > MAX_SESSIONS_PER_DAY
                || day
                    .sessions
                    .keys()
                    .any(|g| g.chars().count() > MAX_SESSION_GROUP)
                || day.apps.len() > pact_core::MAX_APPS_PER_DAY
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
    // What's worth a notification, once the report is stored.
    let mut notable: Vec<(EventKind, i64, String)> = Vec::new();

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
        let message = format!("clock is {minutes} minutes {direction} the server");
        db::add_event(
            &transaction,
            Some(device.id),
            server_time,
            EventKind::Problem,
            &message,
        )?;
        notable.push((EventKind::Problem, server_time, message));
    } else if was_off && !is_off {
        db::add_event(
            &transaction,
            Some(device.id),
            server_time,
            EventKind::Info,
            "clock is correct again",
        )?;
    }
    transaction.execute(
        "UPDATE devices SET last_seen = ?1, clock_offset = ?2 WHERE id = ?3",
        params![server_time, offset, device.id],
    )?;
    if let Some((version, os)) = program(&headers) {
        transaction.execute(
            "UPDATE devices SET program_version = ?1, program_os = ?2 WHERE id = ?3",
            params![version, os, device.id],
        )?;
    }

    // Usage only goes up within a day, unless the device recounted it under
    // new rules. Otherwise a lower number means the device lost or reset its
    // count, which is worth knowing; the higher one is kept.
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
                && day.recounts == 0
            {
                // Said once per group and day: a device that lost its count
                // reports less every minute until it catches up.
                let said: bool = transaction.query_row(
                    "SELECT EXISTS (SELECT 1 FROM events WHERE device_id = ?1 AND message LIKE ?2)",
                    params![device.id, format!("{group} on {day_text} went down from %")],
                    |row| row.get(0),
                )?;
                if said {
                    continue;
                }
                let message = format!(
                    "{group} on {day_text} went down from {} to {} minutes",
                    stored / 60,
                    seconds / 60
                );
                db::add_event(
                    &transaction,
                    Some(device.id),
                    server_time,
                    EventKind::Problem,
                    &message,
                )?;
                notable.push((EventKind::Problem, server_time, message));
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
        for (group, session) in &day.sessions {
            let state =
                serde_json::to_string(session).map_err(|e| ApiError::Internal(e.to_string()))?;
            transaction.execute(
                "INSERT INTO group_sessions (device_id, day, grp, state) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (device_id, day, grp) DO UPDATE SET state = excluded.state",
                params![device.id, day.day.to_string(), group, state],
            )?;
        }
    }

    for event in &report.events {
        let message: String = event.message.chars().take(MAX_EVENT_LENGTH).collect();
        db::add_event(
            &transaction,
            Some(device.id),
            event.at,
            event.kind,
            &message,
        )?;
        if !event.kind.is_info() {
            notable.push((event.kind, event.at, message));
        }
    }

    // Budgets are shared: tell the device what the others used on its
    // latest day, so it can count that against the limits too.
    let others = match report.usage.iter().map(|u| u.day).max() {
        Some(day) => {
            // Only the same person's devices: each has their own budgets.
            let mut statement = transaction.prepare(
                "SELECT grp, SUM(seconds) FROM usage
                 WHERE day = ?1 AND device_id != ?2
                   AND device_id IN (SELECT id FROM devices WHERE user_id = ?3)
                 GROUP BY grp",
            )?;
            let seconds = statement
                .query_map(params![day.to_string(), device.id, device.owner], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<BTreeMap<_, _>, _>>()?;
            json!({ "day": day, "seconds": seconds })
        }
        None => Value::Null,
    };

    // What the server holds for this device on that day: a device that
    // comes back to a day it already reported, as after its clock was set
    // to another date and back, carries on from there rather than zero.
    let own = match report.usage.iter().map(|u| u.day).max() {
        Some(day) => {
            let groups = transaction
                .prepare("SELECT grp, seconds FROM usage WHERE device_id = ?1 AND day = ?2")?
                .query_map(params![device.id, day.to_string()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<BTreeMap<_, _>, _>>()?;
            let apps = transaction
                .prepare("SELECT app, seconds FROM app_usage WHERE device_id = ?1 AND day = ?2")?
                .query_map(params![device.id, day.to_string()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<BTreeMap<_, _>, _>>()?;
            json!({ "day": day, "seconds": groups, "apps": apps })
        }
        None => Value::Null,
    };

    let (extra, less) = match report.usage.iter().map(|u| u.day).max() {
        Some(day) => {
            let mut statement = transaction.prepare(
                "SELECT grp, SUM(minutes) * 60 FROM extensions
                 WHERE user_id = ?1 AND day = ?2 GROUP BY grp",
            )?;
            let net = statement
                .query_map(params![device.owner, day.to_string()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<BTreeMap<_, _>, _>>()?;
            // Time given and taken away apart: devices from before "less"
            // only read non-negative extra time.
            let given: BTreeMap<&String, i64> = net.iter().map(|(g, &s)| (g, s.max(0))).collect();
            let taken: BTreeMap<&String, i64> = net
                .iter()
                .filter(|&(_, &s)| s < 0)
                .map(|(g, &s)| (g, -s))
                .collect();
            (
                json!({ "day": day, "seconds": given }),
                json!({ "day": day, "seconds": taken }),
            )
        }
        None => (Value::Null, Value::Null),
    };

    // What the person took themselves, with when: for sessions, time taken
    // well into a break waits for the next one.
    let taken = match report.usage.iter().map(|u| u.day).max() {
        Some(day) => {
            let grants = transaction
                .prepare(
                    "SELECT grp, minutes * 60, created_at FROM extensions
                     WHERE user_id = ?1 AND created_by = ?1 AND day = ?2 AND minutes > 0
                       AND free = 0
                       AND (SELECT role FROM users WHERE id = ?1) = 'member'",
                )?
                .query_map(params![device.owner, day.to_string()], |row| {
                    Ok(json!({
                        "group": row.get::<_, String>(0)?,
                        "seconds": row.get::<_, i64>(1)?,
                        "at": row.get::<_, i64>(2)?,
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            json!({ "day": day, "grants": grants })
        }
        None => Value::Null,
    };

    let sessions = match report.usage.iter().map(|u| u.day).max() {
        Some(day) => {
            let groups = shared_sessions(&transaction, device.owner, day, Some(device.id))?;
            json!({ "day": day, "groups": groups })
        }
        None => Value::Null,
    };

    // Whether the owner can take more time themselves today, so devices
    // only offer the "More time…" and "Later tonight…" buttons when they can.
    // Before any usage, the server's date stands in for the device's day.
    let day = report
        .usage
        .iter()
        .map(|u| u.day)
        .max()
        .unwrap_or_else(|| crate::zone::today(crate::zone::get(&transaction)));
    let more_time = can_take_time(&transaction, device.owner, day)?;
    let own_sites = own_sites(&transaction, device.owner)?;
    let updates: bool = transaction.query_row(
        "SELECT auto_update FROM devices WHERE id = ?1",
        [device.id],
        |row| row.get(0),
    )?;

    transaction.commit()?;
    for (topic, message) in report_notifications(&device, &notable, server_time) {
        let targets = push::targets(&db, topic, Audience::All)?;
        push::send(&state, targets, message);
    }
    Ok(Json(json!({
        "server_time": server_time,
        "time_zone": crate::zone::for_device(crate::zone::get(&db), server_time),
        "device": device.name,
        "owner": device.owner,
        "others": others,
        "own": own,
        "extra": extra,
        "less": less,
        "sessions": sessions,
        "taken": taken,
        "more_time": more_time,
        "updates": updates,
        "sites": own_sites,
    })))
}

/// The sessions of `user`'s devices on `day`, the furthest along per group,
/// leaving out `except`.
fn shared_sessions(
    db: &Connection,
    user: i64,
    day: NaiveDate,
    except: Option<i64>,
) -> ApiResult<BTreeMap<String, pact_core::Session>> {
    let mut statement = db.prepare(
        "SELECT grp, state FROM group_sessions
         WHERE day = ?1 AND (?2 IS NULL OR device_id != ?2)
           AND device_id IN (SELECT id FROM devices WHERE user_id = ?3)",
    )?;
    let rows = statement
        .query_map(params![day.to_string(), except, user], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut merged: BTreeMap<String, pact_core::Session> = BTreeMap::new();
    for (group, state) in rows {
        if let Ok(session) = serde_json::from_str::<pact_core::Session>(&state) {
            merged.entry(group).or_default().merge(&session);
        }
    }
    Ok(merged)
}

#[derive(Deserialize)]
struct SessionQuery {
    user: Option<i64>,
    day: Option<NaiveDate>,
}

/// Where someone's groups used in sessions are on a day, today by default.
async fn get_sessions(
    State(state): State<Shared>,
    user: User,
    Query(query): Query<SessionQuery>,
) -> ApiResult<Json<Value>> {
    let db = state.db();
    let zone = crate::zone::get(&db);
    let day = query.day.unwrap_or_else(|| crate::zone::today(zone));
    let groups = shared_sessions(&db, query.user.unwrap_or(user.id), day, None)?;
    Ok(Json(json!({ "day": day, "now": now(), "groups": groups })))
}

/// Approvers always can; members while their daily allowance lasts.
fn can_take_time(db: &Connection, user: i64, day: NaiveDate) -> ApiResult<bool> {
    let role: Option<String> = db
        .query_row("SELECT role FROM users WHERE id = ?1", [user], |row| {
            row.get(0)
        })
        .optional()?;
    if role.as_deref() == Some("approver") {
        return Ok(true);
    }
    let (daily, used) = allowance(db, user, day)?;
    Ok(daily > used)
}

// ---------------------------------------------------------------- more time

/// More time for one day is capped, so a typo can't lift a limit for good.
const MAX_EXTRA_MINUTES: u32 = 12 * 60;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewExtension {
    /// Whose budget. Without it, your own.
    #[serde(default)]
    user: Option<i64>,
    /// The budget day, as the devices count it (the dashboard knows when
    /// the day starts).
    day: NaiveDate,
    group: String,
    /// Negative takes time away, for approvers.
    minutes: i32,
    #[serde(default)]
    note: String,
}

/// A member's daily allowance, and what they gave themselves on `day`.
fn allowance(db: &Connection, user: i64, day: NaiveDate) -> ApiResult<(u32, u32)> {
    let daily: i64 = db
        .query_row(
            "SELECT daily_extra_minutes FROM users WHERE id = ?1",
            [user],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(ApiError::NotFound)?;
    let used: i64 = db.query_row(
        "SELECT coalesce(sum(minutes), 0) FROM extensions
         WHERE user_id = ?1 AND created_by = ?1 AND day = ?2 AND free = 0",
        params![user, day.to_string()],
        |row| row.get(0),
    )?;
    Ok((daily.max(0) as u32, used.max(0) as u32))
}

#[derive(Deserialize)]
struct AllowanceQuery {
    user: Option<i64>,
    /// The budget day; today by default.
    day: Option<NaiveDate>,
}

async fn get_allowance(
    State(state): State<Shared>,
    user: User,
    Query(query): Query<AllowanceQuery>,
) -> ApiResult<Json<Value>> {
    let who = query.user.unwrap_or(user.id);
    let db = state.db();
    let day = query
        .day
        .unwrap_or_else(|| crate::zone::today(crate::zone::get(&db)));
    let (daily, used) = allowance(&db, who, day)?;
    Ok(Json(json!({
        "daily_minutes": daily,
        "used_minutes": used,
        "left_minutes": daily.saturating_sub(used),
        "day": day,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetAllowance {
    daily_minutes: u32,
}

async fn set_allowance(
    State(state): State<Shared>,
    _: Approver,
    Path(id): Path<i64>,
    Json(body): Json<SetAllowance>,
) -> ApiResult<StatusCode> {
    if body.daily_minutes > MAX_EXTRA_MINUTES {
        return Err(ApiError::BadRequest(format!(
            "at most {MAX_EXTRA_MINUTES} minutes a day"
        )));
    }
    let changed = state.db().execute(
        "UPDATE users SET daily_extra_minutes = ?1 WHERE id = ?2",
        params![body.daily_minutes, id],
    )?;
    if changed == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Approvers give more time to anyone, themselves included. Members give
/// themselves time from their daily allowance, for today only, and the
/// approvers are told. Takes effect at each device's next report, within a
/// minute.
async fn add_extension(
    State(state): State<Shared>,
    user: User,
    Json(body): Json<NewExtension>,
) -> ApiResult<Json<Value>> {
    if body.minutes == 0 || body.minutes.unsigned_abs() > MAX_EXTRA_MINUTES {
        return Err(ApiError::BadRequest(format!(
            "give or take between 1 and {MAX_EXTRA_MINUTES} minutes"
        )));
    }
    let owner = body.user.unwrap_or(user.id);
    let group = body.group.trim();
    if group.is_empty() {
        return Err(ApiError::BadRequest("which group?".into()));
    }
    let less = body.minutes < 0;
    if less && group == pact_core::NIGHT_DELAY {
        return Err(ApiError::BadRequest(
            "night mode can be moved later, not earlier".into(),
        ));
    }
    if less && user.role != Role::Approver {
        return Err(ApiError::Forbidden);
    }
    let db = state.db();
    if !db::user_exists(&db, owner)? {
        return Err(ApiError::BadRequest("no such person".into()));
    }
    let approver = user.role == Role::Approver;
    if !approver {
        if owner != user.id {
            return Err(ApiError::Forbidden);
        }
        // Today as the devices count it is within a day of the server's.
        let today = crate::zone::today(crate::zone::get(&db));
        if (body.day - today).num_days().abs() > 1 {
            return Err(ApiError::BadRequest("more time is for today only".into()));
        }
        let (daily, used) = allowance(&db, user.id, body.day)?;
        let left = daily.saturating_sub(used);
        if body.minutes.unsigned_abs() > left {
            return Err(ApiError::BadRequest(if left == 0 {
                "no more time left today".into()
            } else {
                format!("only {left} minutes left today")
            }));
        }
    }
    db.execute(
        "INSERT INTO extensions (user_id, day, grp, minutes, note, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            owner,
            body.day.to_string(),
            group,
            body.minutes,
            body.note.trim(),
            user.id,
            now()
        ],
    )?;
    let id = db.last_insert_rowid();
    if !approver && !less && group != pact_core::NIGHT_DELAY {
        move_night_along(&db, owner, body.day, group, body.minutes)?;
    }
    if !approver {
        let targets = push::targets(
            &db,
            Topic::Requests,
            Audience::Approvers { except: user.id },
        )?;
        drop(db);
        push::send(
            &state,
            targets,
            Message {
                title: if group == pact_core::NIGHT_DELAY {
                    format!(
                        "{} moved night mode {} minutes later tonight",
                        user.name, body.minutes
                    )
                } else {
                    format!(
                        "{} took {} more minutes for {group}",
                        user.name, body.minutes
                    )
                },
                body: match body.note.trim() {
                    "" => "From their daily allowance.".to_owned(),
                    note => note.to_owned(),
                },
                url: format!("/?user={}", user.id),
                tag: format!("extension-{id}"),
                action: None,
            },
        );
    } else if owner != user.id {
        let targets = push::targets(&db, Topic::Requests, Audience::User(owner))?;
        drop(db);
        push::send(
            &state,
            targets,
            Message {
                title: if group == pact_core::NIGHT_DELAY {
                    format!("Night mode {} minutes later tonight", body.minutes)
                } else if less {
                    format!("{} minutes less for {group}", -body.minutes)
                } else {
                    format!("{} more minutes for {group}", body.minutes)
                },
                body: decision_body(&user, &body.note, "For today.".into()),
                url: "/".into(),
                tag: format!("extension-{id}"),
                action: None,
            },
        );
    }
    Ok(Json(json!({ "id": id })))
}

/// When more time someone took for `group` would have them playing into
/// tonight's night mode, moves night mode back by that overlap, at most the
/// time taken: they can use it, and it comes from their allowance once.
fn move_night_along(
    db: &Connection,
    user: i64,
    day: NaiveDate,
    group: &str,
    minutes: i32,
) -> ApiResult<()> {
    let Some(rules) = rules_of(db, user)? else {
        return Ok(());
    };
    let net = |grp: &str| -> ApiResult<i64> {
        Ok(db.query_row(
            "SELECT coalesce(sum(minutes), 0) FROM extensions
             WHERE user_id = ?1 AND day = ?2 AND grp = ?3",
            params![user, day.to_string(), grp],
            |row| row.get(0),
        )?)
    };
    let delayed = net(pact_core::NIGHT_DELAY)?;
    if delayed >= i64::from(MAX_EXTRA_MINUTES) {
        return Ok(());
    }

    // When the group's time runs out, the grant included, if played on.
    let limits = rules.limits.on(day);
    let mut ledger = pact_core::Ledger::new(day);
    ledger.others = db
        .prepare(
            "SELECT grp, SUM(seconds) FROM usage
             WHERE day = ?1 AND device_id IN (SELECT id FROM devices WHERE user_id = ?2)
             GROUP BY grp",
        )?
        .query_map(params![day.to_string(), user], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u64,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let given = net(group)?;
    let seconds = |m: i64| m.unsigned_abs() * 60;
    if given > 0 {
        ledger.set_extra([(group.to_owned(), seconds(given))].into());
    } else if given < 0 {
        ledger.set_less([(group.to_owned(), seconds(given))].into());
    }
    ledger.sessions = shared_sessions(db, user, day, None)?;
    ledger.taken = db
        .prepare(
            "SELECT minutes * 60, created_at FROM extensions
             WHERE user_id = ?1 AND created_by = ?1 AND day = ?2 AND grp = ?3
               AND minutes > 0 AND free = 0",
        )?
        .query_map(params![user, day.to_string(), group], |row| {
            Ok(pact_core::Taken {
                group: group.to_owned(),
                seconds: row.get::<_, i64>(0)?.max(0) as u64,
                at: row.get(1)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let Some(until) = ledger.playable_until(&limits, group, now()) else {
        return Ok(());
    };

    // Tonight's night mode, the earliest on any of the person's devices.
    let zone = crate::zone::get(db);
    let local = chrono::Utc::now().with_timezone(&zone).naive_local();
    let delays: Vec<pact_core::Delay> = pact_core::Delay::for_day(
        day,
        rules.limits.day_starts,
        u32::try_from(delayed.max(0)).unwrap_or(0),
    )
    .into_iter()
    .collect();
    let names: Vec<String> = db
        .prepare("SELECT name FROM devices WHERE user_id = ?1")?
        .query_map([user], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let starts = names
        .iter()
        .map(|n| Some(n.as_str()))
        .chain([None])
        .filter_map(|device| {
            let night = rules.night.for_device(device).delayed(delays.clone());
            if night.is_night(local) {
                return None;
            }
            let start = night.next_start(local)?;
            start.and_local_timezone(zone).earliest()
        })
        .map(|start| start.timestamp())
        .min();
    let Some(start) = starts else {
        return Ok(());
    };
    let overlap = (until - start + 59) / 60;
    let along = overlap.min(i64::from(minutes));
    if along > 0 {
        db.execute(
            "INSERT INTO extensions (user_id, day, grp, minutes, note, created_by, created_at, free)
             VALUES (?1, ?2, ?3, ?4, ?5, ?1, ?6, 1)",
            params![
                user,
                day.to_string(),
                pact_core::NIGHT_DELAY,
                along,
                format!("along with the {group} time"),
                now()
            ],
        )?;
    }
    Ok(())
}

/// More time given, newest first, optionally for one person or a range.
async fn list_extensions(
    State(state): State<Shared>,
    _: User,
    Query(range): Query<Range>,
) -> ApiResult<Json<Vec<Value>>> {
    let today = crate::zone::today(crate::zone::get(&state.db()));
    let to = range.to.unwrap_or(today + chrono::Duration::days(1));
    let from = range
        .from
        .unwrap_or_else(|| to - chrono::Duration::days(30));
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT e.id, e.user_id, o.name, e.day, e.grp, e.minutes, e.note, b.name, e.created_at,
                e.created_by = e.user_id AND o.role = 'member' AND e.free = 0 AND e.minutes > 0
         FROM extensions e JOIN users o ON o.id = e.user_id JOIN users b ON b.id = e.created_by
         WHERE e.day >= ?1 AND e.day <= ?2 AND (?3 IS NULL OR e.user_id = ?3)
         ORDER BY e.id DESC",
    )?;
    let rows = statement
        .query_map(
            params![from.to_string(), to.to_string(), range.user],
            |row| {
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "user_id": row.get::<_, i64>(1)?,
                    "user": row.get::<_, String>(2)?,
                    "day": row.get::<_, String>(3)?,
                    "group": row.get::<_, String>(4)?,
                    "minutes": row.get::<_, i64>(5)?,
                    "note": row.get::<_, String>(6)?,
                    "by": row.get::<_, String>(7)?,
                    "created_at": row.get::<_, i64>(8)?,
                    // Taken by a member from their allowance.
                    "taken": row.get::<_, bool>(9)?,
                }))
            },
        )?
        .collect::<Result<_, _>>()?;
    Ok(Json(rows))
}

/// Limit notices older than this when they arrive aren't worth a ping.
const LIMIT_NOTICE_FRESH: i64 = 10 * 60;

/// One notification for a report's problems, and one for its latest fresh
/// limit notice.
/// `text` made safe for a URL's query string.
fn query_value(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn report_notifications(
    device: &Device,
    notable: &[(EventKind, i64, String)],
    now: i64,
) -> Vec<(Topic, Message)> {
    let owner = device.owner;
    let device = device.name.as_str();
    let mut out = Vec::new();
    let problems: Vec<&(EventKind, i64, String)> = notable
        .iter()
        .filter(|(kind, _, _)| *kind == EventKind::Problem)
        .collect();
    if let Some((_, first_at, first)) = problems.first() {
        let (title, body) = if problems.len() == 1 {
            (device.to_owned(), first.clone())
        } else {
            let mut lines: Vec<String> = problems.iter().take(3).map(|p| p.2.clone()).collect();
            if problems.len() > 3 {
                lines.push(format!("…and {} more", problems.len() - 3));
            }
            (
                format!("{device}: {} problems", problems.len()),
                lines.join("\n"),
            )
        };
        out.push((
            Topic::Problems,
            Message {
                title,
                body,
                url: "/".into(),
                tag: format!("problem-{device}-{first_at}"),
                action: None,
            },
        ));
    }
    if let Some((_, _, message)) = notable
        .iter()
        .rev()
        .find(|(kind, at, _)| *kind == EventKind::Limit && now - at <= LIMIT_NOTICE_FRESH)
    {
        // Budget notices start with the group: "Games: 5 minutes left today."
        let url = match message.split_once(": ") {
            Some((group, _)) => format!("/?user={owner}&more={}", query_value(group)),
            None => format!("/?user={owner}"),
        };
        out.push((
            Topic::Limits,
            Message {
                title: device.to_owned(),
                body: message.clone(),
                url: url.clone(),
                tag: format!("limit-{device}"),
                action: Some(push::Action {
                    title: "More time…".into(),
                    url,
                }),
            },
        ));
    }
    out
}

// ------------------------------------------------------------ notifications

const MAX_PUSH_LABEL: usize = 100;

fn default_topics(user: &User) -> Vec<Topic> {
    match user.role {
        Role::Approver => vec![Topic::Problems, Topic::Requests],
        Role::Member => vec![Topic::Requests],
    }
}

async fn list_push(State(state): State<Shared>, user: User) -> ApiResult<Json<Value>> {
    let db = state.db();
    let mut statement = db.prepare(
        "SELECT id, endpoint, label, topics, created_at, last_error
         FROM push_subscriptions WHERE user_id = ?1 ORDER BY id",
    )?;
    let subscriptions: Vec<Value> = statement
        .query_map([user.id], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "endpoint": row.get::<_, String>(1)?,
                "label": row.get::<_, String>(2)?,
                "topics": push::topics_from_text(&row.get::<_, String>(3)?),
                "created_at": row.get::<_, i64>(4)?,
                "last_error": row.get::<_, Option<String>>(5)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({
        "public_key": state.push().public_key,
        "default_topics": default_topics(&user),
        "subscriptions": subscriptions,
    })))
}

#[derive(Deserialize)]
struct NewSubscription {
    endpoint: String,
    keys: SubscriptionKeys,
    #[serde(default)]
    label: String,
    topics: Option<Vec<Topic>>,
}

#[derive(Deserialize)]
struct SubscriptionKeys {
    p256dh: String,
    auth: String,
}

/// Saves this browser's subscription. Subscribing again from the same browser
/// replaces it, under whoever is logged in now.
async fn subscribe_push(
    State(state): State<Shared>,
    user: User,
    headers: HeaderMap,
    Json(body): Json<NewSubscription>,
) -> ApiResult<Json<Value>> {
    push::check_subscription(&body.endpoint, &body.keys.p256dh, &body.keys.auth)
        .map_err(ApiError::BadRequest)?;
    // Push services want a way to reach whoever runs the server: its address.
    let contact = headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .filter(|origin| origin.starts_with("https://"))
        .map(str::to_owned)
        .unwrap_or_else(|| "mailto:pact@localhost".into());
    let topics = body.topics.unwrap_or_else(|| default_topics(&user));
    let label: String = body.label.trim().chars().take(MAX_PUSH_LABEL).collect();
    let db = state.db();
    db.execute(
        "INSERT INTO push_subscriptions
             (user_id, endpoint, p256dh, auth, label, topics, contact, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (endpoint) DO UPDATE SET
             user_id = excluded.user_id, p256dh = excluded.p256dh, auth = excluded.auth,
             label = excluded.label, topics = excluded.topics, contact = excluded.contact,
             last_error = NULL",
        params![
            user.id,
            body.endpoint,
            body.keys.p256dh,
            body.keys.auth,
            label,
            push::topics_to_text(&topics),
            contact,
            now()
        ],
    )?;
    let id: i64 = db.query_row(
        "SELECT id FROM push_subscriptions WHERE endpoint = ?1",
        [&body.endpoint],
        |row| row.get(0),
    )?;
    Ok(Json(json!({ "id": id })))
}

/// Only your own subscriptions can be changed.
fn own_subscription(db: &Connection, user: &User, id: i64) -> ApiResult<()> {
    let owner: Option<i64> = db
        .query_row(
            "SELECT user_id FROM push_subscriptions WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    match owner {
        Some(owner) if owner == user.id => Ok(()),
        _ => Err(ApiError::NotFound),
    }
}

#[derive(Deserialize)]
struct Topics {
    topics: Vec<Topic>,
}

async fn update_push(
    State(state): State<Shared>,
    user: User,
    Path(id): Path<i64>,
    Json(body): Json<Topics>,
) -> ApiResult<StatusCode> {
    let db = state.db();
    own_subscription(&db, &user, id)?;
    db.execute(
        "UPDATE push_subscriptions SET topics = ?1 WHERE id = ?2",
        params![push::topics_to_text(&body.topics), id],
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_push(
    State(state): State<Shared>,
    user: User,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let db = state.db();
    own_subscription(&db, &user, id)?;
    db.execute("DELETE FROM push_subscriptions WHERE id = ?1", [id])?;
    Ok(StatusCode::NO_CONTENT)
}

async fn test_push(
    State(state): State<Shared>,
    user: User,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let db = state.db();
    own_subscription(&db, &user, id)?;
    let targets = push::targets(&db, Topic::Problems, Audience::Subscription(id))?;
    drop(db);
    push::send(
        &state,
        targets,
        Message {
            title: "Pact".into(),
            body: "Notifications work here.".into(),
            url: "/account".into(),
            // Each test pops up on its own, even if an earlier one is still
            // in the notification centre.
            tag: format!("test-{}", now()),
            action: None,
        },
    );
    Ok(StatusCode::NO_CONTENT)
}
