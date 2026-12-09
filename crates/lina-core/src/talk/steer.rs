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
use crate::services::Services;
use crate::store::AgentId;
use crate::talk::{Opener, Target, Turn, insert_message, opening, pointing, send};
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

/// Whether a steer's stop receiver already observed a stop for its agent, closed, or lagged.
fn stopped(stops: &mut broadcast::Receiver<AgentId>, agent: &AgentId) -> bool {
    loop {
        match stops.try_recv() {
            Ok(stopped) if stopped == *agent => return true,
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Empty) => return false,
            Err(
                broadcast::error::TryRecvError::Closed | broadcast::error::TryRecvError::Lagged(_),
            ) => return true,
        }
    }
}

/// Stores the steers that wait for the turn's conversation as user rows of the turn, in one transaction, each with the
/// first line of an owner's message and its images. Any steer whose stop receiver already observed a stop is discarded
/// first, ending its stream with `run.cancelled` and `done`. A remaining steer leaves the inbox only once its row is
/// committed, so a store error fails the turn and the steers still wait, for the next turn. Each taken steer's stream
/// then ends with a lone `done`. Returns what each says, in order: the stored text and its images.
pub async fn take(services: &Services, turn: &Turn, timezone: &str) -> Result<Vec<Words>, Failure> {
    // Only the conversation's own task takes or pops its steers, so the ones read here are still first after the commit.
    let mut discarded = Vec::new();
    let taken: Vec<(String, String, Vec<String>, Option<Uuid>)> = {
        let mut waiting = services.steers.waiting();
        let Some(queue) = waiting.get_mut(&turn.conversation) else {
            return Ok(Vec::new());
        };
        let mut kept = VecDeque::with_capacity(queue.len());
        for mut steer in queue.drain(..) {
            if stopped(&mut steer.stops, &steer.agent) {
                discarded.push(steer);
            } else {
                kept.push_back(steer);
            }
        }
        let taken: Vec<_> = kept
            .iter()
            .map(|steer| {
                (
                    opening(&steer.agent, steer.id),
                    steer.words.clone(),
                    steer.images.clone(),
                    steer.target.item,
                )
            })
            .collect();
        if kept.is_empty() {
            waiting.remove(&turn.conversation);
        } else {
            *queue = kept;
        }
        taken
    };
    for steer in discarded {
        send(
            &steer.frames,
            Frame::RunCancelled {
                message_id: opening(&steer.agent, steer.id),
            },
        );
        send(&steer.frames, Frame::Done);
    }
    if taken.is_empty() {
        return Ok(Vec::new());
    }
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use tokio::sync::{Notify, broadcast, mpsc};
    use uuid::Uuid;

    use super::{Steer, Steers, take};
    use crate::failure::Cause;
    use crate::frames::Frame;
    use crate::model::Magpie;
    use crate::services::{AppTools, Services};
    use crate::shells::Shells;
    use crate::store::{AgentId, Store};
    use crate::talk::{Target, Turn, opening};

    fn services() -> Services {
        let magpie = Magpie::new("http://127.0.0.1:9", "test-key").unwrap();
        Services {
            app_tools: AppTools::All,
            embed: magpie.embedding(),
            forge: None,
            home: PathBuf::new(),
            model: magpie,
            refine: Notify::new(),
            secrets: None,
            shells: Shells::default(),
            steers: Steers::default(),
            store: Store::unconnected(),
            tool_limit: Duration::from_secs(1),
        }
    }

    fn turn(agent: &AgentId, conversation: Uuid) -> Turn {
        let id = Uuid::new_v4();
        Turn {
            agent: agent.clone(),
            conversation,
            id,
            message: opening(agent, id),
            content: "Hello.".to_owned(),
        }
    }

    fn steer(
        agent: &AgentId,
        conversation: Uuid,
        words: &str,
        stops: broadcast::Receiver<AgentId>,
    ) -> (Steer, mpsc::UnboundedReceiver<Frame>) {
        let (frames, rx) = mpsc::unbounded_channel();
        let steer = Steer {
            agent: agent.clone(),
            target: Target {
                conversation: Some(conversation),
                item: None,
            },
            id: Uuid::new_v4(),
            words: words.to_owned(),
            images: Vec::new(),
            frames,
            stops,
        };
        (steer, rx)
    }

    #[tokio::test]
    async fn stopped_steers_are_discarded_and_their_streams_end_without_storing() {
        let services = services();
        let alpha = AgentId::new("alpha");
        let conversation = Uuid::new_v4();
        let turn = turn(&alpha, conversation);

        // Matched agent stop (after a different agent's stop), closed channel, and lagged channel.
        let (stops_tx, _) = broadcast::channel(16);
        let (matching, mut rx_matching) =
            steer(&alpha, conversation, "stop match", stops_tx.subscribe());
        let matching_id = opening(&alpha, matching.id);
        stops_tx.send(AgentId::new("beta")).unwrap();
        stops_tx.send(alpha.clone()).unwrap();

        let (closed_tx, closed_rx) = broadcast::channel::<AgentId>(4);
        let (closed, mut rx_closed) = steer(&alpha, conversation, "closed", closed_rx);
        let closed_id = opening(&alpha, closed.id);
        drop(closed_tx);

        let (lagged_tx, _) = broadcast::channel(1);
        let (lagged, mut rx_lagged) = steer(&alpha, conversation, "lagged", lagged_tx.subscribe());
        let lagged_id = opening(&alpha, lagged.id);
        lagged_tx.send(AgentId::new("beta")).unwrap();
        lagged_tx.send(AgentId::new("gamma")).unwrap();

        services.steers.push(conversation, matching);
        services.steers.push(conversation, closed);
        services.steers.push(conversation, lagged);

        let taken = take(&services, &turn, "UTC")
            .await
            .expect("all steers were stopped so no store write happens");
        assert!(taken.is_empty());
        assert!(services.steers.pop(conversation).is_none());

        for (rx, expected_id) in [
            (&mut rx_matching, matching_id),
            (&mut rx_closed, closed_id),
            (&mut rx_lagged, lagged_id),
        ] {
            assert!(matches!(
                rx.try_recv(),
                Ok(Frame::RunCancelled { message_id }) if message_id == expected_id
            ));
            assert!(matches!(rx.try_recv(), Ok(Frame::Done)));
            assert!(matches!(
                rx.try_recv(),
                Err(mpsc::error::TryRecvError::Disconnected)
            ));
        }
    }

    #[tokio::test]
    async fn active_steer_after_stopped_steer_is_retained_until_committed() {
        let services = services();
        let alpha = AgentId::new("alpha");
        let conversation = Uuid::new_v4();
        let turn = turn(&alpha, conversation);

        let (stopped_tx, _) = broadcast::channel(4);
        let (stopped, mut rx_stopped) =
            steer(&alpha, conversation, "stopped", stopped_tx.subscribe());
        let stopped_id = opening(&alpha, stopped.id);
        stopped_tx.send(alpha.clone()).unwrap();

        let (other_tx, _) = broadcast::channel(4);
        let (active, mut rx_active) =
            steer(&alpha, conversation, "still active", other_tx.subscribe());
        other_tx.send(AgentId::new("beta")).unwrap();

        services.steers.push(conversation, stopped);
        services.steers.push(conversation, active);

        let error = take(&services, &turn, "UTC")
            .await
            .expect_err("active steer reaches the unconnected store");
        assert_eq!(error.cause, Cause::Store);

        assert!(matches!(
            rx_stopped.try_recv(),
            Ok(Frame::RunCancelled { message_id }) if message_id == stopped_id
        ));
        assert!(matches!(rx_stopped.try_recv(), Ok(Frame::Done)));
        assert!(matches!(
            rx_stopped.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));

        assert!(matches!(
            rx_active.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let remaining = services
            .steers
            .pop(conversation)
            .expect("uncommitted active steer stays in queue");
        assert_eq!(remaining.words, "still active");
        assert!(services.steers.pop(conversation).is_none());
    }
}
