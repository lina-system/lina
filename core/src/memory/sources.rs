//! Originals an agent read in a turn (lina#1899), stored whole or by digest.

mod dates;
mod entries;

use chrono::NaiveDate;
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_postgres::types::ToSql;

use crate::permissions::redact;
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::records::{Turn, forgotten_messages};
use crate::wire::frame::{Feed, ReadFailed};

/// The most text kept whole, as the CHECK of `memory.sources` has it. It is not the large-file threshold.
const WHOLE_LIMIT: u64 = 8 * 1024 * 1024;

/// DB computes sha256/bytes so stored body never disagrees with its metadata; sources_once deduplicates repeats.
const KEEP_WHOLE: &str = "INSERT INTO memory.sources AS s (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body,
        published_on, period_start, period_end, final_url)
    VALUES ($1, $2, $3, $4, $5, encode(sha256(convert_to($6::text, 'UTF8')), 'hex'), octet_length($6::text), $6::text,
        $7::text::date, $8::text::date, $9::text::date, $10)
    ON CONFLICT (turn_id, kind, sha256, md5(origin)) DO UPDATE SET reread_at = EXCLUDED.read_at
    WHERE s.origin = EXCLUDED.origin AND s.message_id <> EXCLUDED.message_id
    RETURNING source_id, message_id";
const KEEP_REFERENCE: &str =
    "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, final_url)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
    ON CONFLICT DO NOTHING";
const KEEP_READ: &str =
    "INSERT INTO memory.source_reads (agent_id, turn_id, message_id, call_id, address, final_url,
        outcome, source_id, entries_total)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
const KEEP_FAILED: &str =
    "INSERT INTO memory.source_reads (agent_id, turn_id, message_id, call_id, address, final_url,
        outcome, code, http_status, retry_after_s)
    VALUES ($1, $2, $3, $4, $5, $6, 'failed', $7, $8, $9)";

pub use crate::wire::frame::SourceKind as Kind;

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
        if text.len() as u64 > WHOLE_LIMIT {
            Self::Reference {
                sha256: base16ct::lower::encode_string(&Sha256::digest(text.as_bytes())),
                bytes: text.len() as u64,
            }
        } else {
            Self::Whole(text)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceDate {
    pub source_id: i64,
    pub published_on: Option<NaiveDate>,
    pub period_end: Option<NaiveDate>,
    pub read_on: NaiveDate,
}

impl SourceDate {
    /// Returns the earliest explicit document date (period_end or published_on),
    /// falling back to the UTC date when the source was read.
    pub fn evidence_date(&self) -> NaiveDate {
        match (self.published_on, self.period_end) {
            (Some(p), Some(e)) => p.min(e),
            (Some(p), None) => p,
            (None, Some(e)) => e,
            (None, None) => self.read_on,
        }
    }
}

/// Reads the authoritative dates of a live kept source belonging to the calling agent.
pub async fn source_date(
    tx: &Transaction<'_>,
    source_id: i64,
) -> Result<Option<SourceDate>, StoreError> {
    const SQL: &str = "SELECT s.source_id, s.published_on::text, s.period_end::text,
            (s.read_at AT TIME ZONE 'UTC')::date::text
        FROM memory.sources AS s
        WHERE s.source_id = $1
          AND s.agent_id = public.lina_current_agent()
          AND memory.source_is_live(s.source_id)";
    let parse = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("postgres date");
    Ok(tx
        .query_opt(SQL, &[&source_id])
        .await?
        .map(|row| SourceDate {
            source_id: row.get(0),
            published_on: row.get::<_, Option<&str>>(1).map(parse),
            period_end: row.get::<_, Option<&str>>(2).map(parse),
            read_on: parse(row.get(3)),
        }))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Original {
    pub kind: Kind,
    pub origin: String,
    pub held: Held,
    /// Where a page was after redirects.
    pub final_url: Option<String>,
    /// The entries of a feed, as ranges of the text in `held`.
    pub feed: Option<Feed>,
}

pub(crate) struct WebExcerpt {
    pub id: i64,
    pub origin: String,
    pub sha256: String,
    pub excerpt: String,
}

/// Leaves out a page whose message is forgotten: a core before this rule could store one after the forget.
pub(crate) async fn web_excerpts(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Option<i64>,
) -> Result<Vec<WebExcerpt>, StoreError> {
    let pages = "SELECT source_id, origin, sha256, body
        FROM memory.sources
        WHERE agent_id = $1 AND kind = 'web_page' AND body IS NOT NULL
          AND ($2::bigint IS NULL OR source_id = $2) AND message_id <> ALL($3)
        ORDER BY source_id DESC LIMIT 12";
    let forgotten = forgotten_messages(tx, agent).await?;
    let params: [&(dyn ToSql + Sync); 3] = [&agent.as_str(), &id, &forgotten];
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

/// The caller resolves the message by UID in this transaction. A repeated read keeps the first message's ID.
pub(crate) async fn keep_with_id(
    tx: &Transaction<'_>,
    turn: &Turn,
    message: &tokio_postgres::Row,
    original: &Original,
) -> Result<Option<i64>, StoreError> {
    if message.try_get::<_, Option<uuid::Uuid>>("turn_id")? != Some(turn.id)
        || message.try_get::<_, &str>("agent_id")? != turn.agent.as_str()
        || message.try_get::<_, uuid::Uuid>("conversation_id")? != turn.conversation
        || !message.try_get::<_, bool>("live")?
    {
        return Ok(None);
    }
    let message_id: i64 = message.try_get("message_id")?;
    let repeated = keep(tx, turn, message_id, original).await?;
    find(tx, turn, message_id, original, repeated).await
}

/// The live source of `original` that `keep` wrote for this message or, when `repeated`, found.
async fn find(
    tx: &Transaction<'_>,
    turn: &Turn,
    message_id: i64,
    original: &Original,
    repeated: Option<i64>,
) -> Result<Option<i64>, StoreError> {
    let (digest, bytes) = match &original.held {
        Held::Whole(text) => (
            base16ct::lower::encode_string(&Sha256::digest(text.as_bytes())),
            text.len() as i64,
        ),
        Held::Reference { sha256, bytes } => (sha256.clone(), *bytes as i64),
    };
    let sql = "SELECT source_id FROM memory.sources
        WHERE turn_id = $1 AND kind = $2 AND sha256 = $3 AND md5(origin) = md5($4)
          AND origin = $4 AND bytes = $5 AND (message_id = $6 OR source_id = $7)
          AND memory.source_is_live(source_id)";
    Ok(tx
        .query_opt(
            sql,
            &[
                &turn.id,
                &original.kind.as_str(),
                &digest,
                &original.origin,
                &bytes,
                &message_id,
                &repeated,
            ],
        )
        .await?
        .map(|row| row.get(0)))
}

/// Keeps what an address the `read` tool was given answered: its text as a source, and that it answered. Returns the
/// source of an earlier message when this one repeats it, as `keep` does. *told* is the outcome the engine itself named
/// (`frame::Read::told`). A page too large to keep and a feed that lost its entries to a mask are `unchecked`: the agent
/// saw text the core cannot check.
pub(crate) async fn keep_page(
    tx: &Transaction<'_>,
    turn: &Turn,
    message_id: i64,
    call: &str,
    page: &Original,
    told: Option<&str>,
) -> Result<Option<i64>, StoreError> {
    let blank = matches!(&page.held, Held::Whole(text) if text.is_empty());
    let (repeated, source) = if blank {
        (None, None)
    } else {
        let repeated = keep(tx, turn, message_id, page).await?;
        (repeated, find(tx, turn, message_id, page, repeated).await?)
    };
    let total = page.feed.as_ref().map(|feed| feed.total as i32);
    let lost = page
        .feed
        .as_ref()
        .is_some_and(|feed| feed.entries.is_empty());
    let outcome = if let Some(told) = told {
        told
    } else if blank || total == Some(0) {
        "empty"
    } else if lost || matches!(page.held, Held::Reference { .. }) {
        "unchecked"
    } else {
        "read"
    };
    tx.execute(
        KEEP_READ,
        &[
            &turn.agent.as_str(),
            &turn.id,
            &message_id,
            &call,
            &page.origin,
            &page.final_url,
            &outcome,
            &source,
            &total,
        ],
    )
    .await?;
    Ok(repeated)
}

/// Keeps that an address gave no page, and why.
pub(crate) async fn keep_failed(
    tx: &Transaction<'_>,
    turn: &Turn,
    message_id: i64,
    call: &str,
    failed: &ReadFailed,
) -> Result<(), StoreError> {
    let wait = failed
        .retry_after_s
        .map(|wait| i32::try_from(wait).unwrap_or(i32::MAX));
    tx.execute(
        KEEP_FAILED,
        &[
            &turn.agent.as_str(),
            &turn.id,
            &message_id,
            &call,
            &failed.source,
            &failed.final_url,
            &failed.code.as_str(),
            &failed.status.map(i32::from),
            &wait,
        ],
    )
    .await?;
    Ok(())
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
            // A feed's dates are its entries', and one of them is not the document's.
            let dates = match &original.feed {
                Some(_) => dates::Dates::default(),
                None => dates::extract(text),
            };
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
                        &original.final_url,
                    ],
                )
                .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let (source, stored_message): (i64, i64) = (row.get(0), row.get(1));
            if stored_message != message_id {
                return Ok(Some(source));
            }
            if let Some(feed) = &original.feed {
                entries::keep(transaction, agent, source, feed, text).await?;
            }
            Ok(None)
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
                        &original.final_url,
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
            assert_eq!(Held::text(text), Held::Reference { sha256: base16ct::lower::encode_string(&Sha256::digest(sha_src.as_bytes())), bytes });
        };
        let over = "x".repeat(WHOLE_LIMIT as usize + 1);
        chk(over.clone(), &over, WHOLE_LIMIT + 1);
        assert!(matches!(Held::text(over[1..].to_owned()), Held::Whole(_)));

        let nul_over = format!("{}\0", "x".repeat(WHOLE_LIMIT as usize - 1));
        let stored = nul_over.replace('\0', "\u{fffd}");
        chk(nul_over, &stored, WHOLE_LIMIT + 2);
        assert_eq!(Held::text("a\0b".to_owned()), Held::Whole("a\u{fffd}b".to_owned()));
    }
}
