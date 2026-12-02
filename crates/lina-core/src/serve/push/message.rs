//! One Web Push message: the payload encrypted for the device (RFC 8291, `aes128gcm` in one record) and the request
//! signed with the core's VAPID key (RFC 8292).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead as _, Nonce};
use aes_gcm::{Aes128Gcm, Key, KeyInit as _};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::{PublicKey, SecretKey};
use reqwest::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE};
use reqwest::{Client, StatusCode};
use serde_json::json;
use sha2_0_11::{Digest as _, Sha256};
use url::Url;

use super::Vapid;
use crate::work::Owed;

/// RFC 8292 needs only a contact URI, and nobody needs to change it.
const SUBJECT: &str = "https://github.com/lina-system/lina";
/// RFC 8292 allows at most 24 hours.
const JWT_LIFE: Duration = Duration::from_secs(12 * 3600);
/// How long the push service keeps a message for a device that is offline.
const TTL_SECONDS: &str = "86400";
/// The whole message is one record, so this is only the bound the header declares.
const RECORD_SIZE: u32 = 4096;

/// Posts `owed` to its device: the push service's status, or why there is none.
pub(super) async fn post(
    client: &Client,
    vapid: &Vapid,
    owed: &Owed,
) -> Result<StatusCode, &'static str> {
    let device = PublicKey::from_sec1_bytes(&owed.subscription.p256dh)
        .map_err(|_| "the device key is not a P-256 point")?;
    let endpoint =
        Url::parse(&owed.subscription.endpoint).map_err(|_| "the endpoint is not a URL")?;
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("the system random source");
    let body = encrypt(
        owed.message.as_bytes(),
        &device,
        &owed.subscription.auth,
        &SecretKey::generate(),
        &salt,
    );
    let token = jwt(&vapid.key, &endpoint.origin().ascii_serialization());
    client
        .post(endpoint)
        .header(
            AUTHORIZATION,
            format!("vapid t={token}, k={}", vapid.public),
        )
        .header(CONTENT_ENCODING, "aes128gcm")
        .header(CONTENT_TYPE, "application/octet-stream")
        .header("TTL", TTL_SECONDS)
        .header("Urgency", "high")
        .header("Topic", topic(&owed.tag))
        .body(body)
        .send()
        .await
        .map(|response| response.status())
        // The error names the endpoint, whose path is the device's capability, so it is not passed on.
        .map_err(|_| "no answer")
}

/// RFC 8030 allows a `Topic` of at most 32 base64url characters, so a hash of the tag. The push service then replaces
/// a message for the same tag that it has not delivered yet.
fn topic(tag: &str) -> String {
    URL_SAFE_NO_PAD.encode(&Sha256::digest(tag.as_bytes())[..24])
}

/// An ES256 JWT for the push service at `audience`, the endpoint's origin.
fn jwt(key: &SecretKey, audience: &str) -> String {
    let expires = (SystemTime::now() + JWT_LIFE)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let header = URL_SAFE_NO_PAD.encode(r#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = json!({"aud": audience, "exp": expires, "sub": SUBJECT});
    let signed = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
    let signature: Signature = SigningKey::from(key).sign(signed.as_bytes());
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

/// The `aes128gcm` body of one message for the device's key and auth secret. The sender key and the salt are new for
/// every message; they are parameters only so the RFC's example can be reproduced.
fn encrypt(
    plaintext: &[u8],
    device: &PublicKey,
    auth: &[u8],
    sender: &SecretKey,
    salt: &[u8; 16],
) -> Vec<u8> {
    let device_public = device.to_sec1_point(false);
    let sender_public = sender.public_key().to_sec1_point(false);
    let info = [
        b"WebPush: info\0".as_slice(),
        device_public.as_bytes(),
        sender_public.as_bytes(),
    ]
    .concat();
    let mut ikm = [0u8; 32];
    sender
        .diffie_hellman(device)
        .extract::<Sha256>(Some(auth))
        .expand(&info, &mut ikm)
        .expect("32 bytes is one block of SHA-256");
    let keys = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = Key::<Aes128Gcm>::default();
    let mut nonce = Nonce::<Aes128Gcm>::default();
    keys.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .expect("16 bytes is less than one block of SHA-256");
    keys.expand(b"Content-Encoding: nonce\0", &mut nonce)
        .expect("12 bytes is less than one block of SHA-256");
    // The delimiter 2 marks the last record, and here the only one.
    let record = [plaintext, &[2]].concat();
    let sealed = Aes128Gcm::new(&cek)
        .encrypt(&nonce, record.as_slice())
        .expect("one record is far below the limit of AES-GCM");
    let key_length =
        u8::try_from(sender_public.as_bytes().len()).expect("a P-256 point is 65 bytes");
    [
        salt.as_slice(),
        &RECORD_SIZE.to_be_bytes(),
        &[key_length],
        sender_public.as_bytes(),
        &sealed,
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    /// RFC 8291 Appendix A, byte for byte.
    #[test]
    fn the_rfc_8291_example_encrypts_to_its_body() {
        let sender =
            SecretKey::from_slice(&bytes("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let device = PublicKey::from_sec1_bytes(&bytes(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        ))
        .unwrap();
        let salt: [u8; 16] = bytes("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt(
            b"When I grow up, I want to be a watermelon",
            &device,
            &bytes("BTBZMqHH6r4Tts7J_aSIgg"),
            &sender,
            &salt,
        );
        assert_eq!(
            URL_SAFE_NO_PAD.encode(body),
            concat!(
                "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6Tl",
                "zAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
            )
        );
    }
}
