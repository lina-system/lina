//! User-scoped private work kits (migration 0372, lina#1183): strict agent + personal holder RLS,
//! immutability, secrets boundary, `#1145` learning-loop candidate revisions, verification and
//! explicit approval gates, permission-escalation guard, per-run version pinning, and rollback.

use std::collections::BTreeMap;
use std::time::Duration;

use lina_core::goals::private_kits::{
    self, Approval, CandidateDraft, Error as KitError, FindingDraft, RunKitPin,
};
use lina_core::goals::run_skills::{Skill, SkillFile};
use lina_core::goals::{self, NewRun, NewTask, RunId, StartedBy, TaskKind, TaskNeeds};
use lina_core::store::{AgentId, Store};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

fn manifest(
    kind: &str,
    tools: &str,
    outbound: &str,
    secrets: &str,
    spend_limit: &str,
    paid_tools: &str,
    proof: &str,
) -> String {
    format!(
        "kind: {kind}\n\
         skills: {{entry: [workflow], listed: [], on_request: [], never: []}}\n\
         tools: [{tools}]\n\
         machine: {{}}\n\
         outbound: [{outbound}]\n\
         secrets: [{secrets}]\n\
         spend_limit: {spend_limit}\n\
         paid_tools: [{paid_tools}]\n\
         ask_first: []\n\
         checks: {{proof: [{proof}], judged: []}}\n\
         result: {{artifacts: [out.txt]}}\n\
         origin: {{source: private, commit: private, approval: owner, sandbox: true}}\n"
    )
}

fn workflow_skill(instructions: &str, check_script: &str) -> Vec<Skill> {
    vec![Skill {
        name: "workflow".to_owned(),
        files: vec![
            SkillFile {
                path: "SKILL.md".to_owned(),
                executable: false,
                content: format!("---\nname: workflow\n---\n# Workflow\n{instructions}\n")
                    .into_bytes(),
            },
            SkillFile {
                path: "scripts/check.mjs".to_owned(),
                executable: false,
                content: check_script.as_bytes().to_vec(),
            },
        ],
    }]
}

const PASSING_CHECK: &str = "import fs from 'node:fs';\n\
    const ok = fs.existsSync('out.txt') && fs.readFileSync('out.txt', 'utf8').trim().length > 0;\n\
    process.stdout.write(JSON.stringify({ result: ok ? 'passed' : 'failed', problems: ok ? [] : ['missing out.txt'] }));\n\
    process.exit(ok ? 0 : 1);\n";

const FAILING_CHECK: &str = "process.stdout.write(JSON.stringify({ result: 'failed', problems: ['regression detected'] }));\n\
     process.exit(1);\n";

async fn seed_run(store: &Store, agent: &AgentId, title: &str) -> RunId {
    let conv = Uuid::new_v4();
    store
        .scoped(agent, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, $2, 'goal', 'Goal prompt')",
                &[&conv, &agent.as_str()],
            )
            .await?;
            let goal =
                goals::goal_open(tx, agent, conv, title, "Run private kit", None, None).await?;
            let task = NewTask {
                title: title.to_owned(),
                purpose: "Verify private kit pinning".to_owned(),
                done_when: "out.txt exists".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "Produce out.txt".to_owned(),
                skills: Vec::new(),
                tool: Some("lina-engine".to_owned()),
                after: Vec::new(),
                needs: TaskNeeds::default(),
                secrets: Vec::new(),
                proof: Vec::new(),
                outward: Vec::new(),
            };
            let added = goals::plan_change(tx, goal, &[task], &[]).await?;
            let task_id = added[0];
            let run = goals::run_queue(
                tx,
                task_id,
                NewRun {
                    brief: "Run the workflow",
                    started_by: StartedBy::Plan,
                    tool: Some("lina-engine"),
                },
            )
            .await?
            .expect("run queued");
            Ok(run)
        })
        .await
        .unwrap()
}

async fn seed_finding(store: &Store, owner: &Client, agent: &AgentId) -> Uuid {
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let body1 = "First run finished cleanly after checking totals.";
    let body2 = "Second run confirmed empty output guard is needed.";
    let sha = |text: &str| {
        use sha2::{Digest as _, Sha256};
        base16ct::lower::encode_string(&Sha256::digest(text.as_bytes()))
    };
    run(
        owner,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, $2, 'app', '')",
        &[&conv, &agent.as_str()],
    )
    .await;
    run(
        owner,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, 'complete', 'test', 'medium')",
        &[&turn, &agent.as_str(), &conv],
    )
    .await;
    let msg_id: i64 = one(
        owner,
        "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
         VALUES ($1, 'agent', $2, 'tool', 'learning src', 'h0', $3) RETURNING message_id",
        &[&format!("learn-{turn}"), &agent.as_str(), &turn],
    )
    .await;
    let s1: i64 = one(
        owner,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ($1, $2, $3, 'file', 's1', $4, $5, $6) RETURNING source_id",
        &[
            &agent.as_str(),
            &turn,
            &msg_id,
            &sha(body1),
            &(body1.len() as i64),
            &body1,
        ],
    )
    .await;
    let s2: i64 = one(
        owner,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ($1, $2, $3, 'file', 's2', $4, $5, $6) RETURNING source_id",
        &[
            &agent.as_str(),
            &turn,
            &msg_id,
            &sha(body2),
            &(body2.len() as i64),
            &body2,
        ],
    )
    .await;
    store
        .scoped(agent, async |tx| {
            let sp1: i64 = tx
                .query_one("SELECT memory.add_span($1, 0, 20)", &[&s1])
                .await?
                .get(0);
            let sp2: i64 = tx
                .query_one("SELECT memory.add_span($1, 0, 20)", &[&s2])
                .await?
                .get(0);
            let passages = serde_json::json!([{
                "id": "summary",
                "field": "summary",
                "text": "Validate non-empty out.txt before closing",
                "by": "review",
                "span_ids": [sp1, sp2]
            }]);
            let fid: Uuid = tx
                .query_one(
                    "SELECT finding_id FROM memory.save_finding('nonempty-out', NULL, 'Non-empty output guard', $1, NULL)",
                    &[&passages],
                )
                .await?
                .get(0);
            Ok(fid)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn private_kit_lifecycle_verification_escalation_pinning_and_rollback() {
    let (db, owner) = open_owner("private_kits_e2e").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");

    // 1. Create private kit v1.
    let v1_manifest = manifest(
        "daily-digest",
        "read",
        "",
        "DIGEST_KEY",
        "none",
        "",
        "artifacts, {rerun: workflow/scripts/check.mjs}",
    );
    let v1_skills = workflow_skill("Step 1: write out.txt.", PASSING_CHECK);
    let v1 = store
        .scoped(&alpha, async |tx| {
            Ok(
                private_kits::create_kit(tx, "daily-digest", &v1_manifest, &v1_skills)
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    assert_eq!(v1.version, 1);
    assert_eq!(v1.secret_names, ["DIGEST_KEY"]);
    assert_eq!(v1.created_by, "user");

    // 2. Pin run 1 to v1 (active).
    let run1 = seed_run(&store, &alpha, "Digest run 1").await;
    let pin1 = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::pin_run(tx, run1, v1.kit_id, None)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(
        pin1,
        RunKitPin::Private {
            kit_id: v1.kit_id,
            version: 1,
            content_hash: v1.content_hash.clone(),
        }
    );

    // 3. Record a #1145/#155 learning finding from completed work and draft candidate v2 (no escalation).
    let finding_id = seed_finding(&store, &owner, &alpha).await;
    let v2_skills = workflow_skill("Step 1: write non-empty out.txt and verify.", PASSING_CHECK);
    let cand_v2 = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::draft_candidate_from_finding(
                tx,
                FindingDraft {
                    kit_id: v1.kit_id,
                    base_version: 1,
                    source_run_id: Some(run1),
                    finding_id,
                    finding_version: 1,
                    manifest_yaml: &v1_manifest,
                    skills: &v2_skills,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(cand_v2.status, "draft");
    assert_eq!(cand_v2.verification_status, "pending");
    assert!(!cand_v2.requires_escalation_confirm);
    assert_eq!(cand_v2.diff_summary.modified_skills, ["workflow"]);
    assert_eq!(cand_v2.source_run_id, Some(run1));
    assert_eq!(cand_v2.source_finding_id, Some(finding_id));

    // Unverified candidate cannot be approved even with explicit user approval.
    let unverified_err = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::approve_candidate(
                tx,
                cand_v2.candidate_id,
                Approval {
                    explicit_user_approval: true,
                    confirm_escalations: false,
                },
            )
            .await
            .unwrap_err())
        })
        .await
        .unwrap();
    assert!(matches!(unverified_err, KitError::NotVerified));

    // 4. Draft a candidate whose rerun check fails and confirm it cannot be approved.
    let bad_skills = workflow_skill("Broken check", FAILING_CHECK);
    let bad_cand = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::draft_candidate(
                tx,
                CandidateDraft {
                    kit_id: v1.kit_id,
                    base_version: 1,
                    manifest_yaml: &v1_manifest,
                    skills: &bad_skills,
                    source_run_id: Some(run1),
                    source_finding_id: Some(finding_id),
                    learning_summary: "Bad revision",
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let fixture = BTreeMap::from([("out.txt".to_owned(), b"digest ok\n".to_vec())]);
    let bad_evidence = private_kits::verify_snapshot(
        "daily-digest",
        &bad_cand.manifest_yaml,
        &bad_cand.skills,
        &fixture,
        Duration::from_secs(5),
    )
    .await;
    assert!(!bad_evidence.passed);
    store
        .scoped(&alpha, async |tx| {
            assert!(
                private_kits::record_verification(tx, bad_cand.candidate_id, &bad_evidence)
                    .await
                    .unwrap()
            );
            let err = private_kits::approve_candidate(
                tx,
                bad_cand.candidate_id,
                Approval {
                    explicit_user_approval: true,
                    confirm_escalations: false,
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(err, KitError::NotVerified));
            Ok(())
        })
        .await
        .unwrap();

    // 5. Verify v2 candidate deterministically.
    let v2_evidence = private_kits::verify_snapshot(
        "daily-digest",
        &cand_v2.manifest_yaml,
        &cand_v2.skills,
        &fixture,
        Duration::from_secs(5),
    )
    .await;
    assert!(v2_evidence.passed, "{v2_evidence:?}");
    // Evidence tied to a different content hash must be rejected.
    let mut mismatched = v2_evidence.clone();
    mismatched.content_hash = "0".repeat(64);
    store
        .scoped(&alpha, async |tx| {
            assert!(
                !private_kits::record_verification(tx, cand_v2.candidate_id, &mismatched)
                    .await
                    .unwrap()
            );
            assert!(
                private_kits::record_verification(tx, cand_v2.candidate_id, &v2_evidence)
                    .await
                    .unwrap()
            );
            // Auto-apply MUST be refused even after verification passed.
            let auto_err = private_kits::approve_candidate(
                tx,
                cand_v2.candidate_id,
                Approval {
                    explicit_user_approval: false,
                    confirm_escalations: false,
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(auto_err, KitError::ApprovalRequired));
            Ok(())
        })
        .await
        .unwrap();

    // 6. Approve v2 explicitly.
    let v2 = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::approve_candidate(
                tx,
                cand_v2.candidate_id,
                Approval {
                    explicit_user_approval: true,
                    confirm_escalations: false,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(v2.created_by, "candidate_approved");
    assert_eq!(v2.source_candidate_id, Some(cand_v2.candidate_id));

    // Active run 1 MUST still stay pinned to v1 and reject any mutation (even as table owner).
    let run1_still = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::run_kit_pin(tx, run1).await.unwrap().unwrap())
        })
        .await
        .unwrap();
    assert_eq!(run1_still, pin1);
    errs! {
        owner.execute(
            "UPDATE goals.runs SET private_kit_version = 2, private_kit_hash = $2 WHERE run_id = $1",
            &[&run1.0, &v2.content_hash],
        ).await => SqlState::CHECK_VIOLATION;
    }

    // 7. New run 2 pins v2, and worker assembly delivers v2 content (while run 1 still gets v1).
    let run2 = seed_run(&store, &alpha, "Digest run 2").await;
    let (pin2, worker1, worker2) = store
        .scoped(&alpha, async |tx| {
            let pin2 = private_kits::pin_run(tx, run2, v1.kit_id, None)
                .await
                .unwrap();
            let loaded1 = private_kits::load_run_kit(tx, run1).await.unwrap().unwrap();
            let loaded2 = private_kits::load_run_kit(tx, run2).await.unwrap().unwrap();
            let worker1 = private_kits::assemble_worker(&loaded1, &[]).unwrap();
            let worker2 = private_kits::assemble_worker(&loaded2, &[]).unwrap();
            Ok((pin2, worker1, worker2))
        })
        .await
        .unwrap();
    assert_eq!(
        pin2,
        RunKitPin::Private {
            kit_id: v1.kit_id,
            version: 2,
            content_hash: v2.content_hash.clone(),
        }
    );
    assert!(worker1.prompt.contains("Step 1: write out.txt."));
    assert!(worker2.prompt.contains("non-empty out.txt and verify"));
    assert_eq!(worker1.skills.version, v1.content_hash);
    assert_eq!(worker2.skills.version, v2.content_hash);

    // 8. Permission-escalation guard: adding tools, outbound, secrets, paid_tools, spend_limit cannot auto-apply
    //    and requires confirm_escalations = true even with explicit_user_approval = true.
    let escalated_manifest = manifest(
        "daily-digest",
        "read, bash",
        "api.digest.example",
        "DIGEST_KEY, EXTRA_TOKEN",
        "budget",
        "{tool: llm.judge, service: judges, kind: metered, price: {per_call: 10000}}",
        "artifacts, {rerun: workflow/scripts/check.mjs}",
    );
    let esc_cand = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::draft_candidate(
                tx,
                CandidateDraft {
                    kit_id: v1.kit_id,
                    base_version: 2,
                    manifest_yaml: &escalated_manifest,
                    skills: &v2_skills,
                    source_run_id: Some(run2),
                    source_finding_id: Some(finding_id),
                    learning_summary: "Add judge and external endpoint",
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    assert!(esc_cand.requires_escalation_confirm);
    assert_eq!(esc_cand.escalations.len(), 5);
    let esc_evidence = private_kits::verify_snapshot(
        "daily-digest",
        &esc_cand.manifest_yaml,
        &esc_cand.skills,
        &fixture,
        Duration::from_secs(5),
    )
    .await;
    assert!(esc_evidence.passed, "{esc_evidence:?}");
    store
        .scoped(&alpha, async |tx| {
            assert!(
                private_kits::record_verification(tx, esc_cand.candidate_id, &esc_evidence)
                    .await
                    .unwrap()
            );
            assert!(matches!(
                private_kits::approve_candidate(
                    tx,
                    esc_cand.candidate_id,
                    Approval {
                        explicit_user_approval: false,
                        confirm_escalations: true,
                    },
                )
                .await
                .unwrap_err(),
                KitError::ApprovalRequired
            ));
            assert!(matches!(
                private_kits::approve_candidate(
                    tx,
                    esc_cand.candidate_id,
                    Approval {
                        explicit_user_approval: true,
                        confirm_escalations: false,
                    },
                )
                .await
                .unwrap_err(),
                KitError::EscalationConfirmationRequired
            ));
            Ok(())
        })
        .await
        .unwrap();
    // Active version must still be 2 after rejected approvals.
    let active_after_esc_refusal = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::get_active(tx, v1.kit_id)
                .await
                .unwrap()
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(active_after_esc_refusal.version, 2);

    // 9. Roll back active version to v1; v2 remains immutable, run 2 keeps v2, run 3 gets v1.
    let rolled = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::rollback(tx, v1.kit_id, 1).await.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(rolled.previous_version, 2);
    assert_eq!(rolled.active_version, 1);
    assert_eq!(rolled.content_hash, v1.content_hash);

    let run3 = seed_run(&store, &alpha, "Digest run 3").await;
    let (pin3, run2_still, v2_preserved) = store
        .scoped(&alpha, async |tx| {
            let pin3 = private_kits::pin_run(tx, run3, v1.kit_id, None)
                .await
                .unwrap();
            let run2_still = private_kits::run_kit_pin(tx, run2).await.unwrap().unwrap();
            let v2_preserved = private_kits::get_version(tx, v1.kit_id, 2)
                .await
                .unwrap()
                .unwrap();
            Ok((pin3, run2_still, v2_preserved))
        })
        .await
        .unwrap();
    assert_eq!(
        pin3,
        RunKitPin::Private {
            kit_id: v1.kit_id,
            version: 1,
            content_hash: v1.content_hash.clone(),
        }
    );
    assert_eq!(run2_still, pin2);
    assert_eq!(v2_preserved.content_hash, v2.content_hash);
}

#[tokio::test]
async fn private_kits_enforce_holder_and_agent_rls_and_immutability() {
    let (db, owner) = open_owner("private_kits_rls").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;
    let other_pid: i64 = one(
        &owner,
        "INSERT INTO memory.people (name, owner) VALUES ('Bob', false) RETURNING person_id",
        &[],
    )
    .await;
    let other_holder = format!("roster:{other_pid}");
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");
    let owner_run = seed_run(&store, &alpha, "Owner run").await;

    let alpha_owner = agent(&db, "alpha").await;
    let alpha_bob = agent(&db, "alpha").await;
    let beta_owner = agent(&db, "beta").await;

    let yaml = manifest("my-flow", "read", "", "", "none", "", "artifacts");
    let skills = serde_json::to_value(workflow_skill("Owner workflow", PASSING_CHECK)).unwrap();
    let hash = private_kits::content_hash(&yaml, &workflow_skill("Owner workflow", PASSING_CHECK));

    exec(&alpha_owner, "BEGIN").await;
    run(
        &alpha_owner,
        "SELECT set_config('lina.holder', 'owner', true)",
        &[],
    )
    .await;
    let owner_kit: Uuid = one(
        &alpha_owner,
        "SELECT kit_id FROM goals.create_private_kit('my-flow', $1, $2, $3, '{}'::text[])",
        &[&hash, &yaml, &skills],
    )
    .await;
    exec(&alpha_owner, "COMMIT").await;

    // Bob (roster:<n>) on the same agent sees zero owner kits, cannot roll back or pin owner's run.
    exec(&alpha_bob, "BEGIN").await;
    run(
        &alpha_bob,
        "SELECT set_config('lina.holder', $1, true)",
        &[&other_holder],
    )
    .await;
    check! {
        count_of(&alpha_bob, "SELECT count(*) FROM goals.private_kits", &[]).await => 0;
        count_of(&alpha_bob, "SELECT count(*) FROM goals.private_kit_versions", &[]).await => 0;
        count_of(&alpha_bob, "SELECT count(*) FROM goals.private_kit_candidates", &[]).await => 0;
    }
    let pin_denied: String = one(
        &alpha_bob,
        "SELECT outcome FROM goals.pin_run_private_kit($1, $2, 1)",
        &[&owner_run.0, &owner_kit],
    )
    .await;
    assert_eq!(pin_denied, "unauthorized");
    let probe_err = alpha_bob
        .query_one(
            "SELECT goals.draft_private_kit_candidate($1, 1, $2, $3, $4, '{}'::text[], $5, NULL, 'probe', '{}'::jsonb, '[]'::jsonb)",
            &[&owner_kit, &hash, &yaml, &skills, &owner_run.0],
        )
        .await;
    assert!(probe_err.unwrap().get::<_, Option<Uuid>>(0).is_none());
    // Bob can create an isolated kit with the exact same kind name.
    let bob_kit: Uuid = one(
        &alpha_bob,
        "SELECT kit_id FROM goals.create_private_kit('my-flow', $1, $2, $3, '{}'::text[])",
        &[&hash, &yaml, &skills],
    )
    .await;
    assert_ne!(bob_kit, owner_kit);
    // Bob cannot link owner's run_id onto Bob's own candidate.
    errs! {
        alpha_bob.query_one(
            "SELECT goals.draft_private_kit_candidate($1, 1, $2, $3, $4, '{}'::text[], $5, NULL, 'probe', '{}'::jsonb, '[]'::jsonb)",
            &[&bob_kit, &hash, &yaml, &skills, &owner_run.0],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
    }
    exec(&alpha_bob, "COMMIT").await;

    // Different agent sees zero rows.
    check! {
        count_of(&beta_owner, "SELECT count(*) FROM goals.private_kits", &[]).await => 0;
        count_of(&beta_owner, "SELECT count(*) FROM goals.private_kit_versions", &[]).await => 0;
    }

    // Unset holder with default_owner = 'off' fails closed.
    let unset = agent(&db, "alpha").await;
    exec(&unset, "BEGIN").await;
    run(
        &unset,
        "SELECT set_config('lina.holder', '', true), set_config('lina.holder_default_owner', 'off', true)",
        &[],
    )
    .await;
    check! {
        count_of(&unset, "SELECT count(*) FROM goals.private_kits", &[]).await => 0;
    }
    errs! {
        unset.query_one(
            "SELECT kit_id FROM goals.create_private_kit('fail-closed', $1, $2, $3, '{}'::text[])",
            &[&hash, &yaml, &skills],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
    }
    exec(&unset, "COMMIT").await;

    // Direct writes revoked from lina_app; immutable snapshot trigger blocks even owner.
    refused! { &alpha_owner, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO goals.private_kits (kind) VALUES ('direct')";
        "UPDATE goals.private_kits SET active_version = 1";
        "DELETE FROM goals.private_kit_versions";
        "DELETE FROM goals.private_kit_candidates";
    }
    errs! {
        owner.execute(
            "UPDATE goals.private_kit_versions SET manifest_yaml = 'tampered' WHERE kit_id = $1",
            &[&owner_kit],
        ).await => SqlState::CHECK_VIOLATION;
        owner.execute(
            "DELETE FROM goals.private_kit_versions WHERE kit_id = $1",
            &[&owner_kit],
        ).await => SqlState::CHECK_VIOLATION;
    }
    // Group holders are refused by CHECK constraint.
    let gid: i64 = one(
        &owner,
        "INSERT INTO memory.groups (name) VALUES ('Team') RETURNING group_id",
        &[],
    )
    .await;
    let group_holder = format!("group:{gid}");
    errs! {
        owner.execute(
            "INSERT INTO goals.private_kits (agent_id, holder, kind) VALUES ('alpha', $1, 'group-kit')",
            &[&group_holder],
        ).await => SqlState::CHECK_VIOLATION;
    }
}

#[tokio::test]
async fn private_kit_pinning_joins_machine_needs_and_rejects_conflicts() {
    let (db, owner) = open_owner("private_kits_machine_needs").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test')",
    )
    .await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");

    let gpu_manifest = "kind: gpu-kit\n\
         skills: {entry: [workflow], listed: [], on_request: [], never: []}\n\
         tools: [read]\n\
         machine: {os: linux, gpu_memory: 8000, steady: true}\n\
         outbound: []\n\
         secrets: []\n\
         spend_limit: none\n\
         paid_tools: []\n\
         ask_first: []\n\
         checks: {proof: [artifacts], judged: []}\n\
         result: {artifacts: [out.txt]}\n\
         origin: {source: private, commit: private, approval: owner, sandbox: true}\n";
    let skills = workflow_skill("Run GPU task", PASSING_CHECK);
    let kit = store
        .scoped(&alpha, async |tx| {
            Ok(
                private_kits::create_kit(tx, "gpu-kit", gpu_manifest, &skills)
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();

    let run1 = seed_run(&store, &alpha, "GPU run").await;
    let pin = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::pin_run(tx, run1, kit.kit_id, None)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert!(matches!(pin, RunKitPin::Private { version: 1, .. }));
    let joined: serde_json::Value = one(
        &owner,
        "SELECT t.needs->'joined' FROM goals.tasks t JOIN goals.runs r USING (task_id) WHERE r.run_id = $1",
        &[&run1.0],
    )
    .await;
    assert_eq!(joined["os"], "linux");
    assert_eq!(joined["gpu_memory"], 8000);
    assert_eq!(joined["steady"], true);

    // Conflicting OS requirement must fail pinning without leaving the run pinned.
    let run2 = seed_run(&store, &alpha, "Conflicting OS run").await;
    run(
        &owner,
        "UPDATE goals.tasks t SET needs = jsonb_set(t.needs, '{own,os}', '\"macos\"'::jsonb)
         FROM goals.runs r WHERE r.task_id = t.task_id AND r.run_id = $1",
        &[&run2.0],
    )
    .await;
    let conflict = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::pin_run(tx, run2, kit.kit_id, None)
                .await
                .unwrap_err())
        })
        .await
        .unwrap();
    assert!(matches!(conflict, KitError::PinRefused(msg) if msg.contains("os")));
    let origin: String = one(
        &owner,
        "SELECT kit_origin FROM goals.runs WHERE run_id = $1",
        &[&run2.0],
    )
    .await;
    assert_eq!(origin, "bundled");
}

#[tokio::test]
async fn verify_runs_pinned_private_kit_proofs_before_accepting_completed_runs() {
    let (db, owner) = open_owner("private_kits_verify").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test')",
    )
    .await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");
    let home = std::env::temp_dir().join(format!("lina-pk-verify-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&home).unwrap();

    let strict_check = "import fs from 'node:fs';\n\
        const text = fs.existsSync('out.txt') ? fs.readFileSync('out.txt', 'utf8') : '';\n\
        const ok = text.includes('VERIFIED');\n\
        process.stdout.write(JSON.stringify({ result: ok ? 'passed' : 'failed', problems: ok ? [] : ['missing VERIFIED marker'] }));\n\
        process.exit(ok ? 0 : 1);\n";
    let kit_manifest = manifest(
        "checked-kit",
        "read",
        "",
        "",
        "none",
        "",
        "artifacts, {rerun: workflow/scripts/check.mjs}",
    );
    let skills = workflow_skill("Write out.txt with VERIFIED", strict_check);
    let kit = store
        .scoped(&alpha, async |tx| {
            Ok(
                private_kits::create_kit(tx, "checked-kit", &kit_manifest, &skills)
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();

    let run_case = async |title: &str, artifact_name: &str, payload: &[u8]| -> (String, String) {
        let conv = Uuid::new_v4();
        let run_id = store
            .scoped(&alpha, async |tx| {
                tx.execute(
                    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES ($1, 'alpha', 'goal', 'Goal prompt')",
                    &[&conv],
                )
                .await?;
                let goal = goals::goal_open(tx, &alpha, conv, title, "Verify", None, None).await?;
                let task = NewTask {
                    title: title.to_owned(),
                    purpose: "Verify private kit proof".to_owned(),
                    done_when: "{\"nonempty_files\":[\"out.txt\"]}".to_owned(),
                    kind: TaskKind::Other { doer: None },
                    brief: "Produce out.txt".to_owned(),
                    skills: Vec::new(),
                    tool: Some("lina-engine".to_owned()),
                    after: Vec::new(),
                    needs: TaskNeeds::default(),
                    secrets: Vec::new(),
                    proof: Vec::new(),
                    outward: Vec::new(),
                };
                let task_id = goals::plan_change(tx, goal, &[task], &[]).await?[0];
                let run_id = goals::run_queue(
                    tx,
                    task_id,
                    NewRun {
                        brief: "Run",
                        started_by: StartedBy::Plan,
                        tool: Some("lina-engine"),
                    },
                )
                .await?
                .unwrap();
                private_kits::pin_run(tx, run_id, kit.kit_id, None)
                    .await
                    .unwrap();
                Ok(run_id)
            })
            .await
            .unwrap();
        let claim = Uuid::new_v4();
        run(
            &owner,
            "UPDATE goals.runs SET state = 'running', claim = $2, lease_until = now() + interval '5 minutes' WHERE run_id = $1",
            &[&run_id.0, &claim],
        )
        .await;
        assert!(
            lina_core::artifacts::keep(
                &store,
                &home,
                run_id,
                goals::Claim(claim),
                artifact_name,
                payload.to_vec(),
            )
            .await
            .unwrap()
        );
        let result = format!(
            "result: done\nstands: completed\nnext: none\nartifacts: {artifact_name}\n\nDone.\n"
        );
        run(
            &owner,
            "UPDATE goals.runs SET state = 'checking', claim = NULL, lease_until = NULL,
                cause = 'exit', exit_code = 0, result = $2 WHERE run_id = $1",
            &[&run_id.0, &result],
        )
        .await;
        goals::verify::one(&store, &home, run_id, None)
            .await
            .unwrap();
        r2::<String, String>(
            &owner,
            "SELECT state, coalesce(cause, '') FROM goals.runs WHERE run_id = $1",
            &[&run_id.0],
        )
        .await
    };

    // Generic nonempty_files passes, yet the pinned private kit's rerun proof rejects bad content.
    let (bad_state, bad_cause) = run_case("Bad output", "out.txt", b"just text\n").await;
    assert_eq!(bad_state, "rejected", "{bad_cause}");
    assert!(bad_cause.contains("missing VERIFIED marker"), "{bad_cause}");

    // Matching content passes both generic done_when and the pinned private kit proof.
    let (ok_state, ok_cause) = run_case("Good output", "out.txt", b"VERIFIED output\n").await;
    assert_eq!(ok_state, "proven", "{ok_cause}");
    assert!(ok_cause.contains("checked-kit v1 passed"), "{ok_cause}");

    // A non-code private-kit run declaring `proof: [forge]` must not bypass branch verification.
    let forge_manifest = manifest("forge-kit", "read", "", "", "none", "", "forge");
    let forge_kit = store
        .scoped(&alpha, async |tx| {
            Ok(
                private_kits::create_kit(tx, "forge-kit", &forge_manifest, &skills)
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let forge_conv = Uuid::new_v4();
    let forge_run = store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'Goal prompt')",
                &[&forge_conv],
            )
            .await?;
            let goal =
                goals::goal_open(tx, &alpha, forge_conv, "Forge proof", "Verify", None, None)
                    .await?;
            let task = NewTask {
                title: "Forge proof".to_owned(),
                purpose: "Ensure forge proof is not skipped".to_owned(),
                done_when: "{\"nonempty_files\":[\"out.txt\"]}".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "Produce out.txt".to_owned(),
                skills: Vec::new(),
                tool: Some("lina-engine".to_owned()),
                after: Vec::new(),
                needs: TaskNeeds::default(),
                secrets: Vec::new(),
                proof: Vec::new(),
                outward: Vec::new(),
            };
            let task_id = goals::plan_change(tx, goal, &[task], &[]).await?[0];
            let run_id = goals::run_queue(
                tx,
                task_id,
                NewRun {
                    brief: "Run",
                    started_by: StartedBy::Plan,
                    tool: Some("lina-engine"),
                },
            )
            .await?
            .unwrap();
            private_kits::pin_run(tx, run_id, forge_kit.kit_id, None)
                .await
                .unwrap();
            Ok(run_id)
        })
        .await
        .unwrap();
    let forge_claim = Uuid::new_v4();
    run(
        &owner,
        "UPDATE goals.runs SET state = 'running', claim = $2, lease_until = now() + interval '5 minutes' WHERE run_id = $1",
        &[&forge_run.0, &forge_claim],
    )
    .await;
    assert!(
        lina_core::artifacts::keep(
            &store,
            &home,
            forge_run,
            goals::Claim(forge_claim),
            "out.txt",
            b"VERIFIED output\n".to_vec(),
        )
        .await
        .unwrap()
    );
    run(
        &owner,
        "UPDATE goals.runs SET state = 'checking', claim = NULL, lease_until = NULL,
            cause = 'exit', exit_code = 0, result = 'result: done\nstands: completed\nnext: none\nartifacts: out.txt\n\nDone.\n'
         WHERE run_id = $1",
        &[&forge_run.0],
    )
    .await;
    goals::verify::one(&store, &home, forge_run, None)
        .await
        .unwrap();
    let (forge_state, forge_cause) = r2::<String, String>(
        &owner,
        "SELECT state, coalesce(cause, '') FROM goals.runs WHERE run_id = $1",
        &[&forge_run.0],
    )
    .await;
    assert_eq!(forge_state, "unverified", "{forge_cause}");
    assert!(forge_cause.contains("forge proof"), "{forge_cause}");

    // An artifact-only private kit passes even when the declared artifact is a large-file upload
    // (contents are not read or staged), while a rerun proof still refuses large-file uploads.
    let artifacts_manifest = manifest("large-kit", "read", "", "", "none", "", "artifacts");
    let artifacts_kit = store
        .scoped(&alpha, async |tx| {
            Ok(
                private_kits::create_kit(tx, "large-kit", &artifacts_manifest, &skills)
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let run_large_case = async |kit_id: Uuid, title: &str| -> (String, String) {
        let conv = Uuid::new_v4();
        let run_id = store
            .scoped(&alpha, async |tx| {
                tx.execute(
                    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES ($1, 'alpha', 'goal', 'Goal prompt')",
                    &[&conv],
                )
                .await?;
                let goal = goals::goal_open(tx, &alpha, conv, title, "Verify", None, None).await?;
                let task = NewTask {
                    title: title.to_owned(),
                    purpose: "Verify large artifact handling".to_owned(),
                    done_when: "{\"nonempty_files\":[\"out.txt\"]}".to_owned(),
                    kind: TaskKind::Other { doer: None },
                    brief: "Produce large out.txt".to_owned(),
                    skills: Vec::new(),
                    tool: Some("lina-engine".to_owned()),
                    after: Vec::new(),
                    needs: TaskNeeds::default(),
                    secrets: Vec::new(),
                    proof: Vec::new(),
                    outward: Vec::new(),
                };
                let task_id = goals::plan_change(tx, goal, &[task], &[]).await?[0];
                let run_id = goals::run_queue(
                    tx,
                    task_id,
                    NewRun {
                        brief: "Run",
                        started_by: StartedBy::Plan,
                        tool: Some("lina-engine"),
                    },
                )
                .await?
                .unwrap();
                private_kits::pin_run(tx, run_id, kit_id, None)
                    .await
                    .unwrap();
                Ok(run_id)
            })
            .await
            .unwrap();
        let claim = Uuid::new_v4();
        run(
            &owner,
            "UPDATE goals.runs SET state = 'running', claim = $2, lease_until = now() + interval '5 minutes' WHERE run_id = $1",
            &[&run_id.0, &claim],
        )
        .await;
        store
            .shared(async |tx| {
                assert!(
                    goals::artifact_add(
                        tx,
                        run_id,
                        Some(goals::Claim(claim)),
                        "out.txt",
                        &[7; 32],
                        1_024,
                        true
                    )
                    .await?
                );
                Ok(())
            })
            .await
            .unwrap();
        run(
            &owner,
            "UPDATE goals.runs SET state = 'checking', claim = NULL, lease_until = NULL,
                cause = 'exit', exit_code = 0,
                result = 'result: done\nstands: completed\nnext: none\nartifacts: out.txt\n\nDone.\n'
             WHERE run_id = $1",
            &[&run_id.0],
        )
        .await;
        goals::verify::one(&store, &home, run_id, None)
            .await
            .unwrap();
        r2::<String, String>(
            &owner,
            "SELECT state, coalesce(cause, '') FROM goals.runs WHERE run_id = $1",
            &[&run_id.0],
        )
        .await
    };
    let (large_ok_state, large_ok_cause) =
        run_large_case(artifacts_kit.kit_id, "Large artifact-only").await;
    assert_eq!(large_ok_state, "proven", "{large_ok_cause}");
    assert!(
        large_ok_cause.contains("large-kit v1 passed: artifacts"),
        "{large_ok_cause}"
    );
    let (large_rerun_state, large_rerun_cause) = run_large_case(kit.kit_id, "Large rerun").await;
    assert_eq!(large_rerun_state, "unverified", "{large_rerun_cause}");
    assert!(
        large_rerun_cause.contains("is a large file"),
        "{large_rerun_cause}"
    );

    // Rerun-only private kits must still require every declared result.artifacts entry before running the script.
    let rerun_only_manifest = manifest(
        "rerun-only-kit",
        "read",
        "",
        "",
        "none",
        "",
        "{rerun: workflow/scripts/check.mjs}",
    )
    .replace("[out.txt]", "[out.txt, evidence.json]");
    let rerun_only_kit = store
        .scoped(&alpha, async |tx| {
            Ok(
                private_kits::create_kit(tx, "rerun-only-kit", &rerun_only_manifest, &skills)
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let (missing_state, missing_cause) =
        run_large_case(rerun_only_kit.kit_id, "Rerun missing artifact").await;
    assert_eq!(missing_state, "rejected", "{missing_cause}");
    assert!(
        missing_cause.contains("missing declared artifact(s): evidence.json"),
        "{missing_cause}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn automatic_replacement_runs_keep_pinned_private_kit_and_hash() {
    let (db, owner) = open_owner("private_kits_requeue").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test')",
    )
    .await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");

    let v1_manifest = manifest("carry-kit", "read", "", "", "none", "", "artifacts");
    let v1_skills = workflow_skill("Step 1: v1.", PASSING_CHECK);
    let v2_skills = workflow_skill("Step 1: v2.", PASSING_CHECK);
    let v1 = store
        .scoped(&alpha, async |tx| {
            Ok(
                private_kits::create_kit(tx, "carry-kit", &v1_manifest, &v1_skills)
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let run1 = seed_run(&store, &alpha, "Lost private run").await;
    let expected_pin = RunKitPin::Private {
        kit_id: v1.kit_id,
        version: 1,
        content_hash: v1.content_hash.clone(),
    };
    let pin1 = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::pin_run(tx, run1, v1.kit_id, None)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pin1, expected_pin);

    // Promote v2 while run1 is still pinned to v1 so replacement must not drift to active v2 or bundled.
    let cand = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::draft_candidate(
                tx,
                CandidateDraft {
                    kit_id: v1.kit_id,
                    base_version: 1,
                    manifest_yaml: &v1_manifest,
                    skills: &v2_skills,
                    source_run_id: None,
                    source_finding_id: None,
                    learning_summary: "Upgrade to v2",
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let evidence = private_kits::verify_snapshot(
        "carry-kit",
        &cand.manifest_yaml,
        &cand.skills,
        &BTreeMap::new(),
        Duration::from_secs(5),
    )
    .await;
    assert!(evidence.passed, "{evidence:?}");
    let v2 = store
        .scoped(&alpha, async |tx| {
            assert!(
                private_kits::record_verification(tx, cand.candidate_id, &evidence)
                    .await
                    .unwrap()
            );
            Ok(private_kits::approve_candidate(
                tx,
                cand.candidate_id,
                Approval {
                    explicit_user_approval: true,
                    confirm_escalations: false,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(v2.version, 2);

    let node_id = Uuid::new_v4();
    let claim1 = Uuid::new_v4();
    run(
        &owner,
        "INSERT INTO public.nodes (node_id, name, keeper)
         VALUES ($1, 'worker-1', 'alpha')",
        &[&node_id],
    )
    .await;
    run(
        &owner,
        "UPDATE goals.runs SET state = 'running', node_id = $2, claim = $3,
            lease_until = now() - interval '10 seconds'
         WHERE run_id = $1",
        &[&run1.0, &node_id, &claim1],
    )
    .await;

    // 1. Silent-run recovery (`run_cancel_silent` -> `cancel_and_queue` -> `queue_again`).
    let cancelled = store
        .shared(async |tx| goals::run_cancel_silent(tx, run1, Duration::ZERO).await)
        .await
        .unwrap();
    assert!(cancelled);
    let task_id: Uuid = one(
        &owner,
        "SELECT task_id FROM goals.runs WHERE run_id = $1",
        &[&run1.0],
    )
    .await;
    let run2_id: Uuid = one(
        &owner,
        "SELECT run_id FROM goals.runs WHERE task_id = $1 AND attempt = 2",
        &[&task_id],
    )
    .await;
    let pin2 = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::run_kit_pin(tx, RunId(run2_id))
                .await
                .unwrap()
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pin2, expected_pin);

    // 2. Quiet-node recovery (`runs_recover_quiet` -> `recover_node_run` -> `cancel_and_queue` -> `queue_again`).
    let claim2 = Uuid::new_v4();
    run(
        &owner,
        "UPDATE goals.runs SET state = 'running', node_id = $2, claim = $3,
            lease_until = now() - interval '10 seconds'
         WHERE run_id = $1",
        &[&run2_id, &node_id, &claim2],
    )
    .await;
    store
        .shared(async |tx| {
            goals::runs_recover_quiet(tx, std::time::SystemTime::now(), Duration::ZERO).await
        })
        .await
        .unwrap();
    let run3_id: Uuid = one(
        &owner,
        "SELECT run_id FROM goals.runs WHERE task_id = $1 AND attempt = 3",
        &[&task_id],
    )
    .await;
    let pin3 = store
        .scoped(&alpha, async |tx| {
            Ok(private_kits::run_kit_pin(tx, RunId(run3_id))
                .await
                .unwrap()
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pin3, expected_pin);
}
