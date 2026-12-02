//! The core's VAPID key, whose public half the app subscribes with. The private half stays in the environment: it is
//! read once, when the core starts, and only the public key is kept.

use std::env;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::SecretKey;
use p256::elliptic_curve::sec1::ToSec1Point as _;

const KEY_ENV: &str = "LINA_PUSH_VAPID_PRIVATE_KEY";

/// The public key, 65 bytes uncompressed as base64url, of the key in the environment; None, so push is off, when it is
/// unset or is not the base64url of a raw 32-byte P-256 private key.
pub(in crate::serve) fn public_key() -> Option<String> {
    let text = env::var(KEY_ENV).ok()?;
    let raw = URL_SAFE_NO_PAD
        .decode(text.trim().trim_end_matches('='))
        .ok()?;
    // from_slice also takes a shorter slice, as a number left-padded with zeros; a VAPID key is exactly 32 bytes.
    if raw.len() != 32 {
        return None;
    }
    let secret = SecretKey::from_slice(&raw).ok()?;
    let point = secret.public_key().to_sec1_point(false);
    Some(URL_SAFE_NO_PAD.encode(point.as_bytes()))
}
