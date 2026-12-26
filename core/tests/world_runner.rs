//! Integration tests for the live World engine runner (`core/src/world/runner.rs`, lina#1635).

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use chrono::{DateTime, Utc};
use lina_core::application::context;
use lina_core::application::friendships;
use lina_core::application::friendships::Kept;
use lina_core::memory::friendships as stances;
use lina_core::memory::friendships::Stance;
use lina_core::model::Magpie as Gateway;
use lina_core::model::world::WorldClient;
use lina_core::store::{AgentId, OwnerStore, Store};
use lina_core::talk;
use lina_core::world::encounters::{Effect, PeerUpdate};
use lina_core::world::events::FictionOrigin;
use lina_core::world::events::{self, EventKind, NewEvent, PrivateExchangeOutcome, TrustGrade};
use lina_core::world::models::WorldModels;
use lina_core::world::runner::{
    CycleOutcome, CyclePlan, DayOutcome, DaySpec, ExchangeOutcome, ExchangeSpec, RunnerError,
    ScheduleSource, WorldRunner,
};
use lina_core::world::switch;
use lina_core::world::switch::EngineState;
use lina_mock_magpie::{Magpie, Reply};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const SESSION_AND_WORK_TABLES: &[&str] = &[
    "talk.conversations",
    "talk.messages",
    "talk.turns",
    "talk.session_lines",
    "channels.rooms",
    "channels.messages",
    "memory.summaries",
    "goals.goals",
    "goals.tasks",
    "goals.runs",
    "goals.todos",
    "goals.artifacts",
    "goals.acts",
    "goals.report_items",
    "permissions.decisions",
    "permissions.desk_grants",
    "permissions.write_grants",
    "public.outgoing",
    "public.routines",
];

async fn open_owner(name: &str) -> (support::Database, Client) {
    let db = support::database(name);
    let (client, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    (db, client)
}

async fn stores(db: &support::Database) -> (OwnerStore, Store) {
    let owner_cfg: tokio_postgres::Config = db.owner_dsn().parse().unwrap();
    let owner_store = OwnerStore::connect(owner_cfg, 2).await.unwrap();
    let app_store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    (owner_store, app_store)
}

async fn seed_agents(owner: &Client, agents: &[(&str, &str, &str, &str)]) {
    for (id, display, specialty, persona) in agents {
        owner
            .execute(
                "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
                 VALUES ($1, $2, $3, $4, 'test-model', 'medium', 'UTC', 4000)
                 ON CONFLICT (agent_id) DO NOTHING",
                &[id, display, specialty, persona],
            )
            .await
            .unwrap();
    }
}

async fn count_of(client: &Client, sql: &str) -> i64 {
    client.query_one(sql, &[]).await.unwrap().get(0)
}

async fn wait_for_requests(magpie: &Magpie, expected: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while magpie.requests().len() < expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for mock gateway to receive {expected} request(s); got {}",
            magpie.requests().len()
        )
    });
}

async fn table_counts(owner: &Client, tables: &[&str]) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for table in tables {
        let sql = format!("SELECT count(*) FROM {table}");
        out.insert((*table).to_owned(), count_of(owner, &sql).await);
    }
    out
}

fn runner_for(owner_store: OwnerStore, app_store: Store, magpie: &Magpie) -> WorldRunner {
    let gateway = Arc::new(
        Gateway::new(&magpie.base_url(), "synthetic-magpie-key")
            .unwrap()
            .recording(app_store.clone()),
    );
    let client = Arc::new(WorldClient::new(
        gateway,
        WorldModels {
            cheap: "cheap-world".into(),
            strong: "strong-world".into(),
            cheap_effort: None,
        },
        app_store.clone(),
    ));
    WorldRunner::new(owner_store, app_store, client, Arc::new(Kept))
}

fn json_reply(payload: Value) -> Reply {
    let usage =
        json!({"prompt_tokens": 40, "completion_tokens": 30, "total_tokens": 70, "cost": 0.0});
    Reply::Stream(vec![payload.to_string()], Some(usage))
}

struct StaticProvider(context::Snapshot);

impl context::Provider for StaticProvider {
    fn snapshot<'a>(&'a self, _agent: &'a AgentId) -> context::SnapshotFuture<'a> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

fn request_input_json(req: &lina_mock_magpie::Request) -> Value {
    let content = req.body["messages"][1]["content"].as_str().unwrap();
    serde_json::from_str(content).unwrap()
}

#[tokio::test]
async fn pair_and_group_exchange_commits_world_state_and_day_generation_reflects_it() {
    let (db, owner) = open_owner("world_runner_pair_group_day").await;
    seed_agents(
        &owner,
        &[
            (
                "alpha",
                "Alpha",
                "Botany",
                "Warm, observant, keeps careful field notes.",
            ),
            (
                "beta",
                "Beta",
                "Transit",
                "Terse, guarded, prefers quick check-ins.",
            ),
            ("gamma", "Gamma", "Maps", "Quiet cartographer."),
            ("delta", "Delta", "Music", "Absent observer."),
        ],
    )
    .await;
    let (owner_store, app_store) = stores(&db).await;
    let before = table_counts(&owner, SESSION_AND_WORK_TABLES).await;

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();

    // Seed a real app conversation/turn purely to verify ephemeral slot assembly afterwards.
    let conv_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'BASE')",
            &[&conv_id],
        )
        .await
        .unwrap();
    let turn_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&turn_id, &conv_id],
        )
        .await
        .unwrap();
    let before_with_fixture = table_counts(&owner, SESSION_AND_WORK_TABLES).await;

    let pair_ev_id_holder: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let pair_ev_ref = Arc::clone(&pair_ev_id_holder);
    let magpie = Magpie::answering(move |req| {
        let input = request_input_json(req);
        if input.get("participants").is_some() {
            let count = input["participants"].as_array().unwrap().len();
            if count == 2 {
                // Absent agents gamma and delta must never appear in the pair prompt.
                let body = input.to_string();
                assert!(!body.contains("gamma") && !body.contains("delta"));
                json_reply(json!({
                    "summary": "Compared botanical sketches over quiet tea.",
                    "agreement": "Booked Room B for Thursday 14:00 in World.",
                    "mood_shift": "settled",
                    "tags": ["sketching", "tea"],
                    "participant_views": {
                        "alpha": "Enjoyed trading cedar-pencil sketches with beta.",
                        "beta": "Kept the tea break short and polite."
                    },
                    "peer_updates": [
                        {"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "Shared easy talk about sketching."},
                        {"agent_id": "beta", "peer_agent_id": "alpha", "effect": "cooler", "note": "Preferred a shorter catch-up."}
                    ]
                }))
            } else {
                // Group of 3 with empty made_from: delta stays absent, and prior note text from
                // the uncited day-1 exchange is omitted so independent meetings stay separate.
                let body = input.to_string();
                assert!(!body.contains("delta"));
                assert!(!body.contains("Shared easy talk about sketching."));
                json_reply(json!({
                    "summary": "Looked over harbor tram maps together.",
                    "agreement": null,
                    "mood_shift": "curious",
                    "tags": ["maps"],
                    "participant_views": {
                        "alpha": "Gamma pointed out an old bookshop alley.",
                        "beta": "Noted the tram timetable mismatch.",
                        "gamma": "Heard alpha and beta trade quiet observations."
                    },
                    "peer_updates": [
                        {"agent_id": "alpha", "peer_agent_id": "gamma", "effect": "closer", "note": "Liked gamma's bookshop tip."}
                    ]
                }))
            }
        } else {
            // Day generation receives alpha's own observations & friendships, never beta's private view.
            let body = input.to_string();
            assert!(body.contains("Shared easy talk about sketching."));
            assert!(!body.contains("Preferred a shorter catch-up."));
            assert!(!body.contains("delta"));
            let ev_ref = pair_ev_ref.lock().unwrap().clone().unwrap();
            json_reply(json!({
                "cause": "morning_walk",
                "summary": "Walked past the canal sketching cedar leaves.",
                "detail": "Thought warmly of yesterday's sketching chat with beta.",
                "made_from": [ev_ref]
            }))
        }
    });
    let runner = runner_for(owner_store.clone(), app_store.clone(), &magpie);

    // 1. Pair exchange (including a fictional room booking).
    let pair_outcome = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
            participants: vec!["beta".into(), "alpha".into()],
            cause: "shared_interest".into(),
            topic: "botanical sketches and maybe booking Room B".into(),
            caused_by_event_id: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
        })
        .await
        .unwrap();
    let (pair_ev, pair_req_id, pair_activity) = match pair_outcome {
        ExchangeOutcome::Committed {
            activity,
            request_id,
            model,
            result,
        } => {
            assert_eq!(model, "cheap-world");
            assert_eq!(result.event.origin, FictionOrigin::World);
            assert_eq!(result.friendship_updates, 2);
            (result.event.event_id, request_id, activity)
        }
        other => panic!("expected Committed, got {other:?}"),
    };
    *pair_ev_id_holder.lock().unwrap() = Some(events::event_source_ref(pair_ev, 1));

    // 2. Group exchange (3 participants; delta absent).
    let group_outcome = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-01T11:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into(), "gamma".into()],
            cause: "group_meetup".into(),
            topic: "harbor maps".into(),
            caused_by_event_id: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
        })
        .await
        .unwrap();
    assert!(matches!(group_outcome, ExchangeOutcome::Committed { .. }));

    // 3. Later-day generation for alpha cites the pair exchange.
    let day_outcome = runner
        .run_day_generation(&DaySpec {
            agent: "alpha".into(),
            occurred_at_rfc3339: "2026-12-02T08:00:00Z".into(),
            hint: Some("morning_reflection".into()),
        })
        .await
        .unwrap();
    let (day_ev, day_req_id, day_activity) = match day_outcome {
        DayOutcome::Committed {
            activity,
            request_id,
            model,
            event,
        } => {
            assert_eq!(model, "cheap-world");
            assert_eq!(event.origin, FictionOrigin::World);
            (event.event_id, request_id, activity)
        }
        other => panic!("expected Committed, got {other:?}"),
    };

    // Zero session, room, transcript, goal, to-do, approval, reminder, or routine rows were created.
    let after = table_counts(&owner, SESSION_AND_WORK_TABLES).await;
    assert_eq!(after, before_with_fixture);
    assert_eq!(before["goals.todos"], after["goals.todos"]);
    assert_eq!(before["public.outgoing"], after["public.outgoing"]);

    // Verify public.model_calls records exact World routing tags, activity, and request ids.
    let pair_row = owner
        .query_one(
            "SELECT selection, model, reasoning_effort, run_id FROM public.model_calls WHERE request_id = $1",
            &[&pair_req_id],
        )
        .await
        .unwrap();
    assert_eq!(pair_row.get::<_, String>(0), "world:pair_exchange");
    assert_eq!(pair_row.get::<_, String>(1), "cheap-world");
    assert_eq!(pair_row.get::<_, String>(2), "low");
    assert_eq!(pair_row.get::<_, Uuid>(3), pair_activity);

    let day_row = owner
        .query_one(
            "SELECT selection, model, reasoning_effort, run_id FROM public.model_calls WHERE request_id = $1",
            &[&day_req_id],
        )
        .await
        .unwrap();
    assert_eq!(day_row.get::<_, String>(0), "world:day_generation");
    assert_eq!(day_row.get::<_, String>(1), "cheap-world");
    assert_eq!(day_row.get::<_, String>(2), "low");
    assert_eq!(day_row.get::<_, Uuid>(3), day_activity);

    // Asymmetric directional friendships; delta stays completely empty.
    let alpha_beta = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            stances::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.peer_agent_id == "beta")
        .unwrap();
    let beta_alpha = app_store
        .scoped(&AgentId::new("beta"), async |tx| {
            stances::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.peer_agent_id == "alpha")
        .unwrap();
    let delta_obs = app_store
        .scoped(&AgentId::new("delta"), async |tx| {
            events::list_active_observations(tx).await
        })
        .await
        .unwrap();
    assert_eq!(alpha_beta.stance, Stance::Familiar);
    assert_eq!(beta_alpha.stance, Stance::Guarded);
    assert!(delta_obs.is_empty());

    // Prompt assembly: EligibleSocial gets peer notes + day-2 recall; SameAgentGoal gets recall only;
    // ProtectedWork (native ref to a todo) receives unchanged BASE.
    let alpha_snap = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("alpha")).await
        })
        .await
        .unwrap();
    let social_prompt = talk::test_assemble_open_prompt(
        &app_store,
        &StaticProvider(alpha_snap.clone()),
        &AgentId::new("alpha"),
        conv_id,
        turn_id,
        "alpha:social-1",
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
    assert!(social_prompt.contains("Shared easy talk about sketching."));
    assert!(social_prompt.contains("Thought warmly of yesterday's sketching chat with beta."));

    let goal_slot = context::render_slot(
        &alpha_snap,
        "alpha",
        context::RequestKind::SameAgentGoal,
        |_| true,
    )
    .unwrap();
    assert!(goal_slot.contains("Thought warmly of yesterday's sketching chat with beta."));
    assert!(!goal_slot.contains("Shared easy talk about sketching."));

    owner
        .execute(
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            &[&turn_id],
        )
        .await
        .unwrap();
    let work_turn_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&work_turn_id, &conv_id],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ('alpha:work-1', 'agent', 'alpha', $1, $1, $2, 'user', 'owner', 'agent',
                 'Check the real calendar.', encode(sha256(convert_to('Check the real calendar.', 'UTF8')), 'hex'),
                 '2026-12-02T09:00:00Z', '{\"ref\":{\"kind\":\"todo\",\"id\":\"t1\"}}')",
            &[&conv_id.to_string(), &work_turn_id],
        )
        .await
        .unwrap();

    let protected_prompt = talk::test_assemble_open_prompt(
        &app_store,
        &StaticProvider(alpha_snap),
        &AgentId::new("alpha"),
        conv_id,
        work_turn_id,
        "alpha:work-1",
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
    assert_eq!(protected_prompt, "BASE");

    // What happened in the World stays when a message of the conversation is changed or forgotten afterwards.
    let lived = async || -> Value {
        owner
            .query_one(
                "SELECT jsonb_build_array(
                     (SELECT jsonb_agg(to_jsonb(e) ORDER BY event_id) FROM world.shared_events AS e),
                     (SELECT jsonb_agg(to_jsonb(o) ORDER BY observation_id) FROM world.observations AS o),
                     (SELECT jsonb_agg(to_jsonb(f) ORDER BY agent_id, peer_agent_id) FROM memory.friendships AS f),
                     (SELECT jsonb_agg(to_jsonb(h) ORDER BY entry_id) FROM memory.friendship_events AS h))",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    };
    let before = lived().await;
    let events = before[0].as_array().unwrap();
    for event in [pair_ev, day_ev] {
        let kept = events
            .iter()
            .find(|e| e["event_id"] == event.to_string())
            .unwrap();
        assert_eq!(kept["state"], "active");
    }
    owner
        .batch_execute(
            "UPDATE talk.messages SET content = 'Check the real calendar again.' WHERE uid = 'alpha:work-1';
             UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE uid = 'alpha:social-1'",
        )
        .await
        .unwrap();
    assert_eq!(lived().await, before);
    for call in [
        "SELECT world.withdraw_event(gen_random_uuid(), 1, now())",
        "SELECT world.correct_event(gen_random_uuid(), 1, now(), ARRAY['alpha'], 'c', 's', NULL, '{}', 'external', '{}', now())",
    ] {
        let refused = owner.batch_execute(call).await.unwrap_err();
        assert_eq!(refused.code(), Some(&SqlState::UNDEFINED_FUNCTION));
    }
}

#[tokio::test]
async fn invalid_or_leaky_model_outputs_are_rejected_without_committing() {
    let (db, owner) = open_owner("world_runner_reject_invalid").await;
    seed_agents(
        &owner,
        &[
            ("alpha", "Alpha", "Botany", "Calm."),
            ("beta", "Beta", "Transit", "Direct."),
            ("gamma", "Gamma", "Maps", "Quiet."),
        ],
    )
    .await;
    let (owner_store, app_store) = stores(&db).await;
    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();

    let magpie = Magpie::start(vec![
        json_reply(json!({
            "summary": "Bad transcript.",
            "participant_views": {"alpha": "a", "beta": "b"},
            "peer_updates": [],
            "transcript": ["alpha: hi"]
        })),
        json_reply(json!({
            "summary": "Bad absent agent.",
            "participant_views": {"alpha": "a", "beta": "b", "gamma": "leaked"},
            "peer_updates": []
        })),
        json_reply(json!({
            "summary": "Bad score.",
            "participant_views": {"alpha": "a", "beta": "b"},
            "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "n", "score": 0.9}]
        })),
        json_reply(json!({
            "cause": "unobserved",
            "summary": "Cited someone else's event.",
            "detail": "Should be rejected.",
            "made_from": ["world:event:00000000-0000-0000-0000-000000000099@1"]
        })),
    ]);
    let runner = runner_for(owner_store, app_store, &magpie);
    let spec = ExchangeSpec {
        occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
        participants: vec!["alpha".into(), "beta".into()],
        cause: "tea".into(),
        topic: "books".into(),
        caused_by_event_id: None,
        made_from: Vec::new(),
        trust_grade: TrustGrade::External,
    };
    for _ in 0..3 {
        let err = runner.run_pair_exchange(&spec).await.unwrap_err();
        assert!(matches!(err, RunnerError::InvalidOutput(_)), "{err:?}");
    }
    let day_err = runner
        .run_day_generation(&DaySpec {
            agent: "alpha".into(),
            occurred_at_rfc3339: "2026-12-01T10:00:00Z".into(),
            hint: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(day_err, RunnerError::InvalidOutput(_)),
        "{day_err:?}"
    );
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM world.shared_events").await,
        0
    );
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM memory.friendships").await,
        0
    );
}

struct OnceSchedule {
    sent: AtomicBool,
    plan: CyclePlan,
}

impl ScheduleSource for OnceSchedule {
    async fn next_cycle(&mut self, _now: DateTime<Utc>, _state: &EngineState) -> Option<CyclePlan> {
        (!self.sent.swap(true, Ordering::SeqCst)).then(|| self.plan.clone())
    }
}

#[tokio::test]
async fn disabled_mid_flight_and_restart_skip_replay_and_loop_respects_switch() {
    let (db, owner) = open_owner("world_runner_switch_and_loop").await;
    seed_agents(
        &owner,
        &[
            ("alpha", "Alpha", "Botany", "Calm."),
            ("beta", "Beta", "Transit", "Direct."),
        ],
    )
    .await;
    let (owner_store, app_store) = stores(&db).await;

    let (release_off, gate_off) = mpsc::channel();
    let (release_stale, gate_stale) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(
            vec![
                json!({
                    "summary": "Should discard while disabled.",
                    "participant_views": {"alpha": "no", "beta": "no"},
                    "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "no"}]
                })
                .to_string(),
            ],
            gate_off,
        ),
        Reply::Gated(
            vec![
                json!({
                    "summary": "Should discard on stale generation.",
                    "participant_views": {"alpha": "stale", "beta": "stale"},
                    "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "stale"}]
                })
                .to_string(),
            ],
            gate_stale,
        ),
        json_reply(json!({
            "summary": "Loop exchange after reactivation.",
            "participant_views": {"alpha": "Caught up briefly.", "beta": "Exchanged a nod."},
            "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "Pleasant brief hello."}]
        })),
    ]);
    let runner = Arc::new(runner_for(owner_store.clone(), app_store.clone(), &magpie));

    // 1. Default OFF: zero HTTP requests dispatched.
    let disabled = runner
        .run_cycle(&CyclePlan {
            exchanges: vec![ExchangeSpec {
                occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
                participants: vec!["alpha".into(), "beta".into()],
                cause: "off".into(),
                topic: "off".into(),
                caused_by_event_id: None,
                made_from: Vec::new(),
                trust_grade: TrustGrade::External,
            }],
            days: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(disabled, CycleOutcome::Disabled);
    assert_eq!(magpie.requests().len(), 0);

    // 2. Enable, start an in-flight exchange, disable while waiting -> CancelledDisabled.
    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();

    let runner_off = Arc::clone(&runner);
    let inflight_off = tokio::spawn(async move {
        runner_off
            .run_pair_exchange(&ExchangeSpec {
                occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
                participants: vec!["alpha".into(), "beta".into()],
                cause: "mid_flight_off".into(),
                topic: "tea".into(),
                caused_by_event_id: None,
                made_from: Vec::new(),
                trust_grade: TrustGrade::External,
            })
            .await
    });
    wait_for_requests(&magpie, 1).await;
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, false, Some("2026-12-01T09:05:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    release_off.send(()).unwrap();
    assert_eq!(
        inflight_off.await.unwrap().unwrap(),
        ExchangeOutcome::CancelledDisabled
    );

    // 3. Re-enable, start in-flight exchange, toggle OFF -> ON -> CancelledStaleGeneration.
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-02T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    let runner_stale = Arc::clone(&runner);
    let inflight_stale = tokio::spawn(async move {
        runner_stale
            .run_pair_exchange(&ExchangeSpec {
                occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
                participants: vec!["alpha".into(), "beta".into()],
                cause: "mid_flight_bounce".into(),
                topic: "coffee".into(),
                caused_by_event_id: None,
                made_from: Vec::new(),
                trust_grade: TrustGrade::External,
            })
            .await
    });
    wait_for_requests(&magpie, 2).await;
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, false, Some("2026-12-02T09:05:00Z"))
        .await
        .unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-05T09:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    release_stale.send(()).unwrap();
    assert_eq!(
        inflight_stale.await.unwrap().unwrap(),
        ExchangeOutcome::CancelledStaleGeneration
    );

    // 4. Missed Day 3 turn after Day 5 reactivation is skipped before any HTTP call.
    let reqs_before_replay = magpie.requests().len();
    let replay = runner
        .run_day_generation(&DaySpec {
            agent: "alpha".into(),
            occurred_at_rfc3339: "2026-12-03T10:00:00Z".into(),
            hint: None,
        })
        .await
        .unwrap();
    assert_eq!(replay, DayOutcome::SkippedReplay);
    assert_eq!(magpie.requests().len(), reqs_before_replay);
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM world.shared_events").await,
        0
    );

    // 5. run_loop executes one Day 5 exchange and stops cleanly on watch shutdown.
    let (stop_tx, stop_rx) = watch::channel(false);
    let schedule = OnceSchedule {
        sent: AtomicBool::new(false),
        plan: CyclePlan {
            exchanges: vec![ExchangeSpec {
                occurred_at_rfc3339: "2026-12-05T10:00:00Z".into(),
                participants: vec!["alpha".into(), "beta".into()],
                cause: "resumed_hello".into(),
                topic: "morning greeting".into(),
                caused_by_event_id: None,
                made_from: Vec::new(),
                trust_grade: TrustGrade::External,
            }],
            days: Vec::new(),
        },
    };
    let loop_runner = Arc::clone(&runner);
    let handle = tokio::spawn(async move {
        loop_runner
            .run_loop(schedule, Duration::from_millis(25), stop_rx)
            .await;
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while count_of(&owner, "SELECT count(*) FROM world.shared_events").await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM world.shared_events").await,
        1
    );
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM memory.friendships").await,
        1
    );
}

struct BounceSchedule {
    owner_store: OwnerStore,
    done: Arc<tokio::sync::Notify>,
    after_cycle: Arc<tokio::sync::Notify>,
    sent: AtomicBool,
    plan: CyclePlan,
}

impl ScheduleSource for BounceSchedule {
    async fn next_cycle(&mut self, _now: DateTime<Utc>, _state: &EngineState) -> Option<CyclePlan> {
        if self.sent.swap(true, Ordering::SeqCst) {
            self.after_cycle.notify_one();
            return None;
        }
        let mut oc = self.owner_store.client().await.unwrap();
        let otx = oc.transaction().await.unwrap();
        switch::set_enabled(&otx, false, Some("2026-12-02T08:05:00Z"))
            .await
            .unwrap();
        switch::set_enabled(&otx, true, Some("2026-12-02T08:10:00Z"))
            .await
            .unwrap();
        otx.commit().await.unwrap();
        self.done.notify_one();
        Some(self.plan.clone())
    }
}

struct HangingSchedule(Arc<tokio::sync::Notify>);

impl ScheduleSource for HangingSchedule {
    async fn next_cycle(&mut self, _now: DateTime<Utc>, _state: &EngineState) -> Option<CyclePlan> {
        self.0.notify_one();
        std::future::pending::<Option<CyclePlan>>().await
    }
}

#[tokio::test]
async fn run_cycle_pins_generation_across_steps_and_pending_schedule_stops_promptly() {
    let (db, owner) = open_owner("world_runner_cycle_gen_and_stop").await;
    seed_agents(
        &owner,
        &[
            ("alpha", "Alpha", "Botany", "Calm."),
            ("beta", "Beta", "Transit", "Direct."),
        ],
    )
    .await;
    let (owner_store, app_store) = stores(&db).await;

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();

    let (release_step1, gate_step1) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(
            vec![
                json!({
                    "summary": "Step 1 reply after generation bounce.",
                    "participant_views": {"alpha": "a", "beta": "b"},
                    "peer_updates": []
                })
                .to_string(),
            ],
            gate_step1,
        ),
        json_reply(json!({
            "cause": "should_not_run",
            "summary": "Step 2 must not run under a newer generation.",
            "detail": "Never committed."
        })),
    ]);
    let runner = Arc::new(runner_for(owner_store.clone(), app_store, &magpie));

    // Toggle OFF -> ON while step 1 is in flight with resumed_at before step 2's timestamp.
    // The whole cycle must halt on stale generation without dispatching step 2.
    let cycle_runner = Arc::clone(&runner);
    let cycle_task = tokio::spawn(async move {
        cycle_runner
            .run_cycle(&CyclePlan {
                exchanges: vec![ExchangeSpec {
                    occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
                    participants: vec!["alpha".into(), "beta".into()],
                    cause: "cycle_step_1".into(),
                    topic: "tea".into(),
                    caused_by_event_id: None,
                    made_from: Vec::new(),
                    trust_grade: TrustGrade::External,
                }],
                days: vec![DaySpec {
                    agent: "alpha".into(),
                    occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
                    hint: None,
                }],
            })
            .await
    });
    wait_for_requests(&magpie, 1).await;
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, false, Some("2026-12-01T09:05:00Z"))
        .await
        .unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-02T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    release_step1.send(()).unwrap();
    let outcome = cycle_task.await.unwrap().unwrap();
    assert_eq!(
        outcome,
        CycleOutcome::Completed {
            exchanges: vec![ExchangeOutcome::CancelledStaleGeneration],
            days: Vec::new(),
            halted_by_switch: true,
        }
    );
    assert_eq!(magpie.requests().len(), 1);
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM world.shared_events").await,
        0
    );

    // Bouncing World OFF -> ON between generation capture and step dispatch skips the cycle
    // before any model request is sent (even when the step timestamp is after resumed_at).
    let bounce_done = Arc::new(tokio::sync::Notify::new());
    let bounce_after_cycle = Arc::new(tokio::sync::Notify::new());
    let (bounce_stop_tx, bounce_stop_rx) = watch::channel(false);
    let bounce_runner = Arc::clone(&runner);
    let bounce_schedule = BounceSchedule {
        owner_store,
        done: Arc::clone(&bounce_done),
        after_cycle: Arc::clone(&bounce_after_cycle),
        sent: AtomicBool::new(false),
        plan: CyclePlan {
            exchanges: Vec::new(),
            days: vec![DaySpec {
                agent: "alpha".into(),
                occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
                hint: None,
            }],
        },
    };
    let bounce_handle = tokio::spawn(async move {
        bounce_runner
            .run_loop(bounce_schedule, Duration::from_millis(25), bounce_stop_rx)
            .await;
    });
    tokio::time::timeout(Duration::from_secs(2), bounce_done.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), bounce_after_cycle.notified())
        .await
        .unwrap();
    bounce_stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), bounce_handle)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(magpie.requests().len(), 1);
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM world.shared_events").await,
        0
    );

    // Shutdown interrupts a pending ScheduleSource::next_cycle await promptly.
    let entered = Arc::new(tokio::sync::Notify::new());
    let (stop_tx, stop_rx) = watch::channel(false);
    let loop_runner = Arc::clone(&runner);
    let schedule = HangingSchedule(Arc::clone(&entered));
    let handle = tokio::spawn(async move {
        loop_runner
            .run_loop(schedule, Duration::from_millis(25), stop_rx)
            .await;
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn friendship_or_observation_changed_mid_flight_cancels_commit_and_what_was_committed_stays()
{
    let (db, owner) = open_owner("world_runner_stale_source").await;
    seed_agents(
        &owner,
        &[
            ("alpha", "Alpha", "Botany", "Warm."),
            ("beta", "Beta", "Transit", "Direct."),
        ],
    )
    .await;
    let (owner_store, app_store) = stores(&db).await;

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();

    let (release_pair, gate_pair) = mpsc::channel();
    let (release_day, gate_day) = mpsc::channel();
    let magpie = Magpie::start(vec![
        json_reply(json!({
            "summary": "Initial cafe sketching talk.",
            "participant_views": {"alpha": "Met beta at the cafe.", "beta": "Brief chat."},
            "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "Old cafe note."}]
        })),
        json_reply(json!({
            "summary": "Independent second walk.",
            "participant_views": {"alpha": "Walked near the pier.", "beta": "Brief walk."},
            "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "Second independent outing."}]
        })),
        Reply::Gated(
            vec![
                json!({
                    "summary": "Follow-up overtaken by another meeting.",
                    "participant_views": {"alpha": "Continued pier talk.", "beta": "Okay."},
                    "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "Built on the second outing alone."}]
                })
                .to_string(),
            ],
            gate_pair,
        ),
        json_reply(json!({
            "summary": "Committed follow-up citing the chance meeting.",
            "participant_views": {"alpha": "Talked of the chance meeting.", "beta": "Okay."},
            "peer_updates": [{"agent_id": "alpha", "peer_agent_id": "beta", "effect": "closer", "note": "Echoed the chance meeting."}]
        })),
        json_reply(json!({
            "summary": "Rain on the canal.",
            "participant_views": {"alpha": "Saw rain on the canal.", "beta": "Saw rain."},
            "peer_updates": []
        })),
        Reply::Gated(
            vec![
                json!({
                    "cause": "stale_reflection",
                    "summary": "Should not commit after a newer event.",
                    "detail": "Knows of the rain alone.",
                    "made_from": []
                })
                .to_string(),
            ],
            gate_day,
        ),
    ]);
    let runner = Arc::new(runner_for(owner_store, app_store.clone(), &magpie));

    // Seed day-1 exchange creating alpha -> beta friendship (note: "Old cafe note.").
    let day1 = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into()],
            cause: "day1_cafe".into(),
            topic: "sketching".into(),
            caused_by_event_id: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
        })
        .await
        .unwrap();
    assert!(matches!(day1, ExchangeOutcome::Committed { .. }));

    // Independent day-2 exchange (made_from: []) omits prior note text and advances stance to Warm.
    let day2 = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-01T15:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into()],
            cause: "day2_pier".into(),
            topic: "pier walk".into(),
            caused_by_event_id: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
        })
        .await
        .unwrap();
    let day2_ev = match day2 {
        ExchangeOutcome::Committed { result, .. } => result.event.event_id,
        other => panic!("expected Committed day2, got {other:?}"),
    };
    assert!(
        !magpie.requests()[1].body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("Old cafe note.")
    );
    let warm_check = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            stances::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.peer_agent_id == "beta")
        .unwrap();
    assert_eq!(warm_check.stance, Stance::Warm);
    assert_eq!(warm_check.direct_event_count, 2);

    // Explicitly citing day-2 in made_from includes its note; another meeting of the two mid-flight
    // cancels commit via snapshot revalidation.
    let day2_ref = events::event_source_ref(day2_ev, 1);
    let pair_runner = Arc::clone(&runner);
    let inflight_pair = tokio::spawn(async move {
        pair_runner
            .run_pair_exchange(&ExchangeSpec {
                occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
                participants: vec!["alpha".into(), "beta".into()],
                cause: "day2_followup".into(),
                topic: "follow up".into(),
                caused_by_event_id: None,
                made_from: vec![day2_ref],
                trust_grade: TrustGrade::External,
            })
            .await
    });
    wait_for_requests(&magpie, 3).await;
    assert!(
        magpie.requests()[2].body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("Second independent outing.")
    );
    let wtx = oc.transaction().await.unwrap();
    let meeting = NewEvent {
        event_id: None,
        kind: EventKind::PrivateExchange,
        occurred_at_rfc3339: "2026-12-02T09:05:00Z".into(),
        participants: vec!["alpha".into(), "beta".into()],
        cause: "chance_meeting".into(),
        caused_by_event_id: None,
        summary: "Met again by chance.".into(),
        outcome: Some(PrivateExchangeOutcome {
            summary: "Met again by chance.".into(),
            agreement: None,
            mood_shift: None,
            tags: Vec::new(),
        }),
        made_from: Vec::new(),
        trust_grade: TrustGrade::External,
        participant_views: BTreeMap::from([
            ("alpha".into(), "Ran into beta.".into()),
            ("beta".into(), "Ran into alpha.".into()),
        ]),
    };
    let update = PeerUpdate {
        agent_id: "alpha".into(),
        peer_agent_id: "beta".into(),
        effect: Effect::Closer,
        note: "Met again at the pier.".into(),
    };
    let met = friendships::record_private_exchange(&wtx, None, &meeting, &[update])
        .await
        .unwrap()
        .event;
    wtx.commit().await.unwrap();
    release_pair.send(()).unwrap();
    assert_eq!(
        inflight_pair.await.unwrap().unwrap(),
        ExchangeOutcome::CancelledStaleSource
    );

    // Citing the latest meeting in made_from includes its note and commits. All of it stays, and the
    // follow-up adds no cause of its own.
    let followup = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-02T11:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into()],
            cause: "meeting_followup".into(),
            topic: "follow up".into(),
            caused_by_event_id: None,
            made_from: vec![events::event_source_ref(met.event_id, met.revision)],
            trust_grade: TrustGrade::External,
        })
        .await
        .unwrap();
    assert!(matches!(followup, ExchangeOutcome::Committed { .. }));
    assert!(
        magpie.requests()[3].body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("Met again at the pier.")
    );
    let alpha_beta = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            stances::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.peer_agent_id == "beta")
        .unwrap();
    assert_eq!(alpha_beta.stance, Stance::Warm);
    assert_eq!(alpha_beta.direct_event_count, 3);
    assert_eq!(alpha_beta.note, "Echoed the chance meeting.");

    // Repeat for day_generation when the agent lives through something else mid-flight (made_from: []).
    let rain = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-03T09:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into()],
            cause: "day3_rain".into(),
            topic: "rain".into(),
            caused_by_event_id: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
        })
        .await
        .unwrap();
    assert!(matches!(rain, ExchangeOutcome::Committed { .. }));
    let day_runner = Arc::clone(&runner);
    let inflight_day = tokio::spawn(async move {
        day_runner
            .run_day_generation(&DaySpec {
                agent: "alpha".into(),
                occurred_at_rfc3339: "2026-12-04T09:00:00Z".into(),
                hint: None,
            })
            .await
    });
    wait_for_requests(&magpie, 6).await;
    let wtx = oc.transaction().await.unwrap();
    let walk = NewEvent {
        kind: EventKind::Event,
        occurred_at_rfc3339: "2026-12-04T09:05:00Z".into(),
        participants: vec!["alpha".into()],
        cause: "walk".into(),
        summary: "Alpha went for a walk.".into(),
        outcome: None,
        participant_views: BTreeMap::from([("alpha".into(), "Went for a walk.".into())]),
        ..meeting
    };
    events::commit_event(&wtx, &walk).await.unwrap();
    wtx.commit().await.unwrap();
    release_day.send(()).unwrap();
    assert_eq!(
        inflight_day.await.unwrap().unwrap(),
        DayOutcome::CancelledStaleSource
    );
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM world.shared_events WHERE state = 'active'"
        )
        .await,
        6
    );
}
