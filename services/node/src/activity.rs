mod masker;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::protocol::{CallError, Core, Given, Held, Posted};
use lina_core::goals::contract::activity::SubagentState;
use lina_core::goals::contract::activity::{Activity, Line, Number, Phase};
use lina_core::goals::contract::progress;
use lina_core::wire::frame::{Body, Read, Retry, Subagent, SubagentProgress, Usage};
use lina_core::wire::session::Event;
use masker::Masker;
use serde_json::Value;

const TEXT_WINDOW: Duration = Duration::from_secs(1);
const OTHER_WINDOW: Duration = Duration::from_millis(300);
pub const BATCH: usize = 100;
pub const UNACKED: usize = 500;
const READY: usize = 256;
const CALLS: usize = 256;
const RAW_MAX: usize = 256 * 1024;
const TEXT_CHARS: usize = 32_000;
const COMMAND_CHARS: usize = 300;
const TAIL_LINES: usize = 5;
const TAIL_CHARS: usize = 200;
const OUTPUT_READ: usize = 64 * 1024;
const NAME_CHARS: usize = 64;
const PATH_CHARS: usize = 300;
const ADDRESS_CHARS: usize = 500;
const TITLE_CHARS: usize = 200;
const END_ITEMS: usize = 100;
const MODELS: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct Stamp {
    pub at: Instant,
    pub unix: i64,
}

pub struct Secret {
    pub item: String,
    pub value: Vec<u8>,
}

#[derive(Default)]
pub struct Ended {
    pub pull_request: Option<String>,
    pub branch: Option<String>,
    pub files: Vec<String>,
    pub pictures: Vec<String>,
    pub numbers: Vec<Number>,
}

fn cap(text: String, most: usize) -> String {
    if text.chars().count() <= most {
        return text;
    }
    let mut cut: String = text.chars().take(most).collect();
    cut.push('\u{2026}');
    cut
}

#[derive(Default)]
struct Streaming {
    raw: String,
    dirty: Option<Instant>,
    shown: String,
}

enum BashStart {
    Ordinary(Option<String>),
    Declared,
}

#[derive(Default)]
struct Pending {
    awaiting_start: Option<BashStart>,
    command: Option<String>,
    path: Option<String>,
    added: u64,
    removed: u64,
}

struct Row {
    at: i64,
    since: Instant,
    activity: Activity,
}

struct Closing {
    ended: Option<Activity>,
    unix: i64,
    since: Instant,
}

pub struct Reducer {
    command_wall: Option<Instant>,
    declared: HashSet<String>,
    masker: Masker,
    next: i64,
    ready: VecDeque<Row>,
    texts: Vec<(String, Streaming)>,
    calls: HashMap<String, Pending>,
    /// Each running part's agent and model by its id, so its progress is a row of its own (lina#1660).
    parts: HashMap<String, (String, String)>,
    tokens: BTreeMap<String, (u64, bool)>,
    usage_since: Option<Instant>,
    leaked: Option<String>,
    closing: Option<Closing>,
    /// The open step that names the page the run's signed-in browser is on.
    page: Option<String>,
}

impl Reducer {
    pub fn alone(&self, call: &str) -> bool {
        self.parts.is_empty() && self.calls.keys().all(|id| id == call)
    }

    pub fn for_run(given: &Given, wall: Instant) -> Self {
        let secrets = given
            .secrets
            .iter()
            .map(|s| Secret {
                item: s.item.clone(),
                value: s.value.clone(),
            })
            .collect();
        let mut reducer = Self::new(secrets, given.activity_after);
        reducer.command_wall = given.supports_command_until.then_some(wall);
        for (model, total) in &given.activity_usage {
            reducer.tokens.insert(model.clone(), (*total, false));
        }
        reducer
    }

    pub fn new(secrets: Vec<Secret>, after: i64) -> Self {
        Self {
            command_wall: None,
            declared: HashSet::new(),
            masker: Masker::new(secrets),
            next: after + 1,
            ready: VecDeque::new(),
            texts: Vec::new(),
            calls: HashMap::new(),
            parts: HashMap::new(),
            tokens: BTreeMap::new(),
            usage_since: None,
            leaked: None,
            closing: None,
            page: None,
        }
    }

    pub fn leaked(&self) -> Option<&str> {
        self.leaked.as_deref()
    }

    pub fn full(&self) -> bool {
        self.ready.len() >= READY
    }

    fn retry(&mut self, retry: &Retry, now: Stamp) {
        for field in [&retry.id, &retry.from, &retry.to] {
            self.scan(field.as_bytes());
        }
        let (id, to) = (self.ident(&retry.id), self.ident(&retry.to));
        if let Some(known) = self.parts.get_mut(&id) {
            known.1.clone_from(&to);
        }
        self.push(
            now,
            Activity::Retry {
                id,
                from: self.ident(&retry.from),
                to,
                reason: retry.reason,
            },
        );
    }

    fn subagent(&mut self, part: &Subagent, now: Stamp) {
        for field in [&part.id, &part.agent, &part.model] {
            self.scan(field.as_bytes());
        }
        let (id, agent, model) = (
            self.ident(&part.id),
            self.ident(&part.agent),
            self.ident(&part.model),
        );
        if part.state == SubagentState::Start {
            if self.parts.len() >= CALLS {
                self.parts.clear();
            }
            self.parts
                .insert(id.clone(), (agent.clone(), model.clone()));
        } else {
            self.parts.remove(&id);
        }
        self.push(
            now,
            Activity::Subagent {
                id,
                agent,
                state: part.state,
                model,
                tokens: part.tokens,
                until: None,
            },
        );
    }

    /// A running part's own progress is another `start` row of it with its tokens so far, so the core reads each part's
    /// quiet time apart from its siblings'. Progress of a part this run never saw start is dropped.
    fn subagent_progress(&mut self, part: &SubagentProgress, now: Stamp) {
        self.scan(part.id.as_bytes());
        let id = self.ident(&part.id);
        let Some((agent, model)) = self.parts.get(&id).cloned() else {
            return;
        };
        let until = part
            .until
            .filter(|at| *at > now.unix && *at <= 253402300799);
        self.push(
            now,
            Activity::Subagent {
                id,
                agent,
                state: SubagentState::Start,
                model,
                tokens: part.tokens,
                until,
            },
        );
    }

    pub fn note(&mut self, id: uuid::Uuid, outcome: &str, now: Stamp) {
        self.push(
            now,
            Activity::Text {
                message: format!("run_note:{id}"),
                text: outcome.into(),
            },
        );
    }

    pub fn event(&mut self, event: &Event, now: Stamp) {
        if self.closing.is_some() {
            return;
        }
        match event {
            Event::Noted { note_id, outcome } => {
                use lina_core::wire::frame::Admission;
                self.note(
                    *note_id,
                    match outcome {
                        Admission::Taken => "taken",
                        Admission::Queued => "queued",
                    },
                    now,
                );
            }
            Event::Piece { answer, text } => self.piece(answer, text, now),
            Event::Line(line) => self.line(line, now),
            Event::Rewrite { lines, .. } => lines.iter().for_each(|l| self.scan(l.as_bytes())),
            Event::Usage(usage) => self.usage(usage, now),
            Event::Read(read) => self.read(read, now),
            // It gave no source to show, but its addresses are checked for a secret value as a read's is.
            Event::ReadFailed(failed) => {
                self.scan(failed.source.as_bytes());
                if let Some(url) = &failed.final_url {
                    self.scan(url.as_bytes());
                }
            }
            Event::ToolCall(call) => call
                .arguments
                .values()
                .for_each(|v| self.scan_json_strings(v)),
            Event::Ask(ask) => ask
                .arguments
                .values()
                .for_each(|v| self.scan_json_strings(v)),
            Event::Unasked(unasked) => self.scan_json_strings(&unasked.arguments),
            Event::Subagent(part) => self.subagent(part, now),
            Event::SubagentProgress(part) => self.subagent_progress(part, now),
            Event::Retry(retry) => self.retry(retry, now),
            Event::CommandDeclared { call } => {
                if self.command_wall.is_some() && self.declared.len() < CALLS {
                    self.declared.insert(self.ident(call));
                }
            }
            Event::CommandStarted { call, until } => self.command_started(call, *until, now),
            Event::ReportCard(_)
            | Event::McpListed(_)
            | Event::DetachTask(_)
            | Event::BackgroundDelivered(_)
            | Event::Settled { .. }
            | Event::Held
            | Event::Steered { .. }
            | Event::Arrived { .. }
            | Event::Stopped => {}
        }
    }

    /// The run's progress file as one text of the activity, which each version replaces at the core
    /// (lina_core::goals::contract::progress). It is checked for a secret value like any upload, and masked. It is never cut at
    /// [`TEXT_CHARS`]: a later run starts from it, and its last step is at its end. The node sends no file over
    /// `progress::LIMIT`.
    pub fn progress(&mut self, text: &str, now: Stamp) {
        if self.closing.is_some() {
            return;
        }
        self.scan(text.as_bytes());
        let shown = self.masker.mask(text);
        self.push(
            now,
            Activity::Text {
                message: progress::FILE.to_owned(),
                text: shown,
            },
        );
    }

    pub fn due(&self) -> Option<Instant> {
        let texts = self
            .texts
            .iter()
            .filter_map(|(_, s)| s.dirty.map(|since| since + TEXT_WINDOW));
        let closing = self
            .closing
            .iter()
            .filter(|c| c.ended.is_some())
            .map(|c| c.since);
        self.ready
            .front()
            .map(|r| r.since + OTHER_WINDOW)
            .into_iter()
            .chain(texts)
            .chain(self.usage_since.map(|since| since + OTHER_WINDOW))
            .chain(closing)
            .min()
    }

    pub fn take(&mut self, now: Stamp, room: usize) -> Vec<Line> {
        let closing = self.closing.is_some();
        self.flush_texts(now, closing, closing);
        self.flush_usage(now, closing);
        let mut out = Vec::new();
        while out.len() < room {
            let Some(row) = self.ready.pop_front() else {
                break;
            };
            out.push(self.numbered(row.at, row.activity));
        }
        if out.len() < room && self.ready.is_empty() {
            let end = self
                .closing
                .as_mut()
                .and_then(|c| c.ended.take().map(|a| (c.unix, a)));
            if let Some((unix, activity)) = end {
                out.push(self.numbered(unix, activity));
            }
        }
        out
    }

    pub fn pause(&mut self, now: Stamp) {
        self.leave_page(now);
        self.flush_texts(now, true, true);
        self.flush_usage(now, true);
        self.closing = Some(Closing {
            ended: None,
            unix: now.unix,
            since: now.at,
        });
    }

    pub fn close(&mut self, ended: Ended, now: Stamp) {
        if self.closing.is_some() {
            return;
        }
        self.pause(now);
        for value in ended
            .pull_request
            .iter()
            .chain(&ended.branch)
            .chain(&ended.files)
            .chain(&ended.pictures)
            .chain(ended.numbers.iter().flat_map(|n| [&n.value, &n.source]))
        {
            self.scan(value.as_bytes());
        }
        let mask = |text: &str, most| cap(self.masker.mask(text), most);
        let activity = Activity::End {
            pull_request: ended
                .pull_request
                .as_deref()
                .map(|t| mask(t, ADDRESS_CHARS)),
            branch: ended.branch.as_deref().map(|t| mask(t, PATH_CHARS)),
            files: ended
                .files
                .iter()
                .take(END_ITEMS)
                .map(|t| mask(t, PATH_CHARS))
                .collect(),
            pictures: ended
                .pictures
                .iter()
                .take(END_ITEMS)
                .map(|t| mask(t, PATH_CHARS))
                .collect(),
            numbers: ended
                .numbers
                .iter()
                .take(END_ITEMS)
                .map(|n| Number {
                    value: mask(&n.value, TITLE_CHARS),
                    source: mask(&n.source, TITLE_CHARS),
                })
                .collect(),
        };
        self.closing = Some(Closing {
            ended: Some(activity),
            unix: now.unix,
            since: now.at,
        });
    }

    pub fn done(&self) -> bool {
        self.ready.is_empty() && self.closing.as_ref().is_some_and(|c| c.ended.is_none())
    }

    fn numbered(&mut self, at: i64, activity: Activity) -> Line {
        let seq = self.next;
        self.next += 1;
        Line { seq, at, activity }
    }

    fn push(&mut self, now: Stamp, activity: Activity) {
        self.ready.push_back(Row {
            at: now.unix,
            since: now.at,
            activity,
        });
    }

    fn scan(&mut self, bytes: &[u8]) {
        if self.leaked.is_none() {
            self.leaked = self.masker.holds(bytes).map(str::to_owned);
        }
    }

    fn scan_json_strings(&mut self, value: &Value) {
        match value {
            Value::String(text) => self.scan(text.as_bytes()),
            Value::Array(items) => items.iter().for_each(|v| self.scan_json_strings(v)),
            Value::Object(map) => map.iter().for_each(|(k, v)| {
                self.scan(k.as_bytes());
                self.scan_json_strings(v);
            }),
            _ => {}
        }
    }

    fn ident(&self, raw: &str) -> String {
        let id: String = self
            .masker
            .mask(raw)
            .chars()
            .take(NAME_CHARS)
            .map(|c| {
                if c.is_alphanumeric() || "_-:.|/".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if id.is_empty() { "_".to_owned() } else { id }
    }

    fn piece(&mut self, answer: &str, text: &str, now: Stamp) {
        let id = message_id(answer);
        let at = self
            .texts
            .iter()
            .position(|(k, _)| *k == id)
            .unwrap_or_else(|| {
                self.texts.push((id, Streaming::default()));
                self.texts.len() - 1
            });
        let longest = self.masker.longest;
        let streaming = &mut self.texts[at].1;
        let window: Vec<u8> = if streaming.raw.len() + text.len() <= RAW_MAX {
            streaming.raw.push_str(text);
            streaming.dirty.get_or_insert(now.at);
            let start = streaming.raw.len().saturating_sub(text.len() + longest);
            streaming.raw.as_bytes()[start..].to_vec()
        } else {
            text.as_bytes().to_vec()
        };
        self.scan(&window);
    }

    fn flush_texts(&mut self, now: Stamp, force: bool, finished: bool) {
        for (id, streaming) in &mut self.texts {
            if !force
                && streaming
                    .dirty
                    .is_none_or(|since| now.at < since + TEXT_WINDOW)
            {
                continue;
            }
            streaming.dirty = None;
            let shown = cap(self.masker.stream(&streaming.raw, finished), TEXT_CHARS);
            if shown.is_empty() || shown == streaming.shown {
                continue;
            }
            streaming.shown.clone_from(&shown);
            self.ready.push_back(Row {
                at: now.unix,
                since: now.at,
                activity: Activity::Text {
                    message: id.clone(),
                    text: shown,
                },
            });
        }
    }

    fn usage(&mut self, usage: &Usage, now: Stamp) {
        let model = self.ident(&usage.model);
        if self.tokens.len() >= MODELS && !self.tokens.contains_key(&model) {
            return;
        }
        if !usage.measured {
            return;
        }
        let measured = measured_tokens(
            usage.prompt_tokens,
            [
                Some(usage.input),
                Some(usage.cache_read),
                Some(usage.cache_write),
            ],
            Some(usage.output),
        );
        let Some(total) = measured else { return };
        let entry = self.tokens.entry(model).or_default();
        entry.0 = entry.0.saturating_add(total);
        entry.1 = true;
        self.usage_since.get_or_insert(now.at);
    }

    fn flush_usage(&mut self, now: Stamp, force: bool) {
        if !self
            .usage_since
            .is_some_and(|since| force || now.at >= since + OTHER_WINDOW)
        {
            return;
        }
        self.usage_since = None;
        let changed: Vec<(String, u64)> = self
            .tokens
            .iter_mut()
            .filter(|(_, (_, dirty))| *dirty)
            .map(|(model, (tokens, dirty))| {
                *dirty = false;
                (model.clone(), *tokens)
            })
            .collect();
        for (model, tokens) in changed {
            self.push(now, Activity::Usage { model, tokens });
        }
    }

    /// The run's signed-in browser went to this page (lina#168).
    pub fn page(&mut self, address: &str, now: Stamp) {
        self.scan(address.as_bytes());
        self.leave_page(now);
        let id = format!("page:{}", uuid::Uuid::new_v4());
        self.push(
            now,
            Activity::Step {
                id: id.clone(),
                name: "browser".into(),
                phase: Phase::Start,
                command_until: None,
                intent: Some(cap(self.masker.mask(address), TITLE_CHARS)),
                failed: None,
            },
        );
        self.page = Some(id);
        self.source(address, now);
    }

    fn leave_page(&mut self, now: Stamp) {
        if let Some(id) = self.page.take() {
            self.push(
                now,
                Activity::Step {
                    id,
                    name: "browser".into(),
                    phase: Phase::End,
                    command_until: None,
                    intent: None,
                    failed: Some(false),
                },
            );
        }
    }

    fn read(&mut self, read: &Read, now: Stamp) {
        self.scan(read.source.as_bytes());
        if let Some(url) = &read.final_url {
            self.scan(url.as_bytes());
        }
        if let Body::Text { text } = &read.body {
            self.scan(text.as_bytes());
        }
        if read.source.starts_with("https://") || read.source.starts_with("http://") {
            self.source(&read.source, now);
        }
    }

    fn source(&mut self, source: &str, now: Stamp) {
        let address = cap(self.masker.mask(source), ADDRESS_CHARS);
        let title = url::Url::parse(source)
            .ok()
            .and_then(|u| u.host_str().map(|h| cap(self.masker.mask(h), TITLE_CHARS)))
            .unwrap_or_else(|| address.clone());
        self.push(
            now,
            Activity::Source {
                title,
                address,
                read_at: now.unix,
            },
        );
    }

    fn line(&mut self, line: &str, now: Stamp) {
        self.scan(line.as_bytes());
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return;
        };
        self.scan_json_strings(&entry);
        if entry["type"] != "message" {
            return;
        }
        match entry["message"]["role"].as_str() {
            Some("assistant") => self.assistant(&entry, now),
            Some("toolResult") => self.result(&entry["message"], now),
            _ => {}
        }
    }

    fn assistant(&mut self, entry: &Value, now: Stamp) {
        let message = &entry["message"];
        let parts = message["content"].as_array().map_or(&[][..], Vec::as_slice);
        let text = text_of(&message["content"]);
        let id = message["timestamp"]
            .as_u64()
            .map(|at| at.to_string())
            .or_else(|| entry["id"].as_str().map(str::to_owned))
            .unwrap_or_default();
        self.answered(&message_id(&id), &text, now);
        if message["stopReason"] == "error" {
            return;
        }
        for part in parts.iter().filter(|p| p["type"] == "toolCall") {
            self.called(part, now);
        }
    }

    fn answered(&mut self, id: &str, text: &str, now: Stamp) {
        let shown = self
            .texts
            .iter()
            .position(|(k, _)| k == id)
            .map(|at| self.texts.remove(at).1.shown)
            .unwrap_or_default();
        let masked = cap(self.masker.mask(text), TEXT_CHARS);
        if !text.trim().is_empty() && masked != shown {
            self.push(
                now,
                Activity::Text {
                    message: id.to_owned(),
                    text: masked,
                },
            );
        }
    }

    fn called(&mut self, part: &Value, now: Stamp) {
        let (Some(id), Some(name)) = (part["id"].as_str(), part["name"].as_str()) else {
            return;
        };
        let (id, name) = (self.ident(id), self.ident(name));
        let args = &part["arguments"];
        let mut intent = args["intent"]
            .as_str()
            .and_then(|text| text.lines().next())
            .map(|text| cap(self.masker.mask(text), TITLE_CHARS));
        let mut pending = Pending::default();
        match name.as_str() {
            "bash" => {
                if self.command_wall.is_some() {
                    pending.awaiting_start = Some(
                        if self.declared.remove(&id) || args["timeout"].as_f64() == Some(0.0) {
                            BashStart::Declared
                        } else {
                            BashStart::Ordinary(intent.take())
                        },
                    );
                }
                pending.command = args["command"]
                    .as_str()
                    .map(|c| cap(self.masker.mask(c), COMMAND_CHARS));
            }
            "edit" | "write" => {
                pending.path = args["path"]
                    .as_str()
                    .map(|p| cap(self.masker.mask(p), PATH_CHARS));
                (pending.added, pending.removed) = changed(args);
            }
            _ => {}
        }
        if self.calls.len() >= CALLS {
            self.calls.clear();
        }
        let deferred = pending.awaiting_start.is_some();
        self.calls.insert(id.clone(), pending);
        if deferred {
            return;
        }
        self.push(
            now,
            Activity::Step {
                id,
                name,
                phase: Phase::Start,
                command_until: None,
                intent,
                failed: None,
            },
        );
    }

    fn command_started(&mut self, call: &str, until: Option<i64>, now: Stamp) {
        let Some(wall) = self.command_wall else {
            return;
        };
        let id = self.ident(call);
        let Some(start) = self
            .calls
            .get_mut(&id)
            .and_then(|p| p.awaiting_start.take())
        else {
            return;
        };
        let left = wall.saturating_duration_since(now.at).as_secs();
        let limit = now
            .unix
            .saturating_add(i64::try_from(left).unwrap_or(i64::MAX))
            .min(253402300799);
        let end = until.map_or(limit, |at| at.min(limit));
        if end <= now.unix {
            return;
        }
        let (command_until, intent) = match start {
            BashStart::Declared => (Some(end), None),
            BashStart::Ordinary(intent) => (None, intent),
        };
        self.push(
            now,
            Activity::Step {
                id,
                name: "bash".into(),
                phase: Phase::Start,
                command_until,
                intent,
                failed: None,
            },
        );
    }

    fn result(&mut self, message: &Value, now: Stamp) {
        let (Some(id), Some(name)) = (message["toolCallId"].as_str(), message["toolName"].as_str())
        else {
            return;
        };
        let (id, name) = (self.ident(id), self.ident(name));
        let failed = message["isError"].as_bool().unwrap_or(false);
        let pending = self.calls.remove(&id);
        self.push(
            now,
            Activity::Step {
                id,
                name: name.clone(),
                phase: Phase::End,
                command_until: None,
                intent: None,
                failed: Some(failed),
            },
        );
        match name.as_str() {
            "bash" => self.command(pending, message, now),
            "edit" | "write" if !failed => {
                let details = &message["details"];
                if let Some(files) = details["perFileResults"]
                    .as_array()
                    .filter(|items| !items.is_empty())
                {
                    for file in files {
                        self.file(file, None, now);
                    }
                } else {
                    self.file(details, pending, now);
                }
            }
            _ => {}
        }
    }

    fn file(&mut self, details: &Value, pending: Option<Pending>, now: Stamp) {
        let pending = pending.unwrap_or_default();
        let Some(path) = pending.path.or_else(|| {
            details["path"]
                .as_str()
                .map(|p| cap(self.masker.mask(p), PATH_CHARS))
        }) else {
            return;
        };
        let (added, removed) = if let Some(diff) = details["diff"].as_str() {
            diff.lines().fold((0, 0), |(a, r), line| {
                (
                    a + u64::from(line.starts_with('+')),
                    r + u64::from(line.starts_with('-')),
                )
            })
        } else {
            (pending.added, pending.removed)
        };
        self.push(
            now,
            Activity::File {
                path,
                added,
                removed,
            },
        );
    }

    fn command(&mut self, pending: Option<Pending>, message: &Value, now: Stamp) {
        let Some(command) = pending.and_then(|p| p.command) else {
            return;
        };
        let output = text_of(&message["content"]);
        let masked = self.masker.mask(&output);
        let lines: Vec<&str> = complete_tail(&masked).lines().collect();
        let tail = {
            let mut last: Vec<String> = lines
                .iter()
                .rev()
                .filter(|l| !l.trim().is_empty())
                .take(TAIL_LINES)
                .map(|l| cap(l.trim_end().to_owned(), TAIL_CHARS))
                .collect();
            last.reverse();
            last
        };
        let details = &message["details"];
        let exit_code = details["exitCode"]
            .as_i64()
            .or_else(|| details["exit_code"].as_i64())
            .and_then(|code| i32::try_from(code).ok())
            .or_else(|| {
                (message["isError"] == false
                    && details["background"].is_null()
                    && details["jobId"].is_null())
                .then_some(0)
            });
        if exit_code.is_none() && message["isError"] == true {
            return;
        }
        let tests = test_counts(&lines);
        self.push(
            now,
            Activity::Command {
                command,
                exit_code,
                tail,
            },
        );
        if let Some((passed, failed)) = tests {
            self.push(now, Activity::Test { passed, failed });
        }
    }
}

fn measured_tokens(
    prompt_tokens: Option<u64>,
    input_parts: [Option<u64>; 3],
    output: Option<u64>,
) -> Option<u64> {
    let prompt = prompt_tokens.or_else(|| {
        input_parts
            .into_iter()
            .flatten()
            .reduce(u64::saturating_add)
    });
    prompt.into_iter().chain(output).reduce(u64::saturating_add)
}

fn message_id(answer: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "m{}",
        base16ct::lower::encode_string(&Sha256::digest(answer.as_bytes()))
    )
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn complete_tail(text: &str) -> &str {
    if text.len() <= OUTPUT_READ {
        return text;
    }
    let mut from = text.len() - OUTPUT_READ;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    text[from..].split_once('\n').map_or("", |(_, tail)| tail)
}

fn changed(args: &Value) -> (u64, u64) {
    let count = |v: &Value| {
        v.as_str()
            .map_or(0, |s| u64::try_from(s.lines().count()).unwrap_or(u64::MAX))
    };
    if args["content"].is_string() {
        (count(&args["content"]), 0)
    } else {
        (count(&args["new_string"]), count(&args["old_string"]))
    }
}

fn test_counts(lines: &[&str]) -> Option<(u64, u64)> {
    let (mut passed, mut failed, mut seen) = (0u64, 0u64, false);
    for line in lines {
        let line = line.trim_start_matches(['=', ' ']);
        let summary = line.starts_with("test result:")
            || line.starts_with("Tests:")
            || (line.contains(" passed") && line.contains(" in "));
        if !summary {
            continue;
        }
        let words: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|w| !w.is_empty())
            .collect();
        for pair in words.windows(2) {
            let Ok(n) = pair[0].parse::<u64>() else {
                continue;
            };
            match pair[1].trim_end_matches('.') {
                "passed" => (passed, seen) = (passed.saturating_add(n), true),
                "failed" => (failed, seen) = (failed.saturating_add(n), true),
                _ => {}
            }
        }
    }
    seen.then_some((passed, failed))
}

#[derive(Default)]
pub struct Outbox {
    held: VecDeque<Line>,
}

impl Outbox {
    pub async fn send(&mut self, core: &Core, held: Held) -> Result<Posted, CallError> {
        let batch = self.batch();
        if batch.is_empty() {
            return Ok(Posted::Taken);
        }
        let n = batch.len();
        let posted = core.activity(held, batch).await?;
        if posted == Posted::Taken {
            self.acked(n);
        }
        Ok(posted)
    }

    pub fn room(&self) -> usize {
        UNACKED.saturating_sub(self.held.len())
    }

    pub fn fill(&mut self, reducer: &mut Reducer, now: Stamp) {
        let room = self.room();
        self.held.extend(reducer.take(now, room));
    }

    pub fn batch(&mut self) -> &[Line] {
        let lines = self.held.make_contiguous();
        let mut bytes = 0;
        for (index, line) in lines.iter().take(BATCH).enumerate() {
            bytes += serde_json::to_vec(line)
                .expect("activity rows serialize")
                .len()
                + 1;
            if bytes > 1024 * 1024 && index > 0 {
                return &lines[..index];
            }
        }
        &lines[..lines.len().min(BATCH)]
    }

    pub fn acked(&mut self, n: usize) {
        self.held.drain(..n.min(self.held.len()));
    }

    pub fn due(&self, reducer: &Reducer) -> Option<Instant> {
        if self.room() == 0 {
            None
        } else {
            reducer.due()
        }
    }
}
