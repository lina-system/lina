//! Reads of one brain line with its state and, for a replaced one, where its corrections lead.

use tokio_postgres::Row;

use crate::memory::trust;
use crate::store::{StoreError, Transaction};

/// Corrections followed from a replaced line to the one that holds today. The bound also ends a chain that loops.
const CHAIN_MAX: i32 = 64;

/// `last` is the furthest readable line of the chain of replacements: a link the caller cannot read ends the walk. Its
/// state is the one shown to the caller, like that of the line itself.
const OPEN: &str = "SELECT l.at::text, l.grade, 'page:' || l.page_slug, substr(l.text, $2 + 1, $3) AS text,
        length(l.text) AS length,
        memory.line_channel_refs(l.line_id),
        coalesce('line of page:' || l.page_slug, 'line about ' || l.who) AS origin,
        {state} AS state, successor.line_id AS replaced_by, last.line_id AS last_id, last.state AS last_state, last.grade AS last_grade,
        left(last.text, $3) AS last_text,
        to_char(l.ended_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS ended_at, l.end_reason,
        rival.line_id AS contested_with,
        ARRAY(SELECT s.message_id FROM memory.line_sources AS s WHERE s.line_id = l.line_id AND s.message_id IS NOT NULL ORDER BY s.message_id) AS message_ids
    FROM memory.lines AS l LEFT JOIN memory.lines AS successor
        ON successor.line_id = l.replaced_by AND memory.line_readable(successor.line_id)
    {rival}
    LEFT JOIN LATERAL (
        WITH RECURSIVE chain AS (
            SELECT 1 AS hop, s.line_id, s.replaced_by
            FROM memory.lines AS s WHERE s.line_id = l.replaced_by AND memory.line_readable(s.line_id)
            UNION ALL
            SELECT c.hop + 1, s.line_id, s.replaced_by
            FROM chain AS c JOIN memory.lines AS s ON s.line_id = c.replaced_by
            WHERE c.hop < $4 AND memory.line_readable(s.line_id)
        )
        SELECT l.line_id, {state} AS state, l.grade, l.text
        FROM chain JOIN memory.lines AS l USING (line_id) {rival} ORDER BY chain.hop DESC LIMIT 1
    ) AS last ON true
    WHERE l.line_id = $1";

/// One line for the `open` tool: `chars` characters of its text from `at`.
pub(crate) async fn open(
    tx: &Transaction<'_>,
    line: i64,
    at: i32,
    chars: i32,
) -> Result<Option<Row>, StoreError> {
    let sql = OPEN
        .replace("{state}", trust::SHOWN_STATE)
        .replace("{rival}", trust::RIVAL);
    Ok(tx
        .query_opt(&sql, &[&line, &at, &chars, &CHAIN_MAX])
        .await?)
}
