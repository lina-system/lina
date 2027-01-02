// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A runtime that does what a test tells it to, behind a real server on TCP.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lina_api::backend::*;
use lina_api::client::{Client, Response, Sent};
use lina_api::json::Json;
use lina_api::{Config, Server};

use crate::machines::Machines;

pub const TOKEN: &str = "test-token";
const LIMIT: Duration = Duration::from_secs(10);

pub type Receiver = Arc<dyn Fn(&ApprovedSend) -> Finding + Send + Sync>;

#[derive(Default)]
pub struct State {
    /// The text of every reply that was run.
    pub runs: Vec<String>,
    pub running: usize,
    pub most_running: usize,
    pub asks: Vec<Ask>,
    pub sends: Vec<ApprovedSend>,
    pub send_results: VecDeque<Result<String, Fault>>,
    pub finding: Option<Finding>,
    pub finds: usize,
    /// The receiver's record, compared as an adapter does. Without one, `finding` is the answer.
    pub record: Option<fn(&ApprovedSend) -> ReceiverRecord>,
    /// The same for a receiver that looks only at what came since the send began.
    pub receiver: Option<Receiver>,
    /// The files of the next mail.
    pub files: Vec<MailFile>,
    /// What the core's check and the agent say next about finished work. Empty: it is fine.
    pub proofs: VecDeque<Result<Evidence, Fault>>,
    pub judgments: VecDeque<Result<bool, Fault>>,
    pub checked: Vec<Finished>,
    pub judged: usize,
    /// What was asked whether it is about the running request.
    pub sorted: Vec<String>,
    /// Closed: a start, a stopped `hold` or a send waits.
    pub start_shut: bool,
    pub starts: usize,
    pub hold_shut: bool,
    pub sort_shut: bool,
    pub send_shut: bool,
    /// The reply that the runtime still has from before a restart.
    pub recovered: Option<String>,
    /// What the records of the workers have of the web: the address and the text.
    pub pages: Vec<(String, String)>,
    /// Reading those records fails once.
    pub pages_fault: Option<Fault>,
    pub work_folder: Option<PathBuf>,
}

/// Clones share the state and the machines, so both outlive a server.
#[derive(Clone, Default)]
pub struct Script(Arc<(Mutex<State>, Condvar)>, pub Machines);

impl Script {
    pub fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let result = change(&mut self.0.0.lock().unwrap());
        self.0.1.notify_all();
        result
    }

    pub fn until(&self, wanted: impl Fn(&State) -> bool) {
        let state = self.0.0.lock().unwrap();
        let (_state, timeout) = self
            .0
            .1
            .wait_timeout_while(state, LIMIT, |state| !wanted(state))
            .unwrap();
        assert!(!timeout.timed_out(), "the runtime did not get there");
    }
}

pub fn fault(kind: FaultKind) -> Fault {
    Fault::new(kind, "scripted")
}

impl Accounts for Script {
    fn controller(&self, account: &AccountId) -> Option<Controller> {
        (account.as_str() == "owner@").then_some(Controller::Owner)
    }
}

impl RuntimeBackend for Script {
    fn start(&self) -> Result<(), Fault> {
        self.with(|state| state.starts += 1);
        self.until(|state| !state.start_shut);
        Ok(())
    }

    fn recover(&self, _: Uuid) -> Result<Option<Reply>, Fault> {
        Ok(self.with(|state| state.recovered.clone()).map(Reply::Text))
    }

    fn search(&self, ask: &Ask, _: &Stop) -> Result<Option<SearchQuery>, Fault> {
        let words = ask.text.strip_prefix("who wrote about ");
        Ok(words.map(|words| SearchQuery {
            text: words.into(),
            ..SearchQuery::default()
        }))
    }

    /// Only a message that begins with "also" is.
    fn is_about(&self, _: &Ask, message: &str, _: &Stop) -> Result<bool, Fault> {
        self.with(|state| state.sorted.push(message.into()));
        self.until(|state| !state.sort_shut);
        Ok(message.starts_with("also"))
    }

    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        self.with(|state| {
            state.runs.push(ask.text.clone());
            state.asks.push(ask.clone());
            state.running += 1;
            state.most_running = state.most_running.max(state.running);
        });
        let result = self.script(ask, log, stop);
        self.with(|state| state.running -= 1);
        result
    }

    fn send(&self, send: &ApprovedSend) -> Result<String, Fault> {
        let result = self.with(|state| {
            state.sends.push(send.clone());
            state.send_results.pop_front()
        });
        self.until(|state| !state.send_shut);
        result.unwrap_or_else(|| Ok("receipt".into()))
    }

    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        self.with(|state| {
            state.finds += 1;
            if let Some(receiver) = &state.receiver {
                return Ok(receiver(send));
            }
            if let Some(record) = state.record {
                return Ok(send.compare(&record(send)));
            }
            state.finding.ok_or_else(|| fault(FaultKind::Transient))
        })
    }

    fn verify(&self, work: &Finished, _: &Stop) -> Result<Evidence, Fault> {
        self.with(|state| {
            state.checked.push(work.clone());
            let next = state.proofs.pop_front();
            next.unwrap_or_else(|| Ok(Evidence::Verified("checked".into())))
        })
    }

    fn judge(&self, _: &Finished, _: &Stop) -> Result<bool, Fault> {
        self.with(|state| {
            state.judged += 1;
            state.judgments.pop_front().unwrap_or(Ok(true))
        })
    }

    fn pages(&self, research: &Research) -> Result<Vec<WebPage>, Fault> {
        self.with(|state| {
            if let Some(fault) = state.pages_fault.take() {
                return Err(fault);
            }
            let named = |url: &String| research.sources.contains(url);
            let pages = state.pages.iter().filter(|(url, _)| named(url));
            let page = |(url, text): &(String, String)| WebPage {
                url: url.clone(),
                text: text.clone(),
            };
            Ok(pages.map(page).collect())
        })
    }

    fn work_folder(&self) -> Option<PathBuf> {
        self.with(|state| state.work_folder.clone())
    }
}

impl Script {
    fn script(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        let (command, rest) = ask.text.split_once(' ').unwrap_or((&ask.text, ""));
        match command {
            "hold" => {
                log.write(1, "a part")?;
                while !stop.wait(Duration::from_secs(1)) {}
                self.until(|state| !state.hold_shut);
                Ok(Reply::Text("too late".into()))
            }
            "survives" => {
                // A stop can come first. What survives does not notice.
                let _ = log.write(1, "a part");
                while !stop.wait(Duration::from_secs(1)) {}
                Err(fault(FaultKind::OutcomeUnknown))
            }
            "replay" => {
                for _ in 0..2 {
                    log.write(1, "one ")?;
                    log.write(2, "two")?;
                }
                assert!(log.write(4, "a gap").is_err());
                Ok(Reply::Text("one two".into()))
            }
            "refused" => Err(fault(FaultKind::Refused)),
            "fails" => Err(Fault::new(FaultKind::Refused, rest)),
            "says" => Ok(Reply::Text(rest.into())),
            "transient" => Err(fault(FaultKind::Transient)),
            "down" => Err(fault(FaultKind::DependencyDown)),
            "unknown" => Err(fault(FaultKind::OutcomeUnknown)),
            "send" | "spoof" => Ok(Reply::Goal {
                text: "I need your approval.".into(),
                revises: None,
                steps: vec![Step::new(1)],
                sends: vec![SendDraft {
                    step: 1,
                    account: AccountId::new(if command == "send" {
                        "owner@"
                    } else {
                        "other@"
                    })
                    .unwrap(),
                    target: TargetId::new("mail").unwrap(),
                    recipient: RecipientId::new("team").unwrap(),
                    body: rest.into(),
                }],
                jobs: vec![],
            }),
            // The first line is the subject.
            "mail" => {
                let (subject, body) = rest.split_once('\n').unwrap_or(("", rest));
                Ok(Reply::Mail {
                    text: "I need your approval.".into(),
                    revises: None,
                    steps: vec![Step::new(1)],
                    sends: vec![MailDraft {
                        send: SendDraft {
                            step: 1,
                            account: AccountId::new("owner@").unwrap(),
                            target: TargetId::new("mail").unwrap(),
                            recipient: RecipientId::new("team").unwrap(),
                            body: body.into(),
                        },
                        subject: subject.into(),
                        attachments: self.with(|state| state.files.clone()),
                    }],
                    jobs: vec![],
                })
            }
            "refuse" => Ok(Reply::Goal {
                text: "I started on it.".into(),
                revises: Some(Uuid::random().unwrap()),
                steps: vec![Step::new(1)],
                sends: vec![],
                jobs: vec![],
            }),
            "nothing" => Ok(Reply::Goal {
                text: "I started on it.".into(),
                revises: None,
                steps: vec![],
                sends: vec![],
                jobs: vec![],
            }),
            // A send claims the step of the research, and another one the step of a good send.
            "claims" => {
                let send = |step, body: &str| {
                    MailDraft::from(SendDraft {
                        step,
                        account: AccountId::new("owner@").unwrap(),
                        target: TargetId::new("mail").unwrap(),
                        recipient: RecipientId::new("team").unwrap(),
                        body: body.into(),
                    })
                };
                Ok(Reply::Researched {
                    text: "It opens at nine.".into(),
                    revises: None,
                    steps: vec![Step::new(1), Step::new(2)],
                    sends: vec![send(1, "a stray"), send(2, rest), send(2, "a second")],
                    research: Research {
                        step: 1,
                        workers: vec!["child".into()],
                        brief: "look it up".into(),
                        report: "At nine.".into(),
                        sources: vec!["https://museum.example/hours".into()],
                    },
                })
            }
            // Two sends that do not wait for each other.
            "twice" => {
                let send = |step, recipient: &str| SendDraft {
                    step,
                    account: AccountId::new("owner@").unwrap(),
                    target: TargetId::new("mail").unwrap(),
                    recipient: RecipientId::new(recipient).unwrap(),
                    body: rest.into(),
                };
                Ok(Reply::Goal {
                    text: "I need your approvals.".into(),
                    revises: None,
                    steps: vec![Step::new(1), Step::new(2)],
                    sends: vec![send(1, "team"), send(2, "guests")],
                    jobs: vec![],
                })
            }
            // One send fits and one is empty. One job waits for the empty one, and one for nothing.
            "several" => {
                let send = |step, body: &str| SendDraft {
                    step,
                    account: AccountId::new("owner@").unwrap(),
                    target: TargetId::new("mail").unwrap(),
                    recipient: RecipientId::new("team").unwrap(),
                    body: body.into(),
                };
                let job = |step, brief: &str| JobDraft {
                    step,
                    tool: "demo".into(),
                    brief: brief.into(),
                };
                let mut waits = Step::new(3);
                waits.after.push(2);
                Ok(Reply::Goal {
                    text: "I prepared all of it.".into(),
                    revises: None,
                    steps: vec![Step::new(1), Step::new(2), waits, Step::new(4)],
                    sends: vec![send(1, rest), send(2, " ")],
                    jobs: vec![job(3, "after the empty one"), job(4, rest)],
                })
            }
            // A node writes it and then it is sent.
            "both" => {
                let mut send = Step::new(2);
                send.after.push(1);
                Ok(Reply::Goal {
                    text: "I need your approval later.".into(),
                    revises: None,
                    steps: vec![Step::new(1), send],
                    sends: vec![SendDraft {
                        step: 2,
                        account: AccountId::new("owner@").unwrap(),
                        target: TargetId::new("mail").unwrap(),
                        recipient: RecipientId::new("team").unwrap(),
                        body: rest.into(),
                    }],
                    jobs: vec![JobDraft {
                        step: 1,
                        tool: "demo".into(),
                        brief: rest.into(),
                    }],
                })
            }
            // Has the research done before the reply ends. The address is the first word.
            "research" => {
                let (source, report) = rest.split_once(' ').unwrap_or((rest, ""));
                Ok(Reply::Researched {
                    text: format!("re: {report}"),
                    revises: ask.corrected.first().map(|corrected| corrected.goal),
                    steps: vec![Step::new(1)],
                    sends: vec![],
                    research: Research {
                        step: 1,
                        workers: vec!["child".into()],
                        brief: "look it up".into(),
                        report: report.into(),
                        sources: source.split(',').map(str::to_owned).collect(),
                    },
                })
            }
            // Looks it up and asks to send what it found.
            "tell" => {
                let mut send = Step::new(2);
                send.after.push(1);
                Ok(Reply::Researched {
                    text: "I need your approval.".into(),
                    revises: None,
                    steps: vec![Step::new(1), send],
                    sends: vec![
                        SendDraft {
                            step: 2,
                            account: AccountId::new("owner@").unwrap(),
                            target: TargetId::new("mail").unwrap(),
                            recipient: RecipientId::new("team").unwrap(),
                            body: rest.into(),
                        }
                        .into(),
                    ],
                    research: Research {
                        step: 1,
                        workers: vec!["child".into()],
                        brief: "look it up".into(),
                        report: rest.into(),
                        sources: vec![],
                    },
                })
            }
            // One goal with two pieces of work.
            "pair" => {
                let job = |step| JobDraft {
                    step,
                    tool: "demo".into(),
                    brief: rest.into(),
                };
                Ok(Reply::Goal {
                    text: "I started on both.".into(),
                    revises: None,
                    steps: vec![Step::new(1), Step::new(2)],
                    sends: vec![],
                    jobs: vec![job(1), job(2)],
                })
            }
            // Names the goal that waits, as a model does that also answers the correction.
            "work" => Ok(Reply::Goal {
                text: "I started on it.".into(),
                revises: ask.corrected.first().map(|corrected| corrected.goal),
                steps: vec![Step::new(1)],
                sends: vec![],
                jobs: vec![JobDraft {
                    step: 1,
                    tool: "demo".into(),
                    brief: rest.into(),
                }],
            }),
            _ => Ok(Reply::Text(format!("re: {}", ask.text))),
        }
    }
}

pub struct Host {
    pub server: Server,
    pub client: Client,
    pub machines: Machines,
}

/// Every message gets its reply at once, unless a test is about the wait.
pub fn config() -> Config {
    Config {
        quiet: Duration::ZERO,
        ..Config::default()
    }
}

impl Host {
    /// Returns before the core is ready.
    pub fn open(store: impl StoreBackend + 'static, script: &Script, config: Config) -> Self {
        Self::with_channels(store, &MemoryChannels::default(), script, config)
    }

    pub fn with_channels(
        store: impl StoreBackend + 'static,
        channels: &MemoryChannels,
        script: &Script,
        config: Config,
    ) -> Self {
        let server = Server::start(
            "127.0.0.1:0",
            TOKEN.into(),
            config,
            Box::new(store),
            Box::new(channels.clone()),
            Box::new(script.clone()),
            Box::new(script.1.way()),
        )
        .unwrap();
        let client = Client::new(&format!("http://{}", server.addr()), TOKEN).unwrap();
        Self {
            server,
            client,
            machines: script.1.clone(),
        }
    }

    pub fn start(store: &MemoryStore, script: &Script) -> Self {
        let host = Self::open(store.clone(), script, config());
        eventually(|| host.get("/health/ready").status == 200);
        host
    }

    pub fn get(&self, path: &str) -> Response {
        self.client.call("GET", path, None).unwrap()
    }

    /// The names of the events, and the reply when there was one.
    pub fn talk(&self, id: Uuid, text: &str, corrects: Option<Uuid>) -> Talk {
        let mut talk = Talk::default();
        let corrects = corrects.map(message_id);
        let sent = self
            .client
            .talk(
                "lina",
                &id.to_string(),
                text,
                corrects.as_deref(),
                |event, data| {
                    talk.events.push(event.to_owned());
                    let text = |name| data.text_at(&[name]).map(str::to_owned);
                    match event {
                        "talk.started" => talk.delivery = text("delivery"),
                        "run.started" => {
                            let shown = data.text_at(&["user_message", "content"]);
                            talk.shown = shown.map(str::to_owned);
                        }
                        "assistant.delta" => talk.deltas.push(text("delta").unwrap()),
                        "assistant.completed" => talk.answer = text("content"),
                        "error" => talk.fault = text("fault"),
                        _ => {}
                    }
                },
            )
            .unwrap();
        if let Sent::Refused(response) = sent {
            talk.refused = Some((response.status, response.code().unwrap().to_owned()));
        }
        talk
    }

    pub fn say(&self, text: &str) -> (Uuid, Talk) {
        let id = Uuid::random().unwrap();
        (id, self.talk(id, text, None))
    }

    /// Role, state or empty, and content of every message.
    pub fn history(&self) -> Vec<(String, String, String)> {
        let history = self.client.history("lina").unwrap();
        assert_eq!(history.status, 200);
        let messages = history.body.get("messages").unwrap().list();
        let text = |message: &Json, name| message.text_at(&[name]).unwrap_or("").to_owned();
        messages
            .iter()
            .map(|m| (text(m, "role"), text(m, "state"), text(m, "content")))
            .collect()
    }

    pub fn state(&self, content: &str) -> String {
        let history = self.history();
        let message = history
            .iter()
            .find(|(role, _, text)| role == "user" && text == content);
        message.expect("the message is in the history").1.clone()
    }

    pub fn answers(&self) -> Vec<String> {
        let history = self.history().into_iter();
        history
            .filter(|(role, ..)| role == "assistant")
            .map(|(.., content)| content)
            .collect()
    }

    pub fn open_cards(&self) -> Vec<String> {
        let items = self.client.items("kind=todo&on_person=true").unwrap().body;
        let ids = items.get("items").unwrap().list().iter();
        ids.map(|item| item.text_at(&["id"]).unwrap().to_owned())
            .collect()
    }

    pub fn answer(&self, card: &str, option: &str) -> Response {
        self.client.answer(card, option, "mail: team").unwrap()
    }

    /// The state of the newest goal with its verified and planned steps.
    pub fn goal(&self) -> (String, Json, Json) {
        let items = self.client.items("kind=goal").unwrap().body;
        let goal = &items.get("items").unwrap().list()[0];
        let count = |name| goal.get("goal").unwrap().get(name).unwrap().clone();
        (
            goal.text_at(&["state"]).unwrap().to_owned(),
            count("tasks_verified"),
            count("tasks_planned"),
        )
    }

    /// The bytes a peer gets that does not use the client.
    pub fn raw(&self, request: &str) -> String {
        let mut stream = TcpStream::connect(self.server.addr()).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }
}

#[derive(Debug, Default)]
pub struct Talk {
    pub events: Vec<String>,
    pub delivery: Option<String>,
    /// The words that the start of the reply shows as the owner's.
    pub shown: Option<String>,
    pub deltas: Vec<String>,
    pub answer: Option<String>,
    pub fault: Option<String>,
    pub refused: Option<(u16, String)>,
}

pub fn message_id(id: Uuid) -> String {
    format!("agent:lina:{}", id.simple())
}

pub fn eventually(wanted: impl Fn() -> bool) {
    let until = Instant::now() + LIMIT;
    while !wanted() {
        assert!(Instant::now() < until, "it did not happen in time");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A receipt, whether the owner marks the goal as done, and the state of the goal before and after
/// the withdrawal of its request. A withdrawal stops a goal that is still open.
pub type ReceiptCase = (&'static str, bool, [&'static str; 2]);

pub const RECEIPTS: [ReceiptCase; 4] = [
    ("", false, ["waiting", "stopped"]),
    ("", true, ["done", "done"]),
    (" \n", false, ["waiting", "stopped"]),
    ("<1@mail>", false, ["done", "done"]),
];

/// Sends with the receipt, withdraws the request and starts the core again on the same journal.
pub fn withdraw_after_receipt(
    (receipt, marked, [before, after]): ReceiptCase,
    script: &Script,
    start: impl Fn() -> Host,
    withdraw: impl FnOnce(Uuid),
) {
    script.with(|state| state.send_results = [Ok(receipt.into())].into());
    let host = start();
    let (request, _) = host.say("send the salary");
    host.answer(&host.open_cards()[0], "approve");
    if marked {
        let goals = host.client.items("kind=goal").unwrap().body;
        let goal = goals.get("items").unwrap().list()[0].text_at(&["id"]);
        let path = format!("/api/lina/goals/items/{}/done", goal.unwrap());
        assert_eq!(host.client.call("POST", &path, None).unwrap().status, 200);
    }
    // The goal is judged after the answer to the approval.
    eventually(|| host.goal().0 == before);
    drop(host);
    assert_eq!(start().goal().0, before, "{receipt:?} after a restart");
    withdraw(request);
    for _ in 0..2 {
        assert_eq!(start().goal().0, after, "{receipt:?} withdrawn");
    }
}
