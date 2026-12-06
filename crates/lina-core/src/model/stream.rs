use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Instant;

use eventsource_stream::{EventStreamError, Eventsource as _};
use futures_util::StreamExt as _;
use reqwest::Response;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use tokio::sync::mpsc::Sender;

use super::magpie::{MAX_ERROR_BYTES, error_message, failure, transport};
use super::report_card::Scan;
use super::{Call, Completion, ModelError, Out};
use crate::failure::{Cause, Failure};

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
    tool_calls: Option<Vec<CallDelta>>,
    /// Whether the chunk held reasoning, under either name gateways give it; its text is never kept.
    #[serde(default, deserialize_with = "holds_text")]
    reasoning_content: bool,
    #[serde(default, deserialize_with = "holds_text")]
    reasoning: bool,
}

/// Whether a field holds anything but null or an empty string, read without keeping it.
fn holds_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    struct Holds;
    impl<'de> Visitor<'de> for Holds {
        type Value = bool;
        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("any value")
        }
        fn visit_str<E>(self, text: &str) -> Result<bool, E> {
            Ok(!text.is_empty())
        }
        fn visit_unit<E>(self) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_none<E>(self) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
            Ok(true)
        }
        fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
            Ok(true)
        }
        fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
            Ok(true)
        }
        fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
            Ok(true)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
            let mut any = false;
            while seq.next_element::<IgnoredAny>()?.is_some() {
                any = true;
            }
            Ok(any)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            let mut any = false;
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                any = true;
            }
            Ok(any)
        }
    }
    deserializer.deserialize_any(Holds)
}

/// A fragment of a streamed tool call; `index` names the call it continues.
#[derive(Deserialize)]
struct CallDelta {
    index: usize,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

/// Reads magpie's server-sent events, sending the visible, redacted text on `channel` as it comes.
/// Tool call fragments are not text: they are gathered into the completion's calls. A `report` call also sends its
/// title and line so far, and those frames are not part of the reply's text.
/// A failure may be retried only when nothing reached the client. A report card already did, so that failure is
/// final: a retry would leave the card with nothing to clear it. A reply of tool calls alone is an answer.
/// The order of what the chunks held is logged under `label` once the stream ends, as [`Order`] shows it. `first` is
/// when the first of text or a tool call came, whether the stream ends well or not.
pub(super) async fn read(
    response: Response,
    channel: &Sender<Out>,
    key: &str,
    label: &str,
    first: &mut Option<Instant>,
) -> Result<Completion, ModelError> {
    let mut sent = String::new();
    let mut card = false;
    let mut order = Order::default();
    let result = events(response, channel, key, &mut order, &mut sent, &mut card).await;
    *first = order.first;
    if !order.runs.is_empty() {
        eprintln!("lina-core: stream {label}: {order}");
    }
    match result {
        Ok((usage, calls)) if !sent.is_empty() || !calls.is_empty() => Ok(Completion {
            text: sent,
            usage,
            calls,
        }),
        Ok(_) => Err(ModelError::Retry {
            after: None,
            cause: Cause::EndedEarly,
            message: "the model answered with no text".into(),
        }),
        Err(Failure { cause, text }) if sent.is_empty() && !card => Err(ModelError::Retry {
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
    channel: &Sender<Out>,
    key: &str,
    order: &mut Order,
    sent: &mut String,
    card: &mut bool,
) -> Result<(Option<Value>, Vec<Call>), Failure> {
    let mut events = response.bytes_stream().eventsource();
    let mut redactor = Redactor::default();
    let mut scrubber = VisibleText::default();
    let mut usage = None;
    // Keyed by the provider's index, which is untrusted: a map, not a Vec sized by it.
    let mut calls: BTreeMap<usize, Call> = BTreeMap::new();
    let mut scans: BTreeMap<usize, Scan> = BTreeMap::new();
    let mut shown: BTreeSet<usize> = BTreeSet::new();
    let mut finished = false;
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
            return Err(stream_error(&event.data, key));
        }
        if chunk.usage.is_some() {
            usage = chunk.usage;
        }
        let Some(choice) = chunk.choices.into_iter().next() else {
            continue;
        };
        finished |= choice.finish_reason.is_some();
        let Some(delta) = choice.delta else {
            continue;
        };
        if delta.reasoning_content || delta.reasoning {
            order.note(Kind::Reasoning);
        }
        if delta
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty())
        {
            order.note(Kind::Call);
        }
        for fragment in delta.tool_calls.into_iter().flatten() {
            let index = fragment.index;
            {
                let call = calls.entry(index).or_insert_with(|| Call {
                    id: String::new(),
                    name: String::new(),
                    arguments: String::new(),
                });
                if let Some(id) = fragment.id {
                    call.id = id;
                }
                if let Some(function) = fragment.function {
                    if let Some(name) = function.name {
                        call.name = name;
                    }
                    if let Some(arguments) = function.arguments {
                        call.arguments.push_str(&arguments);
                    }
                }
            }
            if let Some(out) = note_report(&calls, &mut scans, &mut shown, index) {
                *card = true;
                channel
                    .send(out)
                    .await
                    .map_err(|_| ended_early("the turn stopped reading the reply"))?;
            }
        }
        if let Some(content) = delta.content.filter(|content| !content.is_empty()) {
            let content = order.content(content);
            let visible = scrubber.push(&redactor.push(&content, key));
            emit(channel, sent, visible).await?;
        }
    }
    if !finished {
        return Err(ended_early("model stream ended before completion"));
    }
    let mut visible = scrubber.push(&redactor.pending);
    visible.push_str(&scrubber.finish());
    emit(channel, sent, visible).await?;
    Ok((usage, calls.into_values().collect()))
}

fn note_report(
    calls: &BTreeMap<usize, Call>,
    scans: &mut BTreeMap<usize, Scan>,
    shown: &mut BTreeSet<usize>,
    index: usize,
) -> Option<Out> {
    let call = calls.get(&index)?;
    if call.name != "report" || call.id.is_empty() {
        return None;
    }
    let scan = scans.entry(index).or_default();
    let grew = scan.push(&call.arguments);
    if !(shown.insert(index) || grew) {
        return None;
    }
    Some(Out::Report {
        call_id: call.id.clone(),
        title: scan.title().to_owned(),
        line: scan.line().to_owned(),
    })
}

async fn emit(channel: &Sender<Out>, sent: &mut String, text: String) -> Result<(), Failure> {
    if text.is_empty() {
        return Ok(());
    }
    sent.push_str(&text);
    channel
        .send(Out::Text(text))
        .await
        .map_err(|_| ended_early("the turn stopped reading the reply"))
}

fn ended_early(text: impl Into<String>) -> Failure {
    Failure {
        cause: Cause::EndedEarly,
        text: text.into(),
    }
}

fn stream_error(data: &str, key: &str) -> Failure {
    // Inspect the bounded error envelope only on the failure path. Normal token frames
    // deserialize directly into Chunk without allocating a JSON object tree.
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
    let context = match status {
        Some(status) => format!("magpie stream failed with HTTP {status}"),
        None => "magpie stream failed".to_owned(),
    };
    let cause = match status {
        Some(429) => Cause::Limit { resets: None },
        // A timeout is no refusal.
        Some(408) => Cause::EndedEarly,
        Some(400..=499) => Cause::Refused,
        _ => Cause::EndedEarly,
    };
    Failure {
        cause,
        text: failure(&context, error_message(&body), key),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Reasoning,
    Call,
    Content,
}

/// The kinds a completion's chunks held, in order, as runs of chunks: `R31 C12 R9 C40` is 31 chunks of reasoning, 12
/// of text, and so on. A run of text that resumes after reasoning or a tool call is another block of the model's: the
/// stream carries it straight after the last, with no line break between them.
#[derive(Default)]
struct Order {
    runs: Vec<(Kind, usize)>,
    /// When the first chunk of text or of a tool call came: reasoning is not a token the person or the turn reads.
    first: Option<Instant>,
    /// The last character of the text so far.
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

    /// A chunk's text, after a blank line where it starts a new block after a finished sentence.
    fn content(&mut self, text: String) -> String {
        let resumes = matches!(self.runs.last(), Some((Kind::Reasoning | Kind::Call, _)));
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
            let letter = match kind {
                Kind::Reasoning => 'R',
                Kind::Call => 'T',
                Kind::Content => 'C',
            };
            let space = if at == 0 { "" } else { " " };
            write!(formatter, "{space}{letter}{count}")?;
        }
        Ok(())
    }
}

/// A sentence's end, or a closing quote or bracket.
fn ends_sentence(last: char) -> bool {
    matches!(
        last,
        '.' | '!'
            | '?'
            | ':'
            | '。'
            | '！'
            | '？'
            | '：'
            | '"'
            | '\''
            | '”'
            | '’'
            | ')'
            | ']'
            | '}'
            | '）'
            | '」'
            | '』'
            | '》'
            | '〉'
    )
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

    fn drain(&mut self, finished: bool) -> String {
        let mut visible = String::new();
        while let Some(start) = self.pending.find('<') {
            if self.closing.is_none() {
                let prefix = &self.pending[..start];
                if let Some((_, last_line)) = prefix.rsplit_once('\n') {
                    self.line_has_text = !last_line.trim().is_empty();
                } else {
                    self.line_has_text |= !prefix.trim().is_empty();
                }
                visible.push_str(prefix);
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
            if let Some((_, last_line)) = self.pending.rsplit_once('\n') {
                self.line_has_text = !last_line.trim().is_empty();
            } else {
                self.line_has_text |= !self.pending.trim().is_empty();
            }
            visible.push_str(&self.pending);
        }
        self.pending.clear();
        visible
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, Order};

    /// The text a completion's chunks give, each a kind or a piece of text, and its logged order.
    fn read(chunks: &[Result<&str, Kind>]) -> (String, String) {
        let mut order = Order::default();
        let mut text = String::new();
        for chunk in chunks {
            match chunk {
                Ok(content) => text.push_str(&order.content((*content).to_owned())),
                Err(kind) => order.note(*kind),
            }
        }
        (text, order.to_string())
    }

    #[test]
    fn text_that_resumes_after_reasoning_at_a_sentence_end_is_a_new_paragraph() {
        let chunks = [
            Err(Kind::Reasoning),
            Err(Kind::Reasoning),
            Ok("자리를 "),
            Ok("준비할게요."),
            Err(Kind::Reasoning),
            Ok("장소, 시간을 알려주세요."),
        ];
        assert_eq!(
            read(&chunks),
            (
                "자리를 준비할게요.\n\n장소, 시간을 알려주세요.".to_owned(),
                "R2 C2 R1 C1".to_owned()
            )
        );
    }

    #[test]
    fn text_that_already_ends_with_a_line_break_is_left_as_it_is() {
        let chunks = [Ok("준비할게요.\n"), Err(Kind::Reasoning), Ok("장소")];
        assert_eq!(read(&chunks).0, "준비할게요.\n장소");
    }

    #[test]
    fn reasoning_inside_a_sentence_adds_no_break() {
        let chunks = [
            Ok("자리를 "),
            Err(Kind::Reasoning),
            Ok("준비할게요."),
            Err(Kind::Reasoning),
            Ok("\n\n장소"),
        ];
        assert_eq!(read(&chunks).0, "자리를 준비할게요.\n\n장소");
    }

    #[test]
    fn text_that_resumes_after_a_tool_call_fragment_at_a_sentence_end_is_a_new_paragraph() {
        let chunks = [Ok("찾아볼게요."), Err(Kind::Call), Ok("네 명입니다.")];
        assert_eq!(
            read(&chunks),
            (
                "찾아볼게요.\n\n네 명입니다.".to_owned(),
                "C1 T1 C1".to_owned()
            )
        );
    }
}
