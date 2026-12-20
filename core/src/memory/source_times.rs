use crate::store::{StoreError, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub source_id: i64,
    pub span_id: Option<i64>,
    pub published_on: Option<String>,
    pub period_start: Option<String>,
    pub period_end: Option<String>,
    pub read_at: String,
}

pub(crate) enum Origin {
    Span(i64),
    Message { id: i64, repeated: Vec<i64> },
}

#[derive(Clone, Debug)]
pub(crate) struct SpanPassage {
    pub span_id: i64,
    pub text: String,
    pub source: Source,
}

const TURN_SPANS: &str = "SELECT DISTINCT ON (s.span_id)
        s.span_id,
        src.source_id,
        checked.text,
        to_char(src.published_on, 'YYYY-MM-DD'),
        to_char(src.period_start, 'YYYY-MM-DD'),
        to_char(src.period_end, 'YYYY-MM-DD'),
        to_char(src.read_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
    FROM (
        SELECT p.span_id, p.source_id
        FROM memory.spans AS p
        JOIN memory.sources AS src ON src.source_id = p.source_id
        WHERE src.turn_id = $1 AND src.agent_id = public.lina_current_agent()
        UNION
        SELECT r.span_id, r.source_id
        FROM memory.received_spans($1) AS r
    ) AS s
    JOIN memory.sources AS src ON src.source_id = s.source_id
    CROSS JOIN LATERAL memory.read_span(s.span_id) AS checked
    WHERE checked.state = 'ok'
    ORDER BY s.span_id";

const TOOL_SOURCES: &str = "SELECT s.source_id, s.body,
        to_char(s.published_on, 'YYYY-MM-DD'),
        to_char(s.period_start, 'YYYY-MM-DD'),
        to_char(s.period_end, 'YYYY-MM-DD'),
        to_char(s.read_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
    FROM memory.sources AS s
    WHERE s.turn_id = $1 AND s.agent_id = public.lina_current_agent()
      AND (s.message_id = $2 OR s.source_id = ANY($3::bigint[]))
    ORDER BY s.source_id LIMIT 65";

pub(crate) async fn turn_spans(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<Vec<SpanPassage>, StoreError> {
    let rows = tx.query(TURN_SPANS, &[&turn]).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let span_id: i64 = row.get(0);
            SpanPassage {
                span_id,
                text: row.get(2),
                source: Source {
                    source_id: row.get(1),
                    span_id: Some(span_id),
                    published_on: row.get(3),
                    period_start: row.get(4),
                    period_end: row.get(5),
                    read_at: row.get(6),
                },
            }
        })
        .collect())
}

pub(crate) async fn for_tool_message(
    tx: &Transaction<'_>,
    turn: Uuid,
    message_id: i64,
    repeated: &[i64],
) -> Result<(Vec<String>, Vec<Source>), StoreError> {
    let rows = tx
        .query(TOOL_SOURCES, &[&turn, &message_id, &repeated])
        .await?;
    let mut texts = Vec::new();
    let mut sources = Vec::new();
    for row in rows {
        if let Some(body) = row.get::<_, Option<String>>(1) {
            texts.push(body);
        }
        sources.push(Source {
            source_id: row.get(0),
            span_id: None,
            published_on: row.get(2),
            period_start: row.get(3),
            period_end: row.get(4),
            read_at: row.get(5),
        });
    }
    Ok((texts, sources))
}

pub(crate) async fn for_input(
    tx: &Transaction<'_>,
    turn: Uuid,
    origin: Origin,
) -> Result<Vec<Source>, StoreError> {
    let (message, span, repeated) = match origin {
        Origin::Span(id) => (None, Some(id), Vec::new()),
        Origin::Message { id, repeated } => (Some(id), None, repeated),
    };
    let rows = tx.query(
        "SELECT s.source_id, p.span_id, to_char(s.published_on, 'YYYY-MM-DD'),
                to_char(s.period_start, 'YYYY-MM-DD'), to_char(s.period_end, 'YYYY-MM-DD'),
                to_char(s.read_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM memory.sources AS s LEFT JOIN memory.spans AS p ON p.source_id = s.source_id AND p.span_id = $3
         WHERE s.turn_id = $1 AND s.agent_id = public.lina_current_agent()
           AND (s.message_id = $2 OR s.source_id = ANY($4::bigint[]) OR (p.span_id = $3 AND EXISTS
                (SELECT FROM memory.read_span(p.span_id) WHERE state = 'ok')))
         ORDER BY s.source_id LIMIT 65",
        &[&turn, &message, &span, &repeated],
    ).await?;
    Ok(rows
        .into_iter()
        .map(|row| Source {
            source_id: row.get(0),
            span_id: row.get(1),
            published_on: row.get(2),
            period_start: row.get(3),
            period_end: row.get(4),
            read_at: row.get(5),
        })
        .collect())
}
