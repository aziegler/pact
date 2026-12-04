use std::path::Path;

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
";

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(SCHEMA)?;
    Ok(db)
}

pub fn open_in_memory() -> rusqlite::Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(SCHEMA)?;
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
pub fn latest_config(db: &Connection) -> rusqlite::Result<Option<(u64, String, String)>> {
    db.query_row(
        "SELECT version, config_json, signed FROM configs ORDER BY version DESC LIMIT 1",
        [],
        |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?, row.get(2)?)),
    )
    .optional()
}

pub fn add_event(
    db: &Connection,
    device: Option<i64>,
    at: i64,
    message: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO events (device_id, at, received_at, message) VALUES (?1, ?2, ?3, ?4)",
        params![device, at, crate::now(), message],
    )?;
    Ok(())
}
