//! This browser's side of Web Push: the service worker and the browser's
//! subscription, through the browser's JavaScript APIs.

use dioxus::document::{Eval, eval};
use serde::Deserialize;
use serde_json::Value;

/// What this browser can do about notifications.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Browser {
    /// Notifications work, and `endpoint` is this browser's subscription.
    Ready {
        endpoint: Option<String>,
    },
    /// The person said no; only the browser's site settings can undo it.
    Blocked,
    /// iPhone or iPad, in the browser rather than from the Home Screen.
    Install,
    /// Not over HTTPS (nor on this computer).
    Insecure,
    Unsupported,
}

const STATUS: &str = r#"
const ios = /iPad|iPhone|iPod/.test(navigator.userAgent)
  || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
const standalone = window.matchMedia("(display-mode: standalone)").matches
  || navigator.standalone === true;
if (!window.isSecureContext) return { state: "insecure" };
if (!("serviceWorker" in navigator) || !("PushManager" in window) || !("Notification" in window)) {
  return { state: ios && !standalone ? "install" : "unsupported" };
}
if (Notification.permission === "denied") return { state: "blocked" };
try {
  const registration = await navigator.serviceWorker.register("/sw.js");
  const subscription = await registration.pushManager.getSubscription();
  return { state: "ready", endpoint: subscription ? subscription.endpoint : null };
} catch (e) {
  return { state: "unsupported" };
}
"#;

pub async fn status() -> Browser {
    eval(STATUS).join().await.unwrap_or(Browser::Unsupported)
}

/// The subscription to send to the server, or why there isn't one.
#[derive(Debug, Clone, Deserialize)]
pub struct Subscribed {
    pub subscription: Option<Value>,
    pub label: Option<String>,
    pub error: Option<String>,
}

/// Asks for permission and subscribes. Must be called straight from a click,
/// before any `await`: browsers only show the question then.
pub fn subscribe(public_key: &str) -> Eval {
    let key = serde_json::to_string(public_key).unwrap_or_default();
    eval(&format!(
        r#"
const key = {key};
const bytes = Uint8Array.from(atob(key.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
const ua = navigator.userAgent;
const system = /Android/.test(ua) ? "Android"
  : /iPhone|iPad|iPod/.test(ua) ? "iPhone or iPad"
  : /Windows/.test(ua) ? "Windows"
  : /Mac OS X/.test(ua) ? "Mac"
  : /Linux/.test(ua) ? "Linux" : "another system";
const browser = /Edg\//.test(ua) ? "Edge" : /Firefox\//.test(ua) ? "Firefox"
  : /Chrome\//.test(ua) ? "Chrome" : /Safari\//.test(ua) ? "Safari" : "A browser";
try {{
  const permission = await Notification.requestPermission();
  if (permission !== "granted") {{
    return {{ error: permission === "denied" ? "blocked" : "dismissed" }};
  }}
  const registration = await navigator.serviceWorker.register("/sw.js");
  await navigator.serviceWorker.ready;
  let subscription = await registration.pushManager.getSubscription();
  // Subscribed for another server key (a new database): start again.
  const old = subscription && subscription.options.applicationServerKey;
  if (old && new Uint8Array(old).join() !== bytes.join()) {{
    await subscription.unsubscribe();
    subscription = null;
  }}
  if (!subscription) {{
    subscription = await registration.pushManager.subscribe({{
      userVisibleOnly: true,
      applicationServerKey: bytes,
    }});
  }}
  return {{ subscription: subscription.toJSON(), label: `${{browser}} on ${{system}}` }};
}} catch (e) {{
  return {{ error: String(e) }};
}}
"#
    ))
}

/// Stops this browser's subscription, whatever the server knows.
pub async fn unsubscribe() {
    let _ = eval(
        r#"
const registration = await navigator.serviceWorker.getRegistration("/");
const subscription = registration && await registration.pushManager.getSubscription();
if (subscription) await subscription.unsubscribe();
return true;
"#,
    )
    .join::<Value>()
    .await;
}
