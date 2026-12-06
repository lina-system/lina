//! One session with the engine as a state machine. It takes the frames the engine wrote, what the core wants said, and
//! the end of the engine's output and of the two deadlines, and answers each with what to do: a frame to send, an event
//! for the caller, a deadline to run, or the end. It does no I/O and reads no clock, so the pump is a loop around it.

use std::collections::BTreeSet;
use std::mem;

use super::frame::{
    Broken, Call, FromEngine, Open, Outcome, Read, ToEngine, Usage, VERSION, Verdict, When,
};

/// The two deadlines of a session. The pump knows how long each one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// From the start until `hello`.
    Start,
    /// From `stop` until `settled`.
    Stop,
}

/// What the caller of the session sees of the engine's frames.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Line(String),
    ToolCall(Call),
    Ask(Call),
    Piece(String),
    Usage(Usage),
    Read(Read),
    Settled(Outcome),
}

/// How a session ended: the normal end, or one of the named errors of the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The engine's output ended while it was idle, or the core hung up.
    Closed,
    Malformed,
    UnknownFrame,
    Version,
    OutOfOrder,
    NoHello,
    Exited,
    Unsettled,
    Engine {
        name: String,
        message: String,
    },
}

impl End {
    /// The name the contract gives the end.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Malformed => "malformed",
            Self::UnknownFrame => "unknown_frame",
            Self::Version => "version",
            Self::OutOfOrder => "out_of_order",
            Self::NoHello => "no_hello",
            Self::Exited => "exited",
            Self::Unsettled => "unsettled",
            Self::Engine { .. } => "engine",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Act {
    Send(ToEngine),
    Emit(Event),
    /// Run this deadline from now, in place of the one that runs.
    Arm(Timer),
    Disarm,
    End(End),
}

enum Phase {
    /// Waits for `hello`, holding what is sent once it comes.
    Starting {
        open: Open,
        said: Vec<(String, When)>,
    },
    Idle,
    Turn,
    /// `stop` was sent and `settled` has not come.
    Stopping,
    Ended,
}

pub struct Session {
    phase: Phase,
    /// The ids of the `tool_call` and `ask` frames that have no answer yet: nothing else is ever answered.
    calls: BTreeSet<String>,
    asks: BTreeSet<String>,
}

impl Session {
    pub fn start(open: Open) -> (Self, Vec<Act>) {
        let session = Self {
            phase: Phase::Starting {
                open,
                said: Vec::new(),
            },
            calls: BTreeSet::new(),
            asks: BTreeSet::new(),
        };
        (session, vec![Act::Arm(Timer::Start)])
    }

    fn end(&mut self, end: End) -> Vec<Act> {
        self.phase = Phase::Ended;
        self.calls.clear();
        self.asks.clear();
        vec![Act::End(end)]
    }

    pub fn frame(&mut self, frame: FromEngine) -> Vec<Act> {
        if matches!(self.phase, Phase::Ended) {
            return Vec::new();
        }
        match frame {
            FromEngine::Error { name, message } => self.end(End::Engine { name, message }),
            FromEngine::Hello { version } => self.hello(version),
            _ if matches!(self.phase, Phase::Starting { .. }) => self.end(End::OutOfOrder),
            FromEngine::Line { line } => vec![Act::Emit(Event::Line(line))],
            FromEngine::Piece { text } => vec![Act::Emit(Event::Piece(text))],
            FromEngine::Usage(usage) => vec![Act::Emit(Event::Usage(usage))],
            FromEngine::Read(read) => vec![Act::Emit(Event::Read(read))],
            FromEngine::ToolCall(call) => {
                self.calls.insert(call.id.clone());
                vec![Act::Emit(Event::ToolCall(call))]
            }
            FromEngine::Ask(call) => {
                self.asks.insert(call.id.clone());
                vec![Act::Emit(Event::Ask(call))]
            }
            FromEngine::Settled(outcome) => {
                self.calls.clear();
                self.asks.clear();
                let stopping = mem::replace(&mut self.phase, Phase::Idle);
                let mut acts = Vec::new();
                if matches!(stopping, Phase::Stopping) {
                    acts.push(Act::Disarm);
                }
                acts.push(Act::Emit(Event::Settled(outcome)));
                acts
            }
        }
    }

    fn hello(&mut self, version: u32) -> Vec<Act> {
        match mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Starting { open, said } if version == VERSION => {
                if !said.is_empty() {
                    self.phase = Phase::Turn;
                }
                let mut acts = vec![
                    Act::Disarm,
                    Act::Send(ToEngine::Open {
                        version: VERSION,
                        open,
                    }),
                ];
                acts.extend(
                    said.into_iter()
                        .map(|(text, when)| Act::Send(ToEngine::Say { text, when })),
                );
                acts
            }
            Phase::Starting { .. } => self.end(End::Version),
            _ => self.end(End::OutOfOrder),
        }
    }

    /// A line the engine wrote that is no frame.
    pub fn broken(&mut self, broken: &Broken) -> Vec<Act> {
        if matches!(self.phase, Phase::Ended) {
            return Vec::new();
        }
        self.end(match broken {
            Broken::Malformed(_) | Broken::Oversize => End::Malformed,
            Broken::UnknownFrame(_) => End::UnknownFrame,
        })
    }

    pub fn say(&mut self, text: String, when: When) -> Vec<Act> {
        match &mut self.phase {
            Phase::Ended => Vec::new(),
            Phase::Starting { said, .. } => {
                said.push((text, when));
                Vec::new()
            }
            Phase::Idle | Phase::Turn | Phase::Stopping => {
                if matches!(self.phase, Phase::Idle) {
                    self.phase = Phase::Turn;
                }
                vec![Act::Send(ToEngine::Say { text, when })]
            }
        }
    }

    /// Ends the turn that runs. Before `hello` it takes back what was said, since no turn has started yet.
    pub fn stop(&mut self) -> Vec<Act> {
        match &mut self.phase {
            Phase::Starting { said, .. } => {
                said.clear();
                Vec::new()
            }
            Phase::Turn => {
                self.phase = Phase::Stopping;
                vec![Act::Send(ToEngine::Stop), Act::Arm(Timer::Stop)]
            }
            Phase::Idle | Phase::Stopping | Phase::Ended => Vec::new(),
        }
    }

    pub fn tool_result(&mut self, id: String, text: String, is_error: bool) -> Vec<Act> {
        if !self.calls.remove(&id) {
            return Vec::new();
        }
        vec![Act::Send(ToEngine::ToolResult { id, text, is_error })]
    }

    pub fn verdict(&mut self, id: String, verdict: Verdict) -> Vec<Act> {
        if !self.asks.remove(&id) {
            return Vec::new();
        }
        vec![Act::Send(ToEngine::Verdict { id, verdict })]
    }

    /// The engine's output ended.
    pub fn output_closed(&mut self) -> Vec<Act> {
        match self.phase {
            Phase::Ended => Vec::new(),
            Phase::Starting { .. } => self.end(End::NoHello),
            Phase::Idle => self.end(End::Closed),
            Phase::Turn | Phase::Stopping => self.end(End::Exited),
        }
    }

    /// The caller is gone: the session ends the way an idle one does.
    pub fn hang_up(&mut self) -> Vec<Act> {
        match self.phase {
            Phase::Ended => Vec::new(),
            _ => self.end(End::Closed),
        }
    }

    /// The deadline ran out. One that no longer runs, because its phase passed, changes nothing.
    pub fn expired(&mut self, timer: Timer) -> Vec<Act> {
        match (&self.phase, timer) {
            (Phase::Starting { .. }, Timer::Start) => self.end(End::NoHello),
            (Phase::Stopping, Timer::Stop) => self.end(End::Unsettled),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> Open {
        Open {
            system_prompt: "p".to_owned(),
            tools: Vec::new(),
            models: Vec::new(),
            model: "m".to_owned(),
        }
    }

    fn call(id: &str) -> Call {
        Call {
            id: id.to_owned(),
            tool: "t".to_owned(),
            arguments: Default::default(),
        }
    }

    #[test]
    fn a_say_before_hello_waits_and_goes_out_after_open() {
        let (mut session, _) = Session::start(open());
        assert!(session.say("hi".to_owned(), When::Now).is_empty());
        let acts = session.frame(FromEngine::Hello { version: VERSION });
        let sent: Vec<_> = acts
            .iter()
            .filter_map(|act| match act {
                Act::Send(frame) => Some(frame),
                _ => None,
            })
            .collect();
        assert!(matches!(sent[0], ToEngine::Open { .. }));
        assert!(matches!(sent[1], ToEngine::Say { .. }));
        assert_eq!(session.stop().len(), 2, "the say started a turn");
    }

    #[test]
    fn an_answer_goes_out_once_and_only_for_an_open_id() {
        let (mut session, _) = Session::start(open());
        session.frame(FromEngine::Hello { version: VERSION });
        assert!(
            session
                .tool_result("c1".to_owned(), "x".to_owned(), false)
                .is_empty()
        );
        session.frame(FromEngine::ToolCall(call("c1")));
        session.frame(FromEngine::Ask(call("a1")));
        assert_eq!(
            session
                .tool_result("c1".to_owned(), "x".to_owned(), false)
                .len(),
            1
        );
        assert!(
            session
                .tool_result("c1".to_owned(), "x".to_owned(), false)
                .is_empty()
        );
        assert!(session.verdict("c1".to_owned(), Verdict::Allow).is_empty());
        assert_eq!(session.verdict("a1".to_owned(), Verdict::Allow).len(), 1);
    }

    #[test]
    fn a_stop_with_no_turn_sends_nothing_and_an_ended_session_stays_ended() {
        let (mut session, _) = Session::start(open());
        session.frame(FromEngine::Hello { version: VERSION });
        assert!(session.stop().is_empty());
        assert_eq!(session.hang_up(), vec![Act::End(End::Closed)]);
        assert!(
            session
                .frame(FromEngine::Hello { version: VERSION })
                .is_empty()
        );
        assert!(session.say("hi".to_owned(), When::Now).is_empty());
        assert!(session.output_closed().is_empty());
    }
}
