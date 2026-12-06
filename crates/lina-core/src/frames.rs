//! The frames of `AgentTalkEvent` in docs/api/talk-client.yaml, and the envelope of a turn's frames.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::response::sse::Event;
use serde_json::{Value, json};

use crate::ask::Approval;
use crate::failure::Failure;
use crate::point::Pointer;

/// What a tool is, the `ToolStep` set of docs/api/talk-client.yaml. A client draws a step it does not know as `other`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    #[allow(
        dead_code,
        reason = "the talk contract names this step; no core tool is it"
    )]
    SearchingTheWeb,
    #[allow(
        dead_code,
        reason = "the talk contract names this step; no core tool is it"
    )]
    ReadingAPage,
    RunningACommand,
    ReadingAFile,
    WritingAFile,
    TodoList,
    Goal,
    Memory,
    Report,
    AskingThePerson,
    Other,
}

impl Step {
    #[allow(
        dead_code,
        reason = "the step test compares this with the talk contract"
    )]
    pub const ALL: [Step; 11] = [
        Self::SearchingTheWeb,
        Self::ReadingAPage,
        Self::RunningACommand,
        Self::ReadingAFile,
        Self::WritingAFile,
        Self::TodoList,
        Self::Goal,
        Self::Memory,
        Self::Report,
        Self::AskingThePerson,
        Self::Other,
    ];

    /// The token on the frame. The set is closed, so this is never a sentence from the call.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SearchingTheWeb => "searching_the_web",
            Self::ReadingAPage => "reading_a_page",
            Self::RunningACommand => "running_a_command",
            Self::ReadingAFile => "reading_a_file",
            Self::WritingAFile => "writing_a_file",
            Self::TodoList => "todo_list",
            Self::Goal => "goal",
            Self::Memory => "memory",
            Self::Report => "report",
            Self::AskingThePerson => "asking_the_person",
            Self::Other => "other",
        }
    }
}

/// The call a tool frame names: the fields of the Python gateway's tool frames, plus the tool's step.
#[derive(Clone)]
pub struct ToolCall {
    pub call_id: String,
    pub tool_name: String,
    pub preview: String,
    pub step: Step,
}

/// What became of a message sent while a turn of its conversation ran.
pub enum Delivery {
    /// The running turn takes it at its next step.
    Steered,
    /// It waits for the turns before it, as the person asked.
    Queued,
    /// It is the answer to the question the turn put to the person.
    Answered,
}

pub enum Frame {
    TalkStarted {
        agent: String,
        session_id: String,
        /// None for an answer, which is the call's result and no message.
        message_id: Option<String>,
        /// None for a turn that starts at once.
        delivery: Option<Delivery>,
    },
    RunStarted {
        content: String,
    },
    MessageStarted {
        id: String,
        /// Only on a message the core writes that points at an item or a report.
        pointer: Option<Pointer>,
        /// The `report` call this message stores, so the app can replace that call's `report.card`.
        call_id: Option<String>,
    },
    AssistantDelta {
        message_id: String,
        delta: String,
    },
    AssistantCompleted {
        message_id: String,
        content: String,
    },
    RunCompleted {
        message_id: String,
        usage: Option<Value>,
    },
    RunCancelled {
        message_id: String,
    },
    ToolStarted(ToolCall),
    /// A `report` call's title and line so far. Nothing is stored for it.
    ReportCard {
        call_id: String,
        title: String,
        line: String,
    },
    /// `failed` when the tool's result is a refusal or an error.
    ToolEnded {
        call: ToolCall,
        failed: bool,
    },
    ApprovalRequest(Approval),
    ClarifyRequest {
        request_id: String,
        question: String,
        choices: Vec<String>,
        recommend: Option<String>,
    },
    /// The client is told the cause alone, never the failure's text.
    Error(Failure),
    Done,
}

impl Frame {
    fn event(&self) -> &'static str {
        match self {
            Self::TalkStarted { .. } => "talk.started",
            Self::RunStarted { .. } => "run.started",
            Self::MessageStarted { .. } => "message.started",
            Self::AssistantDelta { .. } => "assistant.delta",
            Self::AssistantCompleted { .. } => "assistant.completed",
            Self::RunCompleted { .. } => "run.completed",
            Self::RunCancelled { .. } => "run.cancelled",
            Self::ToolStarted(_) => "tool.started",
            Self::ReportCard { .. } => "report.card",
            Self::ToolEnded { failed: false, .. } => "tool.completed",
            Self::ToolEnded { failed: true, .. } => "tool.failed",
            Self::ApprovalRequest(_) => "approval.request",
            Self::ClarifyRequest { .. } => "clarify.request",
            Self::Error(_) => "error",
            Self::Done => "done",
        }
    }

    fn data(self) -> Value {
        match self {
            Self::TalkStarted {
                agent,
                session_id,
                message_id,
                delivery,
            } => {
                let mut data = json!({"agent": agent, "session_id": session_id});
                if let Some(message_id) = message_id {
                    data["message_id"] = json!(message_id);
                }
                if let Some(delivery) = delivery {
                    data["delivery"] = json!(match delivery {
                        Delivery::Steered => "steered",
                        Delivery::Queued => "queued",
                        Delivery::Answered => "answered",
                    });
                }
                data
            }
            Self::RunStarted { content } => {
                json!({"user_message": {"role": "user", "content": content}})
            }
            Self::MessageStarted {
                id,
                pointer,
                call_id,
            } => {
                let mut message = json!({"id": id, "role": "assistant"});
                if let Some(pointer) = pointer {
                    message["ref"] = json!(pointer);
                }
                let mut data = json!({"message": message});
                if let Some(call_id) = call_id {
                    data["call_id"] = json!(call_id);
                }
                data
            }
            Self::ReportCard {
                call_id,
                title,
                line,
            } => json!({"call_id": call_id, "title": title, "line": line}),
            Self::AssistantDelta { message_id, delta } => {
                json!({"message_id": message_id, "delta": delta})
            }
            Self::AssistantCompleted {
                message_id,
                content,
            } => json!({"message_id": message_id, "content": content}),
            Self::RunCompleted {
                message_id,
                usage: Some(usage),
            } => json!({"message_id": message_id, "usage": usage}),
            Self::RunCompleted {
                message_id,
                usage: None,
            }
            | Self::RunCancelled { message_id } => json!({"message_id": message_id}),
            Self::ToolStarted(call) | Self::ToolEnded { call, .. } => json!({
                "call_id": call.call_id,
                "tool_name": call.tool_name,
                "preview": call.preview,
                "step": call.step.as_str(),
            }),
            Self::ApprovalRequest(approval) => {
                serde_json::to_value(approval).expect("an approval is strings and a finite number")
            }
            Self::ClarifyRequest {
                request_id,
                question,
                choices,
                recommend,
            } => {
                let mut data =
                    json!({"request_id": request_id, "question": question, "choices": choices});
                if let Some(recommend) = recommend {
                    data["recommend"] = json!(recommend);
                }
                data
            }
            Self::Error(failure) => {
                let mut data = json!({"cause": failure.cause.name()});
                if let Some(resets) = failure.cause.resets() {
                    let since = resets.duration_since(UNIX_EPOCH).unwrap_or_default();
                    data["resets_at"] = json!(since.as_secs());
                }
                data
            }
            Self::Done => json!({}),
        }
    }
}

/// Numbers the frames of one turn from 1 and gives each the envelope; `talk.started` alone goes without it.
pub struct Envelope {
    session_id: String,
    run_id: String,
    seq: u64,
}

impl Envelope {
    pub fn new(session_id: String, run_id: String) -> Self {
        Self {
            session_id,
            run_id,
            seq: 0,
        }
    }

    pub fn seal(&mut self, frame: Frame) -> Event {
        let event = frame.event();
        let enveloped = !matches!(frame, Frame::TalkStarted { .. });
        let mut data = frame.data();
        if enveloped {
            self.seq += 1;
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            data["session_id"] = json!(self.session_id);
            data["run_id"] = json!(self.run_id);
            data["seq"] = json!(self.seq);
            data["ts"] = json!(ts);
        }
        Event::default().event(event).data(data.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{Frame, Step, ToolCall};

    #[test]
    fn a_tool_frame_carries_the_tools_step() {
        for (frame, event, step) in [
            (
                Frame::ToolStarted(call(Step::RunningACommand)),
                "tool.started",
                "running_a_command",
            ),
            (
                Frame::ToolEnded {
                    call: call(Step::ReadingAFile),
                    failed: false,
                },
                "tool.completed",
                "reading_a_file",
            ),
            (
                Frame::ToolEnded {
                    call: call(Step::Other),
                    failed: true,
                },
                "tool.failed",
                "other",
            ),
        ] {
            assert_eq!(frame.event(), event);
            let data = frame.data();
            assert_eq!(
                (
                    data["call_id"].as_str(),
                    data["tool_name"].as_str(),
                    data["preview"].as_str(),
                    data["step"].as_str()
                ),
                (Some("c"), Some("terminal"), Some("pwd"), Some(step))
            );
        }
    }

    fn call(step: Step) -> ToolCall {
        ToolCall {
            call_id: "c".into(),
            tool_name: "terminal".into(),
            preview: "pwd".into(),
            step,
        }
    }
}
