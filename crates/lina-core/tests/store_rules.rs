//! The rules the store's migrations leave on a migrated store (lina#1763): row-level security, grants, CHECK
//! constraints, triggers, views, and a migration body run twice or over existing rows. One module for each group of
//! migrations; every test gets a fresh database of the migrated store.

#[path = "store_rules/brain.rs"]
mod brain;
#[path = "store_rules/confirm.rs"]
mod confirm;
#[path = "store_rules/ctx.rs"]
mod ctx;
#[path = "store_rules/grants.rs"]
mod grants;
#[path = "store_rules/heart.rs"]
mod heart;
#[path = "store_rules/identity.rs"]
mod identity;
#[path = "store_rules/line_events.rs"]
mod line_events;
#[path = "store_rules/line_states.rs"]
mod line_states;
#[path = "store_rules/pages.rs"]
mod pages;
#[path = "store_rules/repeated.rs"]
mod repeated;
#[path = "store_rules/reports.rs"]
mod reports;
#[path = "store_rules/shared_rows.rs"]
mod shared_rows;
#[path = "store_rules/sources.rs"]
mod sources;
mod support;
#[path = "store_rules/vectors.rs"]
mod vectors;
#[path = "store_rules/work.rs"]
mod work;

use tokio_postgres::{Client, NoTls};

async fn connect(dsn: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(connection);
    client
}

/// A connection of lina_app acting for one agent, as agents connect.
async fn agent(database: &support::Database, agent: &str) -> Client {
    let client = connect(&database.app_dsn()).await;
    client
        .execute("SELECT set_config('lina.agent_id', $1, false)", &[&agent])
        .await
        .unwrap();
    client
}
