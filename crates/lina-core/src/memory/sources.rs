//! Originals an agent read in a turn (lina#1899), stored whole or by digest.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::large_files::POINTER_LIMIT;
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::Turn;

/// DB computes sha256/bytes so stored body never disagrees with its metadata; sources_once deduplicates repeats.
const KEEP_WHOLE: &str = "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
    VALUES ($1, $2, $3, $4, $5, encode(sha256(convert_to($6::text, 'UTF8')), 'hex'), octet_length($6::text), $6::text)
    ON CONFLICT DO NOTHING";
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

pub(crate) struct WebPage {
    pub id: i64,
    pub origin: String,
    pub sha256: String,
    pub body: String,
}

pub(crate) async fn web_pages(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Option<i64>,
) -> Result<Vec<WebPage>, StoreError> {
    let pages = "SELECT source_id, origin, sha256, left(body, 4096) AS body
        FROM memory.sources
        WHERE agent_id = $1 AND kind = 'web_page' AND body IS NOT NULL
          AND ($2::bigint IS NULL OR source_id = $2)
        ORDER BY source_id DESC LIMIT 12";
    Ok(tx
        .query(pages, &[&agent.as_str(), &id])
        .await?
        .into_iter()
        .map(|row| WebPage {
            id: row.get("source_id"),
            origin: row.get("origin"),
            sha256: row.get("sha256"),
            body: row.get("body"),
        })
        .collect())
}

pub async fn keep(
    transaction: &Transaction<'_>,
    turn: &Turn,
    message_id: i64,
    original: &Original,
) -> Result<(), StoreError> {
    let (agent, kind) = (turn.agent.as_str(), original.kind.as_str());
    match &original.held {
        Held::Whole(text) => {
            transaction
                .execute(
                    KEEP_WHOLE,
                    &[&agent, &turn.id, &message_id, &kind, &original.origin, text],
                )
                .await?;
        }
        Held::Reference { sha256, bytes } => {
            let bytes = *bytes as i64;
            transaction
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
        }
    }
    Ok(())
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
