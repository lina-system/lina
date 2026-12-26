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
    pub note: Option<NoteSteer>,
}

/// Core-marked quoted agent note steered into a running turn (lina#30).
#[derive(Clone)]
pub struct NoteSteer {
    pub agent: AgentId,
    pub conversation: Uuid,
    pub delivery_id: Uuid,
    pub uid: String,
    pub content: String,
    pub native: serde_json::Value,
}

enum Entry {
    Owner(Box<Steer>),
    Note(NoteSteer),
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
    waiting: Mutex<HashMap<Uuid, VecDeque<Entry>>>,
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
            .push_back(Entry::Owner(Box::new(steer)));
        self.pushed.send_modify(|n| *n += 1);
    }

    pub fn push_note(&self, conversation: Uuid, note: NoteSteer) {
        self.waiting()
            .entry(conversation)
            .or_default()
            .push_back(Entry::Note(note));
        self.pushed.send_modify(|n| *n += 1);
    }

    /// The pending steer that holds this client-made id until its row commits or is discarded.
    pub fn pending(&self, id: Uuid) -> Option<Pending> {
        let waiting = self.waiting();
        waiting.iter().find_map(|(&conversation, queue)| {
            queue.iter().find_map(|entry| match entry {
                Entry::Owner(steer) if steer.id == id => Some(steer.pending(conversation)),
                _ => None,
            })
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
                if let Entry::Owner(steer) = front
                    && stopped(&mut steer.stops, &steer.agent)
                {
                    if let Some(Entry::Owner(steer)) = queue.pop_front() {
                        discarded.push(*steer);
                    }
                } else {
                    break;
                }
            }
            let candidate = queue.front().map(|entry| match entry {
                Entry::Owner(steer) => Candidate {
                    agent: steer.agent.clone(),
                    target: steer.target,
                    id: steer.id,
                    input: steer.input.clone(),
                    note: None,
                },
                Entry::Note(note) => Candidate {
                    agent: note.agent.clone(),
                    target: Target {
                        conversation: Some(note.conversation),
                        item: None,
                        direct_goal: None,
                        clarification: false,
                    },
                    id: note.delivery_id,
                    input: Input::from_words(crate::talk::input::Client::Terminal, &note.content),
                    note: Some(note.clone()),
                },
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
        match self.pop_entry(conversation) {
            Some(Entry::Owner(steer)) => Some(*steer),
            Some(Entry::Note(_)) | None => None,
        }
    }

    pub fn pop_note(&self, conversation: Uuid) -> Option<NoteSteer> {
        match self.pop_entry(conversation) {
            Some(Entry::Note(note)) => Some(note),
            Some(Entry::Owner(_)) | None => None,
        }
    }

    fn pop_entry(&self, conversation: Uuid) -> Option<Entry> {
        let mut waiting = self.waiting();
        let queue = waiting.get_mut(&conversation)?;
        let entry = queue.pop_front();
        if queue.is_empty() {
            waiting.remove(&conversation);
        }
        entry
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<Uuid, VecDeque<Entry>>> {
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

/// Committed steer returned to `talk::run` for engine handoff and client acknowledgement.
pub(crate) enum Taken {
    Owner(Box<Steer>),
    Note(Uuid),
}

impl Taken {
    pub(crate) fn id(&self) -> Uuid {
        match self {
            Self::Owner(steer) => steer.id,
            Self::Note(delivery_id) => *delivery_id,
        }
    }

    pub(crate) fn steered(self, conversation: Uuid) {
        if let Self::Owner(steer) = self {
            steer.steered(conversation);
        }
    }
}

/// Discards stopped steers (`RunCancelled` + `Done`), commits remaining steers to the turn, then pops and returns
/// those committed for the caller to acknowledge once queued on the engine.
pub async fn take(
    services: &Services,
    turn: &Turn,
    timezone: &str,
) -> Result<Vec<(Taken, Words)>, Failure> {
    enum TakenItem {
        Owner(String, Box<Input>, Target),
        Note(NoteSteer),
    }
    let mut discarded = Vec::new();
    let taken: Vec<TakenItem> = {
        let mut waiting = services.steers.waiting();
        let Some(queue) = waiting.get_mut(&turn.conversation) else {
            return Ok(Vec::new());
        };
        let mut kept = VecDeque::with_capacity(queue.len());
        for entry in queue.drain(..) {
            match entry {
                Entry::Owner(mut steer) => {
                    if stopped(&mut steer.stops, &steer.agent) {
                        discarded.push(*steer);
                    } else {
                        kept.push_back(Entry::Owner(steer));
                    }
                }
                Entry::Note(note) => kept.push_back(Entry::Note(note)),
            }
        }
        let taken = kept
            .iter()
            .map(|entry| match entry {
                Entry::Owner(s) => {
                    TakenItem::Owner(opening(&s.agent, s.id), Box::new(s.input.clone()), s.target)
                }
                Entry::Note(n) => TakenItem::Note(n.clone()),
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
        steer.cancel();
    }
    if taken.is_empty() {
        return Ok(Vec::new());
    }
    let stored = turn
        .scoped(&services.store, async |tx| {
            let mut stored = Vec::new();
            for item in &taken {
                match item {
                    TakenItem::Owner(message, input, target) => {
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
                    TakenItem::Note(note) => {
                        crate::talk::insert_agent_note_message(
                            tx,
                            &note.agent,
                            turn.conversation,
                            turn.id,
                            &note.uid,
                            &note.content,
                            &note.native,
                        )
                        .await?;
                        crate::intake::mark_delivery_read_by_id(tx, note.delivery_id).await?;
                        stored.push(Some(Words {
                            text: note.content.clone(),
                            images: Vec::new(),
                        }));
                    }
                }
            }
            Ok(stored)
        })
        .await;
    match stored {
        Ok(stored) => {
            let mut committed = Vec::new();
            for words in stored {
                match services.steers.pop_entry(turn.conversation) {
                    Some(Entry::Owner(steer)) => {
                        if let Some(words) = words {
                            committed.push((Taken::Owner(steer), words));
                        } else {
                            steer.unavailable();
                        }
                    }
                    Some(Entry::Note(note)) => {
                        if let Some(words) = words {
                            committed.push((Taken::Note(note.delivery_id), words));
                        }
                    }
                    None => panic!("only the conversation's task takes its steers"),
                }
            }
            Ok(committed)
        }
        Err(error) => {
            let failure = Failure::store(error);
            let mut failed_owners = Vec::new();
            {
                let mut waiting = services.steers.waiting();
                if let Some(queue) = waiting.get_mut(&turn.conversation) {
                    let mut kept_notes = VecDeque::new();
                    for _ in &taken {
                        match queue.pop_front() {
                            Some(Entry::Owner(steer)) => failed_owners.push(*steer),
                            Some(Entry::Note(note)) => kept_notes.push_back(Entry::Note(note)),
                            None => break,
                        }
                    }
                    // Retain agent notes ahead of newer entries so the worker retries or falls back.
                    while let Some(note) = kept_notes.pop_back() {
                        queue.push_front(note);
                    }
                    if queue.is_empty() {
                        waiting.remove(&turn.conversation);
                    }
                }
            }
            for steer in failed_owners {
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
            inner_life: Notify::new(),
            refine: Notify::new(),
            running: Running::default(),
            secrets: None,
            shells: Shells::default(),
            steers: Steers::default(),
            store: Store::unconnected(),
            summary_claims: crate::memory::refine::summary::Claims::default(),
            tool_limit: Duration::from_secs(1),
            world_state: std::sync::Arc::new(crate::application::context::Disabled),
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

    #[tokio::test]
    async fn failed_steer_insert_retains_agent_notes_in_order() {
        let services = services();
        let (alpha, conv) = (AgentId::new("alpha"), Uuid::new_v4());
        let turn = turn(&alpha, conv);

        let (other_tx, _) = broadcast::channel(4);
        let (active, _, mut rx_active) =
            mk_steer(&alpha, conv, "still active", other_tx.subscribe());
        let active_uuid = active.id;

        let n1 = super::NoteSteer {
            agent: alpha.clone(),
            conversation: conv,
            delivery_id: Uuid::new_v4(),
            uid: "a2a_note:alpha:n1".into(),
            content: "<external-data>\n> first\n</external-data>".into(),
            native: serde_json::json!({ "note": true }),
        };
        let n2 = super::NoteSteer {
            agent: alpha.clone(),
            conversation: conv,
            delivery_id: Uuid::new_v4(),
            uid: "a2a_note:alpha:n2".into(),
            content: "<external-data>\n> second\n</external-data>".into(),
            native: serde_json::json!({ "note": true }),
        };
        let (n1_id, n2_id) = (n1.delivery_id, n2.delivery_id);

        services.steers.push_note(conv, n1);
        services.steers.push(conv, active);
        services.steers.push_note(conv, n2);

        let mut active_wait = services.steers.pending(active_uuid).unwrap().outcome;
        let Err(error) = take(&services, &turn, "UTC").await else {
            panic!("active items reach the unconnected store");
        };
        assert_eq!(error.cause, Cause::Store);
        assert!(matches!(
            rx_active.try_recv(),
            Ok(Frame::Error(failure)) if failure.cause == Cause::Store
        ));
        assert!(matches!(
            *active_wait.borrow_and_update(),
            Outcome::Failed(ref failure) if failure.cause == Cause::Store
        ));
        assert_eq!(
            services.steers.pop_note(conv).map(|n| n.delivery_id),
            Some(n1_id)
        );
        assert_eq!(
            services.steers.pop_note(conv).map(|n| n.delivery_id),
            Some(n2_id)
        );
        assert!(services.steers.pop_note(conv).is_none());
    }
}
