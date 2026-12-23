//! The model, effort and context window an `app` conversation keeps from its first turn until the owner switches them
//! (lina#2291). The agent's own settings are the default of a conversation that has no pin yet.

use serde::Serialize;
use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use super::{LOCK_CONVERSATION, agent, app_conversation, point};
use crate::events;
use crate::model;
use crate::settings::ModelChoice;
use crate::store::{AgentId, StoreError, Transaction};

const PINNED: &str = "SELECT model, reasoning_effort, context_window FROM talk.conversations
     WHERE conversation_id = $1 AND model IS NOT NULL";
const IS_APP: &str =
    "SELECT EXISTS (SELECT FROM talk.conversations WHERE conversation_id = $1 AND kind = 'app')";
const PIN: &str =
    "UPDATE talk.conversations SET model = $2, reasoning_effort = $3, context_window = $4
     WHERE conversation_id = $1";
const WARM: &str = "SELECT EXISTS (SELECT FROM talk.turns WHERE conversation_id = $1
     AND (state = 'running' OR ended_at > now() - make_interval(secs => $2)))";
const LATEST: &str =
    "SELECT turn_id FROM talk.turns WHERE conversation_id = $1 ORDER BY seq DESC LIMIT 1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pin {
    pub(crate) model: String,
    pub(crate) effort: String,
    pub(super) window: i32,
}

impl Pin {
    fn from_row(row: &Row) -> Self {
        Self {
            model: row.get("model"),
            effort: row.get("reasoning_effort"),
            window: row.get("context_window"),
        }
    }

    /// The agent's window describes the agent's model, so a change of it reaches this pin only while both name the
    /// same model.
    pub(super) fn under(mut self, agent: &Row) -> Self {
        if self.model == agent.get::<_, &str>("model") {
            self.window = agent.get("context_window");
        }
        self
    }
}

pub(crate) async fn pinned(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<Pin>, StoreError> {
    let row = tx.query_opt(PINNED, &[&conversation]).await?;
    Ok(row.as_ref().map(Pin::from_row))
}

/// The pin a new turn of `conversation` is queued on, set from `agent` when it is the first; None for a conversation
/// that is not an `app` one. The caller holds the conversation's lock.
pub(super) async fn keep(
    tx: &Transaction<'_>,
    agent: &Row,
    conversation: Uuid,
) -> Result<Option<Pin>, StoreError> {
    if !tx
        .query_one(IS_APP, &[&conversation])
        .await?
        .get::<_, bool>(0)
    {
        return Ok(None);
    }
    let held = pinned(tx, conversation).await?;
    let pin = held
        .clone()
        .map_or_else(|| Pin::from_row(agent), |pin| pin.under(agent));
    if held.as_ref() != Some(&pin) {
        set(tx, conversation, &pin).await?;
    }
    Ok(Some(pin))
}

async fn set(tx: &Transaction<'_>, conversation: Uuid, pin: &Pin) -> Result<(), StoreError> {
    tx.execute(PIN, &[&conversation, &pin.model, &pin.effort, &pin.window])
        .await?;
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct Switched {
    model: String,
    reasoning_effort: String,
    /// False when the conversation already kept this pair, which records nothing.
    switched: bool,
    /// The provider's cache of this conversation is likely warm on another model, so the next request writes it again.
    rewrites_cache: bool,
}

/// Moves the agent's `app` conversation to `choice` for the turns queued from now on and records the switch in it.
/// Turns already queued or running keep the model they were queued on. None when the core serves no such agent.
pub(crate) async fn switch(
    tx: &Transaction<'_>,
    id: &AgentId,
    choice: ModelChoice,
    by: &Value,
) -> Result<Option<Switched>, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let Some(row) = agent(tx, id).await? else {
        return Ok(None);
    };
    let conversation = app_conversation(tx, id, &row).await?;
    tx.execute(LOCK_CONVERSATION, &[&conversation]).await?;
    let default = Pin::from_row(&row);
    let old = pinned(tx, conversation)
        .await?
        .map_or_else(|| default.clone(), |pin| pin.under(&row));
    // The gateway lists no window, so a model neither side names gets the smaller one: it compacts early rather than
    // sending a request the model refuses.
    let window = if choice.model == old.model {
        old.window
    } else if choice.model == default.model {
        default.window
    } else {
        old.window.min(default.window)
    };
    let new = Pin {
        model: choice.model,
        effort: choice.reasoning_effort,
        window,
    };
    set(tx, conversation, &new).await?;
    let switched = (&new.model, &new.effort) != (&old.model, &old.effort);
    if switched {
        let line = format!(
            "This conversation switched from {} ({}) to {} ({}).",
            old.model, old.effort, new.model, new.effort
        );
        let side = |pin: &Pin| json!({"model": pin.model, "reasoning_effort": pin.effort});
        let mut native = json!({"model_switch": {"from": side(&old), "to": side(&new), "by": by}});
        // The history places a turnless row after the last reply, so a turn that failed without one would sort after
        // the switch that followed it.
        if let Some(latest) = tx.query_opt(LATEST, &[&conversation]).await? {
            native["asked_in"] = json!(latest.get::<_, Uuid>(0));
        }
        let uid = format!("core:model-switch:{}", Uuid::new_v4().simple());
        point::core_note(tx, id, conversation, &uid, &line, native).await?;
    }
    let life = model::CACHE_LIFE.as_secs_f64();
    let warm: bool = tx.query_one(WARM, &[&conversation, &life]).await?.get(0);
    Ok(Some(Switched {
        rewrites_cache: warm && new.model != old.model,
        model: new.model,
        reasoning_effort: new.effort,
        switched,
    }))
}
