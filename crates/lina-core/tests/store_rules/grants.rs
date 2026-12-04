//! Grants, row-level security and the guarding functions of the owner's word list (0016), the labeled Korean set
//! (0017), the tastes (0028, 0032, 0033) and the standing rules (0026, 0029).

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Error};
use uuid::Uuid;

use crate::{agent, connect, support};

fn refusal<T: std::fmt::Debug>(result: Result<T, Error>) -> SqlState {
    result.unwrap_err().code().unwrap().clone()
}

const WORD_ENTRY: &str = "INSERT INTO memory.word_list (avoid_word, use_word, reason)
    VALUES ('슬롯', '자리', 'calque') RETURNING entry_id";
const WORD_PAIR: &str = "INSERT INTO memory.word_pairs (entry_id, flagged, fixed)
    VALUES ($1, 'Synthetic flagged sentence.', 'Synthetic fixed sentence.')";

#[tokio::test]
async fn every_agent_reads_the_word_list_and_none_writes_it_or_reads_its_pairs() {
    let database = support::database("grants_words_agents");
    let owner = connect(&database.owner_dsn()).await;
    let entry: i64 = owner.query_one(WORD_ENTRY, &[]).await.unwrap().get(0);
    owner.execute(WORD_PAIR, &[&entry]).await.unwrap();

    let beta = agent(&database, "beta").await;
    let read: Vec<(String, String)> = beta
        .query("SELECT avoid_word, use_word FROM memory.word_list", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(read, [("슬롯".to_owned(), "자리".to_owned())]);
    for statement in [
        "INSERT INTO memory.word_list (avoid_word, use_word, reason) VALUES ('a', 'b', 'other')",
        "UPDATE memory.word_list SET use_word = 'b'",
        "DELETE FROM memory.word_list",
        "SELECT flagged FROM memory.word_pairs",
    ] {
        assert_eq!(
            refusal(beta.execute(statement, &[]).await),
            SqlState::INSUFFICIENT_PRIVILEGE,
            "{statement}"
        );
    }
}

#[tokio::test]
async fn the_refiner_role_writes_word_entries_and_pairs_and_deletes_none() {
    let database = support::database("grants_words_refiner");
    let refiner = connect(&database.owner_dsn()).await;
    refiner
        .batch_execute("SET ROLE lina_refiner")
        .await
        .unwrap();

    let entry: i64 = refiner.query_one(WORD_ENTRY, &[]).await.unwrap().get(0);
    refiner.execute(WORD_PAIR, &[&entry]).await.unwrap();
    let pairs: i64 = refiner
        .query_one(
            "SELECT count(*) FROM memory.word_pairs WHERE entry_id = $1",
            &[&entry],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(pairs, 1);
    assert_eq!(
        refusal(refiner.execute("DELETE FROM memory.word_list", &[]).await),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
}

/// An import run twice adds nothing because the store keeps each of these once.
#[tokio::test]
async fn the_same_word_entry_pair_or_labeled_korean_text_is_stored_once() {
    let database = support::database("grants_stored_once");
    let owner = connect(&database.owner_dsn()).await;
    let entry: i64 = owner.query_one(WORD_ENTRY, &[]).await.unwrap().get(0);
    owner.execute(WORD_PAIR, &[&entry]).await.unwrap();
    let text = "INSERT INTO memory.korean_eval_texts (kind, text, text_sha256, marked_by, source)
        VALUES ('clean', '점심은 김밥으로 먹었어요.', md5('점심은 김밥으로 먹었어요.'), 'owner', 'test')";
    owner.execute(text, &[]).await.unwrap();

    assert_eq!(
        refusal(owner.query_one(WORD_ENTRY, &[]).await),
        SqlState::UNIQUE_VIOLATION
    );
    assert_eq!(
        refusal(owner.execute(WORD_PAIR, &[&entry]).await),
        SqlState::UNIQUE_VIOLATION
    );
    assert_eq!(
        refusal(owner.execute(text, &[]).await),
        SqlState::UNIQUE_VIOLATION
    );
}

#[tokio::test]
async fn migration_0016_runs_again_on_a_store_with_words_and_keeps_them_and_their_grants() {
    let database = support::database("grants_words_rerun");
    let owner = connect(&database.owner_dsn()).await;
    let entry: i64 = owner.query_one(WORD_ENTRY, &[]).await.unwrap().get(0);
    owner.execute(WORD_PAIR, &[&entry]).await.unwrap();

    owner
        .batch_execute(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../services/store/migrations/0016_word_list.sql"
        )))
        .await
        .unwrap();

    let kept: (i64, i64) = owner
        .query_one(
            "SELECT (SELECT count(*) FROM memory.word_list), (SELECT count(*) FROM memory.word_pairs)",
            &[],
        )
        .await
        .map(|row| (row.get(0), row.get(1)))
        .unwrap();
    assert_eq!(kept, (1, 1));
    let beta = agent(&database, "beta").await;
    assert_eq!(
        refusal(beta.execute("DELETE FROM memory.word_list", &[]).await),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
}

const EVAL_TEXT: &str =
    "INSERT INTO memory.korean_eval_texts (kind, text, text_sha256, marked_by, agent_id, source)
    VALUES ('clean', $1, md5($1), 'owner', $2, 'test')";

#[tokio::test]
async fn an_agent_reads_only_its_own_texts_of_the_korean_set() {
    let database = support::database("grants_eval_own_texts");
    let owner = connect(&database.owner_dsn()).await;
    for (text, writer) in [
        ("가 에이전트 문장", Some("a")),
        ("나 에이전트 문장", Some("b")),
        ("주인 문장", None),
    ] {
        owner.execute(EVAL_TEXT, &[&text, &writer]).await.unwrap();
    }
    let texts = "SELECT text FROM memory.korean_eval_texts";

    let app = connect(&database.app_dsn()).await;
    assert!(app.query(texts, &[]).await.unwrap().is_empty());
    let a = agent(&database, "a").await;
    let read: Vec<String> = a
        .query(texts, &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(read, ["가 에이전트 문장"]);
}

#[tokio::test]
async fn no_agent_writes_the_korean_set_or_reads_its_baselines() {
    let database = support::database("grants_eval_no_writes");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .execute(
            "INSERT INTO memory.korean_eval_baselines (name, counts) VALUES ('b', '{}'::jsonb)",
            &[],
        )
        .await
        .unwrap();

    let a = agent(&database, "a").await;
    assert_eq!(
        refusal(a.execute(EVAL_TEXT, &[&"x", &"a"]).await),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
    assert_eq!(
        refusal(
            a.execute("SELECT name FROM memory.korean_eval_baselines", &[])
                .await
        ),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
}

#[tokio::test]
async fn migration_0017_runs_again_on_a_store_with_texts_and_keeps_them_and_their_grants() {
    let database = support::database("grants_eval_rerun");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .execute(EVAL_TEXT, &[&"가 에이전트 문장", &"a"])
        .await
        .unwrap();

    owner
        .batch_execute(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../services/store/migrations/0017_eval_korean.sql"
        )))
        .await
        .unwrap();

    let kept: i64 = owner
        .query_one("SELECT count(*) FROM memory.korean_eval_texts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(kept, 1);
    let a = agent(&database, "a").await;
    assert_eq!(
        refusal(a.execute(EVAL_TEXT, &[&"x", &"a"]).await),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
}

const TASTE: &str = "INSERT INTO memory.tastes (agent_id, target_kind, label, valence, strength, status, origin)
    VALUES (public.lina_current_agent(), 'method', $1, 'like', 0.4, 'active', 'outcome') RETURNING id";
const MESSAGE: &str = "INSERT INTO memory.messages (agent_id, uid, source, content_sha256)
    VALUES (public.lina_current_agent(), $1, $2, 'synthetic')";
const EVIDENCE: &str = "INSERT INTO memory.taste_evidence
    (agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight, note)
    VALUES (public.lina_current_agent(), $1, $2, $3, '2026-01-01', 'outcome', 1, 0.15, 'fixture')";
const EVENT: &str =
    "INSERT INTO memory.taste_events (agent_id, taste_id, reason, changed_by, to_strength)
    VALUES (public.lina_current_agent(), $1, $2, 'review', 0.4)";

#[tokio::test]
async fn the_taste_journal_and_voicing_tables_keep_each_agent_to_its_own_rows() {
    let database = support::database("grants_taste_voicing");
    let owner = connect(&database.owner_dsn()).await;
    let guarded: Vec<(String, bool, bool)> = owner
        .query(
            "SELECT c.relname::text, c.relrowsecurity, c.relforcerowsecurity FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_policy p ON p.polrelid = c.oid AND p.polname = 'lina_agent_rows'
             WHERE n.nspname = 'memory'
               AND c.relname IN ('taste_consumed', 'taste_voice_claims', 'taste_voice_measurements')
             ORDER BY c.relname",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    assert_eq!(
        guarded,
        [
            ("taste_consumed".to_owned(), true, true),
            ("taste_voice_claims".to_owned(), true, true),
            ("taste_voice_measurements".to_owned(), true, true),
        ]
    );

    let measurement =
        "INSERT INTO memory.taste_voice_measurements (agent_id, turn_id, task_kind, length, steps)
        VALUES ($1, 'turn', 'editing', 120, ARRAY['tests'])";
    let alpha = agent(&database, "alpha").await;
    alpha.execute(measurement, &[&"alpha"]).await.unwrap();
    assert_eq!(
        refusal(alpha.execute(measurement, &[&"beta"]).await),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
    let beta = agent(&database, "beta").await;
    assert!(
        beta.query("SELECT turn_id FROM memory.taste_voice_measurements", &[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn an_agent_sees_only_its_own_tastes_evidence_and_history() {
    let database = support::database("grants_taste_rows");
    let alpha = agent(&database, "alpha").await;
    let taste: i64 = alpha
        .query_one(TASTE, &[&"grid sorting"])
        .await
        .unwrap()
        .get(0);
    for n in ["1", "2"] {
        let (journal, turn) = (format!("journal{n}"), format!("turn{n}"));
        alpha.execute(MESSAGE, &[&journal, &"heart"]).await.unwrap();
        alpha.execute(MESSAGE, &[&turn, &"agent"]).await.unwrap();
        alpha
            .execute(EVIDENCE, &[&taste, &journal, &vec![turn.as_str()]])
            .await
            .unwrap();
    }
    for reason in ["created", "strength_changed", "status_changed"] {
        alpha.execute(EVENT, &[&taste, &reason]).await.unwrap();
    }
    let counts =
        "SELECT (SELECT count(*) FROM memory.tastes), (SELECT count(*) FROM memory.taste_evidence),
        (SELECT count(*) FROM memory.taste_events)";
    let seen = async |client: &Client| -> (i64, i64, i64) {
        let row = client.query_one(counts, &[]).await.unwrap();
        (row.get(0), row.get(1), row.get(2))
    };

    assert_eq!(seen(&alpha).await, (1, 2, 3));
    let beta = agent(&database, "beta").await;
    assert_eq!(seen(&beta).await, (0, 0, 0));
    let own: i64 = beta
        .query_one(TASTE, &[&"grid sorting"])
        .await
        .unwrap()
        .get(0);
    assert_ne!(own, taste);
}

#[tokio::test]
async fn taste_history_is_append_only_with_fixed_reasons() {
    let database = support::database("grants_taste_history");
    let alpha = agent(&database, "alpha").await;
    let taste: i64 = alpha
        .query_one(TASTE, &[&"grid sorting"])
        .await
        .unwrap()
        .get(0);
    alpha.execute(EVENT, &[&taste, &"created"]).await.unwrap();

    assert_eq!(
        refusal(alpha.execute(EVENT, &[&taste, &"grid sorting"]).await),
        SqlState::CHECK_VIOLATION
    );
    for statement in [
        "UPDATE memory.taste_events SET reason = 'status_changed'",
        "DELETE FROM memory.taste_events",
    ] {
        assert_eq!(
            refusal(alpha.execute(statement, &[]).await),
            SqlState::CHECK_VIOLATION,
            "{statement}"
        );
    }
    let reasons: Vec<String> = alpha
        .query("SELECT reason FROM memory.taste_events", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(reasons, ["created"]);
}

#[tokio::test]
async fn taste_evidence_cites_only_live_journals_and_turns_of_its_own_agent_and_speakers() {
    let database = support::database("grants_taste_evidence");
    let alpha = agent(&database, "alpha").await;
    let taste: i64 = alpha
        .query_one(TASTE, &[&"grid sorting"])
        .await
        .unwrap()
        .get(0);
    for (uid, source) in [
        ("journal", "heart"),
        ("turn", "agent"),
        ("forgotten_journal", "heart"),
        ("forgotten_turn", "agent"),
    ] {
        alpha.execute(MESSAGE, &[&uid, &source]).await.unwrap();
    }
    alpha
        .execute(
            "UPDATE memory.messages SET forgotten_at = now() WHERE uid LIKE 'forgotten_%'",
            &[],
        )
        .await
        .unwrap();
    alpha
        .execute(
            "INSERT INTO memory.messages (agent_id, uid, source, speaker, speaker_ref, role, content_sha256)
             VALUES ('alpha', 'other_agent', 'agent', 'agent', 'agent:beta', 'assistant', 'synthetic'),
                    ('alpha', 'unnamed_agent', 'agent', 'agent', NULL, 'assistant', 'synthetic'),
                    ('alpha', 'outsider', 'agent', 'outside', 'relay:guest', 'user', 'synthetic')",
            &[],
        )
        .await
        .unwrap();
    let beta = agent(&database, "beta").await;
    for (uid, source) in [("foreign_journal", "heart"), ("foreign_turn", "agent")] {
        beta.execute(MESSAGE, &[&uid, &source]).await.unwrap();
    }

    for (journal, turns) in [
        ("missing", &["turn"][..]),
        ("forgotten_journal", &["turn"]),
        ("foreign_journal", &["turn"]),
        ("journal", &["turn", "missing"]),
        ("journal", &["turn", "forgotten_turn"]),
        ("journal", &["turn", "foreign_turn"]),
        ("journal", &["journal"]),
        ("journal", &["turn", "other_agent"]),
        ("journal", &["turn", "unnamed_agent"]),
        ("journal", &["turn", "outsider"]),
    ] {
        assert_eq!(
            refusal(alpha.execute(EVIDENCE, &[&taste, &journal, &turns]).await),
            SqlState::CHECK_VIOLATION,
            "{journal} {turns:?}"
        );
    }
    alpha
        .execute(EVIDENCE, &[&taste, &"journal", &vec!["turn"]])
        .await
        .unwrap();
    let cited: Vec<String> = alpha
        .query_one("SELECT message_uids FROM memory.taste_evidence", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(cited, ["turn"]);
}

#[tokio::test]
async fn forgetting_a_taste_scrubs_it_and_its_evidence_and_keeps_its_history() {
    let database = support::database("grants_taste_forget");
    let alpha = agent(&database, "alpha").await;
    let taste: i64 = alpha
        .query_one(TASTE, &[&"grid sorting"])
        .await
        .unwrap()
        .get(0);
    alpha
        .execute(MESSAGE, &[&"journal", &"heart"])
        .await
        .unwrap();
    let no_turns: &[&str] = &[];
    alpha
        .execute(EVIDENCE, &[&taste, &"journal", &no_turns])
        .await
        .unwrap();
    alpha.execute(EVENT, &[&taste, &"created"]).await.unwrap();

    alpha
        .execute(
            "UPDATE memory.tastes SET status = 'forgotten', forgotten_by = 'owner' WHERE id = $1",
            &[&taste],
        )
        .await
        .unwrap();

    let row = alpha
        .query_one(
            "SELECT id, target_kind, label_hash, forgotten_on = CURRENT_DATE, forgotten_by, label FROM memory.tastes",
            &[],
        )
        .await
        .unwrap();
    let tombstone: (i64, String, Vec<u8>, bool, String, Option<String>) = (
        row.get(0),
        row.get(1),
        row.get(2),
        row.get(3),
        row.get(4),
        row.get(5),
    );
    assert_eq!(
        tombstone,
        (
            taste,
            "method".to_owned(),
            Sha256::digest(b"grid sorting").to_vec(),
            true,
            "owner".to_owned(),
            None
        )
    );
    let evidence: i64 = alpha
        .query_one("SELECT count(*) FROM memory.taste_evidence", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(evidence, 0);
    let reasons: Vec<String> = alpha
        .query(
            "SELECT reason FROM memory.taste_events ORDER BY event_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(reasons, ["created", "forgotten"]);
    assert_eq!(
        refusal(
            alpha
                .execute(EVIDENCE, &[&taste, &"journal", &no_turns])
                .await
        ),
        SqlState::FOREIGN_KEY_VIOLATION
    );
    assert_eq!(
        refusal(alpha.query_one(TASTE, &[&"grid sorting"]).await),
        SqlState::EXCLUSION_VIOLATION
    );
}

#[tokio::test]
async fn a_forgotten_taste_holds_its_label_for_90_days() {
    let database = support::database("grants_taste_cooldown");
    let alpha = agent(&database, "alpha").await;
    for (label, age) in [("grid sorting", 89), ("tile sorting", 90)] {
        alpha
            .execute(
                "INSERT INTO memory.tastes (agent_id, target_kind, label_hash, status, first_seen, forgotten_on,
                                            forgotten_by)
                 VALUES ('alpha', 'method', $1, 'forgotten', CURRENT_DATE - 100, CURRENT_DATE - $2::int, 'owner')",
                &[&Sha256::digest(label.as_bytes()).to_vec(), &age],
            )
            .await
            .unwrap();
    }

    assert_eq!(
        refusal(alpha.query_one(TASTE, &[&"grid sorting"]).await),
        SqlState::EXCLUSION_VIOLATION
    );
    alpha.query_one(TASTE, &[&"tile sorting"]).await.unwrap();
}

#[tokio::test]
async fn an_expired_candidate_goes_with_its_old_evidence_and_leaves_its_history() {
    let database = support::database("grants_taste_expiry");
    let alpha = agent(&database, "alpha").await;
    let taste: i64 = alpha
        .query_one(
            "INSERT INTO memory.tastes (agent_id, target_kind, label, valence, strength, status, origin, first_seen)
             VALUES ('alpha', 'method', 'grid sorting', 'like', 0.15, 'candidate', 'outcome', CURRENT_DATE - 14)
             RETURNING id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    for reason in ["created", "strength_changed"] {
        alpha.execute(EVENT, &[&taste, &reason]).await.unwrap();
    }
    alpha
        .execute(MESSAGE, &[&"journal", &"heart"])
        .await
        .unwrap();
    let no_turns: &[&str] = &[];
    alpha
        .execute(EVIDENCE, &[&taste, &"journal", &no_turns])
        .await
        .unwrap();
    let expire = "DELETE FROM memory.tastes WHERE id = $1";

    alpha
        .execute(
            "UPDATE memory.taste_evidence SET observed_on = CURRENT_DATE - 13",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        refusal(alpha.execute(expire, &[&taste]).await),
        SqlState::FOREIGN_KEY_VIOLATION
    );
    alpha
        .execute(
            "UPDATE memory.taste_evidence SET observed_on = CURRENT_DATE - 14",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(alpha.execute(expire, &[&taste]).await.unwrap(), 1);

    let left = alpha
        .query_one(
            "SELECT (SELECT count(*) FROM memory.tastes), (SELECT count(*) FROM memory.taste_evidence),
                    (SELECT array_agg(reason ORDER BY event_id) FROM memory.taste_events WHERE taste_id = $1)",
            &[&taste],
        )
        .await
        .unwrap();
    let left: (i64, i64, Vec<String>) = (left.get(0), left.get(1), left.get(2));
    assert_eq!(
        left,
        (
            0,
            0,
            vec!["created".to_owned(), "strength_changed".to_owned()]
        )
    );
    assert_eq!(
        refusal(
            alpha
                .execute(
                    "DELETE FROM memory.taste_events WHERE taste_id = $1",
                    &[&taste]
                )
                .await
        ),
        SqlState::CHECK_VIOLATION
    );
    assert_eq!(
        refusal(alpha.execute(EVENT, &[&taste, &"correction"]).await),
        SqlState::FOREIGN_KEY_VIOLATION
    );
}

/// Alpha's owner turns of two sessions, an agent reply, beta's owner turn and an imported (external) owner turn.
const TURNS: &str = "INSERT INTO memory.messages
    (uid, source, agent_id, session_id, role, content, content_sha256, speaker, grade, ts)
VALUES
    ('owner', 'agent', 'alpha', 'one', 'user', 'Use short lines', 'fixture', 'owner', NULL, '2025-01-01'),
    ('agent', 'agent', 'alpha', 'one', 'assistant', 'OK', 'fixture', 'agent', NULL, now()),
    ('outside', 'agent', 'beta', 'one', 'user', 'Different rule', 'fixture', 'owner', NULL, now()),
    ('lower', 'agent', 'alpha', 'one', 'user', 'Imported text', 'fixture', 'owner', 'external', now()),
    ('edit', 'agent', 'alpha', 'two', 'user', 'Use two lines', 'fixture', 'owner', NULL, '2025-01-02'),
    ('end', 'agent', 'alpha', 'two', 'user', 'Stop doing that', 'fixture', 'owner', NULL, '2025-01-03')";

const RECORD: &str =
    "SELECT memory.record_standing_rule($1::uuid, $2::text, 'conduct', $3::text, $4::text, NULL,
    $5::text, $6::text)";

async fn turns(name: &str) -> (support::Database, Client) {
    let database = support::database(name);
    let owner = connect(&database.owner_dsn()).await;
    owner.batch_execute(TURNS).await.unwrap();
    (database, owner)
}

#[tokio::test]
async fn only_an_owner_turn_of_the_calling_agents_session_records_a_standing_rule() {
    let (database, owner) = turns("grants_rule_owner_turn").await;
    let note: String = owner
        .query_one(
            "INSERT INTO memory.message_parts (message_id, ordinal, agent_id, kind, content)
             SELECT message_id, 1, agent_id, 'reply_quote', 'Keep every line' FROM memory.messages WHERE uid = 'owner'
             RETURNING 'note:' || part_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha = agent(&database, "alpha").await;
    let rule = Uuid::new_v4();
    let record = async |uid: &str| {
        alpha
            .query_one(
                RECORD,
                &[
                    &rule,
                    &uid,
                    &"agent",
                    &"agent:alpha",
                    &"Use short lines",
                    &"active",
                ],
            )
            .await
            .map(|row| row.get::<_, i32>(0))
    };

    for turn in ["agent", note.as_str(), "outside", "lower"] {
        assert_eq!(
            refusal(record(turn).await),
            SqlState::CHECK_VIOLATION,
            "{turn}"
        );
    }
    assert_eq!(record("owner").await.unwrap(), 1);
    let row = alpha
        .query_one(
            "SELECT source_uid, grade, recorded_by, said_at::date::text FROM memory.standing_rules",
            &[],
        )
        .await
        .unwrap();
    let recorded: (String, String, String, String) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    assert_eq!(
        recorded,
        (
            "owner".to_owned(),
            "owner".to_owned(),
            "agent:alpha".to_owned(),
            "2025-01-01".to_owned()
        )
    );
}

#[tokio::test]
async fn an_agent_reads_its_own_and_shared_standing_rules_and_writes_them_only_through_the_function()
 {
    let (database, _owner) = turns("grants_rule_reads").await;
    let alpha = agent(&database, "alpha").await;
    let (own, shared, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (rule, scope, target) in [
        (own, "agent", "agent:alpha"),
        (shared, "all", "*"),
        (other, "agent", "agent:beta"),
    ] {
        alpha
            .query_one(
                RECORD,
                &[
                    &rule,
                    &"owner",
                    &scope,
                    &target,
                    &"Use short lines",
                    &"active",
                ],
            )
            .await
            .unwrap();
    }
    let visible = async |client: &Client| -> BTreeSet<Uuid> {
        client
            .query("SELECT rule_id FROM memory.standing_rules", &[])
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    };

    assert_eq!(visible(&alpha).await, BTreeSet::from([own, shared]));
    let beta = agent(&database, "beta").await;
    assert_eq!(visible(&beta).await, BTreeSet::from([other, shared]));
    assert_eq!(
        refusal(
            beta.query_one(
                RECORD,
                &[
                    &own,
                    &"outside",
                    &"agent",
                    &"agent:beta",
                    &"Use short lines",
                    &"active"
                ],
            )
            .await
        ),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
    for statement in [
        "INSERT INTO memory.standing_rules DEFAULT VALUES",
        "UPDATE memory.standing_rules SET statement = 'changed'",
        "DELETE FROM memory.standing_rules",
    ] {
        assert_eq!(
            refusal(beta.execute(statement, &[]).await),
            SqlState::INSUFFICIENT_PRIVILEGE,
            "{statement}"
        );
    }
}

#[tokio::test]
async fn the_recorder_revises_a_rule_it_addressed_to_another_agent_and_only_that_agent_reads_it() {
    let (database, _owner) = turns("grants_rule_recorder").await;
    let rule = Uuid::new_v4();
    let record = async |client: &Client, uid: &str, statement: &str, status: &str| {
        client
            .query_one(
                RECORD,
                &[&rule, &uid, &"agent", &"agent:gamma", &statement, &status],
            )
            .await
            .map(|row| row.get::<_, i32>(0))
    };
    let history = async |client: &Client| -> Vec<(i32, String, String)> {
        client
            .query(
                "SELECT version, status, recorded_by FROM memory.standing_rules WHERE rule_id = $1 ORDER BY version",
                &[&rule],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect()
    };
    let alpha = agent(&database, "alpha").await;
    let beta = agent(&database, "beta").await;

    assert_eq!(
        record(&alpha, "owner", "Use short lines", "active")
            .await
            .unwrap(),
        1
    );
    assert!(history(&alpha).await.is_empty());
    assert_eq!(
        refusal(record(&beta, "outside", "Use short lines", "active").await),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
    assert_eq!(
        record(&alpha, "edit", "Use two lines", "active")
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        record(&alpha, "end", "Stop doing that", "ended")
            .await
            .unwrap(),
        3
    );
    assert!(history(&alpha).await.is_empty());
    assert!(history(&beta).await.is_empty());
    let gamma = agent(&database, "gamma").await;
    assert_eq!(
        history(&gamma).await,
        [
            (1, "replaced".to_owned(), "agent:alpha".to_owned()),
            (2, "replaced".to_owned(), "agent:alpha".to_owned()),
            (3, "ended".to_owned(), "agent:alpha".to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_place_filter_rule_keeps_its_match_and_refuses_an_external_citation() {
    let (database, _owner) = turns("grants_rule_place_filter").await;
    let alpha = agent(&database, "alpha").await;
    let rule = Uuid::new_v4();
    let filter = "SELECT memory.record_standing_rule($1::uuid, 'owner', 'filter', 'place', '*', 'channel:sample',
        'Hide duplicates', 'active', $2::text[], '{\"kind\":\"duplicate\"}')";

    assert_eq!(
        refusal(alpha.query_one(filter, &[&rule, &vec!["lower"]]).await),
        SqlState::CHECK_VIOLATION
    );
    alpha
        .query_one(filter, &[&rule, &vec!["agent"]])
        .await
        .unwrap();
    let beta = agent(&database, "beta").await;
    let row = beta
        .query_one(
            "SELECT place_ref, cites, filter_match, filtered_count FROM memory.standing_rules",
            &[],
        )
        .await
        .unwrap();
    let kept: (String, Vec<String>, serde_json::Value, i64) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    assert_eq!(
        kept,
        (
            "channel:sample".to_owned(),
            vec!["agent".to_owned()],
            serde_json::json!({"kind": "duplicate"}),
            0
        )
    );
}

#[tokio::test]
async fn standing_rule_versions_chain_atomically_never_change_and_are_forgotten_together() {
    let (database, owner) = turns("grants_rule_versions").await;
    let alpha = agent(&database, "alpha").await;
    let rule = Uuid::new_v4();
    let record = async |uid: &str, statement: &str, status: &str| {
        alpha
            .query_one(
                RECORD,
                &[&rule, &uid, &"agent", &"agent:alpha", &statement, &status],
            )
            .await
            .map(|row| row.get::<_, i32>(0))
    };
    let versions = async || -> Vec<(i32, String, Option<i32>, Option<String>)> {
        alpha
            .query(
                "SELECT version, status, replaced_by, replaced_at::date::text FROM memory.standing_rules
                 ORDER BY version",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
            .collect()
    };

    record("owner", "Use short lines", "active").await.unwrap();
    assert_eq!(
        refusal(record("edit", "", "active").await),
        SqlState::CHECK_VIOLATION
    );
    assert_eq!(versions().await, [(1, "active".to_owned(), None, None)]);
    for change in [
        "statement = 'changed'",
        "scope = 'all', agent_id = '*'",
        "source_uid = 'edit'",
    ] {
        assert_eq!(
            refusal(
                owner
                    .execute(
                        &format!("UPDATE memory.standing_rules SET {change} WHERE rule_id = $1"),
                        &[&rule],
                    )
                    .await
            ),
            SqlState::CHECK_VIOLATION,
            "{change}"
        );
    }
    assert_eq!(record("edit", "Use two lines", "active").await.unwrap(), 2);
    assert_eq!(record("end", "Stop doing that", "ended").await.unwrap(), 3);
    assert_eq!(
        versions().await,
        [
            (
                1,
                "replaced".to_owned(),
                Some(2),
                Some("2025-01-02".to_owned())
            ),
            (
                2,
                "replaced".to_owned(),
                Some(3),
                Some("2025-01-03".to_owned())
            ),
            (3, "ended".to_owned(), None, None),
        ]
    );
    assert_eq!(
        refusal(record("owner", "Use short lines", "forgotten").await),
        SqlState::CHECK_VIOLATION
    );

    owner
        .execute(
            "UPDATE memory.standing_rules SET forgotten_at = '2025-01-04' WHERE rule_id = $1 AND version = 3",
            &[&rule],
        )
        .await
        .unwrap();
    let row = alpha
        .query_one(
            "SELECT rule_id, status, statement, grade, source_uid, forgotten_at::date::text, forgotten_by
             FROM memory.standing_rules",
            &[],
        )
        .await
        .unwrap();
    let tombstone: (
        Uuid,
        String,
        Option<String>,
        String,
        Option<String>,
        String,
        String,
    ) = (
        row.get(0),
        row.get(1),
        row.get(2),
        row.get(3),
        row.get(4),
        row.get(5),
        row.get(6),
    );
    assert_eq!(
        tombstone,
        (
            rule,
            "forgotten".to_owned(),
            None,
            "owner".to_owned(),
            None,
            "2025-01-04".to_owned(),
            "owner".to_owned()
        )
    );
    assert_eq!(
        refusal(record("owner", "Use short lines", "active").await),
        SqlState::CHECK_VIOLATION
    );
}

#[tokio::test]
async fn simultaneous_first_versions_of_a_standing_rule_leave_one_active() {
    let (database, _owner) = turns("grants_rule_simultaneous").await;
    let rule = Uuid::new_v4();
    let (first, second) = (
        agent(&database, "alpha").await,
        agent(&database, "alpha").await,
    );
    let record = async |client: &Client, uid: &str| -> i32 {
        client
            .query_one(
                RECORD,
                &[
                    &rule,
                    &uid,
                    &"agent",
                    &"agent:alpha",
                    &"Use short lines",
                    &"active",
                ],
            )
            .await
            .unwrap()
            .get(0)
    };

    let (a, b) = tokio::join!(record(&first, "owner"), record(&second, "edit"));
    let mut recorded = [a, b];
    recorded.sort();
    assert_eq!(recorded, [1, 2]);
    let versions: Vec<(i32, String)> = first
        .query(
            "SELECT version, status FROM memory.standing_rules ORDER BY version",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        versions,
        [(1, "replaced".to_owned()), (2, "active".to_owned())]
    );
}
