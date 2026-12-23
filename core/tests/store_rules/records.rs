//! Typed records (migration 0380, lina#10): holder isolation, the message an entry must rest on, totals across versions
//! and units, and removal with the message. Every type and value here is invented.

use lina_core::memory::records::{self, Contract, Days, Observation, RecordType};
use lina_core::store::{AgentId, Store, StoreError};
use serde_json::{Value, json};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const DAY: &str = "2026-12-05";
const ADD: &str = "SELECT entry FROM memory.add_record('walk', 1, '{\"distance\": 3}', '2026-12-05', $1, NULL, $2)";

fn alpha() -> AgentId {
    AgentId::new("alpha")
}

async fn message(o: &Client, uid: &str, agent: &str, holder: &str, speaker: &str) -> i64 {
    let role = if speaker == "agent" {
        "assistant"
    } else {
        "user"
    };
    one(
        o,
        "INSERT INTO talk.messages (uid, source, agent_id, holder, role, speaker, scope, content, content_sha256, ts, native)
         VALUES ($1, 'agent', $2, $3, $4, $5, 'agent', 'A walk.', 'x', now(),
             '{\"input\": {\"client\": \"web\", \"parts\": [{\"type\": \"image\"}]}}') RETURNING message_id",
        &[&uid, &agent, &holder, &role, &speaker],
    )
    .await
}

fn walk(fields: Value) -> Contract {
    Contract::parse(json!({"title": "Walk", "fields": fields})).unwrap()
}

fn kilometres() -> Contract {
    walk(
        json!([{"name": "distance", "type": "number", "required": true, "unit": "km", "total": true}]),
    )
}

async fn declare(s: &Store, contract: &Contract) -> i32 {
    s.shared(async |tx| records::declare(tx, &RecordType::parse("walk").unwrap(), contract).await)
        .await
        .unwrap()
}

async fn add(s: &Store, uid: &str, id: i64, given: Value) -> Result<records::Added, StoreError> {
    s.scoped(&alpha(), async |tx| {
        let of = records::type_named(tx, "walk").await?.unwrap();
        let observation = Observation {
            of: &of,
            fields: of.contract.accept(given.as_object().unwrap()).unwrap(),
            day: DAY.parse().unwrap(),
            message_id: id,
            message_uid: uid,
            photo: Some(0),
        };
        records::add(tx, &observation).await
    })
    .await
}

async fn entries(o: &Client) -> (i64, i64, i64) {
    r3(o, "SELECT (SELECT count(*) FROM memory.record_entries), (SELECT count(*) FROM memory.record_revisions), (SELECT count(*) FROM memory.record_sources)", &[]).await
}

#[tokio::test]
async fn an_entry_is_read_by_its_person_only_and_written_only_from_that_persons_live_message() {
    let (db, o) = open_owner("records_isolation").await;
    let s = Store::connect(&db.app_dsn(), 2).await.unwrap();
    declare(&s, &kilometres()).await;
    let person: i64 = one(&o, "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id", &[]).await;
    let other = format!("roster:{person}");
    let mine = message(&o, "alpha:mine", "alpha", "owner", "owner").await;
    let entry = add(&s, "alpha:mine", mine, json!({"distance": 3}))
        .await
        .unwrap()
        .id;

    // Every agent of the person reads it; another person reads neither the entry nor where its photo is.
    let read = async |agent: &str, holder: &str| {
        s.scoped(&AgentId::new(agent), async |tx| {
            tx.execute("SELECT set_config('lina.holder', $1, true)", &[&holder])
                .await?;
            let day = DAY.parse().unwrap();
            Ok((
                records::detail(tx, entry).await?.is_some(),
                records::photo(tx, entry).await?.is_some(),
                records::list(tx, "walk", Days::new(day, day).unwrap())
                    .await?
                    .len(),
                records::totals(tx, "walk", Days::new(day, day).unwrap())
                    .await?
                    .len(),
            ))
        })
        .await
        .unwrap()
    };
    check! {
        read("beta", "owner").await => (true, true, 1, 1);
        read("alpha", &other).await => (false, false, 0, 0);
    }

    let app = agent(&db, "alpha").await;
    let theirs = message(&o, "alpha:theirs", "alpha", &other, "owner").await;
    let elsewhere = message(&o, "beta:mine", "beta", "owner", "owner").await;
    let outside = message(&o, "alpha:outside", "alpha", "owner", "outside").await;
    let said = message(&o, "alpha:said", "alpha", "owner", "agent").await;
    let gone = message(&o, "alpha:gone", "alpha", "owner", "owner").await;
    run(
        &o,
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&gone],
    )
    .await;
    for id in [theirs, elsewhere, outside, said, gone] {
        check! { err_code(app.query(ADD, &[&id, &format!("key-{id}")]).await) => SqlState::INSUFFICIENT_PRIVILEGE; }
    }
    refused! { &app, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE memory.record_revisions SET fields = '{}'";
        "DELETE FROM memory.record_entries";
        "INSERT INTO memory.record_types (record_type, version, contract) VALUES ('run', 1, '{}')";
        "SELECT memory.remove_records_for_message(1)";
    }
    check! { entries(&o).await => (1, 1, 1); }
}

#[tokio::test]
async fn a_total_covers_one_unit_and_names_the_entries_it_leaves_out() {
    let (db, o) = open_owner("records_totals").await;
    let s = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let miles = walk(json!([
        {"name": "distance", "type": "number", "required": true, "unit": "mi", "total": true},
        {"name": "steps", "type": "number", "total": true},
        {"name": "pulse", "type": "number"},
    ]));
    let mut ids = Vec::new();
    for (contract, version, values) in [
        (
            kilometres(),
            1,
            vec![
                json!({"distance": 0.1}),
                json!({"distance": 0.2}),
                json!({}),
            ],
        ),
        (
            miles,
            2,
            vec![json!({"distance": 2, "steps": 4000, "pulse": 90})],
        ),
    ] {
        check! {
            declare(&s, &contract).await => version;
            declare(&s, &contract).await => version;
        }
        for given in values {
            let uid = format!("alpha:walk-{}", ids.len());
            let id = message(&o, &uid, "alpha", "owner", "owner").await;
            ids.push(add(&s, &uid, id, given).await.unwrap().id);
        }
    }
    let day = DAY.parse().unwrap();
    let totals = s
        .shared(async |tx| records::totals(tx, "walk", Days::new(day, day).unwrap()).await)
        .await
        .unwrap();
    let mut read: Vec<_> = totals
        .iter()
        .map(|t| {
            (
                t.field.as_str(),
                t.unit.as_deref(),
                t.value.as_ref().unwrap().to_string(),
                t.unknown.clone(),
            )
        })
        .collect();
    read.sort();
    check! {
        read => vec![
            ("distance", Some("km"), "0.3".to_owned(), vec![ids[2]]),
            ("distance", Some("mi"), "2".to_owned(), vec![]),
            // The first version has no steps, so those walks are unknown, not zero.
            ("steps", None, "4000".to_owned(), ids[..3].to_vec()),
        ];
    }
}

#[tokio::test]
async fn an_entry_goes_with_its_message_even_when_it_is_written_while_the_message_is_forgotten() {
    let (db, o) = open_owner("records_forget").await;
    let s = Store::connect(&db.app_dsn(), 2).await.unwrap();
    declare(&s, &kilometres()).await;
    let forgotten = message(&o, "alpha:forgotten", "alpha", "owner", "owner").await;
    let deleted = message(&o, "alpha:deleted", "alpha", "owner", "owner").await;
    let kept = message(&o, "alpha:kept", "alpha", "owner", "owner").await;
    add(&s, "alpha:deleted", deleted, json!({"distance": 2}))
        .await
        .unwrap();
    let stays = add(&s, "alpha:kept", kept, json!({"distance": 1}))
        .await
        .unwrap()
        .id;

    let mut writer = agent(&db, "alpha").await;
    let tx = writer.transaction().await.unwrap();
    tx.query_one(ADD, &[&forgotten, &"first"]).await.unwrap();
    let forgetter = connect(&db.owner_dsn()).await;
    let pid: i32 = one(&forgetter, "SELECT pg_backend_pid()", &[]).await;
    let forget = tokio::spawn(async move {
        run(
            &forgetter,
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&forgotten],
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !one::<bool>(&o, "SELECT cardinality(pg_blocking_pids($1)) > 0", &[&pid]).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the forget waits for the write");
    tx.commit().await.unwrap();
    check! { forget.await.unwrap() => 1; }
    run(
        &o,
        "DELETE FROM talk.messages WHERE message_id = $1",
        &[&deleted],
    )
    .await;

    let left: Vec<Uuid> = q1(&o, "SELECT entry_id FROM memory.record_entries", &[]).await;
    check! {
        left => vec![stays];
        entries(&o).await => (1, 1, 1);
        err_code(writer.query(ADD, &[&forgotten, &"first"]).await) => SqlState::INSUFFICIENT_PRIVILEGE;
    }
}

#[tokio::test]
async fn forgetting_a_correction_puts_the_newest_revision_left_in_force() {
    let (db, o) = open_owner("records_correction").await;
    let s = Store::connect(&db.app_dsn(), 2).await.unwrap();
    declare(&s, &kilometres()).await;
    let first = message(&o, "alpha:first", "alpha", "owner", "owner").await;
    let fix = message(&o, "alpha:fix", "alpha", "owner", "owner").await;
    let id = add(&s, "alpha:first", first, json!({"distance": 3}))
        .await
        .unwrap()
        .id;
    // Nothing writes a second revision yet (lina#11).
    for sql in [
        "UPDATE memory.record_revisions SET replaced_at = now() WHERE entry_id = $1 AND $2::bigint > 0",
        "INSERT INTO memory.record_revisions (entry_id, revision, holder, type_version, fields, day, observed_at, grade, source_key, recorded_by)
         SELECT entry_id, 2, holder, type_version, '{\"distance\": 5}', day, observed_at, grade, 'fix', recorded_by
         FROM memory.record_revisions WHERE entry_id = $1 AND $2::bigint > 0",
        "INSERT INTO memory.record_sources (entry_id, revision, holder, source_agent, message_id, message_uid)
         VALUES ($1, 2, 'owner', 'alpha', $2, 'alpha:fix')",
    ] {
        run(&o, sql, &[&id, &fix]).await;
    }
    run(
        &o,
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&fix],
    )
    .await;
    let left = s
        .shared(async |tx| records::detail(tx, id).await)
        .await
        .unwrap()
        .unwrap();
    check! {
        (left.entry.revision, left.entry.fields[0].value.clone()) => (1, json!(3));
        left.revisions.len() => 1;
    }
}
