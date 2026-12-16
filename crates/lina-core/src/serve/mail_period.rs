use super::{App, AppState, Refusal, gate::Device, talk::routine_message};
use crate::memory::{
    readers::{
        mail::period::{Count, Mailbox},
        read_secret,
    },
    routine_outputs::{self, Gap, Status},
};
use crate::scheduler::period::{self, Binding, Schedule};
use crate::settings::ChannelReaderConfig;
use crate::store::{AgentId, StoreError, scope};
use crate::talk::Turn;
use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use uuid::Uuid;

async fn config(app: &App, s: &Schedule) -> Result<Option<ChannelReaderConfig>, StoreError> {
    let owner = app.owner_store.client().await?;
    let sql = "SELECT settings #> '{channel_readers,mail}' FROM public.settings WHERE rev=$1 AND rev=(SELECT max(rev) FROM public.settings) AND settings #> '{channels,mail}'='true'::jsonb";
    Ok(owner
        .query_opt(sql, &[&s.settings_rev])
        .await?
        .and_then(|r| r.get::<_, Option<Value>>(0))
        .and_then(|v| serde_json::from_value(v).ok()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    revision: i64,
    account: String,
}

type Body = Result<Json<Declaration>, JsonRejection>;

fn parse(id: &str, body: Body) -> Result<(Uuid, Declaration), Refusal> {
    let invalid = || {
        Refusal::bad_request(
            "invalid_mail_count",
            "Provide the routine revision and the mail account.",
        )
    };
    let Json(mut input) = body.map_err(|_| invalid())?;
    input.account = input.account.trim().to_ascii_lowercase();
    if input.account.is_empty() || input.revision < 1 {
        return Err(invalid());
    }
    Ok((Uuid::parse_str(id).map_err(|_| invalid())?, input))
}

fn changed(ok: bool) -> Result<StatusCode, Refusal> {
    if ok {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Refusal::conflict(
            "mail_count_unavailable",
            "Check the current routine and mail connection.",
        ))
    }
}

pub(super) async fn put(
    State(app): AppState,
    device: Device,
    Path((agent, id)): Path<(String, String)>,
    body: Body,
) -> Result<StatusCode, Refusal> {
    let (id, input) = parse(&id, body)?;
    let owner = device.by();
    let Some(principal) = owner["principal"].as_str() else {
        return changed(false);
    };
    changed(
        declare(&app, principal, AgentId::new(agent), id, input)
            .await
            .map_err(Refusal::store)?,
    )
}

pub(super) async fn delete(
    State(app): AppState,
    device: Device,
    Path((agent, id)): Path<(String, String)>,
    body: Body,
) -> Result<StatusCode, Refusal> {
    let (id, input) = parse(&id, body)?;
    let owner = device.by();
    let Some(principal) = owner["principal"].as_str() else {
        return changed(false);
    };
    let mut live = app.mail_periods.lock().await;
    let keeper = AgentId::new(agent);
    let mut c = app.owner_store.client().await.map_err(Refusal::store)?;
    let tx = c
        .transaction()
        .await
        .map_err(|e| Refusal::store(e.into()))?;
    scope(&tx, &keeper).await.map_err(Refusal::store)?;
    let accepted = period::release(&tx, &keeper, id, input.revision, &input.account, principal)
        .await
        .map_err(Refusal::store)?;
    if accepted {
        tx.commit().await.map_err(|e| Refusal::store(e.into()))?;
        if live
            .get(&id)
            .is_some_and(|b| b.schedule.revision == input.revision)
        {
            live.remove(&id);
        }
    }
    changed(accepted)
}

async fn declare(
    app: &App,
    principal: &str,
    keeper: AgentId,
    id: Uuid,
    input: Declaration,
) -> Result<bool, StoreError> {
    let Some(schedule) = app
        .services
        .store
        .scoped(&keeper, async |tx| period::active(tx, &keeper, id).await)
        .await?
    else {
        return Ok(false);
    };
    if schedule.revision != input.revision {
        return Ok(false);
    }
    let Some(cfg) = config(app, &schedule).await? else {
        return Ok(false);
    };
    let Ok(token) = read_secret(app.services.secrets.as_deref(), &cfg).await else {
        return Ok(false);
    };
    let Ok(mail) = Mailbox::open(&app.mail_endpoint, &token, &cfg.shared_mailboxes).await else {
        return Ok(false);
    };
    let account = mail.account().to_owned();
    if account != input.account
        || cfg
            .account
            .as_deref()
            .is_some_and(|a| !a.trim().eq_ignore_ascii_case(&account))
        || mail.probe().await.is_err()
    {
        return Ok(false);
    }
    let mut live = app.mail_periods.lock().await;
    let mut c = app.owner_store.client().await?;
    let tx = c.transaction().await?;
    scope(&tx, &keeper).await?;
    let Some(binding) = schedule.bind(&tx, account, principal).await? else {
        return Ok(false);
    };
    tx.commit().await?;
    live.insert(id, binding);
    Ok(true)
}

async fn excluded(
    c: &impl tokio_postgres::GenericClient,
    b: &Binding,
) -> Result<HashSet<String>, StoreError> {
    Ok(c.query(
        "SELECT key FROM memory.channel_rooms WHERE account_id=$1 AND left_out",
        &[&b.account_id],
    )
    .await?
    .into_iter()
    .map(|r| r.get(0))
    .collect())
}

pub(super) async fn produce(app: &App, turn: &Turn) -> Result<Status, StoreError> {
    let ids: Vec<Uuid> = app
        .mail_periods
        .lock()
        .await
        .values()
        .filter(|b| b.schedule.conversation == turn.conversation)
        .map(|b| b.schedule.routine)
        .collect();
    if ids.is_empty() {
        return Ok(Status::Held);
    }
    let sql = "SELECT routine_id FROM public.fires WHERE turn_id=$1 AND (dispatch='queued' OR dispatch IS NULL) AND routine_id=ANY($2)";
    let Some(row) = turn
        .scoped(&app.services.store, async |tx| {
            Ok(tx.query_opt(sql, &[&turn.id, &ids]).await?)
        })
        .await?
    else {
        return Ok(Status::Held);
    };
    let Some(binding) = app
        .mail_periods
        .lock()
        .await
        .get(&row.get::<_, Uuid>(0))
        .cloned()
    else {
        return Ok(Status::Held);
    };
    let asked = app
        .mail_recovery
        .lock()
        .await
        .as_ref()
        .and_then(|hold| hold.returned(&binding));
    if let Some((notice, at)) = asked {
        let mut c = app.owner_store.client().await?;
        let tx = c.transaction().await?;
        scope(&tx, &turn.agent).await?;
        if binding.current(&tx).await? && routine_message(&tx, turn).await?.is_some() {
            let sql="INSERT INTO public.mail_report_questions(turn_id,binding_id,notice_id,held_at,code,settings_rev)
                SELECT f.turn_id,b.id,n.notice_id,p.held_at,p.failed_code,$6
                FROM public.fires f JOIN memory.routine_bindings b USING(routine_id)
                JOIN talk.messages m ON m.turn_id=f.turn_id AND m.uid=$2 AND m.role='user'
                JOIN memory.channel_passes p ON p.channel='mail' AND p.node='core' AND p.told
                JOIN talk.notices n ON n.notice_id=$3 AND n.at>=p.held_at AND n.kind='channel_failing'
                WHERE f.turn_id=$1 AND (f.dispatch='queued' OR f.dispatch IS NULL) AND b.revision=$4 AND b.output='mail_count'
                AND p.held_at=$5::text::timestamptz AND n.data->>'code'=p.failed_code
                AND n.data->>'machine'=p.node AND n.data->>'channel'=p.channel AND n.data->'held'='true'::jsonb
                AND (f.routine_revision=b.revision OR (f.routine_revision IS NULL AND m.native->'manual_revision'=to_jsonb(b.revision)))";
            tx.execute(
                sql,
                &[
                    &turn.id,
                    &turn.message,
                    &notice,
                    &binding.schedule.revision,
                    &at,
                    &binding.schedule.settings_rev,
                ],
            )
            .await?;
            tx.commit().await?;
        }
    }
    let ((expected, skipped), rooms) = {
        let mut c = app.owner_store.client().await?;
        let tx = c.transaction().await?;
        scope(&tx, &turn.agent).await?;
        let Some(e) = binding.queued(&tx, turn).await? else {
            return Ok(Status::Held);
        };
        if routine_message(&tx, turn).await?.is_none() {
            return Ok(Status::Held);
        }
        (e, excluded(&*tx, &binding).await?)
    };
    let Some(cfg) = config(app, &binding.schedule).await? else {
        return Ok(Status::Held);
    };
    let Ok(token) = read_secret(app.services.secrets.as_deref(), &cfg).await else {
        return Ok(Status::Held);
    };
    let Ok(mail) = Mailbox::open(&app.mail_endpoint, &token, &cfg.shared_mailboxes).await else {
        return Ok(Status::Held);
    };
    if mail.account() != binding.account {
        return Ok(Status::Held);
    }
    let Some(result) = mail
        .count(expected.start, expected.end, &rooms, &binding.progress)
        .await
    else {
        return Ok(Status::Held);
    };
    let mut c = app.owner_store.client().await?;
    let tx = c.transaction().await?;
    scope(&tx, &turn.agent).await?;
    let Some((e, missed)) = binding.queued(&tx, turn).await? else {
        return Ok(Status::Held);
    };
    if skipped != missed
        || (expected.start, expected.end) != (e.start, e.end)
        || excluded(&*tx, &binding).await? != rooms
    {
        return Ok(Status::Held);
    }
    let Some(message) = routine_message(&tx, turn).await? else {
        return Ok(Status::Held);
    };
    let state = binding.register_due(&tx, turn, &e, missed).await?;
    if state != Status::Missing {
        return Ok(state);
    }
    let status = match result {
        Ok(Count::Pending) => routine_outputs::mark_missing(&tx, &e, Gap::MissingValue).await?,
        Ok(Count::Complete(value)) => binding.save(&tx, &e, turn, &message, value).await?,
        Err(_) => routine_outputs::mark_missing(&tx, &e, Gap::ReadFailed).await?,
    };
    if status != Status::Held {
        tx.commit().await?;
    }
    Ok(status)
}

pub(super) async fn recover(app: &App) -> Result<(), StoreError> {
    let bindings: Vec<_> = app.mail_periods.lock().await.values().cloned().collect();
    for b in bindings {
        let gaps = {
            let mut c = app.owner_store.client().await?;
            let tx = c.transaction().await?;
            scope(&tx, &b.schedule.keeper).await?;
            b.gaps(&tx).await?
        };
        for e in gaps {
            let Some(cfg) = config(app, &b.schedule).await? else {
                break;
            };
            let Ok(token) = read_secret(app.services.secrets.as_deref(), &cfg).await else {
                break;
            };
            let Ok(mail) = Mailbox::open(&app.mail_endpoint, &token, &cfg.shared_mailboxes).await
            else {
                break;
            };
            if mail.account() != b.account {
                break;
            }
            let mut c = app.owner_store.client().await?;
            let tx = c.transaction().await?;
            scope(&tx, &e.keeper).await?;
            let rooms = excluded(&*tx, &b).await?;
            let Some(turn) = b.claim(&tx, &e).await? else {
                continue;
            };
            let Some(message) = routine_message(&tx, &turn).await? else {
                continue;
            };
            if !crate::talk::begin(&tx, &turn).await? {
                continue;
            }
            let Ok(Some(Ok(Count::Complete(value)))) = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                mail.count(e.start, e.end, &rooms, &b.progress),
            )
            .await
            else {
                continue;
            };
            if !b.current(&tx).await?
                || excluded(&*tx, &b).await? != rooms
                || routine_outputs::status(&tx, &e).await? != Status::Missing
            {
                continue;
            }
            if matches!(
                b.save(&tx, &e, &turn, &message, value).await?,
                Status::Backfilled(_)
            ) && crate::talk::complete(&tx, &turn, &None).await?
            {
                tx.commit().await?;
            }
        }
    }
    Ok(())
}
