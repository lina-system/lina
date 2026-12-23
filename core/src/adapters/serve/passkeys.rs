//! The owner's passkeys and the challenges they sign (lina#84): `/passkeys*`, each from an owner device. The option
//! itself is a setting (`settings.rs`), and an approval sends its assertion with the answer (`items.rs`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal};
use crate::events;
use crate::goals::{self, TodoId};
use crate::permissions::ask::todo::is_approval;
use crate::permissions::passkey::{self, Assertion, Creation, Purpose, Refused, Site};
use crate::settings;

const LONGEST_NAME: usize = 100;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/passkeys", get(list).post(register))
        .route("/passkeys/challenge", post(challenge))
        .route("/passkeys/{id}/remove", post(remove))
}

pub(super) fn refused(refused: Refused) -> Refusal {
    match refused {
        Refused::Required => Refusal::new(
            StatusCode::FORBIDDEN,
            "passkey_required",
            "this needs a passkey: sign a challenge of POST /passkeys/challenge and send the result",
        ),
        Refused::Invalid => Refusal::new(
            StatusCode::FORBIDDEN,
            "passkey_invalid",
            "the passkey check failed: ask for a new challenge and sign it with a registered passkey",
        ),
        Refused::NoOrigin => Refusal::conflict(
            "no_passkey_origin",
            "the core does not know the app's address: start it with --passkey-origin",
        ),
        Refused::NoPasskey => {
            Refusal::conflict("no_passkey", "register a passkey before turning this on")
        }
        Refused::AlreadyRegistered => {
            Refusal::conflict("passkey_known", "this passkey was registered before")
        }
        Refused::Last => Refusal::conflict(
            "last_passkey",
            "approvals need this passkey: register another one, or turn the passkey check off first",
        ),
    }
}

fn site(app: &App) -> Result<&Site, Refusal> {
    app.owner
        .passkey_site()
        .ok_or_else(|| refused(Refused::NoOrigin))
}

async fn list(State(app): AppState, _device: Device) -> JsonRes {
    let (on, passkeys) = app
        .shared(async |tx| {
            Ok((
                settings::passkey_approvals(tx).await?,
                passkey::active(tx).await?,
            ))
        })
        .await?;
    let origin = app.owner.passkey_site().map(Site::origin);
    Ok(Json(
        json!({"on": on, "origin": origin, "passkeys": passkeys}),
    ))
}

#[derive(Deserialize)]
#[serde(tag = "purpose", rename_all = "snake_case", deny_unknown_fields)]
enum Wanted {
    Register,
    Approve { item: Uuid },
    TurnOff,
}

async fn challenge(State(app): AppState, device: Device, body: Bytes) -> JsonRes {
    let Json(wanted) = Json::<Wanted>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_challenge",
            "the body holds purpose: register, turn_off, or approve with the item it approves",
        )
    })?;
    let site = site(&app)?;
    let by = device.owner_identity();
    let (challenge, expires_at) = app
        .shared(async |tx| {
            tx.execute(events::LOCK, &[]).await?;
            let digest;
            let purpose = match wanted {
                Wanted::Register => Purpose::Register,
                Wanted::TurnOff => Purpose::TurnOff,
                Wanted::Approve { item } => {
                    let card = goals::approval_card_meta(tx, TodoId(item)).await?;
                    let Some(card) = card.filter(|card| {
                        is_approval(card.approval.as_ref(), card.once_key.as_deref())
                    }) else {
                        return Ok(Err(Refusal::not_found(
                            "unknown_approval",
                            "no approval card has this id",
                        )));
                    };
                    if card.state != "open" {
                        return Ok(Err(Refusal::conflict(
                            "not_open",
                            "the approval card is not open",
                        )));
                    }
                    digest = passkey::digest(
                        &card.what,
                        card.once_key.as_deref(),
                        card.approval.as_ref(),
                    );
                    Purpose::Approve {
                        todo: item,
                        digest: &digest,
                    }
                }
            };
            Ok(Ok(passkey::issue(tx, purpose, &by).await?))
        })
        .await??;
    Ok(Json(
        json!({"challenge": challenge, "rp_id": site.rp_id(), "expires_at": expires_at}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPasskey {
    name: String,
    created: Creation,
    #[serde(default)]
    passkey: Option<Assertion>,
}

async fn register(State(app): AppState, device: Device, body: Bytes) -> JsonRes {
    let invalid = |message: &str| Refusal::bad_request("invalid_passkey", message);
    let Json(new) = Json::<NewPasskey>::from_bytes(&body)
        .map_err(|_| invalid("the body holds name, created and, while the check is on, passkey"))?;
    let name = new.name.trim();
    if name.is_empty() || name.chars().count() > LONGEST_NAME {
        return Err(invalid("name is empty or longer than 100 characters"));
    }
    let (device, by) = (device.owner_identity(), device.by());
    let id = app
        .shared(async |tx| {
            tx.execute(events::LOCK, &[]).await?;
            passkey::register(
                tx,
                app.owner.passkey_site(),
                name,
                &new.created,
                (&device, &by),
                new.passkey.as_ref(),
            )
            .await
        })
        .await?
        .map_err(refused)?;
    Ok(Json(json!({"id": id})))
}

async fn remove(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes {
    let removed = app
        .shared(async |tx| {
            tx.execute(events::LOCK, &[]).await?;
            passkey::remove(tx, &id).await
        })
        .await?
        .map_err(refused)?;
    Ok(Json(json!({"removed": removed})))
}
