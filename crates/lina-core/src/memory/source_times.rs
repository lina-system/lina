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
