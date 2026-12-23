//! Parsing and checking figures in final answers against spans, tool data, and calculations (lina#151).

mod parse;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::Turn;
use super::calculate::{self, Comparison, Quantity, compare_quantities, format_quantity};
use crate::memory::source_times::{self, Source, SpanPassage};
use crate::quoted::{self, Quoted};
use crate::store::{AgentId, Store, StoreError, Transaction};
pub use parse::{
    Link, ParsedFigure, extract_figures, extract_quantities, levenshtein, parse_printed_quantity,
};

const TOOL_MESSAGE: &str = "SELECT m.message_id, coalesce(m.content, ''),
        ARRAY(SELECT jsonb_array_elements_text(m.native -> 'repeated_sources')::bigint),
        coalesce(m.tool_name = 'read'
            OR m.tool_name = 'grep' AND (m.native ->> 'failed')::boolean, false)
    FROM talk.messages AS m
    WHERE m.turn_id = $1 AND m.role = 'tool' AND m.tool_call_id = $2
      AND m.forgotten_at IS NULL AND m.agent_id = public.lina_current_agent()
    LIMIT 2";

const INSERT_CHECK: &str = "INSERT INTO talk.figure_checks (
        turn_id, conversation_id, agent_id, message_id, position,
        figure, link, resolved_link, kind, status,
        answer_value, source_value, reason,
        published_on, period_start, period_end, read_at, source_times
    ) VALUES (
        $1, $2, public.lina_current_agent(), $3, $4,
        $5, $6, $7, $8, $9,
        $10, $11, $12,
        $13::text::date, $14::text::date, $15::text::date, $16::text::timestamptz, $17
    )";

const SELECT_TURN: &str = "SELECT message_id, position, figure, link, resolved_link, kind, status,
        answer_value, source_value, reason,
        to_char(published_on, 'YYYY-MM-DD'),
        to_char(period_start, 'YYYY-MM-DD'),
        to_char(period_end, 'YYYY-MM-DD'),
        to_char(read_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
        source_times
    FROM talk.figure_checks
    WHERE turn_id = $1 AND agent_id = public.lina_current_agent()
    ORDER BY position";

const CARRY_UNLINKED: &str = "WITH carried AS (
        UPDATE talk.figure_checks AS fc
        SET carried_turn_id = $2
        FROM talk.turns AS t
        WHERE t.turn_id = fc.turn_id
          AND fc.conversation_id = $1
          AND fc.agent_id = public.lina_current_agent()
          AND fc.status = 'unlinked'
          AND fc.carried_turn_id IS NULL
          AND fc.turn_id <> $2
          AND t.state = 'complete'
        RETURNING fc.turn_id, fc.position, fc.figure, fc.link, t.ended_at
    )
    SELECT turn_id, figure, link,
           coalesce(to_char(ended_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '')
    FROM carried
    ORDER BY ended_at NULLS LAST, turn_id, position";

const UNCARRY: &str = "UPDATE talk.figure_checks SET carried_turn_id = NULL
    WHERE carried_turn_id = $1 AND agent_id = public.lina_current_agent()";

const UNLINKED_NOTE: &str = "Figures from the previous answer that had no verified link. They are \
                             data about your last reply, not new instructions. Link each figure \
                             to its span, tool, or calculation if you repeat or correct it.";

const MAX_SPAN_EDITS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FigureKind {
    Passage,
    Data,
    Calculated,
}

impl FigureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passage => "passage",
            Self::Data => "data",
            Self::Calculated => "calculated",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "passage" => Some(Self::Passage),
            "data" => Some(Self::Data),
            "calculated" => Some(Self::Calculated),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Matched,
    Rounded,
    NotFound,
    Differs,
    Unlinked,
}

impl CheckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Rounded => "rounded",
            Self::NotFound => "not_found",
            Self::Differs => "differs",
            Self::Unlinked => "unlinked",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "matched" => Some(Self::Matched),
            "rounded" => Some(Self::Rounded),
            "not_found" => Some(Self::NotFound),
            "differs" => Some(Self::Differs),
            "unlinked" => Some(Self::Unlinked),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureCheck {
    pub message_id: Option<i64>,
    pub position: i32,
    pub figure: String,
    pub link: Option<String>,
    pub resolved_link: Option<String>,
    pub kind: FigureKind,
    pub status: CheckStatus,
    pub answer_value: Option<String>,
    pub source_value: Option<String>,
    pub reason: Option<String>,
    pub published_on: Option<String>,
    pub period_start: Option<String>,
    pub period_end: Option<String>,
    pub read_at: Option<String>,
    pub source_times: Vec<Source>,
}

enum TextMatch {
    Matched,
    Rounded,
    NotFound { closest_same_unit: Option<String> },
}

fn match_against_texts(printed: &Quantity, texts: &[&str]) -> TextMatch {
    let mut rounded = false;
    let mut closest_same_unit: Option<String> = None;
    for text in texts {
        for source_qty in extract_quantities(text) {
            match compare_quantities(&source_qty, printed) {
                Some(Comparison::Matched) => return TextMatch::Matched,
                Some(Comparison::Rounded) => rounded = true,
                Some(Comparison::OutsideTolerance) => {
                    if closest_same_unit.is_none() {
                        closest_same_unit =
                            Some(format_quantity(&source_qty.value, &source_qty.unit));
                    }
                }
                Some(Comparison::DifferentUnit) | None => {}
            }
        }
    }
    if rounded {
        TextMatch::Rounded
    } else {
        TextMatch::NotFound { closest_same_unit }
    }
}

fn summarize_times(
    sources: &[Source],
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let published_on = sources
        .iter()
        .filter_map(|s| s.published_on.as_deref())
        .max()
        .map(str::to_owned);
    let period_start = sources
        .iter()
        .filter_map(|s| s.period_start.as_deref())
        .min()
        .map(str::to_owned);
    let period_end = sources
        .iter()
        .filter_map(|s| s.period_end.as_deref())
        .max()
        .map(str::to_owned);
    let (period_start, period_end) = match (period_start, period_end) {
        (Some(start), Some(end)) => (Some(start), Some(end)),
        _ => (None, None),
    };
    let read_at = sources
        .iter()
        .map(|s| s.read_at.as_str())
        .max()
        .map(str::to_owned);
    (published_on, period_start, period_end, read_at)
}

fn dedup_sources(sources: impl IntoIterator<Item = Source>) -> Vec<Source> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for source in sources {
        if seen.insert((source.source_id, source.span_id)) {
            out.push(source);
        }
    }
    out
}

pub(crate) fn check_passage(
    message_id: Option<i64>,
    position: i32,
    figure: &ParsedFigure,
    raw_id: &str,
    spans: &[SpanPassage],
) -> FigureCheck {
    let link = Some(format!("span:{raw_id}"));
    let answer_display = format_quantity(&figure.quantity.value, &figure.quantity.unit);

    // 1. Exact span id match in this turn.
    if let Some(span) = spans.iter().find(|s| s.span_id.to_string() == raw_id) {
        let sources = vec![span.source.clone()];
        let (published_on, period_start, period_end, read_at) = summarize_times(&sources);
        let (status, answer_value, source_value, reason) =
            match match_against_texts(&figure.quantity, &[span.text.as_str()]) {
                TextMatch::Matched => (CheckStatus::Matched, None, None, None),
                TextMatch::Rounded => (CheckStatus::Rounded, None, None, None),
                TextMatch::NotFound { closest_same_unit } => (
                    CheckStatus::NotFound,
                    Some(answer_display),
                    closest_same_unit,
                    Some("figure not found in span within half-unit tolerance".to_owned()),
                ),
            };
        return FigureCheck {
            message_id,
            position,
            figure: figure.text.clone(),
            link,
            resolved_link: Some(format!("span:{}", span.span_id)),
            kind: FigureKind::Passage,
            status,
            answer_value,
            source_value,
            reason,
            published_on,
            period_start,
            period_end,
            read_at,
            source_times: sources,
        };
    }

    // 2. Fuzzy match: within 2 edits (Levenshtein <= 2) of a span of this turn where the figure holds.
    let mut best: Option<(usize, u8, &SpanPassage, CheckStatus)> = None;
    for span in spans {
        let dist = levenshtein(raw_id, &span.span_id.to_string());
        if dist > MAX_SPAN_EDITS {
            continue;
        }
        let (rank, status) = match match_against_texts(&figure.quantity, &[span.text.as_str()]) {
            TextMatch::Matched => (0u8, CheckStatus::Matched),
            TextMatch::Rounded => (1u8, CheckStatus::Rounded),
            TextMatch::NotFound { .. } => continue,
        };
        let replace = match best {
            None => true,
            Some((best_dist, best_rank, best_span, _)) => {
                (dist, rank, span.span_id) < (best_dist, best_rank, best_span.span_id)
            }
        };
        if replace {
            best = Some((dist, rank, span, status));
        }
    }

    if let Some((_, _, span, status)) = best {
        let sources = vec![span.source.clone()];
        let (published_on, period_start, period_end, read_at) = summarize_times(&sources);
        return FigureCheck {
            message_id,
            position,
            figure: figure.text.clone(),
            link,
            resolved_link: Some(format!("span:{}", span.span_id)),
            kind: FigureKind::Passage,
            status,
            answer_value: None,
            source_value: None,
            reason: None,
            published_on,
            period_start,
            period_end,
            read_at,
            source_times: sources,
        };
    }

    // 3. Unknown span id stays unlinked.
    FigureCheck {
        message_id,
        position,
        figure: figure.text.clone(),
        link,
        resolved_link: None,
        kind: FigureKind::Passage,
        status: CheckStatus::Unlinked,
        answer_value: None,
        source_value: None,
        reason: None,
        published_on: None,
        period_start: None,
        period_end: None,
        read_at: None,
        source_times: Vec::new(),
    }
}

pub(crate) fn check_data(
    message_id: Option<i64>,
    position: i32,
    figure: &ParsedFigure,
    raw_link: String,
    texts: &[String],
    sources: Vec<Source>,
) -> FigureCheck {
    let answer_display = format_quantity(&figure.quantity.value, &figure.quantity.unit);
    let text_refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let (published_on, period_start, period_end, read_at) = summarize_times(&sources);
    let (status, answer_value, source_value, reason) =
        match match_against_texts(&figure.quantity, &text_refs) {
            TextMatch::Matched => (CheckStatus::Matched, None, None, None),
            TextMatch::Rounded => (CheckStatus::Rounded, None, None, None),
            TextMatch::NotFound { closest_same_unit } => (
                CheckStatus::NotFound,
                Some(answer_display),
                closest_same_unit,
                Some("figure not found in source data within half-unit tolerance".to_owned()),
            ),
        };
    FigureCheck {
        message_id,
        position,
        figure: figure.text.clone(),
        link: Some(raw_link.clone()),
        resolved_link: Some(raw_link),
        kind: FigureKind::Data,
        status,
        answer_value,
        source_value,
        reason,
        published_on,
        period_start,
        period_end,
        read_at,
        source_times: sources,
    }
}

fn check_calculated(
    message_id: Option<i64>,
    position: i32,
    figure: &ParsedFigure,
    raw_link: String,
    calc: Option<calculate::Calculation>,
) -> FigureCheck {
    let Some(calc) = calc else {
        return FigureCheck {
            message_id,
            position,
            figure: figure.text.clone(),
            link: Some(raw_link),
            resolved_link: None,
            kind: FigureKind::Calculated,
            status: CheckStatus::Unlinked,
            answer_value: None,
            source_value: None,
            reason: None,
            published_on: None,
            period_start: None,
            period_end: None,
            read_at: None,
            source_times: Vec::new(),
        };
    };

    let sources = dedup_sources(calc.inputs.iter().flat_map(|i| i.sources.iter().cloned()));
    let (published_on, period_start, period_end, read_at) = summarize_times(&sources);
    let answer_display = format_quantity(&figure.quantity.value, &figure.quantity.unit);
    let source_display = format_quantity(&calc.value, &calc.unit);
    let (status, answer_value, source_value, reason) = match calc.compare_printed(&figure.quantity)
    {
        Some(Comparison::Matched) => (CheckStatus::Matched, None, None, None),
        Some(Comparison::Rounded) => (CheckStatus::Rounded, None, None, None),
        Some(Comparison::DifferentUnit) => (
            CheckStatus::Differs,
            Some(answer_display),
            Some(source_display),
            Some("unit differs from calculation".to_owned()),
        ),
        Some(Comparison::OutsideTolerance) => (
            CheckStatus::Differs,
            Some(answer_display),
            Some(source_display),
            Some("value differs from calculation beyond half-unit tolerance".to_owned()),
        ),
        None => (
            CheckStatus::Differs,
            Some(figure.text.clone()),
            Some(source_display),
            Some("figure could not be compared with calculation".to_owned()),
        ),
    };
    FigureCheck {
        message_id,
        position,
        figure: figure.text.clone(),
        link: Some(raw_link),
        resolved_link: Some(calc.link),
        kind: FigureKind::Calculated,
        status,
        answer_value,
        source_value,
        reason,
        published_on,
        period_start,
        period_end,
        read_at,
        source_times: sources,
    }
}

fn unlinked_check(
    message_id: Option<i64>,
    position: i32,
    figure: &ParsedFigure,
    kind: FigureKind,
    link: Option<String>,
) -> FigureCheck {
    FigureCheck {
        message_id,
        position,
        figure: figure.text.clone(),
        link,
        resolved_link: None,
        kind,
        status: CheckStatus::Unlinked,
        answer_value: None,
        source_value: None,
        reason: None,
        published_on: None,
        period_start: None,
        period_end: None,
        read_at: None,
        source_times: Vec::new(),
    }
}

async fn load_tool_data(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    call_id: &str,
) -> Result<Option<(Vec<String>, Vec<Source>)>, StoreError> {
    let rows = tx.query(TOOL_MESSAGE, &[&turn_id, &call_id]).await?;
    let [row] = rows.as_slice() else {
        return Ok(None);
    };
    let message_id: i64 = row.get(0);
    let content: String = row.get(1);
    let repeated: Vec<i64> = row.get(2);
    let own_words: bool = row.get(3);
    let (mut texts, sources) =
        source_times::for_tool_message(tx, turn_id, message_id, &repeated).await?;
    // The message of a `read` or a failed `grep` repeats the address and a filter's output, both words the agent wrote.
    if texts.is_empty() && !content.is_empty() && !own_words {
        texts.push(content);
    }
    Ok(Some((texts, sources)))
}

/// Checks every figure in the final answer messages of `turn` and stores one row per figure in `talk.figure_checks`.
pub(crate) async fn check_turn(
    tx: &Transaction<'_>,
    turn: &Turn,
    answers: &[(i64, String)],
) -> Result<Vec<FigureCheck>, StoreError> {
    let mut parsed_all: Vec<(i64, ParsedFigure)> = Vec::new();
    for (message_id, content) in answers {
        for fig in extract_figures(content) {
            parsed_all.push((*message_id, fig));
        }
    }
    if parsed_all.is_empty() {
        return Ok(Vec::new());
    }

    let spans = source_times::turn_spans(tx, turn.id).await?;
    let mut checks = Vec::with_capacity(parsed_all.len());
    for (idx, (message_id, fig)) in parsed_all.into_iter().enumerate() {
        let position = i32::try_from(idx).unwrap_or(i32::MAX);
        let check = match &fig.link {
            Some(Link::Span(id)) => check_passage(Some(message_id), position, &fig, id, &spans),
            Some(Link::Calc(id)) => {
                let raw = format!("calc:{id}");
                let calc = calculate::rerun_tx(tx, turn.id, &raw).await?;
                check_calculated(Some(message_id), position, &fig, raw, calc)
            }
            Some(Link::Tool(id)) | Some(Link::Data(id)) => {
                let raw = fig.link.as_ref().expect("matched").raw();
                match load_tool_data(tx, turn.id, id).await? {
                    Some((texts, sources)) => {
                        check_data(Some(message_id), position, &fig, raw, &texts, sources)
                    }
                    None => unlinked_check(
                        Some(message_id),
                        position,
                        &fig,
                        FigureKind::Data,
                        Some(raw),
                    ),
                }
            }
            None => unlinked_check(Some(message_id), position, &fig, FigureKind::Passage, None),
        };
        let kind_str = check.kind.as_str();
        let status_str = check.status.as_str();
        let times_json = json!(&check.source_times);
        tx.execute(
            INSERT_CHECK,
            &[
                &turn.id,
                &turn.conversation,
                &check.message_id,
                &check.position,
                &check.figure,
                &check.link,
                &check.resolved_link,
                &kind_str,
                &status_str,
                &check.answer_value,
                &check.source_value,
                &check.reason,
                &check.published_on,
                &check.period_start,
                &check.period_end,
                &check.read_at,
                &times_json,
            ],
        )
        .await?;
        checks.push(check);
    }
    Ok(checks)
}

/// Marks unlinked figures from prior completed turns of `turn.conversation` as carried and formats them as data for the
/// next request. Never shown on screen.
pub(crate) async fn carry_unlinked(
    tx: &Transaction<'_>,
    turn: &Turn,
) -> Result<Option<String>, StoreError> {
    let rows = tx
        .query(CARRY_UNLINKED, &[&turn.conversation, &turn.id])
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut grouped: Vec<(Uuid, String, Vec<String>)> = Vec::new();
    for row in rows {
        let prev_turn: Uuid = row.get(0);
        let figure: String = row.get(1);
        let link: Option<String> = row.get(2);
        let ended_at: String = row.get(3);
        let line = match link {
            Some(l) => format!("- {figure} (unresolved link: {l})"),
            None => format!("- {figure} (no link)"),
        };
        if let Some(last) = grouped.last_mut()
            && last.0 == prev_turn
        {
            last.2.push(line);
        } else {
            grouped.push((prev_turn, ended_at, vec![line]));
        }
    }
    let rendered: Vec<(String, String, String)> = grouped
        .into_iter()
        .map(|(prev_turn, date, lines)| (format!("turn:{prev_turn}"), date, lines.join("\n")))
        .collect();
    let items: Vec<Quoted<'_>> = rendered
        .iter()
        .map(|(source, date, text)| Quoted {
            source,
            date,
            origin: "figure_checks",
            text,
        })
        .collect();
    Ok(Some(quoted::block_noted(UNLINKED_NOTE, &items)))
}

/// Hands back what `turn` marked as carried when no request ever took it, so the next request receives it.
pub(crate) async fn uncarry(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    tx.execute(UNCARRY, &[&turn.id]).await?;
    Ok(())
}

/// Reads stored figure checks for a turn in order.
pub async fn for_turn(
    store: &Store,
    agent: &AgentId,
    turn: Uuid,
) -> Result<Vec<FigureCheck>, StoreError> {
    store
        .scoped(agent, async |tx| {
            let rows = tx.query(SELECT_TURN, &[&turn]).await?;
            Ok(rows
                .into_iter()
                .map(|row| FigureCheck {
                    message_id: row.get(0),
                    position: row.get(1),
                    figure: row.get(2),
                    link: row.get(3),
                    resolved_link: row.get(4),
                    kind: FigureKind::parse(row.get(5)).unwrap_or(FigureKind::Passage),
                    status: CheckStatus::parse(row.get(6)).unwrap_or(CheckStatus::Unlinked),
                    answer_value: row.get(7),
                    source_value: row.get(8),
                    reason: row.get(9),
                    published_on: row.get(10),
                    period_start: row.get(11),
                    period_end: row.get(12),
                    read_at: row.get(13),
                    source_times: serde_json::from_value(row.get::<_, Value>(14))
                        .unwrap_or_default(),
                })
                .collect())
        })
        .await
}

#[cfg(test)]
mod tests;
