//! `AgentTalkEvent` frames (docs/api/talk-client.yaml) and turn envelope.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::response::sse::Event;
use serde_json::{Value, json};

use crate::failure::Failure;
use crate::point::Pointer;

macro_rules! steps {
    ($($(#[$meta:meta])* $variant:ident => $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Step { $($(#[$meta])* $variant),* }

        impl Step {
            #[allow(dead_code, reason = "the step test compares this with the talk contract")]
            pub const ALL: [Step; 11] = [$(Self::$variant),*];

            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name),* }
            }
        }
    };
}

steps! {
    #[allow(dead_code, reason = "the talk contract names this step; no core tool is it")]
    SearchingTheWeb => "searching_the_web",
    #[allow(dead_code, reason = "the talk contract names this step; no core tool is it")]
    ReadingAPage => "reading_a_page",
    RunningACommand => "running_a_command",
    ReadingAFile => "reading_a_file",
    WritingAFile => "writing_a_file",
    TodoList => "todo_list",
    Goal => "goal",
    Memory => "memory",
    Report => "report",
    AskingThePerson => "asking_the_person",
    Other => "other",
}

#[derive(Clone)]
pub struct ToolCall {
    pub call_id: String,
    pub tool_name: String,
    pub preview: String,
    pub step: Step,
}

pub enum Delivery {
    Steered,
    Queued,
}

pub enum Frame {
    TalkStarted {
        agent: String,
        session_id: String,
        message_id: Option<String>,
        delivery: Option<Delivery>,
    },
    RunStarted {
        content: String,
    },
    MessageStarted {
        id: String,
        pointer: Option<Pointer>,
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
    ToolEnded {
        call: ToolCall,
        failed: bool,
    },
    /// Client sees only the cause, never failure text.
    Error(Failure),
    Done,
}

impl Frame {
    fn into_parts(self) -> (&'static str, Value) {
        match self {
            Self::TalkStarted {
                agent,
                session_id,
                message_id,
                delivery,
            } => {
                let mut d = json!({"agent": agent, "session_id": session_id});
                if let Some(id) = message_id {
                    d["message_id"] = json!(id);
                }
                if let Some(del) = delivery {
                    d["delivery"] = json!(match del {
                        Delivery::Steered => "steered",
                        Delivery::Queued => "queued",
                    });
                }
                ("talk.started", d)
            }
            Self::RunStarted { content } => (
                "run.started",
                json!({"user_message": {"role": "user", "content": content}}),
            ),
            Self::MessageStarted {
                id,
                pointer,
                call_id,
            } => {
                let mut msg = json!({"id": id, "role": "assistant"});
                if let Some(p) = pointer {
                    msg["ref"] = json!(p);
                }
                let mut d = json!({"message": msg});
                if let Some(c) = call_id {
                    d["call_id"] = json!(c);
                }
                ("message.started", d)
            }
            Self::AssistantDelta { message_id, delta } => (
                "assistant.delta",
                json!({"message_id": message_id, "delta": delta}),
            ),
            Self::AssistantCompleted {
                message_id,
                content,
            } => (
                "assistant.completed",
                json!({"message_id": message_id, "content": content}),
            ),
            Self::RunCompleted { message_id, usage } => {
                let mut d = json!({"message_id": message_id});
                if let Some(u) = usage {
                    d["usage"] = u;
                }
                ("run.completed", d)
            }
            Self::RunCancelled { message_id } => {
                ("run.cancelled", json!({"message_id": message_id}))
            }
            Self::ToolStarted(call) => ("tool.started", tool_json(call)),
            Self::ToolEnded { call, failed } => (
                if failed {
                    "tool.failed"
                } else {
                    "tool.completed"
                },
                tool_json(call),
            ),
            Self::Error(failure) => {
                let mut d = json!({"cause": failure.cause.name()});
                if let Some(resets) = failure.cause.resets() {
                    d["resets_at"] = json!(
                        resets
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs()
                    );
                }
                ("error", d)
            }
            Self::Done => ("done", json!({})),
        }
    }
}

fn tool_json(call: ToolCall) -> Value {
    json!({
        "call_id": call.call_id,
        "tool_name": call.tool_name,
        "preview": call.preview,
        "step": call.step.as_str()
    })
}

/// Numbers turn frames from 1 and attaches the envelope (`talk.started` goes without it).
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
        let (event, mut data) = frame.into_parts();
        if event != "talk.started" {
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
    use serde_json::json;

    use super::{Frame, Step, ToolCall};

    #[test]
    fn a_tool_frame_carries_the_tools_step() {
        let call = |step| ToolCall {
            call_id: "c".into(),
            tool_name: "terminal".into(),
            preview: "pwd".into(),
            step,
        };
        let chk = |frame: Frame, want_ev: &str, step: &str| {
            let (ev, data) = frame.into_parts();
            assert_eq!(ev, want_ev);
            assert_eq!(
                data,
                json!({"call_id": "c", "tool_name": "terminal", "preview": "pwd", "step": step})
            );
        };
        chk(
            Frame::ToolStarted(call(Step::RunningACommand)),
            "tool.started",
            "running_a_command",
        );
        chk(
            Frame::ToolEnded {
                call: call(Step::ReadingAFile),
                failed: false,
            },
            "tool.completed",
            "reading_a_file",
        );
        chk(
            Frame::ToolEnded {
                call: call(Step::Other),
                failed: true,
            },
            "tool.failed",
            "other",
        );
    }
}
