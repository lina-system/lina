use std::fs;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use lina_core::forge::{Author, BRAIN, Change, Forge, Git};
use lina_core::goals;
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::learn::{
    self, COOLDOWN, EditOutcome, EvidenceInput, RestoreOutcome, RevertOutcome, ReviewStatus,
    StepOutcome, findings,
};
use lina_core::memory::{briefing, pages, reads};
use lina_core::store::AgentId;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::{db_init, git_cfg, open_conv, owner, store, tmp_dir};

fn reply(outcome: &str, reason_code: &str, rationale: &str, finding: Option<Value>) -> Reply {
    let body = json!({
        "outcome": outcome,
        "reason_code": reason_code,
        "rationale": rationale,
        "finding": finding,
    })
    .to_string();
    let usage = json!({"prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70});
    Reply::Stream(vec![body], Some(usage))
}

fn system_prompt(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "system")
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn user_prompt(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn sha256_hex(text: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text.as_bytes()))
}

fn repository(root: &Path) -> Git {
    git_cfg(
        root,
        &[],
        &["init", "--bare", "--initial-branch=main", "brain.git"],
    );
    Git::new(&format!("file://{}/{{repo}}.git", root.display()), root)
}

#[allow(clippy::too_many_arguments)]
async fn seed_source_span(
    o: &tokio_postgres::Client,
    s: &lina_core::store::Store,
    agent: &str,
    conv: Uuid,
    uid: &str,
    body: &str,
    start: i32,
    end: i32,
) -> (Uuid, i64, i64, String) {
    let turn = Uuid::new_v4();
    ex!(
        o,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, 'complete', 'test-model', 'medium')",
        turn,
        agent,
        conv
    );
    let sha = sha256_hex(body);
    let conv_str = conv.to_string();
    let msg_id: i64 = q1!(
        o,
        "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, role, content, content_sha256, speaker, grade, ts, turn_id)
         VALUES ($1, 'agent', $2, $3, 'tool', $4, $5, NULL, 'external', now(), $6) RETURNING message_id",
        uid,
        agent,
        conv_str,
        body,
        sha,
        turn
    );
    let source_id: i64 = q1!(
        o,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ($1, $2, $3, 'file', $4, $5, $6, $7) RETURNING source_id",
        agent,
        turn,
        msg_id,
        uid,
        sha,
        body.len() as i64,
        body
    );
    let span_id: i64 = sc! { s, agent, |tx| {
        Ok(tx.query_one("SELECT memory.add_span($1, $2, $3)", &[&source_id, &start, &end]).await?.get(0))
    }};
    (turn, source_id, span_id, format!("source:file:{sha}"))
}

#[allow(clippy::too_many_arguments)]
async fn add_ev_with_spans(
    s: &lina_core::store::Store,
    agent: &str,
    event_key: &str,
    session_id: &str,
    source_key: &str,
    subject: &str,
    summary: &str,
    spans: &[i64],
) -> bool {
    let srcs = vec![source_key.to_owned()];
    let subjs = vec![subject.to_owned()];
    sc! { s, agent, |tx| {
        learn::record_evidence_with_spans(tx, &EvidenceInput {
            kind: "page_change",
            event_key,
            session_id,
            sources: &srcs,
            subjects: &subjs,
            summary,
            goal_id: None,
            page_slug: None,
            line_id: None,
        }, spans).await
    }}
}

fn tree_digest(dir: &Path) -> String {
    let mut entries = Vec::new();
    collect_files(dir, dir, &mut entries);
    entries.sort();
    let mut h = Sha256::new();
    for (rel, bytes) in entries {
        h.update(rel.as_bytes());
        h.update([0]);
        h.update(bytes);
        h.update([0]);
    }
    base16ct::lower::encode_string(&h.finalize())
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.push((rel, fs::read(&path).unwrap()));
        }
    }
}

#[tokio::test]
async fn finding_versions_require_two_spans_two_sources_refuse_stale_and_unshown_ids() {
    let db = db_init("learn_findings_versions", &["alpha"]);
    // The two zones never share a date, and the rules are dated in the agent's at the claim and at the end.
    db.lina_core(&["agent", "set", "alpha", "--timezone", "Pacific/Pago_Pago"]);
    db.lina_core(&["person", "set", "--timezone", "Pacific/Kiritimati"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let body1 = "Invoice 101 missing PO line.";
    let body2 = "Report 202 missing PO line.";
    let (_, _, sp1a, key1) =
        seed_source_span(&o, &s, "alpha", conv1, "f-m1", body1, 0, body1.len() as i32).await;
    let sp1b: i64 = sc! { &s, "alpha", |tx| {
        let sid: i64 = tx.query_one("SELECT source_id FROM memory.spans WHERE span_id = $1", &[&sp1a]).await?.get(0);
        Ok(tx.query_one("SELECT memory.add_span($1, 0, 11)", &[&sid]).await?.get(0))
    }};
    let (_, _, sp2, key2) =
        seed_source_span(&o, &s, "alpha", conv2, "f-m2", body2, 0, body2.len() as i32).await;

    // Seed an active fixed rule to verify rules_changed blocks saving findings.
    let rule_turn = Uuid::new_v4();
    ex!(
        o,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        rule_turn,
        conv1
    );
    ex!(
        o,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, content, content_sha256, speaker, grade, ts, turn_id)
         VALUES ('r1', 'agent', 'alpha', 's1', 'user', 'Rule one.', 'rh1', 'owner', 'owner', now(), $1),
                ('r2', 'agent', 'alpha', 's1', 'user', 'Rule two.', 'rh2', 'owner', 'owner', now(), $1)",
        rule_turn
    );
    let rule_id = Uuid::new_v4();
    sc! { &s, "alpha", |tx| {
        tx.execute(
            "SELECT memory.record_standing_rule($1::uuid, 'r1', 'conduct', 'all', '*', NULL, 'Rule one.')",
            &[&rule_id],
        ).await?;
        Ok(())
    }};

    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        // 1. Only 1 span -> refused (insufficient_spans).
        reply(
            "kept",
            "pattern_kept",
            "too few",
            Some(json!({"title":"Check PO","summary":"Always verify PO","spans":[sp1a]})),
        ),
        // 2. Two spans from the same source -> refused (insufficient_spans).
        reply(
            "kept",
            "pattern_kept",
            "same src",
            Some(json!({"title":"Check PO","summary":"Always verify PO","spans":[sp1a, sp1b]})),
        ),
        // 3. Unshown span id -> refused (uncited_id).
        reply(
            "kept",
            "pattern_kept",
            "invented id",
            Some(
                json!({"title":"Check PO","summary":"Always verify PO","spans":[sp1a, 999_999_999]}),
            ),
        ),
        // 4. Valid kept finding (2 spans, 2 distinct sources) -> v1 saved!
        reply(
            "kept",
            "pattern_kept",
            "Both independent sessions verified PO lines.",
            Some(json!({
                "finding_key": "check-po-line",
                "title": "Check PO line",
                "summary": "Verify PO line before closing.",
                "when_applies": "Before closing invoice or report reviews.",
                "steps": ["Match PO number", "Confirm line total"],
                "checks": ["PO line is non-empty"],
                "limits": ["Skip drafts without PO"],
                "spans": [sp1a, sp2],
                "sources": [key1, key2],
            })),
        ),
        // 5. Rules change mid-flight -> deferred / rules_changed, no new version!
        Reply::Gated(
            vec![
                json!({
                    "outcome": "kept",
                    "reason_code": "pattern_kept",
                    "rationale": "late",
                    "finding": {"title":"Late","summary":"Should not save","spans":[sp1a, sp2]}
                })
                .to_string(),
            ],
            gate,
        ),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_780_000_000);

    // Run attempts 1-4 (refusing 1, 2, 3; saving 4).
    for i in 0..4 {
        add_ev_with_spans(
            &s,
            "alpha",
            &format!("a-{i}"),
            &conv1.to_string(),
            &key1,
            &format!("sub:a:{i}"),
            "Inv check",
            &[sp1a, sp1b],
        )
        .await;
        assert!(
            add_ev_with_spans(
                &s,
                "alpha",
                &format!("b-{i}"),
                &conv2.to_string(),
                &key2,
                &format!("sub:b:{i}"),
                "Rep check",
                &[sp2],
            )
            .await
        );
        let StepOutcome::Settled(rec) = learn::step_at(&s, &gateway, &agent, t).await.unwrap()
        else {
            panic!("expected settle on step {i}");
        };
        if i == 0 {
            let sys = system_prompt(&magpie.requests()[0].body);
            assert!(sys.contains("Deferring is the default"));
            assert!(sys.contains("fixed rules come first"));
            assert!(sys.contains("Every cited id must be one you were shown"));
            eq!(rec.status, ReviewStatus::Failed);
            eq!(rec.reason_code, "insufficient_spans");
            eq!(cnt!(o, "memory.findings"), 0);
        } else if i == 1 {
            eq!(rec.status, ReviewStatus::Failed);
            eq!(rec.reason_code, "insufficient_spans");
            eq!(cnt!(o, "memory.findings"), 0);
        } else if i == 2 {
            eq!(rec.status, ReviewStatus::Failed);
            eq!(rec.reason_code, "uncited_id");
            eq!(cnt!(o, "memory.findings"), 0);
        } else {
            eq!(rec.status, ReviewStatus::Kept);
            eq!(cnt!(o, "memory.findings"), 1);
            eq!(cnt!(o, "memory.finding_versions"), 1);
            assert!(cnt!(o, "memory.finding_version_spans") >= 2);
        }
        t += COOLDOWN;
    }

    let fid: Uuid = q1!(o, "SELECT finding_id FROM memory.findings");
    // Patch the mock reply queue placeholder? Better: run attempts 5 & 6 with a fresh Magpie carrying `fid`.
    let magpie2 = Magpie::start(vec![
        reply(
            "refined",
            "pattern_refined",
            "Added tax check.",
            Some(json!({
                "title": "Check PO line",
                "summary": "Verify PO line and tax before closing.",
                "when_applies": "Before closing invoice or report reviews.",
                "steps": ["Match PO number", "Confirm line total and tax"],
                "checks": ["PO line and tax are non-empty"],
                "limits": ["Skip drafts without PO"],
                "spans": [sp1a, sp2],
                "refines": {"finding_id": fid, "base_version": 1},
            })),
        ),
        reply(
            "refined",
            "pattern_refined",
            "Stale base.",
            Some(json!({
                "title": "Check PO line",
                "summary": "Should be refused.",
                "spans": [sp1a, sp2],
                "refines": {"finding_id": fid, "base_version": 1},
            })),
        ),
    ]);
    let gateway2 = lina_core::model::Magpie::new(&magpie2.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    // Move past rolling 24h day cap cleanly.
    t += Duration::from_secs(24 * 3600);

    add_ev_with_spans(
        &s,
        "alpha",
        "r-a",
        &conv1.to_string(),
        &key1,
        "sub:r:a",
        "Inv",
        &[sp1a],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "r-b",
            &conv2.to_string(),
            &key2,
            "sub:r:b",
            "Rep",
            &[sp2],
        )
        .await
    );
    let StepOutcome::Settled(refined) = learn::step_at(&s, &gateway2, &agent, t).await.unwrap()
    else {
        panic!("expected refined");
    };
    eq!(refined.status, ReviewStatus::Refined);
    assert!(user_prompt(&magpie2.requests()[0].body).contains(&fid.to_string()));

    let v2 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 2).await }.unwrap();
    eq!(
        v2.previous_summary.as_deref(),
        Some("Verify PO line before closing.")
    );
    eq!(v2.summary, "Verify PO line and tax before closing.");

    // Stale refinement targeting base_version = 1 when current is 2.
    t += COOLDOWN;
    add_ev_with_spans(
        &s,
        "alpha",
        "s-a",
        &conv1.to_string(),
        &key1,
        "sub:s:a",
        "Inv",
        &[sp1a],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "s-b",
            &conv2.to_string(),
            &key2,
            "sub:s:b",
            "Rep",
            &[sp2],
        )
        .await
    );
    let StepOutcome::Settled(stale) = learn::step_at(&s, &gateway2, &agent, t).await.unwrap()
    else {
        panic!("expected stale refusal");
    };
    eq!(stale.status, ReviewStatus::Failed);
    eq!(stale.reason_code, "stale_version");
    eq!(cnt!(o, "memory.finding_versions"), 2);

    // Rules changed mid-flight -> deferred / rules_changed, no finding written.
    t += Duration::from_secs(24 * 3600);
    add_ev_with_spans(
        &s,
        "alpha",
        "rc-a",
        &conv1.to_string(),
        &key1,
        "sub:rc:a",
        "Inv",
        &[sp1a],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "rc-b",
            &conv2.to_string(),
            &key2,
            "sub:rc:b",
            "Rep",
            &[sp2],
        )
        .await
    );
    let s_bg = s.clone();
    let a_bg = agent.clone();
    let task = tokio::spawn(async move { learn::step_at(&s_bg, &gateway, &a_bg, t).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        while magpie.requests().len() < 5 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    sc! { &s, "alpha", |tx| {
        tx.execute(
            "SELECT memory.record_standing_rule($1::uuid, 'r2', 'conduct', 'all', '*', NULL, 'Rule two.')",
            &[&rule_id],
        ).await?;
        Ok(())
    }};
    release.send(()).unwrap();
    let StepOutcome::Settled(rc) = task.await.unwrap().unwrap() else {
        panic!("expected rules_changed");
    };
    eq!(rc.status, ReviewStatus::Deferred);
    eq!(rc.reason_code, "rules_changed");
    eq!(cnt!(o, "memory.findings"), 1);
    eq!(cnt!(o, "memory.finding_versions"), 2);
}

#[tokio::test]
async fn library_proposal_dedup_and_public_issue_approval_floor() {
    let db = db_init("learn_proposals", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let (_, _, sp1, key1) =
        seed_source_span(&o, &s, "alpha", conv1, "p-m1", "Source A text", 0, 13).await;
    let (_, _, sp2, key2) =
        seed_source_span(&o, &s, "alpha", conv2, "p-m2", "Source B text", 0, 13).await;

    let magpie = Magpie::start(vec![
        // 1. branch_pr proposal (no card).
        reply(
            "kept",
            "pattern_kept",
            "Reusable workflow.",
            Some(json!({
                "finding_key": "verify-csv",
                "title": "Verify CSV",
                "summary": "Check CSV headers.",
                "spans": [sp1, sp2],
                "proposal": {
                    "kind": "branch_pr",
                    "repo": "lina-system/lina",
                    "path": "library/skills/verify-csv/SKILL.md",
                    "public": true,
                    "title": "Propose verify-csv skill",
                    "body": "Evidence from batch 1."
                }
            })),
        ),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_781_000_000);

    add_ev_with_spans(
        &s,
        "alpha",
        "p1-a",
        &conv1.to_string(),
        &key1,
        "sub:p1:a",
        "A",
        &[sp1],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "p1-b",
            &conv2.to_string(),
            &key2,
            "sub:p1:b",
            "B",
            &[sp2],
        )
        .await
    );
    let StepOutcome::Settled(r1) = learn::step_at(&s, &gateway, &agent, t).await.unwrap() else {
        panic!("expected branch_pr review");
    };
    eq!(r1.status, ReviewStatus::Kept);
    let fid: Uuid = q1!(
        o,
        "SELECT finding_id FROM memory.findings WHERE finding_key = 'verify-csv'"
    );
    eq!(cnt!(o, "learning.proposals"), 1);
    eq!(
        goals::open_proposal_cards(&s).await.unwrap(),
        0,
        "branch_pr must not open an approval card"
    );
    eq!(cnt!(o, "goals.todos"), 0);

    // 2. Second review of the same finding appends to the existing proposal (no second row).
    let magpie2 = Magpie::start(vec![
        reply(
            "refined",
            "pattern_refined",
            "Second batch confirms CSV check.",
            Some(json!({
                "title": "Verify CSV",
                "summary": "Check CSV headers and UTF-8 BOM.",
                "spans": [sp1, sp2],
                "refines": {"finding_id": fid, "base_version": 1},
                "proposal": {
                    "kind": "branch_pr",
                    "repo": "lina-system/lina",
                    "path": "library/skills/verify-csv/SKILL.md",
                    "public": true,
                    "title": "Propose verify-csv skill",
                    "body": "Evidence from batch 2."
                }
            })),
        ),
        // 3. Private-repo issue -> needs_card = false, no approval card.
        reply(
            "kept",
            "pattern_kept",
            "Internal issue.",
            Some(json!({
                "finding_key": "internal-check",
                "title": "Internal check",
                "summary": "Check internal manifest.",
                "spans": [sp1, sp2],
                "proposal": {
                    "kind": "public_issue",
                    "repo": "owner/private-lib",
                    "public": false,
                    "title": "Private proposal",
                    "body": "Private body."
                }
            })),
        ),
        // 4. Public-repo issue -> needs_card = true, opens 1 approval-floor card!
        reply(
            "kept",
            "pattern_kept",
            "Public issue.",
            Some(json!({
                "finding_key": "public-check",
                "title": "Public check",
                "summary": "Check public manifest.",
                "spans": [sp1, sp2],
                "proposal": {
                    "kind": "public_issue",
                    "repo": "lina-system/lina",
                    "public": true,
                    "title": "Public proposal",
                    "body": "Free text for public issue."
                }
            })),
        ),
    ]);
    let gw2 = lina_core::model::Magpie::new(&magpie2.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());

    for (idx, (ka, kb, sa, sb)) in [
        ("p2-a", "p2-b", "sub:p2:a", "sub:p2:b"),
        ("p3-a", "p3-b", "sub:p3:a", "sub:p3:b"),
        ("p4-a", "p4-b", "sub:p4:a", "sub:p4:b"),
    ]
    .into_iter()
    .enumerate()
    {
        t += COOLDOWN;
        add_ev_with_spans(&s, "alpha", ka, &conv1.to_string(), &key1, sa, "A", &[sp1]).await;
        assert!(
            add_ev_with_spans(&s, "alpha", kb, &conv2.to_string(), &key2, sb, "B", &[sp2]).await
        );
        let StepOutcome::Settled(rec) = learn::step_at(&s, &gw2, &agent, t).await.unwrap() else {
            panic!("expected settle {idx}");
        };
        assert!(matches!(
            rec.status,
            ReviewStatus::Kept | ReviewStatus::Refined
        ));
    }

    let (count, body): (i32, String) = {
        let row = o
            .query_one(
                "SELECT review_count, body FROM learning.proposals WHERE finding_id = $1",
                &[&fid],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    eq!(count, 2);
    assert!(body.contains("Evidence from batch 1."));
    assert!(body.contains("Evidence from batch 2."));
    eq!(
        cnt!(o, "learning.proposals WHERE finding_id = $1", fid),
        1,
        "second review must not create a second proposal"
    );

    eq!(cnt!(o, "learning.proposals"), 3);
    eq!(
        cnt!(o, "learning.proposals WHERE needs_card"),
        1,
        "only public-repo issue requires a card"
    );
    eq!(goals::open_proposal_cards(&s).await.unwrap(), 1);
    // Idempotent on second pass.
    eq!(goals::open_proposal_cards(&s).await.unwrap(), 0);
    eq!(cnt!(o, "goals.todos"), 1);
    let code: String = q1!(o, "SELECT approval->>'code' FROM goals.todos");
    eq!(code, "post_publish");
    eq!(
        cnt!(
            o,
            "learning.proposals WHERE needs_card AND approval_todo_id IS NOT NULL"
        ),
        1
    );
}

#[tokio::test]
async fn retiring_a_finding_takes_its_proposal_card_out_of_the_next_digest() {
    let db = db_init("learn_retired_card_digest", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let (turn, _, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "rc-1", "Source A", 0, 8).await;
    let (_, _, sp2, _) = seed_source_span(&o, &s, "alpha", conv2, "rc-2", "Source B", 0, 8).await;
    let passages = json!([
        {"id":"summary","field":"summary","text":"Check totals","by":"review","span_ids":[sp1, sp2]},
    ]);
    let finding: Uuid = sc! { &s, "alpha", |tx| {
        let review: Uuid = tx.query_one(
            "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
             VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'ok', true) RETURNING review_id",
            &[],
        ).await?.get(0);
        let finding: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('check-totals', $2, 'Check totals', $1, NULL)",
            &[&passages, &review],
        ).await?.get(0);
        tx.query_one(
            "SELECT proposal_id FROM learning.upsert_proposal($1, 'public_issue', 'lina-system/lina', NULL, true, 'Check totals', 'Body', $2, $3)",
            &[&finding, &review, &vec![sp1, sp2]],
        ).await?;
        Ok(finding)
    }};
    eq!(goals::open_proposal_cards(&s).await.unwrap(), 1);
    let digest = async |day: &str| {
        let at = chrono::DateTime::parse_from_rfc3339(&format!("{day}T09:00:00Z"))
            .unwrap()
            .to_utc();
        s.shared(async |tx| lina_core::outgoing::dispatch_due(tx, at, "UTC").await)
            .await
            .unwrap()
            .released
            .len()
    };
    eq!(digest("2099-01-01").await, 1);
    // It still waits, so the next digest names it again.
    eq!(digest("2099-01-02").await, 1);

    ex!(
        o,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, grade, content, content_sha256, turn_id)
         VALUES ('alpha:stop', 'agent', 'alpha', 'user', 'owner', 'owner', 'Stop using this check', 'stop', $1)",
        turn
    );
    assert!(sc! { &s, "alpha", |tx| findings::retire(tx, finding, "alpha:stop").await });
    eq!(digest("2099-01-03").await, 0);
    eq!(digest("2099-01-04").await, 0);
    let over: bool = q1!(
        o,
        "SELECT bool_and(resolved_at IS NOT NULL) FROM public.outgoing WHERE item_kind = 'todo'"
    );
    assert!(over);
}

#[tokio::test]
async fn custom_skill_offer_is_data_only_and_library_and_prefix_stay_unchanged() {
    let db = db_init("learn_skill_offer_unchanged", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let toolbox_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox");
    let lib_before = tree_digest(&toolbox_dir);
    let prompt_before: String = q1!(
        o,
        "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
        conv1
    );
    let briefing_before = sc! { &s, "alpha", |tx| {
        let timezone = lina_core::world::read::timezone(tx, &agent).await?;
        Ok(briefing::render(tx, &agent, timezone.as_deref()).await?.sections().join("\n"))
    }};

    let (_, _, sp1, key1) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv1,
        "sk-m1",
        "Owner prefers table",
        0,
        19,
    )
    .await;
    let (_, _, sp2, key2) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv2,
        "sk-m2",
        "Owner wants summary",
        0,
        19,
    )
    .await;

    let magpie = Magpie::start(vec![reply(
        "kept",
        "pattern_kept",
        "Fits only the person's preference.",
        Some(json!({
            "finding_key": "personal-table",
            "title": "Personal table format",
            "summary": "Show compact summary table.",
            "spans": [sp1, sp2],
            "custom_skill": {
                "name": "compact-table",
                "summary": "Optional personal skill to format answers as compact tables."
            }
        })),
    )]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_782_000_000);

    add_ev_with_spans(
        &s,
        "alpha",
        "sk-a",
        &conv1.to_string(),
        &key1,
        "sub:sk:a",
        "Table A",
        &[sp1],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "sk-b",
            &conv2.to_string(),
            &key2,
            "sub:sk:b",
            "Table B",
            &[sp2],
        )
        .await
    );
    let StepOutcome::Settled(rec) = learn::step_at(&s, &gateway, &agent, t0).await.unwrap() else {
        panic!("expected settle");
    };
    eq!(rec.status, ReviewStatus::Kept);
    eq!(
        cnt!(
            o,
            "learning.custom_skill_offers WHERE name = 'compact-table' AND state = 'offered'"
        ),
        1
    );

    let lib_after = tree_digest(&toolbox_dir);
    let prompt_after: String = q1!(
        o,
        "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
        conv1
    );
    let briefing_after = sc! { &s, "alpha", |tx| {
        let timezone = lina_core::world::read::timezone(tx, &agent).await?;
        Ok(briefing::render(tx, &agent, timezone.as_deref()).await?.sections().join("\n"))
    }};
    eq!(lib_before, lib_after, "toolbox/ must remain unchanged");
    eq!(
        prompt_before,
        prompt_after,
        "stable prompt prefix must remain unchanged"
    );
    eq!(
        briefing_before,
        briefing_after,
        "briefing prefix must remain unchanged"
    );
}

#[tokio::test]
async fn knowledge_refinement_applies_at_once_reverts_via_forge_and_protects_owner() {
    let db = db_init("learn_knowledge_forge", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&o, "alpha", "app").await;

    let root = tmp_dir("learn_brain_forge");
    let forge = repository(&root);
    let owner_md = b"---\ntype: concept\ntitle: Owner Note\n---\n\n## Timeline\n- 2026-01-01 | owner | | Owner wrote this.\n";
    forge
        .commit(
            BRAIN,
            Change::Write(&[("owner-note.md".to_owned(), owner_md.to_vec())]),
            &Author::core(),
            "Seed owner page",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    // Seed a database-only shared page with an owner-grade line.
    ex!(
        o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('shared-kb', '*', 'concept', 'Shared KB', 'Initial summary.')"
    );
    let owner_line_id: i64 = q1!(
        o,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, in_file)
         VALUES ('*', 'shared-kb', '2026-01-01', 'owner', 'Owner rule fact.', false) RETURNING line_id"
    );

    let (_, _, sp1, key1) =
        seed_source_span(&o, &s, "alpha", conv, "k-m1", "Fact corroborated A", 0, 19).await;
    let (_, _, sp2, key2) =
        seed_source_span(&o, &s, "alpha", conv, "k-m2", "Fact corroborated B", 0, 19).await;

    let magpie = Magpie::start(vec![
        // 1. Refuse owner-authored Brain file.
        reply(
            "kept",
            "pattern_kept",
            "Try owner file.",
            Some(json!({
                "finding_key": "try-owner-file",
                "title": "Try owner file",
                "summary": "Attempt overwrite.",
                "spans": [sp1, sp2],
                "knowledge": {"page_slug": "owner-note", "at": "2026-02-01", "text": "Bad overwrite"}
            })),
        ),
        // 2. Refuse owner-grade line.
        reply(
            "kept",
            "pattern_kept",
            "Try owner line.",
            Some(json!({
                "finding_key": "try-owner-line",
                "title": "Try owner line",
                "summary": "Attempt owner line overwrite.",
                "spans": [sp1, sp2],
                "knowledge": {"page_slug": "shared-kb", "at": "2026-02-01", "text": "Bad replace", "replaces": owner_line_id}
            })),
        ),
        // 3. Apply directly to shared database-only Brain page (no draft/accept step!).
        reply(
            "kept",
            "pattern_kept",
            "Corroborated knowledge.",
            Some(json!({
                "finding_key": "apply-shared-kb",
                "title": "Apply shared KB",
                "summary": "Corroborated settlement rule.",
                "spans": [sp1, sp2],
                "knowledge": {"page_slug": "shared-kb", "at": "2026-02-01", "text": "Settlement takes T+2 days.", "compiled": "Settlement takes T+2 days."}
            })),
        ),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let agent = AgentId::new("alpha");
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_783_000_000);

    let outcomes: Vec<String> = {
        let mut res = Vec::new();
        for i in 0..3 {
            let conv_b = open_conv(&o, "alpha", "goal").await;
            add_ev_with_spans(
                &s,
                "alpha",
                &format!("k-a-{i}"),
                &conv.to_string(),
                &key1,
                &format!("sub:ka:{i}"),
                "A",
                &[sp1],
            )
            .await;
            assert!(
                add_ev_with_spans(
                    &s,
                    "alpha",
                    &format!("k-b-{i}"),
                    &conv_b.to_string(),
                    &key2,
                    &format!("sub:kb:{i}"),
                    "B",
                    &[sp2],
                )
                .await
            );
            let StepOutcome::Settled(rec) = learn::step_at(&s, &gateway, &agent, t).await.unwrap()
            else {
                panic!("expected settle {i}");
            };
            res.push(
                rec.finding.unwrap()["knowledge_outcome"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            t += COOLDOWN;
        }
        res
    };
    eq!(outcomes, ["owner_file", "owner_line", "applied"]);
    eq!(
        cnt!(
            o,
            "memory.line_events WHERE line_id = $1 AND kind = 'refused' AND reason = 'owner_line'",
            owner_line_id
        ),
        1
    );
    eq!(
        cnt!(
            o,
            "memory.lines WHERE line_id = $1 AND state = 'current'",
            owner_line_id
        ),
        1
    );

    // Next sync publishes Refinements/<page_id>.md to the Brain Forge repo with no accept step.
    let head_before_pub = forge.head(BRAIN).await.unwrap().unwrap();
    pages::sync(&s, &forge).await.unwrap();
    let head_after_pub = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(head_before_pub, head_after_pub);
    let page_id: i64 = q1!(
        o,
        "SELECT page_id FROM memory.pages WHERE slug = 'shared-kb'"
    );
    let ref_path = format!("Refinements/{page_id}.md");
    let published = String::from_utf8(forge.read(BRAIN, None, &ref_path).await.unwrap()).unwrap();
    assert!(published.contains("Settlement takes T+2 days."));

    // Reverting the Forge commit restores prior Brain state and removes the line from search.
    forge
        .commit(
            BRAIN,
            Change::Remove(&[(ref_path.clone(), published.into_bytes())]),
            &Author::core(),
            "Revert learned knowledge",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    eq!(
        cnt!(
            o,
            "memory.lines WHERE text = 'Settlement takes T+2 days.' AND state = 'current'"
        ),
        0
    );
    let search_hits: i64 = sc! { &s, "alpha", |tx| {
        Ok(tx.query("SELECT ref FROM memory.search(ARRAY['Settlement'], NULL, NULL, 10)", &[]).await?.len() as i64)
    }};
    eq!(search_hits, 0);
}

/// A review answer that states what the person excluded leaves no finding, line, proposal or reason (lina#2323).
#[tokio::test]
async fn a_review_that_states_an_excluded_detail_keeps_nothing_of_it() {
    let db = db_init("learn_excluded", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&o, "alpha", "app").await;
    batch!(
        o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('shared-kb', '*', 'concept', 'Shared KB', '');
         INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')"
    );
    let (_, _, sp1, key1) = seed_source_span(&o, &s, "alpha", conv, "x-m1", "Note A", 0, 6).await;
    let (_, _, sp2, key2) = seed_source_span(&o, &s, "alpha", conv, "x-m2", "Note B", 0, 6).await;
    let finding = |summary: &str, line: &str| {
        json!({
            "title": "Studio directions",
            "summary": summary,
            "spans": [sp1, sp2],
            "knowledge": {"page_slug": "shared-kb", "at": "2026-02-01", "text": line}
        })
    };
    let states = "The studio room number is QZ4471.";
    let magpie = Magpie::start(vec![
        reply(
            "kept",
            "pattern_kept",
            "Both notes agree.",
            Some(finding("The lift is slow.", states)),
        ),
        reply("deferred", "no_reusable_pattern", states, None),
        reply(
            "kept",
            "pattern_kept",
            "Both notes agree.",
            Some(finding("The lift is slow.", "The lift is slow.")),
        ),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let agent = AgentId::new("alpha");
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_783_000_000);
    let mut reasons = Vec::new();
    for i in 0..3 {
        let other = open_conv(&o, "alpha", "goal").await;
        for (session, key, span) in [(conv, &key1, sp1), (other, &key2, sp2)] {
            let event = format!("x-{i}-{span}");
            let session = session.to_string();
            add_ev_with_spans(&s, "alpha", &event, &session, key, &event, "Note", &[span]).await;
        }
        let StepOutcome::Settled(rec) = learn::step_at(&s, &gateway, &agent, t).await.unwrap()
        else {
            panic!("expected settle {i}");
        };
        reasons.push(rec.reason_code);
        eq!(
            crate::exclusions::holders(&o, "QZ4471").await,
            Vec::<String>::new()
        );
        t += COOLDOWN;
    }
    eq!(
        reasons,
        ["excluded_detail", "excluded_detail", "pattern_kept"]
    );
    eq!(cnt!(o, "memory.lines WHERE text = 'The lift is slow.'"), 1);
}

#[tokio::test]
async fn a_review_writes_no_line_from_a_result_whose_line_a_restore_replayed_as_forgotten() {
    let db = db_init("learn_replayed", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&o, "alpha", "app").await;
    ex!(
        o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('acme-kb', '*', 'concept', 'Acme KB', '')"
    );
    let mut results = Vec::new();
    for (uid, body) in [
        ("r-1", "Acme ships 42."),
        ("r-2", "42 left Acme."),
        ("r-3", "Birch has a mill."),
        ("r-4", "A mill is Birch's."),
    ] {
        let (_, source, span, key) = seed_source_span(&o, &s, "alpha", conv, uid, body, 0, 5).await;
        results.push((source, span, key));
    }
    // As a restore leaves it: the forget of a line drawn from the first result has no order.
    ex!(
        o,
        "INSERT INTO memory.forgotten (kind, target_key, agent_id, person_ref, source_keys)
         SELECT 'line', 'line:0', '*', 'person:owner', ARRAY[i.key] FROM memory.extraction_input('source', $1) AS i",
        results[0].0
    );

    let finding = |key: &str, text: &str, of: &[(i64, i64, String)]| {
        let spans: Vec<i64> = of.iter().map(|(_, span, _)| *span).collect();
        let finding = json!({
            "finding_key": key,
            "title": key,
            "summary": "Seen twice.",
            "spans": spans,
            "knowledge": {"page_slug": "acme-kb", "at": "2026-02-01", "text": text}
        });
        reply("kept", "pattern_kept", "Seen twice.", Some(finding))
    };
    let (acme, birch) = (
        "Every delivery by Acme is 42 units.",
        "Birch runs one mill.",
    );
    let magpie = Magpie::start(vec![
        finding("acme-units", acme, &results[..2]),
        finding("birch-mill", birch, &results[2..]),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let agent = AgentId::new("alpha");
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_783_000_000);
    let mut outcomes = Vec::new();
    for (n, pair) in results.chunks(2).enumerate() {
        for (m, (_, span, key)) in pair.iter().enumerate() {
            let session = open_conv(&o, "alpha", "goal").await.to_string();
            let (event, subject) = (format!("e-{n}-{m}"), format!("sub:{n}:{m}"));
            add_ev_with_spans(
                &s,
                "alpha",
                &event,
                &session,
                key,
                &subject,
                "Seen",
                &[*span],
            )
            .await;
        }
        let StepOutcome::Settled(rec) = learn::step_at(&s, &gateway, &agent, t).await.unwrap()
        else {
            panic!("expected settle {n}");
        };
        eq!(rec.status, ReviewStatus::Kept);
        let finding = rec.finding.unwrap();
        outcomes.push(finding["knowledge_outcome"].as_str().unwrap().to_owned());
        t += COOLDOWN;
    }
    eq!(
        outcomes,
        ["missing_span", "applied"],
        "a review learns a forgotten line again"
    );
    let texts: Vec<String> = rows!(o, "SELECT text FROM memory.lines");
    eq!(texts, [birch]);
}

#[tokio::test]
async fn owner_edit_conflicts_on_overlapping_revert_and_survives_unrelated_revert() {
    let db = db_init("learn_revert_conflicts", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let (_, _, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "rv-1", "Source one body", 0, 15).await;
    let (_, _, sp2, _) =
        seed_source_span(&o, &s, "alpha", conv2, "rv-2", "Source two body", 0, 15).await;

    let p_v1 = json!([
        {"id":"summary","field":"summary","text":"Check invoice","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"Original step 1","by":"review","span_ids":[sp1, sp2]},
        {"id":"limit:1","field":"limit","text":"Original limit","by":"review","span_ids":[sp1, sp2]},
    ]);
    let saved = sc! { &s, "alpha", |tx| {
        Ok(tx.query_one(
            "SELECT finding_id, version FROM memory.save_finding('inv-rule', NULL, 'Invoice rule', $1, NULL)",
            &[&p_v1],
        ).await?)
    }};
    let fid: Uuid = saved.get(0);

    // v2 modifies step:1 and adds limit:2.
    let p_v2 = json!([
        {"id":"summary","field":"summary","text":"Check invoice","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"Refined step 1","by":"review","span_ids":[sp1, sp2]},
        {"id":"limit:1","field":"limit","text":"Original limit","by":"review","span_ids":[sp1, sp2]},
        {"id":"limit:2","field":"limit","text":"Extra review limit","by":"review","span_ids":[sp1, sp2]},
    ]);
    let v2_row = sc! { &s, "alpha", |tx| {
        Ok(tx.query_one(
            "SELECT outcome, version FROM memory.save_finding('inv-rule', NULL, 'Invoice rule', $1, 1)",
            &[&p_v2],
        ).await?)
    }};
    eq!(v2_row.get::<_, String>(0), "refined");
    eq!(v2_row.get::<_, i32>(1), 2);

    // Owner edits step:1 -> v3.
    let edited = sc! { &s, "alpha", |tx| {
        findings::edit_passage(tx, fid, 2, "step:1", "step", "Owner step 1 override").await
    }};
    eq!(edited, EditOutcome::Edited { version: 3 });

    // Reverting v2's step:1 conflicts with the owner edit; owner edit survives.
    let conflict = sc! { &s, "alpha", |tx| {
        findings::revert_passage(tx, fid, 2, "step:1").await
    }};
    eq!(
        conflict,
        RevertOutcome::Conflict {
            version: 3,
            passage: "step:1".to_owned(),
        }
    );
    let v3 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 3).await }.unwrap();
    eq!(v3.steps, vec!["Owner step 1 override"]);

    // Reverting v2's separate unchanged limit:2 succeeds and preserves owner's step:1 edit.
    let reverted = sc! { &s, "alpha", |tx| {
        findings::revert_passage(tx, fid, 2, "limit:2").await
    }};
    eq!(reverted, RevertOutcome::Reverted { version: 4 });
    let v4 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 4).await }.unwrap();
    eq!(v4.steps, vec!["Owner step 1 override"]);
    eq!(v4.limits, vec!["Original limit"]);
}

#[tokio::test]
async fn withdraw_source_scrubs_diff_previous_summary_and_restore() {
    let db = db_init("learn_withdraw_diff", &["alpha", "beta"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let body1 = "SECRET-PASSAGE-S1 must disappear";
    let body2 = "CLEAN-PASSAGE-S2 stays safe";
    let (turn1, src1, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "wd-1", body1, 0, body1.len() as i32).await;
    let (_, _, sp2, _) =
        seed_source_span(&o, &s, "alpha", conv2, "wd-2", body2, 0, body2.len() as i32).await;

    let p_v1 = json!([
        {"id":"summary","field":"summary","text":"Summary citing SECRET-PASSAGE-S1","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"Use SECRET-PASSAGE-S1","by":"review","span_ids":[sp1]},
        {"id":"step:2","field":"step","text":"Use CLEAN-PASSAGE-S2","by":"review","span_ids":[sp2]},
    ]);
    let p_v2 = json!([
        {"id":"summary","field":"summary","text":"Updated summary with CLEAN-PASSAGE-S2","by":"review","span_ids":[sp2]},
        {"id":"step:1","field":"step","text":"Use SECRET-PASSAGE-S1 again","by":"review","span_ids":[sp1]},
        {"id":"step:2","field":"step","text":"Use CLEAN-PASSAGE-S2","by":"review","span_ids":[sp2]},
    ]);
    let fid: Uuid = sc! { &s, "alpha", |tx| {
        let fid: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('wd-rule', NULL, 'Rule SECRET-PASSAGE-S1', $1, NULL)",
            &[&p_v1],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM memory.save_finding('wd-rule', NULL, 'Rule SECRET-PASSAGE-S1', $1, 1)",
            &[&p_v2],
        ).await?;
        let rev_id: Uuid = tx.query_one(
            "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
             VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'ok', true) RETURNING review_id",
            &[],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM learning.upsert_proposal($1, 'branch_pr', 'org/repo', 'library/skills/wd/SKILL.md', false, 'SECRET-PASSAGE-S1', 'Details SECRET-PASSAGE-S1', $2, $3)",
            &[&fid, &rev_id, &vec![sp1, sp2]],
        ).await?;
        tx.execute(
            "SELECT learning.offer_custom_skill($1, 2, $2, 'wd-SECRET-PASSAGE-S1', 'Offer SECRET-PASSAGE-S1')",
            &[&fid, &rev_id],
        ).await?;
        Ok(fid)
    }};

    // Cross-agent beta cannot read or diff alpha's finding.
    assert!(sc! { &s, "beta", |tx| findings::diff_versions(tx, fid, 1, 2).await }.is_none());

    // Owner explicitly asks to forget source 1.
    let (_, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:wd-order",
        Some("person:owner"),
        &format!("Forget source:{src1}."),
    )
    .await;
    let order_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:wd-order'"
    );
    let _ = turn1;
    forget::run(
        &s,
        None,
        &AgentId::new("alpha"),
        order_turn,
        &[TargetRef::Source(src1)],
        Scope::Item,
    )
    .await
    .unwrap();

    // Diff between v1 and v2 contains zero trace of SECRET-PASSAGE-S1 on either side.
    let diff = sc! { &s, "alpha", |tx| findings::diff_versions(tx, fid, 1, 2).await }.unwrap();
    let diff_text = diff.to_string();
    assert!(
        !diff_text.contains("SECRET-PASSAGE-S1"),
        "diff leaked withdrawn passage: {diff_text}"
    );
    assert!(diff_text.contains("CLEAN-PASSAGE-S2"));

    // previous_summary on v2 is scrubbed too.
    let v2 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 2).await }.unwrap();
    assert!(
        !v2.previous_summary
            .as_deref()
            .unwrap_or("")
            .contains("SECRET-PASSAGE-S1")
    );

    // Restoring v1 creates v3 without the withdrawn passage.
    let restored = sc! { &s, "alpha", |tx| findings::restore_version(tx, fid, 1).await };
    eq!(restored, RestoreOutcome::Restored { version: 3 });
    let v3 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 3).await }.unwrap();
    assert!(!v3.summary.contains("SECRET-PASSAGE-S1"));
    assert!(!v3.steps.iter().any(|s| s.contains("SECRET-PASSAGE-S1")));
    assert!(v3.steps.iter().any(|s| s.contains("CLEAN-PASSAGE-S2")));

    // Finding, proposal, and skill offer are withdrawn and cleared.
    let f_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid
    );
    eq!(f_status, "withdrawn");
    let (p_state, p_title, p_body): (String, String, String) = {
        let row = o
            .query_one(
                "SELECT state, title, body FROM learning.proposals WHERE finding_id = $1",
                &[&fid],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    eq!(p_state, "withdrawn");
    eq!(p_title, "");
    eq!(p_body, "");
    let (o_state, o_name, o_sum): (String, String, String) = {
        let row = o
            .query_one(
                "SELECT state, name, summary FROM learning.custom_skill_offers WHERE finding_id = $1",
                &[&fid],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    eq!(o_state, "withdrawn");
    eq!(o_name, "");
    eq!(o_sum, "");
}

#[tokio::test]
async fn notebook_evidence_trace_to_search_receipt_and_erasure() {
    let db = db_init("learn_notebook_trace", &["alpha", "beta"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let beta_conv = open_conv(&o, "beta", "app").await;

    let body1 = "Alpha check line\nMissing dates: 1\n";
    let body2 = "Beta check line\nMissing dates: 2\n";
    let (turn1, src1, sp1, key1) =
        seed_source_span(&o, &s, "alpha", conv1, "nb-m1", body1, 17, 33).await;
    let (turn2, src2, sp2, key2) =
        seed_source_span(&o, &s, "alpha", conv2, "nb-m2", body2, 16, 32).await;
    let (beta_turn, _, beta_sp, _) =
        seed_source_span(&o, &s, "beta", beta_conv, "nb-bm1", body1, 17, 33).await;

    // Seed kept matching entries for session 1 and session 2, plus excluded entries:
    // dropped, unmatched, reopened (open), and beta (inaccessible).
    let (kept1, kept2, dropped_id, unmatched_id, reopened_id, beta_id) = {
        let insert_nb = async |who: &str,
                               idea: &str,
                               expected: &str,
                               verdict: &str,
                               turn: Uuid,
                               sp: i64|
               -> Uuid {
            let id: Uuid = q1!(
                o,
                "INSERT INTO memory.notebook (agent_id, idea, expected, opened_at, verdict)
                 VALUES ($1, $2, $3, now() - interval '1 hour', 'open') RETURNING id",
                who,
                idea,
                expected
            );
            ex!(
                o,
                "INSERT INTO memory.notebook_tries (entry_id, agent_id, turn_id, observed_at, method, span_id)
                 VALUES ($1, $2, $3, now(), 'grep', $4)",
                id,
                who,
                turn,
                sp
            );
            if verdict != "open" {
                ex!(
                    o,
                    "UPDATE memory.notebook SET verdict = $2 WHERE id = $1",
                    id,
                    verdict
                );
            }
            id
        };
        (
            insert_nb(
                "alpha",
                "kept-idea-1",
                "Missing dates: 1",
                "kept",
                turn1,
                sp1,
            )
            .await,
            insert_nb(
                "alpha",
                "kept-idea-2",
                "Missing dates: 2",
                "kept",
                turn2,
                sp2,
            )
            .await,
            insert_nb(
                "alpha",
                "dropped-idea",
                "Missing dates: 1",
                "dropped",
                turn1,
                sp1,
            )
            .await,
            insert_nb(
                "alpha",
                "unmatched-idea",
                "Missing dates: 99",
                "open",
                turn1,
                sp1,
            )
            .await,
            insert_nb(
                "alpha",
                "reopened-idea",
                "Missing dates: 1",
                "open",
                turn1,
                sp1,
            )
            .await,
            insert_nb(
                "beta",
                "beta-secret-idea",
                "Missing dates: 1",
                "kept",
                beta_turn,
                beta_sp,
            )
            .await,
        )
    };

    // Duplicated source across two sessions must not queue.
    let dup_conv = open_conv(&o, "alpha", "goal").await;
    add_ev_with_spans(
        &s,
        "alpha",
        "dup-1",
        &conv1.to_string(),
        &key1,
        "sub:dup1",
        "Dup 1",
        &[sp1],
    )
    .await;
    assert!(
        !add_ev_with_spans(
            &s,
            "alpha",
            "dup-2",
            &dup_conv.to_string(),
            &key1,
            "sub:dup2",
            "Dup 2",
            &[sp1],
        )
        .await
    );
    eq!(cnt!(o, "learning.review_queue"), 0);

    // Independent second source queues the review.
    ex!(
        o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('dates-kb', '*', 'concept', 'Dates KB', '')"
    );
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "indep-2",
            &conv2.to_string(),
            &key2,
            "sub:indep2",
            "Indep 2",
            &[sp2],
        )
        .await
    );

    let magpie = Magpie::start(vec![reply(
        "kept",
        "pattern_kept",
        "Both sessions caught missing dates.",
        Some(json!({
            "finding_key": "missing-dates-check",
            "title": "Check missing dates",
            "summary": "Verify date columns are populated before reporting.",
            "spans": [sp1, sp2],
            "notebook_ids": [kept1, kept2],
            "knowledge": {
                "page_slug": "dates-kb",
                "at": "2026-02-01",
                "text": "MissingDatesMarker check applies before reports."
            }
        })),
    )]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_784_000_000);

    let StepOutcome::Settled(rec) = learn::step_at(&s, &gateway, &agent, t0).await.unwrap() else {
        panic!("expected settle");
    };
    eq!(rec.status, ReviewStatus::Kept);
    let prompt = user_prompt(&magpie.requests()[0].body);
    assert!(prompt.contains(&kept1.to_string()));
    assert!(prompt.contains(&kept2.to_string()));
    assert!(prompt.contains(&format!("source_id={src1}")));
    assert!(prompt.contains(&format!("source_id={src2}")));
    assert!(prompt.contains(&format!("span={sp1}")));
    assert!(prompt.contains(&format!("span={sp2}")));
    assert!(!prompt.contains(&dropped_id.to_string()));
    assert!(!prompt.contains(&unmatched_id.to_string()));
    assert!(!prompt.contains(&reopened_id.to_string()));
    assert!(!prompt.contains(&beta_id.to_string()));
    assert!(!prompt.contains("beta-secret-idea"));

    // Later permitted search finds the refined line; record read receipt and confirm received_spans.
    let line_id: i64 = rec.finding.as_ref().unwrap()["knowledge_line_id"]
        .as_i64()
        .unwrap();
    let hits: Vec<String> = sc! { &s, "alpha", |tx| {
        Ok(tx.query("SELECT ref FROM memory.search(ARRAY['MissingDatesMarker'], NULL, NULL, 10)", &[])
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }};
    assert!(hits.contains(&format!("line:{line_id}")));
    let answer_turn = Uuid::new_v4();
    ex!(
        o,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        answer_turn,
        conv1
    );
    sc! { &s, "alpha", |tx| {
        reads::record_lines(tx, reads::Target::Turn(answer_turn), "search", &[line_id]).await
    }};
    let received_before = sc! { &s, "alpha", |tx| reads::received_spans(tx, answer_turn).await };
    eq!(received_before.len(), 2);

    // Erase source 1 between review and reuse -> old citation cannot restore withdrawn evidence.
    let fid: Uuid = q1!(
        o,
        "SELECT finding_id FROM memory.findings WHERE finding_key = 'missing-dates-check'"
    );
    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:nb-erase",
        Some("person:owner"),
        &format!("Forget source:{src1}."),
    )
    .await;
    let erase_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:nb-erase'"
    );
    forget::run(
        &s,
        None,
        &agent,
        erase_turn,
        &[TargetRef::Source(src1)],
        Scope::Item,
    )
    .await
    .unwrap();

    let hits_after: Vec<String> = sc! { &s, "alpha", |tx| {
        Ok(tx.query("SELECT ref FROM memory.search(ARRAY['MissingDatesMarker'], NULL, NULL, 10)", &[])
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }};
    assert!(hits_after.is_empty());
    let received_after = sc! { &s, "alpha", |tx| reads::received_spans(tx, answer_turn).await };
    assert!(received_after.is_empty());
    let fv = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 1).await }.unwrap();
    assert!(!fv.summary.contains("Verify date columns"));
}

#[tokio::test]
async fn knowledge_replacement_invalidates_compiled_and_reconciles_contested_partner() {
    let db = db_init("learn_knowledge_replace", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let root = tmp_dir("learn_replace_forge");
    let forge = repository(&root);
    let (_, _, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "rep-1", "Corroboration A", 0, 15).await;
    let (_, _, sp2, _) =
        seed_source_span(&o, &s, "alpha", conv2, "rep-2", "Corroboration B", 0, 15).await;

    // Case A: replacing a line without knowledge.compiled invalidates stale compiled_truth.
    ex!(
        o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('stale-kb', '*', 'concept', 'Stale KB', 'LegacySummaryToken settlement takes T+5 days.')"
    );
    let old_line: i64 = q1!(
        o,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, in_file)
         VALUES ('*', 'stale-kb', '2026-01-01', 'agent', 'LegacyLineToken settlement takes T+5 days.', false)
         RETURNING line_id"
    );
    let res_a: String = sc! { &s, "alpha", |tx| {
        Ok(tx.query_one(
            "SELECT outcome FROM memory.apply_learned_knowledge('stale-kb', '2026-02-01'::date, 'CorrectedLineToken settlement takes T+2 days.', $1, $2, NULL)",
            &[&vec![sp1, sp2], &old_line],
        ).await?.get(0))
    }};
    eq!(res_a, "applied");
    let compiled_after: String = q1!(
        o,
        "SELECT compiled_truth FROM memory.pages WHERE slug = 'stale-kb'"
    );
    eq!(
        compiled_after,
        "",
        "replacing a fact without compiled must invalidate stale compiled_truth"
    );
    let stale_hits: i64 = sc! { &s, "alpha", |tx| {
        Ok(tx.query("SELECT ref FROM memory.search(ARRAY['LegacySummaryToken'], NULL, NULL, 10)", &[]).await?.len() as i64)
    }};
    eq!(stale_hits, 0);
    let fresh_hits: i64 = sc! { &s, "alpha", |tx| {
        Ok(tx.query("SELECT ref FROM memory.search(ARRAY['CorrectedLineToken'], NULL, NULL, 10)", &[]).await?.len() as i64)
    }};
    eq!(fresh_hits, 1);

    // Case B: replacing one side of a contested pair reconciles the surviving partner to current
    // so Refinements/<page_id>.md publishes it cleanly.
    ex!(
        o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('contest-kb', '*', 'concept', 'Contest KB', '')"
    );
    let side_a: i64 = q1!(
        o,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, in_file, state, subject_key)
         VALUES ('*', 'contest-kb', '2026-01-10', 'agent', 'ContestedSideA value is 10.', false, 'current', 'rate')
         RETURNING line_id"
    );
    let side_b: i64 = q1!(
        o,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, in_file, state, subject_key)
         VALUES ('*', 'contest-kb', '2026-01-10', 'agent', 'ContestedSideB value is 20.', false, 'current', 'rate')
         RETURNING line_id"
    );
    ex!(
        o,
        "UPDATE memory.lines
         SET state = 'contested',
             contested_with = CASE WHEN line_id = $1 THEN $2 ELSE $1 END
         WHERE line_id IN ($1, $2)",
        side_a,
        side_b
    );
    // Attach a live source to side_b so history::publish accepts it as a current line.
    ex!(
        o,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id, seen, span_id)
         SELECT $1, s.message_id, '*', '2026-01-10'::date, sp.span_id
         FROM memory.spans sp JOIN memory.sources s USING (source_id) WHERE sp.span_id = $2",
        side_b,
        sp2
    );

    let (res_b, new_c): (String, i64) = sc! { &s, "alpha", |tx| {
        let row = tx.query_one(
            "SELECT outcome, line_id FROM memory.apply_learned_knowledge('contest-kb', '2026-02-01'::date, 'ResolvedSideC value is 30.', $1, $2, NULL)",
            &[&vec![sp1, sp2], &side_a],
        ).await?;
        Ok((row.get(0), row.get(1)))
    }};
    eq!(res_b, "applied");

    let (a_state, a_rep, a_cw): (String, Option<i64>, Option<i64>) = {
        let r = o
            .query_one(
                "SELECT state, replaced_by, contested_with FROM memory.lines WHERE line_id = $1",
                &[&side_a],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2))
    };
    eq!(a_state, "replaced");
    eq!(a_rep, Some(new_c));
    eq!(a_cw, None);

    let (b_state, b_cw): (String, Option<i64>) = {
        let r = o
            .query_one(
                "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
                &[&side_b],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1))
    };
    eq!(b_state, "current");
    eq!(b_cw, None);

    pages::sync(&s, &forge).await.unwrap();
    let page_id: i64 = q1!(
        o,
        "SELECT page_id FROM memory.pages WHERE slug = 'contest-kb'"
    );
    let published = String::from_utf8(
        forge
            .read(BRAIN, None, &format!("Refinements/{page_id}.md"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        published.contains("ContestedSideB value is 20."),
        "surviving reconciled partner must be published: {published}"
    );
    assert!(published.contains("ResolvedSideC value is 30."));
}

#[tokio::test]
async fn three_source_finding_withdraws_when_all_passages_are_scrubbed_and_keeps_unrelated_siblings()
 {
    let db = db_init("learn_three_source_wd", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;

    let (_, src1, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "ts-1", "Source one secret", 0, 17).await;
    let (_, _, sp2, _) =
        seed_source_span(&o, &s, "alpha", conv2, "ts-2", "Source two clean", 0, 16).await;
    let (_, _, sp3, _) =
        seed_source_span(&o, &s, "alpha", conv3, "ts-3", "Source three clean", 0, 18).await;

    // Finding A: default-style passages all cite [sp1, sp2, sp3].
    // Finding B: step:1 cites [sp1, sp2] while summary and step:2 cite [sp2, sp3] only.
    let all_three = json!([
        {"id":"summary","field":"summary","text":"All three summary","by":"review","span_ids":[sp1, sp2, sp3]},
        {"id":"step:1","field":"step","text":"All three step","by":"review","span_ids":[sp1, sp2, sp3]},
    ]);
    let partial = json!([
        {"id":"summary","field":"summary","text":"Partial surviving summary","by":"review","span_ids":[sp2, sp3]},
        {"id":"step:1","field":"step","text":"Dropped step using source one","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:2","field":"step","text":"Surviving step using two and three","by":"review","span_ids":[sp2, sp3]},
    ]);
    let clean = json!([
        {"id":"summary","field":"summary","text":"Clean two-source summary","by":"review","span_ids":[sp2, sp3]},
    ]);
    let (fid_all, fid_partial, fid_clean): (Uuid, Uuid, Uuid) = sc! { &s, "alpha", |tx| {
        let rev_id: Uuid = tx.query_one(
            "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
             VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'ok', true) RETURNING review_id",
            &[],
        ).await?.get(0);
        let fid_all: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('three-all', $2, 'Three all', $1, NULL)",
            &[&all_three, &rev_id],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM learning.upsert_proposal($1, 'public_issue', 'lina-system/lina', NULL, true, 'All public proposal', 'Source one secret in body', $2, $3)",
            &[&fid_all, &rev_id, &vec![sp1, sp2, sp3]],
        ).await?;
        let fid_partial: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('three-partial', $2, 'Three partial', $1, NULL)",
            &[&partial, &rev_id],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM learning.upsert_proposal($1, 'public_issue', 'lina-system/lina', NULL, true, 'Partial proposal title', 'Dropped step using source one', $2, $3)",
            &[&fid_partial, &rev_id, &vec![sp1, sp2, sp3]],
        ).await?;
        tx.execute(
            "SELECT learning.offer_custom_skill($1, 1, $2, 'partial-source-one-secret', 'Offer citing Dropped step using source one')",
            &[&fid_partial, &rev_id],
        ).await?;
        let fid_clean: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('two-clean', $2, 'Two clean', $1, NULL)",
            &[&clean, &rev_id],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM learning.upsert_proposal($1, 'branch_pr', 'org/repo', 'library/skills/clean/SKILL.md', false, 'Clean proposal', 'Clean body', $2, $3)",
            &[&fid_clean, &rev_id, &vec![sp2, sp3]],
        ).await?;
        tx.execute(
            "SELECT learning.offer_custom_skill($1, 1, $2, 'clean-skill', 'Clean offer')",
            &[&fid_clean, &rev_id],
        ).await?;
        Ok((fid_all, fid_partial, fid_clean))
    }};

    // Open approval-floor cards for both public-issue proposals before withdrawal.
    eq!(goals::open_proposal_cards(&s).await.unwrap(), 2);
    let todo_all: Uuid = q1!(
        o,
        "SELECT approval_todo_id FROM learning.proposals WHERE finding_id = $1",
        fid_all
    );
    let todo_partial: Uuid = q1!(
        o,
        "SELECT approval_todo_id FROM learning.proposals WHERE finding_id = $1",
        fid_partial
    );

    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:ts-order",
        Some("person:owner"),
        &format!("Forget source:{src1}."),
    )
    .await;
    let order_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:ts-order'"
    );
    forget::run(
        &s,
        None,
        &AgentId::new("alpha"),
        order_turn,
        &[TargetRef::Source(src1)],
        Scope::Item,
    )
    .await
    .unwrap();

    // Finding A lost every passage, so stale provenance links are removed, finding/proposal withdraw,
    // and its linked approval card is cancelled and scrubbed.
    let all_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_all
    );
    eq!(all_status, "withdrawn");
    eq!(
        cnt!(
            o,
            "memory.finding_version_spans WHERE finding_id = $1",
            fid_all
        ),
        0
    );
    let (pa_state, pa_title, pa_body, pa_spans): (String, String, String, Vec<i64>) = {
        let r = o
            .query_one(
                "SELECT state, title, body, evidence_span_ids FROM learning.proposals WHERE finding_id = $1",
                &[&fid_all],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq!(pa_state, "withdrawn");
    eq!(pa_title, "");
    eq!(pa_body, "");
    assert!(pa_spans.is_empty());

    // Finding B drops only step:1; summary and step:2 (sharing sp2 with step:1) stay active,
    // while its proposal, custom-skill offer, and approval card citing sp1 are withdrawn and scrubbed.
    let part_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_partial
    );
    eq!(part_status, "active");
    let pv = sc! { &s, "alpha", |tx| findings::read_version(tx, fid_partial, 1).await }.unwrap();
    eq!(pv.summary, "Partial surviving summary");
    eq!(pv.steps, vec!["Surviving step using two and three"]);
    let (pp_state, pp_title, pp_body, pp_spans): (String, String, String, Vec<i64>) = {
        let r = o
            .query_one(
                "SELECT state, title, body, evidence_span_ids FROM learning.proposals WHERE finding_id = $1",
                &[&fid_partial],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq!(pp_state, "withdrawn");
    eq!(pp_title, "");
    eq!(pp_body, "");
    assert!(pp_spans.is_empty());
    let (po_state, po_name, po_sum, po_spans): (String, String, String, Vec<i64>) = {
        let r = o
            .query_one(
                "SELECT state, name, summary, evidence_span_ids FROM learning.custom_skill_offers WHERE finding_id = $1",
                &[&fid_partial],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq!(po_state, "withdrawn");
    eq!(po_name, "");
    eq!(po_sum, "");
    assert!(po_spans.is_empty());

    // Both linked approval cards are retracted and scrubbed of copied proposal text.
    for (tid, secret) in [
        (todo_all, "Source one secret"),
        (todo_partial, "Dropped step using source one"),
    ] {
        let (st, ended_by, ans, mat, approval): (String, String, String, String, Value) = {
            let r = o
                .query_one(
                    "SELECT state, ended_by, answer, material, approval FROM goals.todos WHERE todo_id = $1",
                    &[&tid],
                )
                .await
                .unwrap();
            (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
        };
        eq!(st, "done");
        eq!(ended_by, "core");
        eq!(ans, "withdrawn");
        eq!(mat, "");
        eq!(approval["data"]["draft"], json!({}));
        eq!(approval["data"]["digest"], json!(""));
        assert!(!approval.to_string().contains(secret));
    }

    // Unrelated finding C citing only sp2 and sp3 keeps its open proposal and offer intact.
    let (pc_state, pc_spans): (String, Vec<i64>) = {
        let r = o
            .query_one(
                "SELECT state, evidence_span_ids FROM learning.proposals WHERE finding_id = $1",
                &[&fid_clean],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1))
    };
    eq!(pc_state, "open");
    eq!(pc_spans, vec![sp2, sp3]);
    let (oc_state, oc_name): (String, String) = {
        let r = o
            .query_one(
                "SELECT state, name FROM learning.custom_skill_offers WHERE finding_id = $1",
                &[&fid_clean],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1))
    };
    eq!(oc_state, "offered");
    eq!(oc_name, "clean-skill");
}

#[tokio::test]
async fn refinement_review_omits_copied_previous_summary_and_withdrawal_strips_legacy_copy() {
    let db = db_init("learn_prev_sum_review", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;
    let conv4 = open_conv(&o, "alpha", "goal").await;

    let (_, src1, sp1, key1) =
        seed_source_span(&o, &s, "alpha", conv1, "ps-1", "Source A text", 0, 13).await;
    let (_, _, sp2, key2) =
        seed_source_span(&o, &s, "alpha", conv2, "ps-2", "Source B text", 0, 13).await;
    let (_, _, sp3, key3) =
        seed_source_span(&o, &s, "alpha", conv3, "ps-3", "Source C text", 0, 13).await;
    let (_, _, sp4, key4) =
        seed_source_span(&o, &s, "alpha", conv4, "ps-4", "Source D text", 0, 13).await;

    let magpie1 = Magpie::start(vec![reply(
        "kept",
        "pattern_kept",
        "Initial finding from A and B.",
        Some(json!({
            "finding_key": "prev-sum-rule",
            "title": "Prev sum rule",
            "summary": "SOURCE-A-SUMMARY-SECRET",
            "spans": [sp1, sp2]
        })),
    )]);
    let gw1 = lina_core::model::Magpie::new(&magpie1.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_785_000_000);

    add_ev_with_spans(
        &s,
        "alpha",
        "ps-a",
        &conv1.to_string(),
        &key1,
        "sub:ps:a",
        "A",
        &[sp1],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "ps-b",
            &conv2.to_string(),
            &key2,
            "sub:ps:b",
            "B",
            &[sp2],
        )
        .await
    );
    let StepOutcome::Settled(r1) = learn::step_at(&s, &gw1, &agent, t).await.unwrap() else {
        panic!("expected v1 review");
    };
    eq!(r1.status, ReviewStatus::Kept);
    let fid: Uuid = q1!(
        o,
        "SELECT finding_id FROM memory.findings WHERE finding_key = 'prev-sum-rule'"
    );

    let magpie2 = Magpie::start(vec![reply(
        "refined",
        "pattern_refined",
        "Refined finding from C and D only.",
        Some(json!({
            "title": "Prev sum rule",
            "summary": "CLEAN-CD-SUMMARY",
            "spans": [sp3, sp4],
            "refines": {"finding_id": fid, "base_version": 1}
        })),
    )]);
    let gw2 = lina_core::model::Magpie::new(&magpie2.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    t += COOLDOWN;
    add_ev_with_spans(
        &s,
        "alpha",
        "ps-c",
        &conv3.to_string(),
        &key3,
        "sub:ps:c",
        "C",
        &[sp3],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "ps-d",
            &conv4.to_string(),
            &key4,
            "sub:ps:d",
            "D",
            &[sp4],
        )
        .await
    );
    let StepOutcome::Settled(r2) = learn::step_at(&s, &gw2, &agent, t).await.unwrap() else {
        panic!("expected v2 review");
    };
    eq!(r2.status, ReviewStatus::Refined);

    // v2 review record must never copy previous_summary; memory.finding_versions keeps it.
    let v2_review_finding: Value = q1!(
        o,
        "SELECT finding FROM learning.reviews WHERE review_id = $1",
        r2.review_id
    );
    assert!(v2_review_finding.get("previous_summary").is_none());
    assert!(
        !v2_review_finding
            .to_string()
            .contains("SOURCE-A-SUMMARY-SECRET")
    );
    let v2_before = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 2).await }.unwrap();
    eq!(
        v2_before.previous_summary.as_deref(),
        Some("SOURCE-A-SUMMARY-SECRET")
    );

    // Seed a legacy-shaped review row holding a copied previous_summary for defense in depth.
    let legacy_finding = json!({
        "finding_id": fid,
        "version": 2,
        "summary": "CLEAN-CD-SUMMARY",
        "previous_summary": "SOURCE-A-SUMMARY-SECRET"
    });
    let legacy_rev: Uuid = q1!(
        o,
        "INSERT INTO learning.reviews (agent_id, status, reason_code, evidence, rationale, finding, reached_model)
         VALUES ('alpha', 'refined', 'pattern_refined', '[]'::jsonb, 'legacy', $1, true)
         RETURNING review_id",
        legacy_finding
    );

    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:ps-order",
        Some("person:owner"),
        &format!("Forget source:{src1}."),
    )
    .await;
    let order_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:ps-order'"
    );
    forget::run(
        &s,
        None,
        &AgentId::new("alpha"),
        order_turn,
        &[TargetRef::Source(src1)],
        Scope::Item,
    )
    .await
    .unwrap();

    // Finding v2 stays active on C and D, while previous_summary is scrubbed in version history
    // and stripped from the legacy review row.
    let f_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid
    );
    eq!(f_status, "active");
    let v2_after = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 2).await }.unwrap();
    eq!(v2_after.summary, "CLEAN-CD-SUMMARY");
    assert!(
        !v2_after
            .previous_summary
            .as_deref()
            .unwrap_or("")
            .contains("SOURCE-A-SUMMARY-SECRET")
    );
    let r2_finding_after: Option<Value> = q1!(
        o,
        "SELECT finding FROM learning.reviews WHERE review_id = $1",
        r2.review_id
    );
    assert!(
        r2_finding_after.is_none(),
        "r2 saw v1 summary backed by source A so withdrawal scrubs r2"
    );
    let legacy_finding_after: Value = q1!(
        o,
        "SELECT finding FROM learning.reviews WHERE review_id = $1",
        legacy_rev
    );
    assert!(legacy_finding_after.get("previous_summary").is_none());
    assert!(
        !legacy_finding_after
            .to_string()
            .contains("SOURCE-A-SUMMARY-SECRET")
    );
}

#[tokio::test]
async fn proposal_card_serializes_with_concurrent_withdrawal() {
    let db = db_init("learn_proposal_card_race", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 4).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;
    let conv4 = open_conv(&o, "alpha", "goal").await;

    let (_, src1, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "pcr-1", "Secret A", 0, 8).await;
    let (_, _, sp2, _) = seed_source_span(&o, &s, "alpha", conv2, "pcr-2", "Clean B", 0, 7).await;
    let (_, src3, sp3, _) =
        seed_source_span(&o, &s, "alpha", conv3, "pcr-3", "Secret C", 0, 8).await;
    let (_, _, sp4, _) = seed_source_span(&o, &s, "alpha", conv4, "pcr-4", "Clean D", 0, 7).await;

    let passages_a = json!([
        {"id":"summary","field":"summary","text":"Summary A","by":"review","span_ids":[sp1, sp2]},
    ]);
    let passages_b = json!([
        {"id":"summary","field":"summary","text":"Summary B","by":"review","span_ids":[sp3, sp4]},
    ]);
    let (prop_a, prop_b): (Uuid, Uuid) = sc! { &s, "alpha", |tx| {
        let rev_id: Uuid = tx.query_one(
            "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
             VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'ok', true) RETURNING review_id",
            &[],
        ).await?.get(0);
        let fid_a: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('race-a', $2, 'Race A', $1, NULL)",
            &[&passages_a, &rev_id],
        ).await?.get(0);
        let prop_a: Uuid = tx.query_one(
            "SELECT proposal_id FROM learning.upsert_proposal($1, 'public_issue', 'lina-system/lina', NULL, true, 'WITHDRAWN-TITLE-A', 'WITHDRAWN-BODY-A', $2, $3)",
            &[&fid_a, &rev_id, &vec![sp1, sp2]],
        ).await?.get(0);
        let fid_b: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('race-b', $2, 'Race B', $1, NULL)",
            &[&passages_b, &rev_id],
        ).await?.get(0);
        let prop_b: Uuid = tx.query_one(
            "SELECT proposal_id FROM learning.upsert_proposal($1, 'public_issue', 'lina-system/lina', NULL, true, 'RACE-TITLE-B', 'RACE-BODY-B', $2, $3)",
            &[&fid_b, &rev_id, &vec![sp3, sp4]],
        ).await?.get(0);
        Ok((prop_a, prop_b))
    }};

    // Ordering A: withdrawal commits after pending_public_proposals() returns, before card creation.
    let listed = sc! { &s, "alpha", |tx| findings::pending_public_proposals(tx).await };
    assert!(listed.iter().any(|p| p.proposal_id == prop_a));

    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:pcr-order-a",
        Some("person:owner"),
        &format!("Forget source:{src1}."),
    )
    .await;
    let order_a: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:pcr-order-a'"
    );
    forget::run(
        &s,
        None,
        &agent,
        order_a,
        &[TargetRef::Source(src1)],
        Scope::Item,
    )
    .await
    .unwrap();

    assert!(
        sc! { &s, "alpha", |tx| findings::lock_pending_public_proposal(tx, prop_a).await }
            .is_none()
    );
    let unused_todo = sc! { &s, "alpha", |tx| {
        goals::todo_open(tx, &agent, goals::NewTodo {
            goal: None,
            task: None,
            what: "Unused probe card",
            why: "Verify attach_proposal_card refuses withdrawn proposal.",
            recommend: "",
            material: "",
            once_key: Some("probe:unused-withdrawn"),
            options: &[],
            due: None,
            judgement: true,
            held: false,
            opened_by: goals::OpenedBy::Agent,
        }).await
    }}
    .unwrap();
    let attached = sc! { &s, "alpha", |tx| {
        findings::attach_proposal_card(tx, prop_a, unused_todo.0).await
    }};
    assert!(
        !attached,
        "attach_proposal_card must refuse withdrawn proposals"
    );
    ex!(
        o,
        "DELETE FROM goals.todos WHERE todo_id = $1",
        unused_todo.0
    );

    // Ordering B: the card transaction comes first; the concurrent withdrawal waits for it and
    // retracts/scrubs the newly attached card once card creation commits.
    crate::forget::insert_turn_msg(
        &o,
        conv3,
        "alpha",
        "running",
        "alpha:pcr-order-b",
        Some("person:owner"),
        &format!("Forget source:{src3}."),
    )
    .await;
    let order_b: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:pcr-order-b'"
    );
    // Another session holds the proposal until the card and then the forget wait, so the card gets it first.
    let holder = owner(&db).await;
    batch!(holder, "BEGIN");
    ex!(
        holder,
        "SELECT 1 FROM learning.proposals WHERE proposal_id = $1 FOR UPDATE",
        prop_b
    );
    let targets = [TargetRef::Source(src3)];
    let (opened, forgotten, ()) = tokio::join!(
        goals::open_proposal_cards(&s),
        async {
            crate::impact::waiting(&o, 1).await;
            forget::run(&s, None, &agent, order_b, &targets, Scope::Item).await
        },
        async {
            crate::impact::waiting(&o, 2).await;
            batch!(holder, "COMMIT");
        }
    );
    eq!(opened.unwrap(), 1);
    forgotten.unwrap();
    let todo_b: Uuid = q1!(
        o,
        "SELECT todo_id FROM goals.todos WHERE once_key = $1",
        format!("learn_proposal:{prop_b}")
    );

    eq!(goals::open_proposal_cards(&s).await.unwrap(), 0);
    let (pb_state, pb_title, pb_body): (String, String, String) = {
        let r = o
            .query_one(
                "SELECT state, title, body FROM learning.proposals WHERE proposal_id = $1",
                &[&prop_b],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2))
    };
    eq!(pb_state, "withdrawn");
    eq!(pb_title, "");
    eq!(pb_body, "");
    let (st, ended_by, ans, mat, approval): (String, String, String, String, Value) = {
        let r = o
            .query_one(
                "SELECT state, ended_by, answer, material, approval FROM goals.todos WHERE todo_id = $1",
                &[&todo_b],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq!(st, "done");
    eq!(ended_by, "core");
    eq!(ans, "withdrawn");
    eq!(mat, "");
    eq!(approval["data"]["draft"], json!({}));
    eq!(approval["data"]["digest"], json!(""));
    assert!(!approval.to_string().contains("RACE-TITLE-B"));
    assert!(!approval.to_string().contains("RACE-BODY-B"));
}

#[tokio::test]
async fn restore_version_reconciles_finding_status_and_active_summaries() {
    let db = db_init("learn_restore_status", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;
    let conv4 = open_conv(&o, "alpha", "goal").await;

    let (_, src1, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "rs-1", "Source A", 0, 8).await;
    let (_, _, sp2, _) = seed_source_span(&o, &s, "alpha", conv2, "rs-2", "Source B", 0, 8).await;
    let (_, _, sp3, key3) =
        seed_source_span(&o, &s, "alpha", conv3, "rs-3", "Source C", 0, 8).await;
    let (_, _, sp4, key4) =
        seed_source_span(&o, &s, "alpha", conv4, "rs-4", "Source D", 0, 8).await;

    let p_v1 = json!([
        {"id":"summary","field":"summary","text":"AB-SUMMARY-TOKEN","by":"review","span_ids":[sp1, sp2]},
    ]);
    let p_v2 = json!([
        {"id":"summary","field":"summary","text":"CD-SUMMARY-TOKEN","by":"review","span_ids":[sp3, sp4]},
    ]);
    let fid: Uuid = sc! { &s, "alpha", |tx| {
        let fid: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('restore-status-rule', NULL, 'Restore rule', $1, NULL)",
            &[&p_v1],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM memory.save_finding('restore-status-rule', NULL, 'Restore rule', $1, 1)",
            &[&p_v2],
        ).await?;
        Ok(fid)
    }};

    // Forget A -> v1 is scrubbed while v2 remains active on C/D.
    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:rs-order",
        Some("person:owner"),
        &format!("Forget source:{src1}."),
    )
    .await;
    let order_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:rs-order'"
    );
    forget::run(
        &s,
        None,
        &agent,
        order_turn,
        &[TargetRef::Source(src1)],
        Scope::Item,
    )
    .await
    .unwrap();
    let st_after_forget: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid
    );
    eq!(st_after_forget, "active");

    // Restoring scrubbed v1 creates v3 and marks the finding withdrawn so list_active_summaries omits it.
    let r3 = sc! { &s, "alpha", |tx| findings::restore_version(tx, fid, 1).await };
    eq!(r3, RestoreOutcome::Restored { version: 3 });
    let st_v3: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid
    );
    eq!(st_v3, "withdrawn");
    let v3 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 3).await }.unwrap();
    assert!(v3.withdrawn);

    let magpie = Magpie::start(vec![
        reply("deferred", "insufficient_evidence", "Need more.", None),
        reply("deferred", "insufficient_evidence", "Need more.", None),
    ]);
    let gw = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_786_000_000);
    add_ev_with_spans(
        &s,
        "alpha",
        "rs-ev1",
        &conv3.to_string(),
        &key3,
        "sub:rs:1",
        "C1",
        &[sp3],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "rs-ev2",
            &conv4.to_string(),
            &key4,
            "sub:rs:2",
            "D1",
            &[sp4],
        )
        .await
    );
    let StepOutcome::Settled(_) = learn::step_at(&s, &gw, &agent, t).await.unwrap() else {
        panic!("expected review 1");
    };
    let prompt1 = user_prompt(&magpie.requests()[0].body);
    assert!(
        !prompt1.contains("restore-status-rule"),
        "restored withdrawn finding must be absent from active summaries: {prompt1}"
    );

    // Restoring intact v2 creates v4 and brings the finding back to active in list_active_summaries.
    let r4 = sc! { &s, "alpha", |tx| findings::restore_version(tx, fid, 2).await };
    eq!(r4, RestoreOutcome::Restored { version: 4 });
    let st_v4: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid
    );
    eq!(st_v4, "active");
    let v4 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 4).await }.unwrap();
    assert!(!v4.withdrawn);
    eq!(v4.summary, "CD-SUMMARY-TOKEN");

    t += COOLDOWN;
    add_ev_with_spans(
        &s,
        "alpha",
        "rs-ev3",
        &conv3.to_string(),
        &key3,
        "sub:rs:3",
        "C2",
        &[sp3],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "rs-ev4",
            &conv4.to_string(),
            &key4,
            "sub:rs:4",
            "D2",
            &[sp4],
        )
        .await
    );
    let StepOutcome::Settled(_) = learn::step_at(&s, &gw, &agent, t).await.unwrap() else {
        panic!("expected review 2");
    };
    let prompt2 = user_prompt(&magpie.requests()[1].body);
    assert!(
        prompt2.contains(&format!("finding:{fid}@v4"))
            && prompt2.contains(&format!("key=withdrawn:{fid}"))
            && prompt2.contains("CD-SUMMARY-TOKEN")
            && !prompt2.contains("restore-status-rule"),
        "restored intact finding must return to active summaries with scrubbed v1 key: {prompt2}"
    );
}

#[tokio::test]
async fn revert_and_edit_reconcile_finding_status_and_active_summaries() {
    let db = db_init("learn_revert_edit_status", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let (_, _, sp1, key1) =
        seed_source_span(&o, &s, "alpha", conv1, "res-1", "Source A", 0, 8).await;
    let (_, _, sp2, key2) =
        seed_source_span(&o, &s, "alpha", conv2, "res-2", "Source B", 0, 8).await;

    // fid1: summary backed only by sp1, step:1 backed only by sp2.
    let split = json!([
        {"id":"summary","field":"summary","text":"Split summary","by":"review","span_ids":[sp1]},
        {"id":"step:1","field":"step","text":"Sole source B step","by":"review","span_ids":[sp2]},
    ]);
    // fid2: both summary and step:1 backed by [sp1, sp2]; reverting summary empties it.
    let shared = json!([
        {"id":"summary","field":"summary","text":"Removable summary","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"Shared step","by":"review","span_ids":[sp1, sp2]},
    ]);
    // fid3: split provenance; owner editing step:1 drops sp2.
    let edit_split = json!([
        {"id":"summary","field":"summary","text":"Edit split summary","by":"review","span_ids":[sp1]},
        {"id":"step:1","field":"step","text":"Edit sole B step","by":"review","span_ids":[sp2]},
    ]);
    // fid4: control; summary retains [sp1, sp2] when step:1 is reverted.
    let control = json!([
        {"id":"summary","field":"summary","text":"STILL-ACTIVE-CONTROL","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"Optional step","by":"review","span_ids":[sp1, sp2]},
    ]);

    let (fid1, fid2, fid3, fid4): (Uuid, Uuid, Uuid, Uuid) = sc! { &s, "alpha", |tx| {
        let f1: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('rev-drop-source', NULL, 'Rev drop source', $1, NULL)",
            &[&split],
        ).await?.get(0);
        let f2: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('rev-empty-summary', NULL, 'Rev empty summary', $1, NULL)",
            &[&shared],
        ).await?.get(0);
        let f3: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('edit-drop-source', NULL, 'Edit drop source', $1, NULL)",
            &[&edit_split],
        ).await?.get(0);
        let f4: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('rev-keep-active', NULL, 'Rev keep active', $1, NULL)",
            &[&control],
        ).await?.get(0);
        Ok((f1, f2, f3, f4))
    }};

    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid1, 1, "step:1").await },
        RevertOutcome::Reverted { version: 2 }
    );
    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid2, 1, "summary").await },
        RevertOutcome::Reverted { version: 2 }
    );
    eq!(
        sc! { &s, "alpha", |tx| {
            findings::edit_passage(tx, fid3, 1, "step:1", "step", "Owner step override").await
        }},
        EditOutcome::Edited { version: 2 }
    );
    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid4, 1, "step:1").await },
        RevertOutcome::Reverted { version: 2 }
    );

    for fid in [fid1, fid2, fid3] {
        let st: String = q1!(
            o,
            "SELECT status FROM memory.findings WHERE finding_id = $1",
            fid
        );
        eq!(st, "withdrawn");
        let v2 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 2).await }.unwrap();
        assert!(v2.withdrawn);
    }
    let f2_v2 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid2, 2).await }.unwrap();
    eq!(f2_v2.summary, "");

    let f4_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid4
    );
    eq!(f4_status, "active");
    let f4_v2 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid4, 2).await }.unwrap();
    assert!(!f4_v2.withdrawn);

    // list_active_summaries() in the next review prompt omits fid1/fid2/fid3 and keeps fid4.
    let magpie = Magpie::start(vec![
        reply("deferred", "insufficient_evidence", "Need more.", None),
        reply("deferred", "insufficient_evidence", "Need more.", None),
    ]);
    let gw = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_787_000_000);
    add_ev_with_spans(
        &s,
        "alpha",
        "res-ev1",
        &conv1.to_string(),
        &key1,
        "sub:res:1",
        "A1",
        &[sp1],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "res-ev2",
            &conv2.to_string(),
            &key2,
            "sub:res:2",
            "B1",
            &[sp2],
        )
        .await
    );
    let StepOutcome::Settled(_) = learn::step_at(&s, &gw, &agent, t).await.unwrap() else {
        panic!("expected review 1");
    };
    let prompt = user_prompt(&magpie.requests()[0].body);
    assert!(!prompt.contains("rev-drop-source"), "{prompt}");
    assert!(!prompt.contains("rev-empty-summary"), "{prompt}");
    assert!(!prompt.contains("edit-drop-source"), "{prompt}");
    assert!(
        prompt.contains("rev-keep-active") && prompt.contains("STILL-ACTIVE-CONTROL"),
        "{prompt}"
    );

    // Reverting fid3's edit restores sp2 while no source was deleted, so fid3 reactivates and
    // returns to list_active_summaries().
    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid3, 2, "step:1").await },
        RevertOutcome::Reverted { version: 3 }
    );
    let f3_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid3
    );
    eq!(f3_status, "active");
    let f3_v3 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid3, 3).await }.unwrap();
    assert!(!f3_v3.withdrawn);
    eq!(f3_v3.steps, vec!["Edit sole B step"]);

    t += COOLDOWN;
    add_ev_with_spans(
        &s,
        "alpha",
        "res-ev3",
        &conv1.to_string(),
        &key1,
        "sub:res:3",
        "A2",
        &[sp1],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "res-ev4",
            &conv2.to_string(),
            &key2,
            "sub:res:4",
            "B2",
            &[sp2],
        )
        .await
    );
    let StepOutcome::Settled(_) = learn::step_at(&s, &gw, &agent, t).await.unwrap() else {
        panic!("expected review 2");
    };
    let prompt2 = user_prompt(&magpie.requests()[1].body);
    assert!(
        prompt2.contains("edit-drop-source") && prompt2.contains("Edit split summary"),
        "reverted edit with both live sources must return to active summaries: {prompt2}"
    );
}

#[tokio::test]
async fn canonical_source_identity_rejects_duplicate_reads_across_save_knowledge_status_and_withdraw()
 {
    let db = db_init("learn_canonical_sources", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;

    let shared_body = "Shared original payload";
    let (_, src_x1, sp_x1, key_x1) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv1,
        "cs-x1",
        shared_body,
        0,
        shared_body.len() as i32,
    )
    .await;
    let (_, src_x2, sp_x2, key_x2) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv2,
        "cs-x2",
        shared_body,
        0,
        shared_body.len() as i32,
    )
    .await;
    let (_, src_y, sp_y, key_y) =
        seed_source_span(&o, &s, "alpha", conv3, "cs-y", "Independent Y", 0, 13).await;

    assert_ne!(src_x1, src_x2, "separate reads get distinct source_id rows");
    eq!(key_x1, key_x2, "same original shares canonical source key");
    assert_ne!(key_x1, key_y);

    ex!(
        o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('canon-kb', '*', 'concept', 'Canon KB', '')"
    );

    // Duplicate reads of canonical source X cannot save a finding or apply learned knowledge.
    let dup_passages = json!([
        {"id":"summary","field":"summary","text":"Dup summary","by":"review","span_ids":[sp_x1, sp_x2]},
    ]);
    let save_dup: String = sc! { &s, "alpha", |tx| {
        Ok(tx.query_one(
            "SELECT outcome FROM memory.save_finding('dup-canon', NULL, 'Dup canon', $1, NULL)",
            &[&dup_passages],
        ).await?.get(0))
    }};
    eq!(save_dup, "insufficient_spans");

    let know_dup: String = sc! { &s, "alpha", |tx| {
        Ok(tx.query_one(
            "SELECT outcome FROM memory.apply_learned_knowledge('canon-kb', '2026-02-01'::date, 'Dup fact.', $1, NULL, NULL)",
            &[&vec![sp_x1, sp_x2]],
        ).await?.get(0))
    }};
    eq!(know_dup, "insufficient_spans");

    // Two distinct canonical sources (X and Y) pass; reverting or withdrawing Y leaves only
    // [sp_x1, sp_x2] (two source_id rows, one canonical source), so both must withdraw.
    let split_xy = json!([
        {"id":"summary","field":"summary","text":"XY summary","by":"review","span_ids":[sp_x1, sp_x2]},
        {"id":"step:1","field":"step","text":"Y step","by":"review","span_ids":[sp_y]},
    ]);
    let (fid_rev, fid_wd): (Uuid, Uuid) = sc! { &s, "alpha", |tx| {
        let f1: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('xy-revert', NULL, 'XY revert', $1, NULL)",
            &[&split_xy],
        ).await?.get(0);
        let f2: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('xy-withdraw', NULL, 'XY withdraw', $1, NULL)",
            &[&split_xy],
        ).await?.get(0);
        Ok((f1, f2))
    }};

    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid_rev, 1, "step:1").await },
        RevertOutcome::Reverted { version: 2 }
    );
    let rev_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_rev
    );
    eq!(rev_status, "withdrawn");

    crate::forget::insert_turn_msg(
        &o,
        conv3,
        "alpha",
        "running",
        "alpha:cs-forget-y",
        Some("person:owner"),
        &format!("Forget source:{src_y}."),
    )
    .await;
    let forget_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:cs-forget-y'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_turn,
        &[TargetRef::Source(src_y)],
        Scope::Item,
    )
    .await
    .unwrap();

    let wd_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_wd
    );
    eq!(wd_status, "withdrawn");
}

#[tokio::test]
async fn forgetting_notebook_source_scrubs_review_payload_when_queue_evidence_survives() {
    let db = db_init("learn_nb_review_scrub", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let (_, _, sp_a, key_a) =
        seed_source_span(&o, &s, "alpha", conv1, "nrs-a", "Queue source A", 0, 14).await;
    let (_, _, sp_c, key_c) =
        seed_source_span(&o, &s, "alpha", conv2, "nrs-c", "Queue source C", 0, 14).await;
    let (turn_b, src_b, sp_b, _) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv1,
        "nrs-b",
        "NOTEBOOK-B-SECRET line\nMatches: 1\n",
        23,
        33,
    )
    .await;
    let (turn_d, _, sp_d, _) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv2,
        "nrs-d",
        "Clean notebook D line\nMatches: 2\n",
        22,
        32,
    )
    .await;

    for (idea, expected, turn, sp) in [
        ("nb-idea-b", "Matches: 1", turn_b, sp_b),
        ("nb-idea-d", "Matches: 2", turn_d, sp_d),
    ] {
        let id: Uuid = q1!(
            o,
            "INSERT INTO memory.notebook (agent_id, idea, expected, opened_at, verdict)
             VALUES ('alpha', $1, $2, now() - interval '1 hour', 'open') RETURNING id",
            idea,
            expected
        );
        ex!(
            o,
            "INSERT INTO memory.notebook_tries (entry_id, agent_id, turn_id, observed_at, method, span_id)
             VALUES ($1, 'alpha', $2, now(), 'grep', $3)",
            id,
            turn,
            sp
        );
        ex!(
            o,
            "UPDATE memory.notebook SET verdict = 'kept' WHERE id = $1",
            id
        );
    }

    // Queue review strictly from A and C (neither evidence row references B or D).
    add_ev_with_spans(
        &s,
        "alpha",
        "nrs-ev-a",
        &conv1.to_string(),
        &key_a,
        "sub:nrs:a",
        "A",
        &[sp_a],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "nrs-ev-c",
            &conv2.to_string(),
            &key_c,
            "sub:nrs:c",
            "C",
            &[sp_c],
        )
        .await
    );

    let magpie = Magpie::start(vec![reply(
        "kept",
        "pattern_kept",
        "Rationale NOTEBOOK-B-SECRET from notebook comparison.",
        Some(json!({
            "finding_key": "nb-scrub-finding",
            "title": "Title NOTEBOOK-B-SECRET",
            "summary": "Summary NOTEBOOK-B-SECRET",
            "spans": [sp_b, sp_d]
        })),
    )]);
    let gw = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let StepOutcome::Settled(rec) = learn::step_at(
        &s,
        &gw,
        &agent,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_788_000_000),
    )
    .await
    .unwrap() else {
        panic!("expected notebook-backed review");
    };
    eq!(rec.status, ReviewStatus::Kept);
    let fid: Uuid = q1!(
        o,
        "SELECT finding_id FROM memory.findings WHERE finding_key = 'nb-scrub-finding'"
    );

    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:nrs-forget-b",
        Some("person:owner"),
        &format!("Forget source:{src_b}."),
    )
    .await;
    let forget_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:nrs-forget-b'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_turn,
        &[TargetRef::Source(src_b)],
        Scope::Item,
    )
    .await
    .unwrap();

    // Queueing evidence A and C survived, proving scrubbing ran via finding_versions.review_id.
    eq!(cnt!(o, "learning.evidence"), 2);
    let f_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid
    );
    eq!(f_status, "withdrawn");
    let (status, reason, rationale, finding): (String, String, String, Option<Value>) = {
        let r = o
            .query_one(
                "SELECT status, reason_code, rationale, finding FROM learning.reviews WHERE review_id = $1",
                &[&rec.review_id],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq!(status, "deferred");
    eq!(reason, "evidence_withdrawn");
    eq!(rationale, "");
    assert!(finding.is_none());
}

/// A turn that keeps a detail out drops the page it read with it. An older finding with the same sentence stays, because
/// nobody forgot that page. Forgetting a page with that sentence does clean the finding.
#[tokio::test]
async fn a_page_dropped_with_an_excluded_detail_leaves_older_findings_alone() {
    const STEP: &str = "Always book the large kiln two days ahead.";
    let db = db_init("learn_exclude_page", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv = open_conv(&o, "alpha", "app").await;
    let (_, _, sp_a, _) =
        seed_source_span(&o, &s, "alpha", conv, "xp-a", "Live source one.", 0, 16).await;
    let (_, _, sp_b, _) =
        seed_source_span(&o, &s, "alpha", conv, "xp-b", "Live source two.", 0, 16).await;
    let passages = json!([
        {"id":"summary","field":"summary","text":"Plan the firing.","by":"review","span_ids":[sp_a, sp_b]},
        {"id":"step:1","field":"step","text":STEP,"by":"review","span_ids":[sp_a, sp_b]},
    ]);
    sc! { &s, "alpha", |tx| {
        tx.query_one("SELECT finding_id FROM memory.save_finding('kiln', NULL, 'Kiln', $1, NULL)", &[&passages]).await?;
        Ok(())
    }};
    let person = Some("person:owner");
    let read = async |turn: Uuid, message: i64, body: String| -> i64 {
        q1!(
            o,
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('alpha', $1, $2, 'web_page', 'https://example.org', encode(sha256($3::text::bytea), 'hex'), 1, $3)
             RETURNING source_id",
            turn,
            message,
            body
        )
    };
    let end = async |turn: Uuid| {
        ex!(
            o,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            turn
        );
    };
    let holding = "memory.finding_versions AS v WHERE to_jsonb(v)::text LIKE '%large kiln%'";

    let asks = "My studio room number is QZ4471. Don't keep my studio room number.";
    let (turn, message, _) =
        crate::forget::insert_turn_msg(&o, conv, "alpha", "running", "alpha:room", person, asks)
            .await;
    read(turn, message, format!("{STEP} Room QZ4471 is upstairs.")).await;
    lina_core::talk::change_exclusion(
        &s,
        Path::new("/nonexistent"),
        &agent,
        turn,
        lina_core::memory::exclusion::Change::Exclude,
        "studio room number",
        &[],
    )
    .await
    .unwrap();
    end(turn).await;
    eq!(
        cnt!(o, "memory.sources WHERE body LIKE '%QZ4471%'"),
        0,
        "the page goes"
    );
    eq!(cnt!(o, holding), 1, "the older finding stays");

    let asks = "What does the studio page say?";
    let (turn, message, _) =
        crate::forget::insert_turn_msg(&o, conv, "alpha", "running", "alpha:page", person, asks)
            .await;
    let page = read(turn, message, STEP.to_owned()).await;
    end(turn).await;
    let order = format!("Forget source:{page}.");
    let (turn, ..) =
        crate::forget::insert_turn_msg(&o, conv, "alpha", "running", "alpha:order", person, &order)
            .await;
    let target = [TargetRef::Source(page)];
    forget::run(&s, None, &agent, turn, &target, Scope::Item)
        .await
        .unwrap();
    eq!(cnt!(o, holding), 0, "a forgotten page cleans it");
}

/// A running turn starts again from the stored copy only when the mark its agent reads has moved.
#[tokio::test]
async fn cleaning_another_agents_finding_moves_the_mark_its_running_turn_reads() {
    let db = db_init("learn_other_agent_mark", &["alpha", "beta"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let alpha = open_conv(&o, "alpha", "app").await;
    let beta = open_conv(&o, "beta", "app").await;
    let (_, _, sp_a, _) =
        seed_source_span(&o, &s, "beta", beta, "om-a", "Live source one.", 0, 16).await;
    let (_, _, sp_b, _) =
        seed_source_span(&o, &s, "beta", beta, "om-b", "Live source two.", 0, 16).await;
    let passages = json!([
        {"id":"summary","field":"summary","text":"Close the garage.","by":"review","span_ids":[sp_a, sp_b]},
        {"id":"step:1","field":"step","text":"Open it with TB99871.","by":"review","span_ids":[sp_a, sp_b]},
    ]);
    sc! { &s, "beta", |tx| {
        tx.query_one("SELECT finding_id FROM memory.save_finding('garage', NULL, 'Garage', $1, NULL)", &[&passages]).await?;
        Ok(())
    }};
    let person = Some("person:owner");
    let forget = async |uid: &str, said: &str| {
        crate::forget::insert_turn_msg(&o, alpha, "alpha", "complete", uid, person, said).await;
        let order = format!("Forget msg:{uid}.");
        let asked = format!("{uid}-order");
        let (turn, ..) =
            crate::forget::insert_turn_msg(&o, alpha, "alpha", "running", &asked, person, &order)
                .await;
        let target = [TargetRef::Message(uid.to_owned())];
        forget::run(&s, None, &AgentId::new("alpha"), turn, &target, Scope::Item)
            .await
            .unwrap();
        ex!(
            o,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            turn
        );
    };
    let mark = async || sc! { &s, "beta", |tx| forget::mark(tx).await };

    let before = mark().await;
    forget("alpha:tea", "The tea tin is empty.").await;
    eq!(mark().await, before, "beta holds nothing of it");
    forget("alpha:code", "The garage code is TB99871 now.").await;
    eq!(
        cnt!(
            o,
            "memory.finding_versions AS v WHERE to_jsonb(v)::text LIKE '%TB99871%'"
        ),
        0
    );
    ok!(mark().await != before, "beta's turn is not told");
}

/// The forget starts after an owner's edit has copied the words into a new version and before that is committed. It
/// waits, and neither version keeps them (lina#2505).
#[tokio::test]
async fn a_forget_waits_for_an_owner_edit_that_is_saving_a_finding() {
    let db = db_init("learn_edit_saving", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv = open_conv(&o, "alpha", "app").await;
    let (_, _, sp_a, _) =
        seed_source_span(&o, &s, "alpha", conv, "es-a", "Live source one.", 0, 16).await;
    let (_, _, sp_b, _) =
        seed_source_span(&o, &s, "alpha", conv, "es-b", "Live source two.", 0, 16).await;
    let person = Some("person:owner");
    let said = "The garage code is TB99871 now.";
    crate::forget::insert_turn_msg(&o, conv, "alpha", "complete", "alpha:code", person, said).await;
    let order = "Forget msg:alpha:code.";
    let (turn, ..) =
        crate::forget::insert_turn_msg(&o, conv, "alpha", "running", "alpha:order", person, order)
            .await;
    let passages = json!([
        {"id":"summary","field":"summary","text":"Close the garage.","by":"review","span_ids":[sp_a, sp_b]},
        {"id":"step:1","field":"step","text":"Open it with TB99871.","by":"review","span_ids":[sp_a, sp_b]},
        {"id":"step:2","field":"step","text":"Hang the key up.","by":"review","span_ids":[sp_a, sp_b]},
    ]);
    let finding: Uuid = sc! { &s, "alpha", |tx| {
        Ok(tx.query_one(
            "SELECT finding_id FROM memory.save_finding('garage', NULL, 'Garage', $1, NULL)",
            &[&passages],
        ).await?.get(0))
    }};

    let (copied, edited) = tokio::sync::oneshot::channel();
    let edit = async {
        sc! { &s, "alpha", |tx| {
            let outcome =
                findings::edit_passage(tx, finding, 1, "summary", "summary", "Lock the garage.").await?;
            copied.send(()).unwrap();
            // Without the lock the forget is done first, and the edit brings the words back.
            crate::turn_extraction::wait_for(
                &o,
                "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database AS d ON d.oid = database
                                WHERE d.datname = current_database() AND locktype = 'advisory' AND NOT granted)
                    OR EXISTS (SELECT FROM talk.messages WHERE uid = 'alpha:code' AND forgotten_at IS NOT NULL)",
            )
            .await;
            Ok(outcome)
        }}
    };
    let target = [TargetRef::Message("alpha:code".into())];
    let forget = async {
        edited.await.unwrap();
        forget::run(&s, None, &agent, turn, &target, Scope::Item)
            .await
            .unwrap();
    };
    let (outcome, ()) = tokio::join!(edit, forget);
    eq!(outcome, EditOutcome::Edited { version: 2 });
    eq!(cnt!(o, "memory.findings WHERE status = 'active'"), 1);
    eq!(cnt!(o, "memory.finding_versions"), 2);
    eq!(
        cnt!(
            o,
            "memory.finding_versions AS v WHERE to_jsonb(v)::text LIKE '%TB99871%'"
        ),
        0
    );
}

#[tokio::test]
async fn inherited_title_is_scrubbed_across_owner_edits_reverts_and_restores() {
    let db = db_init("learn_inherited_title", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;

    let (_, src_a, sp_a, _) =
        seed_source_span(&o, &s, "alpha", conv1, "it-a", "Source A secret", 0, 15).await;
    let (_, _, sp_b, _) =
        seed_source_span(&o, &s, "alpha", conv2, "it-b", "Source B clean", 0, 14).await;
    let (_, _, sp_c, _) =
        seed_source_span(&o, &s, "alpha", conv3, "it-c", "Source C clean", 0, 14).await;

    let v1_passages = json!([
        {"id":"summary","field":"summary","text":"A-backed summary","by":"review","span_ids":[sp_a]},
        {"id":"step:1","field":"step","text":"BC-backed step","by":"review","span_ids":[sp_b, sp_c]},
    ]);
    let v1_fresh_passages = json!([
        {"id":"summary","field":"summary","text":"AB summary","by":"review","span_ids":[sp_a, sp_b]},
    ]);
    let v2_fresh_passages = json!([
        {"id":"summary","field":"summary","text":"BC fresh summary","by":"review","span_ids":[sp_b, sp_c]},
    ]);
    let (fid, fid_fresh): (Uuid, Uuid) = sc! { &s, "alpha", |tx| {
        let fid: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('inherited-title-rule', NULL, 'A-SECRET-TITLE', $1, NULL)",
            &[&v1_passages],
        ).await?.get(0);
        let fid_fresh: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('fresh-title-rule', NULL, 'A-FRESH-ORIG', $1, NULL)",
            &[&v1_fresh_passages],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM memory.save_finding('fresh-title-rule', NULL, 'Clean BC Title', $1, 1)",
            &[&v2_fresh_passages],
        ).await?;
        Ok((fid, fid_fresh))
    }};

    // Owner edit v2 (drops A provenance), owner edit v3, and restore v2 -> v4 all inherit v1's title.
    eq!(
        sc! { &s, "alpha", |tx| {
            findings::edit_passage(tx, fid, 1, "summary", "summary", "Owner summary").await
        }},
        EditOutcome::Edited { version: 2 }
    );
    eq!(
        sc! { &s, "alpha", |tx| {
            findings::edit_passage(tx, fid, 2, "step:2", "step", "Owner extra step").await
        }},
        EditOutcome::Edited { version: 3 }
    );
    eq!(
        sc! { &s, "alpha", |tx| findings::restore_version(tx, fid, 2).await },
        RestoreOutcome::Restored { version: 4 }
    );

    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:it-forget-a",
        Some("person:owner"),
        &format!("Forget source:{src_a}."),
    )
    .await;
    let forget_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:it-forget-a'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_turn,
        &[TargetRef::Source(src_a)],
        Scope::Item,
    )
    .await
    .unwrap();

    // All inherited versions v1..v4 lose the A-derived title and report withdrawn; diffs stay clean.
    for ver in 1..=4 {
        let fv = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, ver).await }.unwrap();
        eq!(fv.title, "");
        assert!(fv.withdrawn);
    }
    let diff12 = sc! { &s, "alpha", |tx| findings::diff_versions(tx, fid, 1, 2).await }.unwrap();
    assert!(!diff12.to_string().contains("A-SECRET-TITLE"));
    let diff24 = sc! { &s, "alpha", |tx| findings::diff_versions(tx, fid, 2, 4).await }.unwrap();
    assert!(!diff24.to_string().contains("A-SECRET-TITLE"));

    eq!(
        sc! { &s, "alpha", |tx| findings::restore_version(tx, fid, 2).await },
        RestoreOutcome::Restored { version: 5 }
    );
    let v5 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 5).await }.unwrap();
    eq!(v5.title, "");
    assert!(v5.withdrawn);
    let fid_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid
    );
    eq!(fid_status, "withdrawn");

    // Control: a refined version that authored its own fresh title on B/C keeps it.
    let fresh_v1 =
        sc! { &s, "alpha", |tx| findings::read_version(tx, fid_fresh, 1).await }.unwrap();
    eq!(fresh_v1.title, "");
    let fresh_v2 =
        sc! { &s, "alpha", |tx| findings::read_version(tx, fid_fresh, 2).await }.unwrap();
    eq!(fresh_v2.title, "Clean BC Title");
    assert!(!fresh_v2.withdrawn);
    let fresh_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_fresh
    );
    eq!(fresh_status, "active");
}

#[tokio::test]
async fn deferred_and_inflight_reviews_withdraw_when_notebook_span_is_forgotten() {
    let db = db_init("learn_nb_deferred_inflight", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 4).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;
    let conv4 = open_conv(&o, "alpha", "goal").await;

    let (_, _, sp_a1, key_a1) =
        seed_source_span(&o, &s, "alpha", conv1, "nbd-a1", "Queue A1", 0, 8).await;
    let (_, _, sp_c1, key_c1) =
        seed_source_span(&o, &s, "alpha", conv2, "nbd-c1", "Queue C1", 0, 8).await;
    let (turn_b1, src_b1, sp_b1, _) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv1,
        "nbd-b1",
        "NB-DEFER-B-SECRET\nMatches: 1\n",
        18,
        28,
    )
    .await;
    let (turn_d1, _, sp_d1, _) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv2,
        "nbd-d1",
        "Clean D1 line\nMatches: 2\n",
        14,
        24,
    )
    .await;

    let insert_nb = async |idea: &str, expected: &str, turn: Uuid, sp: i64| {
        let id: Uuid = q1!(
            o,
            "INSERT INTO memory.notebook (agent_id, idea, expected, opened_at, verdict)
             VALUES ('alpha', $1, $2, now() - interval '1 hour', 'open') RETURNING id",
            idea,
            expected
        );
        ex!(
            o,
            "INSERT INTO memory.notebook_tries (entry_id, agent_id, turn_id, observed_at, method, span_id)
             VALUES ($1, 'alpha', $2, now(), 'grep', $3)",
            id,
            turn,
            sp
        );
        ex!(
            o,
            "UPDATE memory.notebook SET verdict = 'kept' WHERE id = $1",
            id
        );
    };
    insert_nb("nb-defer-b", "Matches: 1", turn_b1, sp_b1).await;
    insert_nb("nb-defer-d", "Matches: 2", turn_d1, sp_d1).await;

    // Part A: deferred review referencing notebook span B1 in rationale.
    add_ev_with_spans(
        &s,
        "alpha",
        "nbd-ev-a1",
        &conv1.to_string(),
        &key_a1,
        "sub:nbd:a1",
        "A1",
        &[sp_a1],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "nbd-ev-c1",
            &conv2.to_string(),
            &key_c1,
            "sub:nbd:c1",
            "C1",
            &[sp_c1],
        )
        .await
    );
    let magpie1 = Magpie::start(vec![reply(
        "deferred",
        "no_reusable_pattern",
        "Deferred after reading NB-DEFER-B-SECRET.",
        None,
    )]);
    let gw1 = lina_core::model::Magpie::new(&magpie1.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_789_000_000);
    let StepOutcome::Settled(r1) = learn::step_at(&s, &gw1, &agent, t).await.unwrap() else {
        panic!("expected deferred review");
    };
    eq!(r1.status, ReviewStatus::Deferred);
    assert!(r1.rationale.contains("NB-DEFER-B-SECRET"));
    eq!(
        cnt!(
            o,
            "learning.review_spans WHERE review_id = $1 AND span_id = $2",
            r1.review_id,
            sp_b1
        ),
        1
    );

    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:nbd-forget-b1",
        Some("person:owner"),
        &format!("Forget source:{src_b1}."),
    )
    .await;
    let forget_b1: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:nbd-forget-b1'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_b1,
        &[TargetRef::Source(src_b1)],
        Scope::Item,
    )
    .await
    .unwrap();

    eq!(cnt!(o, "learning.evidence"), 2);
    let (st1, rc1, rat1, find1): (String, String, String, Option<Value>) = {
        let r = o
            .query_one(
                "SELECT status, reason_code, rationale, finding FROM learning.reviews WHERE review_id = $1",
                &[&r1.review_id],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq!(st1, "deferred");
    eq!(rc1, "evidence_withdrawn");
    eq!(rat1, "");
    assert!(find1.is_none());

    // Part B: in-flight review whose notebook span B2 is forgotten while the model call is paused.
    let (_, _, sp_a2, key_a2) =
        seed_source_span(&o, &s, "alpha", conv3, "nbd-a2", "Queue A2", 0, 8).await;
    let (_, _, sp_c2, key_c2) =
        seed_source_span(&o, &s, "alpha", conv4, "nbd-c2", "Queue C2", 0, 8).await;
    let (turn_b2, src_b2, sp_b2, _) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv3,
        "nbd-b2",
        "NB-INFLIGHT-B2-SECRET\nMatches: 3\n",
        22,
        32,
    )
    .await;
    let (turn_d2, _, sp_d2, _) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv4,
        "nbd-d2",
        "Clean D2 line\nMatches: 4\n",
        14,
        24,
    )
    .await;
    insert_nb("nb-inflight-b", "Matches: 3", turn_b2, sp_b2).await;
    insert_nb("nb-inflight-d", "Matches: 4", turn_d2, sp_d2).await;

    add_ev_with_spans(
        &s,
        "alpha",
        "nbd-ev-a2",
        &conv3.to_string(),
        &key_a2,
        "sub:nbd:a2",
        "A2",
        &[sp_a2],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "nbd-ev-c2",
            &conv4.to_string(),
            &key_c2,
            "sub:nbd:c2",
            "C2",
            &[sp_c2],
        )
        .await
    );

    let (release, gate) = mpsc::channel();
    let magpie2 = Magpie::start(vec![Reply::Gated(
        vec![
            json!({
                "outcome": "kept",
                "reason_code": "pattern_kept",
                "rationale": "Inflight NB-INFLIGHT-B2-SECRET rationale.",
                "finding": {
                    "finding_key": "inflight-nb-finding",
                    "title": "Title NB-INFLIGHT-B2-SECRET",
                    "summary": "Summary NB-INFLIGHT-B2-SECRET",
                    "spans": [sp_b2, sp_d2],
                },
            })
            .to_string(),
        ],
        gate,
    )]);
    let gw2 = lina_core::model::Magpie::new(&magpie2.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    t += COOLDOWN;
    let s_bg = s.clone();
    let agent_bg = agent.clone();
    let step_task = tokio::spawn(async move { learn::step_at(&s_bg, &gw2, &agent_bg, t).await });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while magpie2.requests().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "review request never reached mock gateway"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    crate::forget::insert_turn_msg(
        &o,
        conv3,
        "alpha",
        "running",
        "alpha:nbd-forget-b2",
        Some("person:owner"),
        &format!("Forget source:{src_b2}."),
    )
    .await;
    let forget_b2: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:nbd-forget-b2'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_b2,
        &[TargetRef::Source(src_b2)],
        Scope::Item,
    )
    .await
    .unwrap();
    release.send(()).unwrap();

    let StepOutcome::Settled(r2) = step_task.await.unwrap().unwrap() else {
        panic!("expected settled inflight review");
    };
    eq!(r2.status, ReviewStatus::Deferred);
    eq!(r2.reason_code, "evidence_withdrawn");
    eq!(r2.rationale, "");
    assert!(r2.finding.is_none());
    eq!(cnt!(o, "memory.findings"), 0);
    eq!(cnt!(o, "learning.evidence"), 4);
}

#[tokio::test]
async fn partial_withdrawal_scrubs_title_derived_finding_key_from_prompt_and_reviews() {
    let db = db_init("learn_scrub_finding_key", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;
    let conv3 = open_conv(&o, "alpha", "goal").await;

    let (_, src1, sp1, key1) = seed_source_span(
        &o,
        &s,
        "alpha",
        conv1,
        "fk-1",
        "SourceOneSecret body",
        0,
        20,
    )
    .await;
    let (_, _, sp2, key2) =
        seed_source_span(&o, &s, "alpha", conv2, "fk-2", "Clean two body", 0, 14).await;
    let (_, _, sp3, key3) =
        seed_source_span(&o, &s, "alpha", conv3, "fk-3", "Clean three body", 0, 16).await;

    let magpie1 = Magpie::start(vec![reply(
        "kept",
        "pattern_kept",
        "Kept from three sources.",
        Some(json!({
            "title": "SourceOneSecret",
            "summary": "Clean surviving rule",
            "spans": [sp1, sp2, sp3],
            "passages": [
                {"id": "summary", "field": "summary", "text": "Clean surviving rule", "spans": [sp2, sp3]},
                {"id": "step:1", "field": "step", "text": "Uses source one", "spans": [sp1, sp2]},
            ]
        })),
    )]);
    let gw1 = lina_core::model::Magpie::new(&magpie1.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    add_ev_with_spans(
        &s,
        "alpha",
        "fk-ev1",
        &conv1.to_string(),
        &key1,
        "sub:fk:1",
        "One",
        &[sp1],
    )
    .await;
    add_ev_with_spans(
        &s,
        "alpha",
        "fk-ev2",
        &conv2.to_string(),
        &key2,
        "sub:fk:2",
        "Two",
        &[sp2],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "fk-ev3",
            &conv3.to_string(),
            &key3,
            "sub:fk:3",
            "Three",
            &[sp3],
        )
        .await
    );
    let StepOutcome::Settled(r1) = learn::step_at(&s, &gw1, &agent, t).await.unwrap() else {
        panic!("expected v1 review");
    };
    eq!(r1.status, ReviewStatus::Kept);
    let (fid, key_before): (Uuid, String) = {
        let row = o
            .query_one("SELECT finding_id, finding_key FROM memory.findings", &[])
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    eq!(key_before, "sourceonesecret");

    // Second review refines fid using only B and C (copies finding_key into r2.finding JSON).
    let magpie2 = Magpie::start(vec![
        reply(
            "refined",
            "pattern_refined",
            "Confirmed by two and three.",
            Some(json!({
                "title": "Clean BC Title",
                "summary": "Clean surviving rule v2",
                "spans": [sp2, sp3],
                "refines": {"finding_id": fid, "base_version": 1},
            })),
        ),
        reply("deferred", "insufficient_evidence", "Need more.", None),
    ]);
    let gw2 = lina_core::model::Magpie::new(&magpie2.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    t += COOLDOWN;
    add_ev_with_spans(
        &s,
        "alpha",
        "fk-ev4",
        &conv2.to_string(),
        &key2,
        "sub:fk:4",
        "Two B",
        &[sp2],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "fk-ev5",
            &conv3.to_string(),
            &key3,
            "sub:fk:5",
            "Three B",
            &[sp3],
        )
        .await
    );
    let StepOutcome::Settled(r2) = learn::step_at(&s, &gw2, &agent, t).await.unwrap() else {
        panic!("expected v2 review");
    };
    eq!(r2.status, ReviewStatus::Refined);

    // Forget source 1 -> fid stays active on sources 2 and 3, while finding_key is scrubbed.
    crate::forget::insert_turn_msg(
        &o,
        conv1,
        "alpha",
        "running",
        "alpha:fk-forget-1",
        Some("person:owner"),
        &format!("Forget source:{src1}."),
    )
    .await;
    let forget_turn: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:fk-forget-1'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_turn,
        &[TargetRef::Source(src1)],
        Scope::Item,
    )
    .await
    .unwrap();

    let expected_key = format!("withdrawn:{fid}");
    let (status_after, key_after): (String, String) = {
        let row = o
            .query_one(
                "SELECT status, finding_key FROM memory.findings WHERE finding_id = $1",
                &[&fid],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    eq!(status_after, "active");
    eq!(key_after, expected_key);

    let r2_finding: Option<Value> = q1!(
        o,
        "SELECT finding FROM learning.reviews WHERE review_id = $1",
        r2.review_id
    );
    assert!(
        r2_finding.is_none(),
        "r2 saw v1 key derived from source 1 so withdrawal clears r2"
    );

    // Subsequent review input sees only the scrubbed key.
    t += COOLDOWN;
    add_ev_with_spans(
        &s,
        "alpha",
        "fk-ev6",
        &conv2.to_string(),
        &key2,
        "sub:fk:6",
        "Two C",
        &[sp2],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "fk-ev7",
            &conv3.to_string(),
            &key3,
            "sub:fk:7",
            "Three C",
            &[sp3],
        )
        .await
    );
    let StepOutcome::Settled(_) = learn::step_at(&s, &gw2, &agent, t).await.unwrap() else {
        panic!("expected v3 review");
    };
    let prompt = user_prompt(&magpie2.requests()[1].body);
    assert!(prompt.contains(&format!("key={expected_key}")), "{prompt}");
    assert!(
        !prompt.to_lowercase().contains("sourceonesecret"),
        "{prompt}"
    );
}

#[tokio::test]
async fn selective_revert_restores_deleted_passage_at_original_position() {
    let db = db_init("learn_revert_order", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv1 = open_conv(&o, "alpha", "app").await;
    let conv2 = open_conv(&o, "alpha", "goal").await;

    let (_, _, sp1, _) =
        seed_source_span(&o, &s, "alpha", conv1, "ro-1", "Order source one", 0, 16).await;
    let (_, _, sp2, _) =
        seed_source_span(&o, &s, "alpha", conv2, "ro-2", "Order source two", 0, 16).await;

    let v1 = json!([
        {"id":"summary","field":"summary","text":"Release workflow","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"prepare","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:2","field":"step","text":"validate","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:3","field":"step","text":"publish","by":"review","span_ids":[sp1, sp2]},
    ]);
    let v2 = json!([
        {"id":"summary","field":"summary","text":"Release workflow","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"prepare","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:3","field":"step","text":"publish","by":"review","span_ids":[sp1, sp2]},
    ]);
    let fid: Uuid = sc! { &s, "alpha", |tx| {
        let fid: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('order-rule', NULL, 'Order rule', $1, NULL)",
            &[&v1],
        ).await?.get(0);
        tx.execute(
            "SELECT * FROM memory.save_finding('order-rule', NULL, 'Order rule', $1, 1)",
            &[&v2],
        ).await?;
        Ok(fid)
    }};

    // Owner edits step:3, then reverting v2's deletion of middle step:2 restores it between
    // prepare and Owner publish.
    eq!(
        sc! { &s, "alpha", |tx| {
            findings::edit_passage(tx, fid, 2, "step:3", "step", "Owner publish").await
        }},
        EditOutcome::Edited { version: 3 }
    );
    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid, 2, "step:2").await },
        RevertOutcome::Reverted { version: 4 }
    );
    let r4 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 4).await }.unwrap();
    eq!(r4.steps, vec!["prepare", "validate", "Owner publish"]);

    // Reverting deletion of the first step restores it at index 0.
    let v5 = json!([
        {"id":"summary","field":"summary","text":"Release workflow","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:2","field":"step","text":"validate","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:3","field":"step","text":"Owner publish","by":"owner","span_ids":[]},
    ]);
    sc! { &s, "alpha", |tx| {
        tx.execute(
            "SELECT * FROM memory.save_finding('order-rule', NULL, 'Order rule', $1, 4)",
            &[&v5],
        ).await?;
        Ok(())
    }};
    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid, 5, "step:1").await },
        RevertOutcome::Reverted { version: 6 }
    );
    let r6 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 6).await }.unwrap();
    eq!(r6.steps, vec!["prepare", "validate", "Owner publish"]);

    // Reverting deletion of the last step restores it at the end.
    let v7 = json!([
        {"id":"summary","field":"summary","text":"Release workflow","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:1","field":"step","text":"prepare","by":"review","span_ids":[sp1, sp2]},
        {"id":"step:2","field":"step","text":"validate","by":"review","span_ids":[sp1, sp2]},
    ]);
    sc! { &s, "alpha", |tx| {
        tx.execute(
            "SELECT * FROM memory.save_finding('order-rule', NULL, 'Order rule', $1, 6)",
            &[&v7],
        ).await?;
        Ok(())
    }};
    eq!(
        sc! { &s, "alpha", |tx| findings::revert_passage(tx, fid, 7, "step:3").await },
        RevertOutcome::Reverted { version: 8 }
    );
    let r8 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid, 8).await }.unwrap();
    eq!(r8.steps, vec!["prepare", "validate", "Owner publish"]);
}

#[tokio::test]
async fn deferred_and_inflight_reviews_withdraw_when_rendered_existing_finding_loses_source() {
    let db = db_init("learn_existing_finding_deps", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 4).await;
    let agent = AgentId::new("alpha");
    let conv_a = open_conv(&o, "alpha", "app").await;
    let conv_b = open_conv(&o, "alpha", "goal").await;
    let conv_c = open_conv(&o, "alpha", "goal").await;
    let conv_d = open_conv(&o, "alpha", "goal").await;
    let conv_e = open_conv(&o, "alpha", "goal").await;
    let conv_f = open_conv(&o, "alpha", "goal").await;

    let (_, src_a, sp_a, _) =
        seed_source_span(&o, &s, "alpha", conv_a, "efd-a", "Source A secret", 0, 15).await;
    let (_, _, sp_b, _) =
        seed_source_span(&o, &s, "alpha", conv_b, "efd-b", "Source B clean", 0, 14).await;
    let (_, _, sp_c, key_c) =
        seed_source_span(&o, &s, "alpha", conv_c, "efd-c", "Queue C clean", 0, 13).await;
    let (_, _, sp_d, key_d) =
        seed_source_span(&o, &s, "alpha", conv_d, "efd-d", "Queue D clean", 0, 13).await;
    let (_, src_e, sp_e, _) =
        seed_source_span(&o, &s, "alpha", conv_e, "efd-e", "Source E secret", 0, 15).await;
    let (_, _, sp_f, _) =
        seed_source_span(&o, &s, "alpha", conv_f, "efd-f", "Source F clean", 0, 14).await;

    let ab_passages = json!([
        {"id":"summary","field":"summary","text":"FINDING-A-SUMMARY-SECRET","by":"review","span_ids":[sp_a, sp_b]},
    ]);
    let ef_passages = json!([
        {"id":"summary","field":"summary","text":"FINDING-E-INFLIGHT-SECRET","by":"review","span_ids":[sp_e, sp_f]},
    ]);
    let (fid_ab, fid_ef): (Uuid, Uuid) = sc! { &s, "alpha", |tx| {
        let f1: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('existing-ab-key', NULL, 'AB finding', $1, NULL)",
            &[&ab_passages],
        ).await?.get(0);
        let f2: Uuid = tx.query_one(
            "SELECT finding_id FROM memory.save_finding('existing-ef-key', NULL, 'EF finding', $1, NULL)",
            &[&ef_passages],
        ).await?.get(0);
        Ok((f1, f2))
    }};

    // Part A: deferred review queued by C/D sees AB finding summary and quotes it in rationale.
    add_ev_with_spans(
        &s,
        "alpha",
        "efd-ev-c1",
        &conv_c.to_string(),
        &key_c,
        "sub:efd:c1",
        "C1",
        &[sp_c],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "efd-ev-d1",
            &conv_d.to_string(),
            &key_d,
            "sub:efd:d1",
            "D1",
            &[sp_d],
        )
        .await
    );
    let magpie1 = Magpie::start(vec![reply(
        "deferred",
        "no_reusable_pattern",
        "Overlaps with FINDING-A-SUMMARY-SECRET.",
        None,
    )]);
    let gw1 = lina_core::model::Magpie::new(&magpie1.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let mut t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_791_000_000);
    let StepOutcome::Settled(r1) = learn::step_at(&s, &gw1, &agent, t).await.unwrap() else {
        panic!("expected deferred review");
    };
    eq!(r1.status, ReviewStatus::Deferred);
    assert!(r1.rationale.contains("FINDING-A-SUMMARY-SECRET"));
    assert!(user_prompt(&magpie1.requests()[0].body).contains("FINDING-A-SUMMARY-SECRET"));
    eq!(
        cnt!(
            o,
            "learning.review_spans WHERE review_id = $1 AND span_id = $2",
            r1.review_id,
            sp_a
        ),
        1
    );

    crate::forget::insert_turn_msg(
        &o,
        conv_a,
        "alpha",
        "running",
        "alpha:efd-forget-a",
        Some("person:owner"),
        &format!("Forget source:{src_a}."),
    )
    .await;
    let forget_a: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:efd-forget-a'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_a,
        &[TargetRef::Source(src_a)],
        Scope::Item,
    )
    .await
    .unwrap();

    // C/D evidence survived, AB finding is withdrawn, and the deferred review rationale is scrubbed.
    eq!(cnt!(o, "learning.evidence"), 2);
    let ab_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_ab
    );
    eq!(ab_status, "withdrawn");
    let (st1, rc1, rat1, find1): (String, String, String, Option<Value>) = {
        let r = o
            .query_one(
                "SELECT status, reason_code, rationale, finding FROM learning.reviews WHERE review_id = $1",
                &[&r1.review_id],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq!(st1, "deferred");
    eq!(rc1, "evidence_withdrawn");
    eq!(rat1, "");
    assert!(find1.is_none());

    // Part B: in-flight review queued by C/D sees EF finding summary; forgetting E mid-flight
    // discards the late reply with evidence_withdrawn.
    add_ev_with_spans(
        &s,
        "alpha",
        "efd-ev-c2",
        &conv_c.to_string(),
        &key_c,
        "sub:efd:c2",
        "C2",
        &[sp_c],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "efd-ev-d2",
            &conv_d.to_string(),
            &key_d,
            "sub:efd:d2",
            "D2",
            &[sp_d],
        )
        .await
    );
    let (release, gate) = mpsc::channel();
    let magpie2 = Magpie::start(vec![Reply::Gated(
        vec![
            json!({
                "outcome": "deferred",
                "reason_code": "no_reusable_pattern",
                "rationale": "Inflight saw FINDING-E-INFLIGHT-SECRET.",
                "finding": null,
            })
            .to_string(),
        ],
        gate,
    )]);
    let gw2 = lina_core::model::Magpie::new(&magpie2.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    t += COOLDOWN;
    let s_bg = s.clone();
    let agent_bg = agent.clone();
    let step_task = tokio::spawn(async move { learn::step_at(&s_bg, &gw2, &agent_bg, t).await });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while magpie2.requests().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "review request never reached mock gateway"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(user_prompt(&magpie2.requests()[0].body).contains("FINDING-E-INFLIGHT-SECRET"));

    crate::forget::insert_turn_msg(
        &o,
        conv_e,
        "alpha",
        "running",
        "alpha:efd-forget-e",
        Some("person:owner"),
        &format!("Forget source:{src_e}."),
    )
    .await;
    let forget_e: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:efd-forget-e'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_e,
        &[TargetRef::Source(src_e)],
        Scope::Item,
    )
    .await
    .unwrap();
    release.send(()).unwrap();

    let StepOutcome::Settled(r2) = step_task.await.unwrap().unwrap() else {
        panic!("expected settled inflight review");
    };
    eq!(r2.status, ReviewStatus::Deferred);
    eq!(r2.reason_code, "evidence_withdrawn");
    eq!(r2.rationale, "");
    assert!(r2.finding.is_none());
    let ef_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_ef
    );
    eq!(ef_status, "withdrawn");
    eq!(cnt!(o, "learning.evidence"), 4);
}

#[tokio::test]
async fn kept_review_rationale_quoting_existing_finding_is_scrubbed_across_edits_and_restores() {
    let db = db_init("learn_rationale_scrub", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");
    let conv_a = open_conv(&o, "alpha", "app").await;
    let conv_b = open_conv(&o, "alpha", "goal").await;
    let conv_c = open_conv(&o, "alpha", "goal").await;
    let conv_d = open_conv(&o, "alpha", "goal").await;

    let (_, src_a, sp_a, _) =
        seed_source_span(&o, &s, "alpha", conv_a, "krs-a", "Source A secret", 0, 15).await;
    let (_, _, sp_b, _) =
        seed_source_span(&o, &s, "alpha", conv_b, "krs-b", "Source B clean", 0, 14).await;
    let (_, _, sp_c, key_c) =
        seed_source_span(&o, &s, "alpha", conv_c, "krs-c", "Queue C clean", 0, 13).await;
    let (_, _, sp_d, key_d) =
        seed_source_span(&o, &s, "alpha", conv_d, "krs-d", "Queue D clean", 0, 13).await;

    let ab_passages = json!([
        {"id":"summary","field":"summary","text":"EXISTING-A-SECRET","by":"review","span_ids":[sp_a, sp_b]},
    ]);
    let fid_ab: Uuid = sc! { &s, "alpha", |tx| {
        Ok(tx.query_one(
            "SELECT finding_id FROM memory.save_finding('existing-krs-ab', NULL, 'AB finding', $1, NULL)",
            &[&ab_passages],
        ).await?.get(0))
    }};

    add_ev_with_spans(
        &s,
        "alpha",
        "krs-ev-c",
        &conv_c.to_string(),
        &key_c,
        "sub:krs:c",
        "C",
        &[sp_c],
    )
    .await;
    assert!(
        add_ev_with_spans(
            &s,
            "alpha",
            "krs-ev-d",
            &conv_d.to_string(),
            &key_d,
            "sub:krs:d",
            "D",
            &[sp_d],
        )
        .await
    );

    let magpie = Magpie::start(vec![reply(
        "kept",
        "pattern_kept",
        "Contrasts with EXISTING-A-SECRET.",
        Some(json!({
            "finding_key": "clean-cd-finding",
            "title": "Clean CD title",
            "summary": "Clean CD summary",
            "spans": [sp_c, sp_d],
        })),
    )]);
    let gw = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let StepOutcome::Settled(rec) = learn::step_at(
        &s,
        &gw,
        &agent,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_792_000_000),
    )
    .await
    .unwrap() else {
        panic!("expected kept review");
    };
    eq!(rec.status, ReviewStatus::Kept);
    let fid_cd: Uuid = q1!(
        o,
        "SELECT finding_id FROM memory.findings WHERE finding_key = 'clean-cd-finding'"
    );
    let v1_before = sc! { &s, "alpha", |tx| findings::read_version(tx, fid_cd, 1).await }.unwrap();
    assert!(v1_before.rationale.contains("EXISTING-A-SECRET"));

    // Owner edit v2 and restore v1 -> v3 both inherit v1's rationale passage.
    eq!(
        sc! { &s, "alpha", |tx| {
            findings::edit_passage(tx, fid_cd, 1, "step:1", "step", "Owner step").await
        }},
        EditOutcome::Edited { version: 2 }
    );
    eq!(
        sc! { &s, "alpha", |tx| findings::restore_version(tx, fid_cd, 1).await },
        RestoreOutcome::Restored { version: 3 }
    );

    crate::forget::insert_turn_msg(
        &o,
        conv_a,
        "alpha",
        "running",
        "alpha:krs-forget-a",
        Some("person:owner"),
        &format!("Forget source:{src_a}."),
    )
    .await;
    let forget_a: Uuid = q1!(
        o,
        "SELECT turn_id FROM talk.messages WHERE uid = 'alpha:krs-forget-a'"
    );
    forget::run(
        &s,
        None,
        &agent,
        forget_a,
        &[TargetRef::Source(src_a)],
        Scope::Item,
    )
    .await
    .unwrap();

    // AB finding and the review row are withdrawn; CD finding stays active without the rationale.
    let ab_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_ab
    );
    eq!(ab_status, "withdrawn");
    let (r_status, r_reason, r_rat, r_find): (String, String, String, Option<Value>) = {
        let r = o
            .query_one(
                "SELECT status, reason_code, rationale, finding FROM learning.reviews WHERE review_id = $1",
                &[&rec.review_id],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq!(r_status, "deferred");
    eq!(r_reason, "evidence_withdrawn");
    eq!(r_rat, "");
    assert!(r_find.is_none());

    let cd_status: String = q1!(
        o,
        "SELECT status FROM memory.findings WHERE finding_id = $1",
        fid_cd
    );
    eq!(cd_status, "active");
    for ver in 1..=3 {
        let fv = sc! { &s, "alpha", |tx| findings::read_version(tx, fid_cd, ver).await }.unwrap();
        eq!(fv.summary, "Clean CD summary");
        eq!(fv.rationale, "");
        assert!(!fv.passages.to_string().contains("EXISTING-A-SECRET"));
    }
    let diff12 = sc! { &s, "alpha", |tx| findings::diff_versions(tx, fid_cd, 1, 2).await }.unwrap();
    let diff23 = sc! { &s, "alpha", |tx| findings::diff_versions(tx, fid_cd, 2, 3).await }.unwrap();
    assert!(!diff12.to_string().contains("EXISTING-A-SECRET"));
    assert!(!diff23.to_string().contains("EXISTING-A-SECRET"));

    eq!(
        sc! { &s, "alpha", |tx| findings::restore_version(tx, fid_cd, 1).await },
        RestoreOutcome::Restored { version: 4 }
    );
    let v4 = sc! { &s, "alpha", |tx| findings::read_version(tx, fid_cd, 4).await }.unwrap();
    eq!(v4.rationale, "");
    assert!(!v4.passages.to_string().contains("EXISTING-A-SECRET"));
}
