use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    response::IntoResponse,
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

use super::{App, AppState, JsonRes, Refusal, Res, gate::Device};
use crate::memory::readers::{mail, read_secret};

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

const UNCHANGED_MAIL_HOLD: &str = "SELECT s.settings #> '{channel_readers,mail}' FROM memory.channel_passes p
    CROSS JOIN LATERAL (SELECT settings, rev FROM public.settings WHERE at <= p.held_at ORDER BY rev DESC LIMIT 1) s
    WHERE p.channel='mail' AND p.node='core' AND p.held_at=$1::text::timestamptz
        AND p.told AND s.settings #> '{channels,mail}'='true'::jsonb
        AND $2::timestamptz >= p.held_at AND $3::text=p.channel AND $4::text=p.node AND $5::text=p.failed_code
        AND NOT EXISTS (SELECT FROM public.settings later WHERE later.rev > s.rev
            AND (later.settings #> '{channels,mail}' IS DISTINCT FROM 'true'::jsonb
                OR later.settings #> '{channel_readers,mail}' IS DISTINCT FROM s.settings #> '{channel_readers,mail}'))";

async fn question(State(app): AppState, device: Device, Path(id): Path<String>) -> Res {
    let notice = Uuid::parse_str(&id).map_err(|_| unavailable())?;
    let mut pending = app.mail_recovery.lock().await;
    let hold = pending.as_mut().ok_or_else(unavailable)?;
    let client = app.owner_store.client().await.map_err(Refusal::store)?;
    let found = crate::talk::notice::mail_failing_notice_client(&client, notice)
        .await
        .map_err(|e| Refusal::store(e.into()))?
        .ok_or_else(unavailable)?;
    client
        .query_opt(
            UNCHANGED_MAIL_HOLD,
            &[
                &hold.at,
                &found.at,
                &found.channel,
                &found.machine,
                &found.code,
            ],
        )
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
    let row = client
        .query_opt(
            UNCHANGED_MAIL_HOLD,
            &[
                &hold.at,
                &found.at,
                &found.channel,
                &found.machine,
                &found.code,
            ],
        )
        .await
        .map_err(|e| Refusal::store(e.into()))?
        .ok_or_else(unavailable)?;
    let config = serde_json::from_value(row.get::<_, Option<Value>>(0).ok_or_else(unavailable)?)
        .map_err(|_| unavailable())?;
    let token = read_secret(app.services.secrets.as_deref(), &config)
        .await
        .map_err(|_| unavailable())?;
    mail::recheck(&hold.base, &token, hold.account)
        .await
        .map_err(|_| unavailable())?;
    let update = format!(
        "UPDATE memory.channel_passes SET held_at = NULL, good_at = clock_timestamp(),
            good_messages = 0, told = false, lifted = false
         WHERE channel = 'mail' AND node = 'core' AND held_at = $1::text::timestamptz
            AND EXISTS ({UNCHANGED_MAIL_HOLD})"
    );
    if client
        .execute(
            &update,
            &[
                &hold.at,
                &found.at,
                &found.channel,
                &found.machine,
                &found.code,
            ],
        )
        .await
        .map_err(|e| Refusal::store(e.into()))?
        != 1
    {
        return Err(unavailable());
    }
    *pending = None;
    Ok(Json(json!({"recovered":true})))
}
