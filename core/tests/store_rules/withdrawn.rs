//! Decisions and the sources they rest on (migration 0281, lina#765): a row is never deleted and keeps what it said,
//! its evidence cites stored sources by id, and a cited source that goes withdraws the decision from what a later
//! judgment reads, in the transaction that deletes it.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

const BODY: &str = "the ferry to Halden leaves at 07:40 from pier 3";
const ROWS: &str = "SELECT coalesce(string_agg(to_jsonb(d)::text, E'\n' ORDER BY decision_id), '') FROM permissions.decisions AS d WHERE kind <> 'withdrawn'";

struct World {
    o: Client,
    a: Client,
    b: Client,
    turn: String,
    msg: i64,
    db: support::Database,
}

async fn world(name: &str) -> World {
    let db = support::database(name);
    table! { |w| { db.lina_core(&["agent", "set", w, "--model", "test-model"]); }; "a"; "b"; }
    let o = connect(&db.owner_dsn()).await;
    let sql = "WITH c AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'a', 'app', 'x') RETURNING conversation_id)
               INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) SELECT gen_random_uuid(), 'a', conversation_id, 'complete', 'm', 'medium' FROM c RETURNING turn_id::text";
    let turn: String = one(&o, sql, &[]).await;
    let msg = message(&o, &turn, "agent:a:tool", BODY).await;
    World {
        a: agent(&db, "a").await,
        b: agent(&db, "b").await,
        o,
        turn,
        msg,
        db,
    }
}

async fn message(o: &Client, turn: &str, uid: &str, content: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id) VALUES ($1, 'agent', 'a', 'tool', $2, 'x', $3::text::uuid) RETURNING message_id";
    one(o, q, &[&uid, &content, &turn]).await
}

async fn keep_source(w: &World, message: i64, origin: &str) -> i64 {
    let q = "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body) VALUES ('a', $1::text::uuid, $2, 'web_page', $3, encode(sha256(convert_to($4::text, 'UTF8')), 'hex'), octet_length($4::text), $4::text) RETURNING source_id";
    one(&w.a, q, &[&w.turn, &message, &origin, &BODY]).await
}

async fn source_span_line(w: &World) -> (i64, i64, i64) {
    let source = keep_source(w, w.msg, "https://example.com/ferry").await;
    let span: i64 = one(&w.a, "SELECT memory.add_span($1, 0, 9)", &[&source]).await;
    let page: String = one(&w.a, "SELECT memory.page_of('person:soren', false)", &[]).await;
    let q = "SELECT memory.add_line($1, NULL, '2026-01-02'::date, $2, $3, $4)";
    let (text, messages, spans) = ("the ferry leaves early", vec![w.msg], vec![span]);
    let line: i64 = one(&w.a, q, &[&page, &text, &messages, &spans]).await;
    (source, span, line)
}

fn cites(refs: &[(&str, i64)]) -> Value {
    let refs: Vec<Value> = refs
        .iter()
        .map(|(kind, id)| json!({"kind": kind, "id": id}))
        .collect();
    json!({"sources": refs})
}

async fn decide(c: &Client, who: &str, evidence: Value) -> Result<i64, SqlState> {
    let q = "INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence) VALUES ($1, 'kept', 'take the early ferry', 'went ahead', $2) RETURNING decision_id";
    c.query_one(q, &[&who, &evidence])
        .await
        .map(|r| r.get(0))
        .map_err(|e| e.code().unwrap().clone())
}

async fn withdrawn(c: &Client) -> Vec<(i64, String, i64)> {
    let q = "SELECT (evidence->>'decision')::bigint, evidence->'gone'->>'kind', (evidence->'gone'->>'id')::bigint FROM permissions.decisions WHERE kind = 'withdrawn' ORDER BY 1, 2, 3";
    q3(c, q, &[]).await
}

async fn standing(c: &Client) -> Vec<i64> {
    let q = "SELECT decision_id FROM permissions.standing_decisions ORDER BY 1";
    q1(c, q, &[]).await
}

async fn waits_on_a_lock_or_ends<T>(c: &Client, statement: &JoinHandle<T>) {
    let q = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'";
    while count_of(c, q, &[]).await != 1 && !statement.is_finished() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_decision_row_is_never_deleted_and_only_its_undo_handle_and_spent_by_change() {
    let (db, o) = open_owner("withdrawn_rows_stay").await;
    let q = "INSERT INTO permissions.decisions (agent_id, kind, what, choice, undo) VALUES ('a', $1, 'rm notes.txt', 'ran it', '{}') RETURNING decision_id";
    let mut ids = Vec::new();
    for kind in [
        "kept",
        "undone",
        "removed",
        "refused",
        "withdrawn",
        "allowed",
    ] {
        ids.push(one::<i64>(&o, q, &[&kind]).await);
    }
    check! { err_code(o.query_one(q, &[&"forgotten"]).await) => SqlState::CHECK_VIOLATION; }
    let before: String = one(&o, ROWS, &[]).await;
    refused! { &o, SqlState::FEATURE_NOT_SUPPORTED =>
        "TRUNCATE permissions.decisions";
    }
    refused! { &o, SqlState::CHECK_VIOLATION =>
        "DELETE FROM permissions.decisions";
        "TRUNCATE permissions.decisions, permissions.call_grants";
        "UPDATE permissions.decisions SET what = 'rm other.txt'";
        "UPDATE permissions.decisions SET choice = 'asked'";
        "UPDATE permissions.decisions SET evidence = '{\"rules\": []}'";
        "UPDATE permissions.decisions SET kind = 'refused'";
        "UPDATE permissions.decisions SET agent_id = 'b'";
        "UPDATE permissions.decisions SET at = at - interval '1 day'";
    }
    refused! { &agent(&db, "a").await, SqlState::INSUFFICIENT_PRIVILEGE =>
        "DELETE FROM permissions.decisions";
        "TRUNCATE permissions.decisions";
    }
    check! { one::<String>(&o, ROWS, &[]).await => before; }
    let settle = "UPDATE permissions.decisions SET undo = jsonb_set(undo, '{after}', '[null]') WHERE decision_id = $1";
    let spend = "UPDATE permissions.decisions SET spent_by = $2 WHERE decision_id = $1";
    check! { run(&o, settle, &[&ids[0]]).await => 1; run(&o, spend, &[&ids[0], &ids[1]]).await => 1; }
}

#[tokio::test]
async fn evidence_cites_stored_sources_by_kind_and_id_and_never_carries_their_text() {
    let w = world("withdrawn_cite").await;
    table! { |sources| { assert_eq!(decide(&w.a, "a", json!({"sources": sources})).await, Err(SqlState::CHECK_VIOLATION), "{sources}"); };
        json!(BODY);
        json!([BODY]);
        json!([{"kind": "message", "id": w.msg, "text": BODY}]);
        json!([{"kind": "message", "id": w.msg.to_string()}]);
        json!([{"kind": "message"}]);
        json!([{"kind": "page", "id": w.msg}]);
    }
    check! {
        decide(&w.a, "a", cites(&[("message", w.msg + 1000)])).await => Err(SqlState::FOREIGN_KEY_VIOLATION);
        decide(&w.a, "a", cites(&[("span", w.msg)])).await => Err(SqlState::FOREIGN_KEY_VIOLATION);
        decide(&w.a, "a", cites(&[("message", w.msg)])).await.is_ok() => true;
        decide(&w.a, "a", json!({"rules": ["rm"], "kept": ["/work"]})).await.is_ok() => true;
    }
}

#[tokio::test]
async fn a_deleted_source_withdraws_every_decision_that_rests_on_it_or_on_what_went_with_it_once_the_delete_commits()
 {
    let w = world("withdrawn_cascade").await;
    let (source, span, line) = source_span_line(&w).await;
    let other = message(&w.o, &w.turn, "agent:a:other", "the kiosk sells tickets").await;
    let by_message = decide(&w.a, "a", cites(&[("message", w.msg)]))
        .await
        .unwrap();
    let by_source = decide(&w.a, "a", cites(&[("source", source)]))
        .await
        .unwrap();
    let by_span = decide(&w.a, "a", cites(&[("span", span)])).await.unwrap();
    let by_line = decide(&w.a, "a", cites(&[("line", line)])).await.unwrap();
    let by_other = decide(&w.a, "a", cites(&[("message", other)]))
        .await
        .unwrap();
    let by_rule = decide(&w.a, "a", json!({"rules": ["rm"]})).await.unwrap();
    let all = vec![by_message, by_source, by_span, by_line, by_other, by_rule];
    let before: String = one(&w.o, ROWS, &[]).await;

    let undone = format!(
        "BEGIN; SAVEPOINT s; DELETE FROM talk.messages WHERE message_id = {m}; ROLLBACK TO s; DELETE FROM memory.sources WHERE source_id = {source}; ROLLBACK",
        m = w.msg
    );
    exec(&w.o, &undone).await;
    check! { withdrawn(&w.o).await.is_empty() => true; standing(&w.o).await => all; }

    check! { run(&w.o, "DELETE FROM talk.messages WHERE message_id = $1", &[&w.msg]).await => 1; }
    let gone = [
        (by_message, "message", w.msg),
        (by_source, "source", source),
        (by_span, "span", span),
        (by_line, "line", line),
    ];
    let q = "SELECT count(*) FILTER (WHERE agent_id = 'a' AND conversation_id IS NULL AND undo IS NULL AND spent_by IS NULL), count(*) FILTER (WHERE to_jsonb(d)::text LIKE '%ferry to Halden%') FROM permissions.decisions AS d WHERE kind = 'withdrawn'";
    check! {
        withdrawn(&w.o).await => gone.map(|(d, kind, id)| (d, kind.to_owned(), id));
        standing(&w.o).await => [by_other, by_rule];
        one::<String>(&w.o, ROWS, &[]).await => before;
        r2::<i64, i64>(&w.o, q, &[]).await => (4, 0);
    }
}

#[tokio::test]
async fn a_delete_withdraws_the_decisions_its_agent_cannot_read_and_each_agent_reads_its_own() {
    let w = world("withdrawn_scope").await;
    let source = keep_source(&w, w.msg, "https://example.com/ferry").await;
    let mine = decide(&w.a, "a", cites(&[("source", source)]))
        .await
        .unwrap();
    let theirs = decide(&w.b, "b", cites(&[("source", source)]))
        .await
        .unwrap();
    let apart = decide(&w.b, "b", json!({"rules": ["rm"]})).await.unwrap();
    check! {
        standing(&w.a).await => [mine];
        run(&w.a, "DELETE FROM memory.sources WHERE source_id = $1", &[&source]).await => 1;
        withdrawn(&w.a).await => [(mine, "source".to_owned(), source)];
        withdrawn(&w.b).await => [(theirs, "source".to_owned(), source)];
        standing(&w.a).await.is_empty() => true;
        standing(&w.b).await => [apart];
        standing(&w.o).await => [apart];
    }
}

#[tokio::test]
async fn a_decision_goes_with_the_first_of_its_sources_and_once_for_each_version_deleted_together()
{
    let w = world("withdrawn_versions").await;
    let first = message(&w.o, &w.turn, "agent:a:fare", "the fare is 40").await;
    let second = message(&w.o, &w.turn, "agent:a:fare#d2", "the fare is 45").await;
    let kept = message(&w.o, &w.turn, "agent:a:pier", "pier 3").await;
    let dropped = message(&w.o, &w.turn, "agent:a:pier#d2", "pier 4").await;
    let on_first = decide(&w.a, "a", cites(&[("message", first)]))
        .await
        .unwrap();
    let on_second = decide(&w.a, "a", cites(&[("message", second)]))
        .await
        .unwrap();
    let on_both = decide(
        &w.a,
        "a",
        cites(&[("message", first), ("message", second), ("message", first)]),
    )
    .await
    .unwrap();
    let on_kept = decide(&w.a, "a", cites(&[("message", kept)]))
        .await
        .unwrap();
    let on_either = decide(&w.a, "a", cites(&[("message", kept), ("message", dropped)]))
        .await
        .unwrap();
    let q = "DELETE FROM talk.messages WHERE split_part(uid, '#', 1) = 'agent:a:fare' OR message_id = $1";
    let gone = [
        (on_first, first),
        (on_second, second),
        (on_both, first),
        (on_both, second),
        (on_either, dropped),
    ];
    check! {
        run(&w.o, q, &[&dropped]).await => 3;
        withdrawn(&w.o).await => gone.map(|(d, id)| (d, "message".to_owned(), id));
        standing(&w.o).await => [on_kept];
    }
}

#[tokio::test]
async fn a_decision_written_while_a_delete_of_its_source_is_open_waits_for_it_and_fails() {
    let w = world("withdrawn_delete_first").await;
    exec(
        &w.o,
        &format!(
            "BEGIN; DELETE FROM talk.messages WHERE message_id = {}",
            w.msg
        ),
    )
    .await;
    let (a, evidence) = (w.a, cites(&[("message", w.msg)]));
    let late = tokio::spawn(async move { decide(&a, "a", evidence).await });
    waits_on_a_lock_or_ends(&w.o, &late).await;
    exec(&w.o, "COMMIT").await;
    check! { late.await.unwrap() => Err(SqlState::FOREIGN_KEY_VIOLATION); standing(&w.o).await.is_empty() => true; }
}

#[tokio::test]
async fn a_delete_of_a_source_while_a_decision_on_it_is_open_waits_for_it_and_withdraws_it() {
    let w = world("withdrawn_writer_first").await;
    exec(&w.b, "BEGIN").await;
    let written = decide(&w.b, "b", cites(&[("message", w.msg)]))
        .await
        .unwrap();
    let (deleter, cited) = (connect(&w.db.owner_dsn()).await, w.msg);
    let delete = tokio::spawn(async move {
        run(
            &deleter,
            "DELETE FROM talk.messages WHERE message_id = $1",
            &[&cited],
        )
        .await
    });
    waits_on_a_lock_or_ends(&w.o, &delete).await;
    exec(&w.b, "COMMIT").await;
    check! {
        delete.await.unwrap() => 1;
        withdrawn(&w.o).await => [(written, "message".to_owned(), w.msg)];
        standing(&w.o).await.is_empty() => true;
    }
}
