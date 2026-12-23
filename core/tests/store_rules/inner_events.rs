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
use lina_core::world::bonds::{self, MoodName, MoodStrength};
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

#[tokio::test]
async fn a_reading_reaches_the_next_request_and_a_correction_lets_its_note_go_and_keeps_the_event()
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

    let (_, turn) = say(&owner, conversation, "rough", "That was useless.", t0).await;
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
    // The event stays beside the new reading, so the mood it started is still held.
    assert_eq!(after.bond.unwrap().state.mood.unwrap().name, MoodName::Hurt);
    let text = after.inner_text.unwrap();
    assert!(
        text.contains("relieved it was a joke") && !text.contains("useless"),
        "{text}"
    );
    assert!(kinds(&owner).await.is_empty());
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
    let now = Utc::now();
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
