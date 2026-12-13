//! The embed refiner: embeds rows newest-first and records rows refused as too long.

use crate::memory::reembed;
use crate::memory::refine::{self, Refiner};
use crate::model::{self, Embed as _, EmbedFor, Embedding, MAX_TEXT, Magpie, ModelError};
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::failure::Cause;

const ROWS: i64 = 32;
const CHARS: i64 = 100_000;
const TOO_LONG: &str = "too long for the model";

const DUE: &str = "WITH raw AS (
        SELECT 'msg' AS kind, m.message_id AS item_id, m.content AS body, coalesce(m.ts, m.observed_at) AS at
        FROM talk.messages AS m
        WHERE m.role IN ('user', 'assistant') AND m.content <> '' AND m.forgotten_at IS NULL
        UNION ALL SELECT 'sum', s.summary_id, s.text, s.made_at FROM talk.summaries AS s
        UNION ALL SELECT 'line', l.line_id, l.text, l.made_at FROM memory.lines AS l
        UNION ALL SELECT 'page', p.page_id, p.title || ' ' || p.compiled_truth, p.compiled_at FROM memory.pages AS p
    ), newest AS (
        SELECT raw.kind, raw.item_id, left(raw.body, $2) AS body, md5(raw.body) AS digest,
            row_number() OVER (ORDER BY raw.at DESC, raw.kind, raw.item_id DESC) AS n
        FROM raw
        WHERE NOT EXISTS (SELECT FROM memory.embeddings AS e WHERE e.kind = raw.kind AND e.item_id = raw.item_id AND e.model = $1)
            AND (NOT $5 OR EXISTS (SELECT FROM memory.embeddings AS e WHERE e.kind = raw.kind AND e.item_id = raw.item_id))
            AND ($5 OR NOT EXISTS (SELECT FROM memory.refine_passed AS skipped
                            WHERE skipped.refiner = 'embed'
                                AND skipped.subject = raw.kind || ':' || raw.item_id::text || ':' || $1 || ':' || md5(raw.body)))
        ORDER BY n LIMIT $3
    ), sized AS (SELECT newest.*, sum(length(newest.body)) OVER (ORDER BY newest.n) AS total FROM newest)
    SELECT kind, item_id, body, digest FROM sized WHERE total <= $4 ORDER BY n";

const PUT: &str = "SELECT memory.put_vector($1, $2, $3, $4::text::vector, $5)";

pub struct Vectors<'a>(pub &'a Embedding);
pub struct Batch {
    model: String,
    rows: Vec<Row>,
}
pub struct Stored {
    rows: Vec<Row>,
    vectors: Vec<Vec<f32>>,
    skipped: Vec<Row>,
}
#[derive(Clone)]
struct Row {
    kind: String,
    item: i64,
    text: String,
    digest: String,
}

impl Batch {
    pub(in crate::memory) async fn load(
        tx: &Transaction<'_>,
        model: String,
        indexed_only: bool,
    ) -> Result<Option<Self>, StoreError> {
        let cut = i32::try_from(MAX_TEXT).unwrap_or(i32::MAX);
        let rows: Vec<Row> = tx
            .query(DUE, &[&model, &cut, &ROWS, &CHARS, &indexed_only])
            .await?
            .iter()
            .map(|r| Row {
                kind: r.get(0),
                item: r.get(1),
                text: r.get(2),
                digest: r.get(3),
            })
            .collect();
        Ok((!rows.is_empty()).then_some(Self { model, rows }))
    }

    pub(in crate::memory) async fn save(
        &self,
        tx: &Transaction<'_>,
        vectors: &[Vec<f32>],
    ) -> Result<(), StoreError> {
        for (row, vector) in self.rows.iter().zip(vectors) {
            tx.execute(
                PUT,
                &[
                    &row.kind,
                    &row.item,
                    &self.model,
                    &model::vector_text(vector),
                    &row.digest,
                ],
            )
            .await?;
        }
        Ok(())
    }

    pub(in crate::memory) async fn request(
        &self,
        embedding: &Embedding,
        agent: &AgentId,
    ) -> Result<Vec<Vec<f32>>, ModelError> {
        let texts: Vec<String> = self.rows.iter().map(|r| r.text.clone()).collect();
        embedding
            .embed(
                &texts,
                EmbedFor::Index {
                    agent: agent.clone(),
                },
            )
            .await
    }
}

impl Refiner for Vectors<'_> {
    const NAME: &'static str = "embed";
    type Batch = Batch;
    type Output = Stored;

    async fn next(&self, tx: &Transaction<'_>) -> Result<Option<Batch>, StoreError> {
        let model = reembed::active(tx, self.0.model()).await?;
        if self.0.is_stopped(&model) {
            return Ok(None);
        }
        Batch::load(tx, model, false).await
    }

    fn passed(&self, output: &Stored) -> u32 {
        u32::try_from(output.skipped.len()).unwrap_or(u32::MAX)
    }

    async fn refine(&self, _: &Magpie, agent: &AgentId, batch: &Batch) -> Option<Stored> {
        let embedding = self.0.for_model(batch.model.clone());
        match batch.request(&embedding, agent).await {
            Ok(vectors) => Some(Stored {
                rows: batch.rows.clone(),
                vectors,
                skipped: Vec::new(),
            }),
            Err(ModelError::TooLong { .. }) if batch.rows.len() == 1 => Some(Stored {
                rows: Vec::new(),
                vectors: Vec::new(),
                skipped: batch.rows.clone(),
            }),
            Err(ModelError::TooLong { .. }) => {
                Vectors(&embedding).isolate(agent, &batch.rows).await
            }
            Err(error) => {
                handle_error(&embedding, batch.rows.len(), error);
                None
            }
        }
    }

    async fn store(
        &self,
        tx: &Transaction<'_>,
        mut batch: Batch,
        stored: Stored,
    ) -> Result<(), StoreError> {
        if reembed::active(tx, self.0.model()).await? != batch.model {
            return Ok(());
        }
        batch.rows = stored.rows;
        batch.save(tx, &stored.vectors).await?;
        for row in &stored.skipped {
            let subject = format!("{}:{}:{}:{}", row.kind, row.item, batch.model, row.digest);
            refine::note(tx, Self::NAME, &subject, TOO_LONG).await?;
        }
        Ok(())
    }
}

impl Vectors<'_> {
    async fn isolate(&self, agent: &AgentId, batch: &[Row]) -> Option<Stored> {
        let (mut rows, mut vectors, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
        for row in batch {
            match self
                .0
                .embed(
                    std::slice::from_ref(&row.text),
                    EmbedFor::Index {
                        agent: agent.clone(),
                    },
                )
                .await
            {
                Ok(mut found) => {
                    rows.push(row.clone());
                    vectors.push(found.pop()?);
                }
                Err(ModelError::TooLong { .. }) => skipped.push(row.clone()),
                Err(error) => {
                    handle_error(self.0, batch.len(), error);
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

fn handle_error(embedding: &Embedding, rows: usize, error: ModelError) {
    if unknown_model(&error) {
        report_unknown(embedding, error);
    } else {
        eprintln!(
            "lina-core: the embed refiner leaves {rows} rows for a later pass: {}",
            error.into_message()
        );
    }
}

pub(crate) fn unknown_model(error: &ModelError) -> bool {
    matches!(
        error,
        ModelError::Final {
            cause: Cause::Refused,
            ..
        }
    )
}

pub(crate) fn report_unknown(embedding: &Embedding, error: ModelError) {
    embedding.stop();
    eprintln!(
        "lina-core: the gateway does not know the embedding model {}: {}. Set LINA_EMBEDDING_MODEL to a name it lists. The name keys every stored vector",
        embedding.model(),
        error.into_message()
    );
}
