// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The live answer to a sent message: server-sent events of one turn (`AgentTalkEvent` in `contracts/openapi/talk.yaml`).

use std::time::Duration;

use lina_native_state::{FailureCause, MessageId};
use reqwest::Response;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::time::timeout;

use crate::ApiError;

/// The core sends a comment every 10 seconds, so a longer silence is a dead connection.
const SILENCE: Duration = Duration::from_secs(30);

/// What the core did with a sent message.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Accepted {
    /// The id the conversation gives it.
    pub message_id: Option<MessageId>,
    /// How it was delivered. Absent when it opened a turn of its own at once.
    pub delivery: Option<Delivery>,
}

/// How a message was delivered, when it did not open a turn at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// It joined the running turn.
    Steered,
    /// It waits for the running turn to end.
    Queued,
    /// The core already had it.
    Duplicate,
    /// It was handed on to where it belongs.
    Routed,
    /// A way this build does not know.
    #[serde(other)]
    Other,
}

/// One event of a turn.
#[derive(Clone, Debug, PartialEq)]
pub enum TalkEvent {
    /// The core took the message.
    Accepted(Accepted),
    /// More text of a reply.
    Delta {
        /// The reply.
        message_id: String,
        /// The text to add.
        delta: String,
    },
    /// The whole text of a reply.
    Completed {
        /// The reply.
        message_id: String,
        /// Its text.
        content: String,
    },
    /// The turn failed.
    Failed {
        /// Why.
        cause: FailureCause,
        /// When a usage limit resets, in Unix seconds.
        resets_at: Option<f64>,
    },
    /// The turn was stopped.
    Cancelled,
    /// The turn ended.
    Done,
    /// An event only named here, such as `tool.started`.
    Other(String),
}

/// The events of the turn a message opened. Dropping it does not stop the turn: its reply is in the conversation.
#[derive(Debug)]
pub struct TalkStream {
    response: Response,
    frames: SseFrames,
}

impl TalkStream {
    pub(crate) fn new(response: Response) -> Self {
        Self {
            response,
            frames: SseFrames::default(),
        }
    }

    /// The next event, or None when the core ended the stream.
    ///
    /// # Errors
    /// [`ApiError::Unreachable`] when the connection is lost, [`ApiError::Contract`] when an event cannot be read.
    pub async fn next(&mut self) -> Result<Option<TalkEvent>, ApiError> {
        loop {
            if let Some(frame) = self.frames.next() {
                return frame.event().map(Some);
            }
            let chunk = timeout(SILENCE, self.response.chunk())
                .await
                .map_err(|silence| ApiError::Unreachable(Box::new(silence)))?
                .map_err(ApiError::unreachable)?;
            match chunk {
                Some(bytes) => self.frames.push(&bytes),
                None => return Ok(None),
            }
        }
    }

    /// Waits as long as the core says it is there, so the caller sets the limit: a message for a running turn is accepted
    /// when that turn takes it.
    pub(crate) async fn accepted(mut self) -> Result<Accepted, ApiError> {
        while let Some(event) = self.next().await? {
            match event {
                TalkEvent::Accepted(accepted) => return Ok(accepted),
                TalkEvent::Failed { .. } | TalkEvent::Cancelled => return Err(ApiError::GivenUp),
                TalkEvent::Delta { .. } | TalkEvent::Completed { .. } | TalkEvent::Done | TalkEvent::Other(_) => {}
            }
        }
        Err(ApiError::contract("the stream ended before talk.started"))
    }
}

#[derive(Debug, Default, PartialEq)]
struct SseFrame {
    event: String,
    data: String,
}

impl SseFrame {
    fn event(self) -> Result<TalkEvent, ApiError> {
        #[derive(Deserialize)]
        struct Delta {
            message_id: String,
            delta: String,
        }
        #[derive(Deserialize)]
        struct Completed {
            message_id: String,
            content: String,
        }
        #[derive(Deserialize)]
        struct Failed {
            cause: FailureCause,
            resets_at: Option<f64>,
        }
        Ok(match self.event.as_str() {
            "talk.started" => TalkEvent::Accepted(self.data()?),
            "assistant.delta" => {
                let Delta { message_id, delta } = self.data()?;
                TalkEvent::Delta { message_id, delta }
            }
            "assistant.completed" => {
                let Completed { message_id, content } = self.data()?;
                TalkEvent::Completed { message_id, content }
            }
            "error" => {
                let Failed { cause, resets_at } = self.data()?;
                TalkEvent::Failed { cause, resets_at }
            }
            "run.cancelled" => TalkEvent::Cancelled,
            "done" => TalkEvent::Done,
            _ => TalkEvent::Other(self.event),
        })
    }

    fn data<T: DeserializeOwned>(&self) -> Result<T, ApiError> {
        serde_json::from_str(&self.data).map_err(ApiError::contract)
    }
}

/// Cuts bytes into frames, wherever the network cut them before.
#[derive(Debug, Default)]
struct SseFrames {
    bytes: Vec<u8>,
    frame: SseFrame,
}

impl SseFrames {
    fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn next(&mut self) -> Option<SseFrame> {
        while let Some(end) = self.bytes.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.bytes.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                let frame = std::mem::take(&mut self.frame);
                if !frame.data.is_empty() {
                    return Some(frame);
                }
                continue;
            }
            // A line that starts with a colon is a comment: its field name is empty.
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => value.clone_into(&mut self.frame.event),
                "data" => {
                    if !self.frame.data.is_empty() {
                        self.frame.data.push('\n');
                    }
                    self.frame.data.push_str(value);
                }
                _ => {}
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_the_same_wherever_the_bytes_are_cut() {
        let wire =
            ": keepalive\n\nevent: assistant.delta\ndata: {\"message_id\":\"r1\",\ndata: \"delta\":\"안녕\"}\n\n\
                    event: done\r\ndata: {}\r\n\r\nevent: error\ndata: {\"cause\":\"li"
                .as_bytes();
        for size in [1, 2, 3, 7, wire.len()] {
            let mut frames = SseFrames::default();
            let mut events = Vec::new();
            for bytes in wire.chunks(size) {
                frames.push(bytes);
                while let Some(frame) = frames.next() {
                    events.push(frame.event().unwrap());
                }
            }
            let delta = TalkEvent::Delta {
                message_id: "r1".into(),
                delta: "안녕".into(),
            };
            assert_eq!(events, [delta, TalkEvent::Done], "{size}");
        }
    }
}
