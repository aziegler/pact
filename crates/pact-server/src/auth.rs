//! Who is calling: a person with a session cookie, or a device with a token.

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use axum::extract::FromRequestParts;
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::request::Parts;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::{User, user_from_row};
use crate::error::ApiError;
use crate::{Shared, now};

pub const SESSION_COOKIE: &str = "pact_session";
pub const SESSION_DAYS: i64 = 30;
pub const MIN_PASSWORD: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Changes the rules and decides on requests.
    Approver,
    /// Sees everything and can propose changes.
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Approver => "approver",
            Role::Member => "member",
        }
    }

    pub fn parse(text: &str) -> Option<Role> {
        match text {
            "approver" => Some(Role::Approver),
            "member" => Some(Role::Member),
            _ => None,
        }
    }
}

pub fn hash_password(password: &str) -> Result<String, String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!("passwords need at least {MIN_PASSWORD} characters"));
    }
    // Argon2id with the library's recommended settings and a random salt.
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash: PasswordHash| hash.to_string())
        .map_err(|e| e.to_string())
}

/// Checks a password against a stored hash. Without one (an unknown name),
/// checks against a made-up hash, so both take as long and the timing doesn't
/// say which names exist.
pub fn verify_password_or_waste_time(password: &str, hash: Option<&str>) -> bool {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    match hash {
        Some(hash) => verify_password(password, hash),
        None => {
            let dummy = DUMMY
                .get_or_init(|| hash_password("not anyone's password at all").unwrap_or_default());
            verify_password(password, dummy);
            false
        }
    }
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// A random secret and the hash stored in its place, so a leaked database
/// doesn't leak working sessions or device tokens.
pub fn new_token() -> Result<(String, String), ApiError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| ApiError::Internal(e.to_string()))?;
    let token = URL_SAFE_NO_PAD.encode(bytes);
    let hash = token_hash(&token);
    Ok((token, hash))
}

pub fn token_hash(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

fn session_cookie(parts: &Parts) -> Option<String> {
    parts
        .headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_owned())
}

impl FromRequestParts<Shared> for User {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared,
    ) -> Result<Self, Self::Rejection> {
        let token = session_cookie(parts).ok_or(ApiError::Unauthenticated)?;
        let db = state.db();
        db.query_row(
            "SELECT u.id, u.name, u.role FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = ?1 AND s.expires_at > ?2",
            rusqlite::params![token_hash(&token), now()],
            user_from_row,
        )
        .optional()?
        .ok_or(ApiError::Unauthenticated)
    }
}

/// A logged-in user with the approver role.
pub struct Approver(pub User);

impl FromRequestParts<Shared> for Approver {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared,
    ) -> Result<Self, Self::Rejection> {
        let user = User::from_request_parts(parts, state).await?;
        if user.role != Role::Approver {
            return Err(ApiError::Forbidden);
        }
        Ok(Approver(user))
    }
}

/// An enrolled, not revoked device, identified by `Authorization: Bearer`.
pub struct Device {
    pub id: i64,
    pub name: String,
    /// The person whose rules it follows.
    pub owner: i64,
}

impl FromRequestParts<Shared> for Device {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared,
    ) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError::Unauthenticated)?;
        let db = state.db();
        db.query_row(
            "SELECT id, name, user_id FROM devices WHERE token_hash = ?1 AND revoked = 0",
            [token_hash(token)],
            |row| {
                Ok(Device {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    owner: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                })
            },
        )
        .optional()?
        .ok_or(ApiError::Unauthenticated)
    }
}
