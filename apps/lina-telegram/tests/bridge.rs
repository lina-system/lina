// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Runs the built bridge against a Bot API and a core that listen on real sockets.

use lina_contract::{
    AgentId, ConversationId, OnceKey,
    delivery::{DeliveryLedger, Notification, Receipt, Report, Status},
};
use lina_telegram::{Json, dispatch_due};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const OWNER: i64 = 42;
const TOKEN: &str = "7:test-secret";

/// `None` closes the connection without an answer.
type Answer = Option<(u16, Json)>;

/// Serves each connection on its own thread, like the real services. Returns the address.
fn serve<S: Send + 'static>(
    state: &Arc<Mutex<S>>,
    handle: fn(&Mutex<S>, &str, &Json) -> Answer,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::clone(state);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let state = Arc::clone(&state);
            thread::spawn(move || {
                let mut stream = stream.unwrap();
                let Some((route, body)) = request(&stream) else {
                    return;
                };
                if let Some((status, body)) = handle(&state, &route, &body) {
                    let body = body.to_string();
                    // A killed bridge no longer listens.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
        }
    });
    address
}

fn request(stream: &TcpStream) -> Option<(String, Json)> {
    let mut from = BufReader::new(stream);
    let mut line = String::new();
    from.read_line(&mut line).ok()?;
    let route = line.split(' ').nth(1)?.to_owned();
    let mut length = 0;
    loop {
        line.clear();
        from.read_line(&mut line).ok()?;
        if line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body).ok()?;
    let body = match body.as_slice() {
        [] => Json::Null,
        body => Json::parse(std::str::from_utf8(body).ok()?).ok()?,
    };
    Some((route, body))
}

fn lock<S>(state: &Mutex<S>) -> MutexGuard<'_, S> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Sending {
    #[default]
    Works,
    /// Shows the message but keeps the caller waiting, then closes the connection.
    Hangs,
    /// Refuses the message without showing it.
    Refuses,
}

#[derive(Default)]
struct Telegram {
    updates: Vec<(i64, Json)>,
    /// The offsets asked for, without repeats.
    offsets: Vec<Option<i64>>,
    sending: Sending,
    shown: Vec<Json>,
    refused: usize,
    notices: Vec<Json>,
    cleared: Vec<i64>,
    /// Each changed text, with the number of messages shown before.
    edited: Vec<(usize, Json)>,
}

fn telegram(state: &Mutex<Telegram>, route: &str, body: &Json) -> Answer {
    let ok = |result| {
        Some((
            200,
            Json::object([("ok", Json::Bool(true)), ("result", result)]),
        ))
    };
    let method = route.strip_prefix(&format!("/bot{TOKEN}/")).unwrap();
    match method {
        "getUpdates" => {
            let offset = body.get("offset").as_i64();
            let mut held = lock(state);
            if held.offsets.last() != Some(&offset) {
                held.offsets.push(offset);
            }
            // An offset confirms everything before it for good.
            held.updates.retain(|(id, _)| Some(*id) >= offset);
            let updates: Vec<_> = held
                .updates
                .iter()
                .map(|(_, update)| update.clone())
                .collect();
            drop(held);
            if updates.is_empty() {
                thread::sleep(Duration::from_millis(50));
            }
            ok(Json::List(updates))
        }
        "sendMessage" => {
            let rows = body.get("reply_markup").get("inline_keyboard").as_list();
            for button in rows
                .into_iter()
                .flatten()
                .flat_map(|row| row.as_list().unwrap())
            {
                if button.get("callback_data").as_str().unwrap().len() > 64 {
                    let refusal =
                        r#"{"ok":false,"error_code":400,"description":"BUTTON_DATA_INVALID"}"#;
                    return Some((400, Json::parse(refusal).unwrap()));
                }
            }
            let mut held = lock(state);
            match held.sending {
                Sending::Works => {
                    held.shown.push(body.clone());
                    let id = held.shown.len() as i64;
                    ok(Json::object([("message_id", id.into())]))
                }
                Sending::Hangs => {
                    held.shown.push(body.clone());
                    drop(held);
                    wait("the hanging send to be let go", || {
                        lock(state).sending != Sending::Hangs
                    });
                    None
                }
                Sending::Refuses => {
                    held.refused += 1;
                    Some((
                        429,
                        Json::parse(
                            r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":1}}"#,
                        )
                        .unwrap(),
                    ))
                }
            }
        }
        "answerCallbackQuery" => {
            lock(state).notices.push(body.clone());
            ok(Json::Bool(true))
        }
        "editMessageText" => {
            let mut held = lock(state);
            let before = held.shown.len();
            held.edited.push((before, body.clone()));
            ok(Json::Bool(true))
        }
        "editMessageReplyMarkup" => {
            assert_eq!(body.get("reply_markup"), &Json::Null);
            let message = body.get("message_id").as_i64().unwrap();
            lock(state).cleared.push(message);
            ok(Json::Bool(true))
        }
        other => panic!("unexpected method {other}"),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Storing {
    #[default]
    Works,
    Fails,
    /// Answers 200 without naming the message, as another service on the port could.
    Stranger,
    /// Stores and closes the connection without an answer.
    LosesAnswer,
}

#[derive(Default)]
struct Core {
    storing: Storing,
    asked: usize,
    /// What was stored first under each key, in order.
    stored: Vec<(String, Json)>,
    /// The approvals that were carried out.
    executed: Vec<Json>,
    due: Vec<(Report, Json)>,
    /// The core's mark on a due text, by its key.
    own: BTreeMap<&'static str, Json>,
    /// What the core says about a press and answers to a messenger command.
    notice: Option<&'static str>,
    answer: Vec<Json>,
    /// The status and the state with which it shows any approval.
    approval: Option<(u16, &'static str)>,
    approvals_asked: usize,
    /// The messages of the conversation, and the message ids that were asked to stop.
    history: Vec<Json>,
    stopped: Vec<String>,
    goals: Vec<Json>,
    ledger: DeliveryLedger,
    attempts: BTreeMap<u64, Notification>,
    conversation: Vec<Report>,
    receipts: Vec<(String, String)>,
    /// How many seconds each of them says that Telegram asked to wait.
    waits: Vec<Json>,
}

fn core(state: &Mutex<Core>, route: &str, body: &Json) -> Answer {
    let mut held = lock(state);
    match route {
        "/api/lina/telegram/inbound" => {
            held.asked += 1;
            match held.storing {
                Storing::Fails => return Some((503, Json::Null)),
                Storing::Stranger => return Some((200, Json::object([]))),
                Storing::Works | Storing::LosesAnswer => {}
            }
            let key = body.get("key").as_str().unwrap().to_owned();
            if !held.stored.iter().any(|(stored, _)| *stored == key) {
                held.stored.push((key.clone(), body.clone()));
                if body.get("decision").as_str() == Some("approve") {
                    held.executed.push(body.clone());
                }
            }
            if held.storing == Storing::LosesAnswer {
                return None;
            }
            // Even the outcome of the act may be unknown. That is an answer, not a reason to act again.
            let mut reply = vec![
                ("accepted".to_owned(), key.as_str().into()),
                (
                    "notice".to_owned(),
                    held.notice.unwrap_or("outcome_unknown").into(),
                ),
            ];
            if body
                .get("text")
                .as_str()
                .is_some_and(|text| text.starts_with("/search"))
            {
                reply.push(("answer".to_owned(), Json::List(held.answer.clone())));
            }
            Some((200, Json::Object(reply)))
        }
        "/api/lina/telegram/outbox/claim" => {
            let send = held.claim().unwrap_or(Json::Null);
            Some((200, Json::object([("send", send)])))
        }
        "/api/lina/telegram/outbox/receipt" => {
            let outcome = body.get("outcome").as_str().unwrap().to_owned();
            let key = body.get("key").as_str().unwrap().to_owned();
            let core = &mut *held;
            let attempt = &core.attempts[&body.get("attempt").as_u64().unwrap()];
            match outcome.as_str() {
                "received" => core.ledger.reconcile(attempt, Receipt::Received),
                "not_received" => core.ledger.reconcile(attempt, Receipt::NotReceived),
                _ => false,
            };
            core.receipts.push((key, outcome));
            core.waits.push(body.get("retry_after").clone());
            Some((200, Json::object([])))
        }
        "/api/lina/agents/lina/talk?limit=100" => {
            let messages = Json::List(held.history.clone());
            Some((200, Json::object([("messages", messages)])))
        }
        "/api/lina/goals/items?kind=goal&final=false" => {
            let items = Json::List(held.goals.clone());
            Some((200, Json::object([("items", items)])))
        }
        other => {
            if let Some(message) = other.strip_prefix("/api/lina/agents/lina/talk/stop?message_id=")
            {
                held.stopped.push(message.to_owned());
                // The first answer is lost.
                return (held.stopped.len() > 1).then_some((204, Json::Null));
            }
            if other.starts_with("/api/lina/goals/items/") {
                held.approvals_asked += 1;
                let (status, state) = held.approval.unwrap_or((200, "done"));
                return Some((status, Json::object([("state", state.into())])));
            }
            panic!("unexpected route {other}")
        }
    }
}

impl Core {
    /// The reports stay due for ever, so only the ledger prevents a second alert.
    fn claim(&mut self) -> Option<Json> {
        let mut handed = None;
        for (report, approval) in &self.due {
            let attempt = dispatch_due(
                &mut self.ledger,
                report.clone(),
                |report| self.conversation.push(report.clone()),
                |report| handed = Some((report.text.clone(), approval.clone())),
            );
            if let Some(attempt) = attempt {
                let (text, approval) = handed?;
                let number = self.attempts.len() as u64 + 1;
                let send = Json::object([
                    ("key", attempt.key().as_str().into()),
                    ("attempt", number.into()),
                    ("text", text.as_str().into()),
                    ("approval", approval),
                    (
                        "own",
                        self.own
                            .get(attempt.key().as_str())
                            .cloned()
                            .unwrap_or(Json::Null),
                    ),
                ]);
                self.attempts.insert(number, attempt);
                return Some(send);
            }
        }
        None
    }

    fn status(&self, key: &str) -> Option<Status> {
        self.ledger.status(&OnceKey::new(key).unwrap())
    }
}

fn report(key: &str) -> Report {
    Report {
        key: OnceKey::new(key).unwrap(),
        conversation: ConversationId::new("camp").unwrap(),
        agent: AgentId::new("river").unwrap(),
        promised_at: SystemTime::UNIX_EPOCH,
        kind: "water level".into(),
        text: format!("{key}: 강 수위 \"그대로\""),
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

struct World {
    folder: PathBuf,
    telegram: Arc<Mutex<Telegram>>,
    core: Arc<Mutex<Core>>,
    addresses: [String; 2],
    bridge: Option<Child>,
}

impl World {
    fn new(name: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("lina-telegram-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("bot"), format!("{TOKEN}\n")).unwrap();
        std::fs::write(folder.join("core"), "app-token\n").unwrap();
        let (telegram_state, core_state) = (Arc::default(), Arc::default());
        let addresses = [
            serve(&telegram_state, telegram),
            serve(&core_state, core) + "/api/lina",
        ];
        Self {
            folder,
            telegram: telegram_state,
            core: core_state,
            addresses,
            bridge: None,
        }
    }

    fn start(&mut self) {
        self.start_with(&[]);
    }

    fn start_with(&mut self, options: &[&str]) {
        self.crash();
        let [telegram, core] = &self.addresses;
        let child = Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
            .current_dir(&self.folder)
            .args(["--bot-api", telegram, "--bot-token-file", "bot"])
            .args(["--core", core, "--core-token-file", "core"])
            .args(["--owner", &OWNER.to_string(), "--offset-file", "offset"])
            .args(options)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.bridge = Some(child);
    }

    /// Ends the bridge with no chance to clean up.
    fn crash(&mut self) {
        if let Some(mut bridge) = self.bridge.take() {
            bridge.kill().unwrap();
            bridge.wait().unwrap();
        }
    }

    fn telegram(&self) -> MutexGuard<'_, Telegram> {
        lock(&self.telegram)
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        lock(&self.core)
    }

    fn update(&self, id: i64, content: &str) {
        let update = Json::parse(&format!(r#"{{"update_id":{id},{content}}}"#)).unwrap();
        self.telegram().updates.push((id, update));
    }

    fn says(&self, id: i64, from: i64, text: &str) {
        self.update(
            id,
            &format!(
                r#""message":{{"message_id":{id},"from":{{"id":{from}}},"chat":{{"id":{from}}},"text":"{text}"}}"#
            ),
        );
    }

    fn presses(&self, id: i64, from: i64, message: i64, data: &str) {
        self.update(
            id,
            &format!(
                r#""callback_query":{{"id":"press-{id}","from":{{"id":{from}}},"message":{{"message_id":{message},"chat":{{"id":{OWNER}}}}},"data":"{data}"}}"#
            ),
        );
    }

    fn saved_offset(&self) -> Option<i64> {
        let text = std::fs::read_to_string(self.folder.join("offset")).ok()?;
        text.split(' ').nth(1)?.parse().ok()
    }

    fn passes(&self, offset: i64) {
        wait("the offset to move", || {
            self.telegram().offsets.last() == Some(&Some(offset))
        });
        assert_eq!(self.saved_offset(), Some(offset));
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.crash();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn the_offset_moves_only_after_the_core_stored_the_message_even_across_a_crash() {
    let mut world = World::new("offset");
    world.says(10, OWNER, "첫 번째");
    for storing in [Storing::Fails, Storing::Stranger, Storing::LosesAnswer] {
        world.core().storing = storing;
        let asked = world.core().asked;
        world.start();
        wait("the core to be asked twice", || {
            world.core().asked >= asked + 2
        });
        world.crash();
        assert_eq!(world.saved_offset(), None);
        assert_eq!(world.telegram().offsets, [None]);
    }
    assert_eq!(world.core().stored.len(), 1, "stored without an answer");

    world.core().storing = Storing::Works;
    world.start();
    world.passes(11);
    world.says(11, 666, "not the owner");
    world.says(12, OWNER, "두 번째");
    world.passes(13);
    world.start();
    world.says(13, OWNER, "세 번째");
    world.passes(14);

    let texts: Vec<_> = world
        .core()
        .stored
        .iter()
        .map(|(_, body)| body.get("text").as_str().unwrap().to_owned())
        .collect();
    assert_eq!(texts, ["첫 번째", "두 번째", "세 번째"]);
}

#[test]
fn a_pressed_button_uses_the_approval_once_through_lost_answers_and_second_presses() {
    press_twice("approval", "goal:7");
}

#[test]
fn an_approval_id_longer_than_a_button_allows_works_the_same_after_a_restart() {
    press_twice("long-approval", &"goal:7/".repeat(30));
}

fn press_twice(name: &str, id: &str) {
    let mut world = World::new(name);
    let approval = format!(r#"{{"id":"{id}","version":3,"approve":"승인","decline":"거절"}}"#);
    world
        .core()
        .due
        .push((report("ask"), Json::parse(&approval).unwrap()));
    world.start();
    wait("the request", || !world.telegram().shown.is_empty());
    let shown = world.telegram().shown[0].clone();
    assert_eq!(shown.get("chat_id").as_i64(), Some(OWNER));
    let rows = shown.get("reply_markup").get("inline_keyboard");
    let buttons = rows.as_list().unwrap()[0].as_list().unwrap();
    let data = |index: usize| buttons[index].get("callback_data").as_str().unwrap();
    assert_eq!(buttons[0].get("text").as_str(), Some("승인"));
    assert_eq!(buttons[1].get("text").as_str(), Some("거절"));

    world.core().storing = Storing::LosesAnswer;
    world.presses(20, 666, 1, data(1));
    world.presses(21, OWNER, 1, data(0));
    wait("the press to be repeated", || world.core().asked >= 2);
    world.start();
    wait("the press after a restart", || world.core().asked >= 3);
    assert!(world.telegram().notices.is_empty(), "nothing is confirmed");

    world.core().storing = Storing::Works;
    world.presses(22, OWNER, 1, data(1));
    world.passes(23);
    wait("both presses to be answered", || {
        world.telegram().cleared == [1, 1]
    });
    let core = world.core();
    assert_eq!(core.stored.len(), 1, "one key for both buttons");
    assert_eq!(core.executed.len(), 1);
    assert_eq!(core.executed[0].get("approval").as_str(), Some(id));
    assert_eq!(core.executed[0].get("version").as_u64(), Some(3));
    for (notice, press) in world
        .telegram()
        .notices
        .iter()
        .zip(["press-21", "press-22"])
    {
        assert_eq!(notice.get("callback_query_id").as_str(), Some(press));
        assert_eq!(notice.get("text").as_str(), Some("outcome_unknown"));
    }
}

#[test]
fn a_hanging_send_blocks_neither_messages_nor_buttons_and_is_never_sent_again() {
    let mut world = World::new("hanging");
    world.telegram().sending = Sending::Hangs;
    world.core().due.push((report("stuck"), Json::Null));
    world.start();
    wait("the send to hang", || !world.telegram().shown.is_empty());

    world.says(30, OWNER, "듣고 있어?");
    world.presses(31, OWNER, 9, "d:1:other");
    wait("the button to be answered", || {
        !world.telegram().cleared.is_empty()
    });
    world.passes(32);
    assert_eq!(world.core().stored.len(), 2);
    assert!(world.core().receipts.is_empty(), "the send still hangs");

    world.telegram().sending = Sending::Works;
    wait("the unknown outcome", || !world.core().receipts.is_empty());
    let unknown = ("stuck".to_owned(), "outcome_unknown".to_owned());
    assert_eq!(world.core().receipts, [unknown]);

    world.start();
    world.core().due.push((report("next"), Json::Null));
    wait("the next send", || {
        world.core().status("next") == Some(Status::Sent)
    });
    assert_eq!(world.core().status("stuck"), Some(Status::OutcomeUnknown));
    assert_eq!(world.telegram().shown.len(), 2, "one per report");
}

#[test]
fn a_crash_during_a_send_does_not_repeat_it() {
    let mut world = World::new("crash");
    world.telegram().sending = Sending::Hangs;
    world.core().due.push((report("one"), Json::Null));
    world.start();
    wait("the send to hang", || !world.telegram().shown.is_empty());
    world.crash();
    world.telegram().sending = Sending::Works;
    world.core().due.push((report("two"), Json::Null));
    world.start();
    wait("the other send", || {
        world.core().status("two") == Some(Status::Sent)
    });
    assert_eq!(world.core().status("one"), Some(Status::OutcomeUnknown));
    assert_eq!(world.telegram().shown.len(), 2);
}

#[test]
fn a_refused_send_goes_out_once_when_telegram_takes_it() {
    let mut world = World::new("refused");
    world.telegram().sending = Sending::Refuses;
    world.core().due.push((report("busy"), Json::Null));
    world.start();
    wait("a refusal", || world.telegram().refused > 0);
    world.telegram().sending = Sending::Works;
    wait("the send", || {
        world.core().status("busy") == Some(Status::Sent)
    });
    {
        let core = world.core();
        assert_eq!(core.waits[0].as_i64(), Some(1));
        assert_eq!(core.waits.last(), Some(&Json::Null));
    }
    let telegram = world.telegram();
    assert_eq!(telegram.shown.len(), 1);
    assert_eq!(
        telegram.shown[0].get("text").as_str(),
        Some(report("busy").text.as_str())
    );
}

#[test]
fn stop_and_goals_are_carried_out_and_never_become_messages() {
    let mut world = World::new("commands");
    let message = |id: &str, state: &str| {
        Json::object([
            ("id", id.into()),
            ("role", "user".into()),
            ("state", state.into()),
        ])
    };
    world.core().history = vec![
        message("agent:lina:1", "complete"),
        message("agent:lina:2", "running"),
        Json::object([("id", "note".into()), ("role", "assistant".into())]),
    ];
    world.core().goals = vec![
        Json::parse(
            r#"{"title":"표지 고르기","state":"running","goal":{"tasks_verified":1,"tasks_planned":3}}"#,
        )
        .unwrap(),
    ];
    world.start_with(&["--language", "ko"]);
    world.says(40, OWNER, "/stop@lina_bot");
    world.says(41, OWNER, "/goals");
    wait("both answers", || world.telegram().shown.len() == 2);
    let kept = |world: &World| std::fs::read_to_string(world.folder.join("offset.stop"));
    let first_stop = kept(&world).unwrap();
    world.core().history.clear();
    world.core().goals.clear();
    world.says(42, OWNER, "/stop");
    world.says(43, OWNER, "/goals");
    wait("two more answers", || world.telegram().shown.len() == 4);
    let empty_stop = kept(&world).unwrap();
    let shown: Vec<_> = world
        .telegram()
        .shown
        .iter()
        .map(|sent| sent.get("text").as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        shown,
        [
            "답변을 멈추도록 했어요.",
            "- 표지 고르기 [진행 중] 3단계 중 1단계 확인",
            "멈출 답변이 없어요.",
            "진행 중인 목표가 없어요.",
        ]
    );
    // Asked again after the lost answer, for the same message.
    assert_eq!(world.core().stopped, ["agent%3Alina%3A2"; 2]);
    assert!(world.core().stored.is_empty());

    // The bridge ended before it saved the offset, and meanwhile a newer reply has started. The first repeat names the
    // old message again, the second one had found nothing to stop.
    for (id, kept) in [(40, &first_stop), (42, &empty_stop)] {
        world.crash();
        std::fs::remove_file(world.folder.join("offset")).unwrap();
        std::fs::write(world.folder.join("offset.stop"), kept).unwrap();
        world.core().history = vec![message("agent:lina:3", "running")];
        world.telegram().updates.clear();
        let before = world.telegram().shown.len();
        world.says(id, OWNER, "/stop");
        world.start();
        wait("the repeated stop", || {
            world.telegram().shown.len() > before
        });
        assert_eq!(world.core().stopped, ["agent%3Alina%3A2"; 3]);
    }

    world.says(44, 666, "/stop");
    world.update(
        45,
        &format!(
            r#""message":{{"message_id":45,"from":{{"id":{OWNER}}},"chat":{{"id":{OWNER}}},"text":"/stop","forward_origin":{{"type":"user"}}}}"#
        ),
    );
    world.says(46, OWNER, "/stopping is hard");
    world.passes(47);
    assert_eq!(world.core().stored.len(), 2, "these are messages");
    assert_eq!(world.core().stopped.len(), 3);
}

#[test]
fn the_buttons_stay_until_the_core_says_that_the_approval_is_closed() {
    let mut world = World::new("open");
    world.core().notice = Some("Nothing was sent: the account is not confirmed to be the owner's");
    world.start_with(&["--language", "ko"]);
    let undecided = [(200, "waiting"), (503, ""), (404, "")];
    for (id, approval) in (50..).zip(undecided) {
        world.core().approval = Some(approval);
        let asked = world.core().approvals_asked;
        world.presses(id, OWNER, 9, "a:1:open");
        wait("the approval to be looked up", || {
            world.core().approvals_asked > asked || !world.telegram().cleared.is_empty()
        });
    }
    // One thread answers the presses in order, so an early removal would show before this one.
    world.core().approval = Some((200, "done"));
    world.presses(53, OWNER, 10, "a:1:open");
    wait("the buttons to go", || !world.telegram().cleared.is_empty());
    let telegram = world.telegram();
    assert_eq!(telegram.cleared, [10]);
    assert_eq!(telegram.notices.len(), 4);
    assert_eq!(
        telegram.notices[0].get("text").as_str(),
        Some("보내지 않았어요: 보내는 계정이 본인 것인지 확인되지 않았어요.")
    );
}

#[test]
fn the_owner_reads_korean_buttons_and_local_times() {
    let mut world = World::new("words");
    let approval = r#"{"id":"goal:7","version":1,"approve":"Approve","decline":"Reject"}"#;
    world
        .core()
        .due
        .push((report("ask"), Json::parse(approval).unwrap()));
    world.core().answer =
        vec!["1. 2024-02-29 15:02 UTC, team (im/me)\n   mina: 2024-02-29 15:02 UTC".into()];
    // An agent may write what the core also says. Its words stay.
    let mut reply = report("reply");
    reply.text = "No rooms.".into();
    world.core().due.push((reply, Json::Null));
    world.start();
    wait("the request and the reply", || {
        world.telegram().shown.len() == 2
    });
    assert_eq!(
        world.telegram().shown[1].get("text").as_str(),
        Some("No rooms.")
    );
    let request = world.telegram().shown[0].clone();
    let rows = request.get("reply_markup").get("inline_keyboard");
    let buttons = rows.as_list().unwrap()[0].as_list().unwrap();
    let words: Vec<_> = buttons.iter().map(|b| b.get("text").as_str()).collect();
    assert_eq!(words, [Some("승인"), Some("거절")]);

    // Korean time needs no option, and another zone can be chosen.
    for (id, options, time) in [
        (60, &[][..], "2024-03-01 00:02 KST"),
        (
            61,
            &["--utc-offset", "-05:30"],
            "2024-02-29 09:32 UTC-05:30",
        ),
    ] {
        world.start_with(options);
        let before = world.telegram().shown.len();
        world.says(id, OWNER, "/search team");
        wait("the answer", || world.telegram().shown.len() > before);
        assert_eq!(
            world.telegram().shown[before].get("text").as_str(),
            Some(&*format!(
                "1. {time}, team (im/me)\n   mina: 2024-02-29 15:02 UTC"
            ))
        );
    }
}

#[test]
fn a_long_approval_is_asked_in_korean_before_its_buttons_and_an_equal_reply_stays() {
    let mut world = World::new("long-question");
    let question = "Send this from me to mail: mina?";
    let first = format!("{question}\n\n{}", "가".repeat(4096 - question.len() - 2));
    // An agent quotes the approval. Only the core's mark on the last part tells the two apart.
    let approval = r#"{"id":"card","version":1,"approve":"Approve","decline":"Reject"}"#;
    for (key, text, approval) in [
        ("reply:0", first.as_str(), Json::Null),
        ("reply:1", "나머지", Json::Null),
        ("card:0", first.as_str(), Json::Null),
        ("card:1", "나머지", Json::parse(approval).unwrap()),
    ] {
        let mut part = report(key);
        part.text = text.into();
        world.core().due.push((part, approval));
    }
    world.start_with(&["--language", "ko"]);
    wait("all parts", || world.telegram().shown.len() == 4);
    let telegram = world.telegram();
    assert_eq!(telegram.shown[0].get("text").as_str(), Some(&*first));
    let [(before, edit)] = telegram.edited.as_slice() else {
        panic!("one question is changed");
    };
    assert_eq!(*before, 3, "before the buttons");
    assert_eq!(edit.get("message_id").as_i64(), Some(3));
    let korean = first.replace(question, "보낼까요?\n계정: me\n받는 곳: mail: mina");
    assert_eq!(edit.get("text").as_str(), Some(&*korean));
    assert!(korean.encode_utf16().count() <= 4096);
}

#[test]
fn an_alert_is_korean_only_with_the_core_s_mark() {
    let mut world = World::new("alerts");
    let failed = "The reply failed: scripted";
    let long = "\u{1f600}".repeat(2048);
    let mark = |text: &str| Json::parse(text).unwrap();
    let finished = mark(&format!(
        r#"{{"code":"work_finished","title":"사진 정리","detail":"{long}"}}"#
    ));
    let alerts = [
        ("agent", failed, None, failed),
        (
            "core",
            failed,
            Some(mark(r#"{"code":"reply_failed","detail":"scripted"}"#)),
            "답변하지 못했어요: scripted",
        ),
        (
            "cut-off",
            "Could not finish.",
            Some(mark(
                r#"{"code":"work_failed","title":"a","detail":"b","exit_code":3}"#,
            )),
            "작업을 끝내지 못했어요 (종료 코드 3): \"a\"\nb",
        ),
        // What a newer core may send.
        (
            "newer",
            "Something new.",
            Some(mark(r#"{"code":"something_new"}"#)),
            "Something new.",
        ),
    ];
    for (key, text, own, _) in &alerts {
        let mut alert = report(key);
        alert.text = (*text).into();
        let mut core = world.core();
        core.due.push((alert, Json::Null));
        core.own.extend(own.clone().map(|own| (*key, own)));
    }
    world.core().due.push((report("long"), Json::Null));
    world.core().own.insert("long", finished);
    world.start();
    wait("the alerts", || world.telegram().shown.len() == 5);
    let telegram = world.telegram();
    let shown = |index: usize| telegram.shown[index].get("text").as_str().unwrap();
    for (index, (key, .., wanted)) in alerts.iter().enumerate() {
        assert_eq!(shown(index), *wanted, "{key}");
    }
    let long = shown(4);
    assert!(long.starts_with("작업을 마쳤어요: \"사진 정리\"\n\u{1f600}"));
    assert!(long.ends_with("\u{1f600}…"));
    assert!((4095..=4096).contains(&long.encode_utf16().count()));
}
