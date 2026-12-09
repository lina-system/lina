//! The rules the store's migrations leave on a migrated store (lina#1763): row-level security, grants, CHECK
//! constraints, triggers, views, and a migration body run twice or over existing rows. One module for each group of
//! migrations; every test gets a fresh database of the migrated store.

include!(concat!(env!("OUT_DIR"), "/store_rules_mods.rs"));
mod support;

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
