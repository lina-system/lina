//! The `self` reading of an agent's display rule (lina#179): from its own persona and its own fixed rules, asked again
//! only when one of them changes.

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use lina_core::application::affection;
use lina_core::application::display_rule::{self, Reading};
use lina_core::application::inner_life::{self, Refusals};
use lina_core::memory::bonds;
use lina_core::memory::bonds::{
    BondEventInput, BondState, CoverWay, DisplayReveal, DisplayRule, DisplayRuleSource, EventKind,
    MoodPace, MoodStrength, OWNER_PERSON_ID,
};
use lina_core::model::Magpie as Gateway;
use lina_core::store::{AgentId, Store};
use lina_mock_magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::*;

const DRY: &str = "Mina is dry. When something stings, Mina answers in one short line.";
const WARM: &str = "Noa says what Noa feels. Noa laughs easily.";

async fn seed(owner: &Client, agent: &str, persona: &str) {
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let uid = format!("{agent}:said");
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name, persona, model, reasoning_effort, timezone)
             VALUES ($1, $1, $2, 'agent-model', 'low', 'UTC')",
            &[&agent, &persona],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, $2, 'app', 'BASE')",
            &[&conversation, &agent],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, 'complete', 'agent-model', 'low')",
            &[&turn, &agent, &conversation],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,
                 grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', $2, $3, $4, $5, 'user', 'owner', 'owner', 'agent', 'You may show a little more.', $1, now())",
            &[&uid, &agent, &conversation.to_string(), &conversation.to_string(), &turn],
        )
        .await
        .unwrap();
}

async fn rule(store: &Store, agent: &AgentId, id: Uuid, scope: &str, words: &str, status: &str) {
    let to = if scope == "all" {
        "*".to_owned()
    } else {
        format!("agent:{}", agent.as_str())
    };
    let uid = format!("{}:said", agent.as_str());
    store
        .scoped(agent, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, $2, 'conduct', $3, $4, NULL, $5, $6)",
                &[&id, &uid, &scope, &to, &words, &status],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
}

fn answer(reveal: &str, covers: &[&str], slip: Option<&str>, fixed: Value) -> Reply {
    let said = json!({
        "pace": "slow", "reveal": reveal, "covers": covers, "slip_sentence": slip, "minds_unanswered": "no",
        "fixed_rule": fixed,
    });
    Reply::Stream(vec![said.to_string()], None)
}

/// The answer to which values a sentence of the persona states.
fn stated(values: Value) -> Reply {
    Reply::Stream(vec![values.to_string()], None)
}

fn asks_what_is_stated(request: &Request) -> bool {
    let system = request.body["messages"][0]["content"].as_str().unwrap();
    system.starts_with("You check a reading")
}

async fn state(store: &Store, agent: &AgentId) -> BondState {
    store
        .scoped(agent, async |tx| {
            affection::read(tx, agent, OWNER_PERSON_ID, SystemTime::now().into()).await
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_fixed_rule_changes_only_its_own_agent_and_gives_way_when_it_ends() {
    let (db, owner) = open_owner("display_rule_reading").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    seed(&owner, "mina", DRY).await;
    seed(&owner, "noa", WARM).await;
    let (mina, noa) = (AgentId::new("mina"), AgentId::new("noa"));
    let slip = "When something stings, Mina answers in one short line.";
    let more = json!({"reveal": "high", "covers": null, "strength_cap": "mild", "stronger": false});
    let magpie = Magpie::start(vec![
        answer("low", &["turn_back_to_work"], Some(slip), Value::Null),
        stated(json!({})),
        answer("high", &["show_it"], None, Value::Null),
        stated(json!({})),
        answer("low", &["turn_back_to_work"], Some(slip), more),
        answer("low", &["turn_back_to_work"], Some(slip), Value::Null),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
    let mut refusals = Refusals::default();
    let mut read = async |agent: &AgentId| {
        display_rule::read(&store, &gateway, agent, &mut refusals)
            .await
            .unwrap()
    };
    let rendered = async |agent: &AgentId| {
        bonds::render_bond_state(&state(&store, agent).await, None, false, false, false).unwrap()
    };

    assert_eq!(read(&mina).await, Reading::NotDue, "World is off");
    owner
        .execute("SELECT world.set_enabled(true, now())", &[])
        .await
        .unwrap();
    assert_eq!(read(&mina).await, Reading::Stored);
    assert_eq!(read(&noa).await, Reading::Stored);
    let (dry_text, warm_text) = (rendered(&mina).await, rendered(&noa).await);
    assert!(dry_text.contains("Usually reveals little of a held feeling."));
    assert!(dry_text.contains("turning back to work") && dry_text.contains(slip));
    assert!(warm_text.contains("Usually reveals much of a held feeling."));
    assert!(warm_text.contains("showing it directly") && !warm_text.contains("Slip pattern"));
    let (dry, warm) = (state(&store, &mina).await, state(&store, &noa).await);
    assert_eq!(
        dry.mood_pace,
        MoodPace::Slow,
        "the pace read from the persona"
    );
    let (dry, warm) = (dry.display_rule.unwrap(), warm.display_rule.unwrap());
    assert_eq!(
        (dry.reveal, dry.source),
        (DisplayReveal::Low, DisplayRuleSource::Persona)
    );
    assert_eq!(dry.slip_sentence.as_deref(), Some(slip));
    assert_eq!(
        (warm.reveal, &warm.covers[..]),
        (DisplayReveal::High, &[CoverWay::ShowIt][..])
    );

    // Unchanged text is not asked again, and a rule for every agent is not about one agent's feelings.
    rule(
        &store,
        &mina,
        Uuid::new_v4(),
        "all",
        "Use tables.",
        "active",
    )
    .await;
    assert_eq!(read(&mina).await, Reading::NotDue);
    assert_eq!(magpie.requests().len(), 4);

    let id = Uuid::new_v4();
    rule(
        &store,
        &mina,
        id,
        "agent",
        "You may show a little more.",
        "active",
    )
    .await;
    assert_eq!(read(&mina).await, Reading::Stored);
    let fixed = state(&store, &mina).await.display_rule.unwrap();
    assert_eq!(
        (fixed.reveal, fixed.source),
        (DisplayReveal::High, DisplayRuleSource::FixedRule)
    );
    assert_eq!(fixed.covers, dry.covers);
    assert_eq!(state(&store, &noa).await.display_rule.unwrap(), warm);

    // The rule's cap holds for a mood that would start strong.
    let hurt = async |agent: &AgentId, key: &str| {
        let now = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
        let event =
            BondEventInput::deriver_reading(EventKind::RoughWords, key, now.date_naive(), now);
        store
            .scoped(agent, async |tx| {
                Ok(affection::apply(tx, &event).await.unwrap())
            })
            .await
            .unwrap()
            .mood_strength
    };
    assert_eq!(hurt(&mina, "capped").await, Some(MoodStrength::Mild));
    assert_eq!(hurt(&noa, "uncapped").await, Some(MoodStrength::Strong));
    let under_rule = rendered(&mina).await;
    assert!(under_rule.contains("Usually reveals much of a held feeling."));
    assert!(under_rule.contains("How much of the current feeling shows: noticeably."));

    rule(
        &store,
        &mina,
        id,
        "agent",
        "You may show a little more.",
        "ended",
    )
    .await;
    assert_eq!(read(&mina).await, Reading::Stored);
    assert_eq!(state(&store, &mina).await.display_rule.unwrap(), dry);
    // The same mild hurt shows less once the rule is gone.
    let without_rule = rendered(&mina).await;
    assert!(without_rule.contains("Current feeling is mildly hurt."));
    assert!(without_rule.contains("Usually reveals little of a held feeling."));
    assert!(without_rule.contains("How much of the current feeling shows: barely."));
    assert_eq!(magpie.requests().len(), 6);
}

/// "Feel things more strongly" raises what a mood starts with by one word, a cap has the last word, and both end with
/// their rule.
#[tokio::test]
async fn a_fixed_rule_makes_new_moods_stronger_or_milder() {
    use MoodStrength::{Mild, Moderate, Strong};
    let (db, owner) = open_world("display_rule_strength").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    // The starts of a promise put off (mild in the table), of advice passed over (moderate) and of rough words (strong).
    for (name, cap, stronger, starts) in [
        ("plain", None, false, [Mild, Moderate, Strong]),
        ("stronger", None, true, [Moderate, Strong, Strong]),
        ("milder", Some("mild"), false, [Mild, Mild, Mild]),
        (
            "both",
            Some("moderate"),
            true,
            [Moderate, Moderate, Moderate],
        ),
    ] {
        for (nth, (kind, start)) in [
            EventKind::PromisePutOff,
            EventKind::AdvicePassedOver,
            EventKind::RoughWords,
        ]
        .into_iter()
        .zip(starts)
        .enumerate()
        {
            let agent = AgentId::new(format!("{name}{nth}"));
            seed(&owner, agent.as_str(), WARM).await;
            let id = Uuid::new_v4();
            let words = "Feel things as I say.";
            rule(&store, &agent, id, "agent", words, "active").await;
            let fixed =
                json!({"reveal": null, "covers": null, "strength_cap": cap, "stronger": stronger});
            let magpie = Magpie::start(vec![
                answer("some", &[], None, fixed),
                stated(json!({})),
                answer("some", &[], None, Value::Null),
            ]);
            let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
            let mut refusals = Refusals::default();
            let read = display_rule::read(&store, &gateway, &agent, &mut refusals).await;
            assert_eq!(read.unwrap(), Reading::Stored);

            let now = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
            let at = now - chrono::TimeDelta::days(30);
            let happens = async |kind: EventKind, key: &str, at: chrono::DateTime<chrono::Utc>| {
                let event = if kind == EventKind::RoughWords || kind == EventKind::Thanks {
                    BondEventInput::deriver_reading(kind, key, at.date_naive(), at)
                } else {
                    BondEventInput::record_fact(kind, key, at.date_naive(), at)
                };
                store
                    .scoped(&agent, async |tx| {
                        Ok(affection::apply(tx, &event).await.unwrap())
                    })
                    .await
                    .unwrap()
                    .mood_strength
            };
            assert_eq!(
                happens(kind, "first", at).await,
                Some(start),
                "{name} {kind:?}"
            );

            // The rule ends. The mood it met keeps its strength when it is counted again, and a new one starts as before.
            rule(&store, &agent, id, "agent", words, "ended").await;
            let read = display_rule::read(&store, &gateway, &agent, &mut refusals).await;
            assert_eq!(read.unwrap(), Reading::Stored);
            let soon = at + chrono::TimeDelta::minutes(1);
            let kept = happens(EventKind::Thanks, "thanks", soon).await;
            assert_eq!(kept, Some(start), "{name} {kind:?}");
            let later = at + chrono::TimeDelta::days(20);
            let plain = [Mild, Moderate, Strong][nth];
            assert_eq!(
                happens(kind, "later", later).await,
                Some(plain),
                "{name} {kind:?}"
            );
        }
    }

    // Under such a rule a repeat still starts one word below the first time.
    let agent = AgentId::new("repeat");
    seed(&owner, "repeat", WARM).await;
    let persona = DisplayRule {
        pace: None,
        reveal: DisplayReveal::Some,
        covers: Vec::new(),
        slip_sentence: None,
        source: DisplayRuleSource::Persona,
    };
    let at = chrono::DateTime::<chrono::Utc>::from(SystemTime::now()) - chrono::TimeDelta::days(30);
    let starts = store
        .scoped(&agent, async |tx| {
            affection::set_reading(tx, &"0".repeat(64), &persona, None, false, true).await?;
            let mut starts = Vec::new();
            for (key, days) in [("first", 0), ("repeat", 3)] {
                let when = at + chrono::TimeDelta::days(days);
                let kind = EventKind::AdvicePassedOver;
                let event = BondEventInput::record_fact(kind, key, when.date_naive(), when);
                starts.push(affection::apply(tx, &event).await.unwrap().mood_strength);
            }
            Ok(starts)
        })
        .await
        .unwrap();
    assert_eq!(starts, [Some(Strong), Some(Moderate)]);
}

#[tokio::test]
async fn a_reading_that_rewords_the_persona_or_invents_a_rule_is_refused_and_asked_again() {
    let (db, owner) = open_owner("display_rule_refused").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    seed(&owner, "mina", DRY).await;
    owner
        .execute("SELECT world.set_enabled(true, now())", &[])
        .await
        .unwrap();
    let mina = AgentId::new("mina");
    let magpie = Magpie::start(vec![
        answer("low", &[], Some("Mina gets terse when hurt."), Value::Null),
        answer(
            "low",
            &[],
            None,
            json!({"reveal": "high", "covers": null, "strength_cap": null, "stronger": false}),
        ),
        answer("low", &["deny"], None, Value::Null),
        stated(json!({})),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
    let mut refusals = Refusals::default();
    for _ in 0..2 {
        let read = display_rule::read(&store, &gateway, &mina, &mut refusals)
            .await
            .unwrap();
        assert!(matches!(read, Reading::Refused(_)), "{read:?}");
        assert_eq!(state(&store, &mina).await.display_rule, None);
    }
    let read = display_rule::read(&store, &gateway, &mina, &mut refusals)
        .await
        .unwrap();
    assert_eq!(read, Reading::Stored);
    let rule = state(&store, &mina).await.display_rule.unwrap();
    assert_eq!(rule.covers, [CoverWay::Deny]);
}

#[tokio::test]
async fn only_a_clear_yes_from_the_persona_makes_silence_after_a_first_message_matter() {
    let (db, owner) = open_owner("display_rule_minds_silence").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    seed(&owner, "mina", DRY).await;
    owner
        .execute("SELECT world.set_enabled(true, now())", &[])
        .await
        .unwrap();
    let mina = AgentId::new("mina");
    let says = |minds: &str| {
        let said = json!({
            "pace": "slow", "reveal": "low", "covers": [], "slip_sentence": null, "minds_unanswered": minds,
            "fixed_rule": null,
        });
        Reply::Stream(vec![said.to_string()], None)
    };
    let magpie = Magpie::start(vec![
        says("perhaps"),
        says("yes"),
        stated(json!({})),
        says("no"),
        stated(json!({})),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
    let mut refusals = Refusals::default();
    let mut read = async || {
        display_rule::read(&store, &gateway, &mina, &mut refusals)
            .await
            .unwrap()
    };

    assert!(matches!(read().await, Reading::Refused(_)));
    assert!(!state(&store, &mina).await.minds_unanswered_first);
    assert_eq!(read().await, Reading::Stored);
    let minds = state(&store, &mina).await;
    assert!(minds.minds_unanswered_first);
    // It is private: no text the agent reads differs by it.
    let text = |state: &BondState| bonds::render_bond_state(state, None, false, false, false);
    let other = BondState {
        minds_unanswered_first: false,
        ..minds.clone()
    };
    assert_eq!(text(&minds), text(&other));

    // The next reading replaces the last one whole.
    owner
        .execute("UPDATE world.agents SET persona = $1", &[&WARM])
        .await
        .unwrap();
    assert_eq!(read().await, Reading::Stored);
    assert!(!state(&store, &mina).await.minds_unanswered_first);
}

#[tokio::test]
async fn one_input_is_asked_three_times_when_its_answers_are_refused() {
    let (db, owner) = open_owner("display_rule_spent").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    seed(&owner, "mina", DRY).await;
    owner
        .execute("SELECT world.set_enabled(true, now())", &[])
        .await
        .unwrap();
    let mina = AgentId::new("mina");
    let magpie = Magpie::answering(|_| answer("low", &[], Some("Mina gets terse."), Value::Null));
    let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
    let nobody = Gateway::new("http://127.0.0.1:9/v1", "test-key").unwrap();
    let mut refusals = Refusals::default();

    let mut read = async |gateway: &Gateway| {
        display_rule::read(&store, gateway, &mina, &mut refusals)
            .await
            .unwrap()
    };

    // A model that gives no answer was not refused one.
    for _ in 0..4 {
        assert!(matches!(read(&nobody).await, Reading::Refused(_)));
    }
    for _ in 0..3 {
        assert!(matches!(read(&gateway).await, Reading::Refused(_)));
    }
    assert_eq!(read(&gateway).await, Reading::NotDue);
    assert_eq!(magpie.requests().len(), 3);

    // A changed persona is a new input, with asks of its own.
    owner
        .execute(
            "UPDATE world.agents SET persona = persona || ' Mina likes tea.'",
            &[],
        )
        .await
        .unwrap();
    for _ in 0..3 {
        assert!(matches!(read(&gateway).await, Reading::Refused(_)));
    }
    assert_eq!(read(&gateway).await, Reading::NotDue);
    assert_eq!(magpie.requests().len(), 6);

    // A restart starts the count again.
    let again = display_rule::read(&store, &gateway, &mina, &mut Refusals::default()).await;
    assert!(matches!(again.unwrap(), Reading::Refused(_)));
    assert_eq!(magpie.requests().len(), 7);
}

#[tokio::test]
async fn an_error_of_the_store_for_one_agent_leaves_the_others_their_reading() {
    const READ: &str = "SELECT count(*) FROM world.agents WHERE display_rule_digest IS NOT NULL";
    let (db, owner) = open_owner("display_rule_pass").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    seed(&owner, "mina", DRY).await;
    seed(&owner, "noa", WARM).await;
    // Whichever agent the pass comes to first cannot store its reading.
    owner
        .batch_execute(
            "SELECT world.set_enabled(true, now());
             CREATE SEQUENCE public.stored;
             GRANT USAGE ON SEQUENCE public.stored TO PUBLIC;
             CREATE FUNCTION public.fail_first() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                 IF nextval('public.stored') = 1 THEN RAISE EXCEPTION 'no room'; END IF; RETURN NEW; END $$;
             CREATE TRIGGER fail_first BEFORE UPDATE OF display_rule_digest ON world.agents
                 FOR EACH ROW EXECUTE FUNCTION public.fail_first();",
        )
        .await
        .unwrap();
    let magpie = Magpie::answering(|request| {
        if asks_what_is_stated(request) {
            stated(json!({}))
        } else {
            answer("low", &["deny"], None, Value::Null)
        }
    });
    let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
    let mut refusals = Refusals::default();
    inner_life::pass(&store, &gateway, &mut refusals)
        .await
        .unwrap();
    assert_eq!(count_of(&owner, READ, &[]).await, 1);
    inner_life::pass(&store, &gateway, &mut refusals)
        .await
        .unwrap();
    assert_eq!(count_of(&owner, READ, &[]).await, 2);
}

const QUIET: &str = "Mina shows almost nothing of what Mina feels. Mina keeps the archive.";

fn quiet() -> Value {
    json!({"reveal": {"value": "low", "sentence": "Mina shows almost nothing of what Mina feels."}})
}

/// A value a sentence of the persona states wins over the reading, and the person's rule wins over both. What the persona
/// states is asked once, not again when only a rule changes.
#[tokio::test]
async fn a_value_the_persona_states_wins_over_the_reading_and_is_asked_once() {
    let (db, owner) = open_owner("display_rule_stated").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    seed(&owner, "mina", QUIET).await;
    owner
        .execute("SELECT world.set_enabled(true, now())", &[])
        .await
        .unwrap();
    let mina = AgentId::new("mina");
    let more = json!({"reveal": "high", "covers": null, "strength_cap": null, "stronger": false});
    let magpie = Magpie::start(vec![
        answer("high", &["deny"], None, Value::Null),
        stated(quiet()),
        answer("high", &["show_it"], None, more),
        answer("high", &["show_it"], None, Value::Null),
    ]);
    let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
    let mut refusals = Refusals::default();
    let mut read = async || {
        display_rule::read(&store, &gateway, &mina, &mut refusals)
            .await
            .unwrap()
    };
    let shown = async || {
        let rule = state(&store, &mina).await.display_rule.unwrap();
        (rule.reveal, rule.covers)
    };

    assert_eq!(read().await, Reading::Stored);
    assert_eq!(shown().await, (DisplayReveal::Low, vec![CoverWay::Deny]));
    assert_eq!(read().await, Reading::NotDue);
    assert_eq!(magpie.requests().len(), 2);

    let id = Uuid::new_v4();
    let words = "You may show a little more.";
    rule(&store, &mina, id, "agent", words, "active").await;
    assert_eq!(read().await, Reading::Stored);
    assert_eq!(shown().await, (DisplayReveal::High, vec![CoverWay::ShowIt]));
    rule(&store, &mina, id, "agent", words, "ended").await;
    assert_eq!(read().await, Reading::Stored);
    assert_eq!(shown().await, (DisplayReveal::Low, vec![CoverWay::ShowIt]));
    assert_eq!(magpie.requests().len(), 4);
}

#[tokio::test]
async fn a_stated_value_stands_while_nothing_says_what_the_changed_persona_states() {
    let (db, owner) = open_owner("display_rule_unchecked").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    seed(&owner, "mina", QUIET).await;
    owner
        .execute("SELECT world.set_enabled(true, now())", &[])
        .await
        .unwrap();
    let mina = AgentId::new("mina");
    let checking = Arc::new(Mutex::new("stated"));
    let answers = checking.clone();
    let magpie = Magpie::answering(move |request| {
        let system = request.body["messages"][0]["content"].as_str().unwrap();
        if system.starts_with("You read an agent's persona") {
            return answer("high", &["deny"], None, Value::Null);
        }
        match *answers.lock().unwrap() {
            "stated" => stated(quiet()),
            "unreadable" => Reply::Stream(vec!["I cannot say.".to_owned()], None),
            "misquoted" => stated(json!({
                "reveal": {"value": "low", "sentence": "Mina shows almost nothing."}
            })),
            "other keys" => stated(json!({"error": "no answer"})),
            _ => Reply::Status(404, "{}".to_owned()),
        }
    });
    let gateway = Gateway::new(&magpie.base_url(), "test-key").unwrap();
    let mut refusals = Refusals::default();
    let mut read = async || {
        display_rule::read(&store, &gateway, &mina, &mut refusals)
            .await
            .unwrap()
    };
    let reveal = async || state(&store, &mina).await.display_rule.unwrap().reveal;
    let add = async |words: &str| {
        owner
            .execute(
                "UPDATE world.agents SET persona = persona || $1::text",
                &[&words],
            )
            .await
            .unwrap();
    };

    assert_eq!(read().await, Reading::Stored);
    add(" Mina likes tea.").await;
    for check in ["unreadable", "failed"] {
        *checking.lock().unwrap() = check;
        assert!(matches!(read().await, Reading::Refused(_)), "{check}");
        assert_eq!(reveal().await, DisplayReveal::Low, "{check}");
    }
    *checking.lock().unwrap() = "stated";
    assert_eq!(read().await, Reading::Stored);
    assert_eq!(reveal().await, DisplayReveal::Low);

    // An answer that quotes no sentence of the persona, or has other keys, says nothing of what it states either.
    add(" Mina likes maps.").await;
    for check in ["misquoted", "other keys", "unreadable"] {
        *checking.lock().unwrap() = check;
        assert!(matches!(read().await, Reading::Refused(_)), "{check}");
        assert_eq!(reveal().await, DisplayReveal::Low, "{check}");
    }
    assert_eq!(read().await, Reading::NotDue);
}
