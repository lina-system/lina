// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Replace the searchable vectors in batches. Each saved vector is its own checkpoint.

use tokio::signal::unix::{SignalKind, signal};
use tokio_postgres::{Client, Row};

use super::refine::{ReadServed, embed::Batch};
use crate::model::{Embedding, Index, Magpie, ModelError, Width};
use crate::store::{AgentId, Store, StoreError, Transaction};

// `model` stays the model of the 1,024 values, the one the previous release reads; `model_2048` names the model of the
// 2,048 values once they serve.
const ACTIVE: &str =
    "SELECT coalesce(model_2048, model), CASE WHEN model_2048 IS NULL THEN 1024 ELSE 2048 END
    FROM memory.embedding_model";
// A store with no record was indexed before there was one, at 1,024 values, or was never indexed.
const INITIALIZE: &str = "INSERT INTO memory.embedding_model (model, model_2048)
    SELECT coalesce(stored.model, $1), CASE WHEN stored.model IS NULL AND $2 = 2048 THEN $1 END
    FROM (SELECT (SELECT model FROM memory.embeddings
        WHERE kind IN ('msg', 'sum', 'line', 'page')
        GROUP BY model ORDER BY count(*) DESC, model COLLATE \"C\" LIMIT 1) AS model) AS stored
    WHERE NOT EXISTS (SELECT FROM memory.embedding_model) AND coalesce(stored.model, $1) <> ''
    ON CONFLICT DO NOTHING";
const REMOVE_PREVIOUS: &str =
    "DELETE FROM memory.embeddings WHERE kind IN ('msg', 'sum', 'line', 'page')";

/// The rows indexed at either width that have no vector in `target`, and an agent that reads one of them.
/// Lines outside `current`/`contested` are excluded to match the embed refiner.
fn missing(target: Width) -> String {
    format!(
        "WITH indexed AS (
            SELECT kind, item_id, agent_id, holder FROM memory.embeddings
                WHERE kind IN ('msg', 'sum', 'line', 'page')
            UNION SELECT kind, item_id, agent_id, holder FROM memory.embeddings_2048
        ), unmigrated AS (
            SELECT DISTINCT i.kind, i.item_id, i.agent_id, i.holder
            FROM indexed AS i
            WHERE (i.kind <> 'line' OR EXISTS (
                SELECT FROM memory.lines AS l
                WHERE l.line_id = i.item_id AND l.state IN ('current', 'contested')
            ))
            AND NOT EXISTS (SELECT FROM {} AS n WHERE (n.kind, n.item_id, n.model) = (i.kind, i.item_id, $1))
        )
        SELECT (SELECT count(*) FROM unmigrated), next.agent_id, next.holder
        FROM (SELECT 1) AS one
        LEFT JOIN LATERAL (
            SELECT agent_id, holder FROM unmigrated
            ORDER BY (holder LIKE 'group:%'), (holder <> 'owner'), holder, agent_id
            LIMIT 1
        ) AS next ON true",
        target.table()
    )
}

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
    #[error(
        "LINA_EMBEDDING_MODEL is not set. Set it to the model the gateway answers at 2,048 dimensions"
    )]
    Unset,
    #[error("another reembed command is running")]
    Busy,
    #[error("the gateway could not embed a batch ({0}). Run lina-core reembed to resume")]
    Gateway(&'static str),
    #[error(
        "the gateway answered a vector of {answered} values, not the {asked} asked for. Search keeps its index. Set LINA_EMBEDDING_MODEL to a model that answers {asked}, then run lina-core reembed to resume"
    )]
    Width { answered: usize, asked: usize },
    #[error("an indexed row has no readable source. The serving model is unchanged")]
    Unreadable,
    #[error(
        "an indexed row belongs to a group holder that cannot be reembedded yet. The serving model is unchanged"
    )]
    UnmigratedGroup,
}

pub async fn serving(owner: &Client, configured: Magpie) -> Result<Magpie, tokio_postgres::Error> {
    let target = configured.embedding();
    let target = target.index();
    initialize(owner, target).await?;
    let Some(mut serving) = owner.query_opt(ACTIVE, &[]).await?.map(|row| index(&row)) else {
        // A new store and no model named: nothing is embedded, and search finds rows by their words.
        configured.embedding().stop();
        eprintln!(
            "lina-core: LINA_EMBEDDING_MODEL is not set; embedding is off and search uses words alone. Set it to the model the gateway answers at 2,048 dimensions"
        );
        return Ok(configured);
    };
    // Only the previous release writes a vector of 1,024 values while 2,048 serve: a row it embedded, added or changed
    // while it served (a change takes the row's vectors of both widths). Its index is the whole one again until
    // lina-core reembed has given those rows their 2,048 values.
    if serving.width == Width::Current {
        let left: i64 = owner
            .query_one(&missing(Width::Current), &[&serving.model])
            .await?
            .get(0);
        if left != 0 {
            owner
                .execute("UPDATE memory.embedding_model SET model_2048 = NULL", &[])
                .await?;
            serving = index(&owner.query_one(ACTIVE, &[]).await?);
            eprintln!(
                "lina-core: the previous release indexed {left} rows at 1,024 dimensions; search uses the stored vectors of {} at 1024 dimensions until lina-core reembed gives them 2,048",
                serving.model
            );
        }
    }
    if target.model.is_empty() {
        eprintln!(
            "lina-core: LINA_EMBEDDING_MODEL is not set; search uses the stored vectors of {} at {} dimensions. Set it to the model the gateway answers at 2,048 dimensions and run lina-core reembed",
            serving.model,
            serving.width.values()
        );
    } else if serving != *target {
        eprintln!(
            "lina-core: search uses the stored vectors of {} at {} dimensions. Run lina-core reembed to switch to {} at {} dimensions",
            serving.model,
            serving.width.values(),
            target.model,
            target.width.values()
        );
    }
    Ok(configured.with_index(serving))
}

async fn initialize(owner: &Client, target: &Index) -> Result<u64, tokio_postgres::Error> {
    let dimensions = target.width.dimensions();
    owner
        .execute(INITIALIZE, &[&target.model, &dimensions])
        .await
}

fn index(row: &Row) -> Index {
    Index {
        model: row.get(0),
        width: Width::stored(row.get(1)),
    }
}

pub(crate) async fn active(tx: &Transaction<'_>, fallback: &Index) -> Result<Index, StoreError> {
    Ok(tx
        .query_opt(ACTIVE, &[])
        .await?
        .map_or_else(|| fallback.clone(), |row| index(&row)))
}

async fn finish(owner: &mut Client, target: &Index) -> Result<bool, Error> {
    let tx = owner.transaction().await?;
    // Readers and the refiner read the model in the transaction that uses it.
    // Wait for those transactions, then check for a last concurrent insert.
    tx.batch_execute("LOCK TABLE memory.embedding_model IN ACCESS EXCLUSIVE MODE")
        .await?;
    let left: i64 = tx
        .query_one(&missing(target.width), &[&target.model])
        .await?
        .get(0);
    if left != 0 {
        tx.rollback().await?;
        return Ok(false);
    }
    let served = index(&tx.query_one(ACTIVE, &[]).await?);
    if served != *target {
        let set = match target.width {
            Width::Current => "UPDATE memory.embedding_model SET model_2048 = $1",
            Width::Previous => "UPDATE memory.embedding_model SET model = $1, model_2048 = NULL",
        };
        tx.execute(set, &[&target.model]).await?;
        let others = format!("DELETE FROM {} WHERE model <> $1", target.width.table());
        tx.execute(&others, &[&target.model]).await?;
        // The vectors of the width just left stay, so that the previous release can serve this store again. The next
        // change of model removes them.
        if served.width == target.width {
            tx.execute(REMOVE_PREVIOUS, &[]).await?;
        }
    }
    tx.commit().await?;
    Ok(true)
}

/// The command owns this connection until exit, including on a failed batch.
pub async fn run(
    owner: &mut Client,
    store: &Store,
    embedding: &Embedding,
    read_served: ReadServed,
) -> Result<(), Error> {
    let lock = "SELECT pg_try_advisory_lock(hashtextextended('lina.reembed', 0))";
    if !owner.query_one(lock, &[]).await?.get::<_, bool>(0) {
        return Err(Error::Busy);
    }
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let target = embedding.index();
    if target.model.is_empty() {
        return Err(Error::Unset);
    }
    let missing = missing(target.width);
    initialize(owner, target).await?;
    loop {
        let remaining = tokio::select! {
            biased;
            _ = interrupt.recv() => return Err(Error::Interrupted),
            _ = terminate.recv() => return Err(Error::Interrupted),
            remaining = async { owner.query_one(&missing, &[&target.model]).await } => remaining?,
        };
        let left: i64 = remaining.get(0);
        let Some(id) = remaining.get::<_, Option<String>>(1) else {
            if finish(owner, target).await? {
                eprintln!(
                    "lina-core: 0 rows left. Search uses {} at {} dimensions",
                    target.model,
                    target.width.values()
                );
                return Ok(());
            }
            continue;
        };
        let holder = remaining
            .get::<_, Option<String>>(2)
            .ok_or(Error::Unreadable)?;
        if holder.starts_with("group:") {
            return Err(Error::UnmigratedGroup);
        }
        eprintln!("lina-core: {left} rows left");
        let agent = if id == "*" {
            store
                .shared(async |tx| read_served(tx).await)
                .await?
                .into_iter()
                .next()
                .map(|(id, _)| id)
                .ok_or(Error::Unreadable)?
        } else {
            AgentId::new(id)
        };
        let load_holder = holder.clone();
        let batch = store
            .scoped(&agent, async |tx| {
                tx.execute(
                    "SELECT set_config('lina.holder', $1, true)",
                    &[&load_holder],
                )
                .await?;
                Batch::load(tx, target.clone(), true).await
            })
            .await?
            .ok_or(Error::Unreadable)?;
        let vectors = batch
            .request(embedding, &agent)
            .await
            .map_err(|error| match error {
                ModelError::TooLong { .. } => Error::Gateway("input too long"),
                ModelError::Width { answered, asked } => Error::Width { answered, asked },
                error => Error::Gateway(error.into_failure().cause.name()),
            })?;
        store
            .scoped(&agent, async |tx| {
                tx.execute("SELECT set_config('lina.holder', $1, true)", &[&holder])
                    .await?;
                batch.save(tx, &vectors).await
            })
            .await?;
    }
}
