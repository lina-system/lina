//! The rules the store's migrations leave on a migrated store (lina#1763): row-level security, grants, CHECK
//! constraints, triggers, views, and a migration body run twice or over existing rows. One module for each group of
//! migrations; every test gets a fresh database of the migrated store.

#[path = "store_rules/agent_skills.rs"]
mod agent_skills;
#[path = "store_rules/ask_cache.rs"]
mod ask_cache;
#[path = "store_rules/capture.rs"]
mod capture;
#[path = "store_rules/channel_confirmation.rs"]
mod channel_confirmation;
#[path = "store_rules/channel_search.rs"]
mod channel_search;
#[path = "store_rules/confirm.rs"]
mod confirm;
#[path = "store_rules/contested_facts.rs"]
mod contested_facts;
#[path = "store_rules/corrections.rs"]
mod corrections;
#[path = "store_rules/dated_checks.rs"]
mod dated_checks;
#[path = "store_rules/decision_feedback.rs"]
mod decision_feedback;
#[path = "store_rules/display_rule.rs"]
mod display_rule;
#[path = "store_rules/duties.rs"]
mod duties;
#[path = "store_rules/feed.rs"]
mod feed;
#[path = "store_rules/feed_cards.rs"]
mod feed_cards;
#[path = "store_rules/feed_preferences.rs"]
mod feed_preferences;
#[path = "store_rules/figure_checks.rs"]
mod figure_checks;
#[path = "store_rules/grants.rs"]
mod grants;
#[path = "store_rules/habits.rs"]
mod habits;
#[path = "store_rules/heart.rs"]
mod heart;
#[path = "store_rules/holder_isolation.rs"]
mod holder_isolation;
#[path = "store_rules/identity.rs"]
mod identity;
#[path = "store_rules/inner_deriver.rs"]
mod inner_deriver;
#[path = "store_rules/inner_events.rs"]
mod inner_events;
#[path = "store_rules/inner_notes.rs"]
mod inner_notes;
#[path = "store_rules/learning.rs"]
mod learning;
#[path = "store_rules/line_events.rs"]
mod line_events;
#[path = "store_rules/line_states.rs"]
mod line_states;
#[path = "store_rules/memory_pages.rs"]
mod memory_pages;
#[path = "store_rules/pages.rs"]
mod pages;
#[path = "store_rules/private_kits.rs"]
mod private_kits;
#[path = "store_rules/queued_edit.rs"]
mod queued_edit;
#[path = "store_rules/reads.rs"]
mod reads;
#[path = "store_rules/repeated.rs"]
mod repeated;
#[path = "store_rules/reports.rs"]
mod reports;
#[path = "store_rules/request_ledger.rs"]
mod request_ledger;
#[path = "store_rules/request_parts.rs"]
mod request_parts;
#[path = "store_rules/routine_promises.rs"]
mod routine_promises;
#[path = "store_rules/shared_rows.rs"]
mod shared_rows;
#[path = "store_rules/sources.rs"]
mod sources;
#[path = "store_rules/stored_files.rs"]
mod stored_files;
#[path = "store_rules/style_lines.rs"]
mod style_lines;
mod support;
#[path = "store_rules/vectors.rs"]
mod vectors;
#[path = "store_rules/withdrawn.rs"]
mod withdrawn;
#[path = "store_rules/withdrawn_grounds.rs"]
mod withdrawn_grounds;
#[path = "store_rules/world_bonds.rs"]
mod world_bonds;
#[path = "store_rules/world_events.rs"]
mod world_events;
#[path = "store_rules/world_friendships.rs"]
mod world_friendships;
#[path = "store_rules/world_responsibilities.rs"]
mod world_responsibilities;
#[path = "store_rules/world_tastes.rs"]
mod world_tastes;

use tokio_postgres::error::SqlState;
use tokio_postgres::types::{FromSqlOwned, ToSql};
use tokio_postgres::{Client, Error, NoTls};

#[allow(dead_code)]
const VECTOR: &str = "('[1' || repeat(',0', 1023) || ']')::vector";

#[macro_export]
macro_rules! check { ($($l:expr => $r:expr;)+) => { $(assert_eq!($l, $r);)+ }; }
#[macro_export]
macro_rules! seq { ($($t:tt)*) => { { $($t)* } }; }
#[macro_export]
macro_rules! table { (|$v:pat_param| $body:block; $($row:expr;)+) => { for $v in [$($row),+] $body }; }
#[macro_export]
macro_rules! refused { ($c:expr, $st:expr => $($s:expr;)+) => { $(assert_refused($c, $s, $st.clone()).await;)+ }; }
#[macro_export]
macro_rules! errs { ($($call:expr => $st:expr;)+) => { $(assert_eq!(err_code($call), $st);)+ }; }

#[allow(dead_code)]
async fn connect(dsn: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(connection);
    client
}

#[allow(dead_code)]
async fn act_as(c: &Client, agent: &str) {
    c.execute("SELECT set_config('lina.agent_id', $1, false)", &[&agent])
        .await
        .unwrap();
}

/// A connection of lina_app acting for one agent, as agents connect.
#[allow(dead_code)]
async fn agent(db: &support::Database, who: &str) -> Client {
    let c = connect(&db.app_dsn()).await;
    act_as(&c, who).await;
    c
}

#[allow(dead_code)]
async fn open_owner(name: &str) -> (support::Database, Client) {
    let db = support::database(name);
    let o = connect(&db.owner_dsn()).await;
    (db, o)
}

async fn open_world(name: &str) -> (support::Database, Client) {
    let (db, o) = open_owner(name).await;
    db.world_on();
    (db, o)
}

#[allow(dead_code)]
async fn exec(c: &Client, sql: &str) {
    c.batch_execute(sql).await.unwrap();
}
#[allow(dead_code)]
async fn run(c: &Client, sql: &str, p: &[&(dyn ToSql + Sync)]) -> u64 {
    c.execute(sql, p).await.unwrap()
}
#[allow(dead_code)]
async fn query_strs(c: &Client, sql: &str) -> Vec<String> {
    q1(c, sql, &[]).await
}
#[allow(dead_code)]
async fn count_of(c: &Client, sql: &str, p: &[&(dyn ToSql + Sync)]) -> i64 {
    one(c, sql, p).await
}
#[allow(dead_code)]
async fn one<T: FromSqlOwned>(c: &Client, sql: &str, p: &[&(dyn ToSql + Sync)]) -> T {
    c.query_one(sql, p).await.unwrap().get(0)
}
#[allow(dead_code)]
async fn q1<A: FromSqlOwned>(c: &Client, sql: &str, p: &[&(dyn ToSql + Sync)]) -> Vec<A> {
    c.query(sql, p)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}
#[allow(dead_code)]
async fn q2<A: FromSqlOwned, B: FromSqlOwned>(
    c: &Client,
    sql: &str,
    p: &[&(dyn ToSql + Sync)],
) -> Vec<(A, B)> {
    c.query(sql, p)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}
#[allow(dead_code)]
async fn q3<A: FromSqlOwned, B: FromSqlOwned, C: FromSqlOwned>(
    c: &Client,
    sql: &str,
    p: &[&(dyn ToSql + Sync)],
) -> Vec<(A, B, C)> {
    c.query(sql, p)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}
#[allow(dead_code)]
async fn r2<A: FromSqlOwned, B: FromSqlOwned>(
    c: &Client,
    sql: &str,
    p: &[&(dyn ToSql + Sync)],
) -> (A, B) {
    let r = c.query_one(sql, p).await.unwrap();
    (r.get(0), r.get(1))
}
#[allow(dead_code)]
async fn r3<A: FromSqlOwned, B: FromSqlOwned, C: FromSqlOwned>(
    c: &Client,
    sql: &str,
    p: &[&(dyn ToSql + Sync)],
) -> (A, B, C) {
    let r = c.query_one(sql, p).await.unwrap();
    (r.get(0), r.get(1), r.get(2))
}
#[allow(dead_code)]
async fn r4<A: FromSqlOwned, B: FromSqlOwned, C: FromSqlOwned, D: FromSqlOwned>(
    c: &Client,
    sql: &str,
    p: &[&(dyn ToSql + Sync)],
) -> (A, B, C, D) {
    let r = c.query_one(sql, p).await.unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3))
}
#[allow(dead_code)]
async fn assert_refused(c: &Client, sql: &str, state: SqlState) {
    let err = c.batch_execute(sql).await.unwrap_err();
    assert_eq!(err.code(), Some(&state), "{sql}: {err}");
}
#[allow(dead_code)]
async fn assert_refused_all(c: &Client, stmts: &[&str], state: SqlState) {
    for sql in stmts {
        assert_refused(c, sql, state.clone()).await;
    }
}
#[allow(dead_code)]
fn err_code<T: std::fmt::Debug>(res: Result<T, Error>) -> SqlState {
    res.unwrap_err().code().unwrap().clone()
}
#[allow(dead_code)]
fn assert_err_msg<T: std::fmt::Debug>(res: Result<T, Error>, state: SqlState) -> String {
    let err = res.unwrap_err();
    assert_eq!(err.code(), Some(&state), "{err:?}");
    err.as_db_error().unwrap().message().to_owned()
}
