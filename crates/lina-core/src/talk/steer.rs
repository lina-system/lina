//! Steers: in-memory messages waiting for the running turn's next step boundary.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::model;
use crate::services::Services;
use crate::store::AgentId;
use crate::talk::failure::Failure;
use crate::talk::frames::Frame;
use crate::talk::input::Input;
use crate::talk::{Said, Target, Turn, end_frames, insert_message, opening, pointing};
use crate::wire::frame::Words;

pub struct Steer {
    pub agent: AgentId,
    pub target: Target,
    pub id: Uuid,
    pub input: Input,
    pub frames: UnboundedSender<Frame>,
    pub stops: broadcast::Receiver<AgentId>,
}

pub struct Steers {
    waiting: Mutex<HashMap<Uuid, VecDeque<Steer>>>,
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
        self.pushed.send_modify(|n| *n += 1);
    }

    /// The agent whose message with this id still waits for its turn's next step.
    pub fn holder(&self, id: Uuid) -> Option<AgentId> {
        let waiting = self.waiting();
        let steer = waiting.values().flatten().find(|steer| steer.id == id);
        steer.map(|steer| steer.agent.clone())
    }

    pub fn pushes(&self) -> watch::Receiver<u64> {
        self.pushed.subscribe()
    }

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

/// Discards stopped steers (`RunCancelled` + `Done`), commits remaining steers to the turn, then pops and closes them.
pub async fn take(services: &Services, turn: &Turn, timezone: &str) -> Result<Vec<Words>, Failure> {
    let mut discarded = Vec::new();
    let taken: Vec<(String, Input, Option<Uuid>)> = {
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
        let taken = kept
            .iter()
            .map(|s| (opening(&s.agent, s.id), s.input.clone(), s.target.item))
            .collect();
        if kept.is_empty() {
            waiting.remove(&turn.conversation);
        } else {
            *queue = kept;
        }
        taken
    };
    for steer in discarded {
        end_frames(
            &steer.frames,
            Frame::RunCancelled {
                message_id: opening(&steer.agent, steer.id),
            },
        );
    }
    if taken.is_empty() {
        return Ok(Vec::new());
    }
    let stored = turn
        .scoped(&services.store, async |tx| {
            let mut stored = Vec::new();
            for (message, input, item) in &taken {
                let content = insert_message(
                    tx,
                    turn,
                    message,
                    timezone,
                    Said::Owner(input),
                    pointing(*item),
                )
                .await?;
                let own = model::text(&content, input.images().len());
                let text = match input.outside() {
                    Some(block) => format!("{own}\n\n{block}"),
                    None => own.to_owned(),
                };
                stored.push(Words {
                    text,
                    images: input.images().to_vec(),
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
        let _ = steer.frames.send(Frame::Done);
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
    use crate::model::Magpie;
    use crate::services::{AppTools, Services};
    use crate::store::{AgentId, Store};
    use crate::talk::failure::Cause;
    use crate::talk::frames::Frame;
    use crate::talk::input::{Client, Input};
    use crate::talk::running::Running;
    use crate::talk::shells::Shells;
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
            running: Running::default(),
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
            routine: false,
        }
    }

    fn mk_steer(
        agent: &AgentId,
        conversation: Uuid,
        words: &str,
        stops: broadcast::Receiver<AgentId>,
    ) -> (Steer, String, mpsc::UnboundedReceiver<Frame>) {
        let (frames, rx) = mpsc::unbounded_channel();
        let id = Uuid::new_v4();
        let msg_id = opening(agent, id);
        let steer = Steer {
            agent: agent.clone(),
            target: Target {
                conversation: Some(conversation),
                item: None,
                clarification: false,
            },
            id,
            input: Input::from_words(Client::Web, words),
            frames,
            stops,
        };
        (steer, msg_id, rx)
    }

    fn assert_cancelled(rx: &mut mpsc::UnboundedReceiver<Frame>, expected_id: &str) {
        assert!(
            matches!(rx.try_recv(), Ok(Frame::RunCancelled { message_id }) if message_id == expected_id)
        );
        assert!(matches!(rx.try_recv(), Ok(Frame::Done)));
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn stopped_steers_are_discarded_and_their_streams_end_without_storing() {
        let services = services();
        let (alpha, conv) = (AgentId::new("alpha"), Uuid::new_v4());
        let turn = turn(&alpha, conv);

        let (stops_tx, _) = broadcast::channel(16);
        let (matching, matching_id, mut rx_matching) =
            mk_steer(&alpha, conv, "stop match", stops_tx.subscribe());
        stops_tx.send(AgentId::new("beta")).unwrap();
        stops_tx.send(alpha.clone()).unwrap();

        let (closed_tx, closed_rx) = broadcast::channel::<AgentId>(4);
        let (closed, closed_id, mut rx_closed) = mk_steer(&alpha, conv, "closed", closed_rx);
        drop(closed_tx);

        let (lagged_tx, _) = broadcast::channel(1);
        let (lagged, lagged_id, mut rx_lagged) =
            mk_steer(&alpha, conv, "lagged", lagged_tx.subscribe());
        lagged_tx.send(AgentId::new("beta")).unwrap();
        lagged_tx.send(AgentId::new("gamma")).unwrap();

        for s in [matching, closed, lagged] {
            services.steers.push(conv, s);
        }
        let taken = take(&services, &turn, "UTC")
            .await
            .expect("all steers were stopped so no store write happens");
        assert!(taken.is_empty());
        assert!(services.steers.pop(conv).is_none());

        assert_cancelled(&mut rx_matching, &matching_id);
        assert_cancelled(&mut rx_closed, &closed_id);
        assert_cancelled(&mut rx_lagged, &lagged_id);
    }

    #[tokio::test]
    async fn active_steer_after_stopped_steer_is_retained_until_committed() {
        let services = services();
        let (alpha, conv) = (AgentId::new("alpha"), Uuid::new_v4());
        let turn = turn(&alpha, conv);

        let (stopped_tx, _) = broadcast::channel(4);
        let (stopped, stopped_id, mut rx_stopped) =
            mk_steer(&alpha, conv, "stopped", stopped_tx.subscribe());
        stopped_tx.send(alpha.clone()).unwrap();

        let (other_tx, _) = broadcast::channel(4);
        let (active, _, mut rx_active) =
            mk_steer(&alpha, conv, "still active", other_tx.subscribe());
        other_tx.send(AgentId::new("beta")).unwrap();

        services.steers.push(conv, stopped);
        services.steers.push(conv, active);

        let error = take(&services, &turn, "UTC")
            .await
            .expect_err("active steer reaches the unconnected store");
        assert_eq!(error.cause, Cause::Store);
        assert_cancelled(&mut rx_stopped, &stopped_id);
        assert!(matches!(
            rx_active.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let remaining = services
            .steers
            .pop(conv)
            .expect("uncommitted active steer stays in queue");
        assert_eq!(remaining.input.words(), "still active");
        assert!(services.steers.pop(conv).is_none());
    }
}
