use tokio_postgres::Client;

use crate::Error;

/// (version, file name, SQL) of each file in services/store/migrations, in order (build.rs).
const MIGRATIONS: &[(&str, &str, &str)] = &include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

const LEDGER_SQL: &str = "CREATE TABLE IF NOT EXISTS memory.schema_migrations (
    version text PRIMARY KEY,
    name text NOT NULL,
    applied_at timestamptz NOT NULL DEFAULT now()
);";

/// Applies each file the ledger does not list, in one transaction with its ledger row. A file numbered below the
/// highest applied one is refused before anything runs: applied last here, it would run in its number's place on a
/// fresh store, and the two stores would have different histories.
pub async fn run(client: &mut Client) -> Result<(), Error> {
    client.batch_execute(LEDGER_SQL).await?;
    let applied: Vec<String> = client
        .query("SELECT version FROM memory.schema_migrations", &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let pending = MIGRATIONS
        .iter()
        .filter(|(version, ..)| !applied.iter().any(|done| done == version));
    if let Some(highest) = applied.iter().max()
        && let Some((_, name, _)) = pending
            .clone()
            .find(|(version, ..)| *version < highest.as_str())
    {
        return Err(Error::MigrationBelow(name, highest.clone()));
    }
    for &(version, name, sql) in pending {
        let transaction = client.transaction().await?;
        transaction.batch_execute(sql).await?;
        transaction
            .execute(
                "INSERT INTO memory.schema_migrations (version, name) VALUES ($1, $2)",
                &[&version, &name],
            )
            .await?;
        transaction.commit().await?;
        // Some files SET search_path; under psql each file had a session of its own, so none leaks into the next.
        client.batch_execute("RESET ALL").await?;
        println!("Applied store migration {name}.");
    }
    Ok(())
}
