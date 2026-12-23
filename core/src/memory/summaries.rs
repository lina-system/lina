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
    SUMMARY.replace("{messages}", records::SUMMARY_MESSAGES)
}

pub(crate) struct SummaryNode {
    pub id: i64,
    pub depth: i32,
    pub date: String,
    pub grade: String,
    pub text: String,
}

#[derive(Clone)]
pub(crate) struct SummaryInput {
    pub ordinal: i32,
    pub source_kind: String,
    pub source_id: String,
}

const SUMMARY_NODE: &str = "SELECT s.summary_id, s.depth,
        to_char(s.made_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        s.grade, s.text
    FROM memory.summaries AS s
    WHERE s.summary_id = $1";

const SUMMARY_INPUTS_FROM: &str = "SELECT i.ordinal, i.source_kind, i.source_id
    FROM memory.summary_inputs AS i
    WHERE i.summary_id = $1 AND i.ordinal >= $2
    ORDER BY i.ordinal ASC";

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

/// Lists the ordered dependency inputs of a summary starting at `from_ordinal`.
pub(crate) async fn inputs_from(
    tx: &crate::store::Transaction<'_>,
    summary_id: i64,
    from_ordinal: i32,
) -> Result<Vec<SummaryInput>, crate::store::StoreError> {
    let rows = tx
        .query(SUMMARY_INPUTS_FROM, &[&summary_id, &from_ordinal])
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| SummaryInput {
            ordinal: row.get(0),
            source_kind: row.get(1),
            source_id: row.get(2),
        })
        .collect())
}
