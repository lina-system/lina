//! Replace the searchable vectors in batches. Each saved vector is its own checkpoint.

use tokio::signal::unix::{SignalKind, signal};
use tokio_postgres::Client;

use super::refine::embed::Batch;
use crate::model::{Embed as _, Embedding, Magpie, ModelError};
use crate::store::{AgentId, Store, StoreError, Transaction};

const ACTIVE: &str = "SELECT model FROM memory.embedding_model";
const INITIALIZE: &str = "INSERT INTO memory.embedding_model (model)
    SELECT coalesce((SELECT model FROM memory.embeddings
        WHERE kind IN ('msg', 'sum', 'line', 'page')
        GROUP BY model ORDER BY count(*) DESC, model COLLATE \"C\" LIMIT 1), $1)
    WHERE NOT EXISTS (SELECT FROM memory.embedding_model)
    ON CONFLICT DO NOTHING";
const MISSING: &str = "WITH missing AS (
        SELECT DISTINCT e.kind, e.item_id, e.agent_id FROM memory.embeddings e
        WHERE e.kind IN ('msg', 'sum', 'line', 'page') AND e.model <> $1
            AND NOT EXISTS (SELECT FROM memory.embeddings n
                WHERE (n.kind, n.item_id, n.model) = (e.kind, e.item_id, $1))
    ) SELECT count(*), min(agent_id) FROM missing";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Database(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Signal(#[from] std::io::Error),
    #[error("stopped between batches. Run lina-core reembed to resume")]
    Interrupted,
    #[error("another reembed command is running")]
    Busy,
    #[error("the gateway could not embed a batch ({0}). Run lina-core reembed to resume")]
    Gateway(&'static str),
    #[error("an indexed row has no readable source. The serving model is unchanged")]
    Unreadable,
}

pub async fn serving(owner: &Client, configured: Magpie) -> Result<Magpie, tokio_postgres::Error> {
    let target = configured.embedding();
    owner.execute(INITIALIZE, &[&target.model()]).await?;
    let model: String = owner.query_one(ACTIVE, &[]).await?.get(0);
    if model != target.model() {
        eprintln!(
            "lina-core: the stored vectors use a different embedding model. Run lina-core reembed to switch to LINA_EMBEDDING_MODEL"
        );
    }
    Ok(configured.with_embedding_model(model))
}

pub(crate) async fn active(tx: &Transaction<'_>, fallback: &str) -> Result<String, StoreError> {
    Ok(tx
        .query_opt(ACTIVE, &[])
        .await?
        .map_or_else(|| fallback.to_owned(), |row| row.get(0)))
}

async fn finish(owner: &mut Client, target: &str) -> Result<bool, Error> {
    let tx = owner.transaction().await?;
    // Readers and the refiner read the model in the transaction that uses it.
    // Wait for those transactions, then check for a last concurrent insert.
    tx.batch_execute("LOCK TABLE memory.embedding_model IN ACCESS EXCLUSIVE MODE")
        .await?;
    let left: i64 = tx.query_one(MISSING, &[&target]).await?.get(0);
    if left != 0 {
        tx.rollback().await?;
        return Ok(false);
    }
    tx.execute(
        "UPDATE memory.embedding_model SET model = $1 WHERE model <> $1",
        &[&target],
    )
    .await?;
    tx.execute("DELETE FROM memory.embeddings WHERE kind IN ('msg', 'sum', 'line', 'page') AND model <> $1", &[&target]).await?;
    tx.commit().await?;
    Ok(true)
}

/// The command owns this connection until exit, including on a failed batch.
pub async fn run(owner: &mut Client, store: &Store, embedding: &Embedding) -> Result<(), Error> {
    let lock = "SELECT pg_try_advisory_lock(hashtextextended('lina.reembed', 0))";
    if !owner.query_one(lock, &[]).await?.get::<_, bool>(0) {
        return Err(Error::Busy);
    }
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let target = embedding.model();
    owner.execute(INITIALIZE, &[&target]).await?;
    loop {
        let remaining = tokio::select! {
            biased;
            _ = interrupt.recv() => return Err(Error::Interrupted),
            _ = terminate.recv() => return Err(Error::Interrupted),
            remaining = async { owner.query_one(MISSING, &[&target]).await } => remaining?,
        };
        let left: i64 = remaining.get(0);
        let Some(mut id) = remaining.get::<_, Option<String>>(1) else {
            if finish(owner, target).await? {
                eprintln!("lina-core: 0 rows left");
                return Ok(());
            }
            continue;
        };
        eprintln!("lina-core: {left} rows left");
        if id == "*" {
            id = owner
                .query_opt(
                    "SELECT id FROM world.agent_list WHERE model IS NOT NULL ORDER BY id LIMIT 1",
                    &[],
                )
                .await?
                .ok_or(Error::Unreadable)?
                .get(0);
        }
        let agent = AgentId::new(id);
        let batch = store
            .scoped(&agent, async |tx| {
                Batch::load(tx, target.to_owned(), true).await
            })
            .await?
            .ok_or(Error::Unreadable)?;
        let vectors = batch
            .request(embedding, &agent)
            .await
            .map_err(|error| match error {
                ModelError::TooLong { .. } => Error::Gateway("input too long"),
                error => Error::Gateway(error.into_failure().cause.name()),
            })?;
        store
            .scoped(&agent, async |tx| batch.save(tx, &vectors).await)
            .await?;
    }
}
