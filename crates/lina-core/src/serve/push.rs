//! Push: the core's VAPID key, whose public half the app subscribes with, and the sender. The private half is read
//! from the environment once, when the core starts, and only the sender holds it.

use std::env;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::SecretKey;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use serde_json::json;

use super::App;
use super::view::tagged;

const KEY_ENV: &str = "LINA_PUSH_VAPID_PRIVATE_KEY";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/push/key", get(push_key))
}

/// The VAPID key. Not `Debug`, so the private half cannot reach a log through a format string.
pub(super) struct Vapid {
    #[expect(dead_code, reason = "the sender of lina#1107 signs with it")]
    key: SecretKey,
    /// The public key, 65 bytes uncompressed as base64url.
    pub(super) public: String,
}

impl Vapid {
    /// The key in the environment; None, so push is off, when it is unset or is not the base64url of a raw 32-byte
    /// P-256 private key.
    pub(super) fn from_env() -> Option<Vapid> {
        let text = env::var(KEY_ENV).ok()?;
        let raw = URL_SAFE_NO_PAD
            .decode(text.trim().trim_end_matches('='))
            .ok()?;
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

/// Sends each subscribed device what it is owed. Started once, when there is a key.
pub(super) async fn sender(_app: Arc<App>, _vapid: Vapid) {}

async fn push_key(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let view = json!({"version": 1, "enabled": app.push_key.is_some(), "publicKey": app.push_key});
    tagged(&headers, &view)
}
