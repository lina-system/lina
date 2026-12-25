//! Web Push: VAPID key, subscriptions, encrypted wake-up sender (RFC 8291/8292), and the read of what a wake-up is about.

use std::env;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead as _, Nonce};
use aes_gcm::{Aes128Gcm, Key, KeyInit as _};
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::{PublicKey, SecretKey};
use reqwest::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::time::{self, Instant, MissedTickBehavior};
use url::{Host, Url};

use super::magpie::cache_breaks;
use super::{App, AppState, Caller, JsonRes, Refusal, json_body, tagged};
use crate::goals::drive;
use crate::outgoing;
use crate::permissions;
use crate::push::{self, Owed};
use crate::store::{self, StoreError};

const KEY_ENV: &str = "LINA_PUSH_VAPID_PRIVATE_KEY";
const ENDPOINT_LIMIT: usize = 2048;
/// Allow-listed push service hosts so a client cannot make the core post to an arbitrary URL.
const PUSH_HOSTS: [&str; 2] = ["fcm.googleapis.com", "android.googleapis.com"];
const PUSH_HOST_SUFFIXES: [&str; 3] = [
    ".push.apple.com",
    ".push.services.mozilla.com",
    ".notify.windows.com",
];
/// Largest safe JS integer; later times cannot be stored.
const LATEST_EXPIRY_MS: u64 = (1 << 53) - 1;
const SUBJECT: &str = "https://github.com/lina-system/lina";
const JWT_LIFE: Duration = Duration::from_secs(12 * 3600);
const TTL_SECONDS: &str = "86400";
const RECORD_SIZE: u32 = 4096;
const IDLE: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(60);
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
/// How often the dispatcher reads the day's prompt-cache breaks while their alert is on (lina#20).
const CACHE_ALERT_EVERY: Duration = Duration::from_secs(60);

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/push/key", get(push_key))
        .route("/push/messages/{wake}", get(message))
        .route("/push/subscriptions", post(subscribe))
        .route("/push/subscriptions/remove", post(unsubscribe))
}

fn invalid_subscription(message: &str) -> Refusal {
    Refusal::bad_request("invalid_subscription", message)
}

/// The VAPID key. Not `Debug`, so the private half cannot reach a log through a format string.
pub(super) struct Vapid {
    key: SecretKey,
    pub(super) public: String,
}

impl Vapid {
    pub(super) fn from_env() -> Option<Vapid> {
        let raw = unpadded(env::var(KEY_ENV).ok()?.trim())?;
        // from_slice zero-pads shorter slices; a VAPID key must be exactly 32 bytes.
        if raw.len() != 32 {
            return None;
        }
        let key = SecretKey::from_slice(&raw).ok()?;
        let public = URL_SAFE_NO_PAD.encode(key.public_key().to_sec1_point(false).as_bytes());
        Some(Vapid { key, public })
    }
}

fn unpadded(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

async fn push_key(State(app): AppState, headers: HeaderMap) -> Response {
    tagged(
        &headers,
        &json!({"version": 1, "enabled": app.push_key.is_some(), "publicKey": app.push_key}),
    )
}

async fn message(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(wake): Path<String>,
) -> Result<Response, Refusal> {
    let message = app
        .shared(async |tx| push::push_message(tx, &wake, pairing_of(caller)).await)
        .await?
        .ok_or_else(|| Refusal::not_found("unknown_push", "nothing waits under this push"))?;
    let headers = [
        (CONTENT_TYPE, "application/json"),
        (CACHE_CONTROL, "no-store"),
    ];
    Ok((headers, message).into_response())
}

fn pairing_of(caller: Caller) -> Option<permissions::PairingId> {
    match caller {
        Caller::App => None,
        Caller::Paired(id) => Some(id),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SubscriptionRequest {
    endpoint: String,
    expiration_time: Option<u64>,
    keys: Keys,
}

#[derive(Deserialize)]
struct Keys {
    p256dh: String,
    auth: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveRequest {
    endpoint: String,
}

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
        && url.port().is_none()
        && (PUSH_HOSTS.contains(&host) || PUSH_HOST_SUFFIXES.iter().any(|s| host.ends_with(s)))
}

async fn subscribe(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes {
    if app.push_key.is_none() {
        return Err(Refusal::unavailable(
            "push_off",
            "push is not set up on this core",
        ));
    }
    let req: SubscriptionRequest = json_body(body).ok_or_else(|| {
        invalid_subscription("the body is the browser's PushSubscription.toJSON(): endpoint, expirationTime and keys")
    })?;
    if !known_push_service(&req.endpoint) {
        return Err(invalid_subscription(
            "endpoint must be an https URL of a known push service, with no user or port, at most 2048 characters",
        ));
    }
    let p256dh = unpadded(&req.keys.p256dh)
        .filter(|k| k.len() == 65 && PublicKey::from_sec1_bytes(k).is_ok());
    let auth = unpadded(&req.keys.auth).filter(|a| a.len() == 16);
    let (Some(p256dh), Some(auth)) = (p256dh, auth) else {
        return Err(invalid_subscription(
            "keys.p256dh is a 65-byte P-256 public key and keys.auth 16 bytes, base64url",
        ));
    };
    let expires = match req.expiration_time {
        None => None,
        Some(ms) if ms <= LATEST_EXPIRY_MS => Some(UNIX_EPOCH + Duration::from_millis(ms)),
        Some(_) => return Err(invalid_subscription("expirationTime is not a time")),
    };
    let pairing = pairing_of(caller);
    let Some((id, created)) = app
        .shared(async |tx| {
            if let Some(pairing) = pairing
                && !permissions::pairing_active(tx, pairing).await?
            {
                return Ok(None);
            }
            Ok(Some(
                push::push_subscribe(tx, &req.endpoint, &p256dh, &auth, expires, pairing).await?,
            ))
        })
        .await?
    else {
        return Err(Refusal::unauthorized());
    };
    Ok(Json(json!({"ok": true, "id": id, "created": created})))
}

async fn unsubscribe(State(app): AppState, body: Result<Bytes, BytesRejection>) -> JsonRes {
    let req: RemoveRequest =
        json_body(body).ok_or_else(|| invalid_subscription(r#"the body is {"endpoint": text}"#))?;
    let removed = app
        .shared(async |tx| push::push_unsubscribe(tx, &req.endpoint).await)
        .await?;
    Ok(Json(json!({"ok": true, "removed": removed})))
}

/// Single outgoing dispatcher loop: runs on commit wakeups (`outgoing`, `goals`, `settings`) and
/// on [`outgoing::DISPATCH_TICK`] (10 seconds), releasing due notifications.
pub(super) async fn dispatcher(app: Arc<App>) {
    let mut wake = app.services.store.subscribe();
    let mut cursor = None;
    let mut cache_checked: Option<Instant> = None;
    // One timer for the whole loop: every commit of the core ends a round, so a timer made in each round never ends.
    let mut tick = time::interval_at(
        Instant::now() + outgoing::DISPATCH_TICK,
        outgoing::DISPATCH_TICK,
    );
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut ticked = false;
    loop {
        let news = match cursor {
            None => {
                cursor = read(app.services.store.last_event().await);
                true
            }
            Some(after) => match read(app.services.store.events_after(after).await) {
                Some(events) => {
                    if let Some(last) = events.last() {
                        cursor = Some(last.seq);
                    }
                    events.iter().any(|e| {
                        matches!(
                            e.source.as_str(),
                            "outgoing" | "goals" | "settings" | "reports" | "notices"
                        )
                    })
                }
                None => false,
            },
        };
        if news || ticked {
            let zone = read(drive::person_zone(&app.services.store).await)
                .unwrap_or_else(|| "UTC".to_owned());
            if let Some(batch) = read(
                app.services
                    .store
                    .shared(async |tx| outgoing::dispatch_due(tx, outgoing::now_utc(), &zone).await)
                    .await,
            ) && (!batch.released.is_empty() || !batch.promoted.is_empty())
            {
                app.services.store.notify();
            }
        }
        // The alert reads every agent's day, so it runs here, apart from any turn, at most once a minute.
        if cache_checked.is_none_or(|at| at.elapsed() >= CACHE_ALERT_EVERY) {
            cache_checked = Some(Instant::now());
            read(cache_breaks::alert(&app.services.store).await);
        }
        ticked = tokio::select! {
            _ = wake.changed() => false,
            _ = tick.tick() => true,
        };
    }
}

/// Sweeps once at start, then on `goals` or `outgoing` events (or [`RETRY`] after an incomplete sweep); store commits wake the watch.
pub(super) async fn sender(app: Arc<App>, vapid: Vapid) {
    let client = crate::http_client::builder()
        .timeout(SEND_TIMEOUT)
        .build()
        .expect("the push client builds");
    let mut wake = app.services.store.subscribe();
    let (mut cursor, mut retry_at) = (None, None);
    loop {
        let due = match cursor {
            None => {
                cursor = read(app.services.store.last_event().await);
                cursor.is_some()
            }
            Some(after) => match read(app.services.store.events_after(after).await) {
                Some(events) => {
                    if let Some(last) = events.last() {
                        cursor = Some(last.seq);
                    }
                    events.iter().any(|e| {
                        matches!(
                            e.source.as_str(),
                            "goals" | "outgoing" | "settings" | "reports" | "notices"
                        )
                    }) || retry_at.is_some_and(|at| Instant::now() >= at)
                }
                None => false,
            },
        };
        if due {
            retry_at = sweep(&app, &vapid, &client)
                .await
                .then(|| Instant::now() + RETRY);
        }
        tokio::select! {
            _ = wake.changed() => {}
            () = time::sleep(IDLE) => {}
        }
    }
}

fn read<T>(result: Result<T, StoreError>) -> Option<T> {
    result.map_err(|error| store::report(&error)).ok()
}

async fn sweep(app: &App, vapid: &Vapid, client: &Client) -> bool {
    let Some(mut owed) = read(
        app.services
            .store
            .shared(async |tx| push::push_owed(tx).await)
            .await,
    ) else {
        return true;
    };
    let (mut left, mut stopped) = (false, None);
    for owed in &mut owed {
        let device = owed.subscription.id.as_str();
        if stopped == Some(device)
            || owed
                .subscription
                .pairing
                .is_some_and(|pairing| app.is_revoked(Caller::Paired(pairing)))
        {
            stopped = Some(device);
            continue;
        }
        if !owed.close {
            match read(
                app.services
                    .store
                    .shared_quiet(async |tx| push::push_still_owed(tx, owed).await)
                    .await,
            ) {
                Some(Some(message)) => owed.message = message,
                // The device is owed nothing for this tag any more.
                Some(None) => continue,
                None => {
                    left = true;
                    continue;
                }
            }
        }
        let recorded = match post_message(client, vapid, owed).await {
            Ok(s) if s.is_success() => {
                if owed
                    .subscription
                    .pairing
                    .is_some_and(|pairing| app.is_revoked(Caller::Paired(pairing)))
                {
                    stopped = Some(device);
                    continue;
                }
                let shown = (!owed.close).then_some(owed.message.as_str());
                app.services
                    .store
                    .shared(async |tx| push::push_shown(tx, device, &owed.tag, shown).await)
                    .await
            }
            Ok(StatusCode::NOT_FOUND | StatusCode::GONE) => {
                stopped = Some(device);
                app.services
                    .store
                    .shared(async |tx| push::push_gone(tx, device).await)
                    .await
            }
            failed => {
                let host = Url::parse(&owed.subscription.endpoint)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "?".to_owned());
                match failed {
                    Ok(status) => eprintln!("lina-core: push to {host} answered {status}"),
                    Err(why) => eprintln!("lina-core: push to {host} failed: {why}"),
                }
                stopped = Some(device);
                left = true;
                Ok(())
            }
        };
        left |= read(recorded).is_none();
    }
    left
}

async fn post_message(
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
        owed.wake_up().as_bytes(),
        &device,
        &owed.subscription.auth,
        &SecretKey::generate(),
        &salt,
    );
    let expires = (SystemTime::now() + JWT_LIFE)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let header = URL_SAFE_NO_PAD.encode(r#"{"typ":"JWT","alg":"ES256"}"#);
    let claims =
        json!({"aud": endpoint.origin().ascii_serialization(), "exp": expires, "sub": SUBJECT});
    let signed = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
    let sig: Signature = SigningKey::from(&vapid.key).sign(signed.as_bytes());
    let token = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()));
    let topic = URL_SAFE_NO_PAD.encode(&Sha256::digest(owed.wake.as_bytes())[..24]);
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
        .header("Topic", topic)
        .body(body)
        .send()
        .await
        .map(|response| response.status())
        // The error names the endpoint, whose path is the device's capability, so it is not passed on.
        .map_err(|_| "no answer")
}

fn encrypt(
    plaintext: &[u8],
    device: &PublicKey,
    auth: &[u8],
    sender: &SecretKey,
    salt: &[u8; 16],
) -> Vec<u8> {
    let (device_public, sender_public) = (
        device.to_sec1_point(false),
        sender.public_key().to_sec1_point(false),
    );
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
    let (mut cek, mut nonce) = (Key::<Aes128Gcm>::default(), Nonce::<Aes128Gcm>::default());
    keys.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .expect("16 bytes < 32");
    keys.expand(b"Content-Encoding: nonce\0", &mut nonce)
        .expect("12 bytes < 32");
    // The delimiter 2 marks the last record, and here the only one.
    let sealed = Aes128Gcm::new(&cek)
        .encrypt(&nonce, [plaintext, &[2]].concat().as_slice())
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

    /// RFC 8291 Appendix A, byte for byte.
    #[test]
    fn the_rfc_8291_example_encrypts_to_its_body() {
        let dec = |s| URL_SAFE_NO_PAD.decode(s).unwrap();
        let sender =
            SecretKey::from_slice(&dec("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let device = PublicKey::from_sec1_bytes(&dec(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        ))
        .unwrap();
        let salt: [u8; 16] = dec("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt(
            b"When I grow up, I want to be a watermelon",
            &device,
            &dec("BTBZMqHH6r4Tts7J_aSIgg"),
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
