//! Sources (migration 0183): an original an agent read is kept whole or, above the limit, by reference; the app role
//! never changes one, an agent reads only its own, and a source goes with the message that carried it.

use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{agent, connect, support};

/// Korean, accented Latin and CJK beside ASCII: a byte offset and a character offset differ from the first word on.
const BODY: &str = "안녕하세요, the café sells ñandú pies at 3 € each / 가나다라 日本語 end";
const REFERENCE_BYTES: i64 = 8 * 1024 * 1024 + 1;

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

struct World {
    owner: Client,
    a: Client,
    b: Client,
    a_turn: String,
    a_message: i64,
}

/// A turn and a stored message in it for each of two agents, and a connection for each.
async fn world(name: &str) -> World {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    database.lina_core(&["agent", "set", "b", "--model", "test-model"]);
    let owner = connect(&database.owner_dsn()).await;
    let mut turns = Vec::new();
    for who in ["a", "b"] {
        let conversation: String = owner
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await
            .unwrap()
            .get(0);
        let turn: String = owner
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await
            .unwrap()
            .get(0);
        owner
            .execute(
                "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1::text::uuid, $2, 'app', 'x')",
                &[&conversation, &who],
            )
            .await
            .unwrap();
        owner
            .execute(
                "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1::text::uuid, $2, $3::text::uuid, 'complete', 'm', 'medium')",
                &[&turn, &who, &conversation],
            )
            .await
            .unwrap();
        let message: i64 = owner
            .query_one(
                "INSERT INTO memory.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
                 VALUES ('agent:' || $1::text || ':tool', 'agent', $1, 'tool', 'result', 'x', $2::text::uuid)
                 RETURNING message_id",
                &[&who, &turn],
            )
            .await
            .unwrap()
            .get(0);
        turns.push((turn, message));
    }
    let a = turns.swap_remove(0);
    World {
        owner,
        a: agent(&database, "a").await,
        b: agent(&database, "b").await,
        a_turn: a.0,
        a_message: a.1,
    }
}

/// What the core does for a held text: one row, written by the agent's own connection.
async fn keep(
    client: &Client,
    who: &str,
    turn: &str,
    message: i64,
    origin: &str,
    body: &str,
) -> i64 {
    client
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ($1, $2::text::uuid, $3, 'web_page', $4, $5, $6, $7) RETURNING source_id",
            &[
                &who,
                &turn,
                &message,
                &origin,
                &digest(body),
                &(body.len() as i64),
                &body,
            ],
        )
        .await
        .unwrap()
        .get(0)
}

async fn keep_reference(client: &Client, who: &str, turn: &str, message: i64) -> i64 {
    client
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ($1, $2::text::uuid, $3, 'file', '/data/huge.log', $4, $5, NULL) RETURNING source_id",
            &[&who, &turn, &message, &digest("huge"), &REFERENCE_BYTES],
        )
        .await
        .unwrap()
        .get(0)
}
async fn count(client: &Client, sql: &str, id: i64) -> i64 {
    client.query_one(sql, &[&id]).await.unwrap().get(0)
}

async fn refused(client: &Client, sql: &str) -> SqlState {
    client
        .batch_execute(sql)
        .await
        .unwrap_err()
        .code()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn the_app_role_cannot_change_a_source_and_another_agent_cannot_read_or_forget_it() {
    let w = world("sources_grants").await;
    let source = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;

    assert_eq!(
        refused(&w.a, "UPDATE memory.sources SET body = 'other'").await,
        SqlState::INSUFFICIENT_PRIVILEGE
    );
    assert_eq!(
        w.b.query("SELECT 1 FROM memory.sources", &[])
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        w.b.execute("DELETE FROM memory.sources", &[])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        count(
            &w.owner,
            "SELECT count(*) FROM memory.sources WHERE source_id = $1",
            source
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_source_has_its_body_unless_it_is_above_the_limit_and_goes_with_its_message() {
    let w = world("sources_held").await;
    let held = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let reference = keep_reference(&w.a, "a", &w.a_turn, w.a_message).await;

    // A small original with no body, and a body said to be above the limit, are both refused.
    for row in [
        "(8388608, NULL)".to_owned(),
        format!("({REFERENCE_BYTES}, 'text')"),
    ] {
        let insert = format!(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             SELECT agent_id, turn_id, message_id, kind, 'elsewhere', sha256, b.bytes, b.body
             FROM memory.sources, (VALUES {row}) AS b(bytes, body) WHERE source_id = {held}"
        );
        assert_eq!(
            refused(&w.a, &insert).await,
            SqlState::CHECK_VIOLATION,
            "{row}"
        );
    }
    // The same original again in the turn is one row.
    assert_eq!(
        refused(
            &w.a,
            &format!(
                "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
                 SELECT agent_id, turn_id, message_id, kind, origin, sha256, bytes, body
                 FROM memory.sources WHERE source_id = {held}"
            )
        )
        .await,
        SqlState::UNIQUE_VIOLATION
    );

    w.a.execute(
        "DELETE FROM memory.messages WHERE message_id = $1",
        &[&w.a_message],
    )
    .await
    .unwrap();
    for source in [held, reference] {
        assert_eq!(
            count(
                &w.owner,
                "SELECT count(*) FROM memory.sources WHERE source_id = $1",
                source
            )
            .await,
            0
        );
    }
}
