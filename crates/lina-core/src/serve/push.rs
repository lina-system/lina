//! Push: the core's VAPID key, whose public half the app subscribes with, the devices' subscriptions and the sender.
//! The private half is read from the environment once, when the core starts, and only the sender holds it.

mod message;
mod sender;

use std::env;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::{PublicKey, SecretKey};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::{Host, Url};

pub(super) use sender::sender;

use super::view::tagged;
use super::{App, Refusal};
use crate::work;

const KEY_ENV: &str = "LINA_PUSH_VAPID_PRIVATE_KEY";
const ENDPOINT_LIMIT: usize = 2048;
/// The push services of Safari (Apple), Chrome and Edge on Android (Google), Firefox (Mozilla) and Edge on Windows.
/// The core posts only to these, so a client cannot make it post to an address of its choosing.
const PUSH_HOSTS: [&str; 2] = ["fcm.googleapis.com", "android.googleapis.com"];
const PUSH_HOST_SUFFIXES: [&str; 3] = [
    ".push.apple.com",
    ".push.services.mozilla.com",
    ".notify.windows.com",
];
/// The latest `expirationTime` a browser can give, JavaScript's largest safe integer. A later one is not a time the
/// store can hold.
const LATEST_EXPIRY_MS: u64 = (1 << 53) - 1;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/push/key", get(push_key))
        .route("/push/subscriptions", post(subscribe))
        .route("/push/subscriptions/remove", post(unsubscribe))
}

fn push_off() -> Refusal {
    Refusal::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "push_off",
        "push is not set up on this core",
    )
}

fn invalid_subscription(message: &str) -> Refusal {
    Refusal::new(StatusCode::BAD_REQUEST, "invalid_subscription", message)
}

/// The VAPID key. Not `Debug`, so the private half cannot reach a log through a format string.
pub(super) struct Vapid {
    key: SecretKey,
    /// The public key, 65 bytes uncompressed as base64url.
    pub(super) public: String,
}

impl Vapid {
    /// The key in the environment; None, so push is off, when it is unset or is not the base64url of a raw 32-byte
    /// P-256 private key.
    pub(super) fn from_env() -> Option<Vapid> {
        let text = env::var(KEY_ENV).ok()?;
        let raw = unpadded(text.trim())?;
        // from_slice also takes a shorter slice, as a number left-padded with zeros; a VAPID key is exactly 32 bytes.
        if raw.len() != 32 {
            return None;
        }
        let key = SecretKey::from_slice(&raw).ok()?;
        let point = key.public_key().to_sec1_point(false);
        let public = URL_SAFE_NO_PAD.encode(point.as_bytes());
        Some(Vapid { key, public })
    }
}

/// base64url, with or without padding.
fn unpadded(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

async fn push_key(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let view = json!({"version": 1, "enabled": app.push_key.is_some(), "publicKey": app.push_key});
    tagged(&headers, &view)
}

/// The contract's `SubscriptionRequest`: the browser's `PushSubscription.toJSON()`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SubscriptionRequest {
    endpoint: String,
    /// Milliseconds since the epoch.
    expiration_time: Option<u64>,
    keys: Keys,
}

#[derive(Deserialize)]
struct Keys {
    p256dh: String,
    auth: String,
}

/// The contract's `RemoveRequest`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveRequest {
    endpoint: String,
}

fn parse<T: DeserializeOwned>(body: Result<Bytes, BytesRejection>) -> Option<T> {
    Json::from_bytes(&body.ok()?).ok().map(|Json(value)| value)
}

/// An `https` address on a known push service, with no user and the default port.
fn known_push_service(endpoint: &str) -> bool {
    if endpoint.chars().count() > ENDPOINT_LIMIT {
        return false;
    }
    let Ok(url) = Url::parse(endpoint) else {
        return false;
    };
    let Some(Host::Domain(host)) = url.host() else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        // None for no port and for 443, the default of https.
        && url.port().is_none()
        && (PUSH_HOSTS.contains(&host)
            || PUSH_HOST_SUFFIXES
                .iter()
                .any(|suffix| host.ends_with(suffix)))
}

/// The device's P-256 public key, 65 bytes uncompressed.
fn device_key(text: &str) -> Option<Vec<u8>> {
    unpadded(text).filter(|key| key.len() == 65 && PublicKey::from_sec1_bytes(key).is_ok())
}

async fn subscribe(
    State(app): State<Arc<App>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, Refusal> {
    if app.push_key.is_none() {
        return Err(push_off());
    }
    let request: SubscriptionRequest = parse(body).ok_or_else(|| {
        invalid_subscription(
            "the body is the browser's PushSubscription.toJSON(): endpoint, expirationTime and keys",
        )
    })?;
    if !known_push_service(&request.endpoint) {
        return Err(invalid_subscription(
            "endpoint must be an https URL of a known push service, with no user or port, at most 2048 characters",
        ));
    }
    let p256dh = device_key(&request.keys.p256dh);
    let auth = unpadded(&request.keys.auth).filter(|auth| auth.len() == 16);
    let (Some(p256dh), Some(auth)) = (p256dh, auth) else {
        return Err(invalid_subscription(
            "keys.p256dh is a 65-byte P-256 public key and keys.auth 16 bytes, base64url",
        ));
    };
    let expires = match request.expiration_time {
        None => None,
        Some(ms) if ms <= LATEST_EXPIRY_MS => Some(UNIX_EPOCH + Duration::from_millis(ms)),
        Some(_) => return Err(invalid_subscription("expirationTime is not a time")),
    };
    let (id, created) = app
        .services
        .store
        .shared(async |transaction| {
            work::push_subscribe(transaction, &request.endpoint, &p256dh, &auth, expires).await
        })
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({"ok": true, "id": id, "created": created})))
}

async fn unsubscribe(
    State(app): State<Arc<App>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, Refusal> {
    let request: RemoveRequest =
        parse(body).ok_or_else(|| invalid_subscription(r#"the body is {"endpoint": text}"#))?;
    let removed = app
        .services
        .store
        .shared(async |transaction| work::push_unsubscribe(transaction, &request.endpoint).await)
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({"ok": true, "removed": removed})))
}
