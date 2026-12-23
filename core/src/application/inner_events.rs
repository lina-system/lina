//! Turns what the store records into the events an agent feels (lina#568): the person's messages, a goal of the agent
//! that ended, a question of the agent left without an answer, and a long silence. It runs after a turn ends, at start
//! and at the next due time, never on the reply path.
//!
//! `advice_passed_over` and `promise_put_off` have no producer here: the store keeps no record of a warning that came
//! true or of a promise the person made, and a reading of words may not stand in for one.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};

use crate::application::inner_deriver::{
    self as appraisal, AppraisalConfig, DeriverError, StepOutcome,
};
use crate::goals;
use crate::memory::inner::InnerSource;
use crate::memory::inner_deriver::{self, DeriverEventKind, NewDeriverJob, NewTimer, TimerKind};
use crate::model::Magpie;
use crate::model::world::WorldClient;
use crate::outgoing::DndState;
use crate::platform::settings;
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::records;
use crate::world::bonds::{BondEventInput, EventKind, OWNER_PERSON_ID};
use crate::world::friendships;
use crate::world::models::WorldModels;

/// The cursor over the agent's conversation with the person.
const STREAM: &str = "talk";

/// An event older than this when it is first seen is not felt: World or the model was off, or the agent is new to it.
const FRESH_HOURS: i64 = 24;

/// What one pass reads before it changes anything.
struct Seen {
    since: DateTime<Utc>,
    model: Option<settings::ModelChoice>,
    ended: Vec<goals::Ended>,
    /// When the person's silence became a long absence, and the message it is counted from.
    absence: Option<(i64, DateTime<Utc>)>,
}

/// Records and appraises what is new for `agent`, and returns when the next event is due without a new message.
pub async fn pass(
    store: &Store,
    gateway: &Magpie,
    agent: &AgentId,
    now: DateTime<Utc>,
    config: AppraisalConfig,
) -> Result<Option<DateTime<Utc>>, DeriverError> {
    let Some(seen) = store
        .scoped(agent, async |tx| look(tx, agent, now, config).await)
        .await?
    else {
        return Ok(None);
    };

    for goal in seen.ended.iter().filter(|goal| goal.done) {
        let mut fact = BondEventInput::record_fact(
            EventKind::WorkDoneTogether,
            format!("goal:{}", goal.id),
            goal.at.date_naive(),
            goal.at,
        );
        fact.goal_id = Some(goal.id);
        appraisal::apply_record_fact(store, agent, &fact).await?;
    }
    if let Some((message, at)) = seen.absence
        && at <= now
        && at >= seen.since
    {
        let fact = BondEventInput::record_fact(
            EventKind::LongAbsence,
            format!("absence:{message}"),
            at.date_naive(),
            at,
        );
        appraisal::apply_record_fact(store, agent, &fact).await?;
    }
    store
        .scoped(agent, async |tx| {
            wait_for_answer(tx, agent, now, config).await
        })
        .await?;
    appraisal::fire_due_timers(store, agent, OWNER_PERSON_ID, now, config).await?;

    if let Some(choice) = seen.model {
        appraise(
            store,
            gateway,
            agent,
            now,
            config,
            &seen.ended,
            seen.since,
            choice,
        )
        .await?;
    }

    let due = store
        .scoped(agent, async |tx| {
            inner_deriver::next_due_at(tx, OWNER_PERSON_ID, now).await
        })
        .await?;
    let absence = seen.absence.map(|(_, at)| at).filter(|at| *at > now);
    Ok(due.into_iter().chain(absence).min())
}

/// Nothing while World is off.
async fn look(
    tx: &Transaction<'_>,
    agent: &AgentId,
    now: DateTime<Utc>,
    config: AppraisalConfig,
) -> Result<Option<Seen>, StoreError> {
    let engine = friendships::engine_state(tx).await?;
    if !engine.enabled {
        return Ok(None);
    }
    let on_since = DateTime::parse_from_rfc3339(&engine.toggled_at)
        .expect("world.engine_state is read as RFC 3339")
        .to_utc();
    let since = on_since.max(now - TimeDelta::hours(FRESH_HOURS));
    Ok(Some(Seen {
        since,
        model: settings::appraisal_model(tx).await?,
        ended: goals::ended_since(tx, agent, since).await?,
        absence: records::last_owner_message(tx, None)
            .await?
            .map(|(message, at)| (message, at + TimeDelta::days(config.absence_days))),
    }))
}

/// Keeps one timer on the question that ends the conversation, and none once the person or the agent went on.
async fn wait_for_answer(
    tx: &Transaction<'_>,
    agent: &AgentId,
    now: DateTime<Utc>,
    config: AppraisalConfig,
) -> Result<(), StoreError> {
    let Some((message, revision, asked_at)) = records::open_question(tx).await? else {
        inner_deriver::cancel_timers_by_kind(tx, OWNER_PERSON_ID, TimerKind::NoAnswer, now).await?;
        return Ok(());
    };
    let key = format!("question:{message}");
    if inner_deriver::timer_known(tx, OWNER_PERSON_ID, &key).await? {
        return Ok(());
    }
    inner_deriver::cancel_timers_by_kind(tx, OWNER_PERSON_ID, TimerKind::NoAnswer, now).await?;
    let zone = goals::drive::zone_in_tx(tx, agent).await?;
    let dnd = settings::settings_revision(tx, None)
        .await?
        .map(|revision| DndState::from_settings(&revision.settings))
        .unwrap_or_default();
    let wait = TimeDelta::minutes(config.no_answer_wait_minutes);
    // Do-not-disturb without an end gives no bound, so no question goes unanswered while it lasts.
    let Some(due_at) =
        appraisal::no_answer_due_at(asked_at, wait, dnd.resolved_zone(&zone), &[], &dnd)
    else {
        return Ok(());
    };
    inner_deriver::schedule_timer(
        tx,
        &NewTimer {
            person_id: OWNER_PERSON_ID.to_owned(),
            kind: TimerKind::NoAnswer,
            key,
            source_message_id: Some(message),
            source_revision: Some(revision),
            due_at,
        },
    )
    .await?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "one pass hands its reading of the store and its clock to the queue"
)]
async fn appraise(
    store: &Store,
    gateway: &Magpie,
    agent: &AgentId,
    now: DateTime<Utc>,
    config: AppraisalConfig,
    ended: &[goals::Ended],
    since: DateTime<Utc>,
    choice: settings::ModelChoice,
) -> Result<(), DeriverError> {
    store
        .scoped(agent, async |tx| {
            let old = records::last_message_before(tx, since).await?;
            inner_deriver::advance_cursor(tx, OWNER_PERSON_ID, STREAM, old).await?;
            for goal in ended {
                inner_deriver::enqueue(
                    tx,
                    &NewDeriverJob {
                        person_id: OWNER_PERSON_ID.to_owned(),
                        episode_key: format!("goal:{}", goal.id),
                        source: InnerSource::Goal(goal.id),
                        event_kind: DeriverEventKind::GoalEnded,
                        occurred_at: goal.at,
                        observed_on: goal.at.date_naive(),
                        due_at: now,
                        max_attempts: config.max_attempts,
                    },
                )
                .await?;
            }
            Ok(())
        })
        .await?;
    appraisal::enqueue_new_owner_messages(store, agent, OWNER_PERSON_ID, STREAM, now, config)
        .await?;
    let client = WorldClient::new(
        Arc::new(gateway.clone()),
        WorldModels {
            cheap: choice.model.clone(),
            strong: choice.model,
            cheap_effort: Some(choice.reasoning_effort),
        },
    );
    // A refused job comes due again later, so each round takes another one.
    loop {
        match appraisal::run_once(store, Some(&client), agent, OWNER_PERSON_ID, now, config).await?
        {
            StepOutcome::Idle | StepOutcome::NoModel => return Ok(()),
            StepOutcome::Refused { reason, .. } => eprintln!(
                "lina-core: an event of agent {} was not appraised: {reason}",
                agent.as_str()
            ),
            StepOutcome::Withdrawn { .. } | StepOutcome::Committed { .. } => {}
        }
    }
}
