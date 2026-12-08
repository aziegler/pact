//! Devices only act on messages signed by the approver's key. The private key
//! never goes on the supervised PC; the agent carries only the public key.

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::schedule::{Config, ConfigError};

// A different prefix per message type, so a signature made for one kind of
// message can never be replayed as another.
const CONFIG_CONTEXT: &[u8] = b"pact-config-v1\0";
const REMOVAL_CONTEXT: &[u8] = b"pact-removal-v1\0";
const RELEASE_CONTEXT: &[u8] = b"pact-release-v1\0";

#[derive(Debug, thiserror::Error)]
pub enum SignedError {
    #[error("not a valid signed file: {0}")]
    Malformed(String),
    #[error("signature check failed")]
    BadSignature,
    #[error("invalid config: {0}")]
    InvalidConfig(#[from] ConfigError),
    #[error("removal token has expired")]
    Expired,
    #[error("invalid key: {0}")]
    BadKey(String),
    #[error("could not generate a key: {0}")]
    Random(String),
}

/// The signature covers the exact bytes of `payload`, so nothing depends on
/// JSON being re-serialised identically.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemovalPayload {
    expires_unix: i64,
}

fn sign(key: &SigningKey, context: &[u8], payload: String) -> Result<String, SignedError> {
    let signature = key.sign(&[context, payload.as_bytes()].concat());
    let envelope = Envelope {
        payload,
        signature: STANDARD.encode(signature.to_bytes()),
    };
    serde_json::to_string_pretty(&envelope).map_err(|e| SignedError::Malformed(e.to_string()))
}

fn verify(key: &VerifyingKey, context: &[u8], text: &str) -> Result<String, SignedError> {
    let envelope: Envelope =
        serde_json::from_str(text).map_err(|e| SignedError::Malformed(e.to_string()))?;
    let bytes: [u8; 64] = STANDARD
        .decode(&envelope.signature)
        .map_err(|e| SignedError::Malformed(e.to_string()))?
        .try_into()
        .map_err(|_| SignedError::Malformed("signature has the wrong length".into()))?;
    key.verify_strict(
        &[context, envelope.payload.as_bytes()].concat(),
        &Signature::from_bytes(&bytes),
    )
    .map_err(|_| SignedError::BadSignature)?;
    Ok(envelope.payload)
}

pub fn sign_config(key: &SigningKey, config: &Config) -> Result<String, SignedError> {
    config.validate()?;
    let payload =
        serde_json::to_string(config).map_err(|e| SignedError::Malformed(e.to_string()))?;
    sign(key, CONFIG_CONTEXT, payload)
}

pub fn verify_config(key: &VerifyingKey, text: &str) -> Result<Config, SignedError> {
    let payload = verify(key, CONFIG_CONTEXT, text)?;
    let config: Config =
        serde_json::from_str(&payload).map_err(|e| SignedError::Malformed(e.to_string()))?;
    config.validate()?;
    Ok(config)
}

pub fn sign_removal(key: &SigningKey, expires_unix: i64) -> Result<String, SignedError> {
    let payload = serde_json::to_string(&RemovalPayload { expires_unix })
        .map_err(|e| SignedError::Malformed(e.to_string()))?;
    sign(key, REMOVAL_CONTEXT, payload)
}

pub fn verify_removal(key: &VerifyingKey, text: &str, now_unix: i64) -> Result<(), SignedError> {
    let payload = verify(key, REMOVAL_CONTEXT, text)?;
    let removal: RemovalPayload =
        serde_json::from_str(&payload).map_err(|e| SignedError::Malformed(e.to_string()))?;
    if now_unix >= removal.expires_unix {
        return Err(SignedError::Expired);
    }
    Ok(())
}

/// A build of the device programs, as CI publishes it: devices update to it
/// only if it's signed by the release key built into them, and newer than
/// their own build.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    /// Counts up with every CI build, so an older release is never taken.
    pub build: u64,
    pub commit: String,
    pub files: Vec<ReleaseFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseFile {
    /// The file's name under the server's `/downloads/`.
    pub name: String,
    pub size: u64,
    /// SHA-256 of the file, in lowercase hex.
    pub sha256: String,
}

impl Release {
    pub fn file(&self, name: &str) -> Option<&ReleaseFile> {
        self.files.iter().find(|file| file.name == name)
    }
}

pub fn sign_release(key: &SigningKey, release: &Release) -> Result<String, SignedError> {
    let payload =
        serde_json::to_string(release).map_err(|e| SignedError::Malformed(e.to_string()))?;
    sign(key, RELEASE_CONTEXT, payload)
}

pub fn verify_release(key: &VerifyingKey, text: &str) -> Result<Release, SignedError> {
    let payload = verify(key, RELEASE_CONTEXT, text)?;
    serde_json::from_str(&payload).map_err(|e| SignedError::Malformed(e.to_string()))
}

pub fn generate_key() -> Result<SigningKey, SignedError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| SignedError::Random(e.to_string()))?;
    Ok(SigningKey::from_bytes(&seed))
}

pub fn signing_key_to_text(key: &SigningKey) -> String {
    STANDARD.encode(key.to_bytes())
}

pub fn signing_key_from_text(text: &str) -> Result<SigningKey, SignedError> {
    Ok(SigningKey::from_bytes(&decode_key(text)?))
}

pub fn public_key_to_text(key: &VerifyingKey) -> String {
    STANDARD.encode(key.to_bytes())
}

pub fn public_key_from_text(text: &str) -> Result<VerifyingKey, SignedError> {
    VerifyingKey::from_bytes(&decode_key(text)?).map_err(|e| SignedError::BadKey(e.to_string()))
}

fn decode_key(text: &str) -> Result<[u8; 32], SignedError> {
    STANDARD
        .decode(text.trim())
        .map_err(|e| SignedError::BadKey(e.to_string()))?
        .try_into()
        .map_err(|_| SignedError::BadKey("expected 32 bytes".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Limits;
    use crate::schedule::Schedule;

    fn config(version: u64) -> Config {
        Config {
            version,
            night: Schedule {
                windows: vec![],
                warn_minutes: vec![5],
                relock_seconds: 60,
                delays: Vec::new(),
            },
            limits: Limits::default(),
        }
    }

    #[test]
    fn config_round_trips() {
        let key = generate_key().unwrap();
        let text = sign_config(&key, &config(4)).unwrap();
        assert_eq!(
            verify_config(&key.verifying_key(), &text).unwrap(),
            config(4)
        );
    }

    #[test]
    fn edited_config_is_rejected() {
        let key = generate_key().unwrap();
        let text = sign_config(&key, &config(4)).unwrap();
        let tampered = text.replace("relock_seconds\\\":60", "relock_seconds\\\":3600");
        assert_ne!(tampered, text, "the test must actually change the payload");
        assert!(matches!(
            verify_config(&key.verifying_key(), &tampered),
            Err(SignedError::BadSignature)
        ));
    }

    #[test]
    fn config_signed_by_another_key_is_rejected() {
        let text = sign_config(&generate_key().unwrap(), &config(1)).unwrap();
        let other = generate_key().unwrap().verifying_key();
        assert!(matches!(
            verify_config(&other, &text),
            Err(SignedError::BadSignature)
        ));
    }

    #[test]
    fn signing_refuses_an_invalid_config() {
        let key = generate_key().unwrap();
        assert!(matches!(
            sign_config(&key, &config(0)),
            Err(SignedError::InvalidConfig(ConfigError::VersionZero))
        ));
    }

    #[test]
    fn releases_are_checked_and_not_mistaken_for_configs() {
        let key = generate_key().unwrap();
        let release = Release {
            build: 42,
            commit: "abc".into(),
            files: vec![ReleaseFile {
                name: "pact-android.apk".into(),
                size: 3,
                sha256: "00".into(),
            }],
        };
        let text = sign_release(&key, &release).unwrap();
        assert_eq!(
            verify_release(&key.verifying_key(), &text).unwrap(),
            release
        );
        let other = generate_key().unwrap();
        assert!(matches!(
            verify_release(&other.verifying_key(), &text),
            Err(SignedError::BadSignature)
        ));
        let config = sign_config(&key, &config(1)).unwrap();
        assert!(verify_release(&key.verifying_key(), &config).is_err());
        assert!(verify_config(&key.verifying_key(), &text).is_err());
    }

    #[test]
    fn a_config_signature_cannot_be_used_as_a_removal_and_vice_versa() {
        let key = generate_key().unwrap();
        let public = key.verifying_key();
        let config_text = sign_config(&key, &config(1)).unwrap();
        assert!(matches!(
            verify_removal(&public, &config_text, 0),
            Err(SignedError::BadSignature)
        ));
        let removal_text = sign_removal(&key, 100).unwrap();
        assert!(matches!(
            verify_config(&public, &removal_text),
            Err(SignedError::BadSignature)
        ));
    }

    #[test]
    fn removal_token_works_until_it_expires() {
        let key = generate_key().unwrap();
        let public = key.verifying_key();
        let text = sign_removal(&key, 100).unwrap();
        assert!(verify_removal(&public, &text, 99).is_ok());
        assert!(matches!(
            verify_removal(&public, &text, 100),
            Err(SignedError::Expired)
        ));
    }

    #[test]
    fn garbage_is_rejected_without_panicking() {
        let public = generate_key().unwrap().verifying_key();
        for text in [
            "",
            "not json",
            "{}",
            r#"{"payload":"x","signature":"!!"}"#,
            r#"{"payload":"x","signature":"AAAA"}"#,
        ] {
            assert!(matches!(
                verify_config(&public, text),
                Err(SignedError::Malformed(_))
            ));
        }
    }

    #[test]
    fn keys_round_trip_as_text() {
        let key = generate_key().unwrap();
        let restored = signing_key_from_text(&signing_key_to_text(&key)).unwrap();
        assert_eq!(restored.to_bytes(), key.to_bytes());
        let public = public_key_from_text(&public_key_to_text(&key.verifying_key())).unwrap();
        assert_eq!(public, key.verifying_key());
        assert!(signing_key_from_text("too short").is_err());
    }
}
