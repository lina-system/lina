//! The embed refiner: each row the agent reads that has no vector of the embedding model gets one, newest first, so the
//! search finds it by meaning. A user or assistant message, a summary, a brain line and a brain page are embedded, and
//! the vector takes its row's owner through `vec.put`. What is due is the rows without a vector, so it keeps no mark.
//! A row the embedding model refuses as too long is recorded and left out until its text changes.

use crate::failure::Cause;
use crate::model::{self, Embed as _, Embedding, MAX_TEXT, Model, ModelError};
use crate::refine::Refiner;
use crate::store::{AgentId, StoreError, Transaction};

/// The most rows of one call.
const ROWS: i64 = 32;
/// The most characters of one call's texts together. It is over MAX_TEXT, so the newest row always fits.
const CHARS: i64 = 100_000;

/// The rows with no vector of model `$1`, newest first, each cut to `$2` characters with the md5 of its whole text:
/// at most `$3` of them, with at most `$4` characters together. Row-level security leaves what the agent reads. A message shared with every agent
/// gets the shared owner from `vec.put`, so every agent sees its vector and it is embedded once.
const DUE: &str = "WITH raw AS (
        SELECT 'msg' AS kind, m.message_id AS item_id, m.content AS body, coalesce(m.ts, m.observed_at) AS at
        FROM memory.messages AS m
        WHERE m.role IN ('user', 'assistant') AND m.content <> '' AND m.forgotten_at IS NULL
        UNION ALL
        SELECT 'sum', s.summary_id, s.text, s.made_at FROM memory.summaries AS s
        UNION ALL
        SELECT 'line', l.line_id, l.text, l.made_at FROM brain.lines AS l
        UNION ALL
        SELECT 'page', p.page_id, p.title || ' ' || p.compiled_truth, p.compiled_at FROM brain.pages AS p
    ), newest AS (
        SELECT raw.kind, raw.item_id, left(raw.body, $2) AS body, md5(raw.body) AS digest,
            row_number() OVER (ORDER BY raw.at DESC, raw.kind, raw.item_id DESC) AS n
        FROM raw
        WHERE NOT EXISTS (SELECT FROM vec.embeddings AS e
                          WHERE e.kind = raw.kind AND e.item_id = raw.item_id AND e.model = $1)
            AND NOT EXISTS (SELECT FROM memory.refine_passed AS skipped
                            WHERE skipped.refiner = 'embed'
                                AND skipped.subject = raw.kind || ':' || raw.item_id::text || ':' || $1 || ':' || md5(raw.body))
        ORDER BY n
        LIMIT $3
    ), sized AS (
        SELECT newest.*, sum(length(newest.body)) OVER (ORDER BY newest.n) AS total FROM newest
    )
    SELECT kind, item_id, body, digest FROM sized WHERE total <= $4 ORDER BY n";

/// The digest leaves a row whose text changed while it was embedded without a vector, so the next pass takes it again.
const PUT: &str = "SELECT vec.put($1, $2, $3, $4::text::vector, $5)";

/// The refiner over the client that embeds; it asks no chat model.
pub struct Vectors<'a>(pub &'a Embedding);

/// The model refused the text as longer than it takes.
const TOO_LONG: &str = "too long for the model";

/// The rows a call embedded, and the ones it passed over.
pub struct Stored {
    rows: Vec<Row>,
    vectors: Vec<Vec<f32>>,
    skipped: Vec<Row>,
}

/// One row that is due a vector.
#[derive(Clone)]
pub struct Row {
    kind: String,
    item: i64,
    text: String,
    /// The md5 of the row's whole text as it was read.
    digest: String,
}

impl Refiner for Vectors<'_> {
    const NAME: &'static str = "embed";
    type Batch = Vec<Row>;
    type Output = Stored;

    async fn next(&self, transaction: &Transaction<'_>) -> Result<Option<Vec<Row>>, StoreError> {
        let cut = i32::try_from(MAX_TEXT).unwrap_or(i32::MAX);
        let rows: Vec<Row> = transaction
            .query(DUE, &[&self.0.model(), &cut, &ROWS, &CHARS])
            .await?
            .iter()
            .map(|row| Row {
                kind: row.get(0),
                item: row.get(1),
                text: row.get(2),
                digest: row.get(3),
            })
            .collect();
        Ok((!rows.is_empty()).then_some(rows))
    }

    fn passed(&self, output: &Stored) -> u32 {
        u32::try_from(output.skipped.len()).unwrap_or(u32::MAX)
    }

    /// One call for the whole batch. A refusal as too long is asked one row at a time, and a row that is still too
    /// long is passed over so the rows after it are embedded. A model the gateway refuses as unknown is reported
    /// once and not asked again. Any other failure leaves the batch for a later pass.
    async fn refine(&self, _: &impl Model, _: &AgentId, batch: &Vec<Row>) -> Option<Stored> {
        let texts: Vec<String> = batch.iter().map(|row| row.text.clone()).collect();
        match self.0.embed(&texts).await {
            Ok(vectors) => Some(Stored {
                rows: batch.clone(),
                vectors,
                skipped: Vec::new(),
            }),
            Err(ModelError::TooLong { .. }) if batch.len() == 1 => Some(Stored {
                rows: Vec::new(),
                vectors: Vec::new(),
                skipped: batch.clone(),
            }),
            Err(ModelError::TooLong { .. }) => self.isolate(batch).await,
            Err(error) if unknown_model(&error) => {
                report_unknown(self.0, error);
                None
            }
            Err(error) => {
                leave(texts.len(), error);
                None
            }
        }
    }

    async fn store(
        &self,
        transaction: &Transaction<'_>,
        _batch: Vec<Row>,
        stored: Stored,
    ) -> Result<(), StoreError> {
        for (row, vector) in stored.rows.iter().zip(&stored.vectors) {
            transaction
                .execute(
                    PUT,
                    &[
                        &row.kind,
                        &row.item,
                        &self.0.model(),
                        &model::vector_text(vector),
                        &row.digest,
                    ],
                )
                .await?;
        }
        for row in &stored.skipped {
            crate::refine::note(
                transaction,
                Self::NAME,
                &format!(
                    "{}:{}:{}:{}",
                    row.kind,
                    row.item,
                    self.0.model(),
                    row.digest
                ),
                TOO_LONG,
            )
            .await?;
        }
        Ok(())
    }
}

/// Each row of a batch the model refused as too long, on its own. A row that is still too long is passed over. Any
/// other failure leaves the whole batch for a later pass, including the rows already read in this call.
impl Vectors<'_> {
    async fn isolate(&self, batch: &[Row]) -> Option<Stored> {
        let mut rows = Vec::new();
        let mut vectors = Vec::new();
        let mut skipped = Vec::new();
        for row in batch {
            match self.0.embed(std::slice::from_ref(&row.text)).await {
                Ok(mut found) => {
                    let vector = found.pop()?;
                    rows.push(row.clone());
                    vectors.push(vector);
                }
                Err(ModelError::TooLong { .. }) => skipped.push(row.clone()),
                Err(error) if unknown_model(&error) => {
                    report_unknown(self.0, error);
                    return None;
                }
                Err(error) => {
                    leave(batch.len(), error);
                    return None;
                }
            }
        }
        Some(Stored {
            rows,
            vectors,
            skipped,
        })
    }
}

/// The gateway refused the embedding model as unknown. The same name will be refused on the next pass.
pub(crate) fn unknown_model(error: &ModelError) -> bool {
    matches!(
        error,
        ModelError::Final {
            cause: Cause::Refused,
            ..
        }
    )
}

/// One report, then the refiner stops asking until the process starts again.
pub(crate) fn report_unknown(embedding: &Embedding, error: ModelError) {
    embedding.stop();
    eprintln!(
        "lina-core: the gateway does not know the embedding model {}: {}. Set LINA_EMBEDDING_MODEL to a name it lists. The name keys every stored vector",
        embedding.model(),
        error.into_message()
    );
}

/// A failed call is reported and the rows stay due.
fn leave(rows: usize, error: ModelError) {
    eprintln!(
        "lina-core: the embed refiner leaves {rows} rows for a later pass: {}",
        error.into_message()
    );
}
