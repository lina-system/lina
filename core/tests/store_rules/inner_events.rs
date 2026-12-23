//! What the store records becomes what an agent feels (lina#568): facts and time without a model, readings with one.

use chrono::{DateTime, TimeDelta, Utc};
use lina_core::application::inner_deriver::AppraisalConfig;
use lina_core::application::inner_events;
use lina_core::application::inner_layer::{LiveInner, StoredInner};
use lina_core::application::inner_life::{self, Refusals};
use lina_core::memory::inner::{self, InnerSource, InnerState, NewInnerNote, OWNER_PERSON_ID};
use lina_core::model::Magpie as Gateway;
use lina_core::store::{AgentId, Store};
use lina_core::talk::bond_guard::InnerStateReader as _;
use lina_core::world::bonds::{
    self, AffectionStep, DisplayReveal, DisplayRule, DisplayRuleSource, MoodName, MoodStrength,
};
use lina_core::world::context::Provider as _;
use lina_mock_magpie::{Magpie, Reply};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_postgres::Client;
use uuid::Uuid;

use super::inner_deriver::{seed_agent, seed_conv, seed_turn_and_msg, ts};
use crate::*;

const CONFIG: fn() -> AppraisalConfig = AppraisalConfig::default;

async fn world_on(owner: &Client, since: DateTime<Utc>) {
    let since: std::time::SystemTime = since.into();
    owner
        .execute("SELECT world.set_enabled(true, $1)", &[&since])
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

/// A turn that no message of the person opened: its opening message carries `mark`, and the agent wrote `text`.
async fn unprompted(
    owner: &Client,
    conversation: Uuid,
    uid: &str,
    text: &str,
    mark: Value,
    at: DateTime<Utc>,
) {
    let (_, _, turn) = seed_turn_and_msg(
        owner,
        "alpha",
        "owner",
        conversation,
        uid,
        "complete",
        "agent",
        text,
        json!({}),
        at,
    )
    .await;
    let sent: std::time::SystemTime = at.into();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', 'alpha', 'owner', $2, $2, $3, 'user', 'gateway', 'agent', '', 'x', $4, $5)",
            &[&format!("{uid}-open"), &conversation.to_string(), &turn, &sent, &mark],
        )
        .await
        .unwrap();
}

async fn kinds(owner: &Client) -> Vec<(String, String)> {
    q2(
        owner,
        "SELECT kind, episode_key FROM world.bond_events WHERE state = 'active' ORDER BY occurred_at, kind",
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
    let goal_talk = seed_conv(&owner, "alpha", "owner", "goal").await;
    let goal = Uuid::new_v4();
    let ended: std::time::SystemTime = t0.into();
    owner
        .execute(
            "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction, state, state_why, state_at)
             VALUES ($1, 'alpha', $2, 'Sort the shelf', 'Sort it.', 'done', 'agent', $3)",
            &[&goal, &goal_talk, &ended],
        )
        .await
        .unwrap();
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
            bonds::read(tx, &alpha, OWNER_PERSON_ID, absent).await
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
    let ended: std::time::SystemTime = t0.into();
    for (title, state) in [("Sort the shelf", "done"), ("Paint the door", "stopped")] {
        let talk = seed_conv(&owner, "alpha", "owner", "goal").await;
        owner
            .execute(
                "INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction, state, state_why, state_at)
                 VALUES ($1, 'alpha', $2, $3, 'Do it.', $4, 'agent', $5)",
                &[&Uuid::new_v4(), &talk, &title, &state, &ended],
            )
            .await
            .unwrap();
    }
    let calm = || answer(json!({"kind": null, "felt": "calm", "plain_unsaid": "It is over"}));
    let magpie = Magpie::start(vec![calm(), calm()]);
    let gateway = Gateway::new(&magpie.base_url(), "synthetic").unwrap();
    let now = t0 + TimeDelta::minutes(1);
    inner_events::pass(&store, &gateway, &AgentId::new("alpha"), now, CONFIG())
        .await
        .unwrap();

    let asked = magpie.requests();
    assert_eq!(asked.len(), 2);
    for told in [
        "A goal ended, completed: Sort the shelf",
        "A goal ended, stopped before it was completed: Paint the door",
    ] {
        let with = asked.iter().filter(|r| r.body.to_string().contains(told));
        assert_eq!(with.count(), 1, "{told}");
    }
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
        let rule = DisplayRule {
            pace: None,
            reveal: DisplayReveal::Some,
            covers: Vec::new(),
            slip_sentence: None,
            source: DisplayRuleSource::Persona,
        };
        store
            .scoped(&alpha, async |tx| {
                bonds::set_reading(tx, &"0".repeat(64), &rule, None, minds).await
            })
            .await
            .unwrap();
        let conversation = seed_conv(&owner, "alpha", "owner", "app").await;
        let (last, turn) = say(&owner, conversation, "last", "Good night.", t0).await;
        reply(&owner, conversation, turn, "last-reply", "Good night.", t0).await;
        let pass = async |now| {
            inner_events::pass(&store, &gateway, &alpha, now, CONFIG())
                .await
                .unwrap()
        };

        let first = t0 + TimeDelta::hours(1);
        let mark = || json!({"spoke_first": {}});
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
            "SELECT count(*) FROM world.bond_events JOIN world.bond_kinds USING (kind) WHERE counts_for_affection",
            &[],
        )
        .await;
        assert_eq!(evidence, counted, "{name}");
        let state = store
            .scoped(&alpha, async |tx| {
                bonds::read(tx, &alpha, OWNER_PERSON_ID, absent).await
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
    let mark = json!({"spoke_first": {}});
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
        (MoodName::Hurt, MoodStrength::Moderate)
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
        MoodStrength::Moderate
    );
    assert!(after.inner_text.unwrap().contains("sure of it now"));
    assert_eq!(kinds(&owner).await, events);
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
        "world.bond_events",
    ] {
        let rows: i64 = count_of(&owner, &format!("SELECT count(*) FROM {table}"), &[]).await;
        assert_eq!(rows, 0, "{table}");
    }
}
