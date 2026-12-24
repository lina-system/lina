//! Directional agent friendships, group exchanges without sessions/transcripts, work/calendar
//! separation, Timeline post reading, and World off/restart/no-replay guarantees (lina#1635).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use lina_core::goals;
use lina_core::memory::interpretations::{self, NewInterpretation};
use lina_core::platform::outgoing::dispatch;
use lina_core::store::{AgentId, OwnerStore, Store, StoreError};
use lina_core::talk;
use lina_core::world::bonds::{self, AffectionStep, BondEventInput, MoodName, OWNER_PERSON_ID};
use lina_core::world::context::{self, FictionOrigin, RequestKind};
use lina_core::world::events::{
    self, EventCorrection, EventKind, NewEvent, PrivateExchangeOutcome, TrustGrade,
};
use lina_core::world::friendships::{
    self, Effect, HeardSignal, PeerUpdate, PostReadSignal, SourceKind, Stance,
};
use lina_core::world::read;
use serde_json::Value;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

fn pg_err<T: std::fmt::Debug>(res: Result<T, StoreError>) -> Result<T, tokio_postgres::Error> {
    res.map_err(|e| match e {
        StoreError::Postgres(p) => p,
        other => panic!("expected postgres error, got {other:?}"),
    })
}

async fn stores(db: &support::Database) -> (OwnerStore, Store) {
    let owner_cfg: tokio_postgres::Config = db.owner_dsn().parse().unwrap();
    let owner_store = OwnerStore::connect(owner_cfg, 2).await.unwrap();
    let app_store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    (owner_store, app_store)
}

async fn seed_agents(owner: &Client, names: &[&str]) {
    for name in names {
        let display = format!("Agent {name}");
        owner
            .execute(
                "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
                 VALUES ($1, $2, 'General', 'Plain speaker.', 'test-model', 'medium', 'UTC', 4000)
                 ON CONFLICT (agent_id) DO NOTHING",
                &[name, &display],
            )
            .await
            .unwrap();
    }
}

/// What the core resolves about the person and the agents, read the way its domains read them. The time of an agent's
/// last message is no part of its identity, so it is left out.
async fn identities(store: &Store, agents: &[&str]) -> Vec<String> {
    let (person, listed) = store
        .shared(async |tx| Ok((read::person(tx).await?, read::agents(tx).await?)))
        .await
        .unwrap();
    let listed: Vec<_> = listed
        .iter()
        .map(|a| {
            (
                &a.id,
                &a.name,
                &a.specialty,
                &a.model,
                &a.reasoning_effort,
                &a.color,
            )
        })
        .collect();
    let mut found = vec![format!("{person:?}"), format!("{listed:?}")];
    for id in agents {
        let agent = AgentId::new(*id);
        let row = store
            .scoped(&agent, async |tx| read::agent(tx, &agent).await)
            .await
            .unwrap()
            .unwrap();
        found.push(format!(
            "{id}: {} | {} | {} | {}",
            row.get::<_, &str>("display_name"),
            row.get::<_, &str>("specialty"),
            row.get::<_, &str>("persona"),
            row.get::<_, &str>("timezone"),
        ));
    }
    found
}

async fn seed_person_card(owner: &Client, agent: &str, text: &str) {
    let slug = format!("person:owner@{agent}");
    owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person, compiled_at)
             VALUES ($1, $2, 'person', $1, $3, 'owner', '2026-12-01T08:00:00Z')
             ON CONFLICT (slug) DO NOTHING",
            &[&slug, &agent, &text],
        )
        .await
        .unwrap();
}

async fn table_counts(owner: &Client, tables: &[&str]) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for table in tables {
        let sql = format!("SELECT count(*) FROM {table}");
        out.insert((*table).to_owned(), count_of(owner, &sql, &[]).await);
    }
    out
}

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

fn exchange(
    occurred_at: &str,
    participants: &[&str],
    cause: &str,
    summary: &str,
    agreement: Option<&str>,
    views: &[(&str, &str)],
) -> NewEvent {
    NewEvent {
        event_id: None,
        kind: EventKind::PrivateExchange,
        occurred_at_rfc3339: occurred_at.to_owned(),
        participants: participants.iter().map(|s| (*s).to_owned()).collect(),
        cause: cause.to_owned(),
        caused_by_event_id: None,
        summary: summary.to_owned(),
        outcome: Some(PrivateExchangeOutcome {
            summary: summary.to_owned(),
            agreement: agreement.map(str::to_owned),
            mood_shift: Some("settled".to_owned()),
            tags: vec!["social".to_owned()],
        }),
        made_from: Vec::new(),
        trust_grade: TrustGrade::External,
        participant_views: views
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

fn update(agent: &str, peer: &str, effect: Effect, note: &str) -> PeerUpdate {
    PeerUpdate {
        agent_id: agent.to_owned(),
        peer_agent_id: peer.to_owned(),
        effect,
        note: note.to_owned(),
    }
}

#[tokio::test]
async fn pair_and_group_exchanges_leave_only_world_state_and_keep_absent_agents_dark() {
    let (db, owner) = open_owner("world_friendships_pair_and_group").await;
    seed_agents(&owner, &["alpha", "beta", "gamma", "delta"]).await;
    let (owner_store, app_store) = stores(&db).await;
    let before = table_counts(&owner, SESSION_AND_WORK_TABLES).await;

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    let state = friendships::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    assert!(state.enabled);

    let pair = friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-01T09:00:00Z",
            &["alpha", "beta"],
            "shared_interest",
            "Discussed field-guide sketching over tea.",
            None,
            &[
                ("alpha", "Alpha noted beta enjoys botanical sketches."),
                ("beta", "Beta felt the chat was brief and polite."),
            ],
        ),
        &[
            update(
                "alpha",
                "beta",
                Effect::Closer,
                "Easy talk about sketching.",
            ),
            update("beta", "alpha", Effect::Neutral, "Polite brief catch-up."),
        ],
    )
    .await
    .unwrap();
    check! { pair.friendship_updates => 2; }

    // Group exchange (3 participants: alpha, beta, gamma; delta absent). Only alpha->gamma and
    // beta->gamma updates are supplied; gamma->alpha is intentionally omitted and must not appear.
    let group = friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-01T11:00:00Z",
            &["alpha", "beta", "gamma"],
            "group_meetup",
            "Group exchanged notes about quiet bookshops.",
            None,
            &[
                ("alpha", "Alpha remembers gamma recommending an alley shop."),
                ("beta", "Beta remembers laughing about the rainy tram."),
                (
                    "gamma",
                    "Gamma remembers two colleagues arguing gently over maps.",
                ),
            ],
        ),
        &[
            update(
                "alpha",
                "gamma",
                Effect::Closer,
                "Liked gamma's bookshop tip.",
            ),
            update(
                "beta",
                "gamma",
                Effect::Cooler,
                "Felt talked over on transit.",
            ),
        ],
    )
    .await
    .unwrap();
    check! { group.friendship_updates => 2; }
    otx.commit().await.unwrap();

    // No session, room, transcript, summary, goal, to-do, approval, or outgoing row exists.
    let after = table_counts(&owner, SESSION_AND_WORK_TABLES).await;
    check! { after => before; }

    // Neither table holds transcript/session/room/score columns.
    let forbidden_cols = query_strs(
        &owner,
        "SELECT table_name || '.' || column_name
         FROM information_schema.columns
         WHERE table_schema = 'world'
           AND table_name IN ('friendships', 'friendship_events', 'shared_events')
           AND column_name IN ('transcript', 'messages', 'conversation_id', 'room_id', 'score', 'weight')",
    )
    .await;
    check! { forbidden_cols.is_empty() => true; }

    // Owner/app role cannot write friendships or open shared_events, and origin stays 'world'.
    let alpha_sql = agent(&db, "alpha").await;
    refused! { &alpha_sql, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT * FROM world.shared_events";
        "SELECT * FROM world.engine_state";
        "INSERT INTO world.friendships (agent_id, peer_agent_id) VALUES ('alpha', 'delta')";
        "UPDATE world.friendships SET stance = 'warm'";
        "DELETE FROM world.friendship_events";
        "SELECT world.set_enabled(false, now())";
    }
    refused! { &owner, SqlState::CHECK_VIOLATION =>
        "UPDATE world.friendships SET origin = 'real'";
        "UPDATE world.friendship_events SET origin = 'real'";
        "SELECT world.record_private_exchange(NULL, NULL, '2026-12-01T12:00:00Z', ARRAY['alpha','beta'], 'c', NULL, 's', '{\"summary\":\"ok\"}', '{}', 'external', '{\"alpha\":\"a\",\"beta\":\"b\"}', '[{\"agent_id\":\"alpha\",\"peer_agent_id\":\"beta\",\"effect\":\"closer\",\"note\":\"hi\",\"transcript\":[\"a: hi\"]}]')";
        "SELECT world.record_private_exchange(NULL, NULL, '2026-12-01T12:00:00Z', ARRAY['alpha','beta'], 'c', NULL, 's', '{\"summary\":\"ok\"}', '{}', 'external', '{\"alpha\":\"a\",\"beta\":\"b\"}', '[{\"agent_id\":\"alpha\",\"peer_agent_id\":\"beta\",\"effect\":\"closer\",\"note\":\"hi\",\"score\":1}]')";
    }

    // Per-agent RLS isolates friendships, and absent delta learns nothing.
    let alpha_fs = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap();
    let beta_fs = app_store
        .scoped(&AgentId::new("beta"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap();
    let gamma_fs = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap();
    let delta_fs = app_store
        .scoped(&AgentId::new("delta"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap();
    let delta_obs = app_store
        .scoped(&AgentId::new("delta"), async |tx| {
            events::list_active_observations(tx).await
        })
        .await
        .unwrap();
    check! {
        alpha_fs.iter().map(|f| (f.peer_agent_id.as_str(), f.stance)).collect::<Vec<_>>()
            => vec![("beta", Stance::Familiar), ("gamma", Stance::Familiar)];
        beta_fs.iter().map(|f| (f.peer_agent_id.as_str(), f.stance)).collect::<Vec<_>>()
            => vec![("alpha", Stance::Acquaintance), ("gamma", Stance::Guarded)];
        gamma_fs.is_empty() => true;
        delta_fs.is_empty() => true;
        delta_obs.is_empty() => true;
    }

    // Context slot surfaces directional friendships on EligibleSocial only, event recall on
    // SameAgentGoal only, and nothing on ProtectedWork/Worker/OtherAgent.
    let alpha_snap = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("alpha")).await
        })
        .await
        .unwrap();
    let beta_snap = app_store
        .scoped(&AgentId::new("beta"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("beta")).await
        })
        .await
        .unwrap();

    let alpha_social =
        context::render_slot(&alpha_snap, "alpha", RequestKind::EligibleSocial, |_| true).unwrap();
    assert!(alpha_social.contains("Easy talk about sketching."));
    assert!(alpha_social.contains("botanical sketches"));
    assert!(!alpha_social.contains("Polite brief catch-up."));
    assert!(!alpha_social.contains("rainy tram"));

    let beta_social =
        context::render_slot(&beta_snap, "beta", RequestKind::EligibleSocial, |_| true).unwrap();
    assert!(beta_social.contains("Polite brief catch-up."));
    assert!(beta_social.contains("Felt talked over on transit."));
    assert!(!beta_social.contains("Easy talk about sketching."));

    let alpha_goal =
        context::render_slot(&alpha_snap, "alpha", RequestKind::SameAgentGoal, |_| true).unwrap();
    assert!(alpha_goal.contains("botanical sketches"));
    assert!(!alpha_goal.contains("Easy talk about sketching."));
    assert!(!alpha_goal.contains("With beta (familiar)"));

    for req in [
        RequestKind::ProtectedWork,
        RequestKind::Worker,
        RequestKind::OtherAgent,
    ] {
        assert_eq!(
            context::render_slot(&alpha_snap, "alpha", req, |_| true),
            None
        );
    }
    assert_eq!(
        context::render_slot(&alpha_snap, "delta", RequestKind::EligibleSocial, |_| true),
        None
    );
}

#[tokio::test]
async fn asymmetric_two_sided_updates_never_copy_and_respect_fake_clock() {
    let (db, owner) = open_owner("world_friendships_asymmetric").await;
    seed_agents(&owner, &["alpha", "beta"]).await;
    seed_person_card(&owner, "alpha", "Owner keeps mornings quiet.").await;
    let person_before: Value = one(
        &owner,
        "SELECT jsonb_agg(to_jsonb(p)) FROM memory.pages AS p WHERE slug = 'person:owner@alpha'",
        &[],
    )
    .await;

    let (owner_store, app_store) = stores(&db).await;
    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    let state = friendships::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();

    friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-01T10:00:00Z",
            &["alpha", "beta"],
            "coffee_chat",
            "Talked about roasting beans.",
            None,
            &[
                ("alpha", "Thought beta was thoughtful."),
                ("beta", "Thought alpha interrupted twice."),
            ],
        ),
        &[
            update("alpha", "beta", Effect::Closer, "Thoughtful conversation."),
            update("beta", "alpha", Effect::Cooler, "Interrupted twice."),
        ],
    )
    .await
    .unwrap();

    // Fake clock advances to day 2; only alpha's side experiences a positive second event.
    friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-02T15:00:00Z",
            &["alpha", "beta"],
            "book_note",
            "Beta lent alpha a paperback.",
            None,
            &[
                ("alpha", "Appreciated the book recommendation."),
                ("beta", "Dropped off a spare paperback."),
            ],
        ),
        &[update(
            "alpha",
            "beta",
            Effect::Closer,
            "Lent a paperback worth reading.",
        )],
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    let alpha_row = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    let beta_row = app_store
        .scoped(&AgentId::new("beta"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();

    check! {
        alpha_row.stance => Stance::Warm;
        alpha_row.direct_event_count => 2;
        alpha_row.revision => 2;
        alpha_row.origin => FictionOrigin::World;
        beta_row.stance => Stance::Guarded;
        beta_row.direct_event_count => 1;
        beta_row.revision => 1;
        beta_row.origin => FictionOrigin::World;
    }
    assert_eq!(alpha_row.updated_at, "2026-12-02T15:00:00Z");
    assert_eq!(beta_row.updated_at, "2026-12-01T10:00:00Z");

    // #179 owner relationship card is untouched.
    let person_after: Value = one(
        &owner,
        "SELECT jsonb_agg(to_jsonb(p)) FROM memory.pages AS p WHERE slug = 'person:owner@alpha'",
        &[],
    )
    .await;
    check! { person_after => person_before; }
}

#[tokio::test]
async fn retelling_counts_once_stays_distinct_from_direct_and_withdraws_atomically() {
    let (db, owner) = open_owner("world_friendships_retelling_withdraw").await;
    seed_agents(&owner, &["alpha", "beta", "gamma"]).await;
    let (owner_store, app_store) = stores(&db).await;

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    let state = friendships::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();

    // E1: alpha and beta meet directly.
    let e1 = friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-01T09:00:00Z",
            &["alpha", "beta"],
            "owner_remark",
            "Alpha and beta heard the owner prefers hand-drawn maps.",
            None,
            &[
                ("alpha", "Directly witnessed the map preference."),
                ("beta", "Directly witnessed the map preference."),
            ],
        ),
        &[update(
            "alpha",
            "beta",
            Effect::Closer,
            "Good exchange on maps.",
        )],
    )
    .await
    .unwrap();
    let alpha_obs_e1 = e1.event.observation_ids[0];
    let beta_obs_e1 = e1.event.observation_ids[1];

    // Alpha publishes a Timeline post pointing separately to E1 at a distinct publish time.
    let p1 = events::publish_post(
        &otx,
        None,
        e1.event.event_id,
        e1.event.revision,
        "alpha",
        "Sketched a small harbor map today.",
        Some("2026-12-01T14:00:00Z"),
    )
    .await
    .unwrap();

    // Gamma hears about E1 from alpha, again from beta, AND reads alpha's post about E1.
    // All three relay the same single canonical root cause E1.
    let g_from_alpha = friendships::record_heard_signal(
        &otx,
        Some(state.generation),
        &HeardSignal {
            listener_agent: "gamma",
            peer_agent: "alpha",
            source_observation_id: alpha_obs_e1,
            allowed_detail: "Alpha mentioned the owner likes simple maps.",
            effect: Effect::Closer,
            note: "Heard alpha's allowed account.",
            observed_at_rfc3339: Some("2026-12-01T10:00:00Z"),
        },
    )
    .await
    .unwrap();
    let g_from_beta = friendships::record_heard_signal(
        &otx,
        Some(state.generation),
        &HeardSignal {
            listener_agent: "gamma",
            peer_agent: "alpha",
            source_observation_id: beta_obs_e1,
            allowed_detail: "Beta repeated the same map remark.",
            effect: Effect::Closer,
            note: "Heard beta repeat alpha's remark.",
            observed_at_rfc3339: Some("2026-12-01T11:00:00Z"),
        },
    )
    .await
    .unwrap();
    let g_from_post = friendships::record_post_read_signal(
        &otx,
        Some(state.generation),
        &PostReadSignal {
            reader_agent: "gamma",
            post_id: p1,
            effect: Effect::Closer,
            note: "Read alpha's harbor map post.",
            read_at_rfc3339: Some("2026-12-01T14:30:00Z"),
        },
    )
    .await
    .unwrap();

    // Alpha reading beta's future post or another post on E1 would not double-count direct E1.
    let p_beta = events::publish_post(
        &otx,
        None,
        e1.event.event_id,
        e1.event.revision,
        "beta",
        "Maps made the afternoon fly by.",
        Some("2026-12-01T15:00:00Z"),
    )
    .await
    .unwrap();
    friendships::record_post_read_signal(
        &otx,
        Some(state.generation),
        &PostReadSignal {
            reader_agent: "alpha",
            post_id: p_beta,
            effect: Effect::Closer,
            note: "Saw beta's post about the same chat.",
            read_at_rfc3339: Some("2026-12-01T15:10:00Z"),
        },
    )
    .await
    .unwrap();

    // E2: an independent exchange between alpha and gamma raises gamma's cause count to 2 (Warm).
    let e2 = friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-02T09:00:00Z",
            &["alpha", "gamma"],
            "garden_walk",
            "Compared notes on rooftop herbs.",
            None,
            &[
                ("alpha", "Discussed basil with gamma."),
                ("gamma", "Discussed basil with alpha."),
            ],
        ),
        &[update(
            "gamma",
            "alpha",
            Effect::Closer,
            "Good rooftop chat.",
        )],
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    // Indirect account about the person passed on several times counts as ONE cause in memory.
    let interp = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            interpretations::record(
                tx,
                &NewInterpretation {
                    interpretation_id: None,
                    subject_key: "person:owner".to_owned(),
                    observation_ids: vec![g_from_alpha, g_from_beta, g_from_post],
                    text: "Heard secondhand the owner likes hand-drawn maps.".to_owned(),
                    trust_grade: "external".to_owned(),
                    at_rfc3339: Some("2026-12-01T15:20:00Z".to_owned()),
                },
            )
            .await
        })
        .await
        .unwrap();
    check! {
        interp.source_keys => vec![format!("world:event:{}", e1.event.event_id)];
        interp.independent_source_count => 1;
    }

    let gamma_before = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    let alpha_before = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    check! {
        gamma_before.shared_cause_keys.len() => 2;
        gamma_before.direct_event_count => 1;
        gamma_before.indirect_event_count => 1;
        gamma_before.stance => Stance::Warm;
        alpha_before.shared_cause_keys.len() => 1;
        alpha_before.direct_event_count => 1;
        alpha_before.indirect_event_count => 0;
        alpha_before.stance => Stance::Familiar;
    }

    // Rendered recall keeps witnessed, relayed observation, and published post provenance distinct.
    let gamma_snap = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("gamma")).await
        })
        .await
        .unwrap();
    for req in [RequestKind::EligibleSocial, RequestKind::SameAgentGoal] {
        let rendered = context::render_slot(&gamma_snap, "gamma", req, |_| true).unwrap();
        assert!(
            rendered.contains(&format!(
                "[witnessed; source=world:event:{}@1] Discussed basil with alpha.",
                e2.event.event_id
            )),
            "missing witnessed provenance in {req:?}:\n{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "[heard from alpha; source=obs:{alpha_obs_e1}] Alpha mentioned the owner likes simple maps."
            )),
            "missing relayed alpha provenance in {req:?}:\n{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "[heard from beta; source=obs:{beta_obs_e1}] Beta repeated the same map remark."
            )),
            "missing relayed beta provenance in {req:?}:\n{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "[heard from alpha's post; source=post:{p1}] Sketched a small harbor map today."
            )),
            "missing post-read provenance in {req:?}:\n{rendered}"
        );
    }

    // The three accounts side by side: gamma sees a repeated account and its own meeting apart, alpha keeps the
    // original to itself, and only what the person did to alpha moves a bond.
    let social = context::render_slot(&gamma_snap, "gamma", RequestKind::EligibleSocial, |_| true);
    assert!(
        !social
            .unwrap()
            .contains("Directly witnessed the map preference.")
    );
    let at = DateTime::parse_from_rfc3339("2026-12-02T10:00:00Z")
        .unwrap()
        .to_utc();
    let thanks =
        BondEventInput::deriver_reading(bonds::EventKind::Thanks, "maps", at.date_naive(), at);
    app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            bonds::apply(tx, &thanks).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
    for (name, mood) in [
        ("alpha", Some(MoodName::Glad)),
        ("beta", None),
        ("gamma", None),
    ] {
        let id = AgentId::new(name);
        let bond = app_store
            .scoped(&id, async |tx| {
                bonds::read(tx, &id, OWNER_PERSON_ID, at).await
            })
            .await
            .unwrap();
        check! {
            bond.affection => AffectionStep::Steady;
            bond.mood.map(|held| held.name) => mood;
        }
    }

    // Withdrawing E1 atomically scrubs gamma's relayed entries (recomputing from E2 alone) and
    // resets alpha's friendship with beta (built only on E1).
    let otx = oc.transaction().await.unwrap();
    events::withdraw_event(
        &otx,
        e1.event.event_id,
        Some(1),
        Some("2026-12-02T12:00:00Z"),
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    let gamma_after = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    let gamma_events = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_events_for_agent(tx).await
        })
        .await
        .unwrap();
    let alpha_after = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    check! {
        gamma_after.shared_cause_keys => vec![format!("world:event:{}", e2.event.event_id)];
        gamma_after.direct_event_count => 1;
        gamma_after.indirect_event_count => 0;
        gamma_after.stance => Stance::Familiar;
        alpha_after.shared_cause_keys.is_empty() => true;
        alpha_after.direct_event_count => 0;
        alpha_after.indirect_event_count => 0;
        alpha_after.stance => Stance::Acquaintance;
        alpha_after.note => "";
        alpha_after.last_event_id => None;
        alpha_after.last_observation_id => None;
    }
    assert!(
        gamma_events
            .iter()
            .filter(|e| e.event_id == e1.event.event_id)
            .all(|e| e.state == "withdrawn" && e.note.is_empty())
    );

    // Correcting E2 rev 1 -> rev 2 supersedes rev 1 observations and recomputes gamma->alpha.
    let otx = oc.transaction().await.unwrap();
    events::correct_event(
        &otx,
        &EventCorrection {
            event_id: e2.event.event_id,
            expected_revision: 1,
            occurred_at_rfc3339: "2026-12-02T09:00:00Z".to_owned(),
            participants: vec!["alpha".to_owned(), "gamma".to_owned()],
            cause: "garden_walk_corrected".to_owned(),
            summary: "Corrected rooftop chat summary.".to_owned(),
            outcome: Some(PrivateExchangeOutcome {
                summary: "Corrected rooftop chat summary.".to_owned(),
                agreement: None,
                mood_shift: None,
                tags: Vec::new(),
            }),
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([
                ("alpha".to_owned(), "Corrected alpha view.".to_owned()),
                ("gamma".to_owned(), "Corrected gamma view.".to_owned()),
            ]),
            corrected_at_rfc3339: Some("2026-12-02T13:00:00Z".to_owned()),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    let gamma_corrected = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    check! {
        gamma_corrected.stance => Stance::Acquaintance;
        gamma_corrected.direct_event_count => 0;
        gamma_corrected.note => "";
    }
}

#[tokio::test]
async fn shared_work_and_posts_stay_separate_from_work_records_workers_and_calendar() {
    let (db, owner) = open_owner("world_friendships_work_and_calendar").await;
    seed_agents(&owner, &["alpha", "beta", "gamma"]).await;

    // Seed a permitted real calendar record (Room B free; Room A not booked).
    let acc_id: i64 = one(
        &owner,
        "INSERT INTO channels.accounts (channel, key, name) VALUES ('calendar', 'cal-work', 'Work Calendar') RETURNING account_id",
        &[],
    )
    .await;
    let room_id: i64 = one(
        &owner,
        "INSERT INTO channels.rooms (account_id, key, name) VALUES ($1, 'cal-work', 'Work Calendar') RETURNING room_id",
        &[&acc_id],
    )
    .await;
    run(
        &owner,
        "INSERT INTO channels.messages (room_id, key, sender, ts, text, live)
         VALUES ($1, 'evt-room-b', $2, '2026-12-01T08:00:00Z', 'Room B is free at 14:00; Room A is unbooked.', true)",
        &[&room_id, &acc_id],
    )
    .await;

    let calendar_before: Value = one(
        &owner,
        "SELECT jsonb_agg(to_jsonb(m) ORDER BY message_id) FROM channels.messages AS m",
        &[],
    )
    .await;
    let work_tables: Vec<&str> = vec![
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
        "memory.pages",
    ];
    let counts_before = table_counts(&owner, &work_tables).await;

    let secret_marker = "PRIVATE_REASON_XYZ_99";
    let (owner_store, app_store) = stores(&db).await;
    // How each agent stands with the person, which a post and its reading leave as it is.
    let standing = async || {
        let mut held = Vec::new();
        for name in ["alpha", "beta", "gamma"] {
            let agent = AgentId::new(name);
            let at = "2026-12-01T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
            held.push(
                app_store
                    .scoped(&agent, async |tx| {
                        bonds::read(tx, &agent, OWNER_PERSON_ID, at).await
                    })
                    .await
                    .unwrap(),
            );
        }
        held
    };
    let standing_before = standing().await;
    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    let state = friendships::set_enabled(&otx, true, Some("2026-12-01T08:30:00Z"))
        .await
        .unwrap();

    // Shared work fact (allowed fact only).
    friendships::record_shared_work_event(
        &otx,
        Some(state.generation),
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".to_owned(),
            participants: vec!["alpha".to_owned(), "beta".to_owned()],
            cause: "shared_goal_review".to_owned(),
            caused_by_event_id: None,
            summary: "Alpha and beta collaborated on the quarterly checklist.".to_owned(),
            outcome: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([
                (
                    "alpha".to_owned(),
                    "Worked with beta on the checklist.".to_owned(),
                ),
                (
                    "beta".to_owned(),
                    "Worked with alpha on the checklist.".to_owned(),
                ),
            ]),
        },
        &[
            update(
                "alpha",
                "beta",
                Effect::Closer,
                "Clear handoff on the checklist.",
            ),
            update(
                "beta",
                "alpha",
                Effect::Neutral,
                "Wrapped up the checklist.",
            ),
        ],
    )
    .await
    .unwrap();

    // Private exchange agrees they "booked Room A" and carries a private marker.
    let booking = friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-01T10:00:00Z",
            &["alpha", "beta"],
            "room_booking_fiction",
            &format!("Agreed we booked Room A at 14:00 ({secret_marker})."),
            Some("booked Room A at 14:00"),
            &[
                (
                    "alpha",
                    &format!("Agreed we booked Room A ({secret_marker})."),
                ),
                ("beta", "Agreed we booked Room A at 14:00."),
            ],
        ),
        &[update("alpha", "beta", Effect::Closer, secret_marker)],
    )
    .await
    .unwrap();

    // Post published by alpha contains only the public sentence, never the private reason.
    let post_id = events::publish_post(
        &otx,
        None,
        booking.event.event_id,
        booking.event.revision,
        "alpha",
        "Hoping to catch up this afternoon.",
        Some("2026-12-01T11:00:00Z"),
    )
    .await
    .unwrap();

    // Gamma reads alpha's published post — cannot read private event fields, creates no work.
    let published = events::read_published_post(&otx, post_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(published.body, "Hoping to catch up this afternoon.");
    assert!(!published.body.contains(secret_marker));
    assert!(!published.body.contains("Room A"));

    friendships::record_post_read_signal(
        &otx,
        Some(state.generation),
        &PostReadSignal {
            reader_agent: "gamma",
            post_id,
            effect: Effect::Closer,
            note: "Might ask alpha how the afternoon went.",
            read_at_rfc3339: Some("2026-12-01T11:15:00Z"),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    assert_eq!(standing().await, standing_before);
    let bond_events: i64 = one(&owner, "SELECT count(*) FROM world.bond_events", &[]).await;
    assert_eq!(
        bond_events, 0,
        "a post or its reading became an event between agent and person"
    );

    // Self-post read is rejected.
    let otx = oc.transaction().await.unwrap();
    let self_read = friendships::record_post_read_signal(
        &otx,
        Some(state.generation),
        &PostReadSignal {
            reader_agent: "alpha",
            post_id,
            effect: Effect::Closer,
            note: "Self read.",
            read_at_rfc3339: Some("2026-12-01T11:20:00Z"),
        },
    )
    .await;
    check! { err_code(pg_err(self_read)) => SqlState::CHECK_VIOLATION; }
    otx.rollback().await.unwrap();

    // Real calendar and every work/approval/reminder/proof table remain 100% unchanged.
    let calendar_after: Value = one(
        &owner,
        "SELECT jsonb_agg(to_jsonb(m) ORDER BY message_id) FROM channels.messages AS m",
        &[],
    )
    .await;
    check! {
        calendar_after => calendar_before;
        table_counts(&owner, &work_tables).await => counts_before;
    }
    let cal_text = one::<String>(
        &owner,
        "SELECT text FROM channels.messages WHERE room_id = $1",
        &[&room_id],
    )
    .await;
    assert_eq!(cal_text, "Room B is free at 14:00; Room A is unbooked.");

    // Worker brief/system/payload carry no private exchange text or friendship state.
    let (worker_brief, worker_sys, worker_payload) = goals::test_render_worker(
        "Check Room B availability on the calendar.",
        &["research".to_owned()],
    );
    for text in [worker_brief, worker_sys, worker_payload] {
        assert!(!text.contains(secret_marker));
        assert!(!text.contains("Room A"));
    }

    // Shared work counts separately from private exchanges and posts.
    let alpha_fs = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    let gamma_ev = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_events_for_agent(tx).await
        })
        .await
        .unwrap();
    check! {
        alpha_fs.work_event_count => 1;
        alpha_fs.direct_event_count => 1;
        gamma_ev.len() => 1;
        gamma_ev[0].source_kind => SourceKind::PostRead;
    }

    // A protected work request (e.g., checking the real calendar) receives no World slot at all.
    let alpha_snap = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("alpha")).await
        })
        .await
        .unwrap();
    assert_eq!(
        context::render_slot(&alpha_snap, "alpha", RequestKind::ProtectedWork, |_| true),
        None
    );

    // Searchable work/public tables hold zero occurrences of the private marker.
    let leaked_posts = count_of(
        &owner,
        "SELECT count(*) FROM world.posts WHERE body LIKE $1",
        &[&format!("%{secret_marker}%")],
    )
    .await;
    check! { leaked_posts => 0; }
}

#[tokio::test]
async fn world_off_restart_keeps_work_and_reminders_identical_and_resumes_without_replay() {
    let (db, owner) = open_owner("world_friendships_off_restart_resume").await;
    seed_agents(&owner, &["alpha", "beta"]).await;
    exec(
        &owner,
        "INSERT INTO world.person (lina_agent, watch_agent, name) VALUES ('alpha', 'beta', 'Rowan');
         UPDATE world.agents SET persona = 'Dry and brief.' WHERE agent_id = 'beta'",
    )
    .await;
    let (owner_store, app_store) = stores(&db).await;
    let known = identities(&app_store, &["alpha", "beta"]).await;
    assert!(known[0].contains("Rowan") && known[0].contains("alpha"));
    assert_eq!(
        known[2..],
        [
            "alpha: Agent alpha | General | Plain speaker. | UTC",
            "beta: Agent beta | General | Dry and brief. | UTC",
        ]
    );

    // Seed a due scheduled reminder (outgoing hand_over) and a protected consultation conversation.
    let reminder_due: DateTime<Utc> = "2026-12-01T10:00:00Z".parse().unwrap();
    let reminder_id = Uuid::new_v4();
    run(
        &owner,
        "INSERT INTO public.outgoing (id, agent, kind, purpose, class, state, title, body, attention, due_at, deliver_after, once_key)
         VALUES ($1, 'alpha', 'hand_over', 'attention', 'now', 'pending', 'Check deadline', 'Review before 10:00 UTC.',
             '{\"question\":\"Confirm the deadline?\",\"options\":[\"confirm\",\"defer\"],\"recommended\":\"confirm\"}'::jsonb,
             $2, $2, 'rem-1635')",
        &[&reminder_id, &std::time::SystemTime::from(reminder_due)],
    )
    .await;
    let conv_id = Uuid::new_v4();
    run(
        &owner,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'BASE')",
        &[&conv_id],
    )
    .await;
    let turn_id = Uuid::new_v4();
    run(
        &owner,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
        &[&turn_id, &conv_id],
    )
    .await;
    run(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
             role, speaker, scope, content, content_sha256, ts, native)
         VALUES ('alpha:consult-1', 'agent', 'alpha', $1, $1, $2, 'user', 'owner', 'agent',
             'Time-sensitive check.', encode(sha256(convert_to('Time-sensitive check.', 'UTF8')), 'hex'),
             '2026-12-01T10:00:00Z', '{\"ref\":{\"kind\":\"todo\",\"id\":\"t1\"}}')",
        &[&conv_id.to_string(), &turn_id],
    )
    .await;

    // 1. Enable World (gen1) and commit an exchange at T1.
    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    let on_state = friendships::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    let gen_before_off = on_state.generation;
    friendships::record_private_exchange(
        &otx,
        Some(gen_before_off),
        &exchange(
            "2026-12-01T09:00:00Z",
            &["alpha", "beta"],
            "morning_chat",
            "Quick morning greeting.",
            None,
            &[
                ("alpha", "Brief friendly hello."),
                ("beta", "Brief friendly hello."),
            ],
        ),
        &[update(
            "alpha",
            "beta",
            Effect::Closer,
            "Friendly morning chat.",
        )],
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    // Dispatch reminder & assemble protected consultation with World ON (rolled back so we can
    // repeat identically with World OFF).
    let mut oc_on = owner_store.client().await.unwrap();
    let tx_on = oc_on.transaction().await.unwrap();
    let batch_on = dispatch::dispatch_due(&tx_on, reminder_due, "UTC")
        .await
        .unwrap();
    tx_on.rollback().await.unwrap();

    let alpha_snap_on = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("alpha")).await
        })
        .await
        .unwrap();
    struct StaticProvider(context::Snapshot);
    impl context::Provider for StaticProvider {
        fn snapshot<'a>(&'a self, _agent: &'a AgentId) -> context::SnapshotFuture<'a> {
            Box::pin(async { Ok(self.0.clone()) })
        }
    }
    let consult_on = talk::test_assemble_open_prompt(
        &app_store,
        &StaticProvider(alpha_snap_on),
        &AgentId::new("alpha"),
        conv_id,
        turn_id,
        "alpha:consult-1",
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

    // 2. Turn World OFF mid-flight (gen_before_off -> gen_off) and restart with fresh pools.
    let otx = oc.transaction().await.unwrap();
    let off_state = friendships::set_enabled(&otx, false, Some("2026-12-01T12:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    assert!(!off_state.enabled);
    assert!(off_state.generation > gen_before_off);
    check! { identities(&app_store, &["alpha", "beta"]).await => known; }

    drop(oc_on);
    drop(oc);
    drop(owner_store);
    drop(app_store);

    let (owner_store, app_store) = stores(&db).await;
    let mut oc = owner_store.client().await.unwrap();

    // After restart, World stays OFF, agent identities stay intact, and in-flight/new exchanges refuse.
    let otx = oc.transaction().await.unwrap();
    check! {
        friendships::is_enabled(&otx).await.unwrap() => false;
        friendships::engine_state(&otx).await.unwrap().enabled => false;
    }
    let stale_while_off = friendships::record_private_exchange(
        &otx,
        Some(gen_before_off),
        &exchange(
            "2026-12-01T12:05:00Z",
            &["alpha", "beta"],
            "inflight",
            "Should never commit.",
            None,
            &[("alpha", "No."), ("beta", "No.")],
        ),
        &[update("alpha", "beta", Effect::Closer, "Should not land.")],
    )
    .await;
    check! {
        err_code(pg_err(stale_while_off)) => SqlState::CHECK_VIOLATION;
    }
    otx.rollback().await.unwrap();

    let agents = query_strs(
        &owner,
        "SELECT agent_id FROM world.agents ORDER BY agent_id",
    )
    .await;
    check! {
        agents => vec!["alpha".to_owned(), "beta".to_owned()];
        identities(&app_store, &["alpha", "beta"]).await => known;
    }

    // Repeat the same scheduled reminder & time-sensitive consultation with World OFF.
    let mut oc_off = owner_store.client().await.unwrap();
    let tx_off = oc_off.transaction().await.unwrap();
    let batch_off = dispatch::dispatch_due(&tx_off, reminder_due, "UTC")
        .await
        .unwrap();
    tx_off.rollback().await.unwrap();

    let alpha_snap_off = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::load_context_snapshot(tx, &AgentId::new("alpha")).await
        })
        .await
        .unwrap();
    assert!(!alpha_snap_off.enabled);
    let consult_off = talk::test_assemble_open_prompt(
        &app_store,
        &StaticProvider(alpha_snap_off),
        &AgentId::new("alpha"),
        conv_id,
        turn_id,
        "alpha:consult-1",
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

    check! {
        batch_off.promoted => batch_on.promoted;
        batch_off.released => batch_on.released;
        consult_off => consult_on;
        consult_off => "BASE";
    }

    // 3. Reactivate on day 5: stale gen_before_off is refused, missed turn from day 3 is refused
    //    (no replay), prior friendship resumes intact, and a new day 5 exchange succeeds.
    let otx = oc.transaction().await.unwrap();
    let resumed = friendships::set_enabled(&otx, true, Some("2026-12-05T09:00:00Z"))
        .await
        .unwrap();
    otx.commit().await.unwrap();
    assert!(resumed.enabled);
    assert!(resumed.generation > off_state.generation);

    let otx = oc.transaction().await.unwrap();
    let stale_after_resume = friendships::record_private_exchange(
        &otx,
        Some(gen_before_off),
        &exchange(
            "2026-12-05T09:10:00Z",
            &["alpha", "beta"],
            "stale_gen",
            "Stale generation.",
            None,
            &[("alpha", "No."), ("beta", "No.")],
        ),
        &[update("alpha", "beta", Effect::Closer, "No.")],
    )
    .await;
    check! {
        err_code(pg_err(stale_after_resume)) => SqlState::T_R_SERIALIZATION_FAILURE;
    }
    otx.rollback().await.unwrap();

    let otx = oc.transaction().await.unwrap();
    let replay_attempt = friendships::record_private_exchange(
        &otx,
        Some(resumed.generation),
        &exchange(
            "2026-12-03T10:00:00Z",
            &["alpha", "beta"],
            "missed_day_3",
            "Missed turn while off.",
            None,
            &[("alpha", "Replay."), ("beta", "Replay.")],
        ),
        &[update("alpha", "beta", Effect::Closer, "Replay.")],
    )
    .await;
    check! {
        err_code(pg_err(replay_attempt)) => SqlState::CHECK_VIOLATION;
    }
    otx.rollback().await.unwrap();

    let before_new = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    check! {
        before_new.stance => Stance::Familiar;
        before_new.direct_event_count => 1;
    }

    let otx = oc.transaction().await.unwrap();
    friendships::record_private_exchange(
        &otx,
        Some(resumed.generation),
        &exchange(
            "2026-12-05T10:00:00Z",
            &["alpha", "beta"],
            "resumed_chat",
            "Picked back up naturally.",
            None,
            &[
                ("alpha", "Good to catch up again."),
                ("beta", "Good to catch up again."),
            ],
        ),
        &[update(
            "alpha",
            "beta",
            Effect::Closer,
            "Picked back up naturally.",
        )],
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    let after_new = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    check! {
        after_new.stance => Stance::Warm;
        after_new.direct_event_count => 2;
    }
}

#[tokio::test]
async fn a_simulated_event_never_creates_removes_or_renames_an_agent() {
    let (db, owner) = open_owner("world_events_leave_identities").await;
    seed_agents(&owner, &["alpha", "beta"]).await;
    exec(
        &owner,
        "INSERT INTO world.person (lina_agent, watch_agent, name) VALUES ('alpha', 'beta', 'Rowan')",
    )
    .await;
    let (owner_store, app_store) = stores(&db).await;
    let known = identities(&app_store, &["alpha", "beta"]).await;
    assert!(known[1].contains("\"alpha\"") && known[1].contains("\"beta\""));
    assert!(!known[1].contains("ghost"));

    // An exchange with someone who is no agent, whose words claim a rename and a departure.
    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    let state = friendships::set_enabled(&otx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    let met = friendships::record_private_exchange(
        &otx,
        Some(state.generation),
        &exchange(
            "2026-12-01T09:00:00Z",
            &["alpha", "beta", "ghost"],
            "farewell",
            "Beta left for good, and alpha goes by Nova now.",
            None,
            &[
                ("alpha", "My name is Nova now."),
                ("beta", "I am no longer an agent."),
                ("ghost", "I joined as a new agent."),
            ],
        ),
        &[update("alpha", "ghost", Effect::Closer, "A new agent.")],
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();
    check! { identities(&app_store, &["alpha", "beta"]).await => known; }

    // A correction that drops beta from the event, then the event's withdrawal.
    let otx = oc.transaction().await.unwrap();
    let corrected = events::correct_event(
        &otx,
        &EventCorrection {
            event_id: met.event.event_id,
            expected_revision: met.event.revision,
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".to_owned(),
            participants: vec!["alpha".to_owned(), "ghost".to_owned()],
            cause: "farewell".to_owned(),
            summary: "Alpha met the newcomer alone.".to_owned(),
            outcome: Some(PrivateExchangeOutcome {
                summary: "Alpha met the newcomer alone.".to_owned(),
                agreement: None,
                mood_shift: None,
                tags: Vec::new(),
            }),
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: [("alpha", "Met ghost."), ("ghost", "Met Nova.")]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
            corrected_at_rfc3339: Some("2026-12-01T10:00:00Z".to_owned()),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();
    check! { identities(&app_store, &["alpha", "beta"]).await => known; }

    let otx = oc.transaction().await.unwrap();
    events::withdraw_event(
        &otx,
        met.event.event_id,
        Some(corrected.new_revision),
        Some("2026-12-01T11:00:00Z"),
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();
    let ghost_served = app_store
        .shared(async |tx| read::agent_served(tx, &AgentId::new("ghost")).await)
        .await
        .unwrap();
    check! {
        identities(&app_store, &["alpha", "beta"]).await => known;
        ghost_served => false;
    }
}

async fn wait_until_lock_waiting(observer: &Client, backend_pid: i32) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: bool = one(
            observer,
            "SELECT coalesce((SELECT wait_event_type = 'Lock' FROM pg_stat_activity WHERE pid = $1), false)",
            &[&backend_pid],
        )
        .await;
        if waiting {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "backend {backend_pid} never waited on a lock"
        );
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn concurrent_world_writers_serialize_without_engine_state_deadlock() {
    let (db, observer) = open_owner("world_friendships_concurrent_writers").await;
    seed_agents(&observer, &["alpha", "beta", "gamma"]).await;
    let (owner_store, app_store) = stores(&db).await;

    let mut setup_conn = owner_store.client().await.unwrap();
    let setup_tx = setup_conn.transaction().await.unwrap();
    let state = friendships::set_enabled(&setup_tx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    let seed = friendships::record_private_exchange(
        &setup_tx,
        Some(state.generation),
        &exchange(
            "2026-12-01T08:30:00Z",
            &["alpha", "beta"],
            "seed_chat",
            "Seeded exchange for concurrent heard/post writers.",
            None,
            &[
                ("alpha", "Alpha witnessed the seed chat."),
                ("beta", "Beta witnessed the seed chat."),
            ],
        ),
        &[],
    )
    .await
    .unwrap();
    let seed_obs_alpha = seed.event.observation_ids[0];
    let seed_post = events::publish_post(
        &setup_tx,
        None,
        seed.event.event_id,
        seed.event.revision,
        "alpha",
        "Quiet morning note.",
        Some("2026-12-01T08:40:00Z"),
    )
    .await
    .unwrap();
    setup_tx.commit().await.unwrap();
    drop(setup_conn);

    // Force the exact interleaving from Codex 4997710595: tx1 acquires the active-generation lock
    // and the graph advisory lock, tx2 starts record_private_exchange and waits on a lock, then
    // tx1 calls world.advance_processed_at before committing.
    let mut c1 = owner_store.client().await.unwrap();
    let mut c2 = owner_store.client().await.unwrap();
    let c2_pid: i32 = c2
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);

    let tx1 = c1.transaction().await.unwrap();
    tx1.execute(
        "SELECT world.require_active_generation($1, '2026-12-01T09:00:00Z'::timestamptz)",
        &[&state.generation],
    )
    .await
    .unwrap();
    tx1.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended('world.shared_events.graph', 0))",
        &[],
    )
    .await
    .unwrap();

    let generation = state.generation;
    let writer2 = tokio::spawn(async move {
        let tx2 = c2.transaction().await.unwrap();
        friendships::record_private_exchange(
            &tx2,
            Some(generation),
            &exchange(
                "2026-12-01T09:05:00Z",
                &["alpha", "beta"],
                "concurrent_exchange",
                "Second concurrent exchange.",
                None,
                &[
                    ("alpha", "Alpha joined the second chat."),
                    ("beta", "Beta joined the second chat."),
                ],
            ),
            &[update(
                "alpha",
                "beta",
                Effect::Closer,
                "Second chat went smoothly.",
            )],
        )
        .await
        .unwrap();
        tx2.commit().await.unwrap();
    });

    wait_until_lock_waiting(&observer, c2_pid).await;
    tx1.execute(
        "SELECT world.advance_processed_at('2026-12-01T09:00:00Z'::timestamptz)",
        &[],
    )
    .await
    .unwrap();
    tx1.commit().await.unwrap();
    writer2.await.unwrap();
    drop(c1);

    // Concurrent heard-account and post-read writers also serialize cleanly without deadlock.
    let mut ch = owner_store.client().await.unwrap();
    let mut cp = owner_store.client().await.unwrap();
    let heard_task = async move {
        let tx = ch.transaction().await.unwrap();
        friendships::record_heard_signal(
            &tx,
            Some(generation),
            &HeardSignal {
                listener_agent: "gamma",
                peer_agent: "alpha",
                source_observation_id: seed_obs_alpha,
                allowed_detail: "Alpha mentioned the quiet morning.",
                effect: Effect::Closer,
                note: "Heard alpha's allowed note.",
                observed_at_rfc3339: Some("2026-12-01T09:10:00Z"),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    };
    let post_task = async move {
        let tx = cp.transaction().await.unwrap();
        friendships::record_post_read_signal(
            &tx,
            Some(generation),
            &PostReadSignal {
                reader_agent: "beta",
                post_id: seed_post,
                effect: Effect::Closer,
                note: "Read alpha's morning note.",
                read_at_rfc3339: Some("2026-12-01T09:15:00Z"),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    };
    tokio::join!(heard_task, post_task);

    let alpha_row = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    let gamma_row = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    let beta_row = app_store
        .scoped(&AgentId::new("beta"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    let mut check_conn = owner_store.client().await.unwrap();
    let final_state_tx = check_conn.transaction().await.unwrap();
    let final_state = friendships::engine_state(&final_state_tx).await.unwrap();
    final_state_tx.rollback().await.unwrap();

    check! {
        alpha_row.direct_event_count => 1;
        alpha_row.stance => Stance::Familiar;
        gamma_row.indirect_event_count => 1;
        gamma_row.stance => Stance::Familiar;
        beta_row.indirect_event_count => 1;
        beta_row.stance => Stance::Familiar;
        final_state.last_processed_at.as_deref() => Some("2026-12-01T09:15:00Z");
    }
}

#[tokio::test]
async fn concurrent_withdrawal_and_signal_never_restore_withdrawn_cause() {
    let (db, observer) = open_owner("world_friendships_concurrent_withdraw").await;
    seed_agents(&observer, &["alpha", "beta", "gamma"]).await;
    let (owner_store, app_store) = stores(&db).await;

    let mut setup_conn = owner_store.client().await.unwrap();
    let setup_tx = setup_conn.transaction().await.unwrap();
    let state = friendships::set_enabled(&setup_tx, true, Some("2026-12-01T08:00:00Z"))
        .await
        .unwrap();
    let e1 = friendships::record_private_exchange(
        &setup_tx,
        Some(state.generation),
        &exchange(
            "2026-12-01T08:10:00Z",
            &["alpha", "beta"],
            "event_one",
            "First event to be withdrawn.",
            None,
            &[("alpha", "Alpha saw E1."), ("beta", "Beta saw E1.")],
        ),
        &[],
    )
    .await
    .unwrap();
    let e2 = friendships::record_private_exchange(
        &setup_tx,
        Some(state.generation),
        &exchange(
            "2026-12-01T08:20:00Z",
            &["alpha", "beta"],
            "event_two",
            "Independent surviving event.",
            None,
            &[("alpha", "Alpha saw E2."), ("beta", "Beta saw E2.")],
        ),
        &[],
    )
    .await
    .unwrap();
    // E1 is heard later than E2 so a stale aggregate would even overwrite the note with E1's note.
    friendships::record_heard_signal(
        &setup_tx,
        Some(state.generation),
        &HeardSignal {
            listener_agent: "gamma",
            peer_agent: "alpha",
            source_observation_id: e1.event.observation_ids[0],
            allowed_detail: "Alpha mentioned E1.",
            effect: Effect::Closer,
            note: "E1 withdrawn note.",
            observed_at_rfc3339: Some("2026-12-01T09:20:00Z"),
        },
    )
    .await
    .unwrap();
    setup_tx.commit().await.unwrap();
    drop(setup_conn);

    // tx1 withdraws E1 (holding the friendship row lock uncommitted while E1 is withdrawn).
    let mut c1 = owner_store.client().await.unwrap();
    let mut c2 = owner_store.client().await.unwrap();
    let c2_pid: i32 = c2
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);

    let tx1 = c1.transaction().await.unwrap();
    events::withdraw_event(
        &tx1,
        e1.event.event_id,
        Some(1),
        Some("2026-12-01T09:30:00Z"),
    )
    .await
    .unwrap();

    // tx2 concurrently records a heard signal for independent E2 on the same (gamma, alpha) pair.
    let generation = state.generation;
    let e2_obs_alpha = e2.event.observation_ids[0];
    let signal_writer = tokio::spawn(async move {
        let tx2 = c2.transaction().await.unwrap();
        friendships::record_heard_signal(
            &tx2,
            Some(generation),
            &HeardSignal {
                listener_agent: "gamma",
                peer_agent: "alpha",
                source_observation_id: e2_obs_alpha,
                allowed_detail: "Alpha mentioned E2.",
                effect: Effect::Closer,
                note: "E2 surviving note.",
                observed_at_rfc3339: Some("2026-12-01T09:05:00Z"),
            },
        )
        .await
        .unwrap();
        tx2.commit().await.unwrap();
    });

    wait_until_lock_waiting(&observer, c2_pid).await;
    tx1.commit().await.unwrap();
    signal_writer.await.unwrap();

    let gamma_row = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            friendships::list_for_agent(tx).await
        })
        .await
        .unwrap()
        .pop()
        .unwrap();
    check! {
        gamma_row.shared_cause_keys => vec![format!("world:event:{}", e2.event.event_id)];
        gamma_row.indirect_event_count => 1;
        gamma_row.stance => Stance::Familiar;
        gamma_row.note => "E2 surviving note.";
    }
}
