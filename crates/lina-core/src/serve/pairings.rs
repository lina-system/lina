//! The app's devices, each paired with its own token (crate::work::pairing_start and its siblings). The owner starts a
//! pairing and reads its code on a device that holds a token; the new device trades the code at `/pair`, the one app
//! call with no token, and only that answer carries its token. A code or token travels only in a JSON body or the
//! header, never in an address or a log line. Each change is one `work` event of kind `pairing`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::gate::Device;
use super::runner::mint;
use super::view::{stamped, tagged};
use super::{App, Refusal};
use crate::work::{self, PairingId};

/// 32 letters and digits with none that reads as another, so a byte % 32 picks each with the same chance.
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

const CODE_LENGTH: usize = 10;

/// How long a code works.
const CODE_LIFE: Duration = Duration::from_secs(600);

const NAME_LENGTH: usize = 64;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/pairings", get(list).post(start))
        .route("/pairings/{id}/remove", post(remove))
}

fn invalid_name() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_name",
        "name must be 1 to 64 characters",
    )
}

fn invalid_code() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_code",
        "the body is {\"code\": text}",
    )
}

fn bad_code() -> Refusal {
    Refusal::new(
        StatusCode::UNAUTHORIZED,
        "bad_code",
        "the pairing code is unknown, used or past its time",
    )
}

/// The text of the body's field `name`; None when the body is not a JSON object with a string there.
fn text(body: Result<Bytes, BytesRejection>, name: &str) -> Option<String> {
    let Json(body) = Json::<Map<String, Value>>::from_bytes(&body.ok()?).ok()?;
    body.get(name)?.as_str().map(str::to_owned)
}

fn code() -> String {
    let mut bytes = [0u8; CODE_LENGTH];
    getrandom::fill(&mut bytes).expect("the system random source");
    bytes
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(byte % 32)]))
        .collect()
}

async fn start(
    State(app): State<Arc<App>>,
    _device: Device,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, Refusal> {
    let name = text(body, "name")
        .map(|name| name.trim().to_owned())
        .filter(|name| (1..=NAME_LENGTH).contains(&name.chars().count()))
        .ok_or_else(invalid_name)?;
    let code = code();
    let id = app
        .services
        .store
        .shared(async |transaction| work::pairing_start(transaction, &name, &code, CODE_LIFE).await)
        .await
        .map_err(Refusal::store)?;
    let expires_in = CODE_LIFE.as_secs();
    Ok(Json(
        json!({"ok": true, "id": id.0, "name": name, "code": code, "expires_in": expires_in}),
    ))
}

/// Trades a code for the device's token. A code is read as its letters and digits upper-cased, so one typed in lower
/// case or with a dash still pairs.
pub(super) async fn pair(
    State(app): State<Arc<App>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, Refusal> {
    let code: String = text(body, "code")
        .ok_or_else(invalid_code)?
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|letter| letter.to_ascii_uppercase())
        .collect();
    if code.len() != CODE_LENGTH || !code.bytes().all(|byte| ALPHABET.contains(&byte)) {
        return Err(bad_code());
    }
    let token = mint();
    let (id, name) = app
        .services
        .store
        .shared(async |transaction| work::pairing_redeem(transaction, &code, &token).await)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(bad_code)?;
    Ok(Json(json!({"token": token, "id": id.0, "name": name})))
}

async fn list(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, Refusal> {
    let pairings = app
        .services
        .store
        .shared(async |transaction| work::pairings(transaction).await)
        .await
        .map_err(Refusal::store)?;
    let pairings: Vec<Value> = pairings
        .into_iter()
        .map(|pairing| json!({"id": pairing.id.0, "name": pairing.name, "paired_at": pairing.paired_at}))
        .collect();
    Ok(tagged(&headers, &stamped(json!({"pairings": pairings}))))
}

/// An id that is not a uuid names no row, so it removes nothing, as a second remove of one row does.
async fn remove(
    State(app): State<Arc<App>>,
    _device: Device,
    Path(id): Path<String>,
) -> Result<Json<Value>, Refusal> {
    let removed = match Uuid::parse_str(&id) {
        Ok(id) => {
            let id = PairingId(id);
            let removed = app
                .services
                .store
                .shared(async |transaction| work::pairing_remove(transaction, id).await)
                .await
                .map_err(Refusal::store)?;
            if removed {
                app.tickets.revoke(id).await;
            }
            removed
        }
        Err(_) => false,
    };
    Ok(Json(json!({"ok": true, "removed": removed})))
}
