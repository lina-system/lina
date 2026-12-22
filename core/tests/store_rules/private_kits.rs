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
