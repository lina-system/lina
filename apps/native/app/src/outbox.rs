// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The owner's messages the history does not hold, and where each stands in the thread ("Sending" in
//! docs/design/chat.md). No drawing here.

use gpui::SharedString;

use crate::source::{Author, Message, MessageId, NotSent, Outgoing, Taken};

/// How far a message is that the history does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    OnItsWay,
    /// The core took it, and the history will show it.
    Awaited,
    /// The core took it, but the history may never show it.
    Kept,
    /// Nobody answered.
    NotSent,
}

/// One row of the thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub message: Message,
    /// `None` for a message of the history.
    pub stage: Option<Stage>,
}

impl AsRef<MessageId> for Row {
    fn as_ref(&self) -> &MessageId {
        &self.message.id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// Under everything, where the history puts a new message too.
    End,
    /// Above everything: nothing had been said yet.
    Start,
    Below(MessageId),
}

struct Line {
    message: Outgoing,
    stage: Stage,
    place: Place,
}

/// The lines in the order they were sent.
#[derive(Default)]
pub struct Outbox(Vec<Line>);

impl Outbox {
    /// A message goes out, for the first time or again.
    pub fn send(&mut self, message: Outgoing) {
        self.remove(&message.id);
        self.0.push(Line {
            message,
            stage: Stage::OnItsWay,
            place: Place::End,
        });
    }

    /// Takes the answer to a message. Gives back the words and the reason when the core refused it. The history may
    /// have shown the message before; then there is nothing left to do. `history` is `None` before its first read.
    pub fn settle(
        &mut self,
        id: &MessageId,
        answer: Result<Taken, NotSent>,
        history: Option<&[Message]>,
    ) -> Option<(SharedString, SharedString)> {
        let at = self.position(id)?;
        let stage = match answer {
            Ok(Taken::InHistory) => Stage::Awaited,
            Ok(Taken::Elsewhere) => Stage::Kept,
            Err(NotSent::Unanswered) => Stage::NotSent,
            Err(NotSent::Refused(reason)) => {
                return Some((self.remove(id)?.text, reason));
            }
        };
        // What stays keeps the place it is drawn at. An awaited one goes on standing where the history will put it.
        if stage != Stage::Awaited {
            self.0[at].place = self.end_before(at, history);
        }
        self.0[at].stage = stage;
        None
    }

    /// The message that nobody answered, to send it again.
    pub fn not_sent(&self, id: &MessageId) -> Option<Outgoing> {
        let line = &self.0[self.position(id)?];
        (line.stage == Stage::NotSent).then(|| line.message.clone())
    }

    /// Follows the history from one read to the next: what it holds now leaves. Gives back the messages that may be in
    /// it further back than was read, because so much came at once that nothing read before is among it.
    pub fn follow(&mut self, before: &[Message], history: &[Message]) -> Vec<Outgoing> {
        let holds = |id: &MessageId| history.iter().any(|message| message.id == *id);
        self.0.retain(|line| !holds(&line.message.id));
        let gap = !before.is_empty() && !before.iter().any(|message| holds(&message.id));
        let mut unsure = Vec::new();
        for at in 0..self.0.len() {
            let Line { stage, place, .. } = &self.0[at];
            if matches!(stage, Stage::OnItsWay | Stage::Awaited) {
                if gap {
                    unsure.push(self.0[at].message.clone());
                }
                continue;
            }
            if let Place::Below(anchor) = place {
                if holds(anchor) || self.position(anchor).is_some() {
                    continue;
                }
                // The anchor alone may have gone, such as a reply that failed half-way: stay below the one above it.
                let above = before.iter().rev().skip_while(|message| message.id != *anchor);
                if let Some(left) = above.map(|message| &message.id).find(|id| holds(id)) {
                    self.0[at].place = Place::Below(left.clone());
                    continue;
                }
                // It belongs above what was read. It would be wrong at the end.
                if *stage == Stage::Kept {
                    continue;
                }
            } else if *place == Place::Start {
                continue;
            }
            if self.0[at].stage == Stage::NotSent {
                unsure.push(self.0[at].message.clone());
            }
            self.0[at].place = self.end_before(at, Some(history));
        }
        unsure
    }

    /// Takes a line away. What stood below it stays where it is.
    pub fn remove(&mut self, id: &MessageId) -> Option<Outgoing> {
        let line = self.0.remove(self.position(id)?);
        let below = Place::Below(line.message.id.clone());
        for other in self.0.iter_mut().filter(|other| other.place == below) {
            other.place = line.place.clone();
        }
        Some(line.message)
    }

    /// The thread as it is drawn: the history with the lines in their places.
    pub fn rows(&self, history: &[Message]) -> Vec<Row> {
        let mut rows = Vec::with_capacity(history.len() + self.0.len());
        self.add(&Place::Start, &mut rows);
        for message in history {
            rows.push(Row {
                message: message.clone(),
                stage: None,
            });
            self.add(&Place::Below(message.id.clone()), &mut rows);
        }
        self.add(&Place::End, &mut rows);
        rows
    }

    fn add(&self, place: &Place, rows: &mut Vec<Row>) {
        for line in self.0.iter().filter(|line| line.place == *place) {
            let Outgoing { id, text, .. } = &line.message;
            rows.push(Row {
                message: Message {
                    id: id.clone(),
                    author: Author::Owner,
                    text: text.clone(),
                    time: SharedString::default(),
                },
                stage: Some(line.stage),
            });
            self.add(&Place::Below(id.clone()), rows);
        }
    }

    /// Where the line at `at` stays when it is at the end now: below the line sent before it or the last message.
    fn end_before(&self, at: usize, history: Option<&[Message]>) -> Place {
        let line = self.0[..at].iter().rev().find(|line| line.place == Place::End);
        let last = history.and_then(|history| history.last());
        match (line.map(|line| &line.message.id).or(last.map(|last| &last.id)), history) {
            (Some(above), _) => Place::Below(above.clone()),
            (None, Some(_)) => Place::Start,
            (None, None) => Place::End,
        }
    }

    fn position(&self, id: &MessageId) -> Option<usize> {
        self.0.iter().position(|line| line.message.id == *id)
    }
}
