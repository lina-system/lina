//! Originals an agent read in a turn (lina#1899), stored whole or by digest.

mod dates;

use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_postgres::types::ToSql;

use crate::large_files::POINTER_LIMIT;
use crate::permissions::redact;
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::Turn;

/// DB computes sha256/bytes so stored body never disagrees with its metadata; sources_once deduplicates repeats.
const KEEP_WHOLE: &str = "INSERT INTO memory.sources AS s (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body,
        published_on, period_start, period_end)
    VALUES ($1, $2, $3, $4, $5, encode(sha256(convert_to($6::text, 'UTF8')), 'hex'), octet_length($6::text), $6::text,
        $7::text::date, $8::text::date, $9::text::date)
    ON CONFLICT (turn_id, kind, sha256, md5(origin)) DO UPDATE SET reread_at = EXCLUDED.read_at
    WHERE s.origin = EXCLUDED.origin AND s.message_id <> EXCLUDED.message_id
    RETURNING source_id, message_id";
const KEEP_REFERENCE: &str =
    "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes)
    VALUES ($1, $2, $3, $4, $5, $6, $7)
    ON CONFLICT DO NOTHING";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    WebPage,
    File,
    ToolResult,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebPage => "web_page",
            Self::File => "file",
            Self::ToolResult => "tool_result",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Held {
    Whole(String),
    Reference { sha256: String, bytes: u64 },
}

impl Held {
    /// Replaces NUL with U+FFFD because Postgres text rejects NUL; size check runs after replacement since U+FFFD is 3 bytes.
    pub fn text(text: String) -> Self {
        let text = if text.contains('\0') {
            text.replace('\0', "\u{fffd}")
        } else {
            text
        };
        if text.len() as u64 > POINTER_LIMIT {
            Self::Reference {
                sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
                bytes: text.len() as u64,
            }
        } else {
            Self::Whole(text)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Original {
    pub kind: Kind,
    pub origin: String,
    pub held: Held,
}

pub(crate) struct WebExcerpt {
    pub id: i64,
    pub origin: String,
    pub sha256: String,
    pub excerpt: String,
}

pub(crate) async fn web_excerpts(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Option<i64>,
) -> Result<Vec<WebExcerpt>, StoreError> {
    let pages = "SELECT source_id, origin, sha256, body
        FROM memory.sources
        WHERE agent_id = $1 AND kind = 'web_page' AND body IS NOT NULL
          AND ($2::bigint IS NULL OR source_id = $2)
        ORDER BY source_id DESC LIMIT 12";
    let params: [&(dyn ToSql + Sync); 2] = [&agent.as_str(), &id];
    let rows = tx.query_raw(pages, params).await?;
    tokio::pin!(rows);
    let mut excerpts = Vec::new();
    while let Some(row) = rows.try_next().await? {
        let page = tokio::task::spawn_blocking(move || WebExcerpt {
            id: row.get("source_id"),
            origin: redact::stored(row.get("origin")),
            sha256: row.get("sha256"),
            excerpt: redact::stored(row.get("body"))
                .trim()
                .chars()
                .take(600)
                .collect(),
        })
        .await
        .expect("masking a page does not panic");
        excerpts.push(page);
    }
    Ok(excerpts)
}

pub async fn keep(
    transaction: &Transaction<'_>,
    turn: &Turn,
    message_id: i64,
    original: &Original,
) -> Result<Option<i64>, StoreError> {
    let (agent, kind) = (turn.agent.as_str(), original.kind.as_str());
    match &original.held {
        Held::Whole(text) => {
            let dates = dates::extract(text);
            let (start, end) = dates.period.unzip();
            let row = transaction
                .query_opt(
                    KEEP_WHOLE,
                    &[
                        &agent,
                        &turn.id,
                        &message_id,
                        &kind,
                        &original.origin,
                        text,
                        &dates.published.map(|d| d.to_string()),
                        &start.map(|d| d.to_string()),
                        &end.map(|d| d.to_string()),
                    ],
                )
                .await?;
            Ok(row.and_then(|r| {
                let stored_message: i64 = r.get(1);
                (stored_message != message_id).then(|| r.get(0))
            }))
        }
        Held::Reference { sha256, bytes } => {
            let bytes = *bytes as i64;
            let inserted = transaction
                .execute(
                    KEEP_REFERENCE,
                    &[
                        &agent,
                        &turn.id,
                        &message_id,
                        &kind,
                        &original.origin,
                        sha256,
                        &bytes,
                    ],
                )
                .await?;
            if inserted != 0 {
                return Ok(None);
            }
            let row = transaction
                .query_opt(
                    "SELECT source_id, message_id FROM memory.sources
                     WHERE turn_id = $1 AND kind = $2 AND sha256 = $3 AND md5(origin) = md5($4) AND origin = $4",
                    &[&turn.id, &kind, sha256, &original.origin],
                )
                .await?;
            Ok(row.and_then(|r| {
                let stored_message: i64 = r.get(1);
                (stored_message != message_id).then(|| r.get(0))
            }))
        }
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    #[test]
    fn held_text_handles_limit_and_nul_replacement() {
        let chk = |text: String, sha_src: &str, bytes: u64| {
            assert_eq!(Held::text(text), Held::Reference { sha256: format!("{:x}", Sha256::digest(sha_src.as_bytes())), bytes });
        };
        let over = "x".repeat(POINTER_LIMIT as usize + 1);
        chk(over.clone(), &over, POINTER_LIMIT + 1);
        assert!(matches!(Held::text(over[1..].to_owned()), Held::Whole(_)));

        let nul_over = format!("{}\0", "x".repeat(POINTER_LIMIT as usize - 1));
        let stored = nul_over.replace('\0', "\u{fffd}");
        chk(nul_over, &stored, POINTER_LIMIT + 2);
        assert_eq!(Held::text("a\0b".to_owned()), Held::Whole("a\u{fffd}b".to_owned()));
    }
}
