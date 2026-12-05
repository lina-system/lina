//! The embed refiner: each row the agent reads that has no vector of the embedding model gets one, newest first, so the
//! search finds it by meaning. A user or assistant message, a summary, a brain line and a brain page are embedded, and
//! the vector takes its row's owner through `vec.put`. What is due is the rows without a vector, so it keeps no mark.

use crate::model::{self, Embed as _, Embedding, MAX_TEXT, Model};
use crate::refine::Refiner;
use crate::store::{StoreError, Transaction};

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

/// One row that is due a vector.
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
    type Output = Vec<Vec<f32>>;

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

    /// One call for the whole batch; a failed one is reported and leaves the rows for a later pass.
    async fn refine(&self, _: &impl Model, batch: &Vec<Row>) -> Option<Vec<Vec<f32>>> {
        let texts: Vec<String> = batch.iter().map(|row| row.text.clone()).collect();
        self.0
            .embed(&texts)
            .await
            .map_err(|error| {
                eprintln!(
                    "lina-core: the embed refiner leaves {} rows for a later pass: {}",
                    texts.len(),
                    error.into_message()
                );
            })
            .ok()
    }

    async fn store(
        &self,
        transaction: &Transaction<'_>,
        batch: Vec<Row>,
        vectors: Vec<Vec<f32>>,
    ) -> Result<(), StoreError> {
        for (row, vector) in batch.iter().zip(&vectors) {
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
        Ok(())
    }
}
