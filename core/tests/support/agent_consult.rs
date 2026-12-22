use lina_core::goals::{self, GoalId, GoalTitle, handoff};
use lina_core::intake::{self, DeliveryState, IntakeConfig, IntakeRequest, Route, Source};
use lina_core::permissions::desk;
use lina_core::store::{AgentId, Store};
use lina_core::talk::consult::{
    self, AnswerCondition, AnswerStatus, CitedSource, ConditionKind, ConditionState, ConsultError,
    ConsultReason, ConsultSource, ConsultationState, ConsultationTrigger, DeskPin,
    DirectSwitchFact, ReplyOutcome, SpecialistReply, SwitchSummary,
};
use lina_core::talk::routing::Participant;
use lina_core::talk::routing::panel::SourceItem;
use lina_core::views::Can;
use lina_core::world::friendships;
use serde_json::json;
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use super::*;

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn source(id: &str, canonical: &str, version: &str, title: &str, agents: &[&str]) -> ConsultSource {
    ConsultSource {
        item: SourceItem {
            source_id: id.into(),
            canonical_id: canonical.into(),
            title: title.into(),
            version: version.into(),
            content: format!("content of {id} {version}"),
            permitted_agents: set(agents),
        },
        desk: None,
        is_original: id == canonical,
    }
}

async fn owner_client(db: &support::Database) -> tokio_postgres::Client {
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    owner
}

async fn seed_app_conv(store: &Store, agent: &str) -> Uuid {
    let config = IntakeConfig::default();
    let conv = intake::receive(
        store,
        &owner_req(&format!("seed-{agent}"), agent, "Hello"),
        &config,
    )
    .await
    .unwrap()
    .target_id
    .unwrap();
    let id = AgentId::new(agent);
    store
        .scoped(&id, async |tx| {
            tx.execute(
                "UPDATE talk.turns SET state = 'complete', ended_at = now()
                 WHERE conversation_id = $1 AND state IN ('queued', 'running')",
                &[&conv],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    conv
}

async fn seed_goal(store: &Store, owner: &str, title: &str) -> (GoalId, Uuid) {
    let agent = AgentId::new(owner);
    store
        .scoped(&agent, async |tx| {
            let taker = handoff::taker(tx, &agent).await?.unwrap();
            let goal = handoff::hand(
                tx,
                &taker,
                handoff::Handed {
                    title: GoalTitle::parse(title).unwrap(),
                    direction: "Verify release readiness",
                    purpose: Some("ops"),
                    area: None,
                },
            )
            .await?;
            let conv: Uuid = tx
                .query_one(
                    "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0);
            Ok((goal, conv))
        })
        .await
        .unwrap()
}

async fn goal_owner_and_state(store: &Store, goal: GoalId) -> (String, String) {
    store
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "SELECT agent, state FROM goals.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
        .await
        .unwrap()
}

async fn turn_count(store: &Store, agent: &str, conv: Uuid) -> i64 {
    let id = AgentId::new(agent);
    store
        .scoped(&id, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT count(*) FROM talk.turns WHERE agent_id = $1 AND conversation_id = $2",
                    &[&agent, &conv],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn narrow_consultation_reconciles_duplicate_and_revised_sources_without_transferring_goal() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let config = IntakeConfig::default();

    let _alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let (goal, goal_conv) = seed_goal(&store, "alpha", "Friday song release").await;

    let original_v1 = source(
        "agreement-orig",
        "agreement-orig",
        "v1",
        "Signed agreement",
        &["alpha", "beta"],
    );
    let mirror_v1 = source(
        "agreement-mirror",
        "agreement-orig",
        "v1",
        "Signed agreement copy",
        &["alpha", "beta"],
    );
    let revised_v2 = source(
        "agreement-rev2",
        "agreement-orig",
        "v2",
        "Amended agreement copy",
        &["alpha"],
    );
    let secret_note = source(
        "alpha-private-note",
        "alpha-private-note",
        "v1",
        "Private artist note",
        &["alpha"],
    );
    let all_sources = vec![
        original_v1.clone(),
        mirror_v1.clone(),
        revised_v2.clone(),
        secret_note.clone(),
    ];

    let (opened, brief, q_dec) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "consult-agr-open",
            thread_key: "consult-agr-1",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_conv,
            question: "Does the lyric change need songwriter consent?",
            criterion: "Quote the clause requiring written consent in the signed agreement.",
            stop_boundary: "Do not contact the songwriter, approve upload, or take over the goal.",
            sources: &all_sources,
            deadline_at: Some(SystemTime::now() + Duration::from_secs(7200)),
        },
    )
    .await
    .unwrap();

    assert_eq!(opened.state, ConsultationState::Open);
    assert_eq!(opened.origin_goal_id, Some(goal.0));
    assert_eq!(opened.origin_goal_owner.as_deref(), Some("alpha"));
    assert_eq!(q_dec.route, Route::Pass);
    assert_eq!(q_dec.decided_by, "rule:consult_request");
    assert!(brief.read_only);
    assert!(!brief.contact_authorized);
    assert!(!brief.approval_granted);
    assert!(!brief.goal_transferred);
    assert!(!brief.reservation_created);
    assert_eq!(brief.permitted_sources.len(), 2);
    assert_eq!(brief.omitted_source_count, 2);
    let sent_text = brief.to_message_text();
    assert!(sent_text.contains("Question: Does the lyric change need songwriter consent?"));
    assert!(sent_text.contains("Criterion: Quote the clause requiring written consent"));
    assert!(sent_text.contains("Stop: Do not contact the songwriter"));
    assert!(sent_text.contains("agreement-orig"));
    assert!(sent_text.contains("content of agreement-orig v1"));
    assert!(!sent_text.contains("Private artist note"));
    assert!(!sent_text.contains("alpha-private-note"));
    assert!(!sent_text.contains("content of alpha-private-note v1"));
    // Verify the delivered brief persisted in beta's messages carries permitted evidence content
    // and omits private/unpermitted evidence content.
    let delivered_to_beta: Vec<String> = store
        .scoped(&AgentId::new("beta"), async |tx| {
            let rows = tx
                .query(
                    "SELECT content FROM talk.messages WHERE agent_id = 'beta' AND uid LIKE '%consult-agr-open%'",
                    &[],
                )
                .await?;
            Ok(rows.into_iter().map(|r| r.get(0)).collect())
        })
        .await
        .unwrap();
    assert!(!delivered_to_beta.is_empty());
    for msg in &delivered_to_beta {
        assert!(msg.contains("content of agreement-orig v1"));
        assert!(!msg.contains("content of alpha-private-note v1"));
    }

    // Reply without source+version or missing fact is refused.
    let bad_reply = SpecialistReply {
        author: "beta".into(),
        finding: "Looks fine".into(),
        cited_sources: Vec::new(),
        missing_facts: Vec::new(),
        limits: Vec::new(),
        outcome: ReplyOutcome::VerifiedFinding,
    };
    assert!(matches!(
        consult::answer(
            &store,
            &config,
            opened.consultation_id,
            q_dec.decision_id,
            "consult-agr-bad",
            beta_app,
            &bad_reply,
        )
        .await,
        Err(ConsultError::MissingEvidenceOrGap)
    ));

    // Competing answers: first committed reply wins once via #1537.
    let reply_one = SpecialistReply {
        author: "beta".into(),
        finding: "Signed agreement requires written songwriter consent for lyric changes.".into(),
        cited_sources: vec![CitedSource {
            source_id: "agreement-mirror".into(),
            version: "v1".into(),
        }],
        missing_facts: vec!["Written songwriter consent not found".into()],
        limits: vec!["Did not inspect video sync or distributor receipt".into()],
        outcome: ReplyOutcome::MissingEvidence,
    };
    let reply_two = SpecialistReply {
        finding: "Second competing opinion".into(),
        ..reply_one.clone()
    };
    let goal_turns_before = turn_count(&store, "alpha", goal_conv).await;
    let (closed, ans1) = consult::answer(
        &store,
        &config,
        opened.consultation_id,
        q_dec.decision_id,
        "consult-agr-ans-1",
        beta_app,
        &reply_one,
    )
    .await
    .unwrap();
    let (_, ans2) = consult::answer(
        &store,
        &config,
        opened.consultation_id,
        q_dec.decision_id,
        "consult-agr-ans-2",
        beta_app,
        &reply_two,
    )
    .await
    .unwrap();

    assert_eq!(closed.state, ConsultationState::Answered);
    assert_eq!(ans1.target_id, Some(goal_conv));
    assert!(!ans1.deduplicated);
    assert!(ans2.deduplicated);
    assert_eq!(ans2.decision_id, ans1.decision_id);
    assert!(ans2.session_payload.is_none());
    assert_eq!(
        turn_count(&store, "alpha", goal_conv).await,
        goal_turns_before + 1
    );

    // Two agents citing the same canonical revision count as 1 independent source.
    let reconciled_same = consult::reconcile_evidence(
        &closed,
        "alpha",
        &[(
            "alpha".into(),
            CitedSource {
                source_id: "agreement-orig".into(),
                version: "v1".into(),
            },
        )],
        &reply_one,
        &all_sources,
        |_, _| true,
        vec![],
    )
    .unwrap();
    assert_eq!(reconciled_same.raw_citation_count, 2);
    assert_eq!(reconciled_same.independent_source_count, 1);
    assert_eq!(reconciled_same.deduplicated_sources.len(), 1);
    assert_eq!(
        reconciled_same.deduplicated_sources[0].citing_agents,
        set(&["alpha", "beta"])
    );
    assert!(!reconciled_same.goal_transferred);
    assert!(!reconciled_same.approval_granted);
    assert!(!reconciled_same.contact_authorized);
    assert!(reconciled_same.answer_delivered_once);

    // Independently revised copy v2 compared under reader's current access.
    let reconciled_accessible = consult::reconcile_evidence(
        &closed,
        "alpha",
        &[(
            "alpha".into(),
            CitedSource {
                source_id: "agreement-rev2".into(),
                version: "v2".into(),
            },
        )],
        &reply_one,
        &all_sources,
        |_, _| true,
        vec![],
    )
    .unwrap();
    assert_eq!(reconciled_accessible.independent_source_count, 2);
    assert_eq!(
        reconciled_accessible.revision_comparisons[0].status,
        consult::RevisionStatus::DivergentAccessible
    );

    // Reader lacking current access to v2 sees AccessWithheld instead of silent comparison.
    let reconciled_withheld = consult::reconcile_evidence(
        &closed,
        "beta",
        &[(
            "alpha".into(),
            CitedSource {
                source_id: "agreement-rev2".into(),
                version: "v2".into(),
            },
        )],
        &reply_one,
        &all_sources,
        |_, _| true,
        vec![],
    )
    .unwrap();
    assert_eq!(
        reconciled_withheld.revision_comparisons[0].status,
        consult::RevisionStatus::AccessWithheld
    );
    assert!(
        reconciled_withheld
            .missing_facts
            .iter()
            .any(|m| m.contains("lacks current access"))
    );

    // Unsupplied revision of an existing source_id is reported missing, never resolved to v2.
    let only_v2 = source("doc", "doc", "v2", "Doc v2", &["alpha", "beta"]);
    let reply_v2 = SpecialistReply {
        author: "beta".into(),
        finding: "Read doc v2".into(),
        cited_sources: vec![CitedSource {
            source_id: "doc".into(),
            version: "v2".into(),
        }],
        missing_facts: vec![],
        limits: vec![],
        outcome: ReplyOutcome::VerifiedFinding,
    };
    let reconciled_missing_rev = consult::reconcile_evidence(
        &closed,
        "alpha",
        &[(
            "alpha".into(),
            CitedSource {
                source_id: "doc".into(),
                version: "v1".into(),
            },
        )],
        &reply_v2,
        &[only_v2],
        |_, _| true,
        vec![],
    )
    .unwrap();
    assert_eq!(reconciled_missing_rev.raw_citation_count, 1);
    assert_eq!(reconciled_missing_rev.independent_source_count, 1);
    assert!(reconciled_missing_rev.revision_comparisons.is_empty());
    assert!(
        reconciled_missing_rev
            .missing_facts
            .iter()
            .any(|m| m.contains("missing source doc@v1"))
    );

    // Goal owner and state never moved.
    assert_eq!(
        goal_owner_and_state(&store, goal).await,
        ("alpha".into(), "open".into())
    );
}

#[tokio::test]
async fn reconciled_answer_retains_conditions_and_partial_correction_resolves_only_agreement() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let config = IntakeConfig::default();

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;

    // Self-verifiable short answer calls no extra agent and writes zero deliveries/consultations.
    let res = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::SelfVerifiable,
            request_key: "self-check-1",
            thread_key: "self-thread-1",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: alpha_app,
            question: "What is the release date on our calendar?",
            criterion: "Read the date directly.",
            stop_boundary: "Stop after checking.",
            sources: &[],
            deadline_at: None,
        },
    )
    .await;
    assert!(matches!(res, Err(ConsultError::NoExtraAgentNeeded)));
    let consult_rows: i64 = store
        .shared(async |tx| {
            Ok(tx
                .query_one("SELECT count(*) FROM public.agent_consultations", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(consult_rows, 0);

    let agreement = source(
        "signed-agreement",
        "signed-agreement",
        "v1",
        "Signed agreement",
        &["alpha", "beta"],
    );
    let (opened, _, q_dec) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::DifferentEvidence),
            request_key: "cond-open",
            thread_key: "cond-thread",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: alpha_app,
            question: "Check consent clause for lyric edit.",
            criterion: "Cite signed agreement version.",
            stop_boundary: "Read-only; no external message.",
            sources: std::slice::from_ref(&agreement),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let reply = SpecialistReply {
        author: "beta".into(),
        finding: "Consent required under clause 4.2.".into(),
        cited_sources: vec![CitedSource {
            source_id: "signed-agreement".into(),
            version: "v1".into(),
        }],
        missing_facts: vec!["Songwriter written consent missing".into()],
        limits: vec!["Applies only to final master, not internal demo".into()],
        outcome: ReplyOutcome::MissingEvidence,
    };
    let (closed, _) = consult::answer(
        &store,
        &config,
        opened.consultation_id,
        q_dec.decision_id,
        "cond-ans",
        beta_app,
        &reply,
    )
    .await
    .unwrap();

    let mut answer = consult::reconcile_evidence(
        &closed,
        "alpha",
        &[],
        &reply,
        &[agreement],
        |_, _| true,
        vec![
            AnswerCondition {
                id: "deadline".into(),
                kind: ConditionKind::Deadline,
                summary: "Upload by Wednesday 18:00 for Friday release".into(),
                limits: vec![],
                state: ConditionState::Open,
            },
            AnswerCondition {
                id: "agreement_consent".into(),
                kind: ConditionKind::SpecialistFinding,
                summary: "Written songwriter consent required".into(),
                limits: reply.limits.clone(),
                state: ConditionState::Open,
            },
            AnswerCondition {
                id: "file_check".into(),
                kind: ConditionKind::FileCheck,
                summary: "Check final 2-second ending sync against video".into(),
                limits: vec![],
                state: ConditionState::Open,
            },
        ],
    )
    .unwrap();
    assert_eq!(answer.specialist_limits, reply.limits);
    assert!(matches!(
        answer.apply_correction("agreement_consent", "", "v2", "consent received"),
        Err(ConsultError::MissingEvidenceOrGap)
    ));
    answer
        .apply_correction(
            "agreement_consent",
            "consent-letter",
            "v1",
            "Signed consent letter verified",
        )
        .unwrap();

    assert_eq!(answer.open_condition_ids(), vec!["deadline", "file_check"]);
    assert!(matches!(
        answer.conditions[1].state,
        ConditionState::Resolved { .. }
    ));
    assert!(matches!(answer.conditions[0].state, ConditionState::Open));
    assert!(matches!(answer.conditions[2].state, ConditionState::Open));
}

#[tokio::test]
async fn direct_switch_strips_private_reason_revoked_source_and_private_summary_leaving_goal_unchanged()
 {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let (goal, _goal_conv) = seed_goal(&store, "alpha", "Friday song release").await;

    let beta_before_prompt: (String, serde_json::Value) = owner
        .query_one(
            "SELECT system_prompt, prompt_rules FROM talk.conversations WHERE conversation_id = $1",
            &[&beta_app],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();

    // Seed live Desk grants: shared-date allowed for beta, revoked-doc granted then revoked.
    let shared_pin = DeskPin {
        repo: "inbox".into(),
        path: "release-date.md".into(),
        born: "commit-shared".into(),
    };
    let revoked_pin = DeskPin {
        repo: "inbox".into(),
        path: "revoked-agreement.md".into(),
        born: "commit-revoked".into(),
    };
    let by = json!({"kind": "owner"});
    desk::allow(
        &store,
        "beta",
        &shared_pin.file_ref(),
        &shared_pin.born,
        Can::Read,
        &by,
    )
    .await
    .unwrap();
    desk::allow(
        &store,
        "beta",
        &revoked_pin.file_ref(),
        &revoked_pin.born,
        Can::Read,
        &by,
    )
    .await
    .unwrap();
    desk::revoke(&store, "beta", &revoked_pin.file_ref(), &by)
        .await
        .unwrap();

    let shared_src = ConsultSource {
        item: SourceItem {
            source_id: "release-date".into(),
            canonical_id: "release-date".into(),
            title: "Release schedule".into(),
            version: "v1".into(),
            content: "Upload Wednesday 18:00".into(),
            permitted_agents: set(&["alpha", "beta"]),
        },
        desk: Some(shared_pin.clone()),
        is_original: true,
    };
    let revoked_src = ConsultSource {
        item: SourceItem {
            source_id: "revoked-agreement".into(),
            canonical_id: "revoked-agreement".into(),
            title: "Old agreement".into(),
            version: "v1".into(),
            content: "Confidential clause".into(),
            permitted_agents: set(&["alpha", "beta"]),
        },
        desk: Some(revoked_pin.clone()),
        is_original: true,
    };
    let sources = vec![shared_src.clone(), revoked_src.clone()];
    let mut readable = std::collections::BTreeSet::new();
    for s in &sources {
        if s.readable_by(&store, "beta").await.unwrap() {
            readable.insert(s.item.source_id.clone());
        }
    }

    let private_secret = "PRIVATE_REASON_MEDICAL_LEAVE_99";
    let private_summary = "PRIVATE_SUMMARY_WHISPER_88";
    let pkg = consult::prepare_direct_switch(
        "switch-1",
        &["alpha".into()],
        "beta",
        &[
            Participant::new("alpha", "Alpha", "creative", true),
            Participant::new("beta", "Beta", "contracts", true),
        ],
        "Release contract question",
        &set(&["release"]),
        &[
            DirectSwitchFact {
                fact_id: "deadline".into(),
                statement: "Upload deadline is Wednesday 18:00.".into(),
                private_reason: Some(private_secret.into()),
                relevant_topics: set(&["release"]),
                source_id: Some("release-date".into()),
                permitted_agents: set(&["alpha", "beta"]),
            },
            DirectSwitchFact {
                fact_id: "revoked_clause".into(),
                statement: "Revoked secret clause text".into(),
                private_reason: Some(private_secret.into()),
                relevant_topics: set(&["release"]),
                source_id: Some("revoked-agreement".into()),
                permitted_agents: set(&["alpha", "beta"]),
            },
            DirectSwitchFact {
                fact_id: "consent_letter".into(),
                statement: "Songwriter consent".into(),
                private_reason: None,
                relevant_topics: set(&["release"]),
                source_id: None,
                permitted_agents: set(&["alpha", "beta"]),
            },
            DirectSwitchFact {
                fact_id: "unrelated_fact".into(),
                statement: "Lunch preference".into(),
                private_reason: Some(private_secret.into()),
                relevant_topics: set(&["lunch"]),
                source_id: Some("release-date".into()),
                permitted_agents: set(&["alpha", "beta"]),
            },
        ],
        &[
            SwitchSummary {
                text: private_summary.into(),
                source_ids: vec!["release-date".into()],
                is_private: true,
                permitted_agents: set(&["alpha", "beta"]),
            },
            SwitchSummary {
                text: "Summary citing revoked doc".into(),
                source_ids: vec!["revoked-agreement".into()],
                is_private: false,
                permitted_agents: set(&["alpha", "beta"]),
            },
        ],
        &sources,
        |_agent, src| readable.contains(&src.item.source_id),
        Some("alpha"),
    )
    .unwrap();

    assert_eq!(pkg.shared_facts.len(), 1);
    assert_eq!(pkg.shared_facts[0].fact_id, "deadline");
    assert!(pkg.shared_summaries.is_empty());
    assert_eq!(pkg.missing_facts.len(), 2);
    assert!(!pkg.goal_transferred);
    assert!(!pkg.approval_granted);
    assert!(pkg.redirect.marker.line.contains("remains with alpha"));

    let msg_text = pkg.to_message_text();
    assert!(msg_text.contains("Upload deadline is Wednesday 18:00."));
    assert!(!msg_text.contains(private_secret));
    assert!(!msg_text.contains(private_summary));
    assert!(!msg_text.contains("Revoked secret clause text"));
    assert!(!pkg.title.contains(private_secret));

    let dec =
        consult::deliver_direct_switch(&store, &config, "switch-deliv-1", "alpha", alpha_app, &pkg)
            .await
            .unwrap();
    assert_eq!(dec.route, Route::Pass);

    // Private reason and private summary appear nowhere in any stored message, title, or record.
    for (table_sql, label) in [
        (
            "SELECT count(*) FROM talk.messages WHERE agent_id = 'beta' AND (content LIKE $1 OR native::text LIKE $1)",
            "talk.messages",
        ),
        (
            "SELECT count(*) FROM talk.conversations WHERE agent_id = 'beta' AND (system_prompt LIKE $1 OR coalesce(summary, '') LIKE $1)",
            "talk.conversations",
        ),
        (
            "SELECT count(*) FROM goals.goals WHERE title LIKE $1 OR direction LIKE $1",
            "goals.goals",
        ),
        (
            "SELECT count(*) FROM public.intake_decisions WHERE reason LIKE $1 OR timeline_line LIKE $1",
            "intake_decisions",
        ),
        (
            "SELECT count(*) FROM public.agent_deliveries WHERE target_timeline_line LIKE $1 OR coalesce(answer_text, '') LIKE $1",
            "agent_deliveries",
        ),
    ] {
        for needle in [
            private_secret,
            private_summary,
            "Revoked secret clause text",
        ] {
            let pattern = format!("%{needle}%");
            let hits: i64 = owner
                .query_one(table_sql, &[&pattern])
                .await
                .unwrap()
                .get(0);
            assert_eq!(hits, 0, "{needle} leaked into {label}");
        }
    }

    // Beta's persona/prompt_rules stay untouched for later unrelated conversation; goal stays on alpha.
    let beta_after_prompt: (String, serde_json::Value) = owner
        .query_one(
            "SELECT system_prompt, prompt_rules FROM talk.conversations WHERE conversation_id = $1",
            &[&beta_app],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    assert_eq!(beta_after_prompt, beta_before_prompt);
    assert_eq!(
        goal_owner_and_state(&store, goal).await,
        ("alpha".into(), "open".into())
    );

    // Actual work uses the existing goal path without moving alpha's goal.
    let (beta_work_goal, _) = seed_goal(&store, "beta", "Draft contract addendum").await;
    assert_ne!(beta_work_goal, goal);
    assert_eq!(
        goal_owner_and_state(&store, goal).await,
        ("alpha".into(), "open".into())
    );
}

#[tokio::test]
async fn world_off_readonly_slot_lookup_stays_usable_revises_in_flight_and_respects_loop_limit() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let world_on = store
        .shared(async |tx| friendships::is_enabled(tx).await)
        .await
        .unwrap();
    assert!(!world_on, "test must run with World activity off");

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let (origin_goal, origin_goal_conv) = seed_goal(&store, "alpha", "Book design review").await;
    let goals_before: i64 = owner
        .query_one("SELECT count(*) FROM goals.goals", &[])
        .await
        .unwrap()
        .get(0);

    let schedule = source(
        "beta-schedule",
        "beta-schedule",
        "v1",
        "Permitted availability",
        &["alpha", "beta"],
    );

    // 1. Open read-only 2-hour slot consultation (round 1).
    let (c1, _, q1) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SharedConstraint),
            request_key: "slot-open-2h",
            thread_key: "slot-consult-1",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: origin_goal_conv,
            question: "Check free two-hour slot on Thursday afternoon.",
            criterion: "Report free block matching duration without private calendar reasons.",
            stop_boundary: "Read-only lookup; do not reserve or book the slot.",
            sources: std::slice::from_ref(&schedule),
            deadline_at: Some(SystemTime::now() + Duration::from_secs(3600)),
        },
    )
    .await
    .unwrap();
    assert_eq!(c1.revision, 1);

    // No separate work goal or standing pairwise session created.
    let goals_after: i64 = owner
        .query_one("SELECT count(*) FROM goals.goals", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(goals_after, goals_before);

    // Both agents' ordinary app conversations stay usable while consultation is in flight.
    let a_chat = intake::receive(
        &store,
        &owner_req("alpha-ordinary-chat", "alpha", "Unrelated note for alpha"),
        &config,
    )
    .await
    .unwrap();
    let b_chat = intake::receive(
        &store,
        &owner_req("beta-ordinary-chat", "beta", "Unrelated note for beta"),
        &config,
    )
    .await
    .unwrap();
    assert_eq!(a_chat.target_id, Some(alpha_app));
    assert_eq!(b_chat.target_id, Some(beta_app));

    // 2. Revise from 2 hours -> 1 hour while rev 1 is in flight (round 2).
    let (c2, _, q2) = consult::revise(
        &store,
        &config,
        &consult::ReviseRequest {
            consultation_id: c1.consultation_id,
            expected_revision: 1,
            request_key: "slot-rev-1h",
            question: "Check free one-hour slot on Thursday afternoon instead.",
            criterion: "Report free 60-minute block without private reasons.",
            stop_boundary: "Read-only lookup; do not reserve or book the slot.",
            sources: std::slice::from_ref(&schedule),
            deadline_at: Some(SystemTime::now() + Duration::from_secs(3600)),
        },
    )
    .await
    .unwrap();
    assert_eq!(c2.revision, 2);
    assert_eq!(c2.current_question_decision_id, q2.decision_id);

    // Late answer to rev 1 (2 hours) is rejected as superseded without waking origin.
    let stale_reply = SpecialistReply {
        author: "beta".into(),
        finding: "Thursday 14:00-16:00 open".into(),
        cited_sources: vec![CitedSource {
            source_id: "beta-schedule".into(),
            version: "v1".into(),
        }],
        missing_facts: vec![],
        limits: vec!["Not a reservation".into()],
        outcome: ReplyOutcome::AvailabilityOnly {
            duration_minutes: 120,
            slot_label: "Thu 14:00-16:00".into(),
            reserved: false,
        },
    };
    let origin_turns_before = turn_count(&store, "alpha", origin_goal_conv).await;
    let stale_err = consult::answer(
        &store,
        &config,
        c1.consultation_id,
        q1.decision_id,
        "slot-ans-stale",
        beta_app,
        &stale_reply,
    )
    .await
    .unwrap_err();
    assert!(stale_err.to_string().contains("superseded"));
    assert_eq!(
        turn_count(&store, "alpha", origin_goal_conv).await,
        origin_turns_before
    );

    // Valid answer to rev 2 (1 hour) delivers once to originating goal even though owner chatted on alpha's app thread.
    let fresh_reply = SpecialistReply {
        author: "beta".into(),
        finding: "Thursday 15:00-16:00 open".into(),
        cited_sources: vec![CitedSource {
            source_id: "beta-schedule".into(),
            version: "v1".into(),
        }],
        missing_facts: vec![],
        limits: vec!["Availability is not a reservation".into()],
        outcome: ReplyOutcome::AvailabilityOnly {
            duration_minutes: 60,
            slot_label: "Thu 15:00-16:00".into(),
            reserved: false,
        },
    };
    let (closed, ans) = consult::answer(
        &store,
        &config,
        c2.consultation_id,
        q2.decision_id,
        "slot-ans-1h",
        beta_app,
        &fresh_reply,
    )
    .await
    .unwrap();
    assert_eq!(closed.state, ConsultationState::Answered);
    assert_eq!(ans.target_id, Some(origin_goal_conv));
    assert_eq!(
        turn_count(&store, "alpha", origin_goal_conv).await,
        origin_turns_before + 1
    );
    assert_eq!(
        goal_owner_and_state(&store, origin_goal).await,
        ("alpha".into(), "open".into())
    );

    // 3. Exhaustion via #30 3-round-trip limit closes the consultation and blocks further replies.
    let (cf, _, _qf) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SharedConstraint),
            request_key: "loop-open",
            thread_key: "slot-loop-1",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: origin_goal_conv,
            question: "Round 1 slot check",
            criterion: "Check current slot",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&schedule),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let (_, f2) = consult::follow_up(
        &store,
        &config,
        cf.consultation_id,
        "loop-f2",
        "beta",
        beta_app,
        "Morning or afternoon?",
    )
    .await
    .unwrap();
    assert_ne!(f2.decided_by, "rule:loop_limit");
    let (_, f3) = consult::follow_up(
        &store,
        &config,
        cf.consultation_id,
        "loop-f3",
        "alpha",
        origin_goal_conv,
        "Afternoon preferred",
    )
    .await
    .unwrap();
    assert_ne!(f3.decided_by, "rule:loop_limit");
    let (exhausted, f4) = consult::follow_up(
        &store,
        &config,
        cf.consultation_id,
        "loop-f4",
        "beta",
        beta_app,
        "Round 4 must hold",
    )
    .await
    .unwrap();
    assert_eq!(f4.decided_by, "rule:loop_limit");
    assert_eq!(exhausted.state, ConsultationState::Exhausted);
    let deliv4 = store
        .shared(async |tx| intake::delivery_status(tx, f4.decision_id).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deliv4.state, DeliveryState::Held);

    // Exhausted consultation refuses further follow-ups (cannot bypass hold).
    let blocked = consult::follow_up(
        &store,
        &config,
        cf.consultation_id,
        "loop-f5",
        "alpha",
        origin_goal_conv,
        "Attempt bypass",
    )
    .await
    .unwrap_err();
    assert!(blocked.to_string().contains("exhausted"));
}

#[tokio::test]
async fn obsolete_replies_fail_closed_after_cancel_closed_goal_transfer_revoked_access_and_timeout()
{
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta", "gamma"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let _alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let _gamma_app = seed_app_conv(&store, "gamma").await;

    let doc_pin = DeskPin {
        repo: "inbox".into(),
        path: "contract.md".into(),
        born: "commit-c1".into(),
    };
    let by = json!({"kind": "owner"});
    desk::allow(
        &store,
        "beta",
        &doc_pin.file_ref(),
        &doc_pin.born,
        Can::Read,
        &by,
    )
    .await
    .unwrap();
    desk::allow(
        &store,
        "alpha",
        &doc_pin.file_ref(),
        &doc_pin.born,
        Can::Read,
        &by,
    )
    .await
    .unwrap();
    let doc = ConsultSource {
        item: SourceItem {
            source_id: "contract".into(),
            canonical_id: "contract".into(),
            title: "Contract".into(),
            version: "v1".into(),
            content: "Clause text".into(),
            permitted_agents: set(&["alpha", "beta"]),
        },
        desk: Some(doc_pin.clone()),
        is_original: true,
    };

    let sample_reply = SpecialistReply {
        author: "beta".into(),
        finding: "Clause conflict found".into(),
        cited_sources: vec![CitedSource {
            source_id: "contract".into(),
            version: "v1".into(),
        }],
        missing_facts: vec![],
        limits: vec![],
        outcome: ReplyOutcome::VerifiedConflict,
    };

    // 1. Cancellation + timeout distinction.
    let (goal_cancel, goal_cancel_conv) = seed_goal(&store, "alpha", "Cancel test goal").await;
    let (cc, _, qc) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "cancel-open",
            thread_key: "cancel-thread",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_cancel_conv,
            question: "Check contract clause",
            criterion: "Cite clause",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&doc),
            deadline_at: Some(SystemTime::now() - Duration::from_secs(300)),
        },
    )
    .await
    .unwrap();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(cc.status_at(now_secs), AnswerStatus::TimedOutMissing);

    let cancelled = consult::cancel(&store, cc.consultation_id, "owner changed plan")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.state, ConsultationState::Cancelled);
    let cancel_turns_before = turn_count(&store, "alpha", goal_cancel_conv).await;
    let err = consult::answer(
        &store,
        &config,
        cc.consultation_id,
        qc.decision_id,
        "cancel-late-ans",
        beta_app,
        &sample_reply,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    // Raw receive() path also refuses obsolete cancelled reply.
    let raw_err = intake::receive(
        &store,
        &IntakeRequest {
            request_key: "cancel-raw-reply".into(),
            agent: "alpha".into(),
            source: Source::Agent,
            sender: "beta".into(),
            text: "Late reply via receive".into(),
            outside: None,
            reply_to: Some(qc.decision_id),
            thread_key: Some("cancel-thread".into()),
            is_bot: false,
            kind: None,
            size: None,
        },
        &config,
    )
    .await
    .unwrap_err();
    assert!(raw_err.to_string().contains("cancelled"));
    assert_eq!(
        turn_count(&store, "alpha", goal_cancel_conv).await,
        cancel_turns_before
    );
    assert_eq!(
        goal_owner_and_state(&store, goal_cancel).await,
        ("alpha".into(), "open".into())
    );

    // 2. Closed goal refuses late replies for both consultation and raw #1537 exchange.
    let (goal_closed, goal_closed_conv) = seed_goal(&store, "alpha", "Closed test goal").await;
    let (cg, _, qg) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "closed-open",
            thread_key: "closed-thread",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_closed_conv,
            question: "Check contract before close",
            criterion: "Cite clause",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&doc),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let raw_q = intake::send_from(
        &store,
        &IntakeRequest {
            request_key: "raw-closed-q".into(),
            agent: "beta".into(),
            source: Source::Agent,
            sender: "alpha".into(),
            text: "Plain exchange question".into(),
            outside: None,
            reply_to: None,
            thread_key: None,
            is_bot: false,
            kind: None,
            size: None,
        },
        &config,
        goal_closed_conv,
    )
    .await
    .unwrap();
    store
        .shared(async |tx| goals::goal_stop(tx, goal_closed, "done testing").await)
        .await
        .unwrap();
    let closed_turns_before = turn_count(&store, "alpha", goal_closed_conv).await;
    assert!(
        consult::answer(
            &store,
            &config,
            cg.consultation_id,
            qg.decision_id,
            "closed-late-ans",
            beta_app,
            &sample_reply,
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("no longer open")
    );
    assert!(
        intake::send_from(
            &store,
            &IntakeRequest {
                request_key: "raw-closed-a".into(),
                agent: "alpha".into(),
                source: Source::Agent,
                sender: "beta".into(),
                text: "Late raw reply".into(),
                outside: None,
                reply_to: Some(raw_q.decision_id),
                thread_key: None,
                is_bot: false,
                kind: None,
                size: None,
            },
            &config,
            beta_app,
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("no longer open")
    );
    assert_eq!(
        turn_count(&store, "alpha", goal_closed_conv).await,
        closed_turns_before
    );
    assert_eq!(goal_owner_and_state(&store, goal_closed).await.1, "stopped");

    // 3. Accepted transfer blocks late reply to former owner and current owner rechecks access.
    let (goal_xfer, goal_xfer_conv) = seed_goal(&store, "alpha", "Transfer test goal").await;
    let (cx, _, qx) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "xfer-open",
            thread_key: "xfer-thread",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_xfer_conv,
            question: "Check contract before transfer",
            criterion: "Cite clause",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&doc),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let gamma_conv = Uuid::new_v4();
    // Simulate completed transfer to gamma with a fresh conversation owned by gamma.
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
             VALUES ($1, 'gamma', 'goal', '', '[]'::jsonb)",
            &[&gamma_conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE goals.goals SET agent = 'gamma', conversation_id = $2 WHERE goal_id = $1",
            &[&goal_xfer.0, &gamma_conv],
        )
        .await
        .unwrap();
    let xfer_turns_before = turn_count(&store, "alpha", goal_xfer_conv).await;
    let xfer_err = consult::answer(
        &store,
        &config,
        cx.consultation_id,
        qx.decision_id,
        "xfer-late-ans",
        beta_app,
        &sample_reply,
    )
    .await
    .unwrap_err();
    assert!(xfer_err.to_string().contains("transferred"));
    assert_eq!(
        turn_count(&store, "alpha", goal_xfer_conv).await,
        xfer_turns_before
    );

    // Current owner gamma lacks Desk grant on contract.md -> recheck reports missing_checks.
    let recheck = consult::recheck_for_current_owner(&store, cx.consultation_id, |_, _| true)
        .await
        .unwrap();
    assert!(recheck.goal_transferred);
    assert_eq!(recheck.former_owner.as_deref(), Some("alpha"));
    assert_eq!(recheck.current_owner, "gamma");
    assert!(recheck.readable_sources.is_empty());
    assert_eq!(recheck.missing_checks.len(), 1);
    assert!(recheck.missing_checks[0].contains("gamma"));

    // Granting gamma read access makes the source readable on recheck.
    desk::allow(
        &store,
        "gamma",
        &doc_pin.file_ref(),
        &doc_pin.born,
        Can::Read,
        &by,
    )
    .await
    .unwrap();
    let recheck_ok = consult::recheck_for_current_owner(&store, cx.consultation_id, |_, _| true)
        .await
        .unwrap();
    assert_eq!(recheck_ok.readable_sources.len(), 1);
    assert!(recheck_ok.missing_checks.is_empty());

    // 4. Duplicate delivery of open request returns existing consultation without extra turn.
    let (dup_c, _, dup_dec) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "xfer-open",
            thread_key: "xfer-thread",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_xfer_conv,
            question: "Check contract before transfer",
            criterion: "Cite clause",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&doc),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    assert!(dup_dec.deduplicated);
    assert_eq!(dup_c.consultation_id, cx.consultation_id);

    // 5. Crossed consultation_id / question_decision_id between two open consultations is rejected
    //    without closing either consultation or delivering to either origin.
    let (_goal_a, goal_a_conv) = seed_goal(&store, "alpha", "Concurrent consult A").await;
    let (_goal_b, goal_b_conv) = seed_goal(&store, "alpha", "Concurrent consult B").await;
    let (ca, _, qa) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "cross-open-a",
            thread_key: "cross-thread-a",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_a_conv,
            question: "Check clause A",
            criterion: "Cite clause",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&doc),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let (cb, _, qb) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "cross-open-b",
            thread_key: "cross-thread-b",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_b_conv,
            question: "Check clause B",
            criterion: "Cite clause",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&doc),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let a_turns_before = turn_count(&store, "alpha", goal_a_conv).await;
    let b_turns_before = turn_count(&store, "alpha", goal_b_conv).await;
    let crossed_err = consult::answer(
        &store,
        &config,
        ca.consultation_id,
        qb.decision_id,
        "cross-ans-bad",
        beta_app,
        &sample_reply,
    )
    .await
    .unwrap_err();
    assert!(crossed_err.to_string().contains("does not belong"));
    let (ca_after_bad, cb_after_bad) = store
        .shared(async |tx| {
            Ok((
                consult::load(tx, ca.consultation_id).await?.unwrap(),
                consult::load(tx, cb.consultation_id).await?.unwrap(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(ca_after_bad.state, ConsultationState::Open);
    assert_eq!(cb_after_bad.state, ConsultationState::Open);
    assert_eq!(
        turn_count(&store, "alpha", goal_a_conv).await,
        a_turns_before
    );
    assert_eq!(
        turn_count(&store, "alpha", goal_b_conv).await,
        b_turns_before
    );

    // Properly paired answers close each consultation and deliver once to its own origin.
    let (ca_done, ans_a) = consult::answer(
        &store,
        &config,
        ca.consultation_id,
        qa.decision_id,
        "cross-ans-a",
        beta_app,
        &sample_reply,
    )
    .await
    .unwrap();
    let (cb_done, ans_b) = consult::answer(
        &store,
        &config,
        cb.consultation_id,
        qb.decision_id,
        "cross-ans-b",
        beta_app,
        &sample_reply,
    )
    .await
    .unwrap();
    assert_eq!(ca_done.state, ConsultationState::Answered);
    assert_eq!(cb_done.state, ConsultationState::Answered);
    assert_eq!(ans_a.target_id, Some(goal_a_conv));
    assert_eq!(ans_b.target_id, Some(goal_b_conv));
    assert_eq!(
        turn_count(&store, "alpha", goal_a_conv).await,
        a_turns_before + 1
    );
    assert_eq!(
        turn_count(&store, "alpha", goal_b_conv).await,
        b_turns_before + 1
    );

    // 6. Answer arriving while accept_mode.agent = off is filed as Aside and leaves consultation
    //    open (and delivery unanswered); re-enabling agent intake lets the answer deliver once.
    let (_goal_off, goal_off_conv) = seed_goal(&store, "alpha", "Intake off consult").await;
    let (co, _, qo) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise),
            request_key: "off-open",
            thread_key: "off-thread",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: goal_off_conv,
            question: "Check clause while intake later toggles off",
            criterion: "Cite clause",
            stop_boundary: "Read-only",
            sources: std::slice::from_ref(&doc),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let mut off_cfg = config.clone();
    off_cfg.accept_mode.insert("agent".into(), AcceptMode::Off);
    let off_turns_before = turn_count(&store, "alpha", goal_off_conv).await;
    let (co_still_open, off_dec) = consult::answer(
        &store,
        &off_cfg,
        co.consultation_id,
        qo.decision_id,
        "off-ans-filed",
        beta_app,
        &sample_reply,
    )
    .await
    .unwrap();
    assert_eq!(off_dec.route, Route::Aside);
    assert_eq!(co_still_open.state, ConsultationState::Open);
    assert!(co_still_open.answered_at.is_none());
    let qo_delivery = store
        .shared(async |tx| intake::delivery_status(tx, qo.decision_id).await)
        .await
        .unwrap()
        .unwrap();
    assert!(qo_delivery.answered_at.is_none());
    assert_eq!(
        turn_count(&store, "alpha", goal_off_conv).await,
        off_turns_before
    );

    let (co_answered, on_dec) = consult::answer(
        &store,
        &config,
        co.consultation_id,
        qo.decision_id,
        "off-ans-delivered",
        beta_app,
        &sample_reply,
    )
    .await
    .unwrap();
    assert_eq!(on_dec.route, Route::Pass);
    assert_eq!(on_dec.target_id, Some(goal_off_conv));
    assert_eq!(co_answered.state, ConsultationState::Answered);
    assert!(co_answered.answered_at.is_some());
    assert_eq!(
        co_answered.answer_outcome,
        Some(ReplyOutcome::VerifiedConflict)
    );
    assert_eq!(
        co_answered.status_at(now_secs),
        AnswerStatus::AnsweredConflict
    );
    assert_eq!(
        turn_count(&store, "alpha", goal_off_conv).await,
        off_turns_before + 1
    );
}

#[tokio::test]
async fn consultation_schema_constraints_block_invalid_states_and_same_agent() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let app = tokio_postgres::connect(&db.app_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(app.1);
    let app = app.0;

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let dec = intake::receive(
        &store,
        &owner_req("schema-seed-dec", "alpha", "Seed decision"),
        &IntakeConfig::default(),
    )
    .await
    .unwrap();

    for sql in [
        // same asker and specialist
        "INSERT INTO public.agent_consultations (asker_agent, specialist_agent, origin_conversation, thread_key, root_decision_id, current_question_decision_id, state, question, criterion, stop_boundary)
         VALUES ('alpha', 'alpha', $1, 'tk-same', $2, $2, 'open', 'q', 'c', 's')",
        // open with closed_at set
        "INSERT INTO public.agent_consultations (asker_agent, specialist_agent, origin_conversation, thread_key, root_decision_id, current_question_decision_id, state, question, criterion, stop_boundary, closed_at)
         VALUES ('alpha', 'beta', $1, 'tk-open-closed', $2, $2, 'open', 'q', 'c', 's', now())",
        // answered missing answered_decision_id
        "INSERT INTO public.agent_consultations (asker_agent, specialist_agent, origin_conversation, thread_key, root_decision_id, current_question_decision_id, state, question, criterion, stop_boundary, closed_at)
         VALUES ('alpha', 'beta', $1, 'tk-ans-empty', $2, $2, 'answered', 'q', 'c', 's', now())",
        // cancelled missing close_reason
        "INSERT INTO public.agent_consultations (asker_agent, specialist_agent, origin_conversation, thread_key, root_decision_id, current_question_decision_id, state, question, criterion, stop_boundary, closed_at)
         VALUES ('alpha', 'beta', $1, 'tk-cancel-empty', $2, $2, 'cancelled', 'q', 'c', 's', now())",
        // open carrying answer_outcome
        "INSERT INTO public.agent_consultations (asker_agent, specialist_agent, origin_conversation, thread_key, root_decision_id, current_question_decision_id, state, question, criterion, stop_boundary, answer_outcome)
         VALUES ('alpha', 'beta', $1, 'tk-open-outcome', $2, $2, 'open', 'q', 'c', 's', '{\"kind\":\"verified_conflict\"}'::jsonb)",
    ] {
        let err = owner.execute(sql, &[&alpha_app, &dec.decision_id]).await.unwrap_err();
        assert_eq!(err.code().unwrap().code(), "23514", "{sql}: {err}");
    }

    let del_err = app
        .execute("DELETE FROM public.agent_consultations", &[])
        .await
        .unwrap_err();
    assert_eq!(del_err.code().unwrap().code(), "42501");
}

#[tokio::test]
async fn cli_consult_commands_drive_open_revise_answer_status_cancel_and_recheck() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let (goal, goal_conv) = seed_goal(&store, "alpha", "CLI consult goal").await;

    let tmp_dir = std::env::temp_dir().join(format!("lina-consult-cli-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let sources_path = tmp_dir.join("sources.json");
    let reply_path = tmp_dir.join("reply.json");
    let sources = vec![source(
        "agreement-cli",
        "agreement-cli",
        "v1",
        "CLI signed agreement",
        &["alpha", "beta"],
    )];
    std::fs::write(&sources_path, serde_json::to_string(&sources).unwrap()).unwrap();
    let reply = SpecialistReply {
        author: "beta".into(),
        finding: "Consent verified in CLI agreement".into(),
        cited_sources: vec![CitedSource {
            source_id: "agreement-cli".into(),
            version: "v1".into(),
        }],
        missing_facts: vec![],
        limits: vec!["Read-only check".into()],
        outcome: ReplyOutcome::VerifiedFinding,
    };
    std::fs::write(&reply_path, serde_json::to_string(&reply).unwrap()).unwrap();

    // Open consultation through `lina-core consult open`.
    let open_out: serde_json::Value = serde_json::from_str(&db.lina_core(&[
        "consult",
        "open",
        "beta",
        "--sender",
        "alpha",
        "--from-conversation",
        &goal_conv.to_string(),
        "--thread",
        "cli-thread-1",
        "--key",
        "cli-open-1",
        "--reason",
        "specialist_expertise",
        "--question",
        "Check consent clause",
        "--criterion",
        "Cite clause and version",
        "--stop",
        "Read-only; no external contact",
        "--sources",
        sources_path.to_str().unwrap(),
    ]))
    .unwrap();
    let cid = open_out["consultation"]["consultation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(open_out["consultation"]["state"], "open");
    assert_eq!(open_out["consultation"]["revision"], 1);
    assert!(
        open_out["brief"]["permitted_sources"][0]["content"]
            .as_str()
            .unwrap()
            .contains("content of agreement-cli v1")
    );

    // Revise through `lina-core consult revise`.
    let rev_out: serde_json::Value = serde_json::from_str(&db.lina_core(&[
        "consult",
        "revise",
        &cid,
        "--expected-revision",
        "1",
        "--key",
        "cli-rev-2",
        "--question",
        "Check consent clause for v1 copy",
        "--criterion",
        "Cite clause and version",
        "--stop",
        "Read-only; no external contact",
        "--sources",
        sources_path.to_str().unwrap(),
    ]))
    .unwrap();
    let q2_id = rev_out["decision"]["decision_id"].as_str().unwrap();
    assert_eq!(rev_out["consultation"]["revision"], 2);

    // Answer through `lina-core consult answer`.
    let ans_out: serde_json::Value = serde_json::from_str(&db.lina_core(&[
        "consult",
        "answer",
        &cid,
        "--question-id",
        q2_id,
        "--sender",
        "beta",
        "--from-conversation",
        &beta_app.to_string(),
        "--reply",
        reply_path.to_str().unwrap(),
        "--key",
        "cli-ans-1",
    ]))
    .unwrap();
    assert_eq!(ans_out["consultation"]["state"], "answered");
    assert_eq!(ans_out["decision"]["target_id"], goal_conv.to_string());

    // Read status and recheck through CLI.
    let status_out: serde_json::Value =
        serde_json::from_str(&db.lina_core(&["consult", "status", "--id", &cid])).unwrap();
    assert_eq!(status_out["state"], "answered");
    assert_eq!(status_out["status"], "answered_finding");
    assert_eq!(status_out["answer_outcome"]["kind"], "verified_finding");
    let recheck_out: serde_json::Value =
        serde_json::from_str(&db.lina_core(&["consult", "recheck", &cid])).unwrap();
    assert_eq!(recheck_out["current_owner"], "alpha");
    assert_eq!(recheck_out["goal_transferred"], false);

    // Open and cancel a second consultation through CLI.
    let open2_out: serde_json::Value = serde_json::from_str(&db.lina_core(&[
        "consult",
        "open",
        "beta",
        "--sender",
        "alpha",
        "--from-conversation",
        &alpha_app.to_string(),
        "--thread",
        "cli-thread-2",
        "--key",
        "cli-open-2",
        "--question",
        "Slot check",
        "--criterion",
        "Check free hour",
        "--stop",
        "Read-only",
    ]))
    .unwrap();
    let cid2 = open2_out["consultation"]["consultation_id"]
        .as_str()
        .unwrap();
    let cancel_out: serde_json::Value = serde_json::from_str(&db.lina_core(&[
        "consult",
        "cancel",
        cid2,
        "--reason",
        "no longer needed",
    ]))
    .unwrap();
    assert_eq!(cancel_out["state"], "cancelled");
    assert_eq!(
        goal_owner_and_state(&store, goal).await,
        ("alpha".into(), "open".into())
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
