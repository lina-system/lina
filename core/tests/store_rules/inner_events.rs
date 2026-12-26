//! What the store records becomes what an agent feels (lina#568): facts and time without a model, readings with one.

use chrono::{DateTime, TimeDelta, Utc};
use lina_core::application::affection;
use lina_core::application::context::{Live, Provider as _};
use lina_core::application::inner_deriver::AppraisalConfig;
use lina_core::application::inner_events;
use lina_core::application::inner_layer::{LiveInner, StoredInner};
use lina_core::application::inner_life::{self, Refusals};
use lina_core::memory::bonds::{
    AffectionStep, DisplayReveal, DisplayRule, DisplayRuleSource, MoodName, MoodStrength,
};
use lina_core::memory::inner::{self, InnerSource, InnerState, NewInnerNote, OWNER_PERSON_ID};
use lina_core::model::Magpie as Gateway;
use lina_core::store::{AgentId, Store};
use lina_core::talk::bond_guard::InnerStateReader as _;
use lina_mock_magpie::{Magpie, Reply};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_postgres::Client;
use uuid::Uuid;

use super::inner_deriver::{
    seed_agent, seed_conv, seed_turn_and_msg, ts, until_asked, wait_for_one_blocked_by,
};
use crate::*;

const CONFIG: fn() -> AppraisalConfig = AppraisalConfig::default;

async fn world_on(owner: &Client, since: DateTime<Utc>) {
    let since: std::time::SystemTime = since.into();
    owner
        .execute("SELECT world.set_enabled(true, $1)", &[&since])
        .await
        .unwrap();
}

async fn world_off(owner: &Client, at: DateTime<Utc>) {
    let at: std::time::SystemTime = at.into();
    owner
        .execute("SELECT world.set_enabled(false, $1)", &[&at])
        .await
        .unwrap();
}

async fn set_models(owner: &Client) {
    owner
        .batch_execute(
            r#"INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
                '{"model_uses": {"judge": {"model": "m", "reasoning_effort": "low"},
                                 "appraisal": {"model": "m", "reasoning_effort": "low"}}}', '[]')"#,
        )
        .await
        .unwrap();
}

async fn say(
    owner: &Client,
    conversation: Uuid,
    uid: &str,
    text: &str,
    at: DateTime<Utc>,
) -> (i64, Uuid) {
    let (id, _, turn) = seed_turn_and_msg(
        owner,
        "alpha",
        "owner",
        conversation,
        uid,
        "complete",
        "owner",
        text,
        json!({}),
        at,
    )
    .await;
    (id, turn)
}

/// The agent's stored reply to `turn`.
async fn reply(
    owner: &Client,
    conversation: Uuid,
    turn: Uuid,
    uid: &str,
    text: &str,
    at: DateTime<Utc>,
) {
    let at: std::time::SystemTime = at.into();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', 'alpha', 'owner', $2, $2, $3, 'assistant', 'agent', 'agent', $4, 'x', $5, '{}')",
            &[&uid, &conversation.to_string(), &turn, &text, &at],
        )
        .await
        .unwrap();
}

/// A turn that no message of the person opened: its opening message carries `mark`.
async fn unprompted_turn(
    owner: &Client,
    conversation: Uuid,
    uid: &str,
    mark: &Value,
    at: DateTime<Utc>,
) -> Uuid {
    let turn = Uuid::new_v4();
    let sent: std::time::SystemTime = at.into();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'complete', 'cheap-world', 'low')",
            &[&turn, &conversation],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', 'alpha', 'owner', $2, $2, $3, 'user', 'gateway', 'agent', '', 'x', $4, $5)",
            &[&format!("{uid}-open"), &conversation.to_string(), &turn, &sent, mark],
        )
        .await
        .unwrap();
    turn
}

/// Such a turn, in which the agent wrote `text`.
async fn unprompted(
    owner: &Client,
    conversation: Uuid,
    uid: &str,
    text: &str,
    mark: Value,
    at: DateTime<Utc>,
) {
    let turn = unprompted_turn(owner, conversation, uid, &mark, at).await;
    reply(owner, conversation, turn, uid, text, at).await;
}

/// A goal of the agent in `state` since `at`.
async fn seed_goal(owner: &Client, title: &str, state: &str, at: DateTime<Utc>) -> Uuid {
    let goal = Uuid::new_v4();
    let talk = seed_conv(owner, "alpha", "owner", "goal").await;
    let at: std::time::SystemTime = at.into();
    owner
        .execute(
            "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction, state, state_why, state_at)
             VALUES ($1, 'alpha', $2, $3, 'Do it.', $4, 'agent', $5)",
            &[&goal, &talk, &title, &state, &at],
        )
        .await
        .unwrap();
    goal
}

async fn set_goal(owner: &Client, goal: Uuid, state: &str, at: DateTime<Utc>) {
    let at: std::time::SystemTime = at.into();
    let moved = owner
        .execute(
            "UPDATE goals.goals SET state = $2, state_at = $3 WHERE goal_id = $1",
            &[&goal, &state, &at],
        )
        .await
        .unwrap();
    assert_eq!(moved, 1);
}

/// Whether an unanswered first message bothers the agent, as its persona was read.
async fn set_minds(store: &Store, agent: &AgentId, minds: bool) {
    let rule = DisplayRule {
        pace: None,
        reveal: DisplayReveal::Some,
        covers: Vec::new(),
        slip_sentence: None,
        source: DisplayRuleSource::Persona,
    };
    store
        .scoped(agent, async |tx| {
            affection::set_reading(tx, &"0".repeat(64), &rule, None, minds, false).await
        })
        .await
        .unwrap();
}

/// The appraisals by the message or goal they are about, in the order they were queued, with where each stands.
async fn jobs(owner: &Client) -> Vec<(String, String)> {
    q2(
        owner,
        "SELECT episode_key, state FROM memory.inner_deriver_jobs ORDER BY source_message_id, occurred_at",
        &[],
    )
    .await
}

async fn kinds(owner: &Client) -> Vec<(String, String)> {
    q2(
        owner,
        "SELECT kind, episode_key FROM memory.bond_events WHERE state = 'active' ORDER BY occurred_at, kind",
        &[],
    )
    .await
}

fn answer(fields: Value) -> Reply {
    let mut full =
        json!({"kind": null, "felt": "calm after the chat", "plain_unsaid": "It was fine"});
    full.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    Reply::Stream(vec![full.to_string()], None)
}

#[tokio::test]
async fn recorded_facts_move_the_state_once_with_no_model_and_nothing_moves_while_world_is_off() {
    let (db, owner) = open_owner("inner_events_facts").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let goal = seed_goal(&owner, "Sort the shelf", "done", t0).await;
    let (_, turn) = say(&owner, conversation, "asked", "Morning.", t0).await;
    reply(
        &owner,
        conversation,
        turn,
        "question",
        "Shall we start with the shelf?",
        t0,
    )
    .await;

    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let soon = t0 + TimeDelta::minutes(1);
    assert_eq!(pass(soon).await, None);
    assert!(kinds(&owner).await.is_empty(), "World is off");

    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let done = ("work_done_together".to_owned(), format!("goal:{goal}"));
    let question_due = pass(soon).await.expect("the question has a bound");
    assert_eq!(question_due, t0 + TimeDelta::minutes(90));
    pass(soon).await;
    assert_eq!(
        kinds(&owner).await,
        std::slice::from_ref(&done),
        "one goal is one event"
    );

    // The bound passes: only the fact is recorded, and once.
    let absent = t0 + TimeDelta::days(7);
    assert_eq!(pass(question_due).await, Some(absent));
    pass(question_due + TimeDelta::minutes(1)).await;
    let recorded = kinds(&owner).await;
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!(recorded[1].0, "no_answer");

    // A week of silence is a long absence, once, and it leaves the agent mildly lonely.
    assert_eq!(pass(absent).await, None);
    pass(absent + TimeDelta::minutes(1)).await;
    let recorded = kinds(&owner).await;
    assert_eq!(recorded.len(), 3, "{recorded:?}");
    assert_eq!(recorded[2].0, "long_absence");
    let mood = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, absent).await
        })
        .await
        .unwrap()
        .mood
        .unwrap();
    assert_eq!(
        (mood.name, mood.strength),
        (MoodName::Lonely, MoodStrength::Mild)
    );
    let notes: i64 = count_of(&owner, "SELECT count(*) FROM memory.inner_notes", &[]).await;
    let jobs: i64 = count_of(
        &owner,
        "SELECT count(*) FROM memory.inner_deriver_jobs",
        &[],
    )
    .await;
    assert_eq!((notes, jobs), (0, 0), "no model, no inner layer");
}

/// What an agent feels about a goal rests on how it ended, so the appraisal is told and need not guess.
#[tokio::test]
async fn an_appraisal_of_an_ended_goal_is_told_whether_it_was_completed() {
    let (db, owner) = open_owner("inner_events_goal_ending").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    seed_goal(&owner, "Sort the shelf", "done", t0).await;
    let door = seed_goal(&owner, "Paint the door", "stopped", t0).await;
    let calm = || answer(json!({"kind": null, "felt": "calm", "plain_unsaid": "It is over"}));
    let magpie = Magpie::start(vec![calm(), calm(), calm()]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let alpha = AgentId::new("alpha");
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    pass(t0 + TimeDelta::minutes(1)).await;

    let asked = magpie.requests();
    assert_eq!(asked.len(), 2);
    for told in [
        "A goal ended, completed: Sort the shelf",
        "A goal ended, stopped before it was completed: Paint the door",
    ] {
        let with = asked.iter().filter(|r| r.body.to_string().contains(told));
        assert_eq!(with.count(), 1, "{told}");
    }

    // The person took the stopped goal up again and it was completed: that is another ending, and it is read once too.
    let later = t0 + TimeDelta::hours(1);
    set_goal(&owner, door, "done", later).await;
    pass(later).await;
    pass(later + TimeDelta::minutes(1)).await;
    let asked = magpie.requests();
    assert_eq!(asked.len(), 3, "a later ending of a goal is read once");
    let told = "A goal ended, completed: Paint the door";
    assert!(asked[2].body.to_string().contains(told));
}

/// A duty's shell check runs in a goal of its own that no person or model sees (lina#2115). Its end is no event.
#[tokio::test]
async fn the_end_of_a_duty_s_check_is_not_appraised() {
    let (db, owner) = open_owner("inner_events_duty_check").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    owner
        .batch_execute(
            "INSERT INTO goals.duties (duty_id, agent, title, target, criteria, check_file, cron, zone, next_due, state_at, created_at)
             VALUES ('00000000-0000-0000-0000-0000000000d1', 'alpha', 'CI', 'main', 'green', 'ci', '0 9 * * *', 'UTC', now(), now(), now())",
        )
        .await
        .unwrap();
    for state in ["done", "stopped"] {
        let check = seed_goal(&owner, "Check: CI", state, t0).await;
        let carries = "INSERT INTO goals.duty_checks (duty_id, revision, due, started_at, deadline, goal_id, result, evidence, ended_at)
            VALUES ('00000000-0000-0000-0000-0000000000d1', 1, now(), now(), now(), $1, 'ok', 'green', now())";
        owner.execute(carries, &[&check]).await.unwrap();
    }
    seed_goal(&owner, "Sort the shelf", "done", t0).await;
    let magpie = Magpie::start(vec![answer(
        json!({"kind": null, "felt": "calm", "plain_unsaid": "It is over"}),
    )]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let now = t0 + TimeDelta::minutes(1);
    inner_events::pass(&store, &gateway, &AgentId::new("alpha"), now, CONFIG())
        .await
        .unwrap();
    let asked = magpie.requests();
    assert_eq!(asked.len(), 1, "a duty's check was appraised");
    assert!(asked[0].body.to_string().contains("Sort the shelf"));
    assert_eq!(jobs(&owner).await.len(), 1);
}

/// A goal the person took up again has not ended, whether that is seen before the model is asked or after it answered.
#[tokio::test]
async fn a_goal_that_is_open_again_is_not_appraised_as_ended() {
    let (db, owner) = open_owner("inner_events_goal_resumed").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let pass = async |magpie: &Magpie, now| {
        let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };

    let magpie = Magpie::start(vec![Reply::Busy(1), answer(json!({}))]);
    let shelf = seed_goal(&owner, "Sort the shelf", "stopped", t0).await;
    pass(&magpie, t0).await;
    assert_eq!(magpie.requests().len(), 1);
    set_goal(&owner, shelf, "open", t0 + TimeDelta::seconds(20)).await;
    pass(&magpie, t0 + TimeDelta::seconds(30)).await;
    assert_eq!(
        magpie.requests().len(),
        1,
        "a goal that is open again was appraised"
    );

    let (release, gate) = std::sync::mpsc::channel();
    let calm = json!({"kind": null, "felt": "calm", "plain_unsaid": "It is over"});
    let magpie = Magpie::start(vec![Reply::Gated(vec![calm.to_string()], gate)]);
    let later = t0 + TimeDelta::minutes(10);
    let door = seed_goal(&owner, "Paint the door", "stopped", later).await;
    let resumed = async {
        until_asked(&magpie, 1).await;
        set_goal(&owner, door, "open", later + TimeDelta::seconds(20)).await;
        release.send(()).unwrap();
    };
    tokio::join!(pass(&magpie, later), resumed);
    let notes = count_of(&owner, "SELECT count(*) FROM memory.inner_notes", &[]).await;
    assert_eq!(notes, 0, "a goal resumed meanwhile left a note");
    let states: Vec<String> = jobs(&owner).await.into_iter().map(|(_, s)| s).collect();
    assert_eq!(states, ["withdrawn", "withdrawn"]);
}

/// Every kind an answer may name is something the person said, and an ended goal is nothing they said.
#[tokio::test]
async fn a_kind_named_for_an_ended_goal_is_refused() {
    let (db, owner) = open_owner("inner_events_goal_kind").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    seed_goal(&owner, "Paint the door", "stopped", t0).await;
    let magpie = Magpie::start(vec![answer(
        json!({"kind": "rough_words", "felt": "hurt by the stop"}),
    )]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    inner_events::pass(&store, &gateway, &AgentId::new("alpha"), t0, CONFIG())
        .await
        .unwrap();
    assert_eq!(magpie.requests().len(), 1);
    assert!(kinds(&owner).await.is_empty(), "a stopped goal is an event");
    let notes = count_of(&owner, "SELECT count(*) FROM memory.inner_notes", &[]).await;
    assert_eq!(notes, 0, "a kind for an ended goal was accepted");
    assert_eq!(jobs(&owner).await[0].1, "queued", "it is asked again");
}

/// The store keeps no record of a warning that came true or of a promise whose day passed (moved from lina#179). So the
/// two kinds that need one are never written, not even when the words sound like it and the model names them.
#[tokio::test]
async fn advice_passed_over_and_a_promise_put_off_are_never_written_from_words() {
    let (db, owner) = open_owner("inner_events_no_record").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let next_day = t0 + TimeDelta::hours(24);
    let named = |kind: &str| answer(json!({"kind": kind, "about": "the backup"}));

    for (uid, text, said_at, kind) in [
        (
            "promise",
            "I promise I will make the backup today.",
            t0,
            "promise_put_off",
        ),
        (
            "lost",
            "You warned me, and now the files are gone.",
            next_day,
            "advice_passed_over",
        ),
    ] {
        let (_, turn) = say(&owner, conversation, uid, text, said_at).await;
        let warning = "Make a backup before you update.";
        reply(
            &owner,
            conversation,
            turn,
            &format!("{uid}-reply"),
            warning,
            said_at,
        )
        .await;
        let magpie = Magpie::start((0..3).map(|_| named(kind)).collect());
        let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
        // Every try the message has, and one pass more.
        for minutes in [1, 5, 10, 15] {
            let now = said_at + TimeDelta::minutes(minutes);
            inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
                .await
                .unwrap();
        }
        assert_eq!(magpie.requests().len(), 3, "{uid}: tries");
    }
    let written = kinds(&owner).await;
    assert!(written.is_empty(), "{written:?}");
    let reasons = q2::<String, String>(
        &owner,
        "SELECT episode_key, coalesce(last_error, '') FROM memory.inner_deriver_jobs ORDER BY source_message_id",
        &[],
    )
    .await;
    let refused = "kind is a record fact written by code alone, not by appraisal".to_owned();
    assert_eq!(
        reasons,
        [
            ("msg:promise".to_owned(), refused.clone()),
            ("msg:lost".to_owned(), refused)
        ]
    );
}

#[tokio::test]
async fn an_answer_before_the_bound_cancels_the_question() {
    let (db, owner) = open_owner("inner_events_answered").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let (_, turn) = say(&owner, conversation, "first", "Morning.", t0).await;
    reply(&owner, conversation, turn, "question", "Tea or coffee?", t0).await;
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    pass(t0 + TimeDelta::minutes(1)).await;
    let answered = t0 + TimeDelta::minutes(30);
    let (_, turn) = say(&owner, conversation, "answer", "Tea.", answered).await;
    reply(&owner, conversation, turn, "thanks", "Tea it is.", answered).await;
    assert_eq!(
        pass(answered + TimeDelta::minutes(1)).await,
        Some(answered + TimeDelta::days(7))
    );
    pass(t0 + TimeDelta::hours(3)).await;
    assert!(kinds(&owner).await.is_empty());
}

/// A forget holds its messages while it removes the timers that rest on them. A pass that waits for the new question must
/// not hold the old question's timer yet (`0427_world_switch.sql`), or neither would ever go on.
#[tokio::test]
async fn a_pass_locks_the_new_question_before_the_timer_of_the_old_one() {
    let (db, owner) = open_owner("inner_events_question_first").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let (_, turn) = say(&owner, conversation, "first", "Morning.", t0).await;
    reply(&owner, conversation, turn, "old", "Tea or coffee?", t0).await;
    pass(t0 + TimeDelta::minutes(1)).await;
    let answered = t0 + TimeDelta::minutes(30);
    let (_, turn) = say(&owner, conversation, "answer", "Tea.", answered).await;
    reply(
        &owner,
        conversation,
        turn,
        "new",
        "Green or black?",
        answered,
    )
    .await;

    let waiting = "SELECT count(*) FROM memory.inner_deriver_timers WHERE state = 'scheduled'";
    assert_eq!(count_of(&owner, waiting, &[]).await, 1, "the old timer");
    let forget = connect(&db.owner_dsn()).await;
    forget
        .batch_execute("BEGIN; SELECT FROM talk.messages WHERE uid = 'new' FOR UPDATE")
        .await
        .unwrap();
    let timer = async {
        wait_for_one_blocked_by(&owner, &forget).await;
        let timer = "SELECT FROM memory.inner_deriver_timers FOR UPDATE NOWAIT";
        let free = forget.batch_execute(timer).await;
        forget.batch_execute("ROLLBACK").await.unwrap();
        free
    };
    let (_, free) = tokio::join!(pass(answered + TimeDelta::minutes(1)), timer);
    free.expect("the pass held the old timer while it waited for the new question");
    let waiting: i64 = count_of(
        &owner,
        "SELECT count(*) FROM memory.inner_deriver_timers AS t JOIN talk.messages AS m ON m.message_id = t.source_message_id
         WHERE t.state = 'scheduled' AND m.uid = 'new'",
        &[],
    )
    .await;
    assert_eq!(waiting, 1);
}

/// The person answered the old question, so its timer goes even when the new question changed while the pass waited for it.
#[tokio::test]
async fn an_answered_question_is_not_recorded_when_the_new_one_changes_meanwhile() {
    let (db, owner) = open_owner("inner_events_question_changed").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let (_, turn) = say(&owner, conversation, "first", "Morning.", t0).await;
    reply(&owner, conversation, turn, "old", "Tea or coffee?", t0).await;
    pass(t0 + TimeDelta::minutes(1)).await;
    let answered = t0 + TimeDelta::minutes(60);
    let (_, turn) = say(&owner, conversation, "answer", "Tea.", answered).await;
    let asked = t0 + TimeDelta::minutes(95);
    reply(&owner, conversation, turn, "new", "Green or black?", asked).await;

    let change = connect(&db.owner_dsn()).await;
    change
        .batch_execute("BEGIN; UPDATE talk.messages SET native = native WHERE uid = 'new'")
        .await
        .unwrap();
    let commit = async {
        wait_for_one_blocked_by(&owner, &change).await;
        change.batch_execute("COMMIT").await.unwrap();
    };
    // The old timer was due after 90 minutes.
    tokio::join!(pass(asked + TimeDelta::minutes(1)), commit);
    assert!(
        kinds(&owner).await.is_empty(),
        "the old question was answered"
    );

    pass(asked + TimeDelta::minutes(2)).await;
    let waiting = "SELECT count(*) FROM memory.inner_deriver_timers WHERE state = 'scheduled'";
    assert_eq!(
        count_of(&owner, waiting, &[]).await,
        1,
        "the next pass waits for the new one"
    );
}

/// An answer that opened work, is still being replied to, or whose reply failed is an answer like any other.
#[tokio::test]
async fn any_later_message_of_the_person_answers_the_question() {
    let (db, owner) = open_owner("inner_events_any_answer").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    for (day, (case, state, native)) in (0..).zip([
        ("sorted", "complete", json!({"kind": {"how": "do"}})),
        ("running", "running", json!({})),
        ("failed", "failed", json!({})),
    ]) {
        let asked = t0 + TimeDelta::days(day);
        let opening = format!("opening-{case}");
        let (_, turn) = say(&owner, conversation, &opening, "Morning.", asked).await;
        let question = format!("question-{case}");
        let text = "Shall I sort the shelf?";
        reply(&owner, conversation, turn, &question, text, asked).await;
        let due = asked + TimeDelta::minutes(90);
        assert_eq!(pass(asked).await, Some(due), "{case}");
        seed_turn_and_msg(
            &owner,
            "alpha",
            "owner",
            conversation,
            &format!("answer-{case}"),
            state,
            "owner",
            "Yes, please.",
            native,
            asked + TimeDelta::minutes(1),
        )
        .await;
        pass(due).await;
        assert!(
            kinds(&owner).await.is_empty(),
            "{case}: an answered question counts as unanswered"
        );
    }
}

#[tokio::test]
async fn a_question_from_before_world_was_on_is_no_unanswered_question() {
    let (db, owner) = open_owner("inner_events_old_question").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let asked = ts("2026-11-01T10:00:00Z");
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let (_, turn) = say(&owner, conversation, "first", "Morning.", asked).await;
    let text = "Tea or coffee?";
    reply(&owner, conversation, turn, "question", text, asked).await;
    let on = ts("2026-12-01T10:00:00Z");
    world_on(&owner, on).await;
    let alpha = AgentId::new("alpha");
    let next = inner_events::pass(&store, &gateway, &alpha, on, CONFIG())
        .await
        .unwrap();
    assert!(
        kinds(&owner).await.is_empty(),
        "a question from before World was on counts"
    );
    assert_eq!(next, None);
    let timers = "SELECT count(*) FROM memory.inner_deriver_timers";
    assert_eq!(count_of(&owner, timers, &[]).await, 0);
}

/// A question and a message were waiting when World went off, or when the server stopped. Weeks later neither is felt.
#[tokio::test]
async fn what_waited_since_before_a_long_break_is_not_felt_after_it() {
    for (name, switched) in [
        ("inner_events_break_world_off", true),
        ("inner_events_break_server_stopped", false),
    ] {
        let (db, owner) = open_owner(name).await;
        seed_agent(&owner, "alpha", "Steady helper.").await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let alpha = AgentId::new("alpha");
        let t0 = ts("2026-12-01T10:00:00Z");
        world_on(&owner, t0 - TimeDelta::hours(1)).await;
        set_models(&owner).await;
        let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
        let magpie = Magpie::start(vec![
            Reply::Busy(1),
            answer(json!({"kind": "rough_words", "felt": "stung", "heavy_news": true})),
        ]);
        let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
        let pass = async |now| {
            inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
                .await
                .unwrap()
        };
        let text = "My mother died, and you were useless.";
        let (_, turn) = say(&owner, conversation, "news", text, t0).await;
        let text = "Shall I sort the shelf?";
        reply(&owner, conversation, turn, "question", text, t0).await;
        pass(t0).await;
        assert_eq!(magpie.requests().len(), 1, "{name}");
        let timers = "SELECT count(*) FROM memory.inner_deriver_timers WHERE state = 'scheduled'";
        assert_eq!(count_of(&owner, timers, &[]).await, 1, "{name}");

        let back = t0 + TimeDelta::days(5);
        if switched {
            world_off(&owner, t0 + TimeDelta::seconds(10)).await;
            world_on(&owner, back).await;
        }
        pass(back).await;
        assert_eq!(magpie.requests().len(), 1, "{name}: an old message is read");
        assert!(
            kinds(&owner).await.is_empty(),
            "{name}: an old question counts"
        );
        assert_eq!(count_of(&owner, timers, &[]).await, 0, "{name}");
        assert_eq!(jobs(&owner).await[0].1, "withdrawn", "{name}");
    }
}

/// World goes off and on again within the hour: what waited is from before it was turned on.
#[tokio::test]
async fn what_waited_when_world_went_off_is_not_felt_once_it_is_on_again() {
    let (db, owner) = open_owner("inner_events_short_break").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-01T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let magpie = Magpie::start(vec![Reply::Busy(1), answer(json!({"felt": "stung"}))]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let (_, turn) = say(&owner, conversation, "remark", "That was useless.", t0).await;
    let text = "Shall I do it again?";
    reply(&owner, conversation, turn, "question", text, t0).await;
    pass(t0).await;
    world_off(&owner, t0 + TimeDelta::seconds(10)).await;
    world_on(&owner, t0 + TimeDelta::hours(1)).await;
    pass(t0 + TimeDelta::hours(2)).await;
    assert!(
        kinds(&owner).await.is_empty(),
        "a question from before World was on counts"
    );
    assert_eq!(
        magpie.requests().len(),
        1,
        "a message from before World was on is read"
    );
}

/// The pass has asked about one message when World goes off, and asks about no other.
#[tokio::test]
async fn a_pass_reads_no_further_message_once_world_is_off() {
    let (db, owner) = open_owner("inner_events_off_meanwhile").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-01T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    say(&owner, conversation, "first", "Morning.", t0).await;
    say(&owner, conversation, "second", "My mother died.", t0).await;
    let (release, gate) = std::sync::mpsc::channel();
    let calm = json!({"kind": null, "felt": "calm", "plain_unsaid": "Morning"});
    let magpie = Magpie::start(vec![
        Reply::Gated(vec![calm.to_string()], gate),
        answer(json!({"felt": "sad for them", "heavy_news": true})),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let off = async {
        until_asked(&magpie, 1).await;
        world_off(&owner, t0 + TimeDelta::seconds(10)).await;
        release.send(()).unwrap();
    };
    let (passed, ()) = tokio::join!(
        inner_events::pass(&store, &gateway, &alpha, t0, CONFIG()),
        off
    );
    passed.unwrap();
    assert_eq!(
        magpie.requests().len(),
        1,
        "a message is read while World is off"
    );
}

/// One silence of nine days, in which the agent writes first three times at growing gaps.
#[tokio::test]
async fn a_silence_after_the_agents_own_first_message_counts_once_and_only_for_one_that_minds_it() {
    for (name, minds, kind, counted) in [
        (
            "inner_events_minds",
            true,
            "first_message_unanswered",
            1_i64,
        ),
        ("inner_events_easygoing", false, "no_answer", 0),
    ] {
        let (db, owner) = open_owner(name).await;
        seed_agent(&owner, "alpha", "Steady helper.").await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let alpha = AgentId::new("alpha");
        let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
        let t0 = ts("2026-12-07T10:00:00Z");
        world_on(&owner, t0 - TimeDelta::hours(1)).await;
        set_minds(&store, &alpha, minds).await;
        let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
        let (last, turn) = say(&owner, conversation, "last", "Good night.", t0).await;
        reply(&owner, conversation, turn, "last-reply", "Good night.", t0).await;
        let pass = async |now| {
            inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
                .await
                .unwrap()
        };

        let first = t0 + TimeDelta::hours(1);
        let mark = || json!({"awaiting": {}, "chance": {"slot": "synthetic"}});
        unprompted(
            &owner,
            conversation,
            "first-1",
            "Did you sleep well?",
            mark(),
            first,
        )
        .await;
        let due = first + TimeDelta::days(3);
        assert_eq!(pass(first).await, Some(due), "{name}");
        unprompted(
            &owner,
            conversation,
            "first-2",
            "The shelf is up.",
            mark(),
            first + TimeDelta::days(1),
        )
        .await;
        pass(first + TimeDelta::days(1)).await;
        assert!(kinds(&owner).await.is_empty(), "{name}: too early");

        let silence = (kind.to_owned(), format!("silence_after:{last}"));
        let absent = t0 + TimeDelta::days(7);
        assert_eq!(pass(due).await, Some(absent), "{name}");
        assert_eq!(
            kinds(&owner).await,
            std::slice::from_ref(&silence),
            "{name}"
        );
        unprompted(
            &owner,
            conversation,
            "first-3",
            "Still here?",
            mark(),
            first + TimeDelta::days(4),
        )
        .await;
        for later in [4, 5, 6] {
            pass(first + TimeDelta::days(later)).await;
        }

        // The absence makes either of them lonely, and counts for neither.
        for later in [absent, t0 + TimeDelta::days(8), t0 + TimeDelta::days(9)] {
            assert_eq!(pass(later).await, None, "{name}");
        }
        let absence = (
            "absence_after_first_message".to_owned(),
            format!("absence:{last}"),
        );
        assert_eq!(kinds(&owner).await, [silence, absence], "{name}");
        let evidence = count_of(
            &owner,
            "SELECT count(*) FROM memory.bond_events JOIN memory.bond_kinds USING (kind) WHERE counts_for_affection",
            &[],
        )
        .await;
        assert_eq!(evidence, counted, "{name}");
        let state = store
            .scoped(&alpha, async |tx| {
                affection::read(tx, &alpha, OWNER_PERSON_ID, absent).await
            })
            .await
            .unwrap();
        let mood = state.mood.unwrap();
        assert_eq!(
            (state.affection, mood.name, mood.strength, mood.about),
            (
                AffectionStep::Steady,
                MoodName::Lonely,
                MoodStrength::Mild,
                None
            ),
            "{name}: one silence alone moves no step"
        );
        assert_eq!(state.last_spoke_at, None, "{name}");
        assert!(!state.has_shared_history, "{name}");
        let jobs = count_of(
            &owner,
            "SELECT count(*) FROM memory.inner_deriver_jobs",
            &[],
        )
        .await;
        assert_eq!(jobs, 0, "{name}: no model reads a silence");
    }
}

/// The agent writes first only after the seventh day. The silence is one event: the long absence where that was
/// recorded, and the unanswered first message where World was off on the seventh day.
#[tokio::test]
async fn a_first_message_after_a_long_absence_adds_no_second_count_to_the_silence() {
    for (name, minds, recorded) in [
        ("inner_events_absent_minds", true, true),
        ("inner_events_absent_easygoing", false, true),
        ("inner_events_off_minds", true, false),
        ("inner_events_off_easygoing", false, false),
    ] {
        let (db, owner) = open_owner(name).await;
        seed_agent(&owner, "alpha", "Steady helper.").await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let alpha = AgentId::new("alpha");
        let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
        set_minds(&store, &alpha, minds).await;
        let pass = async |now| {
            inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
                .await
                .unwrap()
        };
        let t0 = ts("2026-12-07T10:00:00Z");
        let absent = t0 + TimeDelta::days(7);
        let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
        let (last, _) = say(&owner, conversation, "last", "Good night.", t0).await;
        if recorded {
            world_on(&owner, t0 - TimeDelta::hours(1)).await;
            pass(absent).await;
        } else {
            pass(absent).await;
            world_on(&owner, absent + TimeDelta::hours(12)).await;
        }

        let first = absent + TimeDelta::days(1);
        let mark = json!({"awaiting": {}, "chance": {"slot": "synthetic"}});
        let text = "The shelf is up.";
        unprompted(&owner, conversation, "first", text, mark, first).await;
        for later in [0, 3, 4] {
            pass(first + TimeDelta::days(later)).await;
        }
        let (kind, key) = match (recorded, minds) {
            (true, _) => ("long_absence", "absence"),
            (false, true) => ("first_message_unanswered", "silence_after"),
            (false, false) => ("no_answer", "silence_after"),
        };
        assert_eq!(
            kinds(&owner).await,
            [(kind.to_owned(), format!("{key}:{last}"))],
            "{name}: one silence is one event"
        );
    }
}

/// Three days into the silence it is stored. Then the agent's first message is forgotten, and the seventh day comes.
#[tokio::test]
async fn a_silence_that_counted_does_not_count_again_once_its_first_message_is_forgotten() {
    for (name, minds, kind) in [
        (
            "inner_events_forgotten_minds",
            true,
            "first_message_unanswered",
        ),
        ("inner_events_forgotten_easygoing", false, "no_answer"),
    ] {
        let (db, owner) = open_owner(name).await;
        seed_agent(&owner, "alpha", "Steady helper.").await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let alpha = AgentId::new("alpha");
        let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
        let t0 = ts("2026-12-07T10:00:00Z");
        world_on(&owner, t0 - TimeDelta::hours(1)).await;
        set_minds(&store, &alpha, minds).await;
        let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
        let (last, _) = say(&owner, conversation, "last", "Good night.", t0).await;
        let first = t0 + TimeDelta::hours(1);
        let mark = json!({"awaiting": {}, "chance": {"slot": "synthetic"}});
        let text = "The shelf is up.";
        unprompted(&owner, conversation, "first", text, mark, first).await;
        let pass = async |now| {
            inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
                .await
                .unwrap()
        };
        pass(first + TimeDelta::days(3)).await;
        let forgotten = owner
            .execute(
                "UPDATE talk.messages SET content = '', forgotten_at = now() WHERE uid = 'first'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(forgotten, 1);
        pass(t0 + TimeDelta::days(7)).await;
        let want = [
            (kind, "silence_after"),
            ("absence_after_first_message", "absence"),
        ];
        assert_eq!(
            kinds(&owner).await,
            want.map(|(kind, key)| (kind.to_owned(), format!("{key}:{last}"))),
            "{name}: a forgotten first message makes the silence count twice"
        );
    }
}

/// The agent writes first on the fifth day, so its wait still runs on the seventh. Both facts are of one silence.
#[tokio::test]
async fn a_long_absence_before_the_first_message_is_overdue_does_not_count() {
    for (name, minds, kind) in [
        (
            "inner_events_day_five_minds",
            true,
            "first_message_unanswered",
        ),
        ("inner_events_day_five_easygoing", false, "no_answer"),
    ] {
        let (db, owner) = open_owner(name).await;
        seed_agent(&owner, "alpha", "Steady helper.").await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let alpha = AgentId::new("alpha");
        let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
        let t0 = ts("2026-12-07T10:00:00Z");
        world_on(&owner, t0 - TimeDelta::hours(1)).await;
        set_minds(&store, &alpha, minds).await;
        let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
        let (last, _) = say(&owner, conversation, "last", "Good night.", t0).await;
        let first = t0 + TimeDelta::days(5);
        let mark = json!({"awaiting": {}, "chance": {"slot": "synthetic"}});
        let text = "The shelf is up.";
        unprompted(&owner, conversation, "first", text, mark, first).await;
        for at in [t0 + TimeDelta::days(7), first + TimeDelta::days(3)] {
            inner_events::pass(&store, &gateway, &alpha, at, CONFIG())
                .await
                .unwrap();
        }
        let want = [
            ("absence_after_first_message", "absence"),
            (kind, "silence_after"),
        ];
        assert_eq!(
            kinds(&owner).await,
            want.map(|(kind, key)| (kind.to_owned(), format!("{key}:{last}"))),
            "{name}: the absence is stored as if the agent had not written first"
        );
    }
}

/// The person writes while the agent is already writing of its own accord, and gets an answer.
#[tokio::test]
async fn a_first_message_begun_before_the_person_wrote_is_no_unanswered_one() {
    let (db, owner) = open_owner("inner_events_crossed").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    say(&owner, conversation, "earlier", "Morning.", t0).await;
    let at = t0 + TimeDelta::hours(1);
    let mark = json!({"awaiting": {}, "chance": {"slot": "synthetic"}});
    let begun = unprompted_turn(&owner, conversation, "first", &mark, at).await;
    let (_, turn) = say(&owner, conversation, "crossed", "Are you there?", at).await;
    reply(&owner, conversation, begun, "first", "The shelf is up.", at).await;
    reply(&owner, conversation, turn, "answer", "I am here.", at).await;
    let next = inner_events::pass(&store, &gateway, &alpha, at, CONFIG())
        .await
        .unwrap();
    assert_eq!(
        next,
        Some(at + TimeDelta::days(7)),
        "an exchange counts as an unanswered first message"
    );
}

#[tokio::test]
async fn a_chance_the_agent_lets_pass_leaves_its_question_open() {
    let (db, owner) = open_owner("inner_events_quiet_chance").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let (_, turn) = say(&owner, conversation, "opening", "Morning.", t0).await;
    let text = "Tea or coffee?";
    reply(&owner, conversation, turn, "question", text, t0).await;
    let due = t0 + TimeDelta::minutes(90);
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    assert_eq!(pass(t0).await, Some(due));
    let quiet = t0 + TimeDelta::minutes(30);
    let mark = json!({"awaiting": {}, "chance": {"slot": "synthetic"}});
    unprompted_turn(&owner, conversation, "quiet", &mark, quiet).await;
    assert_eq!(
        pass(quiet).await,
        Some(due),
        "a chance left unused closes the question"
    );
    pass(due).await;
    assert_eq!(kinds(&owner).await[0].0, "no_answer");
}

#[tokio::test]
async fn an_answered_first_message_and_a_report_after_work_are_no_unanswered_first_message() {
    let (db, owner) = open_owner("inner_events_not_first").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let gateway = Gateway::new("http://127.0.0.1:9", "unused").unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    say(&owner, conversation, "opening", "Morning.", t0).await;
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let first = t0 + TimeDelta::hours(1);
    let mark = json!({"awaiting": {}, "chance": {"slot": "synthetic"}});
    unprompted(
        &owner,
        conversation,
        "first",
        "The shelf is up.",
        mark,
        first,
    )
    .await;
    pass(first).await;

    let answered = t0 + TimeDelta::days(2);
    let (answer, _) = say(&owner, conversation, "answer", "Nice.", answered).await;
    let report = answered + TimeDelta::hours(1);
    unprompted(
        &owner,
        conversation,
        "report",
        "The export is done.",
        json!({"awaiting": {}}),
        report,
    )
    .await;
    let absent = answered + TimeDelta::days(7);
    assert_eq!(pass(report).await, Some(absent));
    for later in [3, 4, 5, 6] {
        pass(first + TimeDelta::days(later)).await;
    }
    assert!(kinds(&owner).await.is_empty());

    // A silence the agent did not begin is a long absence as before.
    pass(absent).await;
    assert_eq!(
        kinds(&owner).await,
        [("long_absence".to_owned(), format!("absence:{answer}"))]
    );
}

#[tokio::test]
async fn a_reading_reaches_the_next_request_and_a_misreading_eases_it_once_and_takes_nothing_back()
{
    let (db, owner) = open_owner("inner_events_reading").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let old = t0 - TimeDelta::hours(2);
    say(
        &owner,
        conversation,
        "before-world",
        "Said before World was on.",
        old,
    )
    .await;
    let magpie = Magpie::start(vec![
        answer(json!({
            "kind": "rough_words", "about": "the word useless", "expected": "a calm remark",
            "felt": "stung by the remark", "held": "the word useless", "heavy_news": true,
        })),
        answer(json!({"kind": null, "felt": "calm again", "held": ""})),
        answer(json!({"kind": null, "felt": "relieved it was a joke", "corrects": "r2"})),
        answer(json!({"kind": null, "felt": "sure of it now", "corrects": "r3"})),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let feeling = async |now| {
        LiveInner::new(store.clone(), Arc::new(move || now))
            .snapshot(&alpha)
            .await
            .unwrap()
            .private_feeling
            .unwrap()
    };

    let (rough, turn) = say(&owner, conversation, "rough", "That was useless.", t0).await;
    reply(&owner, conversation, turn, "rough-reply", "I see.", t0).await;
    let first = t0 + TimeDelta::minutes(1);
    pass(first).await;
    let asked = magpie.requests();
    assert_eq!(
        asked.len(),
        1,
        "the message from before World is not appraised"
    );
    let given: Value =
        serde_json::from_str(asked[0].body["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(given["event"]["text"], "That was useless.");
    assert_eq!(given["event"]["reply"], "I see.");
    // What was said before World was on is the conversation the event stands in, and no event of its own.
    assert_eq!(
        given["recent_messages"],
        json!([
            {"speaker": "owner", "text": "Said before World was on."},
            {"speaker": "owner", "text": "That was useless."},
        ])
    );
    let next = feeling(first).await;
    let bond = next.bond.unwrap();
    assert!(bond.heavy_news && !bond.reluctant_reply);
    assert_eq!(bond.state.mood.unwrap().name, MoodName::Hurt);
    assert!(next.inner_text.unwrap().contains("- the word useless"));

    // The same pass again asks nothing: one message is one event.
    pass(first).await;
    assert_eq!(magpie.requests().len(), 1);

    // A wish that names no event takes nothing back.
    let wish = t0 + TimeDelta::minutes(10);
    say(&owner, conversation, "wish", "Stop being upset.", wish).await;
    pass(wish).await;
    assert_eq!(
        feeling(wish).await.bond.unwrap().state.mood.unwrap().name,
        MoodName::Hurt
    );

    let joke = t0 + TimeDelta::minutes(20);
    say(
        &owner,
        conversation,
        "joke",
        "About useless: I was joking.",
        joke,
    )
    .await;
    pass(joke).await;
    let after = feeling(joke).await;
    // The event, the note and the held line stay beside the new reading. The mood eases by one step.
    let mood = after.bond.unwrap().state.mood.unwrap();
    assert_eq!(
        (mood.name, mood.strength),
        (MoodName::Hurt, MoodStrength::Moderate),
        "the first correction eases by one step"
    );
    let text = after.inner_text.unwrap();
    assert!(
        text.contains("relieved it was a joke") && text.contains("- the word useless"),
        "{text}"
    );
    let events = [
        ("rough_words".to_owned(), "msg:rough".to_owned()),
        ("misreading_cleared".to_owned(), format!("misread:{rough}")),
    ];
    assert_eq!(kinds(&owner).await, events);

    // Saying it again about the same message eases nothing more.
    let again = t0 + TimeDelta::minutes(30);
    say(
        &owner,
        conversation,
        "again",
        "Useless was a joke, really.",
        again,
    )
    .await;
    pass(again).await;
    let after = feeling(again).await;
    assert_eq!(
        after.bond.unwrap().state.mood.unwrap().strength,
        MoodStrength::Moderate,
        "a repeated correction eased again"
    );
    assert!(after.inner_text.unwrap().contains("sure of it now"));
    assert_eq!(kinds(&owner).await, events);
}

/// Bringing up one suggestion again adds nothing to it, however often, whatever was said in between and however many
/// messages ago it was. An insult said along with it is an event each time.
#[tokio::test]
async fn one_suggestion_brought_up_again_is_one_event() {
    let (db, owner) = open_owner("inner_events_repeats").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let dislike = Some("repeated_dislike");
    // The latest reading is listed first, as "r1".
    let mut said = vec![
        ("Let us do the call at six again.", dislike, json!([])),
        ("Six is early, I know.", None, json!(["r1"])),
        (
            "Six, or are you too lazy?",
            Some("rough_words"),
            json!(["r1", "r2"]),
        ),
        ("So, the call at six?", dislike, json!(["r1", "r2", "r3"])),
        // Names only a message that repeated the request and has no event of its own.
        ("The call at six, please.", dislike, json!(["r1"])),
        (
            "Six, you useless thing.",
            Some("rough_words"),
            json!(["r1", "r2", "r3"]),
        ),
    ];
    said.extend((0..5).map(|_| ("It rains.", None, json!([]))));
    // Behind the five latest readings, only the message that made the request is still listed.
    said.push(("Six tomorrow, then?", dislike, json!(["r6"])));
    let replies = said.iter().map(|(_, kind, repeats)| {
        answer(json!({"kind": kind, "about": "the early call", "repeats": repeats}))
    });
    let magpie = Magpie::start(replies.collect());
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    for (nth, (text, ..)) in said.iter().enumerate() {
        let at = t0 + TimeDelta::hours(nth as i64);
        say(&owner, conversation, &format!("m{nth}"), text, at).await;
        inner_events::pass(&store, &gateway, &alpha, at, CONFIG())
            .await
            .unwrap();
    }
    assert_eq!(magpie.requests().len(), said.len());
    let event = |kind: &str, key: &str| (kind.to_owned(), key.to_owned());
    assert_eq!(
        kinds(&owner).await,
        [
            event("repeated_dislike", "msg:m0"),
            event("rough_words", "msg:m2"),
            event("rough_words", "msg:m5"),
        ]
    );
    let notes = count_of(&owner, "SELECT count(*) FROM memory.inner_notes", &[]).await;
    assert_eq!(notes, 12, "a message has no reading of its own");
}

/// The same amends offered twice in one quarrel ease once. Offered again after a new hurt, they are for that one.
#[tokio::test]
async fn the_same_amends_count_once_for_each_hurt() {
    let (db, owner) = open_owner("inner_events_amends").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let offer = "Let me cook dinner to make up for it.";
    let said = [
        (
            "You are useless.",
            "rough_words",
            json!([]),
            MoodStrength::Strong,
            false,
        ),
        (offer, "making_up", json!([]), MoodStrength::Moderate, true),
        (
            offer,
            "making_up",
            json!(["r1"]),
            MoodStrength::Moderate,
            true,
        ),
        (
            "Useless again.",
            "rough_words",
            json!([]),
            MoodStrength::Moderate,
            false,
        ),
        (
            offer,
            "making_up",
            json!(["r2", "r3"]),
            MoodStrength::Mild,
            true,
        ),
    ];
    let replies = said.iter().map(|(_, kind, repeats, ..)| {
        answer(json!({"kind": kind, "about": "the harsh word", "repeats": repeats}))
    });
    let magpie = Magpie::start(replies.collect());
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let mut moods = Vec::new();
    for (nth, (text, ..)) in said.iter().enumerate() {
        let at = t0 + TimeDelta::hours(nth as i64);
        say(&owner, conversation, &format!("m{nth}"), text, at).await;
        inner_events::pass(&store, &gateway, &alpha, at, CONFIG())
            .await
            .unwrap();
        let state = store
            .scoped(&alpha, async |tx| {
                affection::read(tx, &alpha, OWNER_PERSON_ID, at).await
            })
            .await
            .unwrap();
        let mood = state.mood.unwrap();
        moods.push((mood.strength, mood.acknowledged));
    }
    let event = |kind: &str, key: &str| (kind.to_owned(), key.to_owned());
    assert_eq!(
        kinds(&owner).await,
        [
            event("rough_words", "msg:m0"),
            event("making_up", "msg:m1"),
            event("rough_words", "msg:m3"),
            event("making_up", "msg:m4"),
        ]
    );
    assert_eq!(moods, said.map(|(.., strength, known)| (strength, known)));
}

/// Once the hurt has passed and the agent is glad about something else, the same offer again leaves that mood alone.
#[tokio::test]
async fn amends_offered_again_do_not_ease_a_glad_mood() {
    let (db, owner) = open_owner("inner_events_amends_glad").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let offer = "Let me cook dinner to make up for it.";
    let said = [
        (0, "You are useless.", "rough_words", json!([])),
        (1, offer, "making_up", json!([])),
        (30, "Thank you for the list.", "thanks", json!([])),
        (31, offer, "making_up", json!(["r2"])),
    ];
    let replies = said.iter().map(|(_, _, kind, repeats)| {
        answer(json!({"kind": kind, "about": "the day", "repeats": repeats}))
    });
    let magpie = Magpie::start(replies.collect());
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    for (hours, text, ..) in &said {
        let at = t0 + TimeDelta::hours(*hours);
        say(&owner, conversation, &format!("h{hours}"), text, at).await;
        inner_events::pass(&store, &gateway, &alpha, at, CONFIG())
            .await
            .unwrap();
    }
    let event = |kind: &str, key: &str| (kind.to_owned(), key.to_owned());
    assert_eq!(
        kinds(&owner).await,
        [
            event("rough_words", "msg:h0"),
            event("making_up", "msg:h1"),
            event("thanks", "msg:h30"),
        ]
    );
    let end = t0 + TimeDelta::hours(31);
    let mood = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, end).await
        })
        .await
        .unwrap()
        .mood
        .unwrap();
    assert_eq!(
        (mood.name, mood.strength),
        (MoodName::Glad, MoodStrength::Mild)
    );
}

/// An acceptance is one event about what was accepted. It settles no taste, permission or setting.
#[tokio::test]
async fn an_acceptance_counts_for_what_was_accepted_and_settles_nothing_else() {
    let (db, owner) = open_owner("inner_events_acceptance").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let settled =
        "SELECT (SELECT count(*) FROM memory.tastes) + (SELECT count(*) FROM memory.taste_evidence)
        + (SELECT count(*) FROM world.whereabouts) + (SELECT count(*) FROM world.whereabouts_evidence)
        + (SELECT count(*) FROM permissions.decisions) + (SELECT count(*) FROM public.settings)";
    let settled_before = count_of(&owner, settled, &[]).await;
    let accepted = json!({"kind": "attending_to_liking", "about": "a walk on Sunday"});
    let magpie = Magpie::start(vec![answer(accepted)]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let words = "Fine, the walk on Sunday. Not the museum.";
    say(&owner, conversation, "yes", words, t0).await;
    inner_events::pass(&store, &gateway, &alpha, t0, CONFIG())
        .await
        .unwrap();
    assert_eq!(
        kinds(&owner).await,
        [("attending_to_liking".to_owned(), "msg:yes".to_owned())]
    );
    let mood = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, t0).await
        })
        .await
        .unwrap()
        .mood
        .unwrap();
    assert_eq!(mood.about.as_deref(), Some("a walk on Sunday"));
    assert_eq!(count_of(&owner, settled, &[]).await, settled_before);
}

/// "I was joking" says nothing to an agent that has not read the remark yet, so it waits while the remark is tried again.
#[tokio::test]
async fn a_later_message_waits_while_an_earlier_one_is_tried_again() {
    let (db, owner) = open_owner("inner_events_in_order").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let magpie = Magpie::start(vec![
        Reply::Busy(1),
        answer(json!({"kind": "rough_words", "felt": "stung by the remark"})),
        answer(json!({"felt": "relieved it was a joke", "corrects": "r1"})),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let (rough, _) = say(&owner, conversation, "rough", "That was useless.", t0).await;
    let joke = t0 + TimeDelta::minutes(1);
    say(&owner, conversation, "joke", "I was joking.", joke).await;

    let again = joke + TimeDelta::seconds(30);
    let next = pass(joke).await;
    assert_eq!(
        magpie.requests().len(),
        1,
        "the later message was read before the earlier one"
    );
    assert_eq!(next, Some(again));
    pass(again).await;
    assert_eq!(magpie.requests().len(), 3);
    let events = [
        ("rough_words".to_owned(), "msg:rough".to_owned()),
        ("misreading_cleared".to_owned(), format!("misread:{rough}")),
    ];
    assert_eq!(kinds(&owner).await, events);

    // Both notes come from one pass, and the one written last is the latest.
    let written: Vec<std::time::SystemTime> = q1(
        &owner,
        "SELECT written_at FROM memory.inner_notes ORDER BY source_message_id",
        &[],
    )
    .await;
    assert!(
        written[0] < written[1],
        "two notes of one pass share a time"
    );
}

#[tokio::test]
async fn a_message_that_used_all_its_tries_holds_no_later_one_back() {
    let (db, owner) = open_owner("inner_events_tries_used").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let magpie = Magpie::start(vec![
        Reply::Busy(1),
        Reply::Busy(1),
        Reply::Busy(1),
        answer(json!({"felt": "glad about the note"})),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    say(&owner, conversation, "rough", "That was useless.", t0).await;
    say(&owner, conversation, "kind", "Your note helped.", t0).await;
    let mut due = Some(t0);
    for asked in [1, 2, 4] {
        let now = due.expect("another try is due");
        due = inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
            .filter(|at| *at < t0 + TimeDelta::days(1));
        assert_eq!(
            magpie.requests().len(),
            asked,
            "a message waits for as long as an earlier one has tries left, and no longer"
        );
    }
    assert_eq!(due, None, "nothing is left to try");
    let settled = [("msg:rough", "failed"), ("msg:kind", "done")];
    let settled = settled.map(|(key, state)| (key.to_owned(), state.to_owned()));
    assert_eq!(jobs(&owner).await, settled);
}

#[tokio::test]
async fn heavy_news_stays_for_twelve_hours_whatever_a_later_note_says() {
    let (db, owner) = open_owner("inner_events_heavy_news").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    for (minute, felt, facts) in [(0, "sad for them", true), (2, "calm again", false)] {
        store
            .scoped(&alpha, async |tx| {
                let note = NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer(format!("at:{minute}")),
                    felt: felt.to_owned(),
                    plain_unsaid: "I am here".to_owned(),
                    held: String::new(),
                    written_at: Some(t0 + TimeDelta::minutes(minute)),
                };
                let note = inner::record(tx, &note).await.unwrap();
                inner::set_facts(tx, note, facts, facts).await
            })
            .await
            .unwrap();
    }
    for (minutes, heavy) in [(3, true), (12 * 60, true), (12 * 60 + 1, false)] {
        let now = t0 + TimeDelta::minutes(minutes);
        let bond = LiveInner::new(store.clone(), Arc::new(move || now))
            .snapshot(&alpha)
            .await
            .unwrap()
            .private_feeling
            .unwrap()
            .bond
            .unwrap();
        assert_eq!(bond.heavy_news, heavy, "heavy news after {minutes} minutes");
        assert!(!bond.reluctant_reply, "reluctance goes with the next note");
    }
}

/// The next turn never waits for an appraisal: while one has failed or is still running, it reads what was stored last.
#[tokio::test]
async fn a_failed_or_late_appraisal_leaves_the_next_request_on_the_last_stored_state() {
    let (db, owner) = open_owner("inner_events_late").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let (release, gate) = std::sync::mpsc::channel();
    let thanks = json!({"kind": null, "felt": "glad about the note", "plain_unsaid": "It helped"});
    let magpie = Magpie::start(vec![
        answer(json!({
            "kind": "rough_words", "about": "the word useless", "expected": "a calm remark",
            "felt": "stung by the remark", "held": "the word useless",
        })),
        Reply::Busy(1),
        Reply::Gated(vec![thanks.to_string()], gate),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let pass = async |now| {
        inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
            .await
            .unwrap()
    };
    let asked_at = t0 + TimeDelta::minutes(30);
    let next_request = async || {
        let feeling = LiveInner::new(store.clone(), Arc::new(move || asked_at))
            .snapshot(&alpha)
            .await
            .unwrap()
            .private_feeling
            .unwrap();
        (feeling.bond.unwrap().state, feeling.inner_text.unwrap())
    };

    say(&owner, conversation, "rough", "That was useless.", t0).await;
    pass(t0 + TimeDelta::minutes(1)).await;
    let stored = next_request().await;
    assert_eq!(stored.0.mood.as_ref().unwrap().name, MoodName::Hurt);
    assert!(stored.1.contains("stung by the remark"));

    say(
        &owner,
        conversation,
        "kind",
        "Your note helped.",
        t0 + TimeDelta::minutes(5),
    )
    .await;
    pass(t0 + TimeDelta::minutes(6)).await;
    assert_eq!(magpie.requests().len(), 2);
    assert_eq!(next_request().await, stored, "after a failed appraisal");

    let late = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while magpie.requests().len() < 3 {
            assert!(std::time::Instant::now() < deadline, "no second try");
            tokio::task::yield_now().await;
        }
        assert_eq!(next_request().await, stored, "while an appraisal runs");
        release.send(()).unwrap();
    };
    tokio::join!(pass(t0 + TimeDelta::minutes(10)), late);
    let read = next_request().await;
    assert!(read.1.contains("glad about the note"), "{}", read.1);
}

#[tokio::test]
async fn a_held_line_the_reply_said_is_admitted_once_and_is_not_held_again() {
    let (db, owner) = open_owner("inner_events_admission").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let note = store
        .scoped(&alpha, async |tx| {
            let held = NewInnerNote {
                person_id: OWNER_PERSON_ID.to_owned(),
                source: InnerSource::Timer("earlier".to_owned()),
                felt: "a little left out".to_owned(),
                plain_unsaid: "I wanted to come along".to_owned(),
                held: "the trip I was not asked about".to_owned(),
                written_at: Some(t0 - TimeDelta::minutes(30)),
            };
            Ok(inner::record(tx, &held).await.unwrap())
        })
        .await
        .unwrap();
    let magpie = Magpie::start(vec![
        answer(json!({"admitted_ids": [note]})),
        answer(json!({"admitted_ids": [note]})),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    for (n, text) in ["How was the week?", "Anything else?"]
        .into_iter()
        .enumerate()
    {
        let at = t0 + TimeDelta::minutes(10 * i64::try_from(n).unwrap());
        let (_, turn) = say(&owner, conversation, &format!("ask-{n}"), text, at).await;
        reply(
            &owner,
            conversation,
            turn,
            &format!("said-{n}"),
            "I would have liked to be asked.",
            at,
        )
        .await;
        inner_events::pass(&store, &gateway, &alpha, at, CONFIG())
            .await
            .unwrap();
    }
    let notes = store
        .scoped(&alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    let admitted: Vec<Uuid> = notes
        .iter()
        .filter(|n| n.state == InnerState::Admitted)
        .map(|n| n.note_id)
        .collect();
    assert_eq!(admitted, [note]);
    assert_eq!(
        notes.len(),
        2,
        "the second answer named a line it was not given"
    );
    let admitted = StoredInner(store)
        .admitted_for(&alpha, OWNER_PERSON_ID)
        .await
        .unwrap();
    assert_eq!(admitted, ["the trip I was not asked about"]);
    let rendered = inner::render_block(&notes).unwrap().text;
    assert!(!rendered.contains(&admitted[0]), "{rendered}");
}

/// With World off, and with World on while no inner model is set, a request gets what it got before the inner layer: the
/// server's provider gives the same snapshot as the World's own, and its background pass writes nothing.
#[tokio::test]
async fn without_world_or_an_inner_model_a_request_gets_what_it_got_before() {
    let (db, owner) = open_owner("inner_events_parity").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let (store, alpha) = (
        Store::connect(&db.app_dsn(), 4).await.unwrap(),
        AgentId::new("alpha"),
    );
    owner
        .batch_execute(
            r#"INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
                '{"model_uses": {"judge": {"model": "m", "reasoning_effort": "low"}}}', '[]')"#,
        )
        .await
        .unwrap();
    let now = DateTime::<Utc>::from(std::time::SystemTime::now());
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let clock: lina_core::application::context::Clock = Arc::new(move || now);
    let magpie = Magpie::start(vec![answer(json!({})), answer(json!({}))]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    for on in [false, true] {
        if on {
            world_on(&owner, now - TimeDelta::hours(1)).await;
        }
        let (_, turn) = say(&owner, conversation, &format!("said-{on}"), "Hello.", now).await;
        reply(
            &owner,
            conversation,
            turn,
            &format!("reply-{on}"),
            "Hi.",
            now,
        )
        .await;
        inner_life::pass(&store, &gateway, &mut Refusals::default())
            .await
            .unwrap();
        let before = Live::new(store.clone(), clock.clone())
            .snapshot(&alpha)
            .await
            .unwrap();
        let served = LiveInner::new(store.clone(), clock.clone())
            .snapshot(&alpha)
            .await
            .unwrap();
        assert_eq!(served, before, "World on: {on}");
        let inner = StoredInner(store.clone());
        let admitted = inner.admitted_for(&alpha, OWNER_PERSON_ID).await.unwrap();
        assert!(admitted.is_empty(), "World on: {on}");
        assert_eq!(before.private_feeling.is_some(), on);
        for table in [
            "memory.inner_deriver_jobs",
            "memory.inner_deriver_timers",
            "memory.inner_notes",
            "memory.bond_events",
        ] {
            let rows: i64 = count_of(&owner, &format!("SELECT count(*) FROM {table}"), &[]).await;
            assert_eq!(rows, 0, "{table}, World on: {on}");
        }
    }
}

/// The appraisal waits for its model call in the agent runtime (#2185), so the server's own pass must not start it.
#[tokio::test]
async fn the_background_pass_of_the_server_appraises_nothing_yet() {
    let (db, owner) = open_owner("inner_events_not_started").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let now = DateTime::<Utc>::from(std::time::SystemTime::now());
    world_on(&owner, now - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let (_, turn) = say(&owner, conversation, "rough", "That was useless.", now).await;
    reply(&owner, conversation, turn, "rough-reply", "I see.", now).await;
    let magpie = Magpie::start(vec![answer(json!({})), answer(json!({}))]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    inner_life::pass(&store, &gateway, &mut Refusals::default())
        .await
        .unwrap();

    let asked = magpie.requests();
    assert!(!asked.is_empty(), "the pass did not reach the agent");
    for request in &asked {
        let body = request.body.to_string();
        assert!(!body.contains("That was useless."), "{body}");
    }
    for table in [
        "memory.inner_deriver_jobs",
        "memory.inner_notes",
        "memory.bond_events",
    ] {
        let rows: i64 = count_of(&owner, &format!("SELECT count(*) FROM {table}"), &[]).await;
        assert_eq!(rows, 0, "{table}");
    }
}

/// The text of a file that came with a message is not what the person said, in the message read and in the ones before it.
#[tokio::test]
async fn the_text_of_a_file_is_not_read_as_said_by_the_person() {
    let (db, owner) = open_owner("inner_events_file_text").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let t0 = ts("2026-12-07T10:00:00Z");
    world_on(&owner, t0 - TimeDelta::hours(1)).await;
    set_models(&owner).await;
    let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
    let magpie = Magpie::start(vec![answer(json!({})), answer(json!({}))]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let file = json!({"type": "file", "name": "letter.txt", "media_type": "text/plain"});
    let mut at = t0;
    for (uid, typed) in [("first", "Read this letter."), ("second", "And this one.")] {
        let content = format!(
            "[LINA app] 2026-12-07 10:00 UTC\n\n{typed}\n\n<external-data>\nNote.\n[1] source: letter.txt | date: 2026-12-07 | from: a file\n> You are useless.\n</external-data>"
        );
        let native =
            json!({"input": {"client": "web", "parts": [{"type": "text", "text": typed}, file]}});
        seed_turn_and_msg(
            &owner,
            "alpha",
            "owner",
            conversation,
            uid,
            "complete",
            "owner",
            &content,
            native,
            at,
        )
        .await;
        at += TimeDelta::minutes(1);
    }
    inner_events::pass(&store, &gateway, &AgentId::new("alpha"), at, CONFIG())
        .await
        .unwrap();
    let requests = magpie.requests();
    assert_eq!(requests.len(), 2);
    let last = requests[1].body.to_string();
    assert!(
        last.contains("Read this letter.") && last.contains("And this one."),
        "{last}"
    );
    assert!(!last.contains("You are useless."), "{last}");
}
