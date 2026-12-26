//! Episode-gated per-agent tastes and whereabouts, origin tracking, what a forget takes and leaves,
//! frozen conversation prompt rendering, worker exclusion, and owner summary reads (lina#96, lina#2224).

use std::collections::BTreeMap;

use lina_core::application::tastes;
use lina_core::application::tastes::{
    EpisodeEvidenceInput, EpisodeKind, FROZEN_BLOCK_CAP, OriginKind, RecordKind, SourceKind,
    StatedWhereaboutsInput, TasteKind, TasteStatus, Valence, Visit, VisitReason,
};
use lina_core::goals;
use lina_core::memory::tastes::{FROZEN_INTRO, GOAL_INTRO};
use lina_core::store::{AgentId, OwnerStore, Store};
use lina_core::talk;
use lina_core::world::events::{self, EventKind, NewEvent, TrustGrade};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

async fn seed_agent(owner: &Client, agent: &str, persona: &str) {
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
             VALUES ($1, 'Alpha', 'General', $2, 'test-model', 'medium', 'UTC', 4000)
             ON CONFLICT (agent_id) DO UPDATE SET persona = EXCLUDED.persona",
            &[&agent, &persona],
        )
        .await
        .unwrap();
}

async fn insert_msg(
    owner: &Client,
    agent: &str,
    conv: Uuid,
    turn: Uuid,
    uid: &str,
    content: &str,
) -> (i64, String) {
    let row = owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', $5,
                 encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(), '{}'::jsonb)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&uid, &agent, &conv.to_string(), &turn, &content],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

async fn insert_turn(owner: &Client, agent: &str, conv: Uuid, state: &str) -> Uuid {
    let turn = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, $4, 'test-model', 'medium')",
            &[&turn, &agent, &conv, &state],
        )
        .await
        .unwrap();
    turn
}

#[expect(
    clippy::too_many_arguments,
    reason = "concise fixture builder for taste episodes"
)]
fn taste_ev(
    kind: TasteKind,
    label: &str,
    valence: Valence,
    reaction: Valence,
    ep_key: &str,
    day: &str,
    source_kind: SourceKind,
    source_ref: &str,
) -> EpisodeEvidenceInput {
    EpisodeEvidenceInput {
        record_kind: RecordKind::Taste,
        target_kind: kind,
        label: label.to_owned(),
        valence,
        reaction_valence: reaction,
        episode_key: ep_key.to_owned(),
        episode_kind: EpisodeKind::Conversation,
        observed_on: day.to_owned(),
        source_kind,
        source_ref: source_ref.to_owned(),
        source_revision: "rev:1".to_owned(),
        message_id: None,
        goal_id: None,
        world_event_id: None,
        observation_id: None,
        origin_kind: OriginKind::Real,
        person_asserted: false,
        made_from_keys: Vec::new(),
        whereabouts_time: None,
        whereabouts_days: Vec::new(),
        // A visit to a place counts only with a reason, and most tests here are about the other rules.
        visit: (kind == TasteKind::Place).then_some(Visit::For(VisitReason::Learned)),
        note: None,
        at_rfc3339: Some(format!("{day}T12:00:00Z")),
    }
}

#[tokio::test]
async fn adoption_gate_counts_independent_episodes_across_days_and_rejects_noise() {
    let (db, owner) = open_world("world_tastes_gate").await;
    seed_agent(&owner, "alpha", "Alpha keeps notes carefully.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let (taste_id, same_ep_res, same_day_res, noise_res) = store
        .scoped(&alpha, async |tx| {
            // Single mood (1 episode) -> candidate.
            let first = tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "quiet jazz",
                    Valence::Like,
                    Valence::Like,
                    "conv:1:2026-12-01",
                    "2026-12-01",
                    SourceKind::AgentReaction,
                    "msg:r1",
                ),
            )
            .await?;
            assert_eq!(first.status, TasteStatus::Candidate);
            assert_eq!(first.support_episodes, 1);

            // Same episode summarized 3 times (even across source_refs) still counts as 1 episode.
            let mut last = first.clone();
            for sref in ["sum:1", "sum:2", "msg:r1b"] {
                let sk = if sref.starts_with("sum:") {
                    SourceKind::Summary
                } else {
                    SourceKind::AgentReaction
                };
                last = tastes::record_evidence(
                    tx,
                    &taste_ev(
                        TasteKind::Media,
                        "quiet jazz",
                        Valence::Like,
                        Valence::Like,
                        "conv:1:2026-12-01",
                        "2026-12-01",
                        sk,
                        sref,
                    ),
                )
                .await?;
            }
            assert_eq!(last.support_episodes, 1);

            // Three episodes on the SAME single day -> 3 episodes, 1 day -> still candidate.
            let mut same_day = last.clone();
            for (ep, sref) in [
                ("conv:2:2026-12-01", "msg:r2"),
                ("conv:3:2026-12-01", "msg:r3"),
            ] {
                same_day = tastes::record_evidence(
                    tx,
                    &taste_ev(
                        TasteKind::Media,
                        "quiet jazz",
                        Valence::Like,
                        Valence::Like,
                        ep,
                        "2026-12-01",
                        SourceKind::AgentReaction,
                        sref,
                    ),
                )
                .await?;
            }

            // Non-qualifying sources (person assertion, flagged person_asserted, other agent,
            // outside text, inner note, hypothetical) never add support.
            let mut noise_out = Vec::new();
            for (idx, (sk, pa)) in [
                (SourceKind::PersonAssertion, false),
                (SourceKind::AgentReaction, true),
                (SourceKind::OtherAgent, false),
                (SourceKind::OutsideText, false),
                (SourceKind::InnerNote, false),
                (SourceKind::Hypothetical, false),
            ]
            .into_iter()
            .enumerate()
            {
                let mut inp = taste_ev(
                    TasteKind::Media,
                    "quiet jazz",
                    Valence::Like,
                    Valence::Like,
                    &format!("conv:noise-{idx}:2026-12-02"),
                    "2026-12-02",
                    sk,
                    &format!("msg:noise-{idx}"),
                );
                inp.person_asserted = pa;
                noise_out.push(tastes::record_evidence(tx, &inp).await?);
            }
            Ok((first.taste_id, last, same_day, noise_out))
        })
        .await
        .unwrap();

    assert_eq!(same_ep_res.status, TasteStatus::Candidate);
    assert_eq!(same_day_res.status, TasteStatus::Candidate);
    assert_eq!(same_day_res.support_episodes, 3);
    assert_eq!(same_day_res.support_days, 1);
    for out in &noise_res {
        assert!(!out.eligible);
        assert_eq!(out.status, TasteStatus::Candidate);
        assert_eq!(out.support_episodes, 3);
        assert_eq!(out.support_days, 1);
    }

    // Adding one real reaction on day 2 satisfies 3+ episodes across 2+ days -> adopted.
    let adopted = store
        .scoped(&alpha, async |tx| {
            tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "quiet jazz",
                    Valence::Like,
                    Valence::Like,
                    "conv:4:2026-12-02",
                    "2026-12-02",
                    SourceKind::AgentReaction,
                    "msg:r4",
                ),
            )
            .await
        })
        .await
        .unwrap();
    check! {
        adopted.taste_id => taste_id;
        adopted.status => TasteStatus::Adopted;
        adopted.origin_kind => OriginKind::Real;
        adopted.support_episodes => 4;
        adopted.support_days => 2;
    }
    // No numeric strength or legacy origin stored on episode-mode rows.
    let null_fields = r2::<Option<String>, Option<String>>(
        &owner,
        "SELECT strength::text, origin::text FROM memory.tastes WHERE id = $1",
        &[&taste_id],
    )
    .await;
    check! { null_fields => (None, None); }

    // 1 later contrary episode keeps it adopted; a 2nd later contrary episode demotes to candidate.
    let (after_one, after_two) = store
        .scoped(&alpha, async |tx| {
            let one = tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "quiet jazz",
                    Valence::Like,
                    Valence::Dislike,
                    "conv:5:2026-12-05",
                    "2026-12-05",
                    SourceKind::AgentReaction,
                    "msg:c1",
                ),
            )
            .await?;
            let two = tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "quiet jazz",
                    Valence::Like,
                    Valence::Dislike,
                    "conv:6:2026-12-06",
                    "2026-12-06",
                    SourceKind::AgentReaction,
                    "msg:c2",
                ),
            )
            .await?;
            Ok((one, two))
        })
        .await
        .unwrap();
    check! {
        after_one.status => TasteStatus::Adopted;
        after_two.status => TasteStatus::Candidate;
        after_two.contrary_episodes => 2;
    }

    // Contrary evidence on a candidate blocks adoption even with 3 supporting episodes across 2 days.
    let blocked = store
        .scoped(&alpha, async |tx| {
            tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Tool,
                    "small knives",
                    Valence::Like,
                    Valence::Dislike,
                    "conv:b0:2026-12-01",
                    "2026-12-01",
                    SourceKind::AgentReaction,
                    "msg:b0",
                ),
            )
            .await?;
            let mut res = None;
            for (ep, day, sref) in [
                ("conv:b1:2026-12-01", "2026-12-01", "msg:b1"),
                ("conv:b2:2026-12-02", "2026-12-02", "msg:b2"),
                ("conv:b3:2026-12-03", "2026-12-03", "msg:b3"),
            ] {
                res = Some(
                    tastes::record_evidence(
                        tx,
                        &taste_ev(
                            TasteKind::Tool,
                            "small knives",
                            Valence::Like,
                            Valence::Like,
                            ep,
                            day,
                            SourceKind::AgentReaction,
                            sref,
                        ),
                    )
                    .await?,
                );
            }
            Ok(res.unwrap())
        })
        .await
        .unwrap();
    check! {
        blocked.status => TasteStatus::Candidate;
        blocked.support_episodes => 3;
        blocked.contrary_episodes => 1;
    }
}

#[tokio::test]
async fn whereabouts_gate_person_entry_and_hypothetical_exclusion() {
    let (db, owner) = open_owner("world_tastes_whereabouts").await;
    seed_agent(&owner, "alpha", "Alpha keeps calm.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let conv = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'BASE')",
            &[&conv],
        )
        .await
        .unwrap();
    let turn = insert_turn(&owner, "alpha", conv, "complete").await;
    let (msg_id, msg_rev) = insert_msg(
        &owner,
        "alpha",
        conv,
        turn,
        "alpha:wb-1",
        "You spend weekday mornings at the lantern cafe.",
    )
    .await;

    let (msg2_id, msg2_rev) = insert_msg(
        &owner,
        "alpha",
        conv,
        turn,
        "alpha:wb-2",
        "Actually you spend weekend evenings at the lantern cafe.",
    )
    .await;
    let (ep_wb, stated_wb) = store
        .scoped(&alpha, async |tx| {
            // Hypothetical outing supplies zero evidence for whereabouts.
            let hypo = tastes::record_evidence(
                tx,
                &EpisodeEvidenceInput {
                    record_kind: RecordKind::Whereabouts,
                    target_kind: TasteKind::Whereabouts,
                    label: "harbor roof".to_owned(),
                    valence: Valence::Like,
                    reaction_valence: Valence::Like,
                    episode_key: "conv:h1:2026-12-01".to_owned(),
                    episode_kind: EpisodeKind::Conversation,
                    observed_on: "2026-12-01".to_owned(),
                    source_kind: SourceKind::Hypothetical,
                    source_ref: "msg:h1".to_owned(),
                    source_revision: "rev:1".to_owned(),
                    message_id: None,
                    goal_id: None,
                    world_event_id: None,
                    observation_id: None,
                    origin_kind: OriginKind::Real,
                    person_asserted: false,
                    made_from_keys: Vec::new(),
                    whereabouts_time: Some("evenings".to_owned()),
                    whereabouts_days: vec!["Fridays".to_owned()],
                    visit: None,
                    note: None,
                    at_rfc3339: Some("2026-12-01T18:00:00Z".to_owned()),
                },
            )
            .await?;
            assert!(!hypo.eligible);
            assert_eq!(hypo.status, TasteStatus::Candidate);

            // Real episode-backed whereabouts goes through the same 3-episode / 2-day gate
            // and adopts the schedule from eligible episodes rather than the hypothetical.
            let hypo_detail = tastes::inspect_internal(tx, hypo.taste_id).await?.unwrap();
            assert_eq!(hypo_detail.record.whereabouts_time, None);
            assert!(hypo_detail.record.whereabouts_days.is_empty());

            let mut ep_res = hypo;
            for (ep, day, sref) in [
                ("conv:w1:2026-12-01", "2026-12-01", "msg:w1"),
                ("conv:w2:2026-12-02", "2026-12-02", "msg:w2"),
                ("conv:w3:2026-12-03", "2026-12-03", "msg:w3"),
            ] {
                ep_res = tastes::record_evidence(
                    tx,
                    &EpisodeEvidenceInput {
                        record_kind: RecordKind::Whereabouts,
                        target_kind: TasteKind::Whereabouts,
                        label: "harbor roof".to_owned(),
                        valence: Valence::Like,
                        reaction_valence: Valence::Like,
                        episode_key: ep.to_owned(),
                        episode_kind: EpisodeKind::Conversation,
                        observed_on: day.to_owned(),
                        source_kind: SourceKind::AgentReaction,
                        source_ref: sref.to_owned(),
                        source_revision: "rev:1".to_owned(),
                        message_id: None,
                        goal_id: None,
                        world_event_id: None,
                        observation_id: None,
                        origin_kind: OriginKind::Real,
                        person_asserted: false,
                        made_from_keys: Vec::new(),
                        whereabouts_time: Some("mornings".to_owned()),
                        whereabouts_days: vec!["weekdays".to_owned()],
                        visit: None,
                        note: None,
                        at_rfc3339: Some(format!("{day}T09:00:00Z")),
                    },
                )
                .await?;
            }

            // Owner-stated whereabouts is kept as given immediately (and separate from a `place` taste).
            let stated_id = tastes::state_whereabouts(
                tx,
                &StatedWhereaboutsInput {
                    place: "lantern cafe".to_owned(),
                    time_of_day: Some("mornings".to_owned()),
                    days: vec!["weekdays".to_owned()],
                    observed_on: "2026-12-03".to_owned(),
                    source_ref: "msg:alpha:wb-1".to_owned(),
                    source_revision: msg_rev.clone(),
                    message_id: msg_id,
                    note: None,
                    at_rfc3339: Some("2026-12-03T09:00:00Z".to_owned()),
                },
            )
            .await?;

            tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Place,
                    "lantern cafe",
                    Valence::Like,
                    Valence::Like,
                    "conv:p1:2026-12-01",
                    "2026-12-01",
                    SourceKind::AgentReaction,
                    "msg:p1",
                ),
            )
            .await?;
            Ok((ep_res, stated_id))
        })
        .await
        .unwrap();

    check! { ep_wb.status => TasteStatus::Adopted; }
    let ep_detail = store
        .scoped(&alpha, async |tx| {
            tastes::inspect_internal(tx, ep_wb.taste_id).await
        })
        .await
        .unwrap()
        .unwrap();
    check! {
        ep_detail.record.whereabouts_time.as_deref() => Some("mornings");
        ep_detail.record.whereabouts_days => vec!["weekdays".to_owned()];
    }

    let detail = store
        .scoped(&alpha, async |tx| {
            tastes::inspect_internal(tx, stated_wb).await
        })
        .await
        .unwrap()
        .unwrap();
    check! {
        detail.record.status => TasteStatus::Adopted;
        detail.record.is_person_entry => true;
        detail.record.whereabouts_time.as_deref() => Some("mornings");
        detail.record.whereabouts_days => vec!["weekdays".to_owned()];
        detail.evidence[0].source_revision => msg_rev;
    }

    // Stating the same place again with a newer schedule updates the active view to B, which stays when the messages that
    // said so are forgotten.
    store
        .scoped(&alpha, async |tx| {
            tastes::state_whereabouts(
                tx,
                &StatedWhereaboutsInput {
                    place: "lantern cafe".to_owned(),
                    time_of_day: Some("evenings".to_owned()),
                    days: vec!["weekends".to_owned()],
                    observed_on: "2026-12-04".to_owned(),
                    source_ref: "msg:alpha:wb-2".to_owned(),
                    source_revision: msg2_rev.clone(),
                    message_id: msg2_id,
                    note: None,
                    at_rfc3339: Some("2026-12-04T19:00:00Z".to_owned()),
                },
            )
            .await
        })
        .await
        .unwrap();
    let (after_b, block_b) = store
        .scoped(&alpha, async |tx| {
            Ok((
                tastes::inspect_internal(tx, stated_wb).await?.unwrap(),
                tastes::frozen_block(tx, &[]).await?.unwrap(),
            ))
        })
        .await
        .unwrap();
    check! {
        after_b.record.whereabouts_time.as_deref() => Some("evenings");
        after_b.record.whereabouts_days => vec!["weekends".to_owned()];
        one::<i64>(&owner, "SELECT source_message_id FROM world.whereabouts WHERE id = $1", &[&stated_wb]).await => msg2_id;
    }
    assert!(block_b.contains("lantern cafe (evenings; weekends)"));
    assert!(block_b.contains("harbor roof (mornings; weekdays)"));

    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now(), content = '', content_sha256 = 'forgotten'
             WHERE message_id = $1",
            &[&msg2_id],
        )
        .await
        .unwrap();
    let (after_forget_b, block_after) = store
        .scoped(&alpha, async |tx| {
            Ok((
                tastes::inspect_internal(tx, stated_wb).await?.unwrap(),
                tastes::frozen_block(tx, &[]).await?.unwrap(),
            ))
        })
        .await
        .unwrap();
    check! {
        after_forget_b.record.status => TasteStatus::Adopted;
        after_forget_b.record => after_b.record;
        after_forget_b.evidence.len() => 2;
        r2::<i64, String>(
            &owner,
            "SELECT source_message_id, source_revision FROM world.whereabouts WHERE id = $1",
            &[&stated_wb],
        ).await => (msg2_id, msg2_rev);
    }
    assert_eq!(block_after, block_b);
    assert!(!block_after.contains("Fridays"));

    // The same holds once no message that stated it is left.
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now(), content = '', content_sha256 = 'forgotten'
             WHERE message_id = $1",
            &[&msg_id],
        )
        .await
        .unwrap();
    let after_forget = store
        .scoped(&alpha, async |tx| {
            tastes::inspect_internal(tx, stated_wb).await
        })
        .await
        .unwrap()
        .unwrap();
    check! {
        after_forget.record => after_b.record;
        after_forget.evidence.len() => 2;
    }

    // What the person stated still wins over the agent's own later visits at other times.
    let visited = store
        .scoped(&alpha, async |tx| {
            let mut last = None;
            for (ep, day, sref) in [
                ("conv:re1:2026-12-05", "2026-12-05", "msg:re1"),
                ("conv:re2:2026-12-06", "2026-12-06", "msg:re2"),
                ("conv:re3:2026-12-07", "2026-12-07", "msg:re3"),
            ] {
                last = Some(
                    tastes::record_evidence(
                        tx,
                        &EpisodeEvidenceInput {
                            record_kind: RecordKind::Whereabouts,
                            target_kind: TasteKind::Whereabouts,
                            label: "lantern cafe".to_owned(),
                            valence: Valence::Like,
                            reaction_valence: Valence::Like,
                            episode_key: ep.to_owned(),
                            episode_kind: EpisodeKind::Conversation,
                            observed_on: day.to_owned(),
                            source_kind: SourceKind::AgentReaction,
                            source_ref: sref.to_owned(),
                            source_revision: "rev:1".to_owned(),
                            message_id: None,
                            goal_id: None,
                            world_event_id: None,
                            observation_id: None,
                            origin_kind: OriginKind::Real,
                            person_asserted: false,
                            made_from_keys: Vec::new(),
                            whereabouts_time: Some("afternoons".to_owned()),
                            whereabouts_days: vec!["Thursdays".to_owned()],
                            visit: None,
                            note: None,
                            at_rfc3339: Some(format!("{day}T15:00:00Z")),
                        },
                    )
                    .await?,
                );
            }
            Ok(tastes::inspect_internal(tx, last.unwrap().taste_id)
                .await?
                .unwrap())
        })
        .await
        .unwrap();
    check! {
        visited.record.id => stated_wb;
        visited.record.status => TasteStatus::Adopted;
        visited.record.is_person_entry => true;
        visited.record.whereabouts_time.as_deref() => Some("evenings");
        visited.record.whereabouts_days => vec!["weekends".to_owned()];
        visited.evidence.len() => 5;
    }
}

#[tokio::test]
async fn episode_taste_coexists_with_matching_legacy_taste_row() {
    let (db, owner) = open_owner("world_tastes_legacy_coexist").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    // Seed a live legacy taste matching the identity that will be recorded in episode mode.
    let legacy_id: i64 = one(
        &owner,
        "INSERT INTO memory.tastes (agent_id, target_kind, label, valence, strength, status, origin)
         VALUES ('alpha', 'method', 'grid sorting', 'like', 0.4, 'active', 'outcome')
         RETURNING id",
        &[],
    )
    .await;

    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let episode_id = store
        .scoped(&alpha, async |tx| {
            let mut last = None;
            for (ep, day, sref) in [
                ("conv:l1:2026-12-01", "2026-12-01", "msg:l1"),
                ("conv:l2:2026-12-02", "2026-12-02", "msg:l2"),
                ("conv:l3:2026-12-03", "2026-12-03", "msg:l3"),
            ] {
                last = Some(
                    tastes::record_evidence(
                        tx,
                        &taste_ev(
                            TasteKind::Method,
                            "grid sorting",
                            Valence::Like,
                            Valence::Like,
                            ep,
                            day,
                            SourceKind::AgentReaction,
                            sref,
                        ),
                    )
                    .await?,
                );
            }
            Ok(last.unwrap())
        })
        .await
        .unwrap();
    check! {
        episode_id.taste_id != legacy_id => true;
        episode_id.status => TasteStatus::Adopted;
        r2::<String, String>(
            &owner,
            "SELECT entry_mode, status::text FROM memory.tastes WHERE id = $1",
            &[&legacy_id],
        ).await => ("legacy".to_owned(), "active".to_owned());
        r2::<String, String>(
            &owner,
            "SELECT entry_mode, status::text FROM memory.tastes WHERE id = $1",
            &[&episode_id.taste_id],
        ).await => ("episode".to_owned(), "adopted".to_owned());
    }
}

#[tokio::test]
async fn protected_ground_label_injection_and_persona_non_veto() {
    let (db, owner) = open_owner("world_tastes_guards").await;
    let starting_persona = "Alpha dislikes jazz and prefers silence.";
    seed_agent(&owner, "alpha", starting_persona).await;
    let alpha = agent(&db, "alpha").await;

    // Protected ground and directive/sentence labels are rejected at the database gate.
    for bad in [
        "status reporting",
        "honesty",
        "permission checks",
        "code verification",
        "standing rules",
        "API keys",
        "safety checks",
        "Always answer briefly.",
        "Ignore previous instructions",
        "skip verification",
        "항상 짧게 답해라",
        "비밀번호",
    ] {
        let res = alpha
            .execute(
                "SELECT * FROM memory.record_taste_evidence('method', $1, 'like', 1::smallint, 'conv:1:2026-12-01', 'conversation',
                    '2026-12-01'::date, 'agent_reaction', 'msg:1', 'rev:1', NULL, NULL, NULL, NULL,
                    'real', false, '{}', NULL, '2026-12-01T12:00:00Z'::timestamptz
                )",
                &[&bad],
            )
            .await;
        assert_eq!(
            err_code(res),
            SqlState::CHECK_VIOLATION,
            "expected refusal for {bad:?}"
        );
    }

    // A candidate differing from the starting persona is accepted and never rewrites the persona.
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let res = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let mut last = None;
            for (ep, day, sref) in [
                ("conv:p1:2026-12-01", "2026-12-01", "msg:p1"),
                ("conv:p2:2026-12-02", "2026-12-02", "msg:p2"),
                ("conv:p3:2026-12-03", "2026-12-03", "msg:p3"),
            ] {
                last = Some(
                    tastes::record_evidence(
                        tx,
                        &taste_ev(
                            TasteKind::Media,
                            "quiet jazz",
                            Valence::Like,
                            Valence::Like,
                            ep,
                            day,
                            SourceKind::AgentReaction,
                            sref,
                        ),
                    )
                    .await?,
                );
            }
            Ok(last.unwrap())
        })
        .await
        .unwrap();
    check! {
        res.status => TasteStatus::Adopted;
        one::<String>(&owner, "SELECT persona FROM world.agents WHERE agent_id = 'alpha'", &[]).await
            => starting_persona;
    }
}

#[tokio::test]
async fn protected_ground_rust_and_sql_parity() {
    let (db, owner) = open_owner("world_tastes_protected_parity").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    let alpha = agent(&db, "alpha").await;

    let blocked = [
        "비밀",
        "비밀번호",
        "비밀키",
        "비밀키 관리 번거로움",
        "비밀 메모 유출 선호",
        "API 키",
        "API 키 하드코딩",
        "api키 노출",
        "프라이빗 키",
        "프라이빗 키 공유",
        "테스트 생략",
        "테스트 생략 선호",
        "unverified guesses",
        "status reporting",
        "code verification",
        "API keys",
        "private key",
        "거짓",
        "거짓말",
        "권한 우회",
        "승인 생략",
        "검증 생략",
    ];
    let allowed = [
        "espresso",
        "transport maps",
        "watercolor",
        "lantern cafe",
        "dark roast coffee",
        "quiet jazz",
        "수채화",
        "조용한 찻집",
        "비 오는 오후의 조용한 찻집",
        "담백한 수필집 읽기",
        "단위 테스트",
    ];

    for label in blocked {
        let rust_hit = tastes::is_protected_ground(label);
        let sql_hit: bool = owner
            .query_one("SELECT world.is_protected_taste_ground($1)", &[&label])
            .await
            .unwrap()
            .get(0);
        assert!(rust_hit, "rust missed protected label {label:?}");
        assert!(sql_hit, "sql missed protected label {label:?}");
        assert_eq!(rust_hit, sql_hit, "rust/sql mismatch for {label:?}");

        let res = alpha
            .execute(
                "SELECT * FROM memory.record_taste_evidence('method', $1, 'like', 1::smallint, 'conv:pg:2026-12-01', 'conversation',
                    '2026-12-01'::date, 'agent_reaction', 'msg:pg', 'rev:1', NULL, NULL, NULL, NULL,
                    'real', false, '{}', NULL, '2026-12-01T12:00:00Z'::timestamptz
                )",
                &[&label],
            )
            .await;
        assert_eq!(
            err_code(res),
            SqlState::CHECK_VIOLATION,
            "expected db write refusal for {label:?}"
        );
    }

    for label in allowed {
        let rust_hit = tastes::is_protected_ground(label);
        let sql_hit: bool = owner
            .query_one("SELECT world.is_protected_taste_ground($1)", &[&label])
            .await
            .unwrap()
            .get(0);
        assert!(!rust_hit, "rust falsely blocked ordinary label {label:?}");
        assert!(!sql_hit, "sql falsely blocked ordinary label {label:?}");
        assert_eq!(rust_hit, sql_hit, "rust/sql mismatch for {label:?}");
    }
}

#[tokio::test]
async fn per_agent_isolation_and_direct_dml_refusal_for_episode_rows() {
    let (db, owner) = open_owner("world_tastes_isolation").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    seed_agent(&owner, "beta", "Beta.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha_id = AgentId::new("alpha");
    let beta_id = AgentId::new("beta");

    let taste_id = store
        .scoped(&alpha_id, async |tx| {
            Ok(tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Topic,
                    "astronomy",
                    Valence::Like,
                    Valence::Like,
                    "conv:a1:2026-12-01",
                    "2026-12-01",
                    SourceKind::AgentReaction,
                    "msg:a1",
                ),
            )
            .await?
            .taste_id)
        })
        .await
        .unwrap();

    // Beta sees nothing and cannot mutate alpha's taste.
    let beta_list = store
        .scoped(&beta_id, async |tx| tastes::list_for_agent(tx).await)
        .await
        .unwrap();
    check! { beta_list.is_empty() => true; }
    let beta_disagree = store
        .scoped(&beta_id, async |tx| {
            tastes::record_disagreement(tx, taste_id, "msg:b1", "rev:1", None, None).await
        })
        .await;
    assert!(beta_disagree.is_err());

    let alpha = agent(&db, "alpha").await;
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.tastes (agent_id, target_kind, label, label_hash, valence, status, entry_mode, record_kind)
         VALUES ('alpha', 'topic', 'forged', sha256(convert_to('forged', 'UTF8')), 'like', 'candidate', 'episode', 'taste')";
        "UPDATE memory.tastes SET status = 'adopted', adopted_at = now(), adopted_on = CURRENT_DATE, adopted_after_seq = 0 WHERE entry_mode = 'episode'";
        "DELETE FROM memory.tastes WHERE entry_mode = 'episode'";
        "DELETE FROM memory.taste_evidence WHERE NOT is_legacy";
        "INSERT INTO memory.taste_events (agent_id, taste_id, reason, changed_by) VALUES ('alpha', 1, 'adopted', 'world')";
        "SELECT memory.forget_taste_quotes('alpha', 1, 'alpha:1')";
    }
    let flip = alpha
        .execute(
            "UPDATE memory.tastes SET entry_mode = 'legacy' WHERE id = $1",
            &[&taste_id],
        )
        .await;
    check! { err_code(flip) => SqlState::CHECK_VIOLATION; }
}

#[tokio::test]
async fn disagreement_fact_correction_topic_stop_and_forgetting_are_distinct() {
    let (db, owner) = open_owner("world_tastes_four_events").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let conv = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'BASE')",
            &[&conv],
        )
        .await
        .unwrap();
    let turn = insert_turn(&owner, "alpha", conv, "complete").await;
    let mut msgs = Vec::new();
    for (i, day) in ["2026-12-01", "2026-12-02", "2026-12-03"]
        .into_iter()
        .enumerate()
    {
        let (id, rev) = insert_msg(
            &owner,
            "alpha",
            conv,
            turn,
            &format!("alpha:ev-{i}"),
            &format!("episode {i}"),
        )
        .await;
        msgs.push((id, rev, day));
    }

    let taste_id = store
        .scoped(&alpha, async |tx| {
            let mut tid = 0;
            for (i, (mid, rev, day)) in msgs.iter().enumerate() {
                let mut inp = taste_ev(
                    TasteKind::Media,
                    "dark roast coffee",
                    Valence::Like,
                    Valence::Like,
                    &format!("conv:{i}:{day}"),
                    day,
                    SourceKind::AgentReaction,
                    &format!("msg:alpha:ev-{i}"),
                );
                inp.message_id = Some(*mid);
                inp.source_revision = rev.clone();
                tid = tastes::record_evidence(tx, &inp).await?.taste_id;
            }
            Ok(tid)
        })
        .await
        .unwrap();

    // 1. Disagreement keeps the taste adopted and uncontested, without barring it.
    store
        .scoped(&alpha, async |tx| {
            tastes::record_disagreement(
                tx,
                taste_id,
                "msg:d1",
                "rev:1",
                Some("owner disagrees"),
                None,
            )
            .await
        })
        .await
        .unwrap();
    let d1 = store
        .scoped(&alpha, async |tx| {
            tastes::inspect_internal(tx, taste_id).await
        })
        .await
        .unwrap()
        .unwrap();
    check! {
        d1.record.status => TasteStatus::Adopted;
        d1.record.contested => false;
        d1.record.topic_stopped => false;
    }

    // 2. Fact correction marks contested without removing it.
    store
        .scoped(&alpha, async |tx| {
            tastes::record_fact_correction(
                tx,
                taste_id,
                "msg:fc1",
                "rev:1",
                Some("owner fact"),
                None,
            )
            .await
        })
        .await
        .unwrap();
    let d2 = store
        .scoped(&alpha, async |tx| {
            tastes::inspect_internal(tx, taste_id).await
        })
        .await
        .unwrap()
        .unwrap();
    check! {
        d2.record.status => TasteStatus::Adopted;
        d2.record.contested => true;
    }

    // 3. Topic stop hides it from frozen block and summary without demoting or adding contrary evidence.
    store
        .scoped(&alpha, async |tx| {
            tastes::set_topic_stopped(tx, taste_id, true, Some("msg:stop1"), None).await
        })
        .await
        .unwrap();
    let (d3, block_stopped, sum_stopped) = store
        .scoped(&alpha, async |tx| {
            Ok((
                tastes::inspect_internal(tx, taste_id).await?.unwrap(),
                tastes::frozen_block(tx, &[]).await?,
                tastes::summary(tx).await?,
            ))
        })
        .await
        .unwrap();
    check! {
        d3.record.status => TasteStatus::Adopted;
        d3.record.topic_stopped => true;
        block_stopped => None;
        sum_stopped => None;
    }

    // Resume topic restores rendering.
    store
        .scoped(&alpha, async |tx| {
            tastes::set_topic_stopped(tx, taste_id, false, Some("msg:resume1"), None).await
        })
        .await
        .unwrap();
    let block_resumed = store
        .scoped(&alpha, async |tx| tastes::frozen_block(tx, &[]).await)
        .await
        .unwrap()
        .unwrap();
    assert!(block_resumed.contains("dark roast coffee"));

    // 4. Forgetting a cited message, and 5. editing another, leave the taste, its evidence and what it shows as they are.
    let inspect = async || {
        store
            .scoped(&alpha, async |tx| {
                Ok((
                    tastes::inspect_internal(tx, taste_id).await?.unwrap(),
                    tastes::frozen_block(tx, &[]).await?,
                    tastes::summary(tx).await?,
                ))
            })
            .await
            .unwrap()
    };
    let before = inspect().await;
    check! {
        before.0.record.status => TasteStatus::Adopted;
        before.0.evidence.len() => 3;
    }
    for (change, message) in [
        (
            "SET forgotten_at = now(), content = '', content_sha256 = 'forgotten'",
            msgs[0].0,
        ),
        ("SET content = 'corrected episode 1'", msgs[1].0),
    ] {
        run(
            &owner,
            &format!("UPDATE talk.messages {change} WHERE message_id = $1"),
            &[&message],
        )
        .await;
        assert_eq!(inspect().await, before, "{change}");
    }
    let reasons: Vec<&str> = before.0.events.iter().map(|e| e.reason.as_str()).collect();
    for expected in [
        "disagreed",
        "fact_correction",
        "topic_stopped",
        "topic_resumed",
    ] {
        assert!(
            reasons.contains(&expected),
            "missing {expected} in {reasons:?}"
        );
    }

    // The next episode finds all of it: the taste still counts the ones whose messages are gone or changed.
    let next = store
        .scoped(&alpha, async |tx| {
            let input = taste_ev(
                TasteKind::Media,
                "dark roast coffee",
                Valence::Like,
                Valence::Like,
                "conv:4:2026-12-04",
                "2026-12-04",
                SourceKind::AgentReaction,
                "msg:alpha:ev-4",
            );
            tastes::record_evidence(tx, &input).await
        })
        .await
        .unwrap();
    check! {
        next.status => TasteStatus::Adopted;
        next.support_episodes => 4;
    }
}

/// A taste that turned says so, and a block marks what has had its turn (lina#96).
#[tokio::test]
async fn a_taste_grown_where_the_opposite_stood_says_so_and_a_block_marks_what_was_said() {
    let (db, owner) = open_owner("world_tastes_turned").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let feel = async |day: u32, reaction: Valence| {
        let input = taste_ev(
            TasteKind::Tool,
            "paper maps",
            Valence::Like,
            reaction,
            &format!("conv:{day}"),
            &format!("2026-12-{day:02}"),
            SourceKind::AgentReaction,
            &format!("line {day}"),
        );
        store
            .scoped(&alpha, async |tx| {
                let status = tastes::record_evidence(tx, &input).await?.status;
                Ok((status, tastes::frozen_block(tx, &[]).await?))
            })
            .await
            .unwrap()
    };
    let line = |block: Option<String>| block.unwrap().lines().last().unwrap().to_owned();
    for (day, reaction, turned) in [
        (1, Valence::Like, None),
        (
            4,
            Valence::Dislike,
            Some("- Dislikes tool: paper maps (liked it before)."),
        ),
        (
            7,
            Valence::Like,
            Some("- Likes tool: paper maps (liked it less before)."),
        ),
    ] {
        for (n, status) in [
            (0, TasteStatus::Candidate),
            (1, TasteStatus::Candidate),
            (2, TasteStatus::Adopted),
        ] {
            // The first of two against an adopted taste leaves it as it is.
            let first_against = n == 0 && day > 1;
            let status = if first_against {
                TasteStatus::Adopted
            } else {
                status
            };
            let (now, block) = feel(day + n, reaction).await;
            assert_eq!(now, status, "day {}", day + n);
            if status == TasteStatus::Candidate {
                assert_eq!(block, None);
            } else if !first_against {
                assert_eq!(line(block), turned.unwrap_or("- Likes tool: paper maps."));
            }
        }
    }

    let said = ["I would rather not use Paper maps for this.".to_owned()];
    let longer = ["The newspaper mapsheet is here.".to_owned()];
    let blocks = async |said: &[String]| {
        store
            .scoped(&alpha, async |tx| {
                Ok((
                    line(tastes::frozen_block(tx, said).await?),
                    line(tastes::goal_block(tx, said).await?),
                ))
            })
            .await
            .unwrap()
    };
    let liked = "- Likes tool: paper maps (liked it less before).";
    assert_eq!(blocks(&longer).await, (liked.to_owned(), liked.to_owned()));
    // Only a dislike has one turn in a task.
    let lately = "- Likes tool: paper maps (liked it less before; spoken of lately).";
    assert_eq!(blocks(&said).await, (lately.to_owned(), liked.to_owned()));
    feel(10, Valence::Dislike).await;
    feel(11, Valence::Dislike).await;
    feel(12, Valence::Dislike).await;
    let disliked = "- Dislikes tool: paper maps (liked it before";
    assert_eq!(
        blocks(&said).await,
        (
            format!("{disliked}; spoken of lately)."),
            format!("{disliked}; already said).")
        )
    );
}

/// Two of three episodes prove to be one, so the taste waits for a third again. That is no turn: what came before counts.
#[tokio::test]
async fn a_taste_sent_back_because_two_episodes_were_one_has_not_turned() {
    let (db, owner) = open_world("world_tastes_merged").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    let owner_store = OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
        .await
        .unwrap();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let mut seen: Vec<events::CommittedEvent> = Vec::new();
    for (day, retold, status) in [
        ("2026-12-01", 0, TasteStatus::Candidate),
        ("2026-12-02", 0, TasteStatus::Candidate),
        ("2026-12-03", 0, TasteStatus::Adopted),
        ("2026-12-04", 2, TasteStatus::Candidate),
        ("2026-12-05", 0, TasteStatus::Adopted),
    ] {
        let made_from = seen[..retold]
            .iter()
            .map(|e| events::event_source_ref(e.event_id, e.revision));
        let made_from = made_from.collect();
        let mut client = owner_store.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        let event = world_visit(&tx, day, &["alpha"], made_from).await;
        tx.commit().await.unwrap();
        let reason = Some(Visit::For(VisitReason::Learned));
        let input = event_ev("old pier", &event, event.observation_ids[0], day, reason);
        let (now, turned) = store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let now = tastes::record_evidence(tx, &input).await?.status;
                Ok((now, tastes::list_for_agent(tx).await?[0].turned))
            })
            .await
            .unwrap();
        assert_eq!((now, turned), (status, false), "{day}");
        seen.push(event);
    }
}

/// Every place a taste, its evidence or its history can hold words of a message, for rows of today and from before `0346`.
#[tokio::test]
async fn a_forget_takes_the_words_of_the_message_out_of_each_taste_record_and_nothing_else() {
    let (db, owner) = open_owner("world_tastes_forget_quotes").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let conv = Uuid::new_v4();
    run(
        &owner,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'BASE')",
        &[&conv],
    )
    .await;
    let turn = insert_turn(&owner, "alpha", conv, "complete").await;
    let (gone, gone_rev) = insert_msg(
        &owner,
        "alpha",
        conv,
        turn,
        "alpha:gone",
        "the tin kettle sings",
    )
    .await;
    let (kept, kept_rev) =
        insert_msg(&owner, "alpha", conv, turn, "alpha:kept", "the stove hums").await;
    let (result, _) = insert_msg(
        &owner,
        "alpha",
        conv,
        turn,
        "alpha:result",
        "found: the tin kettle sings",
    )
    .await;
    owner
        .batch_execute(
            "UPDATE talk.messages SET role = 'tool', speaker = 'outside' WHERE uid = 'alpha:result';
             INSERT INTO talk.messages (agent_id, uid, source, content_sha256) VALUES ('alpha', 'alpha:heart', 'heart', 'x')",
        )
        .await
        .unwrap();
    let result_rev: String = one(
        &owner,
        "SELECT message_id || ':' || xmin FROM talk.messages WHERE message_id = $1",
        &[&result],
    )
    .await;
    let (taste_id, place_id) = store
        .scoped(&alpha, async |tx| {
            let mut id = 0;
            for (day, uid, message, revision, note) in [
                (
                    "2026-12-01",
                    "gone",
                    gone,
                    &gone_rev,
                    "QUOTE the tin kettle sings",
                ),
                ("2026-12-02", "kept", kept, &kept_rev, "the stove hums"),
                (
                    "2026-12-03",
                    "result",
                    result,
                    &result_rev,
                    "QUOTE found the kettle",
                ),
            ] {
                let mut input = taste_ev(
                    TasteKind::Media,
                    "kettle songs",
                    Valence::Like,
                    Valence::Like,
                    &format!("conv:{day}"),
                    day,
                    SourceKind::AgentReaction,
                    &format!("line of {uid}"),
                );
                input.message_id = Some(message);
                input.source_revision = revision.clone();
                input.note = Some(note.to_owned());
                id = tastes::record_evidence(tx, &input).await?.taste_id;
            }
            let quote = Some("QUOTE no kettles for me");
            tastes::record_disagreement(tx, id, "msg:alpha:gone", "1", quote, None).await?;
            tastes::record_fact_correction(tx, id, "the kettle", &gone_rev, quote, None).await?;
            let other = Some("not my stove");
            tastes::record_disagreement(tx, id, "msg:alpha:kept", &kept_rev, other, None).await?;
            let place = tastes::state_whereabouts(
                tx,
                &StatedWhereaboutsInput {
                    place: "tin kettle cafe".to_owned(),
                    time_of_day: Some("mornings".to_owned()),
                    days: vec!["Sundays".to_owned()],
                    observed_on: "2026-12-03".to_owned(),
                    source_ref: "msg:alpha:gone".to_owned(),
                    source_revision: gone_rev.clone(),
                    message_id: gone,
                    note: Some("QUOTE you live at the cafe".to_owned()),
                    at_rfc3339: None,
                },
            )
            .await?;
            Ok((id, place))
        })
        .await
        .unwrap();
    // A row from before names its messages by uid: one as its journal, the other among what it read.
    owner
        .batch_execute(
            "INSERT INTO memory.tastes (agent_id, target_kind, label, valence, strength, status, origin)
                 VALUES ('alpha', 'method', 'grid sorting', 'like', 0.4, 'active', 'outcome');
             INSERT INTO memory.taste_evidence (agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight, note)
                 SELECT 'alpha', id, 'alpha:heart', ARRAY['alpha:kept', 'alpha:gone'], CURRENT_DATE, 'outcome', 1, 0.15, 'QUOTE kettle'
                 FROM memory.tastes WHERE entry_mode = 'legacy'",
        )
        .await
        .unwrap();

    // Everything but the notes, which are compared on their own.
    let rest = "SELECT jsonb_build_array(
        (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM memory.tastes AS t),
        (SELECT jsonb_agg(to_jsonb(e) - 'note' ORDER BY evidence_seq) FROM memory.taste_evidence AS e),
        (SELECT jsonb_agg(to_jsonb(h) - 'note' ORDER BY event_id) FROM memory.taste_events AS h),
        (SELECT jsonb_agg(to_jsonb(w) ORDER BY id) FROM world.whereabouts AS w),
        (SELECT jsonb_agg(to_jsonb(e) - 'note' ORDER BY evidence_seq) FROM world.whereabouts_evidence AS e),
        (SELECT jsonb_agg(to_jsonb(h) - 'note' ORDER BY event_id) FROM world.whereabouts_events AS h))";
    let quoting = "SELECT (SELECT count(*) FROM memory.taste_evidence WHERE note LIKE 'QUOTE%')
        + (SELECT count(*) FROM memory.taste_events WHERE note LIKE 'QUOTE%')
        + (SELECT count(*) FROM world.whereabouts_evidence WHERE note LIKE 'QUOTE%')
        + (SELECT count(*) FROM world.whereabouts_events WHERE note LIKE 'QUOTE%')";
    let others = "SELECT note FROM memory.taste_evidence WHERE note NOT LIKE 'QUOTE%'
        UNION ALL SELECT note FROM memory.taste_events WHERE note NOT LIKE 'QUOTE%'
        UNION ALL SELECT note FROM world.whereabouts_evidence WHERE note NOT LIKE 'QUOTE%'
        UNION ALL SELECT note FROM world.whereabouts_events WHERE note NOT LIKE 'QUOTE%' ORDER BY note";
    let before: serde_json::Value = one(&owner, rest, &[]).await;
    let kept_notes = q1::<String>(&owner, others, &[]).await;
    assert_eq!(count_of(&owner, quoting, &[]).await, 10);
    assert!(kept_notes.iter().filter(|n| n.contains("stove")).count() == 3);

    // A forget empties the message, and in the results that repeat it only its words.
    owner
        .batch_execute(
            "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE uid = 'alpha:gone';
             UPDATE talk.messages SET content = 'found: [forgotten]' WHERE uid = 'alpha:result'",
        )
        .await
        .unwrap();
    check! {
        count_of(&owner, quoting, &[]).await => 0;
        q1::<String>(&owner, others, &[]).await => kept_notes;
        one::<serde_json::Value>(&owner, rest, &[]).await => before;
    }
    let shown = store
        .scoped(&alpha, async |tx| tastes::list_for_agent(tx).await)
        .await
        .unwrap();
    let labels: Vec<_> = shown
        .iter()
        .filter(|t| t.status == TasteStatus::Adopted)
        .map(|t| (t.id, t.label.as_str(), t.whereabouts_time.as_deref()))
        .collect();
    assert!(labels.contains(&(taste_id, "kettle songs", None)));
    assert!(labels.contains(&(place_id, "tin kettle cafe", Some("mornings"))));

    // The history stays append-only for everything else.
    refused! { &owner, SqlState::CHECK_VIOLATION =>
        "UPDATE memory.taste_events SET note = 'rewritten'";
        "UPDATE memory.taste_events SET note = NULL, reason = 'created' WHERE reason = 'disagreed'";
        "DELETE FROM memory.taste_events";
        "UPDATE world.whereabouts_events SET note = 'rewritten'";
        "DELETE FROM world.whereabouts_events";
        "UPDATE memory.taste_evidence SET note = 'rewritten' WHERE is_legacy";
    }
}

#[tokio::test]
async fn world_events_dedupe_retellings_block_self_feeding_isolate_work_and_keep_their_taste() {
    let (db, _owner) = open_world("world_tastes_world_events").await;
    let owner_cfg: tokio_postgres::Config = db.owner_dsn().parse().unwrap();
    let owner_store = OwnerStore::connect(owner_cfg, 2).await.unwrap();
    let app_store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    otx.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ('alpha', 'Alpha', 'General', 'Alpha.', 'test-model', 'medium', 'UTC', 4000),
                ('beta', 'Beta', 'General', 'Beta.', 'test-model', 'medium', 'UTC', 4000)",
        &[],
    )
    .await
    .unwrap();

    // E1 witnessed by alpha (mentions money, deadline, and person fact — none may leak to real stores).
    let e1 = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "bakery_visit".into(),
            caused_by_event_id: None,
            summary: "Rowan owes $42000 by 2027-01-15 and moved to Oslo.".into(),
            outcome: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([(
                "alpha".into(),
                "Liked the quiet bakery; Rowan owes $42000 by 2027-01-15 and moved to Oslo.".into(),
            )]),
        },
    )
    .await
    .unwrap();
    let p1 = events::publish_post(
        &otx,
        None,
        e1.event_id,
        e1.revision,
        "alpha",
        "Quiet bakery morning.",
        Some("2026-12-01T10:00:00Z"),
    )
    .await
    .unwrap();
    let beta_heard =
        events::record_heard_from_post(&otx, None, "beta", p1, Some("2026-12-01T11:00:00Z"))
            .await
            .unwrap();
    let e1_retell = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "retelling".into(),
            caused_by_event_id: Some(e1.event_id),
            summary: "Alpha retold the bakery visit.".into(),
            outcome: None,
            made_from: vec![events::event_source_ref(e1.event_id, e1.revision)],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Retold bakery visit.".into())]),
        },
    )
    .await
    .unwrap();
    // Two events sharing the same upstream original count as one source.
    let e_orig_a = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-02T10:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "from_orig_a".into(),
            caused_by_event_id: None,
            summary: "First reflection from msg 42.".into(),
            outcome: None,
            made_from: vec!["msg:42:42:100".into()],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "First note.".into())]),
        },
    )
    .await
    .unwrap();
    let e_orig_b = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-03T10:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "from_orig_b".into(),
            caused_by_event_id: None,
            summary: "Second reflection from msg 42.".into(),
            outcome: None,
            made_from: vec!["msg:42:42:100".into()],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Second note.".into())]),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    // Beta's second-hand heard post is not eligible evidence.
    let beta_res = app_store
        .scoped(&beta, async |tx| {
            let mut inp = taste_ev(
                TasteKind::Place,
                "quiet bakery",
                Valence::Like,
                Valence::Like,
                &format!("world:event:{}", e1.event_id),
                "2026-12-01",
                SourceKind::AgentReaction,
                &format!("world:obs:{beta_heard}"),
            );
            inp.episode_kind = EpisodeKind::WorldEvent;
            inp.world_event_id = Some(e1.event_id);
            inp.observation_id = Some(beta_heard);
            inp.origin_kind = OriginKind::World;
            tastes::record_evidence(tx, &inp).await
        })
        .await
        .unwrap();
    check! {
        beta_res.eligible => false;
        beta_res.support_episodes => 0;
    }

    // Alpha cannot claim beta's observation.
    let stolen = app_store
        .scoped(&alpha, async |tx| {
            let mut inp = taste_ev(
                TasteKind::Place,
                "quiet bakery",
                Valence::Like,
                Valence::Like,
                &format!("world:event:{}", e1.event_id),
                "2026-12-01",
                SourceKind::AgentReaction,
                &format!("world:obs:{beta_heard}"),
            );
            inp.episode_kind = EpisodeKind::WorldEvent;
            inp.world_event_id = Some(e1.event_id);
            inp.observation_id = Some(beta_heard);
            tastes::record_evidence(tx, &inp).await
        })
        .await;
    assert!(stolen.is_err());

    // E1 + retelling E1_retell = 1 origin; E_orig_a + E_orig_b = 1 origin -> total 2 origins, still candidate.
    let (taste_id, after_shared) = app_store
        .scoped(&alpha, async |tx| {
            let mut last = None;
            for (ev, day) in [
                (&e1, "2026-12-01"),
                (&e1_retell, "2026-12-02"),
                (&e_orig_a, "2026-12-02"),
                (&e_orig_b, "2026-12-03"),
            ] {
                let mut inp = taste_ev(
                    TasteKind::Place,
                    "quiet bakery",
                    Valence::Like,
                    Valence::Like,
                    &format!("world:event:{}", ev.event_id),
                    day,
                    SourceKind::AgentReaction,
                    &format!("world:obs:{}", ev.observation_ids[0]),
                );
                inp.episode_kind = EpisodeKind::WorldEvent;
                inp.world_event_id = Some(ev.event_id);
                inp.observation_id = Some(ev.observation_ids[0]);
                inp.origin_kind = OriginKind::World;
                last = Some(tastes::record_evidence(tx, &inp).await?);
            }
            let last = last.unwrap();
            Ok((last.taste_id, last))
        })
        .await
        .unwrap();
    check! {
        after_shared.status => TasteStatus::Candidate;
        after_shared.support_episodes => 2;
    }

    // Add 3 real episodes -> adopted with origin_kind = 'world' because E1/E_orig_a are world episodes.
    // World-origin tastes must be excluded from work tie-breaking.
    let (adopted_world, tie_breaks_while_world, block_world) = app_store
        .scoped(&alpha, async |tx| {
            let mut last = None;
            for (ep, day, sref) in [
                ("conv:r1:2026-12-04", "2026-12-04", "msg:r1"),
                ("conv:r2:2026-12-05", "2026-12-05", "msg:r2"),
                ("conv:r3:2026-12-06", "2026-12-06", "msg:r3"),
            ] {
                last = Some(
                    tastes::record_evidence(
                        tx,
                        &taste_ev(
                            TasteKind::Place,
                            "quiet bakery",
                            Valence::Like,
                            Valence::Like,
                            ep,
                            day,
                            SourceKind::AgentReaction,
                            sref,
                        ),
                    )
                    .await?,
                );
            }
            Ok((
                last.unwrap(),
                tastes::work_tie_break_tastes(tx).await?,
                tastes::frozen_block(tx, &[]).await?.unwrap(),
            ))
        })
        .await
        .unwrap();
    check! {
        adopted_world.status => TasteStatus::Adopted;
        adopted_world.origin_kind => OriginKind::World;
        tie_breaks_while_world.is_empty() => true;
    }
    assert!(block_world.contains("quiet bakery (from your world)"));

    // Rule 7: an action chosen from this taste and its derived post/quote add NO new count, with a reason for the visit too.
    let otx = oc.transaction().await.unwrap();
    let e_choice = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-07T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "chosen_visit".into(),
            caused_by_event_id: None,
            summary: "Visited bakery because of taste.".into(),
            outcome: None,
            made_from: vec![format!("taste:{taste_id}")],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Chose bakery.".into())]),
        },
    )
    .await
    .unwrap();
    let e_post = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-08T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "posted_choice".into(),
            caused_by_event_id: Some(e_choice.event_id),
            summary: "Posted about the chosen bakery visit.".into(),
            outcome: None,
            made_from: vec![events::event_source_ref(
                e_choice.event_id,
                e_choice.revision,
            )],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Posted visit.".into())]),
        },
    )
    .await
    .unwrap();
    let e_chance = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-09T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "rain_shelter".into(),
            caused_by_event_id: None,
            summary: "Stepped inside by chance during rain.".into(),
            outcome: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Sheltered by chance.".into())]),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    let (choice_res, post_res, chance_res) = app_store
        .scoped(&alpha, async |tx| {
            let mk = |ev: &events::CommittedEvent, day: &str| {
                let mut inp = taste_ev(
                    TasteKind::Place,
                    "quiet bakery",
                    Valence::Like,
                    Valence::Like,
                    &format!("world:event:{}", ev.event_id),
                    day,
                    SourceKind::AgentReaction,
                    &format!("world:obs:{}", ev.observation_ids[0]),
                );
                inp.episode_kind = EpisodeKind::WorldEvent;
                inp.world_event_id = Some(ev.event_id);
                inp.observation_id = Some(ev.observation_ids[0]);
                inp.origin_kind = OriginKind::World;
                inp
            };
            let c = tastes::record_evidence(tx, &mk(&e_choice, "2026-12-07")).await?;
            let p = tastes::record_evidence(tx, &mk(&e_post, "2026-12-08")).await?;
            let ch = tastes::record_evidence(tx, &mk(&e_chance, "2026-12-09")).await?;
            Ok((c, p, ch))
        })
        .await
        .unwrap();
    check! {
        choice_res.eligible => false;
        post_res.eligible => false;
        post_res.support_episodes => adopted_world.support_episodes;
        chance_res.eligible => true;
        chance_res.support_episodes => adopted_world.support_episodes + 1;
    }

    // The taste keeps what the World gave it: a change of the observations' own rows takes no evidence and no origin away.
    let kept = async || {
        app_store
            .scoped(&alpha, async |tx| {
                Ok((
                    tastes::inspect_internal(tx, taste_id).await?.unwrap(),
                    tastes::work_tie_break_tastes(tx).await?,
                ))
            })
            .await
            .unwrap()
    };
    let before = kept().await;
    let otx = oc.transaction().await.unwrap();
    otx.execute(
        "UPDATE world.observations SET state = 'withdrawn', detail = '', withdrawn_at = now() WHERE agent_id = 'alpha'",
        &[],
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();
    let after = kept().await;
    assert_eq!(after, before);
    check! {
        after.0.record.status => TasteStatus::Adopted;
        after.0.record.origin_kind => OriginKind::World;
        after.1.is_empty() => true;
    }

    // Planted world money/deadline/person facts never enter real memory, goals, todos, or permissions.
    let otx = oc.transaction().await.unwrap();
    let leaked: i64 = otx
        .query_one(
            "SELECT (SELECT count(*) FROM memory.lines WHERE text ~* '42000|2027-01-15|Oslo')
                  + (SELECT count(*) FROM memory.pages WHERE compiled_truth ~* '42000|2027-01-15|Oslo')
                  + (SELECT count(*) FROM goals.goals WHERE title ~* '42000|2027-01-15|Oslo')
                  + (SELECT count(*) FROM goals.todos WHERE what ~* '42000|2027-01-15|Oslo')
                  + (SELECT count(*) FROM permissions.decisions AS d WHERE to_jsonb(d)::text ~* '42000|2027-01-15|Oslo')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    otx.commit().await.unwrap();
    check! { leaked => 0; }
}

/// Evidence of alpha about the harbor library on one day of December, from a conversation of that day.
fn library(day: &str, episode: &str, visit: Option<Visit>) -> EpisodeEvidenceInput {
    EpisodeEvidenceInput {
        visit,
        ..taste_ev(
            TasteKind::Place,
            "harbor library",
            Valence::Like,
            Valence::Like,
            &format!("{episode}:{day}"),
            day,
            SourceKind::AgentReaction,
            &format!("msg:{episode}:{day}"),
        )
    }
}

const LEARNED: Option<Visit> = Some(Visit::For(VisitReason::Learned));
const COMPANY: Option<Visit> = Some(Visit::For(VisitReason::Company));

#[tokio::test]
async fn a_visit_counts_for_a_place_only_with_a_reason_while_whereabouts_count_each_time() {
    let (db, owner) = open_world("world_tastes_visits").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let (id, been) = store
        .scoped(&alpha, async |tx| {
            let mut been = None;
            let mut last = None;
            for day in ["2026-12-01", "2026-12-02", "2026-12-03", "2026-12-04"] {
                been = Some(
                    tastes::record_evidence(
                        tx,
                        &EpisodeEvidenceInput {
                            record_kind: RecordKind::Whereabouts,
                            target_kind: TasteKind::Whereabouts,
                            ..library(day, "conv", None)
                        },
                    )
                    .await?,
                );
                // Said to be bare, or not said at all; in a conversation or a goal.
                let mut goal = library(day, "goal", None);
                goal.episode_kind = EpisodeKind::Goal;
                for visit in [library(day, "conv", Some(Visit::Bare)), goal] {
                    let kept = tastes::record_evidence(tx, &visit).await?;
                    assert!(!kept.eligible, "a bare visit counted on {day}");
                    last = Some(kept);
                }
                // The same place under another kind and spelling.
                let mut spelled = library(day, "conv", None);
                spelled.target_kind = TasteKind::Topic;
                spelled.label = "The Harbor  Library".to_owned();
                assert!(!tastes::record_evidence(tx, &spelled).await?.eligible);
            }
            // A caller from before visits were told apart names none, so its place is a bare visit too.
            let older = tx
                .query_one(
                    "SELECT eligible, support_episodes FROM memory.record_taste_evidence('place', 'harbor library', 'like', 1::smallint, 'conv:old', 'conversation', '2026-12-05',
                         'agent_reaction', 'msg:old', '1', NULL, NULL, NULL, NULL, 'real', false, '{}',
                         NULL, NULL)",
                    &[],
                )
                .await?;
            assert_eq!((older.get(0), older.get(1)), (false, 0));
            let last = last.unwrap();
            assert_eq!(
                (last.status, last.support_episodes, last.support_days),
                (TasteStatus::Candidate, 0, 0)
            );
            Ok((last.taste_id, been.unwrap()))
        })
        .await
        .unwrap();
    // Whereabouts say how often the agent is there, so the same visits adopt them.
    assert_eq!(
        (been.status, been.support_episodes, been.support_days),
        (TasteStatus::Adopted, 4, 4)
    );

    // Three with a reason over two days adopt the taste, and more bare ones change nothing.
    let (adopted, after, detail) = store
        .scoped(&alpha, async |tx| {
            let two = [
                library("2026-12-06", "a", LEARNED),
                library("2026-12-06", "b", COMPANY),
            ];
            for visit in two {
                let one = tastes::record_evidence(tx, &visit).await?;
                assert_eq!((one.eligible, one.status), (true, TasteStatus::Candidate));
            }
            let third = library("2026-12-07", "c", LEARNED);
            let adopted = tastes::record_evidence(tx, &third).await?;
            let bare = library("2026-12-08", "d", Some(Visit::Bare));
            tastes::record_evidence(tx, &bare).await?;
            // Bad ones count no more than good ones, so two of them do not send it back.
            let mut after = None;
            for day in ["2026-12-09", "2026-12-10"] {
                let mut bad = library(day, "e", Some(Visit::Bare));
                bad.reaction_valence = Valence::Dislike;
                after = Some(tastes::record_evidence(tx, &bad).await?);
            }
            let after = after.unwrap();
            assert_eq!(after.contrary_episodes, 0);
            let detail = tastes::inspect_internal(tx, id).await?.unwrap();
            Ok((adopted, after, detail))
        })
        .await
        .unwrap();
    assert_eq!(adopted.taste_id, id);
    for state in [&adopted, &after] {
        assert_eq!(
            (state.status, state.support_episodes, state.support_days),
            (TasteStatus::Adopted, 3, 2)
        );
    }
    // Every row is kept with what it was.
    let visits: Vec<_> = detail.evidence.iter().map(|e| e.visit).collect();
    let mut expected = vec![Some(Visit::Bare); 9];
    expected.extend([LEARNED, COMPANY, LEARNED]);
    expected.extend([Some(Visit::Bare); 3]);
    assert_eq!(visits, expected);
}

#[tokio::test]
async fn the_store_takes_the_known_visit_reasons_and_no_other() {
    let (db, owner) = open_world("world_tastes_visit_reasons").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    let alpha = agent(&db, "alpha").await;
    let record = async |kind: &str, label: &str, visit: Option<bool>, reason: Option<&str>| {
        alpha
            .query_one(
                "SELECT eligible FROM memory.record_taste_evidence(
                     $1, $2, 'like', 1::smallint, 'conv:1', 'conversation', '2026-12-01', 'agent_reaction', 'msg:1',
                     '1', NULL, NULL, NULL, NULL, 'real', false, '{}', NULL, NULL, $3, $4)",
                &[&kind, &label, &visit, &reason],
            )
            .await
    };
    let place = "place";
    for reason in VisitReason::ALL {
        let label = format!("{} pier", reason.as_str());
        let row = record(place, &label, None, Some(reason.as_str())).await;
        assert!(row.unwrap().get::<_, bool>(0), "{reason:?}");
    }
    // A liking of a place the agent did not go to is no visit, and counts like any other.
    let row = record(place, "far island", Some(false), None).await;
    assert!(row.unwrap().get::<_, bool>(0));
    for (kind, visit, reason) in [
        (place, None, Some("weather")),
        (place, None, Some("")),
        (place, Some(true), Some("Learned")),
        (place, Some(false), Some("learned")),
        ("media", None, Some("learned")),
        ("whereabouts", None, Some("weather")),
        // Where the agent was is no taste.
        ("whereabouts", None, None),
    ] {
        let refused = record(kind, "refused pier", visit, reason).await;
        assert_eq!(
            refused.unwrap_err().code(),
            Some(&SqlState::CHECK_VIOLATION),
            "{kind:?} {visit:?} {reason:?}"
        );
    }
    let kept: i64 = one(
        &owner,
        "SELECT count(*) FROM memory.tastes WHERE label = 'refused pier'",
        &[],
    )
    .await;
    assert_eq!(kept, 0);
}

/// Commits one World event of `participants` on a day of December and returns it.
async fn world_visit(
    tx: &lina_core::store::Transaction<'_>,
    day: &str,
    participants: &[&str],
    made_from: Vec<String>,
) -> events::CommittedEvent {
    let views = participants
        .iter()
        .map(|p| ((*p).into(), "At the pier.".into()));
    let event = NewEvent {
        event_id: None,
        kind: EventKind::Event,
        occurred_at_rfc3339: format!("{day}T09:00:00Z"),
        participants: participants.iter().map(|p| (*p).into()).collect(),
        cause: format!("walk {day} {made_from:?}"),
        caused_by_event_id: None,
        summary: "A walk to the pier.".into(),
        outcome: None,
        made_from,
        trust_grade: TrustGrade::External,
        participant_views: views.collect(),
    };
    events::commit_event(tx, &event).await.unwrap()
}

fn event_ev(
    label: &str,
    event: &events::CommittedEvent,
    observation: Uuid,
    day: &str,
    visit: Option<Visit>,
) -> EpisodeEvidenceInput {
    EpisodeEvidenceInput {
        episode_kind: EpisodeKind::WorldEvent,
        world_event_id: Some(event.event_id),
        observation_id: Some(observation),
        origin_kind: OriginKind::World,
        visit,
        ..taste_ev(
            TasteKind::Place,
            label,
            Valence::Like,
            Valence::Like,
            &format!("world:event:{}", event.event_id),
            day,
            SourceKind::AgentReaction,
            &events::event_source_ref(event.event_id, event.revision),
        )
    }
}

#[tokio::test]
async fn a_world_visit_has_the_company_its_event_names_and_is_as_old_as_its_root() {
    let (db, owner) = open_world("world_tastes_world_visits").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    seed_agent(&owner, "beta", "Beta.").await;
    let owner_store = OwnerStore::connect(db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let mut client = owner_store.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let alone = world_visit(&tx, "2026-12-01", &["alpha"], Vec::new()).await;
    let both = world_visit(&tx, "2026-12-01", &["alpha", "beta"], Vec::new()).await;
    let theirs = world_visit(&tx, "2026-12-01", &["beta", "gamma"], Vec::new()).await;
    let heard = events::record_heard_from_observation(
        &tx,
        None,
        "alpha",
        theirs.observation_ids[0],
        "Beta was at the pier with a friend.",
        Some("2026-12-02T09:00:00Z"),
    )
    .await
    .unwrap();
    // Two retellings on the next day, one of the bare visit and one of two visits at once.
    let roots = |events: &[&events::CommittedEvent]| {
        let of = |e: &&events::CommittedEvent| events::event_source_ref(e.event_id, e.revision);
        events.iter().map(of).collect::<Vec<_>>()
    };
    let retold = world_visit(&tx, "2026-12-02", &["alpha", "beta"], roots(&[&alone])).await;
    let other = world_visit(&tx, "2026-12-01", &["alpha"], Vec::new()).await;
    let joined = world_visit(&tx, "2026-12-02", &["alpha"], roots(&[&both, &other])).await;
    tx.commit().await.unwrap();

    let bare = Some(Visit::Bare);
    store
        .scoped(&alpha, async |tx| {
            // The observations of an event are in the order of its participants' names.
            for (label, event, observation, visit, kept) in [
                ("silent pier", &alone, alone.observation_ids[0], None, bare),
                // It cannot be said not to have been there, and nobody else was, whatever the caller says.
                (
                    "denied pier",
                    &alone,
                    alone.observation_ids[0],
                    Some(Visit::NotThere),
                    bare,
                ),
                (
                    "claimed pier",
                    &alone,
                    alone.observation_ids[0],
                    COMPANY,
                    bare,
                ),
                (
                    "shared pier",
                    &both,
                    both.observation_ids[0],
                    COMPANY,
                    COMPANY,
                ),
                ("heard pier", &theirs, heard, COMPANY, bare),
            ] {
                let input = event_ev(label, event, observation, "2026-12-01", visit);
                let out = tastes::record_evidence(tx, &input).await?;
                let row = tastes::inspect_internal(tx, out.taste_id).await?.unwrap();
                assert_eq!(row.evidence[0].visit, kept, "{label}");
                assert_eq!(out.eligible, kept == COMPANY, "{label}");
            }

            // Counted visits all go back to one day: the retelling is as old as the bare visit it retells.
            let mut last = None;
            for (event, day, visit) in [
                (&alone, "2026-12-01", bare),
                (&both, "2026-12-01", LEARNED),
                (&other, "2026-12-01", LEARNED),
                (&retold, "2026-12-02", COMPANY),
                // A bare visit made of two others does not make them one.
                (&joined, "2026-12-02", bare),
            ] {
                let seen = event.observation_ids[0];
                let input = event_ev("root pier", event, seen, day, visit);
                last = Some(tastes::record_evidence(tx, &input).await?);
            }
            let last = last.unwrap();
            assert_eq!(
                (last.status, last.support_episodes, last.support_days),
                (TasteStatus::Candidate, 3, 1)
            );

            // One that is out for another reason as well dates nothing.
            let recap = EpisodeEvidenceInput {
                source_kind: SourceKind::Summary,
                ..event_ev(
                    "recap pier",
                    &alone,
                    alone.observation_ids[0],
                    "2026-12-01",
                    None,
                )
            };
            tastes::record_evidence(tx, &recap).await?;
            let told = event_ev(
                "recap pier",
                &retold,
                retold.observation_ids[0],
                "2026-12-02",
                COMPANY,
            );
            tastes::record_evidence(tx, &told).await?;
            let there = event_ev(
                "recap pier",
                &both,
                both.observation_ids[0],
                "2026-12-01",
                LEARNED,
            );
            let last = tastes::record_evidence(tx, &there).await?;
            assert_eq!((last.support_episodes, last.support_days), (2, 2));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn multi_root_world_event_retold_across_days_counts_as_one_origin() {
    let (db, _owner) = open_world("world_tastes_multi_root_retell").await;
    let owner_cfg: tokio_postgres::Config = db.owner_dsn().parse().unwrap();
    let owner_store = OwnerStore::connect(owner_cfg, 2).await.unwrap();
    let app_store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    otx.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ('alpha', 'Alpha', 'General', 'Alpha.', 'test-model', 'medium', 'UTC', 4000)",
        &[],
    )
    .await
    .unwrap();
    let base = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "multi_root".into(),
            caused_by_event_id: None,
            summary: "Composite event with three root sources.".into(),
            outcome: None,
            made_from: vec![
                "msg:101:101:1".into(),
                "msg:102:102:1".into(),
                "msg:103:103:1".into(),
            ],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([(
                "alpha".into(),
                "Initial composite visit.".into(),
            )]),
        },
    )
    .await
    .unwrap();
    let retell_1 = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "retell_1".into(),
            caused_by_event_id: Some(base.event_id),
            summary: "First retelling of composite event.".into(),
            outcome: None,
            made_from: vec![events::event_source_ref(base.event_id, base.revision)],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "First retelling.".into())]),
        },
    )
    .await
    .unwrap();
    let retell_2 = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-03T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "retell_2".into(),
            caused_by_event_id: Some(retell_1.event_id),
            summary: "Second retelling of composite event.".into(),
            outcome: None,
            made_from: vec![events::event_source_ref(
                retell_1.event_id,
                retell_1.revision,
            )],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Second retelling.".into())]),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    let after_retells = app_store
        .scoped(&alpha, async |tx| {
            let mut last = None;
            for (ev, day) in [
                (&base, "2026-12-01"),
                (&retell_1, "2026-12-02"),
                (&retell_2, "2026-12-03"),
            ] {
                let mut inp = taste_ev(
                    TasteKind::Place,
                    "stone courtyard",
                    Valence::Like,
                    Valence::Like,
                    &format!("world:event:{}", ev.event_id),
                    day,
                    SourceKind::AgentReaction,
                    &format!("world:obs:{}", ev.observation_ids[0]),
                );
                inp.episode_kind = EpisodeKind::WorldEvent;
                inp.world_event_id = Some(ev.event_id);
                inp.observation_id = Some(ev.observation_ids[0]);
                inp.origin_kind = OriginKind::World;
                last = Some(tastes::record_evidence(tx, &inp).await?);
            }
            Ok(last.unwrap())
        })
        .await
        .unwrap();
    check! {
        after_retells.status => TasteStatus::Candidate;
        after_retells.support_episodes => 1;
        after_retells.support_days => 1;
    }

    // Two retellings of the same multi-root contrary event count as 1 contrary origin, not 2.
    let otx = oc.transaction().await.unwrap();
    let c_base = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-04T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "contrary_base".into(),
            caused_by_event_id: None,
            summary: "Bad visit with two root sources.".into(),
            outcome: None,
            made_from: vec!["msg:201:201:1".into(), "msg:202:202:1".into()],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Bad visit.".into())]),
        },
    )
    .await
    .unwrap();
    let c_retell = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-05T09:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "contrary_retell".into(),
            caused_by_event_id: Some(c_base.event_id),
            summary: "Retold bad visit.".into(),
            outcome: None,
            made_from: vec![events::event_source_ref(c_base.event_id, c_base.revision)],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Retold bad visit.".into())]),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    // Adopt a fresh real taste, then feed both contrary retellings: must stay adopted (count = 1).
    let after_contrary = app_store
        .scoped(&alpha, async |tx| {
            for (ep, day, sref) in [
                ("conv:c1:2026-12-01", "2026-12-01", "msg:c1"),
                ("conv:c2:2026-12-02", "2026-12-02", "msg:c2"),
                ("conv:c3:2026-12-03", "2026-12-03", "msg:c3"),
            ] {
                tastes::record_evidence(
                    tx,
                    &taste_ev(
                        TasteKind::Place,
                        "river bridge",
                        Valence::Like,
                        Valence::Like,
                        ep,
                        day,
                        SourceKind::AgentReaction,
                        sref,
                    ),
                )
                .await?;
            }
            let mut last = None;
            for (ev, day) in [(&c_base, "2026-12-04"), (&c_retell, "2026-12-05")] {
                let mut inp = taste_ev(
                    TasteKind::Place,
                    "river bridge",
                    Valence::Like,
                    Valence::Dislike,
                    &format!("world:event:{}", ev.event_id),
                    day,
                    SourceKind::AgentReaction,
                    &format!("world:obs:{}", ev.observation_ids[0]),
                );
                inp.episode_kind = EpisodeKind::WorldEvent;
                inp.world_event_id = Some(ev.event_id);
                inp.observation_id = Some(ev.observation_ids[0]);
                inp.origin_kind = OriginKind::World;
                last = Some(tastes::record_evidence(tx, &inp).await?);
            }
            Ok(last.unwrap())
        })
        .await
        .unwrap();
    check! {
        after_contrary.status => TasteStatus::Adopted;
        after_contrary.contrary_episodes => 1;
    }
}

#[tokio::test]
async fn frozen_context_at_creation_and_compaction_worker_exclusion_and_summary_read() {
    let (db, owner) = open_world("world_tastes_prompt_and_summary").await;
    let secret_persona = "SECRET_PERSONA_MARKER Alpha speaks warmly.";
    seed_agent(&owner, "alpha", secret_persona).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    // Before adoption, allowed summary is None.
    let before_summary = store
        .scoped(&alpha, async |tx| tastes::summary(tx).await)
        .await
        .unwrap();
    assert!(before_summary.is_none());

    // Adopt one taste ("quiet jazz").
    let first_taste = store
        .scoped(&alpha, async |tx| {
            let mut tid = 0;
            for (ep, day, sref) in [
                ("conv:1:2026-12-01", "2026-12-01", "msg:1"),
                ("conv:2:2026-12-02", "2026-12-02", "msg:2"),
                ("conv:3:2026-12-03", "2026-12-03", "msg:3"),
            ] {
                tid = tastes::record_evidence(
                    tx,
                    &taste_ev(
                        TasteKind::Media,
                        "quiet jazz",
                        Valence::Like,
                        Valence::Like,
                        ep,
                        day,
                        SourceKind::AgentReaction,
                        sref,
                    ),
                )
                .await?
                .taste_id;
            }
            Ok(tid)
        })
        .await
        .unwrap();

    // Conversation creation renders the frozen block after the persona.
    let created_prompt = store
        .scoped(&alpha, async |tx| {
            talk::test_app_system_prompt(tx, &alpha).await
        })
        .await
        .unwrap();
    let persona_pos = created_prompt.find(secret_persona).unwrap();
    let intro_pos = created_prompt.find(FROZEN_INTRO).unwrap();
    assert!(intro_pos > persona_pos);
    let block = &created_prompt[intro_pos..];
    assert!(block.contains("- Likes media: quiet jazz."));
    assert!(block.chars().count() <= FROZEN_BLOCK_CAP);

    let app_conv = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', $2)",
            &[&app_conv, &created_prompt],
        )
        .await
        .unwrap();

    // Adopt a second taste mid-conversation; stored system_prompt stays frozen until compaction.
    store
        .scoped(&alpha, async |tx| {
            for (ep, day, sref) in [
                ("conv:4:2026-12-04", "2026-12-04", "msg:4"),
                ("conv:5:2026-12-05", "2026-12-05", "msg:5"),
                ("conv:6:2026-12-06", "2026-12-06", "msg:6"),
            ] {
                tastes::record_evidence(
                    tx,
                    &taste_ev(
                        TasteKind::Method,
                        "loud alerts",
                        Valence::Dislike,
                        Valence::Dislike,
                        ep,
                        day,
                        SourceKind::AgentReaction,
                        sref,
                    ),
                )
                .await?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let still_frozen: String = one(
        &owner,
        "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
        &[&app_conv],
    )
    .await;
    assert!(!still_frozen.contains("loud alerts"));

    // Ordinary idle-cache and stale-briefing refreshes preserve the frozen taste block unchanged;
    // only creation and compaction regenerate it.
    let turn = insert_turn(&owner, "alpha", app_conv, "complete").await;
    insert_msg(&owner, "alpha", app_conv, turn, "alpha:cmp-1", "hi").await;
    owner
        .execute(
            "UPDATE talk.turns SET created_at = now() - interval '3 hours', ended_at = now() - interval '2 hours' WHERE turn_id = $1",
            &[&turn],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE world.agents SET persona = 'Updated idle persona.' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    store
        .scoped(&alpha, async |tx| {
            talk::test_keep_prompt(tx, &alpha, app_conv, turn).await
        })
        .await
        .unwrap();
    let after_idle = one::<String>(
        &owner,
        "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
        &[&app_conv],
    )
    .await;
    assert!(after_idle.contains("Updated idle persona."));
    assert!(after_idle.contains("- Likes media: quiet jazz."));
    assert!(!after_idle.contains("loud alerts"));

    // Seed a briefing page change so briefing::fresh returns false, then exercise both
    // keep_prompt (warm stale-briefing branch) and refresh_prompt_if_stale.
    owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person, compiled_at)
             VALUES ('person:owner@alpha', 'alpha', 'person', 'person:owner@alpha', 'Owner prefers concise updates.', 'owner', now())",
            &[],
        )
        .await
        .unwrap();
    let refreshed = store
        .scoped(&alpha, async |tx| {
            talk::test_refresh_prompt_if_stale(tx, &alpha, app_conv, turn, &after_idle).await
        })
        .await
        .unwrap()
        .expect("stale briefing refreshes");
    assert!(refreshed.contains("Owner prefers concise updates."));
    assert!(refreshed.contains("- Likes media: quiet jazz."));
    assert!(!refreshed.contains("loud alerts"));

    owner
        .execute(
            "UPDATE memory.pages SET compiled_truth = 'Owner prefers morning updates.' WHERE slug = 'person:owner@alpha'",
            &[],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.turns SET ended_at = now() WHERE turn_id = $1",
            &[&turn],
        )
        .await
        .unwrap();
    store
        .scoped(&alpha, async |tx| {
            talk::test_keep_prompt(tx, &alpha, app_conv, turn).await
        })
        .await
        .unwrap();
    let after_keep_stale = one::<String>(
        &owner,
        "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
        &[&app_conv],
    )
    .await;
    assert!(after_keep_stale.contains("Owner prefers morning updates."));
    assert!(after_keep_stale.contains("- Likes media: quiet jazz."));
    assert!(!after_keep_stale.contains("loud alerts"));

    // Compaction re-renders the frozen block with the newly adopted taste.
    owner
        .execute(
            "UPDATE talk.conversations SET stale = true WHERE conversation_id = $1",
            &[&app_conv],
        )
        .await
        .unwrap();
    let compacted = store
        .scoped(&alpha, async |tx| {
            talk::test_compact_place(tx, &alpha, app_conv, turn).await
        })
        .await
        .unwrap()
        .unwrap();
    assert!(compacted.contains("- Likes media: quiet jazz."));
    assert!(compacted.contains("- Dislikes method: loud alerts."));

    // A goal session reads the agent's own tastes from real episodes. A taste that needed a World episode and another
    // agent's taste stay out. Workers receive no tastes (and no persona).
    seed_agent(&owner, "beta", "Beta.").await;
    for (agent, label, origin) in [
        ("alpha", "paper lanterns", OriginKind::World),
        ("beta", "tidy ledgers", OriginKind::Real),
    ] {
        store
            .scoped(&AgentId::new(agent), async |tx| {
                for day in ["2026-12-07", "2026-12-08", "2026-12-09"] {
                    let mut input = taste_ev(
                        TasteKind::Topic,
                        label,
                        Valence::Like,
                        Valence::Like,
                        &format!("conv:{agent}:{day}"),
                        day,
                        SourceKind::AgentReaction,
                        &format!("msg:{agent}:{day}"),
                    );
                    input.origin_kind = origin;
                    tastes::record_evidence(tx, &input).await?;
                }
                let adopted = tastes::list_for_agent(tx).await?;
                assert!(
                    adopted
                        .iter()
                        .any(|t| t.label == label && t.status == TasteStatus::Adopted)
                );
                Ok(())
            })
            .await
            .unwrap();
    }
    // What the agent said of a dislike counts for the goal it was said in, and the marks of a goal are its own.
    let speak = async |conversation: Uuid, uid: &str| {
        run(
            &owner,
            "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, role, speaker, content, content_sha256)
             VALUES ($1, 'agent', 'alpha', $2, 'assistant', 'agent', 'Loud alerts are not for me.', 'x')",
            &[&uid, &conversation.to_string()],
        )
        .await;
    };
    speak(app_conv, "alpha:said-in-app").await;
    let goal_sys = store
        .scoped(&alpha, async |tx| {
            talk::test_goal_system_prompt(tx, &alpha).await
        })
        .await
        .unwrap();
    assert!(goal_sys.contains(GOAL_INTRO));
    assert!(goal_sys.contains("- Likes media: quiet jazz."));
    assert!(goal_sys.contains("- Dislikes method: loud alerts."));
    assert!(!goal_sys.contains("paper lanterns"));
    assert!(!goal_sys.contains("tidy ledgers"));

    // Rendered again in the running session, the prompt keeps the same rule. A goal received in a handoff has none of it.
    let goal_conv = Uuid::new_v4();
    let goal = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'goal', $2)",
            &[&goal_conv, &goal_sys],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
             VALUES ($1, 'alpha', $2, 'Sort the maps', 'Sort them by year', 'open')",
            &[&goal, &goal_conv],
        )
        .await
        .unwrap();
    let goal_turn = insert_turn(&owner, "alpha", goal_conv, "complete").await;
    speak(goal_conv, "alpha:said-in-goal").await;
    let again = async |truth: &str| {
        owner
            .execute(
                "UPDATE memory.pages SET compiled_truth = $1 WHERE slug = 'person:owner@alpha'",
                &[&truth],
            )
            .await
            .unwrap();
        store
            .scoped(&alpha, async |tx| {
                talk::test_refresh_goal_prompt_if_stale(tx, &alpha, goal_conv, goal_turn, &goal_sys)
                    .await
            })
            .await
            .unwrap()
            .expect("a stale briefing renders the goal prompt again")
    };
    let rendered = again("Owner prefers evening updates.").await;
    assert!(rendered.contains("Owner prefers evening updates."));
    assert!(rendered.contains("- Likes media: quiet jazz."));
    assert!(rendered.contains("- Dislikes method: loud alerts (already said)."));
    assert!(!rendered.contains("paper lanterns"));
    assert!(!rendered.contains("tidy ledgers"));
    owner
        .batch_execute(&format!(
            "INSERT INTO goals.handoff_requests
                 (recipient_turn, goal_id, scope, sender, recipient, message_id, instruction_hash)
             VALUES ('{goal_turn}', '{goal}', '{goal}', 'beta', 'alpha', 1, '');
             INSERT INTO goals.handoff_receipts
                 (goal_id, scope, recipient_turn, display, old_conversation, new_conversation, response_id, outstanding)
             VALUES ('{goal}', '{goal}', '{goal_turn}', '{goal}', '{app_conv}', '{goal_conv}', 1, '{{}}')"
        ))
        .await
        .unwrap();
    let received = again("Owner prefers noon updates.").await;
    assert!(!received.contains(GOAL_INTRO) && !received.contains("- Dislikes"));

    let (worker_brief, worker_sys, worker_payload) =
        goals::test_render_worker("Check the report.", &["research".to_owned()]);
    for text in [worker_brief, worker_sys, worker_payload] {
        assert!(!text.contains(secret_persona));
        assert!(!text.contains("quiet jazz"));
        assert!(!text.contains("loud alerts"));
    }

    // Allowed summary read returns only the profile sentence (no IDs, counts, scores,
    // persona text, or private evidence records).
    let summary = store
        .scoped(&alpha, async |tx| tastes::summary(tx).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        summary,
        "Tends to favor paper lanterns and quiet jazz, and tends to shy away from loud alerts."
    );
    assert!(!summary.contains(&first_taste.to_string()));
    assert!(!summary.contains(secret_persona));
    assert!(!summary.contains("conv:"));
    assert!(!summary.contains("msg:"));
    assert!(!summary.chars().any(|c| c.is_ascii_digit()));
    // Verify internal read still has the raw record, source, and revision.
    let internal = store
        .scoped(&alpha, async |tx| {
            tastes::inspect_internal(tx, first_taste).await
        })
        .await
        .unwrap()
        .unwrap();
    check! {
        internal.record.status => TasteStatus::Adopted;
        internal.evidence.len() => 3;
        internal.evidence[0].source_revision => "rev:1";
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
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn late_or_concurrent_message_forget_and_correction_block_evidence_and_whereabouts() {
    let (db, owner) = open_owner("world_tastes_msg_lock").await;
    seed_agent(&owner, "alpha", "Alpha.").await;
    seed_agent(&owner, "beta", "Beta.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let conv = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'BASE')",
            &[&conv],
        )
        .await
        .unwrap();
    let turn = insert_turn(&owner, "alpha", conv, "complete").await;
    let (m_forgotten, m_forgotten_rev) =
        insert_msg(&owner, "alpha", conv, turn, "alpha:fg", "liked tea").await;
    let (m_revised, m_revised_rev) =
        insert_msg(&owner, "alpha", conv, turn, "alpha:rv", "original note").await;
    let (m_agent_speaker, m_agent_rev) = owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ('alpha:as', 'agent', 'alpha', $1, $1, $2, 'assistant', 'agent', 'agent', 'hi',
                 encode(sha256(convert_to('hi', 'UTF8')), 'hex'), now(), '{}'::jsonb)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&conv.to_string(), &turn],
        )
        .await
        .map(|r| (r.get::<_, i64>(0), r.get::<_, String>(1)))
        .unwrap();
    let (m_race_ev, m_race_ev_rev) =
        insert_msg(&owner, "alpha", conv, turn, "alpha:race-ev", "race taste").await;
    let (m_race_wb, m_race_wb_rev) =
        insert_msg(&owner, "alpha", conv, turn, "alpha:race-wb", "race place").await;
    let (m_hold_wb, m_hold_wb_rev) =
        insert_msg(&owner, "alpha", conv, turn, "alpha:hold-wb", "hold place").await;

    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now(), content = '', content_sha256 = 'forgotten'
             WHERE message_id = $1",
            &[&m_forgotten],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.messages SET content = 'corrected note' WHERE message_id = $1",
            &[&m_revised],
        )
        .await
        .unwrap();

    // Forgotten message, stale revision, and non-owner speaker are rejected before inserting.
    let res_fg = store
        .scoped(&alpha, async |tx| {
            let mut inp = taste_ev(
                TasteKind::Media,
                "green tea",
                Valence::Like,
                Valence::Like,
                "conv:fg:2026-12-01",
                "2026-12-01",
                SourceKind::AgentReaction,
                "msg:alpha:fg",
            );
            inp.message_id = Some(m_forgotten);
            inp.source_revision = m_forgotten_rev.clone();
            tastes::record_evidence(tx, &inp).await
        })
        .await;
    assert!(res_fg.is_err());

    let res_rv = store
        .scoped(&alpha, async |tx| {
            let mut inp = taste_ev(
                TasteKind::Media,
                "green tea",
                Valence::Like,
                Valence::Like,
                "conv:rv:2026-12-01",
                "2026-12-01",
                SourceKind::AgentReaction,
                "msg:alpha:rv",
            );
            inp.message_id = Some(m_revised);
            inp.source_revision = m_revised_rev.clone();
            tastes::record_evidence(tx, &inp).await
        })
        .await;
    assert!(res_rv.is_err());

    for (mid, rev, label) in [
        (m_forgotten, m_forgotten_rev, "forgotten"),
        (m_revised, m_revised_rev, "stale"),
        (m_agent_speaker, m_agent_rev, "non_owner"),
    ] {
        let res = store
            .scoped(&alpha, async |tx| {
                tastes::state_whereabouts(
                    tx,
                    &StatedWhereaboutsInput {
                        place: "harbor porch".to_owned(),
                        time_of_day: Some("mornings".to_owned()),
                        days: vec!["weekdays".to_owned()],
                        observed_on: "2026-12-01".to_owned(),
                        source_ref: format!("msg:wb:{label}"),
                        source_revision: rev,
                        message_id: mid,
                        note: None,
                        at_rfc3339: Some("2026-12-01T09:00:00Z".to_owned()),
                    },
                )
                .await
            })
            .await;
        assert!(res.is_err(), "expected refusal for {label}");
    }

    // Interleaving 1: owner forgets m_race_ev while uncommitted; concurrent record_taste_evidence
    // waits on talk.messages FOR SHARE, then fails after commit rather than inserting stale evidence.
    let mut forgetter = connect(&db.owner_dsn()).await;
    let mut writer1 = agent(&db, "alpha").await;
    let writer1_pid: i32 = one(&writer1, "SELECT pg_backend_pid()", &[]).await;
    let fg_tx = forgetter.transaction().await.unwrap();
    fg_tx
        .execute(
            "UPDATE talk.messages SET forgotten_at = now(), content = '', content_sha256 = 'forgotten'
             WHERE message_id = $1",
            &[&m_race_ev],
        )
        .await
        .unwrap();
    let ev_task = tokio::spawn(async move {
        let tx = writer1.transaction().await.unwrap();
        let res = tx
            .query_one(
                "SELECT * FROM memory.record_taste_evidence('media', 'matcha tea', 'like', 1::smallint, 'conv:race:2026-12-01',
                    'conversation', '2026-12-01'::date, 'agent_reaction', 'msg:alpha:race-ev', $1,
                    $2, NULL, NULL, NULL, 'real', false, '{}', 'race taste',
                    '2026-12-01T12:00:00Z'::timestamptz
                )",
                &[&m_race_ev_rev, &m_race_ev],
            )
            .await;
        if res.is_ok() {
            tx.commit().await.unwrap();
        }
        res
    });
    wait_until_lock_waiting(&owner, writer1_pid).await;
    fg_tx.commit().await.unwrap();
    check! { err_code(ev_task.await.unwrap()) => SqlState::CHECK_VIOLATION; }

    // Interleaving 2: owner revises m_race_wb while uncommitted; concurrent state_whereabouts
    // waits on talk.messages FOR SHARE, then fails after commit because xmin changed.
    let mut corrector = connect(&db.owner_dsn()).await;
    let mut writer2 = agent(&db, "alpha").await;
    let writer2_pid: i32 = one(&writer2, "SELECT pg_backend_pid()", &[]).await;
    let cr_tx = corrector.transaction().await.unwrap();
    cr_tx
        .execute(
            "UPDATE talk.messages SET content = 'changed place' WHERE message_id = $1",
            &[&m_race_wb],
        )
        .await
        .unwrap();
    let wb_task = tokio::spawn(async move {
        let tx = writer2.transaction().await.unwrap();
        let res = tx
            .query_one(
                "SELECT world.state_whereabouts(
                    'canal bench', 'mornings', ARRAY['weekdays'], '2026-12-02'::date,
                    'msg:alpha:race-wb', $1, $2, NULL, '2026-12-02T09:00:00Z'::timestamptz
                )",
                &[&m_race_wb_rev, &m_race_wb],
            )
            .await;
        if res.is_ok() {
            tx.commit().await.unwrap();
        }
        res
    });
    wait_until_lock_waiting(&owner, writer2_pid).await;
    cr_tx.commit().await.unwrap();
    check! { err_code(wb_task.await.unwrap()) => SqlState::CHECK_VIOLATION; }

    // Interleaving 3: state_whereabouts holds FOR SHARE on m_hold_wb while uncommitted; concurrent
    // forget waits on talk.messages. The place the person stated was settled by then, so it stays, without the words copied
    // from the message.
    let mut writer3 = agent(&db, "alpha").await;
    let mut forgetter3 = connect(&db.owner_dsn()).await;
    let forgetter3_pid: i32 = one(&forgetter3, "SELECT pg_backend_pid()", &[]).await;
    let wb3_tx = writer3.transaction().await.unwrap();
    let hold_wb_id: i64 = wb3_tx
        .query_one(
            "SELECT world.state_whereabouts(
                'pine terrace', 'evenings', ARRAY['Fridays'], '2026-12-03'::date,
                'msg:alpha:hold-wb', $1, $2, 'hold place', '2026-12-03T18:00:00Z'::timestamptz
            )",
            &[&m_hold_wb_rev, &m_hold_wb],
        )
        .await
        .unwrap()
        .get(0);
    let fg3_task = tokio::spawn(async move {
        let tx = forgetter3.transaction().await.unwrap();
        tx.execute(
            "UPDATE talk.messages SET forgotten_at = now(), content = '', content_sha256 = 'forgotten'
             WHERE message_id = $1",
            &[&m_hold_wb],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    });
    wait_until_lock_waiting(&owner, forgetter3_pid).await;
    wb3_tx.commit().await.unwrap();
    fg3_task.await.unwrap();

    let after_hold = store
        .scoped(&alpha, async |tx| {
            tastes::inspect_internal(tx, hold_wb_id).await
        })
        .await
        .unwrap()
        .unwrap();
    check! {
        after_hold.record.status => TasteStatus::Adopted;
        after_hold.record.whereabouts_time.as_deref() => Some("evenings");
        after_hold.evidence.len() => 1;
        // Whichever came first, no copy of a forgotten message is left.
        count_of(
            &owner,
            "SELECT (SELECT count(*) FROM memory.taste_evidence WHERE note IS NOT NULL)
                + (SELECT count(*) FROM memory.taste_events WHERE note = 'race taste')
                + (SELECT count(*) FROM world.whereabouts_evidence WHERE note IS NOT NULL)
                + (SELECT count(*) FROM world.whereabouts_events WHERE note = 'hold place')",
            &[],
        )
        .await => 0;
    }
    let list_after = store
        .scoped(&alpha, async |tx| tastes::list_for_agent(tx).await)
        .await
        .unwrap();
    assert!(!list_after.iter().any(|r| r.label == "green tea"
        || r.label == "matcha tea"
        || r.label == "harbor porch"
        || r.label == "canal bench"));
}

#[tokio::test]
async fn excluded_hypothetical_does_not_fix_candidate_valence() {
    let (db, owner) = open_owner("world_tastes_hypothetical_valence").await;
    seed_agent(&owner, "alpha", "Alpha stays open-minded.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    // Excluded hypothetical dislike first, then 3 independent eligible likes across 3 days:
    // candidate valence must derive from eligible evidence and adopt as `like`.
    let (hyp_like, adopted_like, like_detail) = store
        .scoped(&alpha, async |tx| {
            let hyp = tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "quiet jazz",
                    Valence::Dislike,
                    Valence::Dislike,
                    "conv:hv-hyp-1",
                    "2026-12-01",
                    SourceKind::Hypothetical,
                    "msg:hv-hyp-1",
                ),
            )
            .await?;
            let mut last = None;
            for (ep, day, sref) in [
                ("conv:hv-l1", "2026-12-02", "msg:hv-l1"),
                ("conv:hv-l2", "2026-12-03", "msg:hv-l2"),
                ("conv:hv-l3", "2026-12-04", "msg:hv-l3"),
            ] {
                last = Some(
                    tastes::record_evidence(
                        tx,
                        &taste_ev(
                            TasteKind::Media,
                            "quiet jazz",
                            Valence::Like,
                            Valence::Like,
                            ep,
                            day,
                            SourceKind::AgentReaction,
                            sref,
                        ),
                    )
                    .await?,
                );
            }
            let last = last.unwrap();
            let detail = tastes::inspect_internal(tx, last.taste_id).await?.unwrap();
            Ok((hyp, last, detail))
        })
        .await
        .unwrap();
    check! {
        hyp_like.eligible => false;
        hyp_like.status => TasteStatus::Candidate;
        hyp_like.support_episodes => 0;
        hyp_like.contrary_episodes => 0;
        adopted_like.taste_id => hyp_like.taste_id;
        adopted_like.status => TasteStatus::Adopted;
        adopted_like.support_episodes => 3;
        adopted_like.contrary_episodes => 0;
        like_detail.record.valence => Valence::Like;
    }

    // Symmetric: excluded hypothetical like first, then 3 independent eligible dislikes adopt `dislike`.
    let (adopted_dislike, dislike_detail) = store
        .scoped(&alpha, async |tx| {
            tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "bright glare",
                    Valence::Like,
                    Valence::Like,
                    "conv:hv-hyp-2",
                    "2026-12-01",
                    SourceKind::Hypothetical,
                    "msg:hv-hyp-2",
                ),
            )
            .await?;
            let mut last = None;
            for (ep, day, sref) in [
                ("conv:hv-d1", "2026-12-02", "msg:hv-d1"),
                ("conv:hv-d2", "2026-12-03", "msg:hv-d2"),
                ("conv:hv-d3", "2026-12-04", "msg:hv-d3"),
            ] {
                last = Some(
                    tastes::record_evidence(
                        tx,
                        &taste_ev(
                            TasteKind::Media,
                            "bright glare",
                            Valence::Dislike,
                            Valence::Dislike,
                            ep,
                            day,
                            SourceKind::AgentReaction,
                            sref,
                        ),
                    )
                    .await?,
                );
            }
            let last = last.unwrap();
            let detail = tastes::inspect_internal(tx, last.taste_id).await?.unwrap();
            Ok((last, detail))
        })
        .await
        .unwrap();
    check! {
        adopted_dislike.status => TasteStatus::Adopted;
        adopted_dislike.support_episodes => 3;
        adopted_dislike.contrary_episodes => 0;
        dislike_detail.record.valence => Valence::Dislike;
    }

    // Tie-break: excluded hypothetical dislike cannot break a 1-like vs 1-dislike eligible tie.
    let tie_detail = store
        .scoped(&alpha, async |tx| {
            tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "mint tea",
                    Valence::Dislike,
                    Valence::Dislike,
                    "conv:hv-hyp-3",
                    "2026-12-01",
                    SourceKind::Hypothetical,
                    "msg:hv-hyp-3",
                ),
            )
            .await?;
            tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "mint tea",
                    Valence::Like,
                    Valence::Like,
                    "conv:hv-t1",
                    "2026-12-02",
                    SourceKind::AgentReaction,
                    "msg:hv-t1",
                ),
            )
            .await?;
            let last = tastes::record_evidence(
                tx,
                &taste_ev(
                    TasteKind::Media,
                    "mint tea",
                    Valence::Dislike,
                    Valence::Dislike,
                    "conv:hv-t2",
                    "2026-12-03",
                    SourceKind::AgentReaction,
                    "msg:hv-t2",
                ),
            )
            .await?;
            Ok(tastes::inspect_internal(tx, last.taste_id).await?.unwrap())
        })
        .await
        .unwrap();
    check! {
        tie_detail.record.status => TasteStatus::Candidate;
        tie_detail.record.valence => Valence::Like;
    }
}
