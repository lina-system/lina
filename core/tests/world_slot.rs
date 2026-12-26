//! Invariant tests for #1954: private World state reaches only eligible social requests,
//! never persists into conversation history, stored system prompts, or summary inputs,
//! and same-agent goals may receive only labelled World event recall.

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;

use std::sync::{Arc, Mutex};

use lina_core::application::affection;
use lina_core::application::context::{
    Disabled, PrivateFeeling, Provider, Snapshot, SnapshotFuture, SourceRef, WorldEventRecall,
};
use lina_core::application::inner_layer::LiveInner;
use lina_core::goals;
use lina_core::memory::bonds::{BondEventInput, EventKind};
use lina_core::memory::briefing;
use lina_core::memory::inner::{self, InnerSource, NewInnerNote};
use lina_core::store::{AgentId, Store};
use lina_core::talk;
use lina_core::world::events::FictionOrigin;
use serde_json::json;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const MOOD: &str = "quietly annoyed about the skipped check";
const HELD: &str = "held-line: still remembers the brushed-off warning";
const INNER: &str = "inner-raw: felt sidelined after the silence";
const EVENT: &str = "Visited the harbor bookstore after rain.";
const REL_MEMORY: &str = "Rowan prefers quiet morning check-ins.";

#[derive(Clone)]
struct FakeWorld(Arc<Mutex<Snapshot>>);

impl FakeWorld {
    fn new(snapshot: Snapshot) -> Self {
        Self(Arc::new(Mutex::new(snapshot)))
    }

    fn set_enabled(&self, enabled: bool) {
        self.0.lock().unwrap().enabled = enabled;
    }
}

impl Provider for FakeWorld {
    fn snapshot<'a>(&'a self, _agent: &'a AgentId) -> SnapshotFuture<'a> {
        let snapshot = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(snapshot) })
    }
}

/// The live provider on a turn that brings heavy news and asks for a reply the agent does not want to give.
struct HardTalk(LiveInner);

impl Provider for HardTalk {
    fn snapshot<'a>(&'a self, agent: &'a AgentId) -> SnapshotFuture<'a> {
        Box::pin(async move {
            let mut snapshot = self.0.snapshot(agent).await?;
            let feeling = snapshot.private_feeling.as_mut();
            if let Some(bond) = feeling.and_then(|feeling| feeling.bond.as_mut()) {
                (bond.heavy_news, bond.reluctant_reply) = (true, true);
            }
            Ok(snapshot)
        })
    }
}

async fn owner(db: &support::Database) -> Client {
    let (client, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn app_store(db: &support::Database) -> Store {
    Store::connect(&db.app_dsn(), 8).await.unwrap()
}

async fn seed_agent_and_relationship(own: &Client, agent: &str) {
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ($1, 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[&agent],
    )
    .await
    .unwrap();
    let slug = format!("person:owner@{agent}");
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person, compiled_at)
         VALUES ($1, $2, 'person', $1, $3, 'owner', '2026-12-01 09:00+00')
         ON CONFLICT (slug) DO NOTHING",
        &[&slug, &agent, &REL_MEMORY],
    )
    .await
    .unwrap();
}

async fn insert_msg(
    own: &Client,
    agent: &str,
    conv: Uuid,
    turn: Uuid,
    uid: &str,
    content: &str,
    native: Option<serde_json::Value>,
) -> (i64, String) {
    let row = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', $5,
                 encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(), $6)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&uid, &agent, &conv.to_string(), &turn, &content, &native],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

async fn insert_turn(own: &Client, agent: &str, conv: Uuid, state: &str) -> Uuid {
    let turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, $4, 'test-model', 'medium')",
        &[&turn, &agent, &conv, &state],
    )
    .await
    .unwrap();
    turn
}

fn assert_no_private_feeling(text: &str, ctx: &str) {
    for marker in [MOOD, HELD, INNER] {
        assert!(!text.contains(marker), "{ctx} leaked {marker:?}:\n{text}");
    }
}

fn assert_no_world(text: &str, ctx: &str) {
    assert_no_private_feeling(text, ctx);
    assert!(
        !text.contains(EVENT),
        "{ctx} leaked event {EVENT:?}:\n{text}"
    );
}

#[tokio::test]
async fn private_world_state_stays_ephemeral_and_isolated_while_goal_gets_labelled_recall() {
    let db = support::database("world_slot_ephemeral");
    let own = owner(&db).await;
    db.world_on();
    let store = app_store(&db).await;
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");
    seed_agent_and_relationship(&own, "alpha").await;
    seed_agent_and_relationship(&own, "beta").await;

    let app_conv = Uuid::new_v4();
    let base_prompt = store
        .scoped(&alpha, async |tx| {
            let timezone = lina_core::world::read::timezone(tx, &alpha).await?;
            let b = briefing::render(tx, &alpha, timezone.as_deref()).await?;
            Ok(format!(
                "BASE RULES\n\n{}\n\nAlpha speaks plainly.",
                b.sections().join("\n\n")
            ))
        })
        .await
        .unwrap();
    assert!(
        base_prompt.contains("## You and the person") && base_prompt.contains(REL_MEMORY),
        "relationship card must stay intact in conversation prompt"
    );
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', $2)",
        &[&app_conv, &base_prompt],
    )
    .await
    .unwrap();

    // Seed source message and turn 1 (eligible social request).
    let turn1 = insert_turn(&own, "alpha", app_conv, "complete").await;
    let (src_id, src_rev) = insert_msg(
        &own,
        "alpha",
        app_conv,
        turn1,
        "alpha:social-1",
        "Hey, how was your afternoon?",
        None,
    )
    .await;
    let src = SourceRef {
        message_id: src_id,
        revision: src_rev,
    };

    let world = FakeWorld::new(Snapshot {
        agent: "alpha".to_owned(),
        enabled: true,
        events: vec![WorldEventRecall {
            id: "ev-harbor".to_owned(),
            revision: "r1".to_owned(),
            summary: EVENT.to_owned(),
            origin: FictionOrigin::World,
            sources: vec![src.clone()],
        }],
        private_feeling: Some(PrivateFeeling {
            mood: Some(MOOD.to_owned()),
            held_lines: vec![HELD.to_owned()],
            inner_text: Some(INNER.to_owned()),
            inner_uses: Vec::new(),
            sources: vec![src],
            bond: None,
        }),
    });

    // 1. Eligible social request receives private feeling state, labelled event recall, and relationship card.
    let social_prompt = talk::test_assemble_open_prompt(
        &store,
        &world,
        &alpha,
        app_conv,
        turn1,
        "alpha:social-1",
        false,
        &base_prompt,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(social_prompt.starts_with(&base_prompt));
    assert!(social_prompt.contains(REL_MEMORY));
    assert!(social_prompt.contains(MOOD));
    assert!(social_prompt.contains(HELD));
    assert!(social_prompt.contains(INNER));
    assert!(social_prompt.contains(EVENT));
    assert!(social_prompt.contains("## World recall (fictional)"));

    // Stored rows hold NONE of the private World state or event.
    let stored_prompt: String = own
        .query_one(
            "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
            &[&app_conv],
        )
        .await
        .unwrap()
        .get(0);
    assert_no_world(&stored_prompt, "stored system_prompt");
    let stored_msgs: Vec<(String, String, String)> = own
        .query(
            "SELECT content, coalesce(tool_calls::text, ''), coalesce(native::text, '')
             FROM talk.messages WHERE conversation_id = $1",
            &[&app_conv.to_string()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    for (content, tool_calls, native) in &stored_msgs {
        assert_no_world(content, "talk.messages.content");
        assert_no_world(tool_calls, "talk.messages.tool_calls");
        assert_no_world(native, "talk.messages.native");
    }
    let stored_lines: Vec<String> = own
        .query(
            "SELECT line FROM talk.session_lines WHERE conversation_id = $1",
            &[&app_conv],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    for line in &stored_lines {
        assert_no_world(line, "talk.session_lines row");
    }

    // 2. Protected work request (`ref`, `answers`, `kind`), routine, awaiting, reset reply, final record.
    for (label, native) in [
        ("ref", json!({"ref": {"kind": "item", "id": "todo-1"}})),
        ("answers", json!({"answers": "todo-1"})),
        (
            "kind",
            json!({"kind": {"how": "review", "what": "document"}}),
        ),
    ] {
        let work_turn = insert_turn(&own, "alpha", app_conv, "complete").await;
        let uid = format!("alpha:work-{label}");
        insert_msg(
            &own,
            "alpha",
            app_conv,
            work_turn,
            &uid,
            "Check this report.",
            Some(native),
        )
        .await;
        let work_prompt = talk::test_assemble_open_prompt(
            &store,
            &world,
            &alpha,
            app_conv,
            work_turn,
            &uid,
            false,
            &base_prompt,
            false,
            true,
            false,
            false,
            false,
        )
        .await
        .unwrap();
        assert_no_world(&work_prompt, &format!("protected work ({label})"));
    }
    for (label, routine, owner_talk, awaiting, reset_reply, final_record) in [
        ("routine", true, false, false, false, false),
        ("awaiting", false, true, true, false, false),
        ("reset_reply", false, true, false, true, false),
        ("final_record", false, true, false, false, true),
    ] {
        let p = talk::test_assemble_open_prompt(
            &store,
            &world,
            &alpha,
            app_conv,
            turn1,
            "alpha:social-1",
            routine,
            &base_prompt,
            false,
            owner_talk,
            awaiting,
            reset_reply,
            final_record,
        )
        .await
        .unwrap();
        assert_no_world(&p, label);
    }

    // 3. Compaction in the same conversation re-renders system_prompt without private World state.
    let turn2 = insert_turn(&own, "alpha", app_conv, "complete").await;
    insert_msg(
        &own,
        "alpha",
        app_conv,
        turn2,
        "alpha:social-2",
        "Still here?",
        None,
    )
    .await;
    own.execute(
        "UPDATE talk.conversations SET stale = true WHERE conversation_id = $1",
        &[&app_conv],
    )
    .await
    .unwrap();
    let compacted_sys = store
        .scoped(&alpha, async |tx| {
            talk::test_compact_place(tx, &alpha, app_conv, turn2).await
        })
        .await
        .unwrap()
        .expect("stale conversation compacts");
    assert_no_world(&compacted_sys, "compacted system_prompt");
    assert!(compacted_sys.contains("## You and the person") && compacted_sys.contains(REL_MEMORY));
    let compacted_summary: String = own
        .query_one(
            "SELECT coalesce(summary, '') FROM talk.conversations WHERE conversation_id = $1",
            &[&app_conv],
        )
        .await
        .unwrap()
        .get(0);
    assert_no_world(&compacted_summary, "compacted summary");

    // 4. Restart (fresh Store + Disabled provider) yields no private World state.
    let restarted_store = app_store(&db).await;
    let after_restart = talk::test_assemble_open_prompt(
        &restarted_store,
        &Disabled,
        &alpha,
        app_conv,
        turn2,
        "alpha:social-2",
        false,
        &compacted_sys,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_no_world(&after_restart, "after restart");

    // 5. World turned off yields none of the state.
    world.set_enabled(false);
    let world_off = talk::test_assemble_open_prompt(
        &store,
        &world,
        &alpha,
        app_conv,
        turn2,
        "alpha:social-2",
        false,
        &compacted_sys,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_no_world(&world_off, "world off");
    world.set_enabled(true);

    // 6. Goal session, worker brief, and worker payload opened from that conversation receive
    //    NO private feeling state; the same-agent goal receives ONLY labelled World event recall,
    //    and keeps relationship memory ("You and the person") intact.
    let goal_stored_sys = store
        .scoped(&alpha, async |tx| {
            talk::test_goal_system_prompt(tx, &alpha).await
        })
        .await
        .unwrap();
    let (worker_brief, worker_sys, worker_payload_brief) =
        goals::test_render_worker("Check the report numbers.", &["research".to_owned()]);
    assert!(
        goal_stored_sys.contains("## You and the person") && goal_stored_sys.contains(REL_MEMORY),
        "relationship card must stay intact in goal session"
    );
    assert_no_world(&goal_stored_sys, "stored goal system prompt");
    assert_no_world(&worker_brief, "worker brief");
    assert_no_world(&worker_sys, "worker system prompt");
    assert_no_world(&worker_payload_brief, "worker payload brief");

    let goal_conv = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'goal', $2)",
        &[&goal_conv, &goal_stored_sys],
    )
    .await
    .unwrap();
    let goal_turn = insert_turn(&own, "alpha", goal_conv, "running").await;
    let goal_open_prompt = talk::test_assemble_open_prompt(
        &store,
        &world,
        &alpha,
        goal_conv,
        goal_turn,
        "alpha:goal-1",
        false,
        &goal_stored_sys,
        true,
        false,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(
        goal_open_prompt.contains("## You and the person") && goal_open_prompt.contains(REL_MEMORY)
    );
    assert!(goal_open_prompt.contains("## World recall (fictional)"));
    assert!(goal_open_prompt.contains(EVENT));
    assert_no_private_feeling(&goal_open_prompt, "same-agent goal open prompt");

    // 7. Another agent receives neither event nor private feeling (ownership + RLS).
    let beta_conv = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'beta', 'app', 'BASE')",
        &[&beta_conv],
    )
    .await
    .unwrap();
    let beta_turn = insert_turn(&own, "beta", beta_conv, "running").await;
    let beta_prompt = talk::test_assemble_open_prompt(
        &store, &world, &beta, beta_conv, beta_turn, "beta:1", false, "BASE", false, true, false,
        false, false,
    )
    .await
    .unwrap();
    assert_no_world(&beta_prompt, "other agent prompt");

    // 8. Correction (updating the source message changes xmin revision) drops the stale state.
    own.execute(
        "UPDATE talk.messages SET content = 'Corrected question.' WHERE message_id = $1",
        &[&src_id],
    )
    .await
    .unwrap();
    let after_correction = talk::test_assemble_open_prompt(
        &store,
        &world,
        &alpha,
        app_conv,
        turn2,
        "alpha:social-2",
        false,
        &compacted_sys,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_no_world(&after_correction, "after correction");

    // 9. Forgetting the source message drops state even if the snapshot still cites the old revision.
    let (src2_id, src2_rev) = insert_msg(
        &own,
        "alpha",
        app_conv,
        turn2,
        "alpha:social-3",
        "Another chat line.",
        None,
    )
    .await;
    let src2 = SourceRef {
        message_id: src2_id,
        revision: src2_rev,
    };
    let world_src2 = FakeWorld::new(Snapshot {
        agent: "alpha".to_owned(),
        enabled: true,
        events: vec![WorldEventRecall {
            id: "ev-2".to_owned(),
            revision: "r1".to_owned(),
            summary: EVENT.to_owned(),
            origin: FictionOrigin::World,
            sources: vec![src2.clone()],
        }],
        private_feeling: Some(PrivateFeeling {
            mood: Some(MOOD.to_owned()),
            held_lines: vec![HELD.to_owned()],
            inner_text: Some(INNER.to_owned()),
            inner_uses: Vec::new(),
            sources: vec![src2],
            bond: None,
        }),
    });
    let before_forget = talk::test_assemble_open_prompt(
        &store,
        &world_src2,
        &alpha,
        app_conv,
        turn2,
        "alpha:social-3",
        false,
        &compacted_sys,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(before_forget.contains(MOOD) && before_forget.contains(EVENT));

    own.execute(
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&src2_id],
    )
    .await
    .unwrap();
    let after_forget = talk::test_assemble_open_prompt(
        &store,
        &world_src2,
        &alpha,
        app_conv,
        turn2,
        "alpha:social-3",
        false,
        &compacted_sys,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_no_world(&after_forget, "after forgetting source");
}

#[tokio::test]
async fn steer_and_retry_reevaluate_world_slot_when_turn_becomes_protected_or_invalid() {
    let db = support::database("world_slot_steer");
    let own = owner(&db).await;
    db.world_on();
    let store = app_store(&db).await;
    let alpha = AgentId::new("alpha");
    seed_agent_and_relationship(&own, "alpha").await;

    let app_conv = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'BASE')",
        &[&app_conv],
    )
    .await
    .unwrap();
    let turn = insert_turn(&own, "alpha", app_conv, "running").await;
    let (src_id, src_rev) = insert_msg(
        &own,
        "alpha",
        app_conv,
        turn,
        "alpha:steer-open",
        "Hey, quiet morning.",
        None,
    )
    .await;
    let src = SourceRef {
        message_id: src_id,
        revision: src_rev,
    };
    let world = FakeWorld::new(Snapshot {
        agent: "alpha".to_owned(),
        enabled: true,
        events: vec![WorldEventRecall {
            id: "ev-steer".to_owned(),
            revision: "r1".to_owned(),
            summary: EVENT.to_owned(),
            origin: FictionOrigin::World,
            sources: vec![src.clone()],
        }],
        private_feeling: Some(PrivateFeeling {
            mood: Some(MOOD.to_owned()),
            held_lines: vec![HELD.to_owned()],
            inner_text: Some(INNER.to_owned()),
            inner_uses: Vec::new(),
            sources: vec![src],
            bond: None,
        }),
    });

    // Opening social turn loads the World slot into the running engine.
    let (initial_prompt, initial_slot) = talk::test_assemble_open_prompt_with_slot(
        &store,
        &world,
        &alpha,
        app_conv,
        turn,
        "alpha:steer-open",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    let sent = initial_slot.as_deref().expect("social turn has World slot");
    assert!(initial_prompt.contains(MOOD) && initial_prompt.contains(EVENT));

    // A plain social steer keeps the same slot (no unnecessary reopen).
    insert_msg(
        &own,
        "alpha",
        app_conv,
        turn,
        "alpha:steer-social",
        "By the way, rain stopped.",
        None,
    )
    .await;
    assert!(
        !talk::test_world_slot_changed(
            &store,
            &world,
            &alpha,
            app_conv,
            turn,
            "alpha:steer-open",
            false,
            Some(sent),
            false,
            true,
            false,
            false,
            false,
        )
        .await
        .unwrap()
    );

    // World turned off mid-turn invalidates the loaded slot.
    world.set_enabled(false);
    assert!(
        talk::test_world_slot_changed(
            &store,
            &world,
            &alpha,
            app_conv,
            turn,
            "alpha:steer-open",
            false,
            Some(sent),
            false,
            true,
            false,
            false,
            false,
        )
        .await
        .unwrap()
    );
    world.set_enabled(true);

    // A protected steer referencing an item triggers reopen and strips the slot completely.
    insert_msg(
        &own,
        "alpha",
        app_conv,
        turn,
        "alpha:steer-work",
        "Check this item instead.",
        Some(json!({"ref": {"kind": "item", "id": "todo-9"}})),
    )
    .await;
    assert!(
        talk::test_world_slot_changed(
            &store,
            &world,
            &alpha,
            app_conv,
            turn,
            "alpha:steer-open",
            false,
            Some(sent),
            false,
            true,
            false,
            false,
            false,
        )
        .await
        .unwrap()
    );
    let (reopened_prompt, reopened_slot) = talk::test_assemble_open_prompt_with_slot(
        &store,
        &world,
        &alpha,
        app_conv,
        turn,
        "alpha:steer-open",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(reopened_slot.is_none());
    assert_no_world(&reopened_prompt, "reopened prompt after protected steer");
}

#[tokio::test]
async fn kind_classification_invalidates_loaded_world_slot_mid_turn() {
    let db = support::database("world_slot_kind");
    let own = owner(&db).await;
    db.world_on();
    let store = app_store(&db).await;
    let alpha = AgentId::new("alpha");
    seed_agent_and_relationship(&own, "alpha").await;

    let app_conv = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'BASE')",
        &[&app_conv],
    )
    .await
    .unwrap();
    let turn = insert_turn(&own, "alpha", app_conv, "running").await;
    let (src_id, src_rev) = insert_msg(
        &own,
        "alpha",
        app_conv,
        turn,
        "alpha:kind-open",
        "Check this draft for me.",
        None,
    )
    .await;
    let src = SourceRef {
        message_id: src_id,
        revision: src_rev,
    };
    let world = FakeWorld::new(Snapshot {
        agent: "alpha".to_owned(),
        enabled: true,
        events: vec![WorldEventRecall {
            id: "ev-kind".to_owned(),
            revision: "r1".to_owned(),
            summary: EVENT.to_owned(),
            origin: FictionOrigin::World,
            sources: vec![src.clone()],
        }],
        private_feeling: Some(PrivateFeeling {
            mood: Some(MOOD.to_owned()),
            held_lines: vec![HELD.to_owned()],
            inner_text: Some(INNER.to_owned()),
            inner_uses: Vec::new(),
            sources: vec![src],
            bond: None,
        }),
    });

    // Before `kind` runs, the owner turn lacks `native.kind` and loads the World slot.
    let (initial_prompt, initial_slot) = talk::test_assemble_open_prompt_with_slot(
        &store,
        &world,
        &alpha,
        app_conv,
        turn,
        "alpha:kind-open",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    let sent = initial_slot
        .as_deref()
        .expect("turn starts with World slot");
    assert!(initial_prompt.contains(MOOD) && initial_prompt.contains(EVENT));

    // The `kind` tool writes `native.kind` on the owner message of the turn.
    own.execute(
        "UPDATE talk.messages SET native = coalesce(native, '{}')
             || '{\"kind\":{\"how\":\"review\",\"what\":\"document\"}}'::jsonb
         WHERE message_id = $1",
        &[&src_id],
    )
    .await
    .unwrap();

    // Post-tool re-evaluation detects the change and reopens without the World slot.
    assert!(
        talk::test_world_slot_changed(
            &store,
            &world,
            &alpha,
            app_conv,
            turn,
            "alpha:kind-open",
            false,
            Some(sent),
            false,
            true,
            false,
            false,
            false,
        )
        .await
        .unwrap()
    );
    let (reopened_prompt, reopened_slot) = talk::test_assemble_open_prompt_with_slot(
        &store,
        &world,
        &alpha,
        app_conv,
        turn,
        "alpha:kind-open",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(reopened_slot.is_none());
    assert_no_world(&reopened_prompt, "reopened prompt after kind tool");
}

#[tokio::test]
async fn a_stored_mood_and_note_reach_the_social_request_and_leave_every_other_request_unchanged() {
    const ABOUT: &str = "sharp dismissal during check-in";
    const FELT: &str = "left out of the evening";
    let db = support::database("world_slot_live");
    let own = owner(&db).await;
    let store = app_store(&db).await;
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");
    seed_agent_and_relationship(&own, "alpha").await;
    seed_agent_and_relationship(&own, "beta").await;
    own.batch_execute(
        r#"SELECT world.set_enabled(true, '2000-01-01T00:00:00Z');
           INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
               '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]')"#,
    )
    .await
    .unwrap();
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let mut event =
        BondEventInput::deriver_reading(EventKind::RoughWords, "live-ep-1", at.date_naive(), at);
    event.about_phrase = Some(ABOUT.to_owned());
    event.expected_phrase = Some("calm feedback".to_owned());
    store
        .scoped(&alpha, async |tx| {
            affection::apply(tx, &event).await.unwrap();
            inner::record(
                tx,
                &NewInnerNote {
                    person_id: "owner".to_owned(),
                    source: InnerSource::Timer("live-night".to_owned()),
                    felt: FELT.to_owned(),
                    plain_unsaid: "I missed our talk".to_owned(),
                    held: "the call that never came".to_owned(),
                    written_at: Some(at),
                },
            )
            .await
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let world = HardTalk(LiveInner::new(store.clone(), Arc::new(move || at)));
    let hard = ["heavy news", "goes against what feels welcome"];

    let (app, goal, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (conversation, agent, kind) in [
        (app, "alpha", "app"),
        (goal, "alpha", "goal"),
        (other, "beta", "app"),
    ] {
        own.execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, $2, $3, 'BASE')",
            &[&conversation, &agent, &kind],
        )
        .await
        .unwrap();
    }
    let social = insert_turn(&own, "alpha", app, "running").await;
    insert_msg(
        &own,
        "alpha",
        app,
        social,
        "live:social",
        "How are you?",
        None,
    )
    .await;
    let work = insert_turn(&own, "alpha", app, "complete").await;
    let item = json!({"ref": {"kind": "item", "id": "todo-1"}});
    insert_msg(
        &own,
        "alpha",
        app,
        work,
        "live:work",
        "Check this report.",
        Some(item),
    )
    .await;
    let goal_turn = insert_turn(&own, "alpha", goal, "running").await;
    let other_turn = insert_turn(&own, "beta", other, "running").await;

    let ask = async |agent: &AgentId,
                     conversation,
                     turn,
                     uid: &str,
                     routine,
                     is_goal,
                     talk_,
                     awaiting,
                     reset,
                     last| {
        talk::test_assemble_open_prompt(
            &store,
            &world,
            agent,
            conversation,
            turn,
            uid,
            routine,
            "BASE",
            is_goal,
            talk_,
            awaiting,
            reset,
            last,
        )
        .await
        .unwrap()
    };
    let felt = ask(
        &alpha,
        app,
        social,
        "live:social",
        false,
        false,
        true,
        false,
        false,
        false,
    )
    .await;
    assert!(
        felt.starts_with("BASE") && felt.contains(ABOUT) && felt.contains(FELT),
        "{felt}"
    );
    assert!(hard.iter().all(|fact| felt.contains(fact)), "{felt}");

    // The brief of a run of the same agent's goal, rendered from the store that holds the mood.
    let task: Uuid = own
        .query_one(
            "WITH goal AS (INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
                 VALUES (gen_random_uuid(), 'alpha', $1, 'Report', 'Check it') RETURNING goal_id)
             INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, tool)
                 SELECT gen_random_uuid(), goal_id, 1, 'Check', 'Checked', 'other', 'Check the report.', 'subagent'
                 FROM goal RETURNING task_id",
            &[&goal],
        )
        .await
        .unwrap()
        .get(0);
    let handed = store
        .scoped(&alpha, async |tx| {
            Ok(goals::handoff::Handoff::of(tx, goals::TaskId(task))
                .await?
                .brief())
        })
        .await
        .unwrap();
    assert!(handed.contains("Done when: Checked"), "{handed}");
    let (brief, system, payload) = goals::test_render_worker("Check the report.", &[]);
    for text in [handed, brief, system, payload] {
        for private in [ABOUT, FELT, "Private state", "hurt", hard[0], hard[1]] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }

    for (label, prompt) in [
        (
            "protected work",
            ask(
                &alpha,
                app,
                work,
                "live:work",
                false,
                false,
                true,
                false,
                false,
                false,
            )
            .await,
        ),
        (
            "goal",
            ask(
                &alpha,
                goal,
                goal_turn,
                "live:goal",
                false,
                true,
                false,
                false,
                false,
                false,
            )
            .await,
        ),
        (
            "routine",
            ask(
                &alpha,
                app,
                social,
                "live:social",
                true,
                false,
                false,
                false,
                false,
                false,
            )
            .await,
        ),
        (
            "awaiting",
            ask(
                &alpha,
                app,
                social,
                "live:social",
                false,
                false,
                true,
                true,
                false,
                false,
            )
            .await,
        ),
        (
            "reset reply",
            ask(
                &alpha,
                app,
                social,
                "live:social",
                false,
                false,
                true,
                false,
                true,
                false,
            )
            .await,
        ),
        (
            "final record",
            ask(
                &alpha,
                app,
                social,
                "live:social",
                false,
                false,
                true,
                false,
                false,
                true,
            )
            .await,
        ),
    ] {
        assert_eq!(prompt, "BASE", "{label}");
    }
    let beside = ask(
        &beta,
        other,
        other_turn,
        "live:other",
        false,
        false,
        true,
        false,
        false,
        false,
    )
    .await;
    assert!(
        !beside.contains(ABOUT) && !beside.contains(FELT),
        "{beside}"
    );

    own.execute("SELECT world.set_enabled(false, now())", &[])
        .await
        .unwrap();
    let off = ask(
        &alpha,
        app,
        social,
        "live:social",
        false,
        false,
        true,
        false,
        false,
        false,
    )
    .await;
    assert_eq!(off, "BASE", "World is off");
}
