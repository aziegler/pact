use std::path::Path;

use pact_core::EventKind;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::auth::{Role, hash_password};

const SCHEMA: &str = "
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS users (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role          TEXT NOT NULL CHECK (role IN ('approver', 'member')),
    created_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);

-- Every version ever signed, so the history of rules is kept.
CREATE TABLE IF NOT EXISTS configs (
    version     INTEGER PRIMARY KEY,
    config_json TEXT NOT NULL,
    signed      TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    created_by  INTEGER NOT NULL REFERENCES users (id),
    request_id  INTEGER REFERENCES requests (id)
);

CREATE TABLE IF NOT EXISTS requests (
    id            INTEGER PRIMARY KEY,
    proposed_by   INTEGER NOT NULL REFERENCES users (id),
    base_version  INTEGER,
    config_json   TEXT NOT NULL,
    note          TEXT NOT NULL DEFAULT '',
    status        TEXT NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending', 'approved', 'rejected')),
    created_at    INTEGER NOT NULL,
    decided_by    INTEGER REFERENCES users (id),
    decided_at    INTEGER,
    decision_note TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS devices (
    id             INTEGER PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE,
    token_hash     TEXT NOT NULL UNIQUE,
    revoked        INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL,
    last_seen      INTEGER,
    config_version INTEGER,
    -- Device clock minus server clock, in seconds, at the last report.
    clock_offset   INTEGER
);

CREATE TABLE IF NOT EXISTS usage (
    device_id INTEGER NOT NULL REFERENCES devices (id),
    day       TEXT NOT NULL,
    grp       TEXT NOT NULL,
    seconds   INTEGER NOT NULL,
    PRIMARY KEY (device_id, day, grp)
);

-- Time per program and day: the one in use, and those counted whenever open.
CREATE TABLE IF NOT EXISTS app_usage (
    device_id INTEGER NOT NULL REFERENCES devices (id),
    day       TEXT NOT NULL,
    app       TEXT NOT NULL,
    seconds   INTEGER NOT NULL,
    PRIMARY KEY (device_id, day, app)
);

CREATE TABLE IF NOT EXISTS events (
    id          INTEGER PRIMARY KEY,
    device_id   INTEGER REFERENCES devices (id),
    at          INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    message     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_at ON events (at);

-- Where each device's groups used in sessions are, per day: devices follow
-- the furthest along, so a break on one holds on the others.
CREATE TABLE IF NOT EXISTS group_sessions (
    device_id INTEGER NOT NULL REFERENCES devices (id),
    day       TEXT NOT NULL,
    grp       TEXT NOT NULL,
    state     TEXT NOT NULL,
    PRIMARY KEY (device_id, day, grp)
);

-- Names the dashboard shows for what devices record, set by approvers.
-- Devices keep recording the raw name.
CREATE TABLE IF NOT EXISTS program_names (
    name  TEXT PRIMARY KEY COLLATE NOCASE,
    label TEXT NOT NULL
);

-- Websites people sorted into groups themselves. Only they can read it.
CREATE TABLE IF NOT EXISTS own_sites (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    site    TEXT NOT NULL,
    grp     TEXT NOT NULL,
    PRIMARY KEY (user_id, site)
);

CREATE TABLE IF NOT EXISTS settings (
    name  TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- More time: extra minutes for one person, group and day.
CREATE TABLE IF NOT EXISTS extensions (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id),
    day        TEXT NOT NULL,
    grp        TEXT NOT NULL,
    minutes    INTEGER NOT NULL,
    note       TEXT NOT NULL DEFAULT '',
    created_by INTEGER NOT NULL REFERENCES users (id),
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS extensions_day ON extensions (user_id, day);

-- Browsers and phones that turned notifications on.
CREATE TABLE IF NOT EXISTS push_subscriptions (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    endpoint   TEXT NOT NULL UNIQUE,
    p256dh     TEXT NOT NULL,
    auth       TEXT NOT NULL,
    label      TEXT NOT NULL DEFAULT '',
    topics     TEXT NOT NULL,
    -- Who to contact about this server, for the push service: its address.
    contact    TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_error TEXT
);
";

/// Columns added after the first release, for databases that predate them.
fn migrate(db: &Connection) -> rusqlite::Result<()> {
    add_column(db, "events", "kind", "TEXT NOT NULL DEFAULT 'info'")?;
    // A pairing code, while one is waiting to be used: its hash, and until when.
    add_column(db, "devices", "pair_hash", "TEXT")?;
    add_column(db, "devices", "pair_expires", "INTEGER")?;
    // Which build each device runs, from its reports, for "update available".
    add_column(db, "devices", "program_version", "TEXT")?;
    add_column(db, "devices", "program_os", "TEXT")?;
    // Off holds a device at its build, such as while trying one.
    add_column(db, "devices", "auto_update", "INTEGER NOT NULL DEFAULT 1")?;
    // Rules, devices and requests belong to a person. Before, there was one
    // set of rules for everyone: it goes to the first approver.
    add_column(db, "configs", "user_id", "INTEGER REFERENCES users (id)")?;
    add_column(db, "devices", "user_id", "INTEGER REFERENCES users (id)")?;
    add_column(db, "requests", "user_id", "INTEGER REFERENCES users (id)")?;
    // More time a member may give themselves each day, in minutes.
    add_column(
        db,
        "users",
        "daily_extra_minutes",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    // Night mode moved along with more time someone took late in the evening:
    // it doesn't use their allowance a second time.
    add_column(db, "extensions", "free", "INTEGER NOT NULL DEFAULT 0")?;
    for table in ["configs", "devices", "requests"] {
        db.execute(
            &format!(
                "UPDATE {table} SET user_id = (SELECT min(id) FROM users WHERE role = 'approver')
                 WHERE user_id IS NULL"
            ),
            [],
        )?;
    }
    Ok(())
}

fn add_column(
    db: &Connection,
    table: &str,
    column: &str,
    declaration: &str,
) -> rusqlite::Result<()> {
    let exists = db
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"
        ))?
        .exists([column])?;
    if !exists {
        db.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {declaration}"
        ))?;
    }
    Ok(())
}

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(SCHEMA)?;
    migrate(&db)?;
    Ok(db)
}

pub fn open_in_memory() -> rusqlite::Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(SCHEMA)?;
    migrate(&db)?;
    Ok(db)
}

#[derive(Debug, Clone, Serialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub role: Role,
}

pub fn add_user(db: &Connection, name: &str, password: &str, role: Role) -> Result<i64, String> {
    if name.trim().is_empty() {
        return Err("the name can't be empty".into());
    }
    let hash = hash_password(password)?;
    db.execute(
        "INSERT INTO users (name, password_hash, role, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![name, hash, role.as_str(), crate::now()],
    )
    .map_err(|e| match e {
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            format!("a user called {name:?} already exists")
        }
        other => other.to_string(),
    })?;
    Ok(db.last_insert_rowid())
}

pub fn user_by_id(db: &Connection, id: i64) -> rusqlite::Result<Option<User>> {
    db.query_row(
        "SELECT id, name, role FROM users WHERE id = ?1",
        [id],
        user_from_row,
    )
    .optional()
}

pub fn user_from_row(row: &rusqlite::Row) -> rusqlite::Result<User> {
    let role: String = row.get(2)?;
    Ok(User {
        id: row.get(0)?,
        name: row.get(1)?,
        role: Role::parse(&role).unwrap_or(Role::Member),
    })
}

/// The latest signed config: its version and signed text.
/// A person's rules in force: version, config and signed text.
pub fn latest_config(
    db: &Connection,
    user: i64,
) -> rusqlite::Result<Option<(u64, String, String)>> {
    db.query_row(
        "SELECT version, config_json, signed FROM configs WHERE user_id = ?1
         ORDER BY version DESC LIMIT 1",
        [user],
        |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?, row.get(2)?)),
    )
    .optional()
}

/// The highest version signed for anyone. Versions count across people, so
/// a device moved from one person to another always gets a higher one.
pub fn highest_version(db: &Connection) -> rusqlite::Result<u64> {
    db.query_row("SELECT coalesce(max(version), 0) FROM configs", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|v| v as u64)
}

pub fn user_exists(db: &Connection, id: i64) -> rusqlite::Result<bool> {
    db.query_row("SELECT 1 FROM users WHERE id = ?1", [id], |_| Ok(()))
        .optional()
        .map(|found| found.is_some())
}

pub fn add_event(
    db: &Connection,
    device: Option<i64>,
    at: i64,
    kind: EventKind,
    message: &str,
) -> rusqlite::Result<()> {
    let kind = match kind {
        EventKind::Info => "info",
        EventKind::Problem => "problem",
        EventKind::Limit => "limit",
    };
    db.execute(
        "INSERT INTO events (device_id, at, received_at, kind, message) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![device, at, crate::now(), kind, message],
    )?;
    Ok(())
}
