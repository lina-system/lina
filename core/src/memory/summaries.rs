// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! The conversation summary tree. Compose with talk's records in the same snapshot.

use crate::talk::records;

const CUT: &str = "SELECT max(s.to_turn)
    FROM memory.summaries AS s
    WHERE s.conversation_id = c.conversation_id AND s.depth = 0
        AND s.to_turn < coalesce((
            SELECT min(t.seq) FROM ({live_turns}) AS t
            WHERE t.conversation_id = c.conversation_id
                AND NOT EXISTS (SELECT FROM memory.summaries AS cov
                                WHERE cov.conversation_id = t.conversation_id
                                    AND cov.depth = 0
                                    AND int8range(cov.from_turn, cov.to_turn, '[]') @> t.seq)
        ), 9223372036854775807)";
pub(crate) const OVERLAPS: &str = "SELECT EXISTS (
        SELECT 1 FROM memory.summaries AS s
        WHERE s.conversation_id = $1 AND s.depth = $2
            AND int8range(s.from_turn, s.to_turn, '[]') && int8range($3, $4, '[]')
    )";
pub(crate) const LATEST: &str =
    "SELECT max(s.made_at) FROM memory.summaries AS s WHERE s.conversation_id = c.conversation_id";

const UNCOVERED_TURNS: &str = "WITH marked AS (
        SELECT t.turn_id, t.conversation_id, t.seq, t.state,
            EXISTS (SELECT FROM memory.summaries AS s
                    WHERE s.conversation_id = t.conversation_id AND s.depth = 0
                        AND int8range(s.from_turn, s.to_turn, '[]') @> t.seq) AS covered
        FROM ({turns}) AS t
    ), placed AS (
        SELECT *, coalesce(lag(covered) OVER (PARTITION BY conversation_id ORDER BY seq), false) AS after_cover FROM marked
    )
    SELECT p.conversation_id, p.seq, p.state IN ('complete', 'failed', 'interrupted'), p.after_cover,
        ({size})
    FROM placed AS p WHERE NOT p.covered ORDER BY p.conversation_id, p.seq";

const SUMMARY_NODES: &str = "WITH marked AS (
        SELECT s.conversation_id, s.depth, s.from_turn, s.to_turn, s.text, s.summary_id::text || ':' || s.xmin::text AS revision,
            EXISTS (SELECT FROM memory.summaries AS up
                    WHERE up.conversation_id = s.conversation_id AND up.depth = s.depth + 1
                        AND up.from_turn <= s.from_turn AND up.to_turn >= s.to_turn) AS held
        FROM memory.summaries AS s
        WHERE s.holder = public.lina_current_person()
    ), placed AS (
        SELECT *,
            coalesce(lag(held) OVER (PARTITION BY conversation_id, depth ORDER BY from_turn), false) AS after_held,
            lag(to_turn) OVER (PARTITION BY conversation_id, depth ORDER BY from_turn) AS prev_to
        FROM marked
    )
    SELECT conversation_id, depth, from_turn, to_turn, text,
        after_held OR EXISTS (
            {gap}
        ) AS broken, revision
    FROM placed WHERE NOT held ORDER BY conversation_id, depth, from_turn";

const NODES: &str = "SELECT s.summary_id, s.depth, s.text,
        ({dates})
    FROM memory.summaries AS s
    WHERE s.conversation_id = $1
        AND s.to_turn <= $2
        AND NOT EXISTS (SELECT FROM memory.summaries AS up
                        WHERE up.conversation_id = s.conversation_id AND up.depth > s.depth
                            AND up.from_turn <= s.from_turn AND up.to_turn >= s.to_turn
                            AND up.to_turn <= $2)
    ORDER BY s.from_turn";

const SUMMARY: &str = "SELECT s.depth, to_char(s.made_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), s.grade,
        substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length
    FROM memory.summaries AS s, LATERAL (SELECT coalesce(CASE WHEN s.depth = 0 THEN
            ({messages})
        ELSE
            (SELECT string_agg('[sum:' || d.summary_id || E']\\n' || d.text, E'\\n\\n' ORDER BY d.from_turn)
             FROM memory.summaries AS d
             WHERE d.conversation_id = s.conversation_id AND d.depth = s.depth - 1
                 AND d.from_turn >= s.from_turn AND d.to_turn <= s.to_turn)
        END, '') AS text) AS body
    WHERE s.summary_id = $1";

pub(crate) fn cut() -> String {
    CUT.replace("{live_turns}", records::LIVE_TURNS)
}

pub(crate) fn uncovered_turns() -> String {
    UNCOVERED_TURNS
        .replace("{turns}", records::TURNS)
        .replace("{size}", records::TURN_SIZE)
}

pub(crate) fn summary_nodes() -> String {
    SUMMARY_NODES.replace("{gap}", records::GAP)
}

pub(crate) fn roots() -> String {
    NODES.replace("{dates}", records::DATES)
}

pub(crate) fn open() -> String {
    SUMMARY
        .replace("{messages}", records::SUMMARY_MESSAGES)
        .replace("{calls}", records::CALLS)
}

pub(crate) struct SummaryNode {
    pub id: i64,
    pub depth: i32,
    pub date: String,
    pub grade: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SummaryInput {
    pub source_kind: String,
    pub source_id: i64,
}

const SUMMARY_NODE: &str = "SELECT s.summary_id, s.depth,
        to_char(s.made_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        s.grade, s.text
    FROM memory.summaries AS s
    WHERE s.summary_id = $1";

const SUMMARY_INPUTS: &str = "SELECT i.source_kind, i.source_id::bigint
    FROM memory.summary_inputs AS i
    WHERE i.summary_id = $1
    ORDER BY i.ordinal ASC";

/// Whether a full walk of the tree under $1, at most $2 levels down, leaves anything out for the caller.
const TREE_OMITS: &str = "WITH RECURSIVE nodes (summary_id, level) AS (
        SELECT $1::bigint, 0
        UNION
        SELECT s.summary_id, n.level + 1
        FROM nodes AS n
        JOIN memory.summary_inputs AS i ON i.summary_id = n.summary_id AND i.source_kind = 'summary'
        JOIN memory.summaries AS s ON s.summary_id = i.source_id::bigint
        WHERE n.level < $2
    )
    SELECT EXISTS (
        SELECT FROM nodes AS n
        LEFT JOIN memory.summary_inputs AS i ON i.summary_id = n.summary_id
        WHERE n.level = $2
            OR i.summary_id IS NULL
            OR (i.source_kind = 'summary'
                AND NOT EXISTS (SELECT FROM memory.summaries AS s WHERE s.summary_id = i.source_id::bigint))
            OR (i.source_kind = 'message' AND NOT EXISTS ({original}))
    )";

/// Reads one summary node under the caller's agent and holder RLS scope.
pub(crate) async fn node(
    tx: &crate::store::Transaction<'_>,
    summary_id: i64,
) -> Result<Option<SummaryNode>, crate::store::StoreError> {
    let Some(row) = tx.query_opt(SUMMARY_NODE, &[&summary_id]).await? else {
        return Ok(None);
    };
    Ok(Some(SummaryNode {
        id: row.get(0),
        depth: row.get(1),
        date: row.get(2),
        grade: row.get(3),
        text: row.get(4),
    }))
}

/// Lists the ordered dependency inputs of a summary.
pub(crate) async fn inputs(
    tx: &crate::store::Transaction<'_>,
    summary_id: i64,
) -> Result<Vec<SummaryInput>, crate::store::StoreError> {
    let rows = tx.query(SUMMARY_INPUTS, &[&summary_id]).await?;
    Ok(rows
        .into_iter()
        .map(|row| SummaryInput {
            source_kind: row.get(0),
            source_id: row.get(1),
        })
        .collect())
}

/// Tells whether the depth bound or an unreadable input leaves the tree under `root` incomplete for the caller.
pub(crate) async fn tree_omits(
    tx: &crate::store::Transaction<'_>,
    root: i64,
    max_depth: usize,
) -> Result<bool, crate::store::StoreError> {
    let sql = TREE_OMITS.replace("{original}", records::LIVE_ORIGINAL);
    let depth = i32::try_from(max_depth).unwrap_or(i32::MAX);
    Ok(tx.query_one(&sql, &[&root, &depth]).await?.get(0))
}
