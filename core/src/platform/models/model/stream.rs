use std::fmt;
use std::time::Instant;

use eventsource_stream::{EventStreamError, Eventsource as _};
use futures_util::StreamExt as _;
use reqwest::Response;
use serde::Deserialize;
use serde_json::Value;

use super::magpie::{MAX_ERROR_BYTES, transport};
use super::{Completion, ModelError};
use crate::talk::failure::{Cause, Failure};

const THINK_TAGS: [(&str, &str); 9] = [
    ("<think>", "</think>"),
    ("<thinking>", "</thinking>"),
    ("<reasoning>", "</reasoning>"),
    ("<thought>", "</thought>"),
    ("<reasoning_scratchpad>", "</reasoning_scratchpad>"),
    ("<思考>", "</思考>"),
    ("<反思>", "</反思>"),
    ("<推理>", "</推理>"),
    ("<推敲>", "</推敲>"),
];

#[derive(Deserialize)]
struct Chunk {
    model: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<Value>,
    error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Choice {
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    /// Whether the chunk held reasoning, under either name gateways give it; its text is never kept.
    #[serde(default, deserialize_with = "holds_text")]
    reasoning_content: bool,
    #[serde(default, deserialize_with = "holds_text")]
    reasoning: bool,
}

fn holds_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        Some(_) => true,
    })
}

/// Reads magpie's server-sent events into visible, redacted text.
pub(super) async fn read(
    response: Response,
    key: &str,
    label: &str,
    first: &mut Option<Instant>,
) -> Result<Completion, ModelError> {
    let (mut sent, mut order) = (String::new(), Order::default());
    let result = events(response, key, &mut order, &mut sent).await;
    *first = order.first;
    if !order.runs.is_empty() {
        eprintln!("lina-core: stream {label}: {order}");
    }
    match result {
        Ok((usage, model)) if !sent.is_empty() => Ok(Completion {
            text: sent,
            usage,
            model,
        }),
        Ok(_) => Err(ModelError::Retry {
            after: None,
            cause: Cause::EndedEarly,
            message: "the model answered with no text".into(),
        }),
        Err(Failure { cause, text }) if sent.is_empty() => Err(ModelError::Retry {
            after: None,
            cause,
            message: text,
        }),
        Err(Failure { cause, text }) => Err(ModelError::Final {
            cause,
            message: text,
        }),
    }
}

async fn events(
    response: Response,
    key: &str,
    order: &mut Order,
    sent: &mut String,
) -> Result<(Option<Value>, Option<String>), Failure> {
    let mut events = response.bytes_stream().eventsource();
    let (mut redactor, mut scrubber, mut usage, mut model, mut finished) = (
        Redactor::default(),
        VisibleText::default(),
        None,
        None,
        false,
    );
    while let Some(event) = events.next().await {
        let event = event.map_err(|error| {
            ended_early(match error {
                EventStreamError::Transport(error) => transport(&error, key),
                _ => "invalid model response".to_owned(),
            })
        })?;
        if event.data.trim() == "[DONE]" {
            finished = true;
            break;
        }
        let chunk: Chunk =
            serde_json::from_str(&event.data).map_err(|_| ended_early("invalid model response"))?;
        if chunk.error.is_some() {
            return Err(stream_error(&event.data));
        }
        if model.is_none()
            && let Some(reported) = chunk.model.filter(|m| !m.trim().is_empty())
        {
            model = Some(reported);
        }
        if chunk.usage.is_some() {
            usage = chunk.usage;
        }
        let Some(choice) = chunk.choices.into_iter().next() else {
            continue;
        };
        finished |= choice.finish_reason.is_some();
        let Some(delta) = choice.delta else { continue };
        if delta.reasoning_content || delta.reasoning {
            order.note(Kind::Reasoning);
        }
        if let Some(content) = delta.content.filter(|c| !c.is_empty()) {
            let content = order.content(content);
            sent.push_str(&scrubber.push(&redactor.push(&content, key)));
        }
    }
    if !finished {
        return Err(ended_early("model stream ended before completion"));
    }
    sent.push_str(&scrubber.push(&redactor.pending));
    sent.push_str(&scrubber.finish());
    Ok((usage, model))
}

fn ended_early(text: impl Into<String>) -> Failure {
    Failure {
        cause: Cause::EndedEarly,
        text: text.into(),
    }
}

fn stream_error(data: &str) -> Failure {
    // Inspect the bounded error envelope only on failure so normal chunks avoid a Value tree.
    let body: Value = if data.len() > MAX_ERROR_BYTES {
        Value::Null
    } else {
        serde_json::from_str(data).unwrap_or_default()
    };
    let error = &body["error"];
    let status = [
        &error["status_code"],
        &error["status"],
        &error["http_status"],
        &error["code"],
        &body["code"],
    ]
    .into_iter()
    .filter_map(Value::as_u64)
    .find(|n| (400..600).contains(n));
    let context = status.map_or_else(
        || "magpie stream failed".to_owned(),
        |s| format!("magpie stream failed with HTTP {s}"),
    );
    let cause = match status {
        Some(429) => Cause::Limit { resets: None },
        // A timeout is no refusal.
        Some(408) => Cause::EndedEarly,
        Some(400..=499) => Cause::Refused,
        _ => Cause::EndedEarly,
    };
    Failure {
        cause,
        text: format!("{context}: {}", cause.name()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Reasoning,
    Content,
}

#[derive(Default)]
struct Order {
    runs: Vec<(Kind, usize)>,
    first: Option<Instant>,
    last: Option<char>,
}

impl Order {
    fn note(&mut self, kind: Kind) {
        if kind != Kind::Reasoning {
            self.first.get_or_insert_with(Instant::now);
        }
        match self.runs.last_mut() {
            Some((last, count)) if *last == kind => *count += 1,
            _ => self.runs.push((kind, 1)),
        }
    }

    fn content(&mut self, text: String) -> String {
        let resumes = matches!(self.runs.last(), Some((Kind::Reasoning, _)));
        self.note(Kind::Content);
        let text =
            if resumes && self.last.is_some_and(ends_sentence) && !text.starts_with(['\n', '\r']) {
                format!("\n\n{text}")
            } else {
                text
            };
        self.last = text.chars().next_back().or(self.last);
        text
    }
}

impl fmt::Display for Order {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        for (at, (kind, count)) in self.runs.iter().enumerate() {
            let letter = if *kind == Kind::Reasoning { 'R' } else { 'C' };
            write!(
                formatter,
                "{}{letter}{count}",
                if at == 0 { "" } else { " " }
            )?;
        }
        Ok(())
    }
}

/// A sentence's end, or a closing quote or bracket.
fn ends_sentence(last: char) -> bool {
    [
        '.', '!', '?', ':', '。', '！', '？', '：', '"', '\'', '”', '’', ')', ']', '}', '）', '」',
        '』', '》', '〉',
    ]
    .contains(&last)
}

/// Holds back only the end of the text that could still become the key.
#[derive(Default)]
struct Redactor {
    pending: String,
}

impl Redactor {
    fn push(&mut self, text: &str, key: &str) -> String {
        self.pending.push_str(text);
        self.pending = self.pending.replace(key, "[REDACTED]");
        // A provider can split an echoed key across SSE chunks. Hold only the ambiguous suffix.
        let suffix = key
            .char_indices()
            .map(|(end, _)| end)
            .rev()
            .find(|&end| self.pending.ends_with(&key[..end]))
            .unwrap_or_default();
        let held = self.pending.split_off(self.pending.len() - suffix);
        std::mem::replace(&mut self.pending, held)
    }
}

/// Removes reasoning that a model inlines in think tags from the visible text.
#[derive(Default)]
struct VisibleText {
    pending: String,
    closing: Option<&'static str>,
    line_has_text: bool,
}

impl VisibleText {
    fn push(&mut self, text: &str) -> String {
        self.pending.push_str(text);
        self.drain(false)
    }

    fn finish(mut self) -> String {
        self.drain(true)
    }

    fn note_line(&mut self, prefix: &str) {
        if let Some((_, last_line)) = prefix.rsplit_once('\n') {
            self.line_has_text = !last_line.trim().is_empty();
        } else {
            self.line_has_text |= !prefix.trim().is_empty();
        }
    }

    fn drain(&mut self, finished: bool) -> String {
        let mut visible = String::new();
        while let Some(start) = self.pending.find('<') {
            if self.closing.is_none() {
                let prefix = self.pending[..start].to_owned();
                self.note_line(&prefix);
                visible.push_str(&prefix);
            }
            self.pending.drain(..start);
            let lowered = self.pending.to_ascii_lowercase();
            if let Some(closing) = self.closing {
                if lowered.starts_with(closing) {
                    self.pending.drain(..closing.len());
                    self.closing = None;
                } else if !finished && closing.starts_with(&lowered) {
                    return visible;
                } else {
                    self.pending.drain(..1);
                }
            } else if let Some((open, close)) = THINK_TAGS
                .iter()
                .find(|(open, _)| lowered.starts_with(open))
            {
                // An opening tag after text on its line is prose unless its block closes.
                if self.line_has_text && !lowered[open.len()..].contains(close) {
                    if !finished {
                        return visible;
                    }
                    visible.push_str(&self.pending[..open.len()]);
                    self.pending.drain(..open.len());
                    continue;
                }
                self.pending.drain(..open.len());
                self.closing = Some(close);
            } else if let Some((_, close)) = THINK_TAGS
                .iter()
                .find(|(_, close)| lowered.starts_with(close))
            {
                self.pending.drain(..close.len());
            } else if !finished
                && THINK_TAGS
                    .iter()
                    .any(|(open, close)| open.starts_with(&lowered) || close.starts_with(&lowered))
            {
                return visible;
            } else {
                visible.push('<');
                self.line_has_text = true;
                self.pending.drain(..1);
            }
        }
        if self.closing.is_none() {
            let tail = std::mem::take(&mut self.pending);
            self.note_line(&tail);
            visible.push_str(&tail);
        }
        self.pending.clear();
        visible
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, Order};

    fn read(chunks: &[Result<&str, Kind>]) -> (String, String) {
        let (mut order, mut text) = (Order::default(), String::new());
        for chunk in chunks {
            match chunk {
                Ok(content) => text.push_str(&order.content((*content).to_owned())),
                Err(kind) => order.note(*kind),
            }
        }
        (text, order.to_string())
    }

    #[test]
    fn order_inserts_paragraph_break_only_at_sentence_end_after_reasoning() {
        for (chunks, expected_text, expected_order) in [
            (
                vec![
                    Err(Kind::Reasoning),
                    Err(Kind::Reasoning),
                    Ok("자리를 "),
                    Ok("준비할게요."),
                    Err(Kind::Reasoning),
                    Ok("장소, 시간을 알려주세요."),
                ],
                "자리를 준비할게요.\n\n장소, 시간을 알려주세요.",
                "R2 C2 R1 C1",
            ),
            (
                vec![Ok("준비할게요.\n"), Err(Kind::Reasoning), Ok("장소")],
                "준비할게요.\n장소",
                "C1 R1 C1",
            ),
            (
                vec![
                    Ok("자리를 "),
                    Err(Kind::Reasoning),
                    Ok("준비할게요."),
                    Err(Kind::Reasoning),
                    Ok("\n\n장소"),
                ],
                "자리를 준비할게요.\n\n장소",
                "C1 R1 C1 R1 C1",
            ),
        ] {
            let (text, order) = read(&chunks);
            assert_eq!(text, expected_text);
            assert_eq!(order, expected_order);
        }
    }
}
