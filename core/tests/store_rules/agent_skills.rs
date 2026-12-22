//! Agent-maintained versioned skills (migration 0377, lina#2214): checked promotion and rollback,
//! strict per-agent RLS and immutability, separation from official/user-owned/#1183 private kits,
//! effective-revision agreement across name collisions, consultation copying nothing, and
//! provenance-bearing selective copy with fresh grant checks on explicit area transfer.

use std::collections::BTreeMap;
use std::fs;
use std::time::Duration;

use lina_core::goals::agent_skills::{
    self, Error as SkillError, PrivateKitSource, RevisionDraft, SkillSource, SourceGrantCheck,
    TransferRequest,
};
use lina_core::goals::run_skills::{Folder, Skill, SkillFile, Skills};
use lina_core::goals::{self, NewRun, NewTask, RunId, StartedBy, TaskKind, TaskNeeds};
use lina_core::intake::{self, IntakeConfig, IntakeRequest, Source};
use lina_core::permissions::desk;
use lina_core::store::{AgentId, Store};
use lina_core::talk::consult::{
    self, CitedSource, ConsultReason, ConsultSource, ConsultationTrigger, ReplyOutcome,
    SpecialistReply,
};
use lina_core::talk::routing::panel::SourceItem;
use lina_core::views::{Can, FileRef};
use lina_core::world::responsibilities::{self, SetRequest};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const PASSING_SCRIPT: &str = "import fs from 'node:fs';\n\
    const ok = fs.existsSync('out.txt') && fs.readFileSync('out.txt', 'utf8').includes('ok');\n\
    process.stdout.write(JSON.stringify({ result: ok ? 'passed' : 'failed', problems: ok ? [] : ['bad out.txt'] }));\n\
    process.exit(ok ? 0 : 1);\n";

const FAILING_SCRIPT: &str = "process.stdout.write(JSON.stringify({ result: 'failed', problems: ['check failed'] }));\n\
    process.exit(1);\n";

fn skill_files(name: &str, body: &str, script: Option<&str>) -> Vec<SkillFile> {
    let mut files = vec![SkillFile {
        path: "SKILL.md".to_owned(),
        executable: false,
        content: format!("---\nname: {name}\ndescription: Method {name}.\n---\n# {name}\n{body}\n")
            .into_bytes(),
    }];
    if let Some(script) = script {
        files.push(SkillFile {
            path: "scripts/check.mjs".to_owned(),
            executable: false,
            content: script.as_bytes().to_vec(),
        });
    }
    files
}

fn fixture_ok() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([("out.txt".to_owned(), b"ok\n".to_vec())])
}

async fn seed_agent(owner: &Client, id: &str) {
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
             VALUES ($1, $1, 'General', 'Plain.', 'test-model', 'medium', 'UTC', 4000)
             ON CONFLICT (agent_id) DO NOTHING",
            &[&id],
        )
        .await
        .unwrap();
}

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
                goals::goal_open(tx, agent, conv, title, "Run skill test", None, None).await?;
            let added = goals::plan_change(
                tx,
                goal,
                &[NewTask {
                    title: title.to_owned(),
                    purpose: "Exercise agent skills".to_owned(),
                    done_when: r#"{"nonempty_files":["out.txt"]}"#.to_owned(),
                    kind: TaskKind::Other { doer: None },
                    brief: "Produce out.txt".to_owned(),
                    skills: Vec::new(),
                    tool: Some("lina-engine".to_owned()),
                    after: Vec::new(),
                    needs: TaskNeeds::default(),
                    secrets: Vec::new(),
                    proof: Vec::new(),
                    outward: Vec::new(),
                }],
                &[],
            )
            .await?;
            let run = goals::run_queue(
                tx,
                added[0],
                NewRun {
                    brief: "Run the method",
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

async fn seed_app_conv(store: &Store, agent: &str) -> Uuid {
    let conv = intake::receive(
        store,
        &IntakeRequest {
            request_key: format!("skill-seed-{agent}"),
            agent: agent.to_owned(),
            source: Source::Owner,
            sender: "owner".to_owned(),
            text: "Hello".to_owned(),
            outside: None,
            reply_to: None,
            thread_key: None,
            is_bot: false,
            kind: None,
            size: None,
        },
        &IntakeConfig::default(),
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

#[tokio::test]
async fn agent_skill_checked_versioning_rollback_and_file_isolation() {
    let (db, owner) = open_owner("agent_skills_lifecycle").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");

    let home = std::env::temp_dir().join(format!("lina-agent-skills-{}", Uuid::new_v4().simple()));
    let official_file = home.join("skills/shared-method/SKILL.md");
    let user_file = home.join("agents/alpha/skills/shared-method/SKILL.md");
    fs::create_dir_all(official_file.parent().unwrap()).unwrap();
    fs::create_dir_all(user_file.parent().unwrap()).unwrap();
    let official_bytes = b"---\nname: shared-method\n---\n# Official untouched\n";
    let user_bytes = b"---\nname: shared-method\n---\n# User untouched\n";
    fs::write(&official_file, official_bytes).unwrap();
    fs::write(&user_file, user_bytes).unwrap();

    // Create v1 of an agent skill with the same name as official/user files.
    let v1_files = skill_files("shared-method", "Agent v1.", Some(PASSING_SCRIPT));
    let v1 = store
        .scoped(&alpha, async |tx| {
            Ok(
                agent_skills::create_skill(tx, "shared-method", &v1_files, None, "initial")
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    assert_eq!(v1.version, 1);
    assert_eq!(v1.origin, "created");

    // Draft a failing revision: check fails, record_check refuses mismatched hash for pass, promote refuses.
    let bad_files = skill_files("shared-method", "Agent broken.", Some(FAILING_SCRIPT));
    let bad_rev = store
        .scoped(&alpha, async |tx| {
            Ok(agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id: v1.skill_id,
                    base_version: 1,
                    files: &bad_files,
                    summary: "broken attempt",
                    source_run_id: None,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let bad_ev = agent_skills::check_revision(
        "shared-method",
        &bad_files,
        &fixture_ok(),
        Some("scripts/check.mjs"),
        Duration::from_secs(10),
    )
    .await;
    assert!(!bad_ev.passed);
    let mismatched = agent_skills::CheckEvidence {
        content_hash: v1.content_hash.clone(),
        passed: true,
        ..bad_ev.clone()
    };
    let (recorded_bad, mismatched_ok, promote_err) = store
        .scoped(&alpha, async |tx| {
            let mm = agent_skills::record_check(tx, bad_rev.revision_id, &mismatched)
                .await
                .unwrap();
            let rec = agent_skills::record_check(tx, bad_rev.revision_id, &bad_ev)
                .await
                .unwrap();
            let err = agent_skills::promote_revision(tx, bad_rev.revision_id)
                .await
                .unwrap_err();
            Ok((rec, mm, err))
        })
        .await
        .unwrap();
    assert!(recorded_bad && !mismatched_ok);
    assert!(matches!(promote_err, SkillError::NotChecked));

    // Draft and promote a passing v2 revision.
    let v2_files = skill_files("shared-method", "Agent v2 improved.", Some(PASSING_SCRIPT));
    let v2_rev = store
        .scoped(&alpha, async |tx| {
            Ok(agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id: v1.skill_id,
                    base_version: 1,
                    files: &v2_files,
                    summary: "improved method",
                    source_run_id: None,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let v2_ev = agent_skills::check_revision(
        "shared-method",
        &v2_files,
        &fixture_ok(),
        Some("scripts/check.mjs"),
        Duration::from_secs(10),
    )
    .await;
    assert!(v2_ev.passed, "{v2_ev:?}");
    let v2 = store
        .scoped(&alpha, async |tx| {
            assert!(
                agent_skills::record_check(tx, v2_rev.revision_id, &v2_ev)
                    .await
                    .unwrap()
            );
            Ok(agent_skills::promote_revision(tx, v2_rev.revision_id)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(v2.origin, "revision_promoted");
    assert_eq!(v2.parent_version, Some(1));

    // Roll back v2 -> v1 after a regression; v2 remains immutable and files on disk stay untouched.
    let rb = store
        .scoped(&alpha, async |tx| {
            Ok(
                agent_skills::rollback_skill(tx, v1.skill_id, 1, "post-promotion regression")
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    assert_eq!((rb.from_version, rb.to_version), (2, 1));
    let (active, kept_v2) = store
        .scoped(&alpha, async |tx| {
            Ok((
                agent_skills::get_active(tx, v1.skill_id)
                    .await
                    .unwrap()
                    .unwrap(),
                agent_skills::get_version(tx, v1.skill_id, 2)
                    .await
                    .unwrap()
                    .unwrap(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(active.version, 1);
    assert_eq!(kept_v2.content_hash, v2.content_hash);
    assert_eq!(fs::read(&official_file).unwrap(), official_bytes);
    assert_eq!(fs::read(&user_file).unwrap(), user_bytes);
    fs::remove_dir_all(&home).unwrap();
}

#[tokio::test]
async fn agent_skills_enforce_strict_rls_immutability_and_revoke_direct_dml() {
    let (db, owner) = open_owner("agent_skills_rls").await;
    seed_agent(&owner, "alpha").await;
    seed_agent(&owner, "beta").await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");

    let files = skill_files("alpha-only", "Alpha secret method.", None);
    let created = store
        .scoped(&alpha, async |tx| {
            Ok(
                agent_skills::create_skill(tx, "alpha-only", &files, None, "v1")
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let run1 = seed_run(&store, &alpha, "Alpha run").await;
    let official = Folder::from_entries(BTreeMap::new());
    let res =
        agent_skills::resolve_effective_for_worker(&official, None, std::slice::from_ref(&created));
    store
        .scoped(&alpha, async |tx| {
            agent_skills::record_run_revisions(
                tx,
                run1,
                &res.entries_for(["alpha-only".to_owned()]),
            )
            .await
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();

    // Beta sees nothing and cannot mutate alpha's skill.
    let beta_app = agent(&db, "beta").await;
    check! {
        count_of(&beta_app, "SELECT count(*) FROM goals.agent_skills", &[]).await => 0;
        count_of(&beta_app, "SELECT count(*) FROM goals.agent_skill_versions", &[]).await => 0;
        count_of(&beta_app, "SELECT count(*) FROM goals.agent_skill_revisions", &[]).await => 0;
        count_of(&beta_app, "SELECT count(*) FROM goals.agent_skill_rollbacks", &[]).await => 0;
        count_of(&beta_app, "SELECT count(*) FROM goals.run_skill_revisions", &[]).await => 0;
    }
    let beta_draft = store
        .scoped(&beta, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT goals.draft_agent_skill_revision($1, 1, $2, $3, 'probe', '{}'::jsonb, NULL)",
                    &[
                        &created.skill_id,
                        &created.content_hash,
                        &tokio_postgres::types::Json(&files),
                    ],
                )
                .await
                .unwrap()
                .get::<_, Option<Uuid>>(0))
        })
        .await
        .unwrap();
    assert!(beta_draft.is_none());

    // Direct DML by lina_app and transfer calls by lina_app are refused.
    refused! {
        &beta_app, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO goals.agent_skills (name) VALUES ('direct')";
        "INSERT INTO goals.agent_skill_versions (skill_id, version, content_hash, files, origin) VALUES (gen_random_uuid(), 1, repeat('a', 64), '[]'::jsonb, 'created')";
        "DELETE FROM goals.agent_skills";
        "SELECT * FROM goals.transfer_agent_skills('alpha', 'beta', 'accounts', 'default', ARRAY[gen_random_uuid()])";
        "SELECT world.transfer_agents_eligible('alpha', 'beta', 'accounts', 'default')";
    }

    // History tables are immutable even for owner.
    let rb = store
        .scoped(&alpha, async |tx| {
            Ok(
                agent_skills::rollback_skill(tx, created.skill_id, 1, "audit probe")
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    assert_eq!(rb.to_version, 1);
    refused! {
        &owner, SqlState::CHECK_VIOLATION =>
        "UPDATE goals.agent_skill_versions SET note = 'tampered'";
        "DELETE FROM goals.agent_skill_versions";
        "UPDATE goals.agent_skill_rollbacks SET reason = 'tampered'";
        "DELETE FROM goals.run_skill_revisions";
    }
}

#[tokio::test]
async fn effective_revision_agrees_under_name_collisions_and_fails_closed_on_mismatch() {
    let (db, owner) = open_owner("agent_skills_collision").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");

    let official_files = skill_files("shared", "Official rules.", None);
    let agent_files = skill_files("shared", "Agent copy.", None);
    let agent_only_v1 = skill_files("agent-only", "Agent v1.", None);
    let agent_only_v2 = skill_files("agent-only", "Agent v2.", None);

    let (shared_ag, only_v1) = store
        .scoped(&alpha, async |tx| {
            let s = agent_skills::create_skill(tx, "shared", &agent_files, None, "v1")
                .await
                .unwrap();
            let o = agent_skills::create_skill(tx, "agent-only", &agent_only_v1, None, "v1")
                .await
                .unwrap();
            Ok((s, o))
        })
        .await
        .unwrap();

    let official = Folder::from_entries(BTreeMap::from([(
        "shared".to_owned(),
        official_files.clone(),
    )]));
    let resolved = agent_skills::resolve_effective_for_worker(
        &official,
        None,
        &[shared_ag.clone(), only_v1.clone()],
    );
    assert_eq!(resolved.skills["shared"].source, SkillSource::Official);
    assert_eq!(
        resolved.skills["shared"].shadowed_sources,
        vec![SkillSource::Agent]
    );
    assert_eq!(resolved.skills["agent-only"].source, SkillSource::Agent);

    let run = seed_run(&store, &alpha, "Collision run").await;
    let entries = resolved.entries_for(["shared".to_owned(), "agent-only".to_owned()]);
    store
        .scoped(&alpha, async |tx| {
            agent_skills::record_run_revisions(tx, run, &entries)
                .await
                .unwrap();
            // Idempotent on exact match.
            agent_skills::record_run_revisions(tx, run, &entries)
                .await
                .unwrap();
            // Redelivery stays resumable when only shadowed_sources changes, preserving the original audit row.
            let mut shadowed_changed = entries.clone();
            shadowed_changed
                .iter_mut()
                .find(|s| s.name == "shared")
                .unwrap()
                .shadowed_sources
                .clear();
            agent_skills::record_run_revisions(tx, run, &shadowed_changed)
                .await
                .unwrap();
            let preserved = agent_skills::run_revisions(tx, run).await.unwrap();
            let shared = preserved.iter().find(|r| r.skill_name == "shared").unwrap();
            assert_eq!(shared.shadowed_sources, vec!["agent"]);
            // Conflicting source for the same run and skill name is refused.
            let mut conflicting = entries.clone();
            conflicting[0].source = SkillSource::Agent;
            conflicting[0].skill_id = Some(shared_ag.skill_id);
            conflicting[0].skill_version = Some(shared_ag.version);
            conflicting[0].content_hash = shared_ag.content_hash.clone();
            conflicting[0].revision_key = format!(
                "agent:alpha:{}:v1:{}",
                shared_ag.skill_id, shared_ag.content_hash
            );
            let err = agent_skills::record_run_revisions(tx, run, &conflicting)
                .await
                .unwrap_err();
            assert!(matches!(err, SkillError::RunRecordRefused(ref r) if r == "mismatch"));
            Ok(())
        })
        .await
        .unwrap();

    // Private kit shadows official and agent without leaking agent-only.
    let pk_skills = vec![Skill {
        name: "shared".to_owned(),
        files: skill_files("shared", "Private kit.", None),
    }];
    let pk_res = agent_skills::resolve_effective_for_worker(
        &official,
        Some(PrivateKitSource {
            kit_id: Uuid::new_v4(),
            version: 1,
            skills: &pk_skills,
        }),
        &[shared_ag, only_v1.clone()],
    );
    assert_eq!(pk_res.skills.len(), 1);
    assert_eq!(pk_res.skills["shared"].source, SkillSource::PrivateKit);
    assert_eq!(
        pk_res.skills["shared"].shadowed_sources,
        vec![SkillSource::Official, SkillSource::Agent]
    );

    // Promote agent-only to v2 after recording v1; the run's pinned record stays v1 and verifies cleanly.
    let rev = store
        .scoped(&alpha, async |tx| {
            Ok(agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id: only_v1.skill_id,
                    base_version: 1,
                    files: &agent_only_v2,
                    summary: "v2",
                    source_run_id: None,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let ev = agent_skills::check_revision(
        "agent-only",
        &agent_only_v2,
        &BTreeMap::new(),
        None,
        Duration::from_secs(10),
    )
    .await;
    store
        .scoped(&alpha, async |tx| {
            assert!(
                agent_skills::record_check(tx, rev.revision_id, &ev)
                    .await
                    .unwrap()
            );
            let v2 = agent_skills::promote_revision(tx, rev.revision_id)
                .await
                .unwrap();
            assert_eq!(v2.version, 2);
            let recorded = agent_skills::run_revisions(tx, run).await.unwrap();
            assert_eq!(recorded.len(), 2);
            let only_rec = recorded
                .iter()
                .find(|r| r.skill_name == "agent-only")
                .unwrap();
            assert_eq!(only_rec.skill_version, Some(1));
            assert_eq!(only_rec.content_hash, only_v1.content_hash);
            let shared_rec = recorded.iter().find(|r| r.skill_name == "shared").unwrap();
            assert_eq!(shared_rec.source, SkillSource::Official);
            assert_eq!(shared_rec.shadowed_sources, ["agent"]);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn consultation_copies_nothing_and_area_transfer_copies_only_selected_with_provenance() {
    let (db, mut owner) = open_owner("agent_skills_transfer").await;
    seed_agent(&owner, "alpha").await;
    seed_agent(&owner, "beta").await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");

    // Seed alpha's Desk grant (never transferred to beta).
    let desk_file = FileRef {
        repo: "accounts".to_owned(),
        path: "ledger.csv".to_owned(),
    };
    let born = "1111111111111111111111111111111111111111";
    let by = serde_json::json!({"kind": "owner", "device": "test"});
    desk::allow(&store, "alpha", &desk_file, born, Can::Read, &by)
        .await
        .unwrap();

    // Seed two alpha skills; selected-ledger is promoted to v2 anchored to a private source_run_id.
    let private_run = seed_run(&store, &alpha, "Alpha private run").await;
    let selected_v1_files = skill_files("selected-ledger", "Check totals v1.", None);
    let selected_v2_files = skill_files("selected-ledger", "Check totals v2.", None);
    let unselected_files = skill_files("unselected-private", "Stay on alpha.", None);
    let (selected_v2, unselected) = store
        .scoped(&alpha, async |tx| {
            let s1 = agent_skills::create_skill(
                tx,
                "selected-ledger",
                &selected_v1_files,
                Some(private_run),
                "v1",
            )
            .await
            .unwrap();
            let u = agent_skills::create_skill(
                tx,
                "unselected-private",
                &unselected_files,
                Some(private_run),
                "private",
            )
            .await
            .unwrap();
            let rev = agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id: s1.skill_id,
                    base_version: 1,
                    files: &selected_v2_files,
                    summary: "v2",
                    source_run_id: Some(private_run),
                },
            )
            .await
            .unwrap();
            Ok((rev, u))
        })
        .await
        .unwrap();
    let v2_ev = agent_skills::check_revision(
        "selected-ledger",
        &selected_v2_files,
        &BTreeMap::new(),
        None,
        Duration::from_secs(10),
    )
    .await;
    let selected_v2 = store
        .scoped(&alpha, async |tx| {
            assert!(
                agent_skills::record_check(tx, selected_v2.revision_id, &v2_ev)
                    .await
                    .unwrap()
            );
            Ok(agent_skills::promote_revision(tx, selected_v2.revision_id)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(selected_v2.version, 2);

    // 1. Real consultation between alpha and beta copies zero skills.
    let alpha_conv = seed_app_conv(&store, "alpha").await;
    let src = ConsultSource {
        item: SourceItem {
            source_id: "s1".to_owned(),
            canonical_id: "s1".to_owned(),
            title: "Public summary".to_owned(),
            version: "r1".to_owned(),
            content: "Balance verified".to_owned(),
            permitted_agents: ["alpha", "beta"].into_iter().map(str::to_owned).collect(),
        },
        desk: None,
        is_original: true,
    };
    let (consultation, _, q_dec) = consult::open(
        &store,
        &IntakeConfig::default(),
        &consult::OpenRequest {
            trigger: ConsultationTrigger::Consult(ConsultReason::IndependentCheck),
            request_key: "consult-no-copy-2214",
            thread_key: "consult-thread-2214",
            asker: "alpha",
            specialist: "beta",
            origin_conversation: alpha_conv,
            question: "Does r1 balance?",
            criterion: "Confirm balance",
            stop_boundary: "Read-only opinion",
            sources: std::slice::from_ref(&src),
            deadline_at: None,
        },
    )
    .await
    .unwrap();
    let specialist_conv = q_dec.target_id.unwrap();
    let reply = SpecialistReply {
        author: "beta".to_owned(),
        finding: "r1 balances".to_owned(),
        cited_sources: vec![CitedSource {
            source_id: "s1".to_owned(),
            version: "r1".to_owned(),
        }],
        missing_facts: Vec::new(),
        limits: vec!["opinion only".to_owned()],
        outcome: ReplyOutcome::VerifiedFinding,
    };
    let (answered, _) = consult::answer(
        &store,
        &IntakeConfig::default(),
        consultation.consultation_id,
        q_dec.decision_id,
        "consult-no-copy-reply-2214",
        specialist_conv,
        &reply,
    )
    .await
    .unwrap();
    assert_eq!(answered.state, consult::ConsultationState::Answered);

    let beta_after_consult = store
        .scoped(&beta, async |tx| {
            Ok(agent_skills::list_skills(tx).await.unwrap())
        })
        .await
        .unwrap();
    assert!(beta_after_consult.is_empty());

    // 2. Transfer refused before beta is the explicit standing default for accounts/default.
    let mut owner_conn = connect(&db.owner_dsn()).await;
    let grant_pin = [SourceGrantCheck {
        file: desk_file.clone(),
        born: born.to_owned(),
    }];
    let before_assign = agent_skills::transfer_selected_skills(
        &mut owner_conn,
        &TransferRequest {
            from_agent: "alpha",
            to_agent: "beta",
            area: "accounts",
            scope: None,
            selected_skill_ids: &[selected_v2.skill_id],
            required_source_grants: &[],
        },
    )
    .await;
    assert!(before_assign.is_err());

    // Explicit area assignment alone copies zero skills.
    responsibilities::assign(
        &mut owner_conn,
        &SetRequest {
            area: "Accounts",
            scope: None,
            label: Some("Accounts"),
            keywords: Some(&["ledger".to_owned()]),
            agent_id: "beta",
            make_default: Some(true),
        },
    )
    .await
    .unwrap();
    assert!(
        store
            .scoped(&beta, async |tx| Ok(agent_skills::list_skills(tx)
                .await
                .unwrap()))
            .await
            .unwrap()
            .is_empty()
    );

    // 3. Fresh grant check refuses transfer while beta lacks its own live Desk grant.
    let missing_grant = agent_skills::transfer_selected_skills(
        &mut owner_conn,
        &TransferRequest {
            from_agent: "alpha",
            to_agent: "beta",
            area: "accounts",
            scope: None,
            selected_skill_ids: &[selected_v2.skill_id],
            required_source_grants: &grant_pin,
        },
    )
    .await;
    assert!(matches!(
        missing_grant,
        Err(SkillError::SourceGrantMissing { .. })
    ));
    assert!(
        !desk::granted(&store, "beta", &desk_file, born, Can::Read)
            .await
            .unwrap()
    );

    // Grant beta directly, then copy only selected-ledger.
    desk::allow(&store, "beta", &desk_file, born, Can::Read, &by)
        .await
        .unwrap();
    let copied = agent_skills::transfer_selected_skills(
        &mut owner_conn,
        &TransferRequest {
            from_agent: "alpha",
            to_agent: "beta",
            area: "accounts",
            scope: None,
            selected_skill_ids: &[selected_v2.skill_id],
            required_source_grants: &grant_pin,
        },
    )
    .await
    .unwrap();
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0].name, "selected-ledger");

    let (beta_skills, beta_v1) = store
        .scoped(&beta, async |tx| {
            Ok((
                agent_skills::list_skills(tx).await.unwrap(),
                agent_skills::get_version(tx, copied[0].new_skill_id, 1)
                    .await
                    .unwrap()
                    .unwrap(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(beta_skills.len(), 1);
    assert_ne!(beta_v1.skill_id, unselected.skill_id);
    assert_eq!(beta_v1.origin, "transferred_copy");
    assert!(beta_v1.source_run_id.is_none());
    let prov = beta_v1.provenance.as_ref().unwrap();
    assert_eq!(prov.source_agent_id, "alpha");
    assert_eq!(prov.source_skill_id, selected_v2.skill_id);
    assert_eq!(prov.source_version, 2);
    assert_eq!(prov.source_content_hash, selected_v2.content_hash);
    assert_eq!(prov.transfer_area, "accounts");
    assert_eq!(prov.transfer_scope, "default");

    // 4. Independent edits: beta edits its copy to v2 while alpha edits its original to v3.
    let beta_v2_files = skill_files("selected-ledger", "Beta independent edit.", None);
    let alpha_v3_files = skill_files("selected-ledger", "Alpha independent edit.", None);
    let beta_rev = store
        .scoped(&beta, async |tx| {
            Ok(agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id: beta_v1.skill_id,
                    base_version: 1,
                    files: &beta_v2_files,
                    summary: "beta edit",
                    source_run_id: None,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let alpha_rev = store
        .scoped(&alpha, async |tx| {
            Ok(agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id: selected_v2.skill_id,
                    base_version: 2,
                    files: &alpha_v3_files,
                    summary: "alpha edit",
                    source_run_id: None,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let beta_ev = agent_skills::check_revision(
        "selected-ledger",
        &beta_v2_files,
        &BTreeMap::new(),
        None,
        Duration::from_secs(10),
    )
    .await;
    let alpha_ev = agent_skills::check_revision(
        "selected-ledger",
        &alpha_v3_files,
        &BTreeMap::new(),
        None,
        Duration::from_secs(10),
    )
    .await;
    let (beta_v2, beta_v1_kept) = store
        .scoped(&beta, async |tx| {
            assert!(
                agent_skills::record_check(tx, beta_rev.revision_id, &beta_ev)
                    .await
                    .unwrap()
            );
            let v2 = agent_skills::promote_revision(tx, beta_rev.revision_id)
                .await
                .unwrap();
            let v1_kept = agent_skills::get_version(tx, beta_v1.skill_id, 1)
                .await
                .unwrap()
                .unwrap();
            Ok((v2, v1_kept))
        })
        .await
        .unwrap();
    let alpha_v3 = store
        .scoped(&alpha, async |tx| {
            assert!(
                agent_skills::record_check(tx, alpha_rev.revision_id, &alpha_ev)
                    .await
                    .unwrap()
            );
            Ok(agent_skills::promote_revision(tx, alpha_rev.revision_id)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!((beta_v2.version, alpha_v3.version), (2, 3));
    assert_ne!(beta_v2.content_hash, alpha_v3.content_hash);
    assert_eq!(beta_v1_kept.provenance.as_ref().unwrap().source_version, 2);

    // 5. Revoking beta's grant takes effect immediately without affecting alpha's grant.
    assert!(desk::revoke(&store, "beta", &desk_file, &by).await.unwrap());
    assert!(
        !desk::granted(&store, "beta", &desk_file, born, Can::Read)
            .await
            .unwrap()
    );
    assert!(
        desk::granted(&store, "alpha", &desk_file, born, Can::Read)
            .await
            .unwrap()
    );

    // 6. Transfer refuses overwriting an existing skill of the same name on beta.
    let dup = agent_skills::transfer_selected_skills(
        &mut owner_conn,
        &TransferRequest {
            from_agent: "alpha",
            to_agent: "beta",
            area: "accounts",
            scope: None,
            selected_skill_ids: &[selected_v2.skill_id],
            required_source_grants: &[],
        },
    )
    .await;
    assert!(dup.is_err());

    // 7. Transfer refuses any skill carrying a credential file or secret value.
    let secret_skill_id: Uuid = Uuid::new_v4();
    let bad_files = serde_json::json!([
        {"path": "SKILL.md", "executable": false, "content": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"---\nname: leaky\n---\n# Leaky\n")},
        {"path": ".env", "executable": false, "content": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"TOKEN=abc\n")}
    ]);
    let hash = "a".repeat(64);
    let tx = owner.transaction().await.unwrap();
    tx.execute(
        "INSERT INTO goals.agent_skills (skill_id, agent_id, name, active_version) VALUES ($1, 'alpha', 'leaky', 1)",
        &[&secret_skill_id],
    )
    .await
    .unwrap();
    tx.execute(
        "INSERT INTO goals.agent_skill_versions (skill_id, version, agent_id, content_hash, files, origin)
         VALUES ($1, 1, 'alpha', $2, $3, 'created')",
        &[&secret_skill_id, &hash, &bad_files],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let secret_refused = agent_skills::transfer_selected_skills(
        &mut owner_conn,
        &TransferRequest {
            from_agent: "alpha",
            to_agent: "beta",
            area: "accounts",
            scope: None,
            selected_skill_ids: &[secret_skill_id],
            required_source_grants: &[],
        },
    )
    .await;
    assert!(matches!(secret_refused, Err(SkillError::SecretValue(_))));
}

#[tokio::test]
async fn verifier_fails_closed_on_recorded_checker_disagreement_and_records_agent_revision() {
    let (db, owner) = open_owner("agent_skills_verify").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");
    let home = std::env::temp_dir().join(format!("lina-agent-verify-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&home).unwrap();

    // 1. Plain run with a recorded agent-maintained skill gets ProvenOn naming the exact version.
    let files = skill_files("my-method", "Step 1.", None);
    let ag = store
        .scoped(&alpha, async |tx| {
            Ok(
                agent_skills::create_skill(tx, "my-method", &files, None, "v1")
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let run1 = seed_run(&store, &alpha, "Agent skill verified").await;
    let official = Folder::from_entries(BTreeMap::new());
    let resolved =
        agent_skills::resolve_effective_for_worker(&official, None, std::slice::from_ref(&ag));
    store
        .scoped(&alpha, async |tx| {
            agent_skills::record_run_revisions(
                tx,
                run1,
                &resolved.entries_for(["my-method".to_owned()]),
            )
            .await
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let art_sha = [0u8; 32];
    owner
        .execute(
            "INSERT INTO goals.artifacts (run_id, name, bytes, sha256) VALUES ($1, 'out.txt', 3, $2)",
            &[&run1.0, &art_sha.as_slice()],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE goals.runs SET state = 'checking', cause = 'exit', exit_code = 0,
                result = 'result: done\nstands: complete\nnext: none\nartifacts: out.txt\n',
                state_at = now()
             WHERE run_id = $1",
            &[&run1.0],
        )
        .await
        .unwrap();
    goals::verify::one(&store, &home, run1, None).await.unwrap();
    let (state1, cause1): (String, String) = {
        let row = owner
            .query_one(
                "SELECT state, cause FROM goals.runs WHERE run_id = $1",
                &[&run1.0],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(state1, "proven", "{cause1}");
    assert!(cause1.contains("my-method@v1"), "{cause1}");

    // 2. Research run whose recorded sourcechk revision disagrees with kit_checker fails closed (unverified).
    let run2 = seed_run(&store, &alpha, "Checker mismatch").await;
    let checker_files = skill_files("sourcechk", "Pinned checker.", Some(PASSING_SCRIPT));
    let other_files = skill_files("sourcechk", "Agent impostor.", Some(FAILING_SCRIPT));
    let impostor = store
        .scoped(&alpha, async |tx| {
            Ok(
                agent_skills::create_skill(tx, "sourcechk", &other_files, None, "impostor")
                    .await
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let checker_folder = Folder::from_entries(BTreeMap::from([(
        "sourcechk".to_owned(),
        checker_files.clone(),
    )]));
    let checker_snap = Skills {
        version: checker_folder.version.clone(),
        skills: vec![Skill {
            name: "sourcechk".to_owned(),
            files: checker_files,
        }],
    };
    owner
        .execute(
            "UPDATE goals.tasks SET skills = ARRAY['research-report']::text[]
             WHERE task_id = (SELECT task_id FROM goals.runs WHERE run_id = $1)",
            &[&run2.0],
        )
        .await
        .unwrap();
    let wrong_res = agent_skills::resolve_effective_for_worker(
        &Folder::from_entries(BTreeMap::new()),
        None,
        &[impostor],
    );
    store
        .scoped(&alpha, async |tx| {
            agent_skills::record_run_revisions(
                tx,
                run2,
                &wrong_res.entries_for(["sourcechk".to_owned()]),
            )
            .await
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO goals.artifacts (run_id, name, bytes, sha256) VALUES ($1, 'out.txt', 3, $2)",
            &[&run2.0, &art_sha.as_slice()],
        )
        .await
        .unwrap();
    let started_rt = serde_json::json!({"kit": checker_folder.version});
    owner
        .execute(
            "UPDATE goals.runs SET state = 'checking', cause = 'exit', exit_code = 0,
                result = 'result: done\nstands: complete\nnext: none\nartifacts: out.txt\n',
                started_runtime = $2,
                kit_checker = $3,
                state_at = now()
             WHERE run_id = $1",
            &[
                &run2.0,
                &started_rt,
                &tokio_postgres::types::Json(&checker_snap),
            ],
        )
        .await
        .unwrap();
    goals::verify::one(&store, &home, run2, None).await.unwrap();
    let (state2, cause2): (String, String) = {
        let row = owner
            .query_one(
                "SELECT state, cause FROM goals.runs WHERE run_id = $1",
                &[&run2.0],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(state2, "unverified", "{cause2}");
    assert!(cause2.contains("disagrees with pinned checker"), "{cause2}");
    fs::remove_dir_all(&home).unwrap();
}
