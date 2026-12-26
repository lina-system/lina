//! One session with the engine as a pure state machine (no I/O, no clock).

use std::cmp::Reverse;
use std::collections::{BTreeSet, VecDeque};
use std::mem;

use crate::permissions::redact;
use crate::quoted::{self, Quoted};

use super::frame::{
    Ask, BackgroundDelivered, BackgroundItem, Broken, Call, DetachTask, FromEngine, Hold,
    McpListed, Open, Outcome, Read, ReadFailed, ReportCard, Retry, Settled, Subagent,
    SubagentProgress, ToEngine, Unasked, Usage, VERSION, Verdict, When, Words,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[rustfmt::skip]
pub enum Timer { Start, Stop }

#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum Event {
    Noted { note_id: uuid::Uuid, outcome: super::frame::Admission },
    Steered { ack: uuid::Uuid },
    Line(String), Rewrite { from: u64, lines: Vec<String>, size: u64 }, ToolCall(Call), Ask(Ask), Unasked(Unasked),
    ReportCard(ReportCard),
    Piece { answer: String, text: String }, Usage(Usage), Read(Read), ReadFailed(ReadFailed), Settled { says: u32, outcome: Outcome }, Held,
    Subagent(Subagent), SubagentProgress(SubagentProgress), Retry(Retry), McpListed(McpListed), CommandDeclared { call: String },
    CommandStarted { call: String, until: Option<i64> },
    DetachTask(DetachTask),
    BackgroundDelivered(BackgroundDelivered),
    /// Placed by `talk::kept` as soon as the engine wrote a tool result's line, before that line is stored.
    Arrived { call: String, tool: String },
    /// Placed by `talk::kept` after [`super::pump::Handle::stop_to_sent`]: the events before it came before the stop
    /// and the ones after it after.
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[rustfmt::skip]
pub enum End {
    Closed, Malformed, UnknownFrame, Version, OutOfOrder, NoHello, Exited, Unsettled, Size, Store,
    /// Reopening on modified lines kills the engine without recording an exit so the next session sees the unfinished turn.
    Reopened,
    /// An engine that paused or settled is closed for the one that goes on with its turn. Closing spares what its shell
    /// started, and the exit it records then is not kept, for the reason of [`End::Reopened`].
    Replaced,
    Engine { name: String, message: String },
}

impl End {
    #[rustfmt::skip]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Closed => "closed", Self::Malformed => "malformed", Self::UnknownFrame => "unknown_frame",
            Self::Version => "version", Self::OutOfOrder => "out_of_order", Self::NoHello => "no_hello",
            Self::Exited => "exited", Self::Unsettled => "unsettled", Self::Size => "size",
            Self::Store => "store", Self::Reopened => "reopened", Self::Replaced => "replaced",
            Self::Engine { .. } => "engine",
        }
    }
}

#[derive(Debug, PartialEq)]
#[rustfmt::skip]
pub enum Act { Send(ToEngine), Emit(Event), Arm(Timer), Disarm, End(End) }

enum Phase {
    Starting {
        open: Box<Open>,
        lines: Vec<String>,
        said: Vec<ToEngine>,
        background_results: Vec<ToEngine>,
    },
    Open,
    Ended,
}

/// Unsettled `say` and `stop` frames in send order (`say` and `settled` can cross in the pipes).
#[derive(Default)]
struct Unsettled {
    stops: VecDeque<u32>,
    says: u32,
}

impl Unsettled {
    fn idle(&self) -> bool {
        self.stops.is_empty() && self.says == 0
    }
    fn stop(&mut self) -> bool {
        if self.says == 0 {
            return false;
        }
        self.stops.push_back(mem::take(&mut self.says));
        true
    }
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

/// Outside text reaches the model only inside the quoted block, every line marked (lina#575).
fn outside(source: &str, text: &str) -> String {
    let date = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
        .format("%Y-%m-%d")
        .to_string();
    let origin = match source {
        "web_search" => "a web search",
        s if s.starts_with("http://") || s.starts_with("https://") => "the web",
        _ => "a tool's answer",
    };
    quoted::block(&[Quoted {
        source,
        date: &date,
        origin,
        text,
    }])
}

fn masked(given: &[String], held: &redact::Held, text: &str) -> String {
    let whole = redact::exact(given, text);
    // The block's own markers first: what the file holds masks its marker lines too, and a cut body line matches none.
    let blocks = redact::cut_key_blocks(&cut_given(given, whole));
    redact::file_content(&held.mask(&blocks), false)
}

fn mask_engine_error(secrets: &[String], raw: &str) -> String {
    // Mask raw text first so secrets containing dropped control chars still match,
    // then strip dropped controls (keeping line ends and tabs for multi-line key blocks)
    // and mask again so a dropped control char cannot split a secret.
    let raw_masked = redact::exact(secrets, raw);
    let stripped = redact::strip_dropped_controls(&raw_masked);
    redact::exact(secrets, &stripped)
}

fn draft_text(given: &[String], text: &str) -> String {
    let mut secrets = redact::Exact::new(given.iter().map(String::as_str));
    let visible = secrets.push(text.replace('\0', "").as_bytes());
    redact::file_content(
        &redact::cut_key_blocks(&String::from_utf8_lossy(&visible)),
        true,
    )
}

/// What a stopped turn's call, ask or background task is refused with.
pub(crate) const STOPPED: &str = "The turn was stopped.";

const COLUMN_CUT: &str = "\u{2026}";

/// Mask prefixes of `given` truncated at the engine's column cap (ellipsis `…`), longest prefix first.
fn cut_given(given: &[String], mut text: String) -> String {
    for value in given {
        let ends: Vec<usize> = value.char_indices().skip(1).map(|(end, _)| end).collect();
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
    calls: BTreeSet<String>,
    asks: BTreeSet<String>,
    detaches: BTreeSet<String>,
    secrets: Vec<String>,
    /// The next say or retry may end its turn with no words ([`Self::may_end_empty`]).
    empty_ok: bool,
}

impl Session {
    #[rustfmt::skip]
    pub fn start(open: Open, lines: Vec<String>) -> (Self, Vec<Act>) {
        let mut given: Vec<String> = open.env.0.values().cloned().collect();
        given.extend(super::servers::connector_secrets(&open.mcp_servers));
        given.sort_by_key(|v| Reverse(v.len()));
        let phase = Phase::Starting { open: Box::new(open), lines, said: Vec::new(), background_results: Vec::new() };
        let s = Self { phase, unsettled: Unsettled::default(), calls: BTreeSet::new(), asks: BTreeSet::new(), detaches: BTreeSet::new(), secrets: given, empty_ok: false };
        (s, vec![Act::Arm(Timer::Start)])
    }

    /// A stop was sent and its turn has not settled.
    fn stopping(&self) -> bool {
        !self.unsettled.stops.is_empty()
    }

    fn end(&mut self, end: End) -> Vec<Act> {
        self.phase = Phase::Ended;
        self.calls.clear();
        self.asks.clear();
        self.detaches.clear();
        vec![Act::End(end)]
    }

    #[rustfmt::skip]
    pub fn frame(&mut self, frame: FromEngine) -> Vec<Act> {
        if matches!(self.phase, Phase::Ended) { return Vec::new(); }
        let emit = |e| vec![Act::Emit(e)];
        match frame {
            FromEngine::Error { name, message } => self.end(End::Engine {
                name: mask_engine_error(&self.secrets, &name),
                message: mask_engine_error(&self.secrets, &message),
            }),
            FromEngine::Hello { version, .. } => self.hello(version),
            _ if matches!(self.phase, Phase::Starting { .. }) => self.end(End::OutOfOrder),
            FromEngine::Line { line } => emit(Event::Line(line)),
            FromEngine::Rewrite { from, lines, size } => emit(Event::Rewrite { from, lines, size }),
            FromEngine::Piece { answer, text } => emit(Event::Piece { answer, text }),
            FromEngine::ReportCard(mut card) => {
                card.title = draft_text(&self.secrets, &card.title);
                card.line = draft_text(&self.secrets, &card.line);
                emit(Event::ReportCard(card))
            }
            FromEngine::Usage(usage) => emit(Event::Usage(usage)),
            FromEngine::Held => emit(Event::Held),
            FromEngine::Noted { note_id, outcome } => emit(Event::Noted { note_id, outcome }),
            FromEngine::Steered { ack } => emit(Event::Steered { ack }),
            FromEngine::Subagent(part) => emit(Event::Subagent(part)),
            FromEngine::SubagentProgress(part) => emit(Event::SubagentProgress(part)),
            FromEngine::Retry(retry) => emit(Event::Retry(retry)),
            FromEngine::McpListed(listed) => emit(Event::McpListed(listed)),
            FromEngine::CommandDeclared { call } => emit(Event::CommandDeclared { call }),
            FromEngine::CommandStarted { call, until } => emit(Event::CommandStarted { call, until }),
            FromEngine::Read(mut read) => {
                read.source = redact::exact(&self.secrets, &read.source);
                read.final_url = read.final_url.map(|url| redact::exact(&self.secrets, &url));
                read.mask(|text| redact::exact(&self.secrets, text));
                emit(Event::Read(read))
            }
            FromEngine::ReadFailed(mut failed) => {
                failed.source = redact::exact(&self.secrets, &failed.source);
                failed.final_url = failed.final_url.map(|url| redact::exact(&self.secrets, &url));
                emit(Event::ReadFailed(failed))
            }
            // What the engine sent before it read the stop is still the stopped turn's: refused here, no host acts on it.
            FromEngine::ToolCall(Call { id, .. }) if self.stopping() => vec![Act::Send(ToEngine::ToolResult { id, text: STOPPED.into(), is_error: true, note: None, gate: false })],
            FromEngine::Ask(Ask { id, .. }) if self.stopping() => vec![Act::Send(ToEngine::Verdict { id, verdict: Verdict::Block { reason: STOPPED.into() }, note: None, gate: false })],
            FromEngine::DetachTask(DetachTask { id, .. }) if self.stopping() => vec![Act::Send(ToEngine::DetachAccepted { id, job_id: None, error: Some(STOPPED.into()) })],
            FromEngine::ToolCall(call) => { self.calls.insert(call.id.clone()); emit(Event::ToolCall(call)) }
            FromEngine::Ask(ask) => { self.asks.insert(ask.id.clone()); emit(Event::Ask(ask)) }
            FromEngine::DetachTask(req) => { self.detaches.insert(req.id.clone()); emit(Event::DetachTask(req)) }
            FromEngine::BackgroundDelivered(delivered) => emit(Event::BackgroundDelivered(delivered)),
            FromEngine::Unasked(unasked) => emit(Event::Unasked(unasked)),
            // Masked inside Session so no engine session runs without redaction.
            FromEngine::Mask { id, texts, quote, held, .. } => {
                let quoted = quote.as_ref().map_or(0, |q| q.count);
                let texts = texts.iter().enumerate().map(|(n, t)| {
                    let text = masked(&self.secrets, &held, t);
                    match &quote {
                        Some(q) if n < quoted => outside(&redact::exact(&self.secrets, &q.source), &text),
                        _ => text,
                    }
                });
                vec![Act::Send(ToEngine::Masked { id, texts: texts.collect() })]
            }
            FromEngine::Settled(Settled { says, outcome }) => {
                self.calls.clear();
                self.asks.clear();
                self.detaches.clear();
                let mut acts = Vec::new();
                if self.unsettled.settle(says) {
                    acts.push(if self.unsettled.stops.is_empty() { Act::Disarm } else { Act::Arm(Timer::Stop) });
                }
                acts.push(Act::Emit(Event::Settled { says, outcome }));
                acts
            }
        }
    }

    #[rustfmt::skip]
    fn hello(&mut self, version: u32) -> Vec<Act> {
        match mem::replace(&mut self.phase, Phase::Open) {
            Phase::Starting { open, lines, said, background_results } if version == VERSION => {
                let mut acts = vec![Act::Disarm];
                acts.extend(lines.into_iter().map(|line| Act::Send(ToEngine::Line { line })));
                acts.push(Act::Send(ToEngine::Open { version: VERSION, open }));
                for frame in said { self.unsettled.says += 1; acts.push(Act::Send(frame)); }
                acts.extend(background_results.into_iter().map(Act::Send));
                acts
            }
            Phase::Starting { .. } => self.end(End::Version),
            _ => self.end(End::OutOfOrder),
        }
    }

    pub fn broken(&mut self, broken: &Broken) -> Vec<Act> {
        match broken {
            Broken::Malformed(_) | Broken::Oversize => self.fail(End::Malformed),
            Broken::UnknownFrame(_) => self.fail(End::UnknownFrame),
        }
    }

    #[rustfmt::skip]
    pub fn say(&mut self, words: impl Into<Words>, when: When, notes: Option<String>) -> Vec<Act> {
        let Words { text, images } = words.into();
        let may_end_empty = mem::take(&mut self.empty_ok);
        self.turn(ToEngine::Say { text, images, when, notes, may_end_empty, ack: None })
    }

    pub fn steer(&mut self, words: impl Into<Words>, ack: uuid::Uuid) -> Vec<Act> {
        let Words { text, images } = words.into();
        let may_end_empty = mem::take(&mut self.empty_ok);
        self.turn(ToEngine::Say {
            text,
            images,
            when: When::Now,
            notes: None,
            may_end_empty,
            ack: Some(ack),
        })
    }

    /// The turn the next say or retry opens may end with no words; any later one does not.
    pub fn may_end_empty(&mut self) -> Vec<Act> {
        self.empty_ok = true;
        Vec::new()
    }

    pub fn retry(&mut self, images: Option<bool>) -> Vec<Act> {
        let may_end_empty = mem::take(&mut self.empty_ok);
        self.turn(ToEngine::Retry {
            images,
            may_end_empty,
        })
    }

    #[rustfmt::skip]
    pub(super) fn turn(&mut self, frame: ToEngine) -> Vec<Act> {
        match &mut self.phase {
            Phase::Ended => Vec::new(),
            Phase::Starting { said, .. } => { said.push(frame); Vec::new() }
            Phase::Open => { self.unsettled.says += 1; vec![Act::Send(frame)] }
        }
    }

    #[rustfmt::skip]
    pub fn hold(&mut self, hold: Hold) -> Vec<Act> {
        if matches!(self.phase, Phase::Open) { vec![Act::Send(hold.frame())] } else { Vec::new() }
    }

    #[rustfmt::skip]
    pub fn counted(&mut self, id: String) -> Vec<Act> {
        if matches!(self.phase, Phase::Open) { vec![Act::Send(ToEngine::Counted { id })] } else { Vec::new() }
    }

    #[rustfmt::skip]
    pub fn continue_result(&mut self, id: String) -> Vec<Act> {
        if matches!(self.phase, Phase::Open) { vec![Act::Send(ToEngine::Continue { id })] } else { Vec::new() }
    }

    #[rustfmt::skip]
    pub fn stop(&mut self) -> Vec<Act> {
        match &mut self.phase {
            Phase::Starting { said, background_results, .. } if !said.is_empty() => {
                background_results.clear();
                let says = u32::try_from(mem::take(said).len()).unwrap_or(u32::MAX);
                vec![Act::Emit(Event::Settled { says, outcome: Outcome::Stopped })]
            }
            Phase::Open if self.unsettled.stop() => {
                let mut acts = vec![Act::Send(ToEngine::Stop)];
                if self.unsettled.stops.len() == 1 { acts.push(Act::Arm(Timer::Stop)); }
                acts
            }
            _ => Vec::new(),
        }
    }

    #[rustfmt::skip]
    pub fn tool_result(&mut self, id: String, text: String, is_error: bool, note: Option<String>) -> Vec<Act> {
        self.tool_result_gated(id, text, is_error, note, false)
    }

    #[rustfmt::skip]
    pub fn tool_result_gated(&mut self, id: String, text: String, is_error: bool, note: Option<String>, gate: bool) -> Vec<Act> {
        self.calls.remove(&id).then(|| Act::Send(ToEngine::ToolResult { id, text, is_error, note, gate })).into_iter().collect()
    }

    /// Until a stopped turn settles, every open ask is that turn's, so an approval that comes late allows nothing.
    #[rustfmt::skip]
    pub fn verdict(&mut self, id: String, verdict: Verdict, note: Option<String>) -> Vec<Act> {
        self.verdict_gated(id, verdict, note, false)
    }

    /// As [`Self::verdict`], and with `gate` the engine's next request waits for the result of the call.
    #[rustfmt::skip]
    pub fn verdict_gated(&mut self, id: String, verdict: Verdict, note: Option<String>, gate: bool) -> Vec<Act> {
        let verdict = match verdict {
            Verdict::Allow if self.stopping() => Verdict::Block { reason: STOPPED.into() },
            verdict => verdict,
        };
        self.asks.remove(&id).then(|| Act::Send(ToEngine::Verdict { id, verdict, note, gate })).into_iter().collect()
    }

    #[rustfmt::skip]
    pub fn detach_accepted(&mut self, id: String, job_id: Option<uuid::Uuid>, error: Option<String>) -> Vec<Act> {
        self.detaches.remove(&id).then(|| Act::Send(ToEngine::DetachAccepted { id, job_id, error })).into_iter().collect()
    }

    #[rustfmt::skip]
    pub fn background_result(&mut self, items: Vec<BackgroundItem>) -> Vec<Act> {
        if items.is_empty() {
            return Vec::new();
        }
        let frame = ToEngine::BackgroundResult { items };
        match &mut self.phase {
            Phase::Starting { background_results, .. } => {
                background_results.push(frame);
                Vec::new()
            }
            Phase::Open => vec![Act::Send(frame)],
            Phase::Ended => Vec::new(),
        }
    }

    pub fn output_closed(&mut self) -> Vec<Act> {
        match self.phase {
            Phase::Ended => Vec::new(),
            Phase::Starting { .. } => self.end(End::NoHello),
            Phase::Open if self.unsettled.idle() => self.end(End::Closed),
            Phase::Open => self.end(End::Exited),
        }
    }

    #[rustfmt::skip]
    pub fn fail(&mut self, end: End) -> Vec<Act> {
        if matches!(self.phase, Phase::Ended) { Vec::new() } else { self.end(end) }
    }

    pub fn hang_up(&mut self) -> Vec<Act> {
        self.fail(End::Closed)
    }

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

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::wire::frame::{CommandEnv, Effort, Subagents};

    fn open() -> Open { Open { system_prompt: "p".into(), subagent_prompt: None, tools: vec![], models: vec![], model: "m".into(), effort: Effort::None, session: "conversation".into(), mcp_servers: vec![], tool_limit: 0, result_max: 1_000, env: CommandEnv::default(), write: None, round_limit: None, subagents: Subagents { models: Default::default(), depth: 1, at_once: 4, answers: 30, turn_requests: 120, turn_requests_used: None }, agents: vec![], edit: Default::default(), compaction: false, worker_activity: false, worker_commands: false, browser: None, request_ids: false, async_jobs: false, code_kernel: None, takes_over: false } }
    fn started(env: CommandEnv) -> Session {
        let (mut s, _) = Session::start(Open { env, ..open() }, vec![]);
        s.frame(FromEngine::Hello { version: VERSION, build: None });
        s
    }

    fn settled(says: u32, outcome: Outcome) -> FromEngine { FromEngine::Settled(Settled { says, outcome }) }

    #[test]
    fn background_results_buffer_through_startup_without_counting_as_says() {
        let (mut s, _) = Session::start(open(), vec![]);
        let item = BackgroundItem {
            id: uuid::Uuid::nil(),
            label: "Compare".into(),
            status: crate::wire::frame::BackgroundStatus::Completed,
            text: "A is smaller.".into(),
            observed_at: 10,
            queued_at: 20,
        };
        assert!(s.say("hi", When::Now, None).is_empty());
        assert!(s.background_result(vec![item]).is_empty());
        let acts = s.frame(FromEngine::Hello { version: VERSION, build: None });
        assert!(matches!(acts[..], [Act::Disarm, Act::Send(ToEngine::Open { .. }), Act::Send(ToEngine::Say { .. }), Act::Send(ToEngine::BackgroundResult { .. })]));
        // Buffered background_result must not inflate unsettled `say` count.
        assert_eq!(s.stop().len(), 2);

        let (mut stopped, _) = Session::start(open(), vec![]);
        let item2 = BackgroundItem {
            id: uuid::Uuid::nil(),
            label: "Drop".into(),
            status: crate::wire::frame::BackgroundStatus::Completed,
            text: "Ignored.".into(),
            observed_at: 10,
            queued_at: 20,
        };
        assert!(stopped.say("hi", When::Now, None).is_empty());
        assert!(stopped.background_result(vec![item2]).is_empty());
        assert_eq!(stopped.stop(), vec![Act::Emit(Event::Settled { says: 1, outcome: Outcome::Stopped })]);
        let after_stop = stopped.frame(FromEngine::Hello { version: VERSION, build: None });
        assert!(matches!(after_stop[..], [Act::Disarm, Act::Send(ToEngine::Open { .. })]));
    }

    #[test]
    fn startup_queuing_and_stop_before_hello() {
        let (mut s, _) = Session::start(open(), vec![]);
        assert!(s.say("hi", When::Now, None).is_empty());
        let acts = s.frame(FromEngine::Hello { version: VERSION, build: None });
        let sent: Vec<_> = acts.iter().filter_map(|a| match a { Act::Send(f) => Some(f), _ => None }).collect();
        assert!(matches!(sent[0], ToEngine::Open { .. }) && matches!(sent[1], ToEngine::Say { .. }) && s.stop().len() == 2);

        let (mut s, _) = Session::start(open(), vec!["stored".into()]);
        assert!(s.retry(None).is_empty());
        let acts = s.frame(FromEngine::Hello { version: VERSION, build: None });
        assert!(matches!(acts[..], [Act::Disarm, Act::Send(ToEngine::Line { .. }), Act::Send(ToEngine::Open { .. }), Act::Send(ToEngine::Retry { images: None, may_end_empty: false })]));
        assert_eq!(s.stop().len(), 2);

        // A turn that may end empty keeps that when it runs again on a fresh engine (lina#599).
        let (mut s, _) = Session::start(open(), vec!["stored".into()]);
        s.may_end_empty();
        assert!(s.retry(None).is_empty());
        let acts = s.frame(FromEngine::Hello { version: VERSION, build: None });
        assert!(matches!(acts.last(), Some(Act::Send(ToEngine::Retry { images: None, may_end_empty: true }))));

        let (mut s, _) = Session::start(open(), vec![]);
        s.retry(None); s.say("more", When::Now, None);
        assert_eq!(s.stop(), vec![Act::Emit(Event::Settled { says: 2, outcome: Outcome::Stopped })]);
        assert_eq!(s.frame(FromEngine::Hello { version: VERSION, build: None }).len(), 2);
        assert!(s.stop().is_empty());
    }

    #[test]
    fn crossing_settled_and_stop_deadlines() {
        let mut s = started(CommandEnv::default());
        s.say("one", When::Now, None); s.say("two", When::After, None);
        s.frame(settled(1, Outcome::Completed));
        assert_eq!(s.stop().len(), 2);
        s.frame(settled(1, Outcome::Stopped));
        assert!(s.stop().is_empty());

        let say_stop = || {
            let mut s = started(CommandEnv::default());
            s.say("one", When::Now, None); s.stop(); s.say("two", When::Now, None);
            s
        };
        let mut s = started(CommandEnv::default());
        s.say("one", When::Now, None); s.say("two", When::Now, None); s.stop();
        assert!(!s.frame(settled(1, Outcome::Completed)).contains(&Act::Disarm));
        assert_eq!(s.expired(Timer::Stop), vec![Act::End(End::Unsettled)]);

        let mut s = say_stop();
        assert!(s.frame(settled(1, Outcome::Stopped)).contains(&Act::Disarm));
        assert!(s.expired(Timer::Stop).is_empty() && s.stop().len() == 2);

        let mut s = say_stop();
        assert_eq!(s.stop(), vec![Act::Send(ToEngine::Stop)]);
        assert!(s.stop().is_empty());
        assert!(s.frame(settled(1, Outcome::Stopped)).contains(&Act::Arm(Timer::Stop)));
        assert_eq!(s.expired(Timer::Stop), vec![Act::End(End::Unsettled)]);
    }

    #[test]
    fn an_approval_that_comes_after_the_stop_does_not_allow_the_call() {
        let ask = |id: &str| FromEngine::Ask(Ask {
            id: id.into(), call: format!("call_{id}"), tool: "write".into(), arguments: Default::default(),
            tier: crate::wire::frame::Tier::Write, targets: None, server: None, subagent: false, search: false,
        });
        let mut s = started(CommandEnv::default());
        s.say("one", When::Now, None);
        s.frame(ask("a1"));
        s.frame(ask("b1"));
        s.stop();
        assert!(matches!(&s.verdict("a1".into(), Verdict::Allow, None)[..], [Act::Send(ToEngine::Verdict { id, verdict: Verdict::Block { .. }, .. })] if id == "a1"));
        assert!(matches!(&s.verdict_gated("b1".into(), Verdict::Allow, None, true)[..], [Act::Send(ToEngine::Verdict { id, verdict: Verdict::Block { .. }, .. })] if id == "b1"));

        // The session goes on: a turn said after the stop asks and is allowed as any other.
        s.frame(settled(1, Outcome::Stopped));
        s.say("two", When::Now, None);
        s.frame(ask("a2"));
        assert!(matches!(&s.verdict("a2".into(), Verdict::Allow, None)[..], [Act::Send(ToEngine::Verdict { verdict: Verdict::Allow, .. })]));
    }

    #[test]
    fn a_call_that_crosses_the_stop_is_refused_and_never_reaches_the_host() {
        let call = |id: &str| FromEngine::ToolCall(Call { id: id.into(), call: format!("call_{id}"), tool: "send".into(), arguments: Default::default(), subagent: false });
        let ask = |id: &str| FromEngine::Ask(Ask {
            id: id.into(), call: format!("call_{id}"), tool: "write".into(), arguments: Default::default(),
            tier: crate::wire::frame::Tier::Write, targets: None, server: None, subagent: false, search: false,
        });
        let mut s = started(CommandEnv::default());
        s.say("one", When::Now, None);
        s.stop();
        assert!(matches!(&s.frame(call("c1"))[..], [Act::Send(ToEngine::ToolResult { id, is_error: true, .. })] if id == "c1"));
        assert!(matches!(&s.frame(ask("a1"))[..], [Act::Send(ToEngine::Verdict { id, verdict: Verdict::Block { .. }, .. })] if id == "a1"));
        let detach = serde_json::from_value(serde_json::json!({"type": "detach_task", "id": "d1", "call": "call_d1", "label": "Compare", "task": "Compare them.", "context": ""})).unwrap();
        assert!(matches!(&s.frame(detach)[..], [Act::Send(ToEngine::DetachAccepted { id, job_id: None, error: Some(_) })] if id == "d1"));

        // The next turn's calls reach the host again.
        s.frame(settled(1, Outcome::Stopped));
        s.say("two", When::Now, None);
        assert!(matches!(&s.frame(call("c2"))[..], [Act::Emit(Event::ToolCall(_))]));
        assert!(matches!(&s.frame(ask("a2"))[..], [Act::Emit(Event::Ask(_))]));
    }

    #[test]
    fn report_cards_withhold_a_secret_even_while_it_is_incomplete() {
        let mut s = started(CommandEnv([("DEPLOY_TOKEN".into(), "invented-token-77".into())].into()));
        let card = ReportCard { call: "c1_dup1".into(), previous_call: Some("c1".into()), title: "Plan invented-to".into(), line: "Check invented-token-77 today".into() };
        assert_eq!(s.frame(FromEngine::ReportCard(card)), vec![Act::Emit(Event::ReportCard(ReportCard {
            call: "c1_dup1".into(), previous_call: Some("c1".into()), title: "Plan ".into(), line: format!("Check {} today", redact::SECRET),
        }))]);
    }

    #[test]
    fn masking_and_column_cut_redaction() {
        let mut s = started(CommandEnv::default());
        let mask_frame = |s: &mut Session, texts: Vec<String>| s.frame(FromEngine::Mask { id: "m1".into(), texts, quote: None, files: Vec::new(), held: redact::Held::default() });
        let url = "db postgres://reader:synthetic-pass@db.example/app";
        assert_eq!(mask_frame(&mut s, vec!["plain".into(), url.into()]), vec![Act::Send(ToEngine::Masked { id: "m1".into(), texts: vec!["plain".into(), "db postgres://reader:***@db.example/app".into()] })]);
        let mut s = started(CommandEnv([("DEPLOY_TOKEN".into(), "invented-token-77".into())].into()));
        assert_eq!(mask_frame(&mut s, vec!["token invented-token-77 set".into()]), vec![Act::Send(ToEngine::Masked { id: "m1".into(), texts: vec![format!("token {} set", redact::SECRET)] })]);
        let given = ["invented-token-77".to_owned()];
        let mask = format!("{}\u{2026}", redact::SECRET);
        for (input, exp) in [
            ("x=invented-to\u{2026}\nplan\u{2026}", format!("x={mask}\nplan\u{2026}")),
            ("ai\u{2026} an\u{2026}", format!("a{mask} an\u{2026}")),
            ("invented-token-7\u{2026}", mask.clone()),
        ] {
            assert_eq!(masked(&given, &redact::Held::default(), input), exp);
        }
        for before in ["", "x ", "abc", "123", "x=", "\u{e9}"] {
            assert_eq!(masked(&given, &redact::Held::default(), &format!("{before}invented-to\u{2026}")), format!("{before}{mask}"));
        }
        // A block's body line the engine cut at its column cap is masked by the block's markers, also when the file the
        // text came from is known (lina#297).
        let (begin, end) = (["-----BEGIN ", "PRIVATE KEY-----"].concat(), ["-----END ", "PRIVATE KEY-----"].concat());
        let body = "c3ludGhldGljIGtleSBib2R5IGxpbmUgdGhhdCBpcyBsb25n";
        let held = redact::Held::of(&format!("{begin}\n{body}\n{end}\n"));
        let shown = format!("1:{begin}\n2:{}\u{2026}\n3:{end}", &body[..20]);
        let out = masked(&[], &held, &shown);
        assert!(!out.contains(&body[..20]), "{out}");
        let utf8 = ["\u{c9}t\u{e9}-secret-\u{4e16}\u{754c}".to_owned()];
        for (input, exp) in [("ab\u{c9}t\u{e9}-secret-\u{4e16}\u{2026}", format!("ab{mask}")), ("xx\u{c9}\u{2026}", format!("xx{mask}"))] {
            assert_eq!(masked(&utf8, &redact::Held::default(), input), exp);
        }
    }

    #[test]
    fn protocol_errors_open_ids_and_ended_state() {
        let call = |id: &str| Call { id: id.into(), call: "call_1".into(), tool: "t".into(), arguments: Default::default(), subagent: false };
        let (mut s, _) = Session::start(open(), vec![]);
        assert_eq!(s.frame(FromEngine::ToolCall(call("c1"))), vec![Act::End(End::OutOfOrder)]);
        let mut s = started(CommandEnv::default());
        assert_eq!(s.frame(FromEngine::Hello { version: VERSION, build: None }), vec![Act::End(End::OutOfOrder)]);

        let mut s = started(CommandEnv::default());
        assert!(s.tool_result("c1".into(), "x".into(), false, None).is_empty());
        s.frame(FromEngine::ToolCall(call("c1")));
        s.frame(FromEngine::Ask(Ask {
            id: "a1".into(), call: "call_2".into(), tool: "t".into(), arguments: Default::default(),
            tier: crate::wire::frame::Tier::Read, targets: None, server: None, subagent: false, search: false,
        }));
        assert_eq!(s.tool_result("c1".into(), "x".into(), false, None).len(), 1);
        assert!(s.tool_result("c1".into(), "x".into(), false, None).is_empty());
        assert!(s.verdict("c1".into(), Verdict::Allow, None).is_empty());
        assert_eq!(s.verdict("a1".into(), Verdict::Allow, None).len(), 1);

        let mut s = started(CommandEnv::default());
        assert!(s.stop().is_empty());
        assert_eq!(s.hang_up(), vec![Act::End(End::Closed)]);
        assert!(s.frame(FromEngine::Hello { version: VERSION, build: None }).is_empty());
        assert!(s.say("hi", When::Now, None).is_empty());
        assert!(s.output_closed().is_empty());
    }

    #[test]
    fn engine_error_masks_exact_session_secrets() {
        let mut s = started(CommandEnv(
            [
                ("DEPLOY_TOKEN".into(), "invented-token-77".into()),
                (
                    "MULTILINE_TOKEN".into(),
                    "multiline-part1\nmultiline-part2".into(),
                ),
                ("CTRL_TOKEN".into(), "ctrl-part1\x07ctrl-part2".into()),
            ]
            .into(),
        ));
        for sep in ["\0", "\x1b", "\x7f", "\u{0085}"] {
            let split = format!("invented-{sep}token-77");
            let acts = s.frame(FromEngine::Error {
                name: format!("failed {split}"),
                message: format!("boom {split}"),
            });
            assert_eq!(
                acts,
                vec![Act::End(End::Engine {
                    name: format!("failed {}", redact::SECRET),
                    message: format!("boom {}", redact::SECRET),
                })],
                "sep={sep:?}"
            );
            s = started(CommandEnv(
                [
                    ("DEPLOY_TOKEN".into(), "invented-token-77".into()),
                    (
                        "MULTILINE_TOKEN".into(),
                        "multiline-part1\nmultiline-part2".into(),
                    ),
                    ("CTRL_TOKEN".into(), "ctrl-part1\x07ctrl-part2".into()),
                ]
                .into(),
            ));
        }
        assert_eq!(
            s.frame(FromEngine::Error {
                name: "line1\nline2\tcol".into(),
                message: "multiline-part1\nmultiline-part2 multiline-\x1bpart1\nmultiline-part2 ctrl-part1\x07ctrl-part2".into(),
            }),
            vec![Act::End(End::Engine {
                name: "line1\nline2\tcol".into(),
                message: format!("{} {} {}", redact::SECRET, redact::SECRET, redact::SECRET),
            })]
        );
    }
}
