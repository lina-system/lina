//! Who confirms an external line (migration 0173): the person's message to the calling agent, or an external message
//! from another room than the line's sources.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

const ROOM_A: &str = "messages:discord:room-a";
const ROOM_B: &str = "messages:discord:room-b";

async fn message(o: &Client, uid: &str, ag: Option<&str>, role: &str, room: &str) -> i64 {
    let (source, scope) = match ag {
        Some(_) => ("agent", "agent"),
        None => ("messages", "agents"),
    };
    let speaker = (ag.is_some() && role == "user").then_some("owner");
    let q = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256, conversation_id) VALUES ($1, $2, $3, $4, $5, $6, 'the ferry leaves at nine', 'x', $7) RETURNING message_id, speaker, grade";
    let (id, s, g): (i64, String, String) =
        r3(o, q, &[&uid, &source, &ag, &scope, &role, &speaker, &room]).await;
    let want = match (ag, role) {
        (None, _) => ("outside", "external"),
        (Some(_), "user") => ("owner", "owner"),
        (Some(_), _) => ("agent", "agent"),
    };
    assert_eq!((s.as_str(), g.as_str()), want);
    id
}

async fn confirmed_by(o: &Client, line: i64) -> Option<i64> {
    one(
        o,
        "SELECT confirmed_by FROM memory.lines WHERE line_id = $1 AND grade = 'external'",
        &[&line],
    )
    .await
}

#[tokio::test]
async fn confirm_line_takes_the_persons_message_to_the_caller_or_an_external_one_of_another_room() {
    let (db, o) = open_owner("confirm_line").await;
    let (source, reply, to_beta, same_room, to_alpha, other_room) = (
        message(&o, "messages:source", None, "user", ROOM_A).await,
        message(&o, "alpha:reply", Some("alpha"), "assistant", "app-alpha").await,
        message(&o, "beta:said", Some("beta"), "user", "app-beta").await,
        message(&o, "messages:same-room", None, "user", ROOM_A).await,
        message(&o, "alpha:said", Some("alpha"), "user", "app-alpha").await,
        message(&o, "messages:other-room", None, "user", ROOM_B).await,
    );
    let alpha = agent(&db, "alpha").await;
    let page: String = one(&alpha, "SELECT memory.page_of('person:tavi', false)", &[]).await;
    let add = async |t: &str| {
        one::<i64>(
            &alpha,
            "SELECT memory.add_line($1, NULL, current_date, $2, ARRAY[$3::bigint])",
            &[&page, &t, &source],
        )
        .await
    };
    let (first, second) = (
        add("the ferry leaves at nine").await,
        add("the ferry is red").await,
    );
    table! { |by| { seq! {
        assert_refused(&alpha, &format!("SELECT memory.confirm_line({first}, {by})"), SqlState::INSUFFICIENT_PRIVILEGE).await;
        assert_eq!(confirmed_by(&o, first).await, None);
    } }; reply; to_beta; same_room; }
    table! { |(line, by)| { seq! {
        run(&alpha, "SELECT memory.confirm_line($1, $2)", &[&line, &by]).await;
        assert_eq!(confirmed_by(&o, line).await, Some(by));
    } }; (first, to_alpha); (second, other_room); }
}

#[tokio::test]
async fn deleting_a_confirming_message_withdraws_and_records_only_its_own_confirmation() {
    let (db, o) = open_owner("confirm_deleted").await;
    let (source, gone, kept) = (
        message(&o, "messages:source", None, "user", ROOM_A).await,
        message(&o, "alpha:gone", Some("alpha"), "user", "app-alpha").await,
        message(&o, "alpha:kept", Some("alpha"), "user", "app-alpha").await,
    );
    let alpha = agent(&db, "alpha").await;
    for own in [false, true] {
        let page: String = one(&alpha, "SELECT memory.page_of('person:tavi', $1)", &[&own]).await;
        let mut lines = Vec::new();
        for (text, by) in [
            ("the ferry leaves at nine", gone),
            ("the ferry is red", kept),
        ] {
            let line: i64 = one(
                &alpha,
                "SELECT memory.add_line($1, NULL, current_date, $2, ARRAY[$3::bigint])",
                &[&page, &text, &source],
            )
            .await;
            run(&alpha, "SELECT memory.confirm_line($1, $2)", &[&line, &by]).await;
            lines.push(line);
        }
        run(
            &alpha,
            "SELECT memory.set_compiled($1, 'The red ferry leaves at nine.')",
            &[&page],
        )
        .await;
        exec(&o, "BEGIN").await;
        run(
            &o,
            "DELETE FROM talk.messages WHERE message_id = $1",
            &[&gone],
        )
        .await;
        let events = "SELECT line_id, sources FROM memory.line_events WHERE kind = 'unconfirmed' AND line_id = ANY ($1)";
        check! {
            confirmed_by(&o, lines[0]).await => None;
            confirmed_by(&o, lines[1]).await => Some(kept);
            q2::<i64, Vec<i64>>(&o, events, &[&lines]).await => [(lines[0], vec![gone])];
            one::<String>(&o, "SELECT compiled_truth FROM memory.pages WHERE slug = $1", &[&page]).await => "";
        }
        exec(&o, "ROLLBACK").await;
    }
}

#[tokio::test]
async fn a_confirmation_that_waits_for_its_message_to_be_forgotten_is_refused() {
    let (db, o) = open_owner("confirm_race").await;
    let source = message(&o, "messages:source", None, "user", ROOM_A).await;
    let said = message(&o, "alpha:said", Some("alpha"), "user", "app-alpha").await;
    let alpha = agent(&db, "alpha").await;
    let line: i64 = one(
        &alpha,
        "SELECT memory.add_line(memory.page_of('person:tavi', false), NULL, current_date, 'the ferry is red', ARRAY[$1::bigint])",
        &[&source],
    )
    .await;
    let watch = connect(&db.owner_dsn()).await;
    exec(&o, "BEGIN").await;
    run(
        &o,
        "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE message_id = $1",
        &[&said],
    )
    .await;
    let forget = async {
        let waiting = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock')";
        let blocked = async { while !one::<bool>(&watch, waiting, &[]).await {} };
        tokio::time::timeout(std::time::Duration::from_secs(30), blocked)
            .await
            .expect("the confirmation waits for the message");
        exec(&o, "COMMIT").await;
    };
    let confirm = format!("SELECT memory.confirm_line({line}, {said})");
    tokio::join!(
        assert_refused(&alpha, &confirm, SqlState::INSUFFICIENT_PRIVILEGE),
        forget
    );
    assert_eq!(confirmed_by(&o, line).await, None);
}
