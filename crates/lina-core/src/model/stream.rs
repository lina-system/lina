use std::collections::BTreeMap;

use eventsource_stream::{EventStreamError, Eventsource as _};
use futures_util::StreamExt as _;
use reqwest::Response;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc::Sender;

use super::magpie::{MAX_ERROR_BYTES, error_message, failure, transport};
use super::{Call, Completion, ModelError};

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
/// Tool call fragments are not text: they are gathered into the completion's calls.
/// Whether any text was sent decides if a failure may be retried; a reply of tool calls alone is an answer.
pub(super) async fn read(
    response: Response,
    channel: &Sender<String>,
    key: &str,
) -> Result<Completion, ModelError> {
    let mut sent = String::new();
    match events(response, channel, key, &mut sent).await {
        Ok((usage, calls)) if !sent.is_empty() || !calls.is_empty() => Ok(Completion {
            text: sent,
            usage,
            calls,
        }),
        Ok(_) => Err(ModelError::Retry {
            after: None,
            message: "the model answered with no text".into(),
        }),
        Err(message) if sent.is_empty() => Err(ModelError::Retry {
            after: None,
            message,
        }),
        Err(message) => Err(ModelError::Final { message }),
    }
}

async fn events(
    response: Response,
    channel: &Sender<String>,
    key: &str,
    sent: &mut String,
) -> Result<(Option<Value>, Vec<Call>), String> {
    let mut events = response.bytes_stream().eventsource();
    let mut redactor = Redactor::default();
    let mut scrubber = VisibleText::default();
    let mut usage = None;
    // Keyed by the provider's index, which is untrusted: a map, not a Vec sized by it.
    let mut calls: BTreeMap<usize, Call> = BTreeMap::new();
    let mut finished = false;
    while let Some(event) = events.next().await {
        let event = event.map_err(|error| match error {
            EventStreamError::Transport(error) => transport(&error, key),
            _ => "invalid model response".to_owned(),
        })?;
        if event.data.trim() == "[DONE]" {
            finished = true;
            break;
        }
        let chunk: Chunk =
            serde_json::from_str(&event.data).map_err(|_| "invalid model response")?;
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
        for fragment in delta.tool_calls.into_iter().flatten() {
            let call = calls.entry(fragment.index).or_insert_with(|| Call {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
            });
            if let Some(id) = fragment.id {
                call.id = id;
            }
            let Some(function) = fragment.function else {
                continue;
            };
            if let Some(name) = function.name {
                call.name = name;
            }
            if let Some(arguments) = function.arguments {
                call.arguments.push_str(&arguments);
            }
        }
        if let Some(content) = delta.content {
            let visible = scrubber.push(&redactor.push(&content, key));
            emit(channel, sent, visible).await?;
        }
    }
    if !finished {
        return Err("model stream ended before completion".into());
    }
    let mut visible = scrubber.push(&redactor.pending);
    visible.push_str(&scrubber.finish());
    emit(channel, sent, visible).await?;
    Ok((usage, calls.into_values().collect()))
}

async fn emit(channel: &Sender<String>, sent: &mut String, text: String) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    sent.push_str(&text);
    channel
        .send(text)
        .await
        .map_err(|_| "the turn stopped reading the reply".into())
}

fn stream_error(data: &str, key: &str) -> String {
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
    failure(&context, error_message(&body), key)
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
