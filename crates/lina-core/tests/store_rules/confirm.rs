//! Who confirms an external line (migration 0167): the person's message to the calling agent, or an external message
//! from another room than the line's sources.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{agent, connect, support};

const ROOM_A: &str = "messages:discord:room-a";
const ROOM_B: &str = "messages:discord:room-b";

async fn refused(client: &Client, sql: &str) -> SqlState {
    client
        .batch_execute(sql)
        .await
        .unwrap_err()
        .code()
        .unwrap()
        .clone()
}

/// One stored message, checked to carry the speaker and grade the case needs. The person's turn to an agent names its
/// speaker, as a finished turn does; the store decides every other row's.
async fn message(owner: &Client, uid: &str, agent: Option<&str>, role: &str, room: &str) -> i64 {
    let (source, scope) = match agent {
        Some(_) => ("agent", "agent"),
        None => ("messages", "agents"),
    };
    let speaker = (agent.is_some() && role == "user").then_some("owner");
    let row = owner
        .query_one(
            "INSERT INTO memory.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256,
                 conversation_id)
             VALUES ($1, $2, $3, $4, $5, $6, 'the ferry leaves at nine', 'x', $7)
             RETURNING message_id, speaker, grade",
            &[&uid, &source, &agent, &scope, &role, &speaker, &room],
        )
        .await
        .unwrap();
    let kind = match (agent, role) {
        (None, _) => ("outside", "external"),
        (Some(_), "user") => ("owner", "owner"),
        (Some(_), _) => ("agent", "agent"),
    };
    assert_eq!((row.get(1), row.get(2)), kind, "{uid}");
    row.get(0)
}

/// An external line on *page*, drawn from *source*.
async fn line(alpha: &Client, page: &str, text: &str, source: i64) -> i64 {
    alpha
        .query_one(
            "SELECT brain.add_line($1, NULL, current_date, $2, ARRAY[$3::bigint])",
            &[&page, &text, &source],
        )
        .await
        .unwrap()
        .get(0)
}

async fn confirmed_by(owner: &Client, line: i64) -> Option<i64> {
    owner
        .query_one(
            "SELECT confirmed_by FROM brain.lines WHERE line_id = $1 AND grade = 'external'",
            &[&line],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn confirm_line_takes_the_persons_message_to_the_caller_or_an_external_one_of_another_room() {
    let database = support::database("confirm_line");
    let owner = connect(&database.owner_dsn()).await;
    let source = message(&owner, "messages:source", None, "user", ROOM_A).await;
    let reply = message(
        &owner,
        "alpha:reply",
        Some("alpha"),
        "assistant",
        "app-alpha",
    )
    .await;
    let to_beta = message(&owner, "beta:said", Some("beta"), "user", "app-beta").await;
    let same_room = message(&owner, "messages:same-room", None, "user", ROOM_A).await;
    let to_alpha = message(&owner, "alpha:said", Some("alpha"), "user", "app-alpha").await;
    let other_room = message(&owner, "messages:other-room", None, "user", ROOM_B).await;
    let alpha = agent(&database, "alpha").await;
    let page: String = alpha
        .query_one("SELECT brain.person_page('person:tavi', false)", &[])
        .await
        .unwrap()
        .get(0);
    let first = line(&alpha, &page, "the ferry leaves at nine", source).await;
    let second = line(&alpha, &page, "the ferry is red", source).await;

    for by in [reply, to_beta, same_room] {
        let sql = format!("SELECT brain.confirm_line({first}, {by})");
        assert_eq!(
            refused(&alpha, &sql).await,
            SqlState::INSUFFICIENT_PRIVILEGE,
            "{sql}"
        );
        assert_eq!(confirmed_by(&owner, first).await, None, "{sql}");
    }

    for (line, by) in [(first, to_alpha), (second, other_room)] {
        alpha
            .execute("SELECT brain.confirm_line($1, $2)", &[&line, &by])
            .await
            .unwrap();
        assert_eq!(confirmed_by(&owner, line).await, Some(by));
    }
}
