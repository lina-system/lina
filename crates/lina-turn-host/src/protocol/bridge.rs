use std::num::NonZeroUsize;

use serde::{Deserialize, Serialize};

pub(crate) const CAPABILITY: &str = "tool_bridge.v1";
pub(crate) const MAX_LINE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_ROUND_BYTES: usize = 4 * MAX_LINE_BYTES;
pub(crate) const MAX_CALLS: usize = 32;

#[derive(Deserialize)]
pub(crate) enum Capability {
    #[serde(rename = "tool_bridge.v1")]
    V1,
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().count() <= 256
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "String")]
pub(crate) struct Id(pub(crate) String);

impl TryFrom<String> for Id {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        valid_id(&value).then_some(Self(value)).ok_or("invalid id")
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "u8", into = "u8")]
pub(crate) struct V1;

impl TryFrom<u8> for V1 {
    type Error = &'static str;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        (value == 1).then_some(Self).ok_or("invalid version")
    }
}

impl From<V1> for u8 {
    fn from(_: V1) -> Self {
        1
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Identity {
    pub(crate) v: V1,
    pub(crate) sid: Id,
    pub(crate) turn_id: Id,
    pub(crate) round_no: NonZeroUsize,
    pub(crate) index: usize,
    pub(crate) call_id: Id,
    pub(crate) name: Id,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FinishReason {
    ToolCalls,
    Stop,
    Length,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssistantHead {
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) content: Option<String>,
    pub(crate) finish_reason: FinishReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_details: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum CallTag {
    #[serde(rename = "tool.call")]
    Call,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CallFields {
    #[serde(rename = "type")]
    pub(crate) kind: CallTag,
    #[serde(flatten)]
    pub(crate) id: Identity,
    pub(crate) count: NonZeroUsize,
    pub(crate) arguments: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) assistant: Option<AssistantHead>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(try_from = "CallFields")]
pub(crate) struct Call(CallFields);

impl TryFrom<CallFields> for Call {
    type Error = &'static str;

    fn try_from(fields: CallFields) -> Result<Self, Self::Error> {
        if fields.count.get() > MAX_CALLS
            || fields.id.index >= fields.count.get()
            || (fields.id.index == 0) != fields.assistant.is_some()
        {
            return Err("invalid call slot");
        }
        Ok(Self(fields))
    }
}
#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ProblemCode {
    ToolError,
    InvalidArguments,
    Unavailable,
    Denied,
    Interrupted,
    Timeout,
    OutcomeUnknown,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Effect {
    None,
    Known,
    Unknown,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Problem {
    code: ProblemCode,
    effect: Effect,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StagedCall {
    pub(crate) call_id: Id,
    pub(crate) name: Id,
    pub(crate) arguments: String,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Continue,
    Retry,
    Stop,
    Truncated,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
enum ResultTag {
    #[serde(rename = "tool.result")]
    Result,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StagedReasoning {
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) reasoning: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) reasoning_content: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResultFrame {
    #[serde(rename = "type")]
    kind: ResultTag,
    #[serde(flatten)]
    pub(crate) id: Identity,
    pub(crate) content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resolved_name: Option<Id>,
    #[serde(deserialize_with = "Option::deserialize")]
    error: Option<Problem>,
    truncated: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) round_action: Option<Action>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) staged_calls: Option<Vec<StagedCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) staged_reasoning: Option<StagedReasoning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) staged_content: Option<String>,
}

impl ResultFrame {
    pub(crate) fn decode(line: &[u8]) -> Option<Self> {
        let frame: Self = serde_json::from_slice(line).ok()?;
        ((frame.staged_calls.is_none()
            && frame.staged_reasoning.is_none()
            && frame.staged_content.is_none())
            || matches!(frame.round_action, Some(Action::Continue | Action::Stop)))
        .then_some(frame)
    }
}

#[derive(Debug, Deserialize, Serialize)]
enum ProgressTag {
    #[serde(rename = "tool.progress")]
    Progress,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    #[serde(rename = "type")]
    kind: ProgressTag,
    #[serde(flatten)]
    pub(crate) id: Identity,
    pub(crate) seq: NonZeroUsize,
    progress: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

impl Progress {
    pub(crate) fn decode(line: &[u8]) -> Option<Self> {
        let frame: Self = serde_json::from_slice(line).ok()?;
        (frame.percent.is_none_or(|n| n <= 100)
            && frame.progress.is_finite()
            && frame.total.is_none_or(f64::is_finite))
        .then_some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const FIXTURE: &str = include_str!("../../tests/fixtures/tool_bridge.jsonl");

    #[test]
    fn shared_frames_survive_a_typed_round_trip() {
        for line in FIXTURE.lines() {
            let original: Value = serde_json::from_str(line).unwrap();
            let encoded = match original["type"].as_str().unwrap() {
                "tool.call" => serde_json::to_value(serde_json::from_str::<Call>(line).unwrap()),
                "tool.result" => {
                    serde_json::to_value(ResultFrame::decode(line.as_bytes()).unwrap())
                }
                "tool.progress" => serde_json::to_value(Progress::decode(line.as_bytes()).unwrap()),
                other => panic!("unexpected fixture kind {other}"),
            };
            assert_eq!(encoded.unwrap(), original);
        }
    }

    #[test]
    fn rejects_invalid_slots_and_missing_or_unrecognized_result_fields() {
        let mut frames = FIXTURE
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let first = frames.next().unwrap();
        for (key, value) in [
            ("index", json!(2)),
            ("count", json!(0)),
            ("assistant", Value::Null),
            ("index", json!(1)),
            ("v", json!(true)),
            ("cwd", json!(".")),
        ] {
            let mut invalid = first.clone();
            invalid[key] = value;
            assert!(serde_json::from_value::<Call>(invalid).is_err(), "{key}");
        }
        let result = frames.find(|frame| frame["type"] == "tool.result").unwrap();
        for key in ["error", "round_action", "truncated"] {
            let mut invalid = result.clone();
            invalid.as_object_mut().unwrap().remove(key);
            assert!(
                serde_json::from_value::<ResultFrame>(invalid).is_err(),
                "{key}"
            );
        }
        let mut invalid = result.clone();
        invalid["staged_calls"] = json!([]);
        assert!(ResultFrame::decode(&serde_json::to_vec(&invalid).unwrap()).is_none());
        let mut retry = result.clone();
        retry["round_action"] = json!("retry");
        retry["staged_content"] = json!("");
        assert!(ResultFrame::decode(&serde_json::to_vec(&retry).unwrap()).is_none());
        invalid.as_object_mut().unwrap().remove("staged_calls");
        invalid["host_ns"] = json!(0);
        assert!(serde_json::from_value::<ResultFrame>(invalid).is_err());
    }
}
