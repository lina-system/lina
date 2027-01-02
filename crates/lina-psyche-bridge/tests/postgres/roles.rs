// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the ordinary role can reach. Another seat stands for another installation in the same
//! database.

use lina_api::backend::{StoreBackend, Uuid};
use lina_psyche_bridge::{JournalStore, PRODUCT_ID};
use psyche_system::ledger_pg::PostgresSeat;
use psyche_system::types::SourceRef;
use tokio::runtime::Runtime;

use crate::journal::{asked, key};
use crate::support::{APP, Sql, TestDb};

#[test]
fn rows_of_another_seat_can_be_neither_read_nor_changed() {
    let test = TestDb::new();
    let mut store = JournalStore::new(test.open(), test.ledger());
    store.open().unwrap();
    let request = Uuid::random().unwrap();
    store
        .append(key(request, 0), request, &asked("mine"))
        .unwrap();

    let other = Runtime::new().unwrap().block_on(async {
        let config = test.url().parse().unwrap();
        let seat = PostgresSeat::open(config, "other").await.unwrap();
        let source = SourceRef {
            id: "theirs".into(),
            revision: 0,
        };
        seat.register_source(&source).await.unwrap();
        seat.product_seat_id()
    });
    let owner = test.owner();
    let insert = "INSERT INTO product_lina_talk.contents (seat, source, log_seq, body)
                  VALUES ($1, 'theirs', 0, 'theirs')";
    assert_eq!(owner.try_execute(insert, &[&other]).unwrap(), 1);
    let all = "product_lina_talk.contents";
    assert_eq!(owner.count(all), 2);
    let mine: i64 = owner.rows("SELECT seat FROM product_lina_talk.journal")[0].get(0);
    assert_ne!(mine, other);

    let app = Sql::connect(&test.app_url());
    let bodies = || -> Vec<String> {
        let rows = app.rows("SELECT body FROM product_lina_talk.contents");
        rows.iter().map(|row| row.get(0)).collect()
    };
    let seen = |seat: i64| {
        app.run(&format!("SET app.seat_id = '{seat}'"));
        bodies()
    };
    // Without a seat it sees nothing, and naming the other seat does not help.
    assert_eq!(bodies(), Vec::<String>::new());
    assert_eq!(seen(other), Vec::<String>::new());
    assert_eq!(
        app.try_execute(insert, &[&other])
            .unwrap_err()
            .code()
            .unwrap()
            .code(),
        "42501"
    );
    let own = seen(mine);
    assert!(own.len() == 1 && own[0].contains("mine"), "{own:?}");
    for sql in [
        "UPDATE product_lina_talk.contents SET body = 'x' WHERE seat = $1",
        "DELETE FROM product_lina_talk.contents WHERE seat = $1",
    ] {
        assert_eq!(app.try_execute(sql, &[&other]).unwrap(), 0);
    }
    assert!(app.try_execute(insert, &[&other]).is_err());
    let steal = "UPDATE product_lina_talk.contents SET seat = $1";
    assert!(app.try_execute(steal, &[&other]).is_err());
    let kept = owner.rows("SELECT body FROM product_lina_talk.contents WHERE source = 'theirs'");
    assert_eq!(kept[0].get::<_, String>(0), "theirs");

    // The stores use this role and nothing stronger.
    let users = owner.rows(
        "SELECT DISTINCT usename::text FROM pg_locks JOIN pg_stat_activity USING (pid)
         WHERE locktype = 'advisory' AND datname = current_database()",
    );
    let users: Vec<String> = users.iter().map(|row| row.get(0)).collect();
    assert_eq!(users, [APP]);
    assert_eq!(PRODUCT_ID, "lina");
}
