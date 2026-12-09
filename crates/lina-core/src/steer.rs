//! Steers: the messages the person sends while a turn of their conversation runs. One waits here, in memory and not
//! stored, until the running turn takes it at its next step boundary, right before a model call, as one user row of
//! that turn; so every call before it has its result and each request only appends. When no step is left, the first
//! that waits opens the conversation's next turn (crate::serve::talk).

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::failure::Failure;
use crate::frames::Frame;
use crate::model;
use crate::store::AgentId;
use crate::talk::{Opener, Target, Turn, insert_message, opening, pointing, send};
use crate::turn::Services;
use crate::wire::frame::Words;

/// A message that waits for a step of its conversation's turn.
pub struct Steer {
    pub agent: AgentId,
    /// Where it opens its turn when no turn takes it, and the item its row points at either way.
    pub target: Target,
    /// The run id of its stream, and the id of the turn it opens when no turn takes it. Its row is stored under the
    /// uid of that turn's opening message (crate::talk::opening), the one its `talk.started` names.
    pub id: Uuid,
    pub words: String,
    /// The images sent with it, as data URLs.
    pub images: Vec<String>,
    pub frames: UnboundedSender<Frame>,
    /// Subscribed when it arrived, so a turn it opens hears a stop sent since.
    pub stops: broadcast::Receiver<AgentId>,
}

/// The steers of each conversation, in arrival order. The lock is never held across an await.
pub struct Steers {
    waiting: Mutex<HashMap<Uuid, VecDeque<Steer>>>,
    /// Counts the pushes, so a turn on the engine wakes for each steer however late it looks.
    pushed: watch::Sender<u64>,
}

impl Default for Steers {
    fn default() -> Self {
        Self {
            waiting: Mutex::default(),
            pushed: watch::Sender::new(0),
        }
    }
}

impl Steers {
    pub fn push(&self, conversation: Uuid, steer: Steer) {
        self.waiting()
            .entry(conversation)
            .or_default()
            .push_back(steer);
        self.pushed.send_modify(|pushed| *pushed += 1);
    }

    /// Changes on every push, to any conversation.
    pub fn pushes(&self) -> watch::Receiver<u64> {
        self.pushed.subscribe()
    }

    pub fn waits(&self, conversation: Uuid) -> bool {
        self.waiting().contains_key(&conversation)
    }

    /// The first steer of the conversation, for its task when no turn is left to take it.
    pub fn pop(&self, conversation: Uuid) -> Option<Steer> {
        let mut waiting = self.waiting();
        let queue = waiting.get_mut(&conversation)?;
        let steer = queue.pop_front();
        if queue.is_empty() {
            waiting.remove(&conversation);
        }
        steer
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<Uuid, VecDeque<Steer>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Stores the steers that wait for the turn's conversation as user rows of the turn, in one transaction, each with the
/// first line of an owner's message and its images. A steer leaves the inbox only once its row is committed, so a store
/// error fails the turn and the steers still wait, for the next turn. Each taken steer's stream then ends with a lone
/// `done`. Returns what each says, in order: the stored text and its images.
pub async fn take(services: &Services, turn: &Turn, timezone: &str) -> Result<Vec<Words>, Failure> {
    // Only the conversation's own task takes or pops its steers, so the ones read here are still first after the commit.
    let taken: Vec<(String, String, Vec<String>, Option<Uuid>)> =
        match services.steers.waiting().get(&turn.conversation) {
            Some(queue) => queue
                .iter()
                .map(|steer| {
                    (
                        opening(&steer.agent, steer.id),
                        steer.words.clone(),
                        steer.images.clone(),
                        steer.target.item,
                    )
                })
                .collect(),
            None => return Ok(Vec::new()),
        };
    let stored = services
        .store
        .scoped(&turn.agent, async |transaction| {
            let mut stored = Vec::new();
            for (message, words, images, item) in &taken {
                let content = insert_message(
                    transaction,
                    turn,
                    message,
                    timezone,
                    Opener::Owner,
                    words,
                    images,
                    pointing(*item),
                )
                .await?;
                stored.push(Words {
                    text: model::text(&content, images.len()).to_owned(),
                    images: images.clone(),
                });
            }
            Ok(stored)
        })
        .await
        .map_err(Failure::store)?;
    for _ in &taken {
        let steer = services
            .steers
            .pop(turn.conversation)
            .expect("only the conversation's task takes its steers");
        send(&steer.frames, Frame::Done);
    }
    Ok(stored)
}
