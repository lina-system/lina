// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Turns what the store records into the events an agent feels (lina#568): the person's messages, a goal of the agent
//! that ended, a question or a first message of the agent left without an answer, and a long silence. It runs after a turn ends, at start
//! and at the next due time, never on the reply path.
//!
//! `advice_passed_over` and `promise_put_off` have no producer here: the store keeps no record of a warning that came
//! true or of a promise the person made, and a reading of words may not stand in for one.

use chrono::{DateTime, TimeDelta, Utc};

use crate::application::affection;
use crate::application::inner_deriver::{
    self as appraisal, AppraisalConfig, DeriverError, StepOutcome,
};
use crate::goals;
use crate::memory::bonds::{self, BondEventInput, EventKind, OWNER_PERSON_ID};
use crate::memory::inner::InnerSource;
use crate::memory::inner_deriver::{self, DeriverEventKind, NewDeriverJob, NewTimer, TimerKind};
use crate::model::Magpie;
use crate::platform::settings;
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::records;
use crate::world::switch;

/// The cursor over the agent's conversation with the person.
const STREAM: &str = "talk";

/// An event older than this when it is first seen is not felt: World or the model was off, or the agent is new to it.
const FRESH_HOURS: i64 = 24;

/// What one pass reads before it changes anything.
struct Seen {
    /// When World was last turned on.
    active_since: DateTime<Utc>,
    /// The same or a day ago, whichever is later.
    since: DateTime<Utc>,
    model: Option<settings::ModelChoice>,
    ended: Vec<goals::Ended>,
    /// When the person's silence became a long absence, and the message it is counted from.
    absence: Option<(i64, DateTime<Utc>)>,
    first_message: Option<FirstMessage>,
}

/// A message the agent sent first since the person last wrote.
struct FirstMessage {
    sent_at: DateTime<Utc>,
    /// When its silence counts.
    due_at: Option<DateTime<Utc>>,
}

/// Records and appraises what is new for `agent`, and returns when the next event is due without a new message. When
/// World is turned off meanwhile, it stops there.
pub async fn pass(
    store: &Store,
    gateway: &Magpie,
    agent: &AgentId,
    now: DateTime<Utc>,
    config: AppraisalConfig,
) -> Result<Option<DateTime<Utc>>, DeriverError> {
    match record_and_appraise(store, gateway, agent, now, config).await {
        Err(DeriverError::WorldOff) => Ok(None),
        done => done,
    }
}

async fn record_and_appraise(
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
        // The silence may be stored already, as either kind, and its first message forgotten since.
        let counted = store
            .scoped(agent, async |tx| {
                let key = bonds::silence_key(message);
                for kind in [EventKind::FirstMessageUnanswered, EventKind::NoAnswer] {
                    if bonds::is_recorded(tx, agent, OWNER_PERSON_ID, kind, &key).await? {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .await?;
        let after_first = counted
            || seen
                .first_message
                .as_ref()
                .is_some_and(|first| first.sent_at < at);
        let fact = BondEventInput::record_fact(
            if after_first {
                EventKind::AbsenceAfterFirstMessage
            } else {
                EventKind::LongAbsence
            },
            absence_key(message),
            at.date_naive(),
            at,
        );
        appraisal::apply_record_fact(store, agent, &fact).await?;
    }
    let mut silence = seen
        .absence
        .zip(seen.first_message.as_ref().and_then(|first| first.due_at))
        .map(|((message, _), at)| (message, at));
    // A stored long absence already counts this silence. The store is asked and not the clock, because World may have
    // been off when the absence came due.
    if let Some((message, _)) = silence
        && store
            .scoped(agent, async |tx| {
                let key = absence_key(message);
                bonds::is_recorded(tx, agent, OWNER_PERSON_ID, EventKind::LongAbsence, &key).await
            })
            .await?
    {
        silence = None;
    }
    if let Some((message, at)) = silence
        && at <= now
        && at >= seen.since
    {
        let state = store
            .scoped(agent, async |tx| {
                affection::read(tx, agent, OWNER_PERSON_ID, at).await
            })
            .await?;
        let fact = BondEventInput::unanswered_first_message(&state, message, at.date_naive(), at);
        appraisal::apply_record_fact(store, agent, &fact).await?;
    }
    store
        .scoped(agent, async |tx| {
            wait_for_answer(tx, agent, &seen, now, config).await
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
    let silences = [seen.absence, silence].into_iter().flatten();
    let silences = silences.map(|(_, at)| at).filter(|at| *at > now);
    Ok(due.into_iter().chain(silences).min())
}

/// The key of the long absence that began after the person's message `last_from_person`.
fn absence_key(last_from_person: i64) -> String {
    format!("absence:{last_from_person}")
}

/// Nothing while World is off.
async fn look(
    tx: &Transaction<'_>,
    agent: &AgentId,
    now: DateTime<Utc>,
    config: AppraisalConfig,
) -> Result<Option<Seen>, StoreError> {
    let Some(active_since) = switch::active_since(tx).await? else {
        return Ok(None);
    };
    let since = active_since.max(now - TimeDelta::hours(FRESH_HOURS));
    let last_from_person = records::last_owner_message(tx, None).await?;
    let mut first_message = None;
    if let Some((message, _)) = last_from_person
        && let Some(sent_at) = records::first_message_after(tx, message).await?
    {
        let wait = TimeDelta::days(config.first_message_wait_days);
        first_message = Some(FirstMessage {
            sent_at,
            due_at: unanswered_at(tx, agent, sent_at, wait).await?,
        });
    }
    Ok(Some(Seen {
        active_since,
        since,
        model: settings::appraisal_model(tx).await?,
        ended: goals::ended_since(tx, agent, since).await?,
        absence: last_from_person
            .map(|(message, at)| (message, at + TimeDelta::days(config.absence_days))),
        first_message,
    }))
}

/// When something the agent wrote at `at` has waited `wait` of the person's reading hours.
async fn unanswered_at(
    tx: &Transaction<'_>,
    agent: &AgentId,
    at: DateTime<Utc>,
    wait: TimeDelta,
) -> Result<Option<DateTime<Utc>>, StoreError> {
    let zone = goals::drive::zone_in_tx(tx, agent).await?;
    Ok(appraisal::no_answer_due_at(
        at,
        wait,
        crate::day::parse_zone(&zone),
        &[],
    ))
}

/// Keeps one timer on the question that ends the conversation, and none once the person or the agent went on. After a
/// message the agent sent first there is none either: that silence is one fact already. A question from before World was
/// turned on has none, and neither has one whose wait ended more than a day ago.
async fn wait_for_answer(
    tx: &Transaction<'_>,
    agent: &AgentId,
    seen: &Seen,
    now: DateTime<Utc>,
    config: AppraisalConfig,
) -> Result<(), StoreError> {
    // The switch before the timer rows (0427_world_switch.sql). Turned off, or off and on again, since the look: the switch
    // has cancelled the timers, and what waited before it is not made up for.
    if switch::active_since(tx).await? != Some(seen.active_since) {
        return Ok(());
    }
    let question = match seen.first_message.is_some() {
        true => None,
        false => records::open_question(tx).await?,
    };
    let Some((message, revision, asked_at)) = question else {
        inner_deriver::cancel_timers_by_kind(tx, OWNER_PERSON_ID, TimerKind::NoAnswer, now).await?;
        return Ok(());
    };
    let wait = TimeDelta::minutes(config.no_answer_wait_minutes);
    let due_at = unanswered_at(tx, agent, asked_at, wait).await?;
    if asked_at < seen.active_since || due_at.is_some_and(|at| at < seen.since) {
        inner_deriver::cancel_timers_by_kind(tx, OWNER_PERSON_ID, TimerKind::NoAnswer, now).await?;
        return Ok(());
    }
    let key = format!("question:{message}");
    if inner_deriver::timer_known(tx, OWNER_PERSON_ID, &key).await? {
        return Ok(());
    }
    // The question before the timer rows, as a forget takes them (0427_world_switch.sql). One that changed since is read by
    // the next pass.
    let held = records::lock_context_messages(tx, &[message]).await?;
    inner_deriver::cancel_timers_by_kind(tx, OWNER_PERSON_ID, TimerKind::NoAnswer, now).await?;
    if held.get(&message).and_then(Option::as_deref) != Some(revision.as_str()) {
        return Ok(());
    }
    let Some(due_at) = due_at else {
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
    let on = store
        .scoped(agent, async |tx| {
            // The switch before the job rows; the store refuses a job from before World was turned on.
            if switch::active_since(tx).await?.is_none_or(|on| on > since) {
                return Ok(false);
            }
            let old = records::last_message_before(tx, since).await?;
            inner_deriver::advance_cursor(tx, OWNER_PERSON_ID, STREAM, old).await?;
            for goal in ended {
                inner_deriver::enqueue(
                    tx,
                    &NewDeriverJob {
                        person_id: OWNER_PERSON_ID.to_owned(),
                        // Names this ending: a goal that is resumed and ends again is another event.
                        episode_key: format!("goal:{}:{}", goal.id, goal.at.timestamp_micros()),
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
            Ok(true)
        })
        .await?;
    if !on {
        return Ok(());
    }
    appraisal::enqueue_new_owner_messages(store, agent, OWNER_PERSON_ID, STREAM, now, config)
        .await?;
    let client = appraisal::client(gateway, choice, store.clone());
    // A refused job comes due again later, so each round takes another one. World may be turned off during a call.
    loop {
        let active_since = store
            .scoped(agent, async |tx| switch::active_since(tx).await)
            .await?;
        if active_since.is_none_or(|on| on > since) {
            return Ok(());
        }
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
