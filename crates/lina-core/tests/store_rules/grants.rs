//! Grants, row-level security and the guarding functions of the owner's word list (0016), the labeled Korean set
//! (0017), the tastes (0028, 0032, 0033) and the standing rules (0026, 0029).

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const WORD_ENTRY: &str = "INSERT INTO memory.word_list (avoid_word, use_word, reason) VALUES ('슬롯', '자리', 'calque') RETURNING entry_id";
const WORD_PAIR: &str = "INSERT INTO memory.word_pairs (entry_id, flagged, fixed) VALUES ($1, 'Synthetic flagged sentence.', 'Synthetic fixed sentence.')";
const EVAL_TEXT: &str = "INSERT INTO memory.korean_eval_texts (kind, text, text_sha256, marked_by, agent_id, source) VALUES ('clean', $1, md5($1), 'owner', $2, 'test')";
const TASTE: &str = "INSERT INTO memory.tastes (agent_id, target_kind, label, valence, strength, status, origin) VALUES (public.lina_current_agent(), 'method', $1, 'like', 0.4, 'active', 'outcome') RETURNING id";
const MESSAGE: &str = "INSERT INTO memory.messages (agent_id, uid, source, content_sha256) VALUES (public.lina_current_agent(), $1, $2, 'synthetic')";
const EVIDENCE: &str = "INSERT INTO memory.taste_evidence (agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight, note) VALUES (public.lina_current_agent(), $1, $2, $3, '2026-01-01', 'outcome', 1, 0.15, 'fixture')";
const EVENT: &str = "INSERT INTO memory.taste_events (agent_id, taste_id, reason, changed_by, to_strength) VALUES (public.lina_current_agent(), $1, $2, 'review', 0.4)";
const RECORD: &str = "SELECT memory.record_standing_rule($1::uuid, $2::text, 'conduct', $3::text, $4::text, NULL, $5::text, $6::text)";
const TURNS: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, role, content, content_sha256, speaker, grade, ts) VALUES
    ('owner', 'agent', 'alpha', 'one', 'user', 'Use short lines', 'fixture', 'owner', NULL, '2025-01-01'),
    ('agent', 'agent', 'alpha', 'one', 'assistant', 'OK', 'fixture', 'agent', NULL, now()),
    ('outside', 'agent', 'beta', 'one', 'user', 'Different rule', 'fixture', 'owner', NULL, now()),
    ('lower', 'agent', 'alpha', 'one', 'user', 'Imported text', 'fixture', 'owner', 'external', now()),
    ('edit', 'agent', 'alpha', 'two', 'user', 'Use two lines', 'fixture', 'owner', NULL, '2025-01-02'),
    ('end', 'agent', 'alpha', 'two', 'user', 'Stop doing that', 'fixture', 'owner', NULL, '2025-01-03')";

async fn turns(name: &str) -> (support::Database, Client) {
    let (db, o) = open_owner(name).await;
    exec(&o, TURNS).await;
    (db, o)
}

async fn rec(
    c: &Client,
    r: Uuid,
    u: &str,
    sc: &str,
    t: &str,
    st: &str,
    k: &str,
) -> Result<i32, tokio_postgres::Error> {
    c.query_one(RECORD, &[&r, &u, &sc, &t, &st, &k])
        .await
        .map(|row| row.get(0))
}

#[tokio::test]
async fn every_agent_reads_the_word_list_and_none_writes_it_or_reads_its_pairs() {
    let (db, o) = open_owner("grants_words_agents").await;
    let entry: i64 = one(&o, WORD_ENTRY, &[]).await;
    run(&o, WORD_PAIR, &[&entry]).await;
    let beta = agent(&db, "beta").await;
    check! { q2::<String, String>(&beta, "SELECT avoid_word, use_word FROM memory.word_list", &[]).await => [("슬롯".to_owned(), "자리".to_owned())]; }
    refused! { &beta, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.word_list (avoid_word, use_word, reason) VALUES ('a', 'b', 'other')";
        "UPDATE memory.word_list SET use_word = 'b'"; "DELETE FROM memory.word_list"; "SELECT flagged FROM memory.word_pairs";
    }
}

#[tokio::test]
async fn the_refiner_role_writes_word_entries_and_pairs_and_deletes_none() {
    let (_db, r) = open_owner("grants_words_refiner").await;
    exec(&r, "SET ROLE lina_refiner").await;
    let entry: i64 = one(&r, WORD_ENTRY, &[]).await;
    seq! {
        run(&r, WORD_PAIR, &[&entry]).await;
        assert_eq!(count_of(&r, "SELECT count(*) FROM memory.word_pairs WHERE entry_id = $1", &[&entry]).await, 1);
        assert_refused(&r, "DELETE FROM memory.word_list", SqlState::INSUFFICIENT_PRIVILEGE).await;
    }
}

#[tokio::test]
async fn the_same_word_entry_pair_or_labeled_korean_text_is_stored_once() {
    let (_db, o) = open_owner("grants_stored_once").await;
    let entry: i64 = one(&o, WORD_ENTRY, &[]).await;
    let text = "INSERT INTO memory.korean_eval_texts (kind, text, text_sha256, marked_by, source) VALUES ('clean', '점심은 김밥으로 먹었어요.', md5('점심은 김밥으로 먹었어요.'), 'owner', 'test')";
    seq! { run(&o, WORD_PAIR, &[&entry]).await; exec(&o, text).await; }
    errs! { o.query_one(WORD_ENTRY, &[]).await => SqlState::UNIQUE_VIOLATION; o.execute(WORD_PAIR, &[&entry]).await => SqlState::UNIQUE_VIOLATION; }
    assert_refused(&o, text, SqlState::UNIQUE_VIOLATION).await;
}

#[tokio::test]
async fn migration_0016_runs_again_on_a_store_with_words_and_keeps_them_and_their_grants() {
    let (db, o) = open_owner("grants_words_rerun").await;
    let entry: i64 = one(&o, WORD_ENTRY, &[]).await;
    seq! {
        run(&o, WORD_PAIR, &[&entry]).await;
        exec(&o, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../services/store/migrations/0016_word_list.sql"))).await;
        assert_eq!(r2::<i64, i64>(&o, "SELECT (SELECT count(*) FROM memory.word_list), (SELECT count(*) FROM memory.word_pairs)", &[]).await, (1, 1));
        assert_refused(&agent(&db, "beta").await, "DELETE FROM memory.word_list", SqlState::INSUFFICIENT_PRIVILEGE).await;
    }
}

#[tokio::test]
async fn an_agent_reads_only_its_own_texts_of_the_korean_set() {
    let (db, o) = open_owner("grants_eval_own_texts").await;
    table! { |(t, w)| { run(&o, EVAL_TEXT, &[&t, &w]).await; }; ("가 에이전트 문장", Some("a")); ("나 에이전트 문장", Some("b")); ("주인 문장", None); }
    let texts = "SELECT text FROM memory.korean_eval_texts";
    check! { query_strs(&connect(&db.app_dsn()).await, texts).await.is_empty() => true; query_strs(&agent(&db, "a").await, texts).await => ["가 에이전트 문장"]; }
}

#[tokio::test]
async fn no_agent_writes_the_korean_set_or_reads_its_baselines() {
    let (db, o) = open_owner("grants_eval_no_writes").await;
    exec(
        &o,
        "INSERT INTO memory.korean_eval_baselines (name, counts) VALUES ('b', '{}'::jsonb)",
    )
    .await;
    let a = agent(&db, "a").await;
    seq! { errs! { a.execute(EVAL_TEXT, &[&"x", &"a"]).await => SqlState::INSUFFICIENT_PRIVILEGE; } assert_refused(&a, "SELECT name FROM memory.korean_eval_baselines", SqlState::INSUFFICIENT_PRIVILEGE).await; }
}

#[tokio::test]
async fn migration_0017_runs_again_on_a_store_with_texts_and_keeps_them_and_their_grants() {
    let (db, o) = open_owner("grants_eval_rerun").await;
    seq! {
        run(&o, EVAL_TEXT, &[&"가 에이전트 문장", &"a"]).await;
        exec(&o, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../services/store/migrations/0017_eval_korean.sql"))).await;
    }
    check! { count_of(&o, "SELECT count(*) FROM memory.korean_eval_texts", &[]).await => 1; err_code(agent(&db, "a").await.execute(EVAL_TEXT, &[&"x", &"a"]).await) => SqlState::INSUFFICIENT_PRIVILEGE; }
}

#[tokio::test]
async fn the_taste_journal_and_voicing_tables_keep_each_agent_to_its_own_rows() {
    let (db, o) = open_owner("grants_taste_voicing").await;
    let sql = "SELECT c.relname::text, c.relrowsecurity, c.relforcerowsecurity FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_policy p ON p.polrelid = c.oid AND p.polname = 'lina_agent_rows' WHERE n.nspname = 'memory' AND c.relname IN ('taste_consumed', 'taste_voice_claims', 'taste_voice_measurements') ORDER BY c.relname";
    let want = [
        ("taste_consumed".into(), true, true),
        ("taste_voice_claims".into(), true, true),
        ("taste_voice_measurements".into(), true, true),
    ];
    let m = "INSERT INTO memory.taste_voice_measurements (agent_id, turn_id, task_kind, length, steps) VALUES ($1, 'turn', 'editing', 120, ARRAY['tests'])";
    let alpha = agent(&db, "alpha").await;
    run(&alpha, m, &[&"alpha"]).await;
    check! {
        q3::<String, bool, bool>(&o, sql, &[]).await => want;
        err_code(alpha.execute(m, &[&"beta"]).await) => SqlState::INSUFFICIENT_PRIVILEGE;
        query_strs(&agent(&db, "beta").await, "SELECT turn_id FROM memory.taste_voice_measurements").await.is_empty() => true;
    }
}

#[tokio::test]
async fn an_agent_sees_only_its_own_tastes_evidence_and_history() {
    let db = support::database("grants_taste_rows");
    let alpha = agent(&db, "alpha").await;
    let taste: i64 = one(&alpha, TASTE, &[&"grid sorting"]).await;
    table! { |n| {
        let (j, t) = (format!("journal{n}"), format!("turn{n}"));
        seq! { run(&alpha, MESSAGE, &[&j, &"heart"]).await; run(&alpha, MESSAGE, &[&t, &"agent"]).await; run(&alpha, EVIDENCE, &[&taste, &j, &vec![t.as_str()]]).await; }
    }; "1"; "2"; }
    table! { |r| { run(&alpha, EVENT, &[&taste, &r]).await; }; "created"; "strength_changed"; "status_changed"; }
    let seen = async |c: &Client| {
        r3::<i64, i64, i64>(c, "SELECT (SELECT count(*) FROM memory.tastes), (SELECT count(*) FROM memory.taste_evidence), (SELECT count(*) FROM memory.taste_events)", &[]).await
    };
    let beta = agent(&db, "beta").await;
    check! { seen(&alpha).await => (1, 2, 3); seen(&beta).await => (0, 0, 0); one::<i64>(&beta, TASTE, &[&"grid sorting"]).await != taste => true; }
}

#[tokio::test]
async fn taste_history_is_append_only_with_fixed_reasons() {
    let db = support::database("grants_taste_history");
    let alpha = agent(&db, "alpha").await;
    let taste: i64 = one(&alpha, TASTE, &[&"grid sorting"]).await;
    seq! { run(&alpha, EVENT, &[&taste, &"created"]).await; errs! { alpha.execute(EVENT, &[&taste, &"grid sorting"]).await => SqlState::CHECK_VIOLATION; } }
    refused! { &alpha, SqlState::CHECK_VIOLATION => "UPDATE memory.taste_events SET reason = 'status_changed'"; "DELETE FROM memory.taste_events"; }
    check! { query_strs(&alpha, "SELECT reason FROM memory.taste_events").await => ["created"]; }
}

#[tokio::test]
async fn taste_evidence_cites_only_live_journals_and_turns_of_its_own_agent_and_speakers() {
    let db = support::database("grants_taste_evidence");
    let alpha = agent(&db, "alpha").await;
    let taste: i64 = one(&alpha, TASTE, &[&"grid sorting"]).await;
    table! { |(uid, src)| { run(&alpha, MESSAGE, &[&uid, &src]).await; }; ("journal", "heart"); ("turn", "agent"); ("forgotten_journal", "heart"); ("forgotten_turn", "agent"); }
    seq! {
        exec(&alpha, "UPDATE memory.messages SET forgotten_at = now() WHERE uid LIKE 'forgotten_%'").await;
        exec(&alpha, "INSERT INTO memory.messages (agent_id, uid, source, speaker, speaker_ref, role, content_sha256) VALUES ('alpha', 'other_agent', 'agent', 'agent', 'agent:beta', 'assistant', 'synthetic'), ('alpha', 'unnamed_agent', 'agent', 'agent', NULL, 'assistant', 'synthetic'), ('alpha', 'outsider', 'agent', 'outside', 'relay:guest', 'user', 'synthetic')").await;
    }
    let beta = agent(&db, "beta").await;
    table! { |(uid, src)| { run(&beta, MESSAGE, &[&uid, &src]).await; }; ("foreign_journal", "heart"); ("foreign_turn", "agent"); }
    table! { |(j, ts)| { assert_eq!(err_code(alpha.execute(EVIDENCE, &[&taste, &j, &ts]).await), SqlState::CHECK_VIOLATION, "{j} {ts:?}"); };
        ("missing", &["turn"][..]); ("forgotten_journal", &["turn"]); ("foreign_journal", &["turn"]);
        ("journal", &["turn", "missing"]); ("journal", &["turn", "forgotten_turn"]); ("journal", &["turn", "foreign_turn"]);
        ("journal", &["journal"]); ("journal", &["turn", "other_agent"]); ("journal", &["turn", "unnamed_agent"]); ("journal", &["turn", "outsider"]);
    }
    seq! { run(&alpha, EVIDENCE, &[&taste, &"journal", &vec!["turn"]]).await; assert_eq!(one::<Vec<String>>(&alpha, "SELECT message_uids FROM memory.taste_evidence", &[]).await, ["turn"]); }
}

#[tokio::test]
async fn forgetting_a_taste_scrubs_it_and_its_evidence_and_keeps_its_history() {
    let db = support::database("grants_taste_forget");
    let alpha = agent(&db, "alpha").await;
    let taste: i64 = one(&alpha, TASTE, &[&"grid sorting"]).await;
    let no_turns: &[&str] = &[];
    seq! {
        run(&alpha, MESSAGE, &[&"journal", &"heart"]).await; run(&alpha, EVIDENCE, &[&taste, &"journal", &no_turns]).await;
        run(&alpha, EVENT, &[&taste, &"created"]).await; run(&alpha, "UPDATE memory.tastes SET status = 'forgotten', forgotten_by = 'owner' WHERE id = $1", &[&taste]).await;
    }
    let r = alpha.query_one("SELECT id, target_kind, label_hash, forgotten_on = CURRENT_DATE, forgotten_by, label FROM memory.tastes", &[]).await.unwrap();
    let got = (
        r.get::<_, i64>(0),
        r.get::<_, String>(1),
        r.get::<_, Vec<u8>>(2),
        r.get::<_, bool>(3),
        r.get::<_, String>(4),
        r.get::<_, Option<String>>(5),
    );
    check! {
        got => (taste, "method".into(), Sha256::digest(b"grid sorting").to_vec(), true, "owner".into(), None);
        count_of(&alpha, "SELECT count(*) FROM memory.taste_evidence", &[]).await => 0;
        query_strs(&alpha, "SELECT reason FROM memory.taste_events ORDER BY event_id").await => ["created", "forgotten"];
        err_code(alpha.execute(EVIDENCE, &[&taste, &"journal", &no_turns]).await) => SqlState::FOREIGN_KEY_VIOLATION;
        err_code(alpha.query_one(TASTE, &[&"grid sorting"]).await) => SqlState::EXCLUSION_VIOLATION;
    }
}

#[tokio::test]
async fn a_forgotten_taste_holds_its_label_for_90_days() {
    let db = support::database("grants_taste_cooldown");
    let alpha = agent(&db, "alpha").await;
    let sql = "INSERT INTO memory.tastes (agent_id, target_kind, label_hash, status, first_seen, forgotten_on, forgotten_by) VALUES ('alpha', 'method', $1, 'forgotten', CURRENT_DATE - 100, CURRENT_DATE - $2::int, 'owner')";
    table! { |(label, age)| { run(&alpha, sql, &[&Sha256::digest(label.as_bytes()).to_vec(), &age]).await; }; ("grid sorting", 89); ("tile sorting", 90); }
    seq! { errs! { alpha.query_one(TASTE, &[&"grid sorting"]).await => SqlState::EXCLUSION_VIOLATION; } alpha.query_one(TASTE, &[&"tile sorting"]).await.unwrap(); }
}

#[tokio::test]
async fn an_expired_candidate_goes_with_its_old_evidence_and_leaves_its_history() {
    let db = support::database("grants_taste_expiry");
    let alpha = agent(&db, "alpha").await;
    let taste: i64 = one(&alpha, "INSERT INTO memory.tastes (agent_id, target_kind, label, valence, strength, status, origin, first_seen) VALUES ('alpha', 'method', 'grid sorting', 'like', 0.15, 'candidate', 'outcome', CURRENT_DATE - 14) RETURNING id", &[]).await;
    let no_turns: &[&str] = &[];
    let expire = "DELETE FROM memory.tastes WHERE id = $1";
    seq! {
        run(&alpha, EVENT, &[&taste, &"created"]).await; run(&alpha, EVENT, &[&taste, &"strength_changed"]).await;
        run(&alpha, MESSAGE, &[&"journal", &"heart"]).await; run(&alpha, EVIDENCE, &[&taste, &"journal", &no_turns]).await;
        exec(&alpha, "UPDATE memory.taste_evidence SET observed_on = CURRENT_DATE - 13").await;
        assert_eq!(err_code(alpha.execute(expire, &[&taste]).await), SqlState::FOREIGN_KEY_VIOLATION);
        exec(&alpha, "UPDATE memory.taste_evidence SET observed_on = CURRENT_DATE - 14").await;
    }
    let q = "SELECT (SELECT count(*) FROM memory.tastes), (SELECT count(*) FROM memory.taste_evidence), (SELECT array_agg(reason ORDER BY event_id) FROM memory.taste_events WHERE taste_id = $1)";
    check! {
        run(&alpha, expire, &[&taste]).await => 1;
        r3::<i64, i64, Vec<String>>(&alpha, q, &[&taste]).await => (0, 0, vec!["created".into(), "strength_changed".into()]);
        err_code(alpha.execute("DELETE FROM memory.taste_events WHERE taste_id = $1", &[&taste]).await) => SqlState::CHECK_VIOLATION;
        err_code(alpha.execute(EVENT, &[&taste, &"correction"]).await) => SqlState::FOREIGN_KEY_VIOLATION;
    }
}

#[tokio::test]
async fn only_an_owner_turn_of_the_calling_agents_session_records_a_standing_rule() {
    let (db, o) = turns("grants_rule_owner_turn").await;
    let note: String = one(&o, "INSERT INTO memory.message_parts (message_id, ordinal, agent_id, kind, content) SELECT message_id, 1, agent_id, 'reply_quote', 'Keep every line' FROM memory.messages WHERE uid = 'owner' RETURNING 'note:' || part_id", &[]).await;
    let alpha = agent(&db, "alpha").await;
    let rule = Uuid::new_v4();
    let r = |u, s| rec(&alpha, rule, u, "agent", "agent:alpha", s, "active");
    table! { |t| { assert_eq!(err_code(r(t, "Use short lines").await), SqlState::CHECK_VIOLATION, "{t}"); }; "agent"; note.as_str(); "outside"; "lower"; }
    let q = "SELECT source_uid, grade, recorded_by, said_at::date::text FROM memory.standing_rules";
    check! { r("owner", "Use short lines").await.unwrap() => 1; r4::<String, String, String, String>(&alpha, q, &[]).await => ("owner".into(), "owner".into(), "agent:alpha".into(), "2025-01-01".into()); }
}

#[tokio::test]
async fn an_agent_reads_its_own_and_shared_standing_rules_and_writes_them_only_through_the_function()
 {
    let (db, _o) = turns("grants_rule_reads").await;
    let alpha = agent(&db, "alpha").await;
    let (own, shared, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    table! { |(rule, sc, tgt)| { rec(&alpha, rule, "owner", sc, tgt, "Use short lines", "active").await.unwrap(); };
        (own, "agent", "agent:alpha"); (shared, "all", "*"); (other, "agent", "agent:beta");
    }
    let vis = async |c: &Client| {
        q1::<Uuid>(c, "SELECT rule_id FROM memory.standing_rules", &[])
            .await
            .into_iter()
            .collect::<BTreeSet<_>>()
    };
    let beta = agent(&db, "beta").await;
    check! {
        vis(&alpha).await => BTreeSet::from([own, shared]); vis(&beta).await => BTreeSet::from([other, shared]);
        err_code(rec(&beta, own, "outside", "agent", "agent:beta", "Use short lines", "active").await) => SqlState::INSUFFICIENT_PRIVILEGE;
    }
    refused! { &beta, SqlState::INSUFFICIENT_PRIVILEGE => "INSERT INTO memory.standing_rules DEFAULT VALUES"; "UPDATE memory.standing_rules SET statement = 'changed'"; "DELETE FROM memory.standing_rules"; }
}

#[tokio::test]
async fn the_recorder_revises_a_rule_it_addressed_to_another_agent_and_only_that_agent_reads_it() {
    let (db, _o) = turns("grants_rule_recorder").await;
    let rule = Uuid::new_v4();
    let hist = async |c: &Client| {
        q3::<i32, String, String>(c, "SELECT version, status, recorded_by FROM memory.standing_rules WHERE rule_id = $1 ORDER BY version", &[&rule]).await
    };
    let (alpha, beta) = (agent(&db, "alpha").await, agent(&db, "beta").await);
    let r = |c, u, s, k| rec(c, rule, u, "agent", "agent:gamma", s, k);
    check! {
        r(&alpha, "owner", "Use short lines", "active").await.unwrap() => 1; hist(&alpha).await.is_empty() => true;
        err_code(r(&beta, "outside", "Use short lines", "active").await) => SqlState::INSUFFICIENT_PRIVILEGE;
        r(&alpha, "edit", "Use two lines", "active").await.unwrap() => 2; r(&alpha, "end", "Stop doing that", "ended").await.unwrap() => 3;
        hist(&alpha).await.is_empty() && hist(&beta).await.is_empty() => true;
    }
    let gamma = agent(&db, "gamma").await;
    check! { hist(&gamma).await => [(1, "replaced".into(), "agent:alpha".into()), (2, "replaced".into(), "agent:alpha".into()), (3, "ended".into(), "agent:alpha".into())]; }
}

#[tokio::test]
async fn a_place_filter_rule_keeps_its_match_and_refuses_an_external_citation() {
    let (db, _o) = turns("grants_rule_place_filter").await;
    let alpha = agent(&db, "alpha").await;
    let rule = Uuid::new_v4();
    let f = "SELECT memory.record_standing_rule($1::uuid, 'owner', 'filter', 'place', '*', 'channel:sample', 'Hide duplicates', 'active', $2::text[], '{\"kind\":\"duplicate\"}')";
    seq! { errs! { alpha.query_one(f, &[&rule, &vec!["lower"]]).await => SqlState::CHECK_VIOLATION; } alpha.query_one(f, &[&rule, &vec!["agent"]]).await.unwrap(); }
    let beta = agent(&db, "beta").await;
    let q = "SELECT place_ref, cites, filter_match, filtered_count FROM memory.standing_rules";
    let want = (
        "channel:sample".into(),
        vec!["agent".into()],
        serde_json::json!({"kind": "duplicate"}),
        0,
    );
    check! { r4::<String, Vec<String>, serde_json::Value, i64>(&beta, q, &[]).await => want; }
}

#[tokio::test]
async fn standing_rule_versions_chain_atomically_never_change_and_are_forgotten_together() {
    let (db, o) = turns("grants_rule_versions").await;
    let alpha = agent(&db, "alpha").await;
    let rule = Uuid::new_v4();
    let r = |u, s, k| rec(&alpha, rule, u, "agent", "agent:alpha", s, k);
    let q = "SELECT version, status, replaced_by, replaced_at::date::text FROM memory.standing_rules ORDER BY version";
    let vers = async || {
        alpha
            .query(q, &[])
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.get::<_, i32>(0),
                    r.get::<_, String>(1),
                    r.get::<_, Option<i32>>(2),
                    r.get::<_, Option<String>>(3),
                )
            })
            .collect::<Vec<_>>()
    };
    r("owner", "Use short lines", "active").await.unwrap();
    check! { err_code(r("edit", "", "active").await) => SqlState::CHECK_VIOLATION; vers().await => [(1, "active".into(), None, None)]; }
    table! { |c| { assert_eq!(err_code(o.execute(&format!("UPDATE memory.standing_rules SET {c} WHERE rule_id = $1"), &[&rule]).await), SqlState::CHECK_VIOLATION, "{c}"); };
        "statement = 'changed'"; "scope = 'all', agent_id = '*'"; "source_uid = 'edit'";
    }
    let want = [
        (1, "replaced".into(), Some(2), Some("2025-01-02".into())),
        (2, "replaced".into(), Some(3), Some("2025-01-03".into())),
        (3, "ended".into(), None, None),
    ];
    check! {
        r("edit", "Use two lines", "active").await.unwrap() => 2; r("end", "Stop doing that", "ended").await.unwrap() => 3;
        vers().await => want; err_code(r("owner", "Use short lines", "forgotten").await) => SqlState::CHECK_VIOLATION;
    }
    run(&o, "UPDATE memory.standing_rules SET forgotten_at = '2025-01-04' WHERE rule_id = $1 AND version = 3", &[&rule]).await;
    let row = alpha.query_one("SELECT rule_id, status, statement, grade, source_uid, forgotten_at::date::text, forgotten_by FROM memory.standing_rules", &[]).await.unwrap();
    let got = (
        row.get::<_, Uuid>(0),
        row.get::<_, String>(1),
        row.get::<_, Option<String>>(2),
        row.get::<_, String>(3),
        row.get::<_, Option<String>>(4),
        row.get::<_, String>(5),
        row.get::<_, String>(6),
    );
    check! { got => (rule, "forgotten".into(), None, "owner".into(), None, "2025-01-04".into(), "owner".into()); err_code(r("owner", "Use short lines", "active").await) => SqlState::CHECK_VIOLATION; }
}

#[tokio::test]
async fn simultaneous_first_versions_of_a_standing_rule_leave_one_active() {
    let (db, _o) = turns("grants_rule_simultaneous").await;
    let rule = Uuid::new_v4();
    let (first, second) = (agent(&db, "alpha").await, agent(&db, "alpha").await);
    let r = |c, u| {
        rec(
            c,
            rule,
            u,
            "agent",
            "agent:alpha",
            "Use short lines",
            "active",
        )
    };
    let (a, b) = tokio::join!(r(&first, "owner"), r(&second, "edit"));
    let mut recorded = [a.unwrap(), b.unwrap()];
    recorded.sort();
    check! { recorded => [1, 2]; q2::<i32, String>(&first, "SELECT version, status FROM memory.standing_rules ORDER BY version", &[]).await => [(1, "replaced".into()), (2, "active".into())]; }
}
