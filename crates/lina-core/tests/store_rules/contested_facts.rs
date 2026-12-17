//! Contested facts and subject-key reconciliation (migration 0292, lina#152):
//! - Lines on the same page with the same subject key and different values reconcile by date:
//!   clearly ordered dates end the earlier line with `superseded`; the same date marks both `contested`,
//!   each pointing to the other.
//! - `memory.line_trust_evidence` returns grade, source standing, publication date, and independent source count
//!   under the caller's agent scope.
//! - A disagreement opens no to-do in `goals.todos`, on the person's own ground or elsewhere.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

async fn said(o: &Client, uid: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256)
             VALUES ($1, 'agent', 'alpha', 'agent', 'user', 'owner', 'owner statement', 'x')
             RETURNING message_id";
    one(o, q, &[&uid]).await
}

async fn outside(o: &Client, uid: &str, conv: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id)
             VALUES ($1, 'messages', 'agents', 'user', 'outside statement', 'x', $2)
             RETURNING message_id";
    one(o, q, &[&uid, &conv]).await
}

async fn seed_source_span(
    o: &Client,
    agent_id: &str,
    uid: &str,
    origin: &str,
    standing: Option<&str>,
    published_on: Option<&str>,
    body: &str,
) -> i64 {
    let sql = "WITH existing AS (
                   SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'
               ),
               ins AS (
                   INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                   SELECT gen_random_uuid(), $1, 'app', 'x'
                   WHERE NOT EXISTS (SELECT 1 FROM existing)
                   RETURNING conversation_id
               ),
               c AS (
                   SELECT conversation_id FROM existing
                   UNION ALL
                   SELECT conversation_id FROM ins
               ),
               t AS (
                   INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                   SELECT gen_random_uuid(), $1, conversation_id, 'complete', 'm', 'medium' FROM c RETURNING turn_id
               ),
               m AS (
                   INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
                   SELECT $2, 'agent', $1, 'tool', 'result', 'x', turn_id FROM t RETURNING turn_id, message_id
               ),
               s AS (
                   INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
                   SELECT $1, m.turn_id, m.message_id, 'web_page', $3, $4,
                          encode(sha256(convert_to($6, 'UTF8')), 'hex'), octet_length($6), $6, $5::text::date
                   FROM m RETURNING source_id
               )
               INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
               SELECT s.source_id, $1, 0, char_length($6), encode(sha256(convert_to($6, 'UTF8')), 'hex')
               FROM s RETURNING span_id";
    one(
        o,
        sql,
        &[&agent_id, &uid, &standing, &origin, &published_on, &body],
    )
    .await
}

#[tokio::test]
async fn ordered_dates_on_same_page_and_subject_key_end_earlier_line_as_superseded() {
    let (_db, o) = open_owner("contested_superseded").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Acme Corp', '{}', false, true)",
        &[],
    )
    .await;
    let other_page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Beta Corp', '{}', false, true)",
        &[],
    )
    .await;
    let m1 = outside(&o, "m:1", "conv:1").await;
    let m2 = outside(&o, "m:2", "conv:2").await;
    let m3 = outside(&o, "m:3", "conv:3").await;
    let m4 = outside(&o, "m:4", "conv:4").await;

    // Chronological arrival: older first, then newer ends the older line as superseded.
    let older: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-01'::date, 'Acme Q1 revenue was 100M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m1],
    )
    .await;
    let newer: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Acme Q1 revenue was 120M USD.', ARRAY[$2::bigint], '{}', 'used', 'Q1_REVENUE')",
        &[&page, &m2],
    )
    .await;

    let (old_state, old_reason, old_with): (String, Option<String>, Option<i64>) = r3(
        &o,
        "SELECT state, end_reason, contested_with FROM memory.lines WHERE line_id = $1",
        &[&older],
    )
    .await;
    let (new_state, new_reason, new_with): (String, Option<String>, Option<i64>) = r3(
        &o,
        "SELECT state, end_reason, contested_with FROM memory.lines WHERE line_id = $1",
        &[&newer],
    )
    .await;
    check! {
        (old_state, old_reason, old_with) => ("ended".into(), Some("superseded".into()), None);
        (new_state, new_reason, new_with) => ("current".into(), None, None);
    }
    let ended_events: i64 = count_of(
        &o,
        "SELECT count(*) FROM memory.line_events WHERE line_id = $1 AND kind = 'ended' AND reason = 'superseded'",
        &[&older],
    )
    .await;
    assert_eq!(ended_events, 1);

    // Reverse arrival: an even older line arriving later ends immediately as superseded.
    let late_older: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-03-15'::date, 'Acme Q1 revenue was 95M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m3],
    )
    .await;
    let (late_state, late_reason): (String, Option<String>) = r2(
        &o,
        "SELECT state, end_reason FROM memory.lines WHERE line_id = $1",
        &[&late_older],
    )
    .await;
    check! {
        (late_state, late_reason) => ("ended".into(), Some("superseded".into()));
    }

    // Different subject key on the same page and same subject key on a different page stay current.
    let diff_key: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-20'::date, 'Acme headcount is 400.', ARRAY[$2::bigint], '{}', 'used', 'headcount')",
        &[&page, &m4],
    )
    .await;
    let diff_page: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-20'::date, 'Beta Q1 revenue was 50M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&other_page, &m4],
    )
    .await;
    for id in [newer, diff_key, diff_page] {
        let state: String = one(
            &o,
            "SELECT state FROM memory.lines WHERE line_id = $1",
            &[&id],
        )
        .await;
        assert_eq!(state, "current");
    }
}

#[tokio::test]
async fn same_date_different_values_mark_both_contested_and_expose_trust_evidence() {
    let (_db, o) = open_owner("contested_same_date").await;
    _db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    _db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let a = agent(&_db, "alpha").await;
    let b = agent(&_db, "beta").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let filing_span = seed_source_span(
        &o,
        "alpha",
        "alpha:filing",
        "https://sec.example.org/filings/harborline-q1",
        Some("official"),
        Some("2026-04-15"),
        "Harborline Q1 revenue was 42 million USD.",
    )
    .await;
    let article_span = seed_source_span(
        &o,
        "alpha",
        "alpha:article",
        "https://news.example.org/harborline-q1",
        Some("secondary"),
        Some("2026-04-15"),
        "Harborline Q1 revenue was 38 million USD.",
    )
    .await;

    let filing_line: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 42 million USD.', '{}', ARRAY[$2::bigint], 'used', 'q1_revenue')",
        &[&page, &filing_span],
    )
    .await;
    let article_line: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 38 million USD.', '{}', ARRAY[$2::bigint], 'used', 'q1_revenue')",
        &[&page, &article_span],
    )
    .await;

    let (f_state, f_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&filing_line],
    )
    .await;
    let (a_state, a_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&article_line],
    )
    .await;
    check! {
        (f_state, f_with) => ("contested".into(), Some(article_line));
        (a_state, a_with) => ("contested".into(), Some(filing_line));
    }

    let contested_events: i64 = count_of(
        &o,
        "SELECT count(*) FROM memory.line_events WHERE line_id IN ($1, $2) AND kind = 'contested'",
        &[&filing_line, &article_line],
    )
    .await;
    assert_eq!(contested_events, 2);

    let rows = a
        .query(
            "SELECT line_id, grade, standing, published_on::text, independent_sources
             FROM memory.line_trust_evidence($1) ORDER BY line_id",
            &[&vec![filing_line, article_line]],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get::<_, i64>(0), filing_line);
    assert_eq!(rows[0].get::<_, String>(1), "external");
    assert_eq!(
        rows[0].get::<_, Option<String>>(2).as_deref(),
        Some("official")
    );
    assert_eq!(
        rows[0].get::<_, Option<String>>(3).as_deref(),
        Some("2026-04-15")
    );
    assert_eq!(rows[0].get::<_, i64>(4), 1);
    assert_eq!(rows[1].get::<_, i64>(0), article_line);
    assert_eq!(
        rows[1].get::<_, Option<String>>(2).as_deref(),
        Some("secondary")
    );

    // RLS: beta cannot inspect a private page line of alpha via line_trust_evidence.
    let own_page: String = one(&a, "SELECT memory.page_of('person:owner', true)", &[]).await;
    let msg = said(&o, "alpha:priv").await;
    let priv_line: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Private note.', ARRAY[$2::bigint], '{}', 'used', 'priv')",
        &[&own_page, &msg],
    )
    .await;
    let beta_seen = b
        .query(
            "SELECT line_id FROM memory.line_trust_evidence($1)",
            &[&vec![priv_line]],
        )
        .await
        .unwrap();
    assert!(beta_seen.is_empty());
}

#[tokio::test]
async fn protected_owner_line_is_not_superseded_by_external_line() {
    let (_db, o) = open_owner("contested_owner_guard").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(&a, "SELECT memory.page_of('person:owner', false)", &[]).await;
    let owner_line: i64 = one(
        &o,
        "INSERT INTO memory.lines (page_slug, at, grade, text, subject_key)
         VALUES ($1, '2026-04-01', 'owner', 'Monthly rent is 2,000 USD.', 'monthly_rent')
         RETURNING line_id",
        &[&page],
    )
    .await;
    let ext = outside(&o, "ext:rent", "conv:rent").await;
    let _new_line: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Monthly rent is 2,500 USD.', ARRAY[$2::bigint], '{}', 'used', 'monthly_rent')",
        &[&page, &ext],
    )
    .await;
    let state: String = one(
        &o,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        &[&owner_line],
    )
    .await;
    assert_eq!(state, "current");
    let refused: i64 = count_of(
        &o,
        "SELECT count(*) FROM memory.line_events WHERE line_id = $1 AND kind = 'refused' AND reason = 'owner_line'",
        &[&owner_line],
    )
    .await;
    assert_eq!(refused, 1);
}

#[tokio::test]
async fn disagreement_opens_no_todo_on_persons_ground_or_elsewhere() {
    let (_db, o) = open_owner("contested_no_todo").await;
    let a = agent(&_db, "alpha").await;

    // 1. Disagreement on the person's own ground (money / contract / decision on person:owner).
    let person_page: String = one(&a, "SELECT memory.page_of('person:owner', false)", &[]).await;
    let s1 = said(&o, "alpha:contract1").await;
    let s2 = said(&o, "alpha:contract2").await;
    let (_, c1): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'The retainer contract cap is 12,000 USD.', $2, NULL, NULL, 'retainer_cap')",
        &[&person_page, &s1],
    )
    .await;
    let (_, c2): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'The retainer contract cap is 15,000 USD.', $2, NULL, NULL, 'retainer_cap')",
        &[&person_page, &s2],
    )
    .await;
    let st1: String = one(
        &o,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        &[&c1],
    )
    .await;
    let st2: String = one(
        &o,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        &[&c2],
    )
    .await;
    check! { (st1, st2) => ("contested".into(), "contested".into()); }

    // 2. Disagreement on an organization page (outside the person's own ground).
    let org_page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Northwind', '{}', false, true)",
        &[],
    )
    .await;
    let e1 = outside(&o, "ext:nw1", "conv:nw1").await;
    let e2 = outside(&o, "ext:nw2", "conv:nw2").await;
    let n1: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Northwind ships 500 units per month.', ARRAY[$2::bigint], '{}', 'used', 'monthly_units')",
        &[&org_page, &e1],
    )
    .await;
    let n2: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Northwind ships 650 units per month.', ARRAY[$2::bigint], '{}', 'used', 'monthly_units')",
        &[&org_page, &e2],
    )
    .await;
    let nst1: String = one(
        &o,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        &[&n1],
    )
    .await;
    let nst2: String = one(
        &o,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        &[&n2],
    )
    .await;
    check! { (nst1, nst2) => ("contested".into(), "contested".into()); }

    // Neither disagreement opens any to-do.
    let todos: i64 = count_of(&o, "SELECT count(*) FROM goals.todos", &[]).await;
    assert_eq!(todos, 0);
}

#[tokio::test]
async fn three_same_date_values_all_stay_contested_and_later_date_supersedes_contested_group() {
    let (_db, o) = open_owner("contested_three_way").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "m3:1", "conv3:1").await;
    let m2 = outside(&o, "m3:2", "conv3:2").await;
    let m3 = outside(&o, "m3:3", "conv3:3").await;
    let m4 = outside(&o, "m3:4", "conv3:4").await;

    let l1: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m1],
    )
    .await;
    let l2: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m2],
    )
    .await;
    let l3: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 40M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m3],
    )
    .await;

    // All three same-date values stay contested (none left current) and preserve valid links.
    for id in [l1, l2, l3] {
        let (state, with): (String, Option<i64>) = r2(
            &o,
            "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
            &[&id],
        )
        .await;
        assert_eq!(state, "contested", "line {id} must be contested");
        let partner = with.expect("contested line must have contested_with");
        assert_ne!(partner, id);
        assert!([l1, l2, l3].contains(&partner));
    }
    let contested_events: i64 = count_of(
        &o,
        "SELECT count(*) FROM memory.line_events WHERE line_id IN ($1, $2, $3) AND kind = 'contested'",
        &[&l1, &l2, &l3],
    )
    .await;
    assert_eq!(contested_events, 3);

    // A later-dated value supersedes the entire earlier contested group.
    let newer: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-20'::date, 'Harborline Q1 revenue was 45M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m4],
    )
    .await;
    for id in [l1, l2, l3] {
        let (state, reason, with): (String, Option<String>, Option<i64>) = r3(
            &o,
            "SELECT state, end_reason, contested_with FROM memory.lines WHERE line_id = $1",
            &[&id],
        )
        .await;
        check! {
            (state, reason, with) => ("ended".into(), Some("superseded".into()), None);
        }
    }
    let (new_state, new_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&newer],
    )
    .await;
    check! {
        (new_state, new_with) => ("current".into(), None);
    }
}

#[tokio::test]
async fn later_dated_repeat_of_contested_value_advances_date_and_supersedes_rival() {
    let (_db, o) = open_owner("contested_repeat_supersede").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "mr:1", "convr:1").await;
    let m2 = outside(&o, "mr:2", "convr:2").await;
    let m3 = outside(&o, "mr:3", "convr:3").await;

    let line_a: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m1],
    )
    .await;
    let line_b: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m2],
    )
    .await;

    let (sa, wa): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_a],
    )
    .await;
    let (sb, wb): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_b],
    )
    .await;
    check! {
        (sa, wa) => ("contested".into(), Some(line_b));
        (sb, wb) => ("contested".into(), Some(line_a));
    }

    // Later-dated write repeating A inserts a newer row at D2, preserves A's original D1 date,
    // and supersedes both A and B.
    let line_a2: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-20'::date, 'Harborline Q1 revenue was 42M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m3],
    )
    .await;
    assert_ne!(line_a2, line_a);

    let (a_state, a_at, a_reason): (String, String, Option<String>) = r3(
        &o,
        "SELECT state, at::text, end_reason FROM memory.lines WHERE line_id = $1",
        &[&line_a],
    )
    .await;
    let (b_state, b_reason, b_with): (String, Option<String>, Option<i64>) = r3(
        &o,
        "SELECT state, end_reason, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_b],
    )
    .await;
    let (a2_state, a2_at, a2_with): (String, String, Option<i64>) = r3(
        &o,
        "SELECT state, at::text, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_a2],
    )
    .await;
    check! {
        (a_state, a_at, a_reason) => ("ended".into(), "2026-04-15".into(), Some("superseded".into()));
        (b_state, b_reason, b_with) => ("ended".into(), Some("superseded".into()), None);
        (a2_state, a2_at, a2_with) => ("current".into(), "2026-04-20".into(), None);
    }
}

#[tokio::test]
async fn intermediate_conflicting_value_after_newer_repeat_is_superseded() {
    let (_db, o) = open_owner("contested_repeat_intermediate").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "mi:1", "convi:1").await;
    let m2 = outside(&o, "mi:2", "convi:2").await;
    let m3 = outside(&o, "mi:3", "convi:3").await;

    // A written on D1, repeated on D3 (> D1) -> newer row A2 at D3 supersedes A (D1 preserved).
    let line_a: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-01'::date, 'Harborline Q1 revenue was 42M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m1],
    )
    .await;
    let line_a2: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-20'::date, 'Harborline Q1 revenue was 42M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m2],
    )
    .await;
    assert_ne!(line_a2, line_a);

    // Conflicting B arrives on intermediate D2 (D1 < D2 < D3): superseded by A2's D3 date.
    let line_b: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-10'::date, 'Harborline Q1 revenue was 38M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m3],
    )
    .await;

    let (a_state, a_at, a_reason): (String, String, Option<String>) = r3(
        &o,
        "SELECT state, at::text, end_reason FROM memory.lines WHERE line_id = $1",
        &[&line_a],
    )
    .await;
    let (a2_state, a2_at, a2_with): (String, String, Option<i64>) = r3(
        &o,
        "SELECT state, at::text, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_a2],
    )
    .await;
    let (b_state, b_reason, b_with): (String, Option<String>, Option<i64>) = r3(
        &o,
        "SELECT state, end_reason, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_b],
    )
    .await;
    check! {
        (a_state, a_at, a_reason) => ("ended".into(), "2026-04-01".into(), Some("superseded".into()));
        (a2_state, a2_at, a2_with) => ("current".into(), "2026-04-20".into(), None);
        (b_state, b_reason, b_with) => ("ended".into(), Some("superseded".into()), None);
    }
}

#[tokio::test]
async fn deleting_member_of_three_way_contested_group_reconnects_remaining_pair() {
    let (_db, o) = open_owner("contested_delete_reconnect").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "md:1", "convd:1").await;
    let m2 = outside(&o, "md:2", "convd:2").await;
    let m3 = outside(&o, "md:3", "convd:3").await;

    let l1: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m1],
    )
    .await;
    let l2: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m2],
    )
    .await;
    let l3: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 40M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m3],
    )
    .await;

    // Delete A (l1): B (l2) and C (l3) must remain contested and reconnect to each other.
    o.execute("DELETE FROM memory.lines WHERE line_id = $1", &[&l1])
        .await
        .unwrap();
    let (s2, w2): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&l2],
    )
    .await;
    let (s3, w3): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&l3],
    )
    .await;
    check! {
        (s2, w2) => ("contested".into(), Some(l3));
        (s3, w3) => ("contested".into(), Some(l2));
    }

    // Delete B (l2): C (l3) has no remaining rival and returns to current.
    o.execute("DELETE FROM memory.lines WHERE line_id = $1", &[&l2])
        .await
        .unwrap();
    let (s3_after, w3_after): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&l3],
    )
    .await;
    check! {
        (s3_after, w3_after) => ("current".into(), None);
    }
}

#[tokio::test]
async fn ending_member_of_three_way_contested_group_reconnects_remaining_pair() {
    let (_db, o) = open_owner("contested_end_reconnect").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "me:1", "conve:1").await;
    let m2 = outside(&o, "me:2", "conve:2").await;
    let m3 = outside(&o, "me:3", "conve:3").await;
    let m4 = outside(&o, "me:4", "conve:4").await;

    let l1: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m1],
    )
    .await;
    let l2: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m2],
    )
    .await;
    let l3: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 40M USD.', ARRAY[$2::bigint], '{}', 'used', 'q1_revenue')",
        &[&page, &m3],
    )
    .await;

    // End A (l1): B (l2) and C (l3) remain contested pointing to each other; neither points to A.
    let ended_a: bool = one(
        &a,
        "SELECT memory.end_line($1, 'gave_up', ARRAY[$2::bigint])",
        &[&l1, &m4],
    )
    .await;
    assert!(ended_a);
    let (s1, w1): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&l1],
    )
    .await;
    let (s2, w2): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&l2],
    )
    .await;
    let (s3, w3): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&l3],
    )
    .await;
    check! {
        (s1, w1) => ("ended".into(), None);
        (s2, w2) => ("contested".into(), Some(l3));
        (s3, w3) => ("contested".into(), Some(l2));
    }

    // End B (l2): C (l3) has no remaining rival and returns to current.
    let ended_b: bool = one(
        &a,
        "SELECT memory.end_line($1, 'gave_up', ARRAY[$2::bigint])",
        &[&l2, &m4],
    )
    .await;
    assert!(ended_b);
    let (s3_after, w3_after): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&l3],
    )
    .await;
    check! {
        (s3_after, w3_after) => ("current".into(), None);
    }
}

#[tokio::test]
async fn duplicate_text_under_different_subject_key_reconciles_within_its_own_subject() {
    let (_db, o) = open_owner("contested_diff_subject_same_text").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "ms:1", "convs:1").await;
    let m2 = outside(&o, "ms:2", "convs:2").await;
    let m3 = outside(&o, "ms:3", "convs:3").await;

    let standup: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-01'::date, 'Monday', ARRAY[$2::bigint], '{}', 'used', 'standup_day')",
        &[&page, &m1],
    )
    .await;
    let old_release: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-01'::date, 'Tuesday', ARRAY[$2::bigint], '{}', 'used', 'release_day')",
        &[&page, &m2],
    )
    .await;
    let new_release: i64 = one(
        &a,
        "SELECT memory.add_line($1, NULL, '2026-04-02'::date, 'Monday', ARRAY[$2::bigint], '{}', 'used', 'release_day')",
        &[&page, &m3],
    )
    .await;

    assert_ne!(new_release, standup);
    let (st_state, st_at, st_key): (String, String, Option<String>) = r3(
        &o,
        "SELECT state, at::text, subject_key FROM memory.lines WHERE line_id = $1",
        &[&standup],
    )
    .await;
    let (or_state, or_reason, or_key): (String, Option<String>, Option<String>) = r3(
        &o,
        "SELECT state, end_reason, subject_key FROM memory.lines WHERE line_id = $1",
        &[&old_release],
    )
    .await;
    let (nr_state, nr_at, nr_key): (String, String, Option<String>) = r3(
        &o,
        "SELECT state, at::text, subject_key FROM memory.lines WHERE line_id = $1",
        &[&new_release],
    )
    .await;
    check! {
        (st_state, st_at, st_key) => ("current".into(), "2026-04-01".into(), Some("standup_day".into()));
        (or_state, or_reason, or_key) => ("ended".into(), Some("superseded".into()), Some("release_day".into()));
        (nr_state, nr_at, nr_key) => ("current".into(), "2026-04-02".into(), Some("release_day".into()));
    }
}

#[tokio::test]
async fn subject_key_rejects_blank_and_write_line_remains_internal() {
    let (_db, o) = open_owner("contested_checks").await;
    let a = agent(&_db, "alpha").await;
    assert_refused(
        &o,
        "INSERT INTO memory.lines (who, at, grade, text, subject_key) VALUES ('mina', current_date, 'agent', 'x', '   ')",
        SqlState::CHECK_VIOLATION,
    )
    .await;
    assert_refused(
        &a,
        "SELECT * FROM memory.write_line(NULL, 'mina', current_date, 'x', '{}', NULL, '{}', 'used', NULL, NULL, 'k')",
        SqlState::INSUFFICIENT_PRIVILEGE,
    )
    .await;
}

#[tokio::test]
async fn newer_dated_keyed_repeat_of_unkeyed_line_adopts_key_and_supersedes_original() {
    let (_db, o) = open_owner("contested_unkeyed_newer_repeat").await;
    let a = agent(&_db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "mu:1", "convu:1").await;
    let m2 = outside(&o, "mu:2", "convu:2").await;
    let m3 = outside(&o, "mu:3", "convu:3").await;

    // Day 1: unkeyed fact written via remember_line.
    let (o1, line_a): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', $2, NULL, NULL, NULL)",
        &[&page, &m1],
    )
    .await;
    assert_eq!(o1, "added");

    // Day 2: exact same text repeated with subject_key and no keeps must succeed (added, not similar),
    // supersede the day-1 row while preserving its original date, and leave only the day-2 keyed row current.
    let (o2, line_a2): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-20'::date, 'Harborline Q1 revenue was 42M USD.', $2, NULL, NULL, 'q1_revenue')",
        &[&page, &m2],
    )
    .await;
    assert_eq!(o2, "added");
    assert_ne!(line_a2, line_a);

    let (a_state, a_at, a_reason): (String, String, Option<String>) = r3(
        &o,
        "SELECT state, at::text, end_reason FROM memory.lines WHERE line_id = $1",
        &[&line_a],
    )
    .await;
    let (a2_state, a2_at, a2_key): (String, String, Option<String>) = r3(
        &o,
        "SELECT state, at::text, subject_key FROM memory.lines WHERE line_id = $1",
        &[&line_a2],
    )
    .await;
    let stray_unkeyed: i64 = one(
        &o,
        "SELECT count(*) FROM memory.lines WHERE page_slug = $1 AND state IN ('current', 'contested') AND subject_key IS NULL",
        &[&page],
    )
    .await;
    check! {
        (a_state, a_at, a_reason) => ("ended".into(), "2026-04-15".into(), Some("superseded".into()));
        (a2_state, a2_at, a2_key) => ("current".into(), "2026-04-20".into(), Some("q1_revenue".into()));
        stray_unkeyed => 0;
    }

    // Day 2 conflicting value with same subject_key reconciles cleanly against line_a2 as contested.
    let (o3, line_b): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-20'::date, 'Harborline Q1 revenue was 38M USD.', $2, NULL, NULL, 'q1_revenue')",
        &[&page, &m3],
    )
    .await;
    assert_eq!(o3, "added");

    let (a2_cstate, a2_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_a2],
    )
    .await;
    let (b_cstate, b_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_b],
    )
    .await;
    let current_count: i64 = one(
        &o,
        "SELECT count(*) FROM memory.lines WHERE page_slug = $1 AND state = 'current'",
        &[&page],
    )
    .await;
    check! {
        (a2_cstate, a2_with) => ("contested".into(), Some(line_b));
        (b_cstate, b_with) => ("contested".into(), Some(line_a2));
        current_count => 0;
    }
}

#[tokio::test]
async fn explicit_replacement_of_contested_member_reconciles_surviving_rival() {
    let (_db, o) = open_owner("contested_replace_reconciles").await;
    let a = agent(&_db, "alpha").await;
    let page_newer: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;
    let page_same: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Northwind', '{}', false, true)",
        &[],
    )
    .await;

    let m1 = outside(&o, "mr:1", "convr:1").await;
    let m2 = outside(&o, "mr:2", "convr:2").await;
    let m3 = outside(&o, "mr:3", "convr:3").await;
    let m4 = outside(&o, "mr:4", "convr:4").await;
    let m5 = outside(&o, "mr:5", "convr:5").await;
    let m6 = outside(&o, "mr:6", "convr:6").await;

    // 1. Newer-date replacement C (D2) of contested A (D1) supersedes surviving rival B (D1).
    let (oa, line_a): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', $2, NULL, NULL, 'q1_revenue')",
        &[&page_newer, &m1],
    )
    .await;
    let (ob, line_b): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.', $2, NULL, NULL, 'q1_revenue')",
        &[&page_newer, &m2],
    )
    .await;
    assert_eq!((oa.as_str(), ob.as_str()), ("added", "added"));

    let (oc, line_c): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-20'::date, 'Harborline Q1 revenue was 45M USD.', $2, $3, NULL, 'q1_revenue')",
        &[&page_newer, &m3, &line_a],
    )
    .await;
    assert_eq!(oc, "added");

    let (a_state, a_repl, a_with): (String, Option<i64>, Option<i64>) = r3(
        &o,
        "SELECT state, replaced_by, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_a],
    )
    .await;
    let (b_state, b_reason, b_with): (String, Option<String>, Option<i64>) = r3(
        &o,
        "SELECT state, end_reason, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_b],
    )
    .await;
    let (c_state, c_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_c],
    )
    .await;
    check! {
        (a_state, a_repl, a_with) => ("replaced".into(), Some(line_c), None);
        (b_state, b_reason, b_with) => ("ended".into(), Some("superseded".into()), None);
        (c_state, c_with) => ("current".into(), None);
    }

    // 2. Same-date replacement C2 (D1) of contested A2 (D1) contests with surviving rival B2 (D1).
    let (_, line_a2): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Northwind Q1 revenue was 10M USD.', $2, NULL, NULL, 'q1_revenue')",
        &[&page_same, &m4],
    )
    .await;
    let (_, line_b2): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Northwind Q1 revenue was 12M USD.', $2, NULL, NULL, 'q1_revenue')",
        &[&page_same, &m5],
    )
    .await;
    let (oc2, line_c2): (String, i64) = r2(
        &a,
        "SELECT outcome, line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Northwind Q1 revenue was 14M USD.', $2, $3, NULL, 'q1_revenue')",
        &[&page_same, &m6, &line_a2],
    )
    .await;
    assert_eq!(oc2, "added");

    let (a2_state, a2_repl, a2_with): (String, Option<i64>, Option<i64>) = r3(
        &o,
        "SELECT state, replaced_by, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_a2],
    )
    .await;
    let (b2_state, b2_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_b2],
    )
    .await;
    let (c2_state, c2_with): (String, Option<i64>) = r2(
        &o,
        "SELECT state, contested_with FROM memory.lines WHERE line_id = $1",
        &[&line_c2],
    )
    .await;
    check! {
        (a2_state, a2_repl, a2_with) => ("replaced".into(), Some(line_c2), None);
        (b2_state, b2_with) => ("contested".into(), Some(line_c2));
        (c2_state, c2_with) => ("contested".into(), Some(line_b2));
    }
}

#[tokio::test]
async fn repeated_channel_evidence_counts_independent_rooms_for_trust_verdict() {
    let (db, o) = open_owner("contested_channel_repeat_corroboration").await;
    let a = agent(&db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('organization', 'Harborline', '{}', false, true)",
        &[],
    )
    .await;

    let ch_msg = |room_key: &'static str, msg_key: &'static str, text: &'static str| {
        let o = &o;
        async move {
            let q = "WITH account AS (
                        INSERT INTO memory.channel_accounts (channel, key)
                        VALUES ('signal', 'me')
                        ON CONFLICT (channel, key) DO UPDATE SET key = excluded.key
                        RETURNING account_id
                     ),
                     room AS (
                        INSERT INTO memory.channel_rooms (account_id, key)
                        SELECT account_id, $1 FROM account
                        ON CONFLICT (account_id, key) DO UPDATE SET key = excluded.key
                        RETURNING room_id, account_id
                     )
                     INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
                     SELECT room_id, $2, account_id, now(), $3, true FROM room
                     RETURNING message_id";
            one::<i64>(o, q, &[&room_key, &msg_key, &text]).await
        }
    };

    let cm1 = ch_msg("room-1", "cm1", "Harborline Q1 revenue was 42M USD.").await;
    let cm2 = ch_msg("room-2", "cm2", "Harborline Q1 revenue was 42M USD.").await;
    let cm3 = ch_msg("room-3", "cm3", "Harborline Q1 revenue was 38M USD.").await;

    let line_a: i64 = one(
        &a,
        "SELECT memory.add_channel_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', $2, 'q1_revenue')",
        &[&page, &cm1],
    )
    .await;
    let repeat_ret: Option<i64> = a
        .query_one(
            "SELECT memory.add_channel_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.', $2, 'q1_revenue')",
            &[&page, &cm2],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(repeat_ret, None);

    let line_b: i64 = one(
        &a,
        "SELECT memory.add_channel_line($1, NULL, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.', $2, 'q1_revenue')",
        &[&page, &cm3],
    )
    .await;

    let ev_rows = a
        .query(
            "SELECT line_id, independent_sources FROM memory.line_trust_evidence($1) ORDER BY line_id",
            &[&vec![line_a, line_b]],
        )
        .await
        .unwrap();
    let counts: Vec<(i64, i64)> = ev_rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(counts, vec![(line_a, 2), (line_b, 1)]);

    let store = lina_core::store::Store::connect(&db.app_dsn(), 1)
        .await
        .unwrap();
    let verdict = store
        .scoped(&lina_core::store::AgentId::new("alpha"), async |tx| {
            Ok(lina_core::memory::trust::verdicts(tx, &[(line_a, line_b)])
                .await?
                .remove(&line_a))
        })
        .await
        .unwrap()
        .expect("verdict for channel-corroborated pair");
    assert_eq!(verdict.trusted, Some(line_a));
    assert_eq!(verdict.reason, "more independent sources (2 over 1)");
}
