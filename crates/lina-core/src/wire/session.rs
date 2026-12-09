//! One session with the engine as a state machine. It takes the frames the engine wrote, what the core wants said, and
//! the end of the engine's output and of the two deadlines, and answers each with what to do: a frame to send, an event
//! for the caller, a deadline to run, or the end. It does no I/O and reads no clock, so the pump is a loop around it.

use std::cmp::Reverse;
use std::collections::{BTreeSet, VecDeque};
use std::mem;

use crate::redact;

use super::frame::{
    Ask, Body, Broken, Call, FromEngine, Open, Outcome, Read, Settled, ToEngine, Usage, VERSION,
    Verdict, When, Words,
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
    Rewrite {
        from: u64,
        lines: Vec<String>,
        size: u64,
    },
    ToolCall(Call),
    Ask(Ask),
    Piece {
        answer: String,
        text: String,
    },
    Usage(Usage),
    Read(Read),
    /// How the engine's turn ended, and how many `say` frames it took up.
    Settled {
        says: u32,
        outcome: Outcome,
    },
    Held,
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
    /// The session's size after a `rewrite` was not the one the engine named, or `from` was beyond its lines. The
    /// caller that keeps the lines ends the session with it.
    Size,
    /// The lines could not be kept. The caller that keeps them ends the session with it.
    Store,
    /// The caller ends the session to open it again on other lines. The engine is killed where it stands and records no
    /// exit, as after a crash, so the one opened next finds the turn unfinished and can go on with it.
    Reopened,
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
            Self::Size => "size",
            Self::Store => "store",
            Self::Reopened => "reopened",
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
        open: Box<Open>,
        /// The stored lines of a session that is reopened.
        lines: Vec<String>,
        /// The `say` and `retry` frames, in order.
        said: Vec<ToEngine>,
    },
    Open,
    Ended,
}

/// The `say` and `stop` frames the engine has not settled, in the order they were sent. A `say` and a `settled` can
/// pass each other in the pipes, so the last `settled` does not say whether a turn runs: this count does. The engine
/// reads the frames in this order and each `settled` counts the says it read, so settling takes from the front.
#[derive(Default)]
struct Unsettled {
    /// For each `stop` that may still be on its way or ignored: how many says sent before it are not settled.
    stops: VecDeque<u32>,
    /// The says sent after the last `stop`.
    says: u32,
}

impl Unsettled {
    fn idle(&self) -> bool {
        self.stops.is_empty() && self.says == 0
    }

    fn say(&mut self) {
        self.says += 1;
    }

    /// Whether a `stop` has anything to end: a say sent since the last one.
    fn stop(&mut self) -> bool {
        if self.says == 0 {
            return false;
        }
        self.stops.push_back(mem::take(&mut self.says));
        true
    }

    /// Takes `says` from the front. True when that settled every say before a `stop`, which is then done with.
    fn settle(&mut self, mut says: u32) -> bool {
        let mut stopped = false;
        while let Some(before) = self.stops.front_mut() {
            let taken = says.min(*before);
            *before -= taken;
            says -= taken;
            if *before > 0 {
                return stopped;
            }
            self.stops.pop_front();
            stopped = true;
        }
        self.says = self.says.saturating_sub(says);
        stopped
    }
}

/// What the model reads of a result of the engine's own tools: each value the session's commands were given masked, as
/// the core's own terminal masks them, then the text as the core's own read of a file shows it. A result can be a range
/// of lines or the head and tail of a long output, so a private key block it cuts at either end is masked too.
fn masked(given: &[String], text: &str) -> String {
    let whole = redact::exact(given, text);
    redact::file_content(&redact::cut_key_blocks(&cut_given(given, whole)), false)
}

/// What the engine marks the end of a line it cut at its column cap with: the bytes after it are dropped.
const COLUMN_CUT: &str = "\u{2026}";

/// `text` with the start of a given value that a line cut at the engine's column cap ends with masked too: the cap
/// keeps the line's first bytes, so a value that crossed it shows only its start, which the exact mask does not match.
/// A start counts whatever stands before it, a letter or digit included, since a value glued to a word shows its start
/// there as well. The cost: a start of one or two characters is masked wherever a line was cut right after those
/// characters, which only replaces a few characters at the end of a cut line. The engine cuts on a character boundary
/// and drops a character it would split, so a start always ends at one.
fn cut_given(given: &[String], mut text: String) -> String {
    for value in given {
        let ends: Vec<usize> = value.char_indices().skip(1).map(|(end, _)| end).collect();
        // Longest first, so a shorter start that the longer one holds does not leave its rest.
        for start in ends.iter().rev().map(|&end| &value[..end]) {
            text = text.replace(
                &format!("{start}{COLUMN_CUT}"),
                &format!("{}{COLUMN_CUT}", redact::SECRET),
            );
        }
    }
    text
}

pub struct Session {
    phase: Phase,
    unsettled: Unsettled,
    /// The ids of the `tool_call` and `ask` frames that have no answer yet: nothing else is ever answered.
    calls: BTreeSet<String>,
    asks: BTreeSet<String>,
    /// The values of `open`'s env, longest first, so a value that holds another is masked whole.
    given: Vec<String>,
}

impl Session {
    /// `lines` are the stored lines of a session that is reopened, in order; a new session has none.
    pub fn start(open: Open, lines: Vec<String>) -> (Self, Vec<Act>) {
        let mut given: Vec<String> = open.env.0.values().cloned().collect();
        given.sort_by_key(|value| Reverse(value.len()));
        let session = Self {
            phase: Phase::Starting {
                open: Box::new(open),
                lines,
                said: Vec::new(),
            },
            unsettled: Unsettled::default(),
            calls: BTreeSet::new(),
            asks: BTreeSet::new(),
            given,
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
            FromEngine::Rewrite { from, lines, size } => {
                vec![Act::Emit(Event::Rewrite { from, lines, size })]
            }
            FromEngine::Piece { answer, text } => vec![Act::Emit(Event::Piece { answer, text })],
            FromEngine::Usage(usage) => vec![Act::Emit(Event::Usage(usage))],
            FromEngine::Read(mut read) => {
                // What a tool read is kept as a source: a file a command wrote a given value into holds it.
                read.source = redact::exact(&self.given, &read.source);
                if let Body::Text { text } = &mut read.body {
                    *text = redact::exact(&self.given, text);
                }
                vec![Act::Emit(Event::Read(read))]
            }
            FromEngine::Held => vec![Act::Emit(Event::Held)],
            FromEngine::ToolCall(call) => {
                self.calls.insert(call.id.clone());
                vec![Act::Emit(Event::ToolCall(call))]
            }
            FromEngine::Ask(ask) => {
                self.asks.insert(ask.id.clone());
                vec![Act::Emit(Event::Ask(ask))]
            }
            // Answered here and not by the caller, so no session of the engine runs without the redaction.
            FromEngine::Mask { id, texts } => vec![Act::Send(ToEngine::Masked {
                id,
                texts: texts.iter().map(|text| masked(&self.given, text)).collect(),
            })],
            FromEngine::Settled(Settled { says, outcome }) => {
                self.calls.clear();
                self.asks.clear();
                let mut acts = Vec::new();
                if self.unsettled.settle(says) {
                    // The next stop, if one is still open, has its own time from here.
                    acts.push(if self.unsettled.stops.is_empty() {
                        Act::Disarm
                    } else {
                        Act::Arm(Timer::Stop)
                    });
                }
                acts.push(Act::Emit(Event::Settled { says, outcome }));
                acts
            }
        }
    }

    fn hello(&mut self, version: u32) -> Vec<Act> {
        match mem::replace(&mut self.phase, Phase::Open) {
            Phase::Starting { open, lines, said } if version == VERSION => {
                let mut acts = vec![Act::Disarm];
                acts.extend(
                    lines
                        .into_iter()
                        .map(|line| Act::Send(ToEngine::Line { line })),
                );
                acts.push(Act::Send(ToEngine::Open {
                    version: VERSION,
                    open: *open,
                }));
                for frame in said {
                    self.unsettled.say();
                    acts.push(Act::Send(frame));
                }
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

    pub fn say(&mut self, words: impl Into<Words>, when: When, notes: Option<String>) -> Vec<Act> {
        self.turn(say(words.into(), when, notes))
    }

    /// Runs the turn that settled failed again, or in a reopened session the turn its stored lines end in. With
    /// `images` `false`, with no image part in this or any later request of the session.
    pub fn retry(&mut self, images: Option<bool>) -> Vec<Act> {
        self.turn(ToEngine::Retry { images })
    }

    /// Sends a frame that is a turn to come, a `say` or a `retry`: it is counted, so a `stop` reaches it and has its
    /// deadline.
    fn turn(&mut self, frame: ToEngine) -> Vec<Act> {
        match &mut self.phase {
            Phase::Ended => Vec::new(),
            Phase::Starting { said, .. } => {
                said.push(frame);
                Vec::new()
            }
            Phase::Open => {
                self.unsettled.say();
                vec![Act::Send(frame)]
            }
        }
    }

    /// Asks the turn that runs to wait before its next model request. Before `hello` no turn runs.
    pub fn hold(&mut self) -> Vec<Act> {
        match self.phase {
            Phase::Open => vec![Act::Send(ToEngine::Hold)],
            Phase::Starting { .. } | Phase::Ended => Vec::new(),
        }
    }

    /// Ends the turn that runs. Before `hello` it takes back what was said, since no turn has started yet, and
    /// settles it here: the engine never hears of it, and the caller waits for a `settled`. A stop with no say sent
    /// since the last one has nothing to end and sends nothing.
    pub fn stop(&mut self) -> Vec<Act> {
        match &mut self.phase {
            Phase::Starting { said, .. } if !said.is_empty() => {
                let says = u32::try_from(mem::take(said).len()).unwrap_or(u32::MAX);
                vec![Act::Emit(Event::Settled {
                    says,
                    outcome: Outcome::Stopped,
                })]
            }
            Phase::Open if self.unsettled.stop() => {
                let mut acts = vec![Act::Send(ToEngine::Stop)];
                // A stop that is already open keeps its time; this one gets its own once that one is done with.
                if self.unsettled.stops.len() == 1 {
                    acts.push(Act::Arm(Timer::Stop));
                }
                acts
            }
            Phase::Starting { .. } | Phase::Open | Phase::Ended => Vec::new(),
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
            Phase::Open if self.unsettled.idle() => self.end(End::Closed),
            Phase::Open => self.end(End::Exited),
        }
    }

    /// The caller ends the session with an error of its own, as the one that keeps the lines does.
    pub fn fail(&mut self, end: End) -> Vec<Act> {
        match self.phase {
            Phase::Ended => Vec::new(),
            _ => self.end(end),
        }
    }

    /// The caller is gone: the session ends the way an idle one does.
    pub fn hang_up(&mut self) -> Vec<Act> {
        match self.phase {
            Phase::Ended => Vec::new(),
            _ => self.end(End::Closed),
        }
    }

    /// The deadline ran out. One that no longer runs, because what it waited for came, changes nothing.
    pub fn expired(&mut self, timer: Timer) -> Vec<Act> {
        match (&self.phase, timer) {
            (Phase::Starting { .. }, Timer::Start) => self.end(End::NoHello),
            (Phase::Open, Timer::Stop) if !self.unsettled.stops.is_empty() => {
                self.end(End::Unsettled)
            }
            _ => Vec::new(),
        }
    }
}

fn say(Words { text, images }: Words, when: When, notes: Option<String>) -> ToEngine {
    ToEngine::Say {
        text,
        images,
        when,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::frame::{CommandEnv, Effort};

    fn open() -> Open {
        Open {
            system_prompt: "p".to_owned(),
            tools: Vec::new(),
            models: Vec::new(),
            model: "m".to_owned(),
            effort: Effort::None,
            session: "conversation".to_owned(),
            mcp_servers: Vec::new(),
            tool_limit: 0,
            env: CommandEnv::default(),
            ended_lines: 0,
        }
    }

    fn call(id: &str) -> Call {
        Call {
            id: id.to_owned(),
            call: "call_1".to_owned(),
            tool: "t".to_owned(),
            arguments: Default::default(),
        }
    }

    #[test]
    fn a_say_before_hello_waits_and_goes_out_after_open() {
        let (mut session, _) = Session::start(open(), Vec::new());
        assert!(session.say("hi".to_owned(), When::Now, None).is_empty());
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
    fn a_retry_before_hello_waits_and_is_a_turn_to_come() {
        let (mut session, _) = Session::start(open(), vec!["stored".to_owned()]);
        assert!(session.retry(None).is_empty());
        let acts = session.frame(FromEngine::Hello { version: VERSION });
        assert!(matches!(
            acts[..],
            [
                Act::Disarm,
                Act::Send(ToEngine::Line { .. }),
                Act::Send(ToEngine::Open { .. }),
                Act::Send(ToEngine::Retry { images: None }),
            ]
        ));
        assert_eq!(session.stop().len(), 2, "the retry started a turn");
    }

    #[test]
    fn a_stop_before_hello_settles_what_was_said_and_sends_none_of_it() {
        let (mut session, _) = Session::start(open(), Vec::new());
        session.retry(None);
        session.say("more".to_owned(), When::Now, None);
        assert_eq!(
            session.stop(),
            vec![Act::Emit(Event::Settled {
                says: 2,
                outcome: Outcome::Stopped,
            })]
        );
        assert_eq!(
            session.frame(FromEngine::Hello { version: VERSION }).len(),
            2,
            "no more than the disarm and the open"
        );
        assert!(session.stop().is_empty());
    }

    #[test]
    fn a_say_that_crossed_a_settled_still_has_a_turn_to_stop() {
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        session.say("one".to_owned(), When::Now, None);
        session.say("two".to_owned(), When::After, None);
        // The engine settled the first turn before it read the second say.
        session.frame(FromEngine::Settled(Settled {
            says: 1,
            outcome: Outcome::Completed,
        }));
        assert_eq!(session.stop().len(), 2, "the second say runs a turn");
        session.frame(FromEngine::Settled(Settled {
            says: 1,
            outcome: Outcome::Stopped,
        }));
        assert!(session.stop().is_empty());
    }

    fn settled(says: u32, outcome: Outcome) -> FromEngine {
        FromEngine::Settled(Settled { says, outcome })
    }

    #[test]
    fn the_stop_deadline_runs_until_the_says_before_the_stop_are_counted() {
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        session.say("one".to_owned(), When::Now, None);
        session.say("two".to_owned(), When::Now, None);
        session.stop();
        // The engine settled the first turn before it read the second say and the stop.
        let acts = session.frame(settled(1, Outcome::Completed));
        assert!(!acts.contains(&Act::Disarm));
        assert_eq!(
            session.expired(Timer::Stop),
            vec![Act::End(End::Unsettled)],
            "an engine that ignores the stop is still ended"
        );

        // A say sent after the stop is a turn of its own, which the stop deadline does not end.
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        session.say("one".to_owned(), When::Now, None);
        session.stop();
        session.say("two".to_owned(), When::Now, None);
        let acts = session.frame(settled(1, Outcome::Stopped));
        assert!(acts.contains(&Act::Disarm));
        assert!(session.expired(Timer::Stop).is_empty());
        assert_eq!(session.stop().len(), 2, "the second say runs a turn");
    }

    #[test]
    fn a_second_stop_reaches_the_say_sent_after_the_first_and_has_its_own_time() {
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        session.say("one".to_owned(), When::Now, None);
        session.stop();
        session.say("two".to_owned(), When::Now, None);
        assert_eq!(session.stop(), vec![Act::Send(ToEngine::Stop)]);
        assert!(session.stop().is_empty(), "nothing was said since");
        let acts = session.frame(settled(1, Outcome::Stopped));
        assert!(acts.contains(&Act::Arm(Timer::Stop)));
        assert_eq!(session.expired(Timer::Stop), vec![Act::End(End::Unsettled)]);
    }

    #[test]
    fn a_mask_is_answered_with_each_text_redacted_in_its_order() {
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        let url = "db postgres://reader:synthetic-pass@db.example/app";
        let acts = session.frame(FromEngine::Mask {
            id: "m1".to_owned(),
            texts: vec!["plain".to_owned(), url.to_owned()],
        });
        assert_eq!(
            acts,
            vec![Act::Send(ToEngine::Masked {
                id: "m1".to_owned(),
                texts: vec![
                    "plain".to_owned(),
                    "db postgres://reader:***@db.example/app".to_owned()
                ],
            })]
        );
    }

    #[test]
    fn a_mask_hides_each_value_the_sessions_commands_were_given() {
        let mut opened = open();
        opened.env =
            CommandEnv([("DEPLOY_TOKEN".to_owned(), "invented-token-77".to_owned())].into());
        let (mut session, _) = Session::start(opened, Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        let acts = session.frame(FromEngine::Mask {
            id: "m1".to_owned(),
            texts: vec!["token invented-token-77 set".to_owned()],
        });
        assert_eq!(
            acts,
            vec![Act::Send(ToEngine::Masked {
                id: "m1".to_owned(),
                texts: vec![format!("token {} set", redact::SECRET)],
            })]
        );
    }

    #[test]
    fn the_start_of_a_given_value_a_line_cut_at_the_column_cap_shows_is_masked() {
        let given = ["invented-token-77".to_owned()];
        assert_eq!(
            masked(&given, "x=invented-to\u{2026}\nplan\u{2026}"),
            format!("x={}\u{2026}\nplan\u{2026}", redact::SECRET)
        );
    }

    #[test]
    fn a_cut_value_is_masked_whatever_stands_before_it() {
        let given = ["invented-token-77".to_owned()];
        let mask = format!("{}\u{2026}", redact::SECRET);
        for before in ["", "x ", "abc", "123", "x=", "\u{e9}"] {
            assert_eq!(
                masked(&given, &format!("{before}invented-to\u{2026}")),
                format!("{before}{mask}"),
                "before {before:?}"
            );
        }
        // A start of one character, and the longest start first so no rest of a longer one stays.
        assert_eq!(
            masked(&given, "ai\u{2026} an\u{2026}"),
            format!("a{mask} an\u{2026}")
        );
        assert_eq!(masked(&given, "invented-token-7\u{2026}"), mask);
    }

    #[test]
    fn a_value_of_multibyte_characters_cut_after_a_character_is_masked() {
        let given = ["\u{c9}t\u{e9}-secret-\u{4e16}\u{754c}".to_owned()];
        assert_eq!(
            masked(&given, "ab\u{c9}t\u{e9}-secret-\u{4e16}\u{2026}"),
            format!("ab{}\u{2026}", redact::SECRET)
        );
        // The engine drops a character it would split, so the line ends after the one before it.
        assert_eq!(
            masked(&given, "xx\u{c9}\u{2026}"),
            format!("xx{}\u{2026}", redact::SECRET)
        );
    }

    #[test]
    fn a_frame_before_hello_and_a_second_hello_are_out_of_order() {
        let (mut session, _) = Session::start(open(), Vec::new());
        assert_eq!(
            session.frame(FromEngine::ToolCall(call("c1"))),
            vec![Act::End(End::OutOfOrder)]
        );
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        assert_eq!(
            session.frame(FromEngine::Hello { version: VERSION }),
            vec![Act::End(End::OutOfOrder)]
        );
    }

    #[test]
    fn an_answer_goes_out_once_and_only_for_an_open_id() {
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        assert!(
            session
                .tool_result("c1".to_owned(), "x".to_owned(), false)
                .is_empty()
        );
        session.frame(FromEngine::ToolCall(call("c1")));
        session.frame(FromEngine::Ask(Ask {
            id: "a1".to_owned(),
            call: "call_2".to_owned(),
            tool: "t".to_owned(),
            arguments: Default::default(),
            tier: crate::wire::frame::Tier::Read,
            targets: None,
            server: None,
        }));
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
        let (mut session, _) = Session::start(open(), Vec::new());
        session.frame(FromEngine::Hello { version: VERSION });
        assert!(session.stop().is_empty());
        assert_eq!(session.hang_up(), vec![Act::End(End::Closed)]);
        assert!(
            session
                .frame(FromEngine::Hello { version: VERSION })
                .is_empty()
        );
        assert!(session.say("hi".to_owned(), When::Now, None).is_empty());
        assert!(session.output_closed().is_empty());
    }
}
