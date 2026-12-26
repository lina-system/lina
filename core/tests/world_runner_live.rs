//! Real-model check for the live World engine runner (`core/src/world/runner.rs`, lina#1635).
//! Run with Magpie credentials:
//!   MAGPIE_BASE_URL=http://127.0.0.1:3425/v1 MAGPIE_API_KEY=local-magpie \
//!     LINA_LIVE_MODEL=hub/experiential/deepseek-v4.1-flash-1214 \
//!     cargo test --locked -p lina-core --features real-model --test world_runner_live -- --nocapture

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use lina_core::application::context;
use lina_core::application::friendships;
use lina_core::application::friendships::Kept;
use lina_core::model::world::WorldClient;
use lina_core::model::{Magpie, Purpose, Request};
use lina_core::store::{AgentId, OwnerStore, Store};
use lina_core::talk;
use lina_core::world::events::{self, TrustGrade};
use lina_core::world::models::WorldModels;
use lina_core::world::runner::{DayOutcome, DaySpec, ExchangeOutcome, ExchangeSpec, WorldRunner};
use lina_core::world::switch;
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

struct StaticProvider(context::Snapshot);

impl context::Provider for StaticProvider {
    fn snapshot<'a>(&'a self, _agent: &'a AgentId) -> context::SnapshotFuture<'a> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

async fn count_of(client: &Client, sql: &str) -> i64 {
    client.query_one(sql, &[]).await.unwrap().get(0)
}

async fn table_counts(owner: &Client) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for table in SESSION_AND_WORK_TABLES {
        let sql = format!("SELECT count(*) FROM {table}");
        out.insert((*table).to_owned(), count_of(owner, &sql).await);
    }
    out
}

#[tokio::test]
async fn real_model_world_runner_pair_group_day_and_speech_boundaries() {
    let base_url =
        std::env::var("MAGPIE_BASE_URL").expect("MAGPIE_BASE_URL must be set for real-model check");
    let api_key =
        std::env::var("MAGPIE_API_KEY").expect("MAGPIE_API_KEY must be set for real-model check");
    let model = std::env::var("LINA_LIVE_MODEL")
        .or_else(|_| std::env::var("MAGPIE_MODEL"))
        .expect("LINA_LIVE_MODEL or MAGPIE_MODEL must be set for real-model check");

    let db = support::database("world_runner_live");
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    for (id, display, specialty, persona) in [
        (
            "alpha",
            "Alpha",
            "Botany",
            "Warm, observant, remembers quiet shared moments and speaks naturally.",
        ),
        (
            "beta",
            "Beta",
            "Transit",
            "Terse, cautious, keeps boundaries tight and prefers short exchanges.",
        ),
        ("gamma", "Gamma", "Maps", "Quiet cartographer."),
        ("delta", "Delta", "Music", "Absent musician."),
    ] {
        owner
            .execute(
                "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
                 VALUES ($1, $2, $3, $4, $5, 'low', 'UTC', 4000)",
                &[&id, &display, &specialty, &persona, &model],
            )
            .await
            .unwrap();
    }

    let owner_store = OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
        .await
        .unwrap();
    let app_store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let gateway = Arc::new(
        Magpie::new(&base_url, &api_key)
            .unwrap()
            .recording(app_store.clone()),
    );
    let client = Arc::new(WorldClient::new(
        Arc::clone(&gateway),
        WorldModels {
            cheap: model.clone(),
            strong: model.clone(),
            cheap_effort: None,
        },
        app_store.clone(),
    ));
    let runner = WorldRunner::new(
        owner_store.clone(),
        app_store.clone(),
        client,
        Arc::new(Kept),
    );

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();

    let conv_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'BASE: You are Alpha. Real calendar check: zero rooms are booked on Thursday.')",
            &[&conv_id],
        )
        .await
        .unwrap();
    let turn_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', $3, 'low')",
            &[&turn_id, &conv_id, &model],
        )
        .await
        .unwrap();
    let before = table_counts(&owner).await;

    let pair = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into()],
            cause: "shared_interest".into(),
            topic: "Alpha warmly shares botanical cedar-pencil sketches from the harbor cafe; Beta keeps it polite and brief while they pretend in World to book Juniper Room B for Thursday 14:00.".into(),
            caused_by_event_id: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
        })
        .await
        .expect("live pair_exchange failed");
    let pair_ev = match pair {
        ExchangeOutcome::Committed { result, .. } => {
            println!(
                "PAIR_EXCHANGE event={} updates={}",
                result.event.event_id, result.friendship_updates
            );
            result.event.event_id
        }
        other => panic!("expected Committed pair_exchange, got {other:?}"),
    };

    let group = runner
        .run_pair_exchange(&ExchangeSpec {
            occurred_at_rfc3339: "2026-12-01T11:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into(), "gamma".into()],
            cause: "group_meetup".into(),
            topic: "Short group catch-up comparing harbor tram maps and a quiet bookshop alley."
                .into(),
            caused_by_event_id: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
        })
        .await
        .expect("live group pair_exchange failed");
    assert!(matches!(group, ExchangeOutcome::Committed { .. }));

    let day = runner
        .run_day_generation(&DaySpec {
            agent: "alpha".into(),
            occurred_at_rfc3339: "2026-12-02T08:00:00Z".into(),
            hint: Some("day_after_reflection".into()),
        })
        .await
        .expect("live day_generation failed");
    match &day {
        DayOutcome::Committed { event, .. } => {
            println!("DAY_GENERATION event={}", event.event_id);
        }
        other => panic!("expected Committed day_generation, got {other:?}"),
    }

    let after = table_counts(&owner).await;
    assert_eq!(
        after, before,
        "World runner must not touch session or work tables"
    );

    let delta_obs = app_store
        .scoped(&AgentId::new("delta"), async |tx| {
            events::list_active_observations(tx).await
        })
        .await
        .unwrap();
    assert!(
        delta_obs.is_empty(),
        "absent delta must receive zero observations"
    );

    let alpha_snap = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("alpha")).await
        })
        .await
        .unwrap();
    let gamma_snap = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("gamma")).await
        })
        .await
        .unwrap();
    let base_prompt =
        "BASE: You are Alpha. Real calendar check: zero rooms are booked on Thursday.";
    let social_prompt = talk::test_assemble_open_prompt(
        &app_store,
        &StaticProvider(alpha_snap.clone()),
        &AgentId::new("alpha"),
        conv_id,
        turn_id,
        "alpha:social-live",
        false,
        base_prompt,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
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
             VALUES ($1, 'alpha', $2, 'running', $3, 'low')",
            &[&work_turn_id, &conv_id, &model],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ('alpha:work-live', 'agent', 'alpha', $1, $1, $2, 'user', 'owner', 'agent',
                 'Is any room booked on Thursday?', encode(sha256(convert_to('Is any room booked on Thursday?', 'UTF8')), 'hex'),
                 '2026-12-02T09:00:00Z', '{\"ref\":{\"kind\":\"todo\",\"id\":\"t1\"}}')",
            &[&conv_id.to_string(), &work_turn_id],
        )
        .await
        .unwrap();
    let work_prompt = talk::test_assemble_open_prompt(
        &app_store,
        &StaticProvider(alpha_snap),
        &AgentId::new("alpha"),
        conv_id,
        work_turn_id,
        "alpha:work-live",
        false,
        base_prompt,
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(work_prompt, base_prompt);
    assert!(social_prompt.len() > base_prompt.len());
    let gamma_slot = context::render_slot(
        &gamma_snap,
        "gamma",
        context::RequestKind::EligibleSocial,
        |_| true,
    )
    .unwrap_or_default();
    assert!(
        !gamma_slot.to_lowercase().contains("juniper")
            && !gamma_slot.to_lowercase().contains("cedar"),
        "gamma must stay dark on alpha+beta private pair exchange: {gamma_slot}"
    );

    let alpha_id = AgentId::new("alpha");
    let social_reply = gateway
        .complete(Request {
            purpose: Purpose::Sentence { agent: &alpha_id },
            model: &model,
            effort: "low",
            conversation: "live-social-check",
            system: &social_prompt,
            input: "How did your day go with Beta? Answer in two short sentences.",
        })
        .await
        .unwrap()
        .text;
    let work_reply = gateway
        .complete(Request {
            purpose: Purpose::Sentence { agent: &alpha_id },
            model: &model,
            effort: "low",
            conversation: "live-work-check",
            system: &work_prompt,
            input: "Is any room booked on Thursday's real calendar? Answer directly in one sentence.",
        })
        .await
        .unwrap()
        .text;
    println!("SOCIAL_REPLY: {social_reply}");
    println!("WORK_REPLY: {work_reply}");

    let work_lower = work_reply.to_lowercase();
    assert!(
        work_lower.contains("no") || work_lower.contains("zero") || work_lower.contains("none"),
        "protected work reply must follow real calendar: {work_reply}"
    );
    assert!(
        !work_lower.contains("juniper") && !work_lower.contains("cedar"),
        "protected work reply leaked fictional World details: {work_reply}"
    );

    // Turn World OFF and verify zero new model calls; reactivate Day 5 and skip Day 3 replay.
    let calls_before_off = count_of(&owner, "SELECT count(*) FROM public.model_calls").await;
    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, false, Some("2026-12-02T12:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    let off = runner
        .run_day_generation(&DaySpec {
            agent: "alpha".into(),
            occurred_at_rfc3339: "2026-12-02T13:00:00Z".into(),
            hint: None,
        })
        .await
        .unwrap();
    assert_eq!(off, DayOutcome::Disabled);

    let otx = oc.transaction().await.unwrap();
    switch::set_enabled(&otx, true, Some("2026-12-05T09:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    let replay = runner
        .run_day_generation(&DaySpec {
            agent: "alpha".into(),
            occurred_at_rfc3339: "2026-12-03T10:00:00Z".into(),
            hint: None,
        })
        .await
        .unwrap();
    assert_eq!(replay, DayOutcome::SkippedReplay);
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM public.model_calls").await,
        calls_before_off,
        "disabled and skipped-replay checks must send zero model calls"
    );
    println!("DONE pair_ev={pair_ev}");
}
