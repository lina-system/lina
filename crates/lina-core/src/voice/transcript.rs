//! `--transcripts`: each turn's messages as the person sees them, written beside the scores. Off, nothing is kept.

use serde::Serialize;

use super::turns::{Opened, Said};

/// Which turn of the run it was.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A situation's turn of a new agent.
    Fresh,
    /// A situation's turn of the agent whose persona carries the taste.
    Taste,
    /// A scripted turn of the long conversation.
    Long,
    /// A situation's turn after the long conversation.
    After,
}

#[derive(Serialize)]
struct Turn {
    situation: Option<String>,
    kind: Kind,
    /// Counted from 1, only for a scripted turn of the long conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<usize>,
    /// Absent for a turn that ended in an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    messages: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    opened: Option<Opened>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    failed: bool,
}

/// The turns of a run in order, when the run keeps them.
pub struct Transcript {
    on: bool,
    turns: Vec<Turn>,
}

impl Transcript {
    pub fn new(on: bool) -> Self {
        Self {
            on,
            turns: Vec::new(),
        }
    }

    /// Notes one turn: `situation` is its id, and `turn` its place in the scripted conversation.
    pub fn note(
        &mut self,
        situation: Option<&str>,
        kind: Kind,
        turn: Option<usize>,
        said: &Result<Said, String>,
    ) {
        if !self.on {
            return;
        }
        self.turns.push(Turn {
            situation: situation.map(str::to_owned),
            kind,
            turn,
            messages: said.as_ref().ok().map(|said| said.messages.clone()),
            asked: said.as_ref().ok().map(|said| said.asked),
            opened: said.as_ref().ok().and_then(|said| said.opened),
            failed: said.is_err(),
        });
    }

    /// The file's text.
    pub fn text(&self) -> String {
        let text = serde_json::to_string_pretty(&self.turns)
            .expect("turns are plain strings and booleans");
        text + "\n"
    }
}
