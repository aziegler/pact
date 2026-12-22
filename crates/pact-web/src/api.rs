//! Calls to pact-server's JSON API, and the shapes it answers with.

use std::fmt;

use gloo_net::http::{Request, Response};
use pact_core::Rules;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    Unauthenticated,
    Forbidden,
    NotFound,
    Message(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Unauthenticated => write!(f, "You're logged out."),
            ApiError::Forbidden => write!(f, "Your account isn't allowed to do this."),
            ApiError::NotFound => write!(f, "Not found."),
            ApiError::Message(message) => write!(f, "{message}"),
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

async fn finish<T: DeserializeOwned>(response: Result<Response, gloo_net::Error>) -> ApiResult<T> {
    let response =
        response.map_err(|e| ApiError::Message(format!("Can't reach the server: {e}")))?;
    let status = response.status();
    match status {
        401 => Err(ApiError::Unauthenticated),
        403 => Err(ApiError::Forbidden),
        404 => Err(ApiError::NotFound),
        204 => serde_json::from_str("null").map_err(|e| ApiError::Message(e.to_string())),
        200..=299 => response
            .json::<T>()
            .await
            .map_err(|e| ApiError::Message(format!("Unexpected answer: {e}"))),
        _ => {
            let message = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|body| body["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("The server answered {status}."));
            Err(ApiError::Message(message))
        }
    }
}

pub async fn get<T: DeserializeOwned>(path: &str) -> ApiResult<T> {
    finish(Request::get(path).send().await).await
}

pub async fn post<B: Serialize, T: DeserializeOwned>(path: &str, body: &B) -> ApiResult<T> {
    let request = Request::post(path)
        .json(body)
        .map_err(|e| ApiError::Message(e.to_string()))?;
    finish(request.send().await).await
}

pub async fn delete(path: &str) -> ApiResult<()> {
    finish(Request::delete(path).send().await).await
}

pub async fn put<B: Serialize, T: DeserializeOwned>(path: &str, body: &B) -> ApiResult<T> {
    let request = Request::put(path)
        .json(body)
        .map_err(|e| ApiError::Message(e.to_string()))?;
    finish(request.send().await).await
}

/// Someone's rules; `Ok(None)` when none have been saved for them yet.
pub async fn config_of(user: i64) -> ApiResult<Option<ConfigView>> {
    match get::<ConfigView>(&format!("/api/config?user={user}")).await {
        Ok(config) => Ok(Some(config)),
        Err(ApiError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Approver,
    Member,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Me {
    pub id: i64,
    pub name: String,
    pub role: Role,
}

impl Me {
    pub fn is_approver(&self) -> bool {
        self.role == Role::Approver
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ConfigView {
    pub version: u64,
    pub rules: Rules,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ConfigVersion {
    pub version: u64,
    pub created_at: i64,
    pub created_by: String,
    pub request_id: Option<i64>,
    /// Whose rules.
    #[serde(default)]
    pub user_id: Option<i64>,
}

/// More time a member may give themselves, for one day.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Allowance {
    pub daily_minutes: u32,
    pub used_minutes: u32,
    pub left_minutes: u32,
}

/// More time given for one day.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Extension {
    pub id: i64,
    pub user_id: i64,
    pub day: String,
    pub group: String,
    /// Negative when time was taken away.
    pub minutes: i32,
    pub note: String,
    pub by: String,
    pub created_at: i64,
    /// Taken by a member from their own allowance.
    #[serde(default)]
    pub taken: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChangeRequest {
    pub id: i64,
    pub proposed_by: String,
    pub base_version: Option<u64>,
    pub rules: Value,
    pub note: String,
    pub status: String,
    pub created_at: i64,
    pub decided_by: Option<String>,
    pub decided_at: Option<i64>,
    pub decision_note: String,
    /// Whose rules it changes: always the proposer's own.
    #[serde(default)]
    pub user_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub revoked: bool,
    pub created_at: i64,
    pub last_seen: Option<i64>,
    pub config_version: Option<u64>,
    pub clock_offset: Option<i64>,
    /// Until when a pairing code made for it can be used.
    #[serde(default)]
    pub pairing_until: Option<i64>,
    /// Whose rules it follows.
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub user: Option<String>,
    /// The commit its program was built from, and `windows` or `linux`.
    /// None until a report from a program new enough to say.
    #[serde(default)]
    pub program_version: Option<String>,
    #[serde(default)]
    pub program_os: Option<String>,
    /// Whether it updates itself to newer builds.
    #[serde(default = "yes")]
    pub auto_update: bool,
}

fn yes() -> bool {
    true
}

/// Time in one program, on one device and day.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AppRow {
    pub device: String,
    pub day: String,
    /// "(websites)" for someone else's, outside public groups.
    pub app: String,
    /// The group it counts in, with websites its owner sorted themselves.
    #[serde(default)]
    pub group: Option<String>,
    pub seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UsageRow {
    pub device: String,
    pub day: String,
    pub group: String,
    pub seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Event {
    pub id: i64,
    pub device: Option<String>,
    pub at: i64,
    pub message: String,
    /// info, problem or limit.
    #[serde(default)]
    pub kind: String,
}

/// Your notification subscriptions, and the key to subscribe with.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PushInfo {
    pub public_key: String,
    pub default_topics: Vec<String>,
    pub subscriptions: Vec<PushSubscription>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PushSubscription {
    pub id: i64,
    pub endpoint: String,
    pub label: String,
    pub topics: Vec<String>,
    pub created_at: i64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Created {
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct NewDevice {
    pub id: i64,
    pub token: String,
    pub code: String,
    pub code_expires: i64,
}

/// A pairing code for an existing device.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Pairing {
    pub code: String,
    pub code_expires: i64,
}

/// `/downloads/downloads.json`, written by CI next to the device programs.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Downloads {
    /// The commit the programs were built from.
    #[serde(default)]
    pub commit: Option<String>,
    pub files: Vec<Download>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Download {
    pub name: String,
    /// `windows` or `linux`.
    pub platform: String,
    pub size: u64,
}

/// The device programs this server offers. None when it has none: the
/// address then answers with the dashboard's page, which isn't JSON.
pub async fn downloads() -> Option<Downloads> {
    get::<Downloads>("/downloads/downloads.json").await.ok()
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Saved {
    pub version: u64,
}

/// Where someone's groups used in sessions are today.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionsView {
    pub now: i64,
    pub groups: std::collections::BTreeMap<String, pact_core::Session>,
}
