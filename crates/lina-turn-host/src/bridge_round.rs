use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::model::Message;
use crate::protocol::bridge::{
    Action, AssistantHead, Call, CallFields, CallTag, FinishReason, Id, Identity, MAX_CALLS,
    MAX_LINE_BYTES, MAX_ROUND_BYTES, Progress, ResultFrame, V1,
};
use crate::protocol::{Events, Update};

mod call_id;
pub(crate) use call_id::normalize;

const WAIT_LIMIT: Duration = Duration::from_secs(120);
pub(crate) const MAX_ACTIVE_ROUNDS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub(crate) enum BridgeError {
    #[error("invalid tool bridge round")]
    Invalid,
    #[error("tool bridge wait expired")]
    Timeout,
    #[error("tool bridge round stopped by parent")]
    Stopped,
}

type Reply = Result<Vec<ResultFrame>, BridgeError>;

struct Slot {
    call_id: Id,
    name: Id,
    settled: bool,
    progress_seq: usize,
}

pub(crate) struct Round {
    pub(crate) sid: Id,
    pub(crate) turn_id: Id,
    pub(crate) number: NonZeroUsize,
    slots: Vec<Slot>,
    bytes: usize,
    results: Vec<ResultFrame>,
    reply: oneshot::Sender<Reply>,
}

impl Round {
    pub(crate) fn waiting(&self) -> bool {
        !self.reply.is_closed()
    }

    pub(crate) fn result(&mut self, frame: ResultFrame, bytes: usize) -> Result<bool, BridgeError> {
        let next_bytes = self.bytes.checked_add(bytes).ok_or(BridgeError::Invalid)?;
        let last = self.results.len() + 1 == self.slots.len();
        if next_bytes > MAX_ROUND_BYTES || last != frame.round_action.is_some() {
            return Err(BridgeError::Invalid);
        }
        let slot = self.slot(&frame.id)?;
        if slot.settled {
            return Err(BridgeError::Invalid);
        }
        slot.settled = true;
        self.bytes = next_bytes;
        self.results.push(frame);
        Ok(last)
    }

    fn slot(&mut self, id: &Identity) -> Result<&mut Slot, BridgeError> {
        self.slots
            .get_mut(id.index)
            .filter(|s| s.call_id.0 == id.call_id.0 && s.name.0 == id.name.0)
            .ok_or(BridgeError::Invalid)
    }

    pub(crate) fn progress(&mut self, frame: Progress) -> Result<bool, BridgeError> {
        let slot = self.slot(&frame.id)?;
        if !slot.settled && frame.seq.get() > slot.progress_seq {
            slot.progress_seq = frame.seq.get();
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn finish(self, valid: bool) {
        drop(self.reply.send(if valid {
            Ok(self.results)
        } else {
            Err(BridgeError::Invalid)
        }));
    }
}

fn contains_secret(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(text) => text.contains(secret),
        Value::Array(values) => values.iter().any(|v| contains_secret(v, secret)),
        Value::Object(fields) => fields
            .iter()
            .any(|(k, v)| k.contains(secret) || contains_secret(v, secret)),
        _ => false,
    }
}

pub(crate) enum RoundOutcome {
    Continue(Vec<Map<String, Value>>),
    Retry,
}

pub(crate) async fn exchange(
    events: &Events<'_>,
    number: NonZeroUsize,
    answer: &mut Message,
    assistant: &mut Map<String, Value>,
    secret: Option<&str>,
) -> Result<RoundOutcome, BridgeError> {
    exchange_with_limit(events, number, answer, assistant, secret, WAIT_LIMIT).await
}

async fn exchange_with_limit(
    events: &Events<'_>,
    number: NonZeroUsize,
    answer: &mut Message,
    assistant: &mut Map<String, Value>,
    secret: Option<&str>,
    limit: Duration,
) -> Result<RoundOutcome, BridgeError> {
    let count = NonZeroUsize::new(answer.tool_calls.len())
        .filter(|count| count.get() <= MAX_CALLS)
        .ok_or(BridgeError::Invalid)?;
    if let Some(details) = &mut answer.reasoning_details {
        details.retain(Value::is_object);
    }
    if let Some(secret) = secret
        && (events.sid.contains(secret)
            || events.turn_id.contains(secret)
            || answer
                .content
                .as_deref()
                .is_some_and(|s| s.contains(secret))
            || answer
                .reasoning_content
                .as_deref()
                .is_some_and(|s| s.contains(secret))
            || answer.reasoning_details.as_ref().is_some_and(|details| {
                details.iter().any(|detail| contains_secret(detail, secret))
            })
            || answer.tool_calls.iter().any(|c| {
                c.id.contains(secret)
                    || c.function.name.contains(secret)
                    || c.function.arguments.contains(secret)
            }))
    {
        return Err(BridgeError::Invalid);
    }
    let mut head = Some(AssistantHead {
        content: answer.content.clone(),
        reasoning_content: answer.reasoning_content.clone(),
        reasoning_details: answer.reasoning_details.clone(),
        finish_reason: match answer.finish_reason.as_deref() {
            Some("tool_calls") => FinishReason::ToolCalls,
            Some("stop") => FinishReason::Stop,
            Some("length") => FinishReason::Length,
            _ => return Err(BridgeError::Invalid),
        },
    });
    let id = |s: &str| Id::try_from(s.to_owned()).map_err(|_| BridgeError::Invalid);
    let sid = id(events.sid)?;
    let turn_id = id(events.turn_id)?;
    let mut frames = Vec::with_capacity(count.get());
    let mut slots = Vec::with_capacity(count.get());
    let mut bytes = 0;
    for (index, call) in answer.tool_calls.iter().enumerate() {
        let identity = Identity {
            v: V1,
            sid: sid.clone(),
            turn_id: turn_id.clone(),
            round_no: number,
            index,
            call_id: id(&call.id)?,
            name: id(&call.function.name)?,
        };
        slots.push(Slot {
            call_id: identity.call_id.clone(),
            name: identity.name.clone(),
            settled: false,
            progress_seq: 0,
        });
        let call = Call::try_from(CallFields {
            kind: CallTag::Call,
            id: identity,
            count,
            arguments: call.function.arguments.clone(),
            assistant: head.take(),
        })
        .map_err(|_| BridgeError::Invalid)?;
        let mut frame = serde_json::to_vec(&call).map_err(|_| BridgeError::Invalid)?;
        bytes += frame.len();
        if frame.len() > MAX_LINE_BYTES || bytes > MAX_ROUND_BYTES {
            return Err(BridgeError::Invalid);
        }
        frame.push(b'\n');
        frames.push(frame);
    }
    let (reply, receive) = oneshot::channel();
    let round = Round {
        sid,
        turn_id,
        number,
        slots,
        bytes: 0,
        results: Vec::with_capacity(count.get()),
        reply,
    };
    let results = tokio::time::timeout(limit, async {
        events
            .updates
            .send(Update::Bridge { round, frames })
            .await
            .map_err(|_| BridgeError::Invalid)?;
        receive.await.map_err(|_| BridgeError::Invalid)?
    })
    .await
    .map_err(|_| BridgeError::Timeout)??;
    reconcile(answer, assistant, results)
}

fn reconcile(
    answer: &mut Message,
    assistant: &mut Map<String, Value>,
    mut results: Vec<ResultFrame>,
) -> Result<RoundOutcome, BridgeError> {
    let last = results.last_mut().ok_or(BridgeError::Invalid)?;
    let staged = last.staged_calls.take();
    let staged_content = last.staged_content.take();
    let staged_reasoning = last.staged_reasoning.take();
    match last.round_action {
        Some(Action::Stop) => return Err(BridgeError::Stopped),
        Some(Action::Retry) => return Ok(RoundOutcome::Retry),
        Some(Action::Continue) => {}
        None => return Err(BridgeError::Invalid),
    }
    if let Some(content) = staged_content {
        assistant.insert("content".into(), Value::String(content));
    }
    if let Some(text) = staged_reasoning {
        for (key, value) in [
            ("reasoning", text.reasoning),
            ("reasoning_content", text.reasoning_content),
        ] {
            if let Some(value) = value {
                assistant.insert(key.into(), Value::String(value));
            } else {
                assistant.shift_remove(key);
            }
        }
    }
    if let Some(calls) = staged {
        if calls.is_empty() || calls.len() > answer.tool_calls.len() {
            return Err(BridgeError::Invalid);
        }
        let mut original = answer.tool_calls.drain(..).enumerate();
        let mut kept_calls = Vec::with_capacity(calls.len());
        let mut kept_names = HashMap::with_capacity(calls.len());
        for staged in calls {
            let (index, mut call) = original
                .find(|(_, call)| call.id == staged.call_id.0)
                .ok_or(BridgeError::Invalid)?;
            call.function.name = staged.name.0.clone();
            call.function.arguments = staged.arguments;
            kept_names.insert(index, staged.name.0);
            kept_calls.push(call);
        }
        if results.iter().any(|r| {
            r.resolved_name
                .as_ref()
                .is_some_and(|n| kept_names.get(&r.id.index).is_some_and(|name| n.0 != *name))
        }) {
            return Err(BridgeError::Invalid);
        }
        answer.tool_calls = kept_calls;
        let rows = results
            .into_iter()
            .filter_map(|r| {
                let name = kept_names.get(&r.id.index)?;
                Some(Map::from_iter([
                    ("role".into(), json!("tool")),
                    ("tool_call_id".into(), json!(r.id.call_id)),
                    ("tool_name".into(), json!(name)),
                    ("content".into(), Value::String(r.content)),
                ]))
            })
            .collect();
        return Ok(RoundOutcome::Continue(rows));
    }
    for result in &mut results {
        if let Some(name) = result.resolved_name.take() {
            answer.tool_calls[result.id.index].function.name = name.0;
        }
    }
    Ok(RoundOutcome::Continue(
        results
            .into_iter()
            .map(|r| {
                Map::from_iter([
                    ("role".into(), json!("tool")),
                    ("tool_call_id".into(), json!(r.id.call_id)),
                    (
                        "tool_name".into(),
                        json!(answer.tool_calls[r.id.index].function.name),
                    ),
                    ("content".into(), Value::String(r.content)),
                ])
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Function, ToolCall};
    use tokio::sync::mpsc;

    fn make_call(index: usize, arguments: String) -> ToolCall {
        ToolCall {
            id: format!("call_{index}"),
            function: Function {
                name: "read_file".into(),
                arguments,
            },
            ..ToolCall::default()
        }
    }

    fn make_result(index: usize, content_len: usize, action: Option<Action>) -> ResultFrame {
        serde_json::from_value(json!({
            "type": "tool.result",
            "v": 1,
            "sid": "demo",
            "turn_id": "turn",
            "round_no": 1,
            "index": index,
            "call_id": format!("call_{index}"),
            "name": "read_file",
            "content": "x".repeat(content_len),
            "error": null,
            "truncated": false,
            "round_action": action,
        }))
        .unwrap()
    }

    #[test]
    fn round_result_validates_before_settling_and_enforces_exact_round_byte_limit() {
        let (reply, _rx) = oneshot::channel();
        let id = |s: &str| Id::try_from(s.to_owned()).unwrap();
        let mut round = Round {
            sid: id("demo"),
            turn_id: id("turn"),
            number: NonZeroUsize::new(1).unwrap(),
            slots: (0..2)
                .map(|index| Slot {
                    call_id: id(&format!("call_{index}")),
                    name: id("read_file"),
                    settled: false,
                    progress_seq: 0,
                })
                .collect(),
            bytes: 0,
            results: Vec::new(),
            reply,
        };
        let premature = make_result(0, 10, Some(Action::Continue));
        assert!(matches!(round.result(premature, 100), Err(BridgeError::Invalid)));
        assert!(!round.slots[0].settled);
        assert_eq!(round.bytes, 0);

        let first = make_result(0, 10, None);
        assert!(!round.result(first, MAX_ROUND_BYTES - 10).unwrap());
        assert!(round.slots[0].settled);

        let over = make_result(1, 10, Some(Action::Continue));
        assert!(matches!(round.result(over, 11), Err(BridgeError::Invalid)));
        assert!(!round.slots[1].settled);
        assert_eq!(round.bytes, MAX_ROUND_BYTES - 10);

        let exact = make_result(1, 10, Some(Action::Continue));
        assert!(round.result(exact, 10).unwrap());
        assert_eq!(round.bytes, MAX_ROUND_BYTES);
    }

    #[tokio::test]
    async fn exchange_timeout_maps_to_bridge_timeout() {
        assert_eq!(WAIT_LIMIT, Duration::from_secs(120));
        let (tx, mut rx) = mpsc::channel(1);
        let events = Events::new("demo", "turn", &tx);
        let mut answer = Message {
            finish_reason: Some("tool_calls".into()),
            tool_calls: vec![make_call(0, "{}".into())],
            ..Message::default()
        };
        let mut assistant = Map::new();
        let hold = tokio::spawn(async move {
            let _received = rx.recv().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        let outcome = exchange_with_limit(
            &events,
            NonZeroUsize::new(1).unwrap(),
            &mut answer,
            &mut assistant,
            None,
            Duration::from_millis(20),
        )
        .await;
        assert!(matches!(outcome, Err(BridgeError::Timeout)));
        hold.await.unwrap();
    }

    #[tokio::test]
    async fn exchange_enforces_exact_call_and_byte_limits() {
        for (count, expect_ok) in [(MAX_CALLS, true), (MAX_CALLS + 1, false)] {
            let (tx, mut rx) = mpsc::channel(1);
            let mut answer = Message {
                finish_reason: Some("tool_calls".into()),
                tool_calls: (0..count).map(|i| make_call(i, "{}".into())).collect(),
                ..Message::default()
            };
            let mut assistant = Map::new();
            let responder = tokio::spawn(async move {
                if let Some(Update::Bridge { mut round, .. }) = rx.recv().await {
                    for i in 0..count {
                        let action = (i + 1 == count).then_some(Action::Stop);
                        round.result(make_result(i, 1, action), 10).unwrap();
                    }
                    round.finish(true);
                }
            });
            let result = {
                let events = Events::new("demo", "turn", &tx);
                exchange_with_limit(
                    &events,
                    NonZeroUsize::new(1).unwrap(),
                    &mut answer,
                    &mut assistant,
                    None,
                    Duration::from_secs(2),
                )
                .await
            };
            drop(tx);
            if expect_ok {
                assert!(matches!(result, Err(BridgeError::Stopped)));
            } else {
                assert!(matches!(result, Err(BridgeError::Invalid)));
            }
            responder.await.unwrap();
        }

        let probe_call = |index: usize, count: usize, extra_len: usize| {
            let call = Call::try_from(CallFields {
                kind: CallTag::Call,
                id: Identity {
                    v: V1,
                    sid: Id::try_from("demo".into()).unwrap(),
                    turn_id: Id::try_from("turn".into()).unwrap(),
                    round_no: NonZeroUsize::new(1).unwrap(),
                    index,
                    call_id: Id::try_from(format!("call_{index}")).unwrap(),
                    name: Id::try_from("read_file".into()).unwrap(),
                },
                count: NonZeroUsize::new(count).unwrap(),
                arguments: "x".repeat(extra_len),
                assistant: (index == 0).then_some(AssistantHead {
                    content: None,
                    reasoning_content: None,
                    reasoning_details: None,
                    finish_reason: FinishReason::ToolCalls,
                }),
            })
            .unwrap();
            serde_json::to_vec(&call).unwrap().len()
        };
        let base_len = probe_call(0, 1, 0);
        let exact_line = MAX_LINE_BYTES - base_len;
        assert_eq!(probe_call(0, 1, exact_line), MAX_LINE_BYTES);
        for (arg_len, expect_ok) in [(exact_line, true), (exact_line + 1, false)] {
            let (tx, mut rx) = mpsc::channel(1);
            let mut answer = Message {
                finish_reason: Some("tool_calls".into()),
                tool_calls: vec![make_call(0, "x".repeat(arg_len))],
                ..Message::default()
            };
            let mut assistant = Map::new();
            let responder = tokio::spawn(async move {
                if let Some(Update::Bridge { mut round, .. }) = rx.recv().await {
                    round
                        .result(make_result(0, 1, Some(Action::Stop)), 10)
                        .unwrap();
                    round.finish(true);
                }
            });
            let result = {
                let events = Events::new("demo", "turn", &tx);
                exchange_with_limit(
                    &events,
                    NonZeroUsize::new(1).unwrap(),
                    &mut answer,
                    &mut assistant,
                    None,
                    Duration::from_secs(2),
                )
                .await
            };
            drop(tx);
            if expect_ok {
                assert!(matches!(result, Err(BridgeError::Stopped)));
            } else {
                assert!(matches!(result, Err(BridgeError::Invalid)));
            }
            responder.await.unwrap();
        }

        let count = 5;
        let base_sum: usize = (0..count).map(|i| probe_call(i, count, 0)).sum();
        let (per_call, remainder) = (
            (MAX_ROUND_BYTES - base_sum) / count,
            (MAX_ROUND_BYTES - base_sum) % count,
        );
        for (extra, expect_ok) in [(0, true), (1, false)] {
            let (tx, mut rx) = mpsc::channel(1);
            let mut answer = Message {
                finish_reason: Some("tool_calls".into()),
                tool_calls: (0..count)
                    .map(|i| {
                        let pad = per_call + if i + 1 == count { remainder + extra } else { 0 };
                        make_call(i, "x".repeat(pad))
                    })
                    .collect(),
                ..Message::default()
            };
            let mut assistant = Map::new();
            let responder = tokio::spawn(async move {
                if let Some(Update::Bridge { mut round, .. }) = rx.recv().await {
                    for i in 0..count {
                        let action = (i + 1 == count).then_some(Action::Stop);
                        round.result(make_result(i, 1, action), 10).unwrap();
                    }
                    round.finish(true);
                }
            });
            let result = {
                let events = Events::new("demo", "turn", &tx);
                exchange_with_limit(
                    &events,
                    NonZeroUsize::new(1).unwrap(),
                    &mut answer,
                    &mut assistant,
                    None,
                    Duration::from_secs(2),
                )
                .await
            };
            drop(tx);
            if expect_ok {
                assert!(matches!(result, Err(BridgeError::Stopped)));
            } else {
                assert!(matches!(result, Err(BridgeError::Invalid)));
            }
            responder.await.unwrap();
        }
    }
}
