//! Reads of one brain line with its state and, for a replaced one, where its corrections lead.

use tokio_postgres::Row;

use crate::store::{StoreError, Transaction};

/// Corrections followed from a replaced line to the one that holds today. The bound also ends a chain that loops.
const CHAIN_MAX: i32 = 64;

/// Characters of the line that holds today shown beside a replaced one: enough for any remembered fact, and small enough
/// to leave the page to the replaced line's own text. The rest is behind that line's own ref.
const NOW_CHARS: i32 = 2_000;

/// `last` is the furthest readable line of the chain of replacements: a link the caller cannot read ends the walk.
const OPEN: &str = "SELECT l.at::text, l.grade, 'page:' || l.page_slug, substr(l.text, $2 + 1, $3) AS text,
        length(l.text) AS length,
        memory.line_channel_refs(l.line_id),
        coalesce('line of page:' || l.page_slug, 'line about ' || l.who) AS origin,
        l.state, l.replaced_by, last.line_id AS last_id, last.state AS last_state, last.grade AS last_grade,
        left(last.text, $5) AS last_text, CASE WHEN length(last.text) > $5 THEN $5 END AS last_next,
        to_char(l.ended_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS ended_at, l.end_reason,
        l.contested_with,
        ARRAY(SELECT s.message_id FROM memory.line_sources AS s WHERE s.line_id = l.line_id AND s.message_id IS NOT NULL ORDER BY s.message_id) AS message_ids
    FROM memory.lines AS l LEFT JOIN LATERAL (
        WITH RECURSIVE chain AS (
            SELECT 1 AS hop, s.line_id, s.replaced_by
            FROM memory.lines AS s WHERE s.line_id = l.replaced_by AND memory.line_readable(s.line_id)
            UNION ALL
            SELECT c.hop + 1, s.line_id, s.replaced_by
            FROM chain AS c JOIN memory.lines AS s ON s.line_id = c.replaced_by
            WHERE c.hop < $4 AND memory.line_readable(s.line_id)
        )
        SELECT s.line_id, s.state, s.grade, s.text
        FROM chain JOIN memory.lines AS s USING (line_id) ORDER BY chain.hop DESC LIMIT 1
    ) AS last ON true
    WHERE l.line_id = $1";

/// One line for the `open` tool: `chars` characters of its text from `at`.
pub(crate) async fn open(
    tx: &Transaction<'_>,
    line: i64,
    at: i32,
    chars: i32,
) -> Result<Option<Row>, StoreError> {
    Ok(tx
        .query_opt(OPEN, &[&line, &at, &chars, &CHAIN_MAX, &NOW_CHARS])
        .await?)
}
