//! Grants, row-level security, immutability, and goal-end trigger for `learning.*` (lina#154).

use tokio_postgres::error::SqlState;

use crate::*;

#[tokio::test]
async fn learning_tables_keep_agents_isolated_and_lock_shown_evidence() {
    let (db, owner) = open_owner("learning_rls_and_locks").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;

    let ev_id: i64 = one(
        &alpha,
        "INSERT INTO learning.evidence (kind, event_key, session_id, sources, subjects, summary)
         VALUES ('page_change', 'k1', 'sess-1', ARRAY['source:file:aaa'], ARRAY['org:acme'], 'Acme fact')
         RETURNING evidence_id",
        &[],
    )
    .await;
    let rev_id: uuid::Uuid = one(
        &alpha,
        "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
         VALUES ('deferred', 'no_reusable_pattern', '[]'::jsonb, 'nothing reusable', true)
         RETURNING review_id",
        &[],
    )
    .await;
    let rev2_id: uuid::Uuid = one(
        &alpha,
        "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
         VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'kept check', true)
         RETURNING review_id",
        &[],
    )
    .await;

    run(
        &alpha,
        "UPDATE learning.evidence SET shown_in_review_id = $1 WHERE evidence_id = $2",
        &[&rev_id, &ev_id],
    )
    .await;

    // Cross-agent isolation via RLS.
    check! {
        count_of(&beta, "SELECT count(*) FROM learning.evidence", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM learning.reviews", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM learning.review_queue", &[]).await => 0;
    }

    // Reviews are append-only; shown evidence cannot be reassigned or un-shown.
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE learning.reviews SET rationale = 'tampered'";
        "DELETE FROM learning.reviews";
        "DELETE FROM learning.evidence";
    }
    errs! {
        alpha.execute("UPDATE learning.evidence SET shown_in_review_id = $1 WHERE evidence_id = $2", &[&rev2_id, &ev_id]).await => SqlState::CHECK_VIOLATION;
        alpha.execute("UPDATE learning.evidence SET shown_in_review_id = NULL WHERE evidence_id = $1", &[&ev_id]).await => SqlState::CHECK_VIOLATION;
        alpha.execute("INSERT INTO learning.reviews (status, reason_code) VALUES ('unknown', 'x')", &[]).await => SqlState::CHECK_VIOLATION;
        alpha.execute("INSERT INTO learning.reviews (status, reason_code) VALUES ('deferred', '   ')", &[]).await => SqlState::CHECK_VIOLATION;
    }
}

#[tokio::test]
async fn goal_end_trigger_queues_review_only_after_two_independent_sessions() {
    let (_db, owner) = open_owner("learning_goal_end_trigger").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;

    let end_goal = async |who: &str, title: &str, area: &str, sha: &str| {
        let conv = uuid::Uuid::new_v4();
        let goal = uuid::Uuid::new_v4();
        let turn = uuid::Uuid::new_v4();
        let uid = format!("msg-{goal}");
        run(
            &owner,
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, $2, 'goal', 'Goal prompt')",
            &[&conv, &who],
        )
        .await;
        run(
            &owner,
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, area)
             VALUES ($1, $2, $3, $4, 'Do work', $5)",
            &[&goal, &who, &conv, &title, &area],
        )
        .await;
        run(
            &owner,
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, 'complete', 'test', 'medium')",
            &[&turn, &who, &conv],
        )
        .await;
        let msg_id: i64 = one(
            &owner,
            "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
             VALUES ($1, 'agent', $2, 'tool', 'body', $3, $4) RETURNING message_id",
            &[&uid, &who, &sha, &turn],
        )
        .await;
        run(
            &owner,
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ($1, $2, $3, 'file', $4, $5, 4, 'body')",
            &[&who, &turn, &msg_id, &title, &sha],
        )
        .await;
        run(
            &owner,
            "UPDATE goals.goals SET state = 'done', state_at = now() WHERE goal_id = $1",
            &[&goal],
        )
        .await;
    };

    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);
    let sha_c = "c".repeat(64);

    // Agent alpha: 1 session -> no review queued; 2nd session with overlapping subject -> still 0;
    // 3rd session with distinct source and non-overlapping subject -> queues 1 review.
    end_goal("alpha", "Goal 1", "billing", &sha_a).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'alpha'", &[]).await => 1;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'alpha'", &[]).await => 0;
    }

    end_goal("alpha", "Goal 2", "billing", &sha_b).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'alpha'", &[]).await => 2;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'alpha'", &[]).await => 0;
    }

    end_goal("alpha", "Goal 3", "onboarding", &sha_c).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'alpha'", &[]).await => 3;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'alpha' AND settled_at IS NULL", &[]).await => 1;
    }

    // Agent beta: 2 sessions on non-overlapping subjects citing the exact same source -> still 0;
    // 3rd session with a distinct source -> queues 1 review.
    end_goal("beta", "Goal B1", "billing", &sha_a).await;
    end_goal("beta", "Goal B2", "shipping", &sha_a).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'beta'", &[]).await => 2;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'beta'", &[]).await => 0;
    }

    end_goal("beta", "Goal B3", "onboarding", &sha_b).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'beta'", &[]).await => 3;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'beta' AND settled_at IS NULL", &[]).await => 1;
    }
}

#[tokio::test]
async fn has_independent_pair_aggregates_sources_and_subjects_per_session() {
    let (db, owner) = open_owner("learning_session_agg").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('gamma', 'test'), ('delta', 'test')",
    )
    .await;

    let gamma = agent(&db, "gamma").await;
    for (key, sess, src, subj) in [
        ("g1", "s1", "source:file:aaa", "org:alpha"),
        ("g2", "s1", "source:file:bbb", "org:beta"),
        ("g3", "s2", "source:file:bbb", "org:beta"),
        ("g4", "s2", "source:file:aaa", "org:alpha"),
    ] {
        run(
            &gamma,
            "INSERT INTO learning.evidence (kind, event_key, session_id, sources, subjects, summary)
             VALUES ('page_change', $1, $2, ARRAY[$3], ARRAY[$4], $1)",
            &[&key, &sess, &src, &subj],
        )
        .await;
    }
    let queued_gamma: bool = one(&gamma, "SELECT learning.maybe_queue_review()", &[]).await;
    assert!(
        !queued_gamma,
        "same citation set in different row orders must not queue"
    );
    check! {
        count_of(&gamma, "SELECT count(*) FROM learning.review_queue", &[]).await => 0;
    }

    let delta = agent(&db, "delta").await;
    for (key, sess, src, subj) in [
        ("d1", "s1", "source:file:1", "sub:a"),
        ("d2", "s1", "source:file:2", "sub:shared"),
        ("d3", "s2", "source:file:3", "sub:shared"),
        ("d4", "s2", "source:file:4", "sub:b"),
    ] {
        run(
            &delta,
            "INSERT INTO learning.evidence (kind, event_key, session_id, sources, subjects, summary)
             VALUES ('page_change', $1, $2, ARRAY[$3], ARRAY[$4], $1)",
            &[&key, &sess, &src, &subj],
        )
        .await;
    }
    let queued_delta: bool = one(&delta, "SELECT learning.maybe_queue_review()", &[]).await;
    assert!(
        !queued_delta,
        "subject overlap across rows of two sessions must not queue"
    );
    check! {
        count_of(&delta, "SELECT count(*) FROM learning.review_queue", &[]).await => 0;
    }

    run(
        &delta,
        "INSERT INTO learning.evidence (kind, event_key, session_id, sources, subjects, summary)
         VALUES ('page_change', 'd5', 's3', ARRAY['source:file:5'], ARRAY['sub:c'], 'd5')",
        &[],
    )
    .await;
    let queued_delta_after: bool = one(&delta, "SELECT learning.maybe_queue_review()", &[]).await;
    assert!(
        queued_delta_after,
        "a genuinely independent third session must queue"
    );
    check! {
        count_of(&delta, "SELECT count(*) FROM learning.review_queue WHERE settled_at IS NULL", &[]).await => 1;
    }
}

#[tokio::test]
async fn finish_review_enforces_agent_claim_and_preserves_withdrawal() {
    let (db, owner) = open_owner("learning_finish_review").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;
    let review_id = uuid::Uuid::new_v4();
    let claim = uuid::Uuid::new_v4();
    let wrong_claim = uuid::Uuid::new_v4();

    run(
        &alpha,
        "INSERT INTO learning.reviews (review_id, status, reason_code, evidence, rationale, reached_model, finished_at)
         VALUES ($1, 'failed', 'in_progress', '[{\"evidence_id\":1}]'::jsonb, '', true, NULL)",
        &[&review_id],
    )
    .await;
    let queue_id: i64 = one(
        &alpha,
        "INSERT INTO learning.review_queue (claim, attempt_review_id)
         VALUES ($1, $2) RETURNING queue_id",
        &[&claim, &review_id],
    )
    .await;

    // Cross-agent caller and wrong claim cannot finalize alpha's review.
    let cross_agent: Option<String> = beta
        .query_opt(
            "SELECT status FROM learning.finish_review($1, $2, $3, 'kept', 'pattern_kept', '[]'::jsonb, 'bad', NULL, now())",
            &[&queue_id, &claim, &review_id],
        )
        .await
        .unwrap()
        .map(|r| r.get(0));
    assert!(cross_agent.is_none());

    let bad_claim: Option<String> = alpha
        .query_opt(
            "SELECT status FROM learning.finish_review($1, $2, $3, 'kept', 'pattern_kept', '[]'::jsonb, 'bad', NULL, now())",
            &[&queue_id, &wrong_claim, &review_id],
        )
        .await
        .unwrap()
        .map(|r| r.get(0));
    assert!(bad_claim.is_none());

    // Simulate withdraw_reviews having rewritten the unfinished attempt before finish_review ran.
    run(
        &owner,
        "UPDATE learning.reviews
         SET status = 'deferred', reason_code = 'evidence_withdrawn', evidence = '[]'::jsonb, rationale = '', finding = NULL
         WHERE review_id = $1",
        &[&review_id],
    )
    .await;
    let row = alpha
        .query_one(
            "SELECT status, reason_code, evidence::text, rationale FROM learning.finish_review($1, $2, $3, 'kept', 'pattern_kept', '[{\"evidence_id\":1}]'::jsonb, 'late answer', '{\"title\":\"leak\"}'::jsonb, now())",
            &[&queue_id, &claim, &review_id],
        )
        .await
        .unwrap();
    let status: String = row.get(0);
    let reason: String = row.get(1);
    let ev: String = row.get(2);
    let rationale: String = row.get(3);
    assert_eq!(status, "deferred");
    assert_eq!(reason, "evidence_withdrawn");
    assert_eq!(ev, "[]");
    assert_eq!(rationale, "");

    // Already-finished review cannot be overwritten by a replay.
    let replay: Option<String> = alpha
        .query_opt(
            "SELECT status FROM learning.finish_review($1, $2, $3, 'kept', 'pattern_kept', '[]'::jsonb, 'replay', NULL, now())",
            &[&queue_id, &claim, &review_id],
        )
        .await
        .unwrap()
        .map(|r| r.get(0));
    assert!(replay.is_none());
}

#[tokio::test]
async fn finding_tables_isolate_agents_revoke_direct_writes_and_require_two_sources() {
    let (db, owner) = open_owner("learning_findings_rls").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;

    let conv = uuid::Uuid::new_v4();
    let turn = uuid::Uuid::new_v4();
    run(
        &owner,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', '')",
        &[&conv],
    )
    .await;
    run(
        &owner,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test', 'medium')",
        &[&turn, &conv],
    )
    .await;
    let msg_id: i64 = one(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
         VALUES ('m-find', 'agent', 'alpha', 'tool', 'src', 'h0', $1) RETURNING message_id",
        &[&turn],
    )
    .await;

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;

    // Seed two distinct sources and three spans (two on source 1, one on source 2).
    let body1 = "Alpha span one. Alpha span two.";
    let body2 = "Beta span one.";
    let sha1 = {
        use sha2::{Digest as _, Sha256};
        base16ct::lower::encode_string(&Sha256::digest(body1.as_bytes()))
    };
    let sha2 = {
        use sha2::{Digest as _, Sha256};
        base16ct::lower::encode_string(&Sha256::digest(body2.as_bytes()))
    };
    let s1: i64 = one(
        &owner,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('alpha', $1, $2, 'file', 's1', $3, $4, $5) RETURNING source_id",
        &[&turn, &msg_id, &sha1, &(body1.len() as i64), &body1],
    )
    .await;
    let s2: i64 = one(
        &owner,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('alpha', $1, $2, 'file', 's2', $3, $4, $5) RETURNING source_id",
        &[&turn, &msg_id, &sha2, &(body2.len() as i64), &body2],
    )
    .await;
    let sp1a: i64 = one(&alpha, "SELECT memory.add_span($1, 0, 15)", &[&s1]).await;
    let sp1b: i64 = one(&alpha, "SELECT memory.add_span($1, 16, 31)", &[&s1]).await;
    let sp2: i64 = one(&alpha, "SELECT memory.add_span($1, 0, 14)", &[&s2]).await;

    // 1 span or 2 spans from the same source must be refused.
    let one_span = serde_json::json!([{"id":"summary","field":"summary","text":"Check totals","by":"review","span_ids":[sp1a]}]);
    let same_source = serde_json::json!([{"id":"summary","field":"summary","text":"Check totals","by":"review","span_ids":[sp1a, sp1b]}]);
    let two_sources = serde_json::json!([{"id":"summary","field":"summary","text":"Check totals","by":"review","span_ids":[sp1a, sp2]}]);

    let r_one: String = one(
        &alpha,
        "SELECT outcome FROM memory.save_finding('check-totals', NULL, 'Check totals', $1, NULL)",
        &[&one_span],
    )
    .await;
    let r_same: String = one(
        &alpha,
        "SELECT outcome FROM memory.save_finding('check-totals', NULL, 'Check totals', $1, NULL)",
        &[&same_source],
    )
    .await;
    assert_eq!(r_one, "insufficient_spans");
    assert_eq!(r_same, "insufficient_spans");

    let saved = alpha
        .query_one(
            "SELECT outcome, finding_id, version FROM memory.save_finding('check-totals', NULL, 'Check totals', $1, NULL)",
            &[&two_sources],
        )
        .await
        .unwrap();
    let fid: uuid::Uuid = saved.get(1);
    assert_eq!(saved.get::<_, String>(0), "saved");
    assert_eq!(saved.get::<_, i32>(2), 1);

    let rev_id: uuid::Uuid = one(
        &alpha,
        "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
         VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'ok', true) RETURNING review_id",
        &[],
    )
    .await;
    run(
        &alpha,
        "SELECT * FROM learning.upsert_proposal($1, 'branch_pr', 'org/repo', 'library/skills/check/SKILL.md', false, 'Add check', 'body', $2, $3)",
        &[&fid, &rev_id, &vec![sp1a, sp2]],
    )
    .await;
    run(
        &alpha,
        "SELECT learning.offer_custom_skill($1, 1, $2, 'check-totals', 'Personal check')",
        &[&fid, &rev_id],
    )
    .await;

    // Cross-agent RLS hides every finding, version, span link, proposal, and skill offer.
    check! {
        count_of(&beta, "SELECT count(*) FROM memory.findings", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM memory.finding_versions", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM memory.finding_version_spans", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM learning.proposals", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM learning.custom_skill_offers", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM memory.read_finding_version($1, 1)", &[&fid]).await => 0;
    }
    let beta_diff: Option<serde_json::Value> = beta
        .query_one("SELECT memory.diff_finding_versions($1, 1, 1)", &[&fid])
        .await
        .unwrap()
        .get(0);
    assert!(beta_diff.is_none());

    // Direct writes are revoked from lina_app on all five new tables.
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.findings (finding_key) VALUES ('x')";
        "UPDATE memory.findings SET current_version = 9";
        "DELETE FROM memory.findings";
        "DELETE FROM memory.finding_versions";
        "DELETE FROM learning.proposals";
        "DELETE FROM learning.custom_skill_offers";
    }
}

#[tokio::test]
async fn finding_delivery_reads_holder_isolation_forgetting_and_retirement_invariants() {
    let (db, owner) = open_owner("learning_delivery_156").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;
    let other_pid: i64 = one(
        &owner,
        "INSERT INTO memory.people (name, owner) VALUES ('Guest', false) RETURNING person_id",
        &[],
    )
    .await;
    let other_holder = format!("roster:{other_pid}");
    let conv: uuid::Uuid = one(
        &owner,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES (gen_random_uuid(), 'alpha', 'app', 'Prompt') RETURNING conversation_id",
        &[],
    )
    .await;
    let turn: uuid::Uuid = one(
        &owner,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES (gen_random_uuid(), 'alpha', $1, 'complete', 'test', 'medium') RETURNING turn_id",
        &[&conv],
    )
    .await;
    let m1: i64 = one(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, grade, content, content_sha256, turn_id)
         VALUES ('alpha:src-1', 'agent', 'alpha', 'user', 'owner', 'owner', 'invoice totals mismatch draft', 's1', $1)
         RETURNING message_id",
        &[&turn],
    )
    .await;
    let m2: i64 = one(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, grade, content, content_sha256, turn_id)
         VALUES ('alpha:src-2', 'agent', 'alpha', 'user', 'owner', 'owner', 'shipment totals check report', 's2', $1)
         RETURNING message_id",
        &[&turn],
    )
    .await;
    run(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, grade, content, content_sha256, turn_id)
         VALUES ('alpha:ext-stop', 'agent', 'alpha', 'user', 'outside', 'external', 'stop it', 'e1', $1),
                ('alpha:owner-stop', 'agent', 'alpha', 'user', 'owner', 'owner', 'stop using totals check', 'o1', $1)",
        &[&turn],
    )
    .await;

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;
    let s1: i64 = one(
        &alpha,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('alpha', $1, $2, 'file', 'inv.txt', encode(sha256('invoice totals mismatch draft'::bytea), 'hex'), 29, 'invoice totals mismatch draft')
         RETURNING source_id",
        &[&turn, &m1],
    )
    .await;
    let s2: i64 = one(
        &alpha,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('alpha', $1, $2, 'file', 'ship.txt', encode(sha256('shipment totals check report'::bytea), 'hex'), 28, 'shipment totals check report')
         RETURNING source_id",
        &[&turn, &m2],
    )
    .await;
    let sp1: i64 = one(&alpha, "SELECT memory.add_span($1, 0, 29)", &[&s1]).await;
    let sp2: i64 = one(&alpha, "SELECT memory.add_span($1, 0, 28)", &[&s2]).await;

    let passages = serde_json::json!([
        {"id": "summary", "field": "summary", "text": "Reconcile totals against source lines.", "by": "review", "span_ids": [sp1, sp2]}
    ]);
    let saved = alpha
        .query_one(
            "SELECT outcome, finding_id, version FROM memory.save_finding('reconcile-totals', NULL, 'Reconcile totals', $1, NULL)",
            &[&passages],
        )
        .await
        .unwrap();
    let fid: uuid::Uuid = saved.get(1);
    assert_eq!(saved.get::<_, String>(0), "saved");

    let rev_id: uuid::Uuid = one(
        &alpha,
        "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
         VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'ok', true) RETURNING review_id",
        &[],
    )
    .await;
    let todo_id: uuid::Uuid = one(
        &owner,
        "INSERT INTO goals.todos (todo_id, keeper, what, opened_by, state, material)
         VALUES (gen_random_uuid(), 'alpha', 'Post proposal', 'agent', 'open', 'secret draft')
         RETURNING todo_id",
        &[],
    )
    .await;
    let prop_id: uuid::Uuid = one(
        &alpha,
        "SELECT proposal_id FROM learning.upsert_proposal($1, 'public_issue', 'lina-system/lina', NULL, true, 'Add reconcile check', 'body', $2, $3)",
        &[&fid, &rev_id, &vec![sp1, sp2]],
    )
    .await;
    let attached: bool = one(
        &alpha,
        "SELECT learning.attach_proposal_card($1, $2)",
        &[&prop_id, &todo_id],
    )
    .await;
    assert!(attached);
    let offer_id: Option<uuid::Uuid> = one(
        &alpha,
        "SELECT learning.offer_custom_skill($1, 1, $2, 'reconcile-totals', 'Personal reconcile')",
        &[&fid, &rev_id],
    )
    .await;
    assert!(offer_id.is_some());

    // Search, open, and memory.reads work for alpha's owner holder and stay invisible to beta and Guest.
    check! {
        count_of(&alpha, "SELECT count(*) FROM memory.search_findings(ARRAY['reconcile'], 5, false)", &[]).await => 1;
        count_of(&alpha, "SELECT count(*) FROM memory.open_finding($1, NULL)", &[&fid]).await => 1;
        count_of(&beta, "SELECT count(*) FROM memory.search_findings(ARRAY['reconcile'], 5, true)", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM memory.open_finding($1, NULL)", &[&fid]).await => 0;
    }
    exec(&alpha, "BEGIN").await;
    run(
        &alpha,
        "SELECT set_config('lina.holder', $1, true)",
        &[&other_holder],
    )
    .await;
    assert_eq!(
        count_of(
            &alpha,
            "SELECT count(*) FROM memory.search_findings(ARRAY['reconcile'], 5, true)",
            &[]
        )
        .await,
        0
    );
    assert_eq!(
        count_of(
            &alpha,
            "SELECT count(*) FROM memory.open_finding($1, NULL)",
            &[&fid]
        )
        .await,
        0
    );
    assert!(
        !one::<bool>(
            &alpha,
            "SELECT memory.retire_finding($1, 'alpha:owner-stop')",
            &[&fid]
        )
        .await
    );
    exec(&alpha, "COMMIT").await;

    run(
        &alpha,
        "INSERT INTO memory.reads (turn_id, via, finding_id, finding_version) VALUES ($1, 'briefing', $2, 1), ($1, 'search', $2, 1), ($1, 'open', $2, 1)",
        &[&turn, &fid],
    )
    .await;
    let frozen: Vec<i64> = one(
        &alpha,
        "SELECT finding_spans FROM memory.reads WHERE turn_id = $1 AND via = 'briefing' AND finding_id = $2",
        &[&turn, &fid],
    )
    .await;
    assert_eq!(frozen, vec![sp1, sp2]);
    assert_eq!(
        count_of(
            &alpha,
            "SELECT count(*) FROM memory.received_spans($1) WHERE via = 'briefing'",
            &[&turn]
        )
        .await,
        2
    );

    // Non-owner message cannot retire; live owner message retires and retracts proposal/card/offer.
    assert!(
        !one::<bool>(
            &alpha,
            "SELECT memory.retire_finding($1, 'alpha:ext-stop')",
            &[&fid]
        )
        .await
    );
    assert!(
        !one::<bool>(
            &alpha,
            "SELECT memory.retire_finding($1, 'alpha:does-not-exist')",
            &[&fid]
        )
        .await
    );
    assert!(
        one::<bool>(
            &alpha,
            "SELECT memory.retire_finding($1, 'alpha:owner-stop')",
            &[&fid]
        )
        .await
    );
    assert!(
        !one::<bool>(
            &alpha,
            "SELECT memory.retire_finding($1, 'alpha:owner-stop')",
            &[&fid]
        )
        .await
    );

    // Retired finding is gone from search/open/active listing, proposal & card & offer are withdrawn.
    check! {
        count_of(&alpha, "SELECT count(*) FROM memory.search_findings(ARRAY['reconcile'], 5, true)", &[]).await => 0;
        count_of(&alpha, "SELECT count(*) FROM memory.open_finding($1, NULL)", &[&fid]).await => 0;
        count_of(&alpha, "SELECT count(*) FROM learning.proposals WHERE finding_id = $1 AND state = 'withdrawn' AND title = '' AND body = ''", &[&fid]).await => 1;
        count_of(&alpha, "SELECT count(*) FROM learning.custom_skill_offers WHERE finding_id = $1 AND state = 'withdrawn' AND name = ''", &[&fid]).await => 1;
        count_of(&owner, "SELECT count(*) FROM goals.todos WHERE todo_id = $1 AND state = 'done' AND answer = 'withdrawn' AND material = ''", &[&todo_id]).await => 1;
    }

    // Cannot re-save, refine, edit, revert, restore, re-propose, re-offer, or insert a new read.
    let res_new: String = one(
        &alpha,
        "SELECT outcome FROM memory.save_finding('reconcile-totals', NULL, 'Reconcile totals again', $1, NULL)",
        &[&passages],
    )
    .await;
    let res_ref: String = one(
        &alpha,
        "SELECT outcome FROM memory.save_finding('reconcile-totals', NULL, 'Reconcile totals v2', $1, 1)",
        &[&passages],
    )
    .await;
    let res_edit: String = one(
        &alpha,
        "SELECT outcome FROM memory.edit_finding_passage($1, 1, 'summary', 'summary', 'New owner text')",
        &[&fid],
    )
    .await;
    let res_revert: String = one(
        &alpha,
        "SELECT outcome FROM memory.revert_finding_passage($1, 1, 'summary')",
        &[&fid],
    )
    .await;
    let res_restore: String = one(
        &alpha,
        "SELECT outcome FROM memory.restore_finding_version($1, 1)",
        &[&fid],
    )
    .await;
    let prop_state: String = one(
        &alpha,
        "SELECT state FROM learning.upsert_proposal($1, 'branch_pr', 'org/repo', 'library/skills/r/SKILL.md', false, 'Again', 'body', $2, $3)",
        &[&fid, &rev_id, &vec![sp1, sp2]],
    )
    .await;
    let reoffer: Option<uuid::Uuid> = one(
        &alpha,
        "SELECT learning.offer_custom_skill($1, 1, $2, 'reconcile-totals', 'Again')",
        &[&fid, &rev_id],
    )
    .await;
    assert_eq!(res_new, "retired");
    assert_eq!(res_ref, "retired");
    assert_eq!(res_edit, "retired");
    assert_eq!(res_revert, "retired");
    assert_eq!(res_restore, "retired");
    assert_eq!(prop_state, "retired");
    assert!(reoffer.is_none());

    errs! {
        alpha.execute(
            "INSERT INTO memory.reads (turn_id, via, finding_id, finding_version) VALUES ($1, 'open', $2, 1)",
            &[&turn, &fid],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
    }

    // Forgetting a backing source message clears existing memory.reads rows for that finding.
    run(
        &owner,
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&m1],
    )
    .await;
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.reads WHERE finding_id = $1",
            &[&fid]
        )
        .await,
        0
    );

    // Deleting a v1 backing span scrubs finding_key to withdrawn:<id>, yet the retirement hash still
    // blocks re-saving the same key with fresh evidence.
    run(
        &owner,
        "DELETE FROM memory.spans WHERE span_id = $1",
        &[&sp1],
    )
    .await;
    let scrubbed_key: String = one(
        &owner,
        "SELECT finding_key FROM memory.findings WHERE finding_id = $1",
        &[&fid],
    )
    .await;
    assert_eq!(scrubbed_key, format!("withdrawn:{fid}"));
    let m3: i64 = one(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, grade, content, content_sha256, turn_id)
         VALUES ('alpha:src-3', 'agent', 'alpha', 'user', 'owner', 'owner', 'fresh invoice evidence A', 's3', $1)
         RETURNING message_id",
        &[&turn],
    )
    .await;
    let m4: i64 = one(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, grade, content, content_sha256, turn_id)
         VALUES ('alpha:src-4', 'agent', 'alpha', 'user', 'owner', 'owner', 'fresh shipment evidence B', 's4', $1)
         RETURNING message_id",
        &[&turn],
    )
    .await;
    let s3: i64 = one(
        &alpha,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('alpha', $1, $2, 'file', 'inv2.txt', encode(sha256('fresh invoice evidence A'::bytea), 'hex'), 24, 'fresh invoice evidence A')
         RETURNING source_id",
        &[&turn, &m3],
    )
    .await;
    let s4: i64 = one(
        &alpha,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('alpha', $1, $2, 'file', 'ship2.txt', encode(sha256('fresh shipment evidence B'::bytea), 'hex'), 25, 'fresh shipment evidence B')
         RETURNING source_id",
        &[&turn, &m4],
    )
    .await;
    let sp3: i64 = one(&alpha, "SELECT memory.add_span($1, 0, 24)", &[&s3]).await;
    let sp4: i64 = one(&alpha, "SELECT memory.add_span($1, 0, 25)", &[&s4]).await;
    let fresh_passages = serde_json::json!([
        {"id": "summary", "field": "summary", "text": "Reconcile totals again with fresh evidence.", "by": "review", "span_ids": [sp3, sp4]}
    ]);
    let after_withdraw: String = one(
        &alpha,
        "SELECT outcome FROM memory.save_finding('reconcile-totals', NULL, 'Reconcile totals', $1, NULL)",
        &[&fresh_passages],
    )
    .await;
    assert_eq!(after_withdraw, "retired");
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.findings WHERE agent_id = 'alpha' AND status = 'active'",
            &[]
        )
        .await,
        0
    );
}
