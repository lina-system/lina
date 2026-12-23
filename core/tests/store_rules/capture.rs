//! Capture rules (migration 0380, lina#1966): rows stay with their holder, `lina_app` writes originals and coverage only
//! through the store's functions, and coverage and switches are append-only for the owner role too.

use tokio_postgres::error::SqlState;

use crate::*;

const KEEP: &str = "SELECT outcome FROM capture.keep_original(
    (SELECT source_id FROM capture.sources WHERE instance = 'desk'), 'stream', $1, NULL, $2, '{}', now(), NULL, now())";

async fn add_source(c: &Client) {
    exec(
        c,
        "INSERT INTO capture.sources (instance, kind, observes, device, description, stall_after_seconds, enabled)
         VALUES ('desk', 'stream', 'screen', 'laptop', 'A screen.', 60, true)",
    )
    .await;
}

#[tokio::test]
async fn capture_rows_stay_with_their_holder_even_when_two_share_a_payload() {
    let (db, owner) = open_owner("capture_holders").await;
    let person: i64 = one(
        &owner,
        "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
        &[],
    )
    .await;
    let (mine, theirs) = (connect(&db.app_dsn()).await, connect(&db.app_dsn()).await);
    exec(&theirs, &format!("SET lina.holder = 'roster:{person}'")).await;
    let mut ids = Vec::new();
    for (c, only) in [(&mine, "Only mine."), (&theirs, "Only theirs.")] {
        add_source(c).await;
        for (event, text) in [("e1", "Shared words."), ("e2", only)] {
            let outcome: String = one(c, KEEP, &[&event, &text]).await;
            assert_eq!(outcome, "kept");
        }
        ids.push(one::<uuid::Uuid>(c, "SELECT source_id FROM capture.sources", &[]).await);
        let told: String = one(
            c,
            "SELECT capture.record_coverage(source_id, now() - interval '1 minute', now(), 'on', NULL, now(), NULL, 0)
             FROM capture.sources",
            &[],
        )
        .await;
        assert_eq!(told, "recorded");
    }
    assert_eq!(
        count_of(&owner, "SELECT count(*) FROM capture.payloads", &[]).await,
        3
    );
    for (c, only, foreign) in [
        (&mine, "Only mine.", ids[1]),
        (&theirs, "Only theirs.", ids[0]),
    ] {
        let texts = query_strs(c, "SELECT text FROM capture.payloads ORDER BY text").await;
        assert_eq!(texts, [only, "Shared words."]);
        for table in ["sources", "coverage", "switches"] {
            assert_eq!(
                count_of(c, &format!("SELECT count(*) FROM capture.{table}"), &[]).await,
                1
            );
        }
        assert_eq!(
            count_of(c, "SELECT count(*) FROM capture.counted_originals", &[]).await,
            2
        );
        assert_eq!(
            run(
                c,
                "UPDATE capture.sources SET enabled = false WHERE source_id = $1",
                &[&foreign]
            )
            .await,
            0
        );
        let kept: String = one(
            c,
            "SELECT outcome FROM capture.keep_original($1, 'stream', 'e9', NULL, 'x', '{}', now(), NULL, now())",
            &[&foreign],
        )
        .await;
        let told: String = one(
            c,
            "SELECT capture.record_coverage($1, now() - interval '9 minutes', now(), 'on', NULL, NULL, NULL, 0)",
            &[&foreign],
        )
        .await;
        assert_eq!((kept.as_str(), told.as_str()), ("missing", "missing"));
    }
}

#[tokio::test]
async fn only_the_store_grades_originals_and_nothing_rewrites_coverage() {
    let (db, owner) = open_owner("capture_writes").await;
    let app = connect(&db.app_dsn()).await;
    add_source(&app).await;
    let outcome: String = one(&app, KEEP, &[&"e1", &"Words."]).await;
    assert_eq!(outcome, "kept");
    exec(
        &app,
        "SELECT capture.record_coverage(source_id, now() - interval '1 minute', now(), 'on', NULL, now(), NULL, 0)
         FROM capture.sources",
    )
    .await;
    refused! { &app, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO capture.sources (instance, kind, observes, device, description, stall_after_seconds, enabled, grade)
         VALUES ('raised', 'stream', 'screen', 'laptop', 'x', 60, true, 'owner')";
        "UPDATE capture.sources SET first_read_at = NULL";
        "DELETE FROM capture.sources";
        "INSERT INTO capture.payloads (sha256, text) VALUES (repeat('a', 64), 'unmasked')";
        "INSERT INTO capture.originals (source_id) SELECT source_id FROM capture.sources";
        "UPDATE capture.originals SET grade = 'owner'";
        "DELETE FROM capture.originals";
        "INSERT INTO capture.coverage (source_id) SELECT source_id FROM capture.sources";
        "UPDATE capture.coverage SET last_read_at = now()";
        "DELETE FROM capture.coverage";
        "INSERT INTO capture.switches (source_id, holder, enabled, at) SELECT source_id, holder, true, now() FROM capture.sources";
        "UPDATE capture.switches SET at = now()";
        "DELETE FROM capture.switches";
    }
    refused! { &owner, SqlState::CHECK_VIOLATION =>
        "UPDATE capture.sources SET grade = 'owner'";
        "UPDATE capture.originals SET fields = '{\"title\": \"other\"}'";
        "UPDATE capture.coverage SET dropped = 5";
        "DELETE FROM capture.coverage";
        "TRUNCATE capture.coverage";
        "UPDATE capture.switches SET enabled = true";
        "DELETE FROM capture.switches";
        "TRUNCATE capture.switches";
    }
}
