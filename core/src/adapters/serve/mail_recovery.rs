use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    response::IntoResponse,
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use super::{App, AppState, JsonRes, Refusal, Res, gate::Device};
use crate::channels::{
    passes,
    readers::{mail, read_secret},
};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/notices/{id}/mail-recovery", get(question).post(answer))
}

pub(super) struct Hold {
    at: String,
    account: mail::MailAccount,
    base: String,
    attempt: Option<Attempt>,
    question: Arc<std::sync::OnceLock<ReturnedQuestion>>,
}

impl Hold {
    pub(super) fn new(now: DateTime<Utc>, account: mail::MailAccount, base: &str) -> Self {
        Self {
            at: now.to_rfc3339(),
            account,
            base: base.to_owned(),
            attempt: None,
            question: Arc::default(),
        }
    }
}

struct Attempt {
    id: Uuid,
    notice: Uuid,
    device: String,
    expires: Instant,
}

struct ReturnedQuestion {
    notice: Uuid,
    bindings: Vec<(Uuid, i64)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    attempt: Uuid,
    retry: bool,
}

fn unavailable() -> Refusal {
    Refusal::conflict(
        "mail_recovery_unavailable",
        "Mail remains on hold or this request is no longer current.",
    )
}

async fn question(State(app): AppState, device: Device, Path(id): Path<String>) -> Res {
    let notice = Uuid::parse_str(&id).map_err(|_| unavailable())?;
    let mut pending = app.mail_recovery.lock().await;
    let hold = pending.as_mut().ok_or_else(unavailable)?;
    let client = app.owner_store.client().await.map_err(Refusal::store)?;
    let found = crate::talk::notice::mail_failing_notice_client(&client, notice)
        .await
        .map_err(|e| Refusal::store(e.into()))?
        .ok_or_else(unavailable)?;
    passes::unchanged_mail_hold(&client, &hold.at, &found)
        .await
        .map_err(|e| Refusal::store(e.into()))?
        .ok_or_else(unavailable)?;
    drop(client);
    let now = Instant::now();
    if hold.attempt.as_ref().is_some_and(|a| a.expires <= now) {
        hold.attempt = None;
    }
    let device = device.owner_identity();
    let bindings = app
        .mail_periods
        .lock()
        .await
        .values()
        .filter(|b| mail::MailAccount::of(&b.account) == hold.account)
        .map(|b| (b.schedule.routine, b.schedule.revision))
        .collect();
    let attempt = hold.attempt.get_or_insert_with(|| Attempt {
        id: Uuid::new_v4(),
        notice,
        device: device.clone(),
        expires: now + Duration::from_secs(300),
    });
    if attempt.device != device || attempt.notice != notice {
        return Err(unavailable());
    }
    let reply = json!({
        "question": "Check whether this mail account can read messages again?",
        "attempt": attempt.id
    });
    let returned = hold.question.clone();
    let body = axum::body::Body::from_stream(futures_util::stream::once(async move {
        let bytes = reply.to_string();
        returned.get_or_init(|| ReturnedQuestion { notice, bindings });
        Ok::<_, std::convert::Infallible>(bytes)
    }));
    Ok((
        [
            ("cache-control", "no-store"),
            ("content-type", "application/json"),
        ],
        body,
    )
        .into_response())
}

impl Hold {
    pub(super) fn returned(&self, b: &crate::scheduler::period::Binding) -> Option<(Uuid, String)> {
        let a = self.question.get()?;
        (a.bindings
            .contains(&(b.schedule.routine, b.schedule.revision))
            && self.account == mail::MailAccount::of(&b.account))
        .then(|| (a.notice, self.at.clone()))
    }
}

async fn answer(
    State(app): AppState,
    device: Device,
    Path(id): Path<String>,
    body: Result<Json<Answer>, JsonRejection>,
) -> JsonRes {
    let Json(answer) = body.map_err(|_| {
        Refusal::bad_request("invalid_mail_answer", "Expected a mail recovery answer.")
    })?;
    let notice = Uuid::parse_str(&id).map_err(|_| unavailable())?;
    let mut pending = app.mail_recovery.lock().await;
    let hold = pending.as_mut().ok_or_else(unavailable)?;
    let attempt = hold.attempt.as_ref().ok_or_else(unavailable)?;
    if !answer.retry
        || attempt.id != answer.attempt
        || attempt.notice != notice
        || attempt.device != device.owner_identity()
        || attempt.expires <= Instant::now()
    {
        return Err(unavailable());
    }
    hold.attempt = None;
    let client = app.owner_store.client().await.map_err(Refusal::store)?;
    let found = crate::talk::notice::mail_failing_notice_client(&client, notice)
        .await
        .map_err(|e| Refusal::store(e.into()))?
        .ok_or_else(unavailable)?;
    let config = passes::unchanged_mail_hold(&client, &hold.at, &found)
        .await
        .map_err(|e| Refusal::store(e.into()))?
        .ok_or_else(unavailable)?;
    let config =
        serde_json::from_value(config.ok_or_else(unavailable)?).map_err(|_| unavailable())?;
    let token = read_secret(app.services.secrets.as_deref(), &config)
        .await
        .map_err(|_| unavailable())?;
    mail::recheck(&hold.base, &token, hold.account)
        .await
        .map_err(|_| unavailable())?;
    if !passes::end_mail_hold(&client, &hold.at, &found)
        .await
        .map_err(|e| Refusal::store(e.into()))?
    {
        return Err(unavailable());
    }
    *pending = None;
    Ok(Json(json!({"recovered":true})))
}
