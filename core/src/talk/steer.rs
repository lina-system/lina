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
use crate::talk::frames::{Delivery, Frame};
use crate::talk::input::Input;
use crate::talk::{Mode, Said, Target, Turn, end_frames, insert_message, opening, pointing, send};
use crate::wire::frame::Words;

#[derive(Clone)]
pub enum Outcome {
    Pending,
    Committed,
    GoalUnavailable,
    Cancelled,
    Failed(Failure),
}

pub struct Pending {
    pub goal: Option<Uuid>,
    pub agent: AgentId,
    pub conversation: Uuid,
    pub outcome: watch::Receiver<Outcome>,
}

pub struct Candidate {
    pub agent: AgentId,
    pub target: Target,
    pub id: Uuid,
    pub input: Input,
}

pub struct Stops {
    pub agent: broadcast::Receiver<AgentId>,
    pub conversation: broadcast::Receiver<()>,
}

pub struct Steer {
    pub agent: AgentId,
    pub target: Target,
    pub id: Uuid,
    pub input: Input,
    pub frames: UnboundedSender<Frame>,
    pub stops: Stops,
    outcome: watch::Sender<Outcome>,
}

impl Steer {
    pub fn new(
        agent: AgentId,
        target: Target,
        id: Uuid,
        input: Input,
        frames: UnboundedSender<Frame>,
        stops: Stops,
    ) -> Self {
        let (outcome, _) = watch::channel(Outcome::Pending);
        Self {
            agent,
            target,
            id,
            input,
            frames,
            stops,
            outcome,
        }
    }

    pub fn pending(&self, conversation: Uuid) -> Pending {
        Pending {
            agent: self.agent.clone(),
            conversation,
            goal: self.target.goal(),
            outcome: self.outcome.subscribe(),
        }
    }
    pub fn unavailable(self) {
        let _ = self.outcome.send(Outcome::GoalUnavailable);
    }

    pub fn steered(self, conversation: Uuid) {
        let started = Frame::TalkStarted {
            agent: self.agent.as_str().to_owned(),
            session_id: conversation.to_string(),
            message_id: Some(opening(&self.agent, self.id)),
            delivery: Some(Delivery::Steered),
        };
        end_frames(&self.frames, started);
        let _ = self.outcome.send(Outcome::Committed);
    }

    pub fn opened(self, conversation: Uuid, message_id: String) -> (UnboundedSender<Frame>, Stops) {
        let started = Frame::TalkStarted {
            agent: self.agent.as_str().to_owned(),
            session_id: conversation.to_string(),
            message_id: Some(message_id),
            delivery: None,
        };
        send(&self.frames, started);
        let _ = self.outcome.send(Outcome::Committed);
        (self.frames, self.stops)
    }

    pub fn cancel(self) {
        end_frames(
            &self.frames,
            Frame::RunCancelled {
                message_id: opening(&self.agent, self.id),
            },
        );
        let _ = self.outcome.send(Outcome::Cancelled);
    }

    pub fn fail(self, failure: Failure) {
        end_frames(&self.frames, Frame::Error(failure.clone()));
        let _ = self.outcome.send(Outcome::Failed(failure));
    }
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

    /// The pending steer that holds this client-made id until its row commits or is discarded.
    pub fn pending(&self, id: Uuid) -> Option<Pending> {
        let waiting = self.waiting();
        waiting.iter().find_map(|(&conversation, queue)| {
            queue
                .iter()
                .find(|steer| steer.id == id)
                .map(|steer| steer.pending(conversation))
        })
    }

    /// Discards stopped steers at the front of `conversation`, then returns the next steer's data for fallback
    /// admission while leaving the steer reserved in the queue until admission commits or fails.
    pub fn peek_open(&self, conversation: Uuid) -> Option<Candidate> {
        let mut discarded = Vec::new();
        let candidate = {
            let mut waiting = self.waiting();
            let queue = waiting.get_mut(&conversation)?;
            while let Some(front) = queue.front_mut() {
                if stopped(&mut front.stops, &front.agent) {
                    discarded.push(queue.pop_front().expect("front exists"));
                } else {
                    break;
                }
            }
            let candidate = queue.front().map(|steer| Candidate {
                agent: steer.agent.clone(),
                target: steer.target,
                id: steer.id,
                input: steer.input.clone(),
            });
            if queue.is_empty() {
                waiting.remove(&conversation);
            }
            candidate
        };
        for steer in discarded {
            steer.cancel();
        }
        candidate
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

fn stopped(stops: &mut Stops, agent: &AgentId) -> bool {
    if !stops.conversation.is_empty() {
        return true;
    }
    loop {
        match stops.agent.try_recv() {
            Ok(stopped) if stopped == *agent => return true,
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Empty) => return false,
            Err(
                broadcast::error::TryRecvError::Closed | broadcast::error::TryRecvError::Lagged(_),
            ) => return true,
        }
    }
}

/// Discards stopped steers (`RunCancelled` + `Done`), commits remaining steers to the turn, then pops and returns
/// those committed for the caller to acknowledge once queued on the engine.
pub async fn take(
    services: &Services,
    turn: &Turn,
    timezone: &str,
) -> Result<Vec<(Steer, Words)>, Failure> {
    let mut discarded = Vec::new();
    let taken: Vec<(String, Input, Target)> = {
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
            .map(|s| (opening(&s.agent, s.id), s.input.clone(), s.target))
            .collect();
        if kept.is_empty() {
            waiting.remove(&turn.conversation);
        } else {
            *queue = kept;
        }
        taken
    };
    for steer in discarded {
        steer.cancel();
    }
    if taken.is_empty() {
        return Ok(Vec::new());
    }
    let stored = turn
        .scoped(&services.store, async |tx| {
            let mut stored = Vec::new();
            for (message, input, target) in &taken {
                let is_goal =
                    target.direct_goal.is_some() || matches!(turn.mode, Mode::Goal { .. });
                let content = if is_goal {
                    match crate::goals::session::receive_steer(
                        tx,
                        turn,
                        message,
                        input,
                        timezone,
                        target.item,
                        target.direct_goal,
                    )
                    .await?
                    {
                        Some(content) => content,
                        None => {
                            stored.push(None);
                            continue;
                        }
                    }
                } else {
                    insert_message(
                        tx,
                        turn,
                        message,
                        timezone,
                        Said::Owner(input),
                        pointing(target.item),
                    )
                    .await?
                };
                let own = model::text(&content, input.images().len());
                let text = match input.outside() {
                    Some(block) => format!("{own}\n\n{block}"),
                    None => own.to_owned(),
                };
                stored.push(Some(Words {
                    text,
                    images: input.images().to_vec(),
                }));
            }
            Ok(stored)
        })
        .await;
    match stored {
        Ok(stored) => {
            let mut committed = Vec::new();
            for words in stored {
                let steer = services
                    .steers
                    .pop(turn.conversation)
                    .expect("only the conversation's task takes its steers");
                if let Some(words) = words {
                    committed.push((steer, words));
                } else {
                    steer.unavailable();
                }
            }
            Ok(committed)
        }
        Err(error) => {
            let failure = Failure::store(error);
            for _ in &taken {
                let steer = services
                    .steers
                    .pop(turn.conversation)
                    .expect("only the conversation's task takes its steers");
                steer.fail(failure.clone());
            }
            Err(failure)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use tokio::sync::{Notify, broadcast, mpsc};
    use uuid::Uuid;

    use super::{Outcome, Steer, Steers, take};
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
            background: crate::talk::background::Background::default(),
            briefing: crate::memory::briefing::Options::default(),
            embed: magpie.embedding(),
            forge: None,
            home: PathBuf::new(),
            learned_findings: false,
            mcp_oauth: None,
            model: magpie,
            presend: std::sync::Arc::new(crate::talk::presend::Disabled),
            refine: Notify::new(),
            running: Running::default(),
            secrets: None,
            shells: Shells::default(),
            steers: Steers::default(),
            store: Store::unconnected(),
            summary_claims: crate::memory::refine::summary::Claims::default(),
            tool_limit: Duration::from_secs(1),
            world_state: std::sync::Arc::new(crate::world::context::Disabled),
        }
    }

    fn turn(agent: &AgentId, conversation: Uuid) -> Turn {
        let id = Uuid::new_v4();
        Turn {
            agent: agent.clone(),
            conversation,
            id,
            message: opening(agent, id),
            reset_for: None,
            content: "Hello.".to_owned(),
            routine: false,
            mode: crate::talk::Mode::App,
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
        let steer = Steer::new(
            agent.clone(),
            Target {
                conversation: Some(conversation),
                item: None,
                direct_goal: None,
                clarification: false,
            },
            id,
            Input::from_words(Client::Web, words),
            frames,
            super::Stops {
                agent: stops,
                conversation: broadcast::channel(1).1,
            },
        );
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
    async fn failed_steer_insert_discards_steer_and_notifies_waiters() {
        let services = services();
        let (alpha, conv) = (AgentId::new("alpha"), Uuid::new_v4());
        let turn = turn(&alpha, conv);

        let (stopped_tx, _) = broadcast::channel(4);
        let (stopped, stopped_id, mut rx_stopped) =
            mk_steer(&alpha, conv, "stopped", stopped_tx.subscribe());
        let stopped_uuid = stopped.id;
        stopped_tx.send(alpha.clone()).unwrap();

        let (other_tx, _) = broadcast::channel(4);
        let (active, _, mut rx_active) =
            mk_steer(&alpha, conv, "still active", other_tx.subscribe());
        let active_uuid = active.id;
        other_tx.send(AgentId::new("beta")).unwrap();

        services.steers.push(conv, stopped);
        services.steers.push(conv, active);

        let mut stopped_wait = services.steers.pending(stopped_uuid).unwrap().outcome;
        let mut active_wait = services.steers.pending(active_uuid).unwrap().outcome;

        let Err(error) = take(&services, &turn, "UTC").await else {
            panic!("active steer reaches the unconnected store");
        };
        assert_eq!(error.cause, Cause::Store);
        assert_cancelled(&mut rx_stopped, &stopped_id);
        assert!(matches!(
            rx_active.try_recv(),
            Ok(Frame::Error(failure)) if failure.cause == Cause::Store
        ));
        assert!(matches!(rx_active.try_recv(), Ok(Frame::Done)));
        assert!(matches!(
            rx_active.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(matches!(
            *stopped_wait.borrow_and_update(),
            Outcome::Cancelled
        ));
        assert!(matches!(
            *active_wait.borrow_and_update(),
            Outcome::Failed(ref failure) if failure.cause == Cause::Store
        ));
        assert!(services.steers.pop(conv).is_none());
    }
}
