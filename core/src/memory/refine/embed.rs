// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! The embed refiner: embeds rows newest-first and records rows refused as too long.

use crate::memory::refine::{self, Refiner};
use crate::memory::{forget, reembed};
use crate::model::{
    self, Embed as _, EmbedFor, Embedding, Index, MAX_TEXT, Magpie, ModelError, Width,
};
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::records;

const ROWS: i64 = 32;
const CHARS: i64 = 100_000;
const TOO_LONG: &str = "too long for the model";

const DUE: &str = "WITH raw AS (
        {records}
        UNION ALL SELECT 'sum', summary_id, text, made_at FROM memory.summaries
            WHERE holder = public.lina_current_person()
        UNION ALL SELECT 'line', l.line_id, l.text, l.made_at FROM memory.lines AS l
            WHERE l.state IN ('current', 'contested') AND l.holder = public.lina_current_person()
        UNION ALL SELECT 'page', p.page_id, p.title || ' ' || p.compiled_truth, p.compiled_at FROM memory.pages AS p
            WHERE p.holder = public.lina_current_person()
    ), newest AS (
        SELECT raw.kind, raw.item_id, left(raw.body, $2) AS body, md5(raw.body) AS digest,
            row_number() OVER (ORDER BY raw.at DESC, raw.kind, raw.item_id DESC) AS n
        FROM raw
        WHERE NOT EXISTS (SELECT FROM {table} AS e WHERE e.kind = raw.kind AND e.item_id = raw.item_id AND e.model = $1)
            AND (NOT $5 OR EXISTS (SELECT FROM memory.embeddings AS e WHERE e.kind = raw.kind AND e.item_id = raw.item_id)
                OR EXISTS (SELECT FROM memory.embeddings_2048 AS e WHERE e.kind = raw.kind AND e.item_id = raw.item_id))
            AND ($5 OR NOT EXISTS (SELECT FROM memory.refine_passed AS skipped
                            WHERE skipped.refiner = 'embed'
                                AND skipped.subject = $6::text || raw.kind || ':' || raw.item_id::text || ':' || $1 || ':' || md5(raw.body)))
        ORDER BY n LIMIT $3
    ), sized AS (SELECT newest.*, sum(length(newest.body)) OVER (ORDER BY newest.n) AS total FROM newest)
    SELECT kind, item_id, body, digest FROM sized WHERE total <= $4 OR n = 1 ORDER BY n";

const PUT: &str = "SELECT memory.put_vector($1, $2, $3, $4::text::vector, $5)";

pub struct Vectors<'a>(pub &'a Embedding);
pub struct Batch {
    index: Index,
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

/// A passed row's record. The 1,024 index writes it as the previous release writes and reads it, `kind:item:model:digest`,
/// so every record from before the 2,048 index is one of the 1,024 index. The 2,048 index puts its width first: such a
/// record starts with a digit where the previous one starts with a kind, so no model's name can make the two meet. A row
/// the 1,024 index refused whole may fit in the pieces the 2,048 index sends: it is passed over there only once that
/// index refuses it.
fn passed_width(index: &Index) -> &'static str {
    match index.width {
        Width::Previous => "",
        Width::Current => "2048:",
    }
}

impl Batch {
    pub(in crate::memory) async fn load(
        tx: &Transaction<'_>,
        index: Index,
        indexed_only: bool,
    ) -> Result<Option<Self>, StoreError> {
        // The current index embeds a row whole, in pieces (model::Embed); the previous one its first MAX_TEXT characters.
        let cut = match index.width {
            Width::Previous => i32::try_from(MAX_TEXT).unwrap_or(i32::MAX),
            Width::Current => i32::MAX,
        };
        let rows: Vec<Row> = tx
            .query(
                &DUE.replace("{table}", index.width.table())
                    .replace("{records}", records::EMBEDDABLE),
                &[
                    &index.model,
                    &cut,
                    &ROWS,
                    &CHARS,
                    &indexed_only,
                    &passed_width(&index),
                ],
            )
            .await?
            .iter()
            .map(|r| Row {
                kind: r.get(0),
                item: r.get(1),
                text: r.get(2),
                digest: r.get(3),
            })
            .collect();
        Ok((!rows.is_empty()).then_some(Self { index, rows }))
    }

    pub(in crate::memory) async fn save(
        &self,
        tx: &Transaction<'_>,
        vectors: &[Vec<f32>],
    ) -> Result<(), StoreError> {
        // The batch goes from the newest row to the oldest, and a forget the other way.
        forget::hold_off(tx).await?;
        for (row, vector) in self.rows.iter().zip(vectors) {
            let line = row.kind == "line";
            if line {
                tx.batch_execute("SAVEPOINT embed_line").await?;
            }
            tx.execute(
                PUT,
                &[
                    &row.kind,
                    &row.item,
                    &self.index.model,
                    &model::vector_text(vector),
                    &row.digest,
                ],
            )
            .await?;
            if line {
                // put_vector locks the line FOR SHARE as the owner; recheck after it returns so a
                // line replaced or ended while embedding keeps no vector, without changing put_vector
                // for callers that seed inactive lines directly.
                let active = tx
                    .query_opt(
                        "SELECT 1 FROM memory.lines WHERE line_id = $1 AND state IN ('current', 'contested') AND holder = public.lina_current_person()",
                        &[&row.item],
                    )
                    .await?;
                if active.is_none() {
                    tx.batch_execute("ROLLBACK TO SAVEPOINT embed_line").await?;
                }
                tx.batch_execute("RELEASE SAVEPOINT embed_line").await?;
            }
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
        let index = reembed::active(tx, self.0.index()).await?;
        if self.0.is_stopped(&index) {
            return Ok(None);
        }
        Batch::load(tx, index, false).await
    }

    fn passed(&self, output: &Stored) -> u32 {
        u32::try_from(output.skipped.len()).unwrap_or(u32::MAX)
    }

    async fn refine(&self, _: &Magpie, agent: &AgentId, batch: &Batch) -> Option<Stored> {
        let embedding = self.0.for_index(batch.index.clone());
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
        if reembed::active(tx, self.0.index()).await? != batch.index {
            return Ok(());
        }
        batch.rows = stored.rows;
        batch.save(tx, &stored.vectors).await?;
        for row in &stored.skipped {
            let subject = format!(
                "{}{}:{}:{}:{}",
                passed_width(&batch.index),
                row.kind,
                row.item,
                batch.index.model,
                row.digest
            );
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
            cause: model::Cause::Refused,
            ..
        }
    )
}

pub(crate) fn report_unknown(embedding: &Embedding, error: ModelError) {
    embedding.stop();
    eprintln!(
        "lina-core: the gateway does not know the embedding model {}: {}. Set LINA_EMBEDDING_MODEL to a name it lists. The name and the width key every stored vector",
        embedding.model(),
        error.into_message()
    );
}
