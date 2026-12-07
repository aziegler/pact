//! Web Push: notifications to the browsers and phones people turned them on
//! in. Messages are encrypted for each browser; the push services in between
//! (Google's, Apple's, Mozilla's) only pass them on.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use web_push_native::{Auth, WebPushBuilder};

use crate::Shared;

/// What a notification is about. Each subscription picks which it wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Topic {
    /// A device reported a problem: Pact stopped, rules refused, tampering…
    Problems,
    /// Budget warnings and limits reached, as the device showed them.
    Limits,
    /// Change requests: new ones for approvers, decisions for whoever asked.
    Requests,
}

impl Topic {
    pub const ALL: [Topic; 3] = [Topic::Problems, Topic::Limits, Topic::Requests];

    pub fn as_str(&self) -> &'static str {
        match self {
            Topic::Problems => "problems",
            Topic::Limits => "limits",
            Topic::Requests => "requests",
        }
    }

    pub fn parse(text: &str) -> Option<Topic> {
        Topic::ALL.into_iter().find(|t| t.as_str() == text)
    }
}

pub fn topics_to_text(topics: &[Topic]) -> String {
    Topic::ALL
        .into_iter()
        .filter(|t| topics.contains(t))
        .map(|t| t.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

pub fn topics_from_text(text: &str) -> Vec<Topic> {
    text.split(',').filter_map(Topic::parse).collect()
}

/// Who should hear about something.
pub enum Audience {
    /// Everyone subscribed to the topic.
    All,
    /// Approvers only, except `except` (whoever caused it).
    Approvers { except: i64 },
    /// One person.
    User(i64),
    /// One subscription, for a test.
    Subscription(i64),
}

/// What the service worker shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub title: String,
    pub body: String,
    /// The dashboard page to open when it's clicked.
    pub url: String,
    /// A newer notification with the same tag replaces the older one.
    pub tag: String,
    /// A button on the notification, where browsers show them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Action {
    pub title: String,
    /// The page it opens.
    pub url: String,
}

/// One browser to send to.
#[derive(Clone, Debug)]
pub struct Target {
    pub id: i64,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub contact: String,
}

/// Sends one encrypted request and returns the HTTP status. Replaced in tests.
pub type Deliver =
    Arc<dyn Fn(&Target, &Message, http::Request<Vec<u8>>) -> Result<u16, String> + Send + Sync>;

pub struct Push {
    key: SigningKey,
    /// The key browsers subscribe with, base64url.
    pub public_key: String,
    deliver: Deliver,
}

impl Push {
    /// The server's push key, created on first use and kept in the database:
    /// a new one would cut off every subscription.
    pub fn load_or_create(db: &Connection, deliver: Deliver) -> rusqlite::Result<Push> {
        let stored: Option<String> = db
            .query_row(
                "SELECT value FROM settings WHERE name = 'push_private_key'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let key = match stored
            .and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
            .and_then(|bytes| SigningKey::from_slice(&bytes).ok())
        {
            Some(key) => key,
            None => {
                let key = new_key();
                db.execute(
                    "INSERT OR REPLACE INTO settings (name, value) VALUES ('push_private_key', ?1)",
                    [URL_SAFE_NO_PAD.encode(key.to_bytes())],
                )?;
                key
            }
        };
        let public_key =
            URL_SAFE_NO_PAD.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        Ok(Push {
            key,
            public_key,
            deliver,
        })
    }

    fn request(
        &self,
        target: &Target,
        message: &Message,
    ) -> Result<http::Request<Vec<u8>>, String> {
        let endpoint: http::Uri = target.endpoint.parse().map_err(|e| format!("{e}"))?;
        let ua_public = URL_SAFE_NO_PAD
            .decode(&target.p256dh)
            .ok()
            .and_then(|bytes| p256::PublicKey::from_sec1_bytes(&bytes).ok())
            .ok_or("bad browser key")?;
        let auth = URL_SAFE_NO_PAD
            .decode(&target.auth)
            .ok()
            .filter(|bytes| bytes.len() == 16)
            .ok_or("bad browser secret")?;
        let body = serde_json::to_vec(message).map_err(|e| e.to_string())?;
        let vapid = self.vapid(&endpoint, &target.contact, crate::now())?;
        let mut request = WebPushBuilder::new(endpoint, ua_public, Auth::clone_from_slice(&auth))
            .with_valid_duration(Duration::from_secs(24 * 3600))
            .build(body)
            .map_err(|e| e.to_string())?;
        request.headers_mut().insert(
            http::header::AUTHORIZATION,
            vapid.parse().map_err(|_| "bad VAPID header")?,
        );
        // Without it, Android may hold messages back while the phone is
        // idle, sometimes for hours.
        request
            .headers_mut()
            .insert("urgency", http::HeaderValue::from_static("high"));
        Ok(request)
    }

    /// The VAPID header (RFC 8292): a short-lived ES256 token for the push
    /// service at `endpoint`, proving the message comes from this server.
    fn vapid(&self, endpoint: &http::Uri, contact: &str, now: i64) -> Result<String, String> {
        let audience = format!(
            "{}://{}",
            endpoint.scheme_str().unwrap_or("https"),
            endpoint.authority().ok_or("push address without a host")?
        );
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = json!({ "aud": audience, "exp": now + VAPID_LIFETIME, "sub": contact });
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let signed = format!("{header}.{claims}");
        let signature: Signature = self.key.sign(signed.as_bytes());
        Ok(format!(
            "vapid t={signed}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            self.public_key
        ))
    }
}

/// Push services refuse tokens valid for more than 24 hours.
const VAPID_LIFETIME: i64 = 12 * 3600;

fn new_key() -> SigningKey {
    loop {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the system's random numbers");
        // Fails only for the rare numbers that aren't a valid P-256 key.
        if let Ok(key) = SigningKey::from_slice(&bytes) {
            return key;
        }
    }
}

/// Sends with ureq, without treating error statuses as failures to connect.
pub fn deliver_over_https() -> Deliver {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into();
    Arc::new(move |_, _, request| {
        agent
            .run(request)
            .map(|response| response.status().as_u16())
            .map_err(|e| e.to_string())
    })
}

/// The subscriptions that should get a notification on `topic`.
pub fn targets(db: &Connection, topic: Topic, audience: Audience) -> rusqlite::Result<Vec<Target>> {
    let (filter, value) = match audience {
        Audience::All => ("?1 = ?1", 0),
        Audience::Approvers { except } => ("u.role = 'approver' AND u.id != ?1", except),
        Audience::User(id) => ("u.id = ?1", id),
        Audience::Subscription(id) => ("s.id = ?1", id),
    };
    let sql = format!(
        "SELECT s.id, s.endpoint, s.p256dh, s.auth, s.contact, s.topics
         FROM push_subscriptions s JOIN users u ON u.id = s.user_id
         WHERE {filter}"
    );
    let mut statement = db.prepare(&sql)?;
    let rows = statement.query_map([value], |row| {
        Ok((
            Target {
                id: row.get(0)?,
                endpoint: row.get(1)?,
                p256dh: row.get(2)?,
                auth: row.get(3)?,
                contact: row.get(4)?,
            },
            row.get::<_, String>(5)?,
        ))
    })?;
    let test = matches!(audience, Audience::Subscription(_));
    let mut targets = Vec::new();
    for row in rows {
        let (target, topics) = row?;
        if test || topics_from_text(&topics).contains(&topic) {
            targets.push(target);
        }
    }
    Ok(targets)
}

/// Sends in the background, so a slow push service never holds up a
/// request. Subscriptions the push service says are gone are removed.
pub fn send(state: &Shared, targets: Vec<Target>, message: Message) {
    if targets.is_empty() {
        return;
    }
    let state = Arc::clone(state);
    std::thread::spawn(move || {
        for target in targets {
            let outcome = state
                .push()
                .request(&target, &message)
                .and_then(|request| (state.push().deliver)(&target, &message, request));
            let db = state.db();
            let result = match outcome {
                // Unsubscribed, or the browser data was cleared.
                Ok(status @ (404 | 410)) => {
                    eprintln!(
                        "push: subscription {} is gone ({status}), removed",
                        target.id
                    );
                    db.execute("DELETE FROM push_subscriptions WHERE id = ?1", [target.id])
                        .map(|_| ())
                }
                Ok(status) if (200..300).contains(&status) => {
                    eprintln!("push: sent to subscription {} ({status})", target.id);
                    db.execute(
                        "UPDATE push_subscriptions SET last_error = NULL WHERE id = ?1",
                        [target.id],
                    )
                    .map(|_| ())
                }
                Ok(status) => {
                    let error = format!("push service answered {status}");
                    eprintln!("push: subscription {}: {error}", target.id);
                    record_error(&db, target.id, &error)
                }
                Err(error) => {
                    eprintln!("push: subscription {}: {error}", target.id);
                    record_error(&db, target.id, &error)
                }
            };
            if let Err(error) = result {
                eprintln!("push: {error}");
            }
        }
    });
}

fn record_error(db: &Connection, id: i64, error: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE push_subscriptions SET last_error = ?1 WHERE id = ?2",
        params![error, id],
    )
    .map(|_| ())
}

/// Checks a subscription from a browser. The endpoint must be a public HTTPS
/// address: the server sends requests there, so it mustn't be able to reach
/// anything on the server's own network.
pub fn check_subscription(endpoint: &str, p256dh: &str, auth: &str) -> Result<(), String> {
    if endpoint.len() > 2000 {
        return Err("push address too long".into());
    }
    let uri: http::Uri = endpoint.parse().map_err(|_| "bad push address")?;
    let host = uri.host().unwrap_or("").to_ascii_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if uri.scheme_str() != Some("https")
        || host.is_empty()
        || !host.contains('.')
        || host.parse::<std::net::IpAddr>().is_ok()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err("the push address must be a public https address".into());
    }
    let key_ok = URL_SAFE_NO_PAD
        .decode(p256dh)
        .ok()
        .is_some_and(|bytes| p256::PublicKey::from_sec1_bytes(&bytes).is_ok());
    let auth_ok = URL_SAFE_NO_PAD
        .decode(auth)
        .ok()
        .is_some_and(|bytes| bytes.len() == 16);
    if !key_ok || !auth_ok {
        return Err("bad subscription keys".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use p256::elliptic_curve::sec1::ToEncodedPoint as _;

    use super::*;

    fn browser_keys() -> (String, String) {
        let secret = p256::SecretKey::from_slice(&[7; 32]).unwrap();
        let public = secret.public_key().to_encoded_point(false);
        (
            URL_SAFE_NO_PAD.encode(public.as_bytes()),
            URL_SAFE_NO_PAD.encode([1u8; 16]),
        )
    }

    #[test]
    fn only_public_https_push_addresses_are_accepted() {
        let (key, auth) = browser_keys();
        let ok = |endpoint: &str| check_subscription(endpoint, &key, &auth).is_ok();
        assert!(ok("https://fcm.googleapis.com/fcm/send/abc"));
        assert!(ok("https://web.push.apple.com/QGx"));
        assert!(!ok("http://fcm.googleapis.com/fcm/send/abc"));
        assert!(!ok("https://127.0.0.1/x"));
        assert!(!ok("https://[::1]/x"));
        assert!(!ok("https://localhost/x"));
        assert!(!ok("https://router/x"));
        assert!(!ok("https://nas.local/x"));
        assert!(check_subscription("https://push.example.org/x", "nope", &auth).is_err());
        assert!(check_subscription("https://push.example.org/x", &key, "c2hvcnQ").is_err());
    }

    #[test]
    fn vapid_tokens_are_signed_for_the_push_service() {
        use p256::ecdsa::VerifyingKey;
        use p256::ecdsa::signature::Verifier as _;

        let db = crate::db::open_in_memory().unwrap();
        let push = Push::load_or_create(&db, deliver_over_https()).unwrap();
        // The same key comes back from the database.
        let again = Push::load_or_create(&db, deliver_over_https()).unwrap();
        assert_eq!(push.public_key, again.public_key);

        let endpoint: http::Uri = "https://fcm.googleapis.com/fcm/send/abc".parse().unwrap();
        let header = push
            .vapid(&endpoint, "https://pact.example.org", 1000)
            .unwrap();
        let (token, key) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(key, push.public_key);
        let (signed, signature) = token.rsplit_once('.').unwrap();
        let claims: serde_json::Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(signed.split_once('.').unwrap().1)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            claims,
            json!({"aud": "https://fcm.googleapis.com", "exp": 1000 + VAPID_LIFETIME, "sub": "https://pact.example.org"})
        );
        let verifying =
            VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(key).unwrap()).unwrap();
        let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(signature).unwrap()).unwrap();
        assert!(verifying.verify(signed.as_bytes(), &signature).is_ok());
    }

    #[test]
    fn topics_round_trip_in_a_fixed_order() {
        let text = topics_to_text(&[Topic::Requests, Topic::Problems]);
        assert_eq!(text, "problems,requests");
        assert_eq!(
            topics_from_text(&text),
            vec![Topic::Problems, Topic::Requests]
        );
        assert_eq!(topics_from_text("nonsense,limits"), vec![Topic::Limits]);
    }
}
