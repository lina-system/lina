// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One bot between Telegram and the core. The core keeps the ledger, the schedule, the approvals and the content.
//! [`Words`] shows its fixed sentences and its times in the owner's language and time zone.
//!
//! The bridge posts JSON to three core routes:
//!
//! - `telegram/inbound` stores a message or a pressed button under its once `key` and answers
//!   `{"accepted": key, "notice": text?, "answer": [text]?}`. A repeated key runs nothing twice. The chat shows a
//!   `notice` for a pressed button and an `answer` to a messenger command, which the core does not keep.
//! - `telegram/outbox/claim` reserves the next due send as
//!   `outcome_unknown` and answers `{"send": {"key", "attempt", "text", "approval"?, "own"?} | null}`. An approval
//!   carries `id`, `version` and the button words `approve` and `decline`. `own` marks an alert that the core wrote
//!   itself, `{"code", "title"?, "detail"?, "exit_code"?}`, and `text` is the same in English.
//! - `telegram/outbox/receipt` takes the `outcome` of one attempt: `received`, `not_received` or `outcome_unknown`.
//!   Only `not_received` lets the core hand the same key out again. Its `error_code` is Telegram's, so the core can
//!   give up on a send that Telegram will never take, and its `retry_after` is how many seconds Telegram asked to wait.
//!
//! It also uses routes of the app API. `/stop` reads `agents/lina/talk` and posts to its `stop`, `/goals` reads
//! `goals/items`, and after a pressed button `goals/items/<approval>` tells whether the approval is closed.

use crate::button::{Button, LongIds};
use crate::commands::{self, AGENT, Command, encode};
use crate::http::{CallError, Endpoint, Reply};
use crate::json::Json;
use crate::offset::{Offset, beside, replace};
use crate::words::{Words, split};
use lina_contract::{ApprovalId, OnceKey};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread;
use std::time::{Duration, SystemTime};

const POLL_SECONDS: u64 = 30;
const POLL: Duration = Duration::from_secs(POLL_SECONDS + 10);
const CALL: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_secs(1);
/// Telegram's limit for the text shown after a button is pressed.
const MAX_NOTICE: usize = 200;
/// Answers waiting for Telegram, for buttons and for commands. More than this are dropped, because the core already has the decision
/// and a command can be repeated.
const MAX_ANSWERS: usize = 64;

pub struct Bridge {
    telegram: Endpoint,
    core: Endpoint,
    bot: i64,
    owner: i64,
    offset: Offset,
    /// Names the message that the last `/stop` was for.
    stop: PathBuf,
    long_ids: LongIds,
    words: Words,
}

/// Parts of the bridge that work alone, so a send that hangs holds back neither the owner's messages nor a button.
#[derive(Clone, Copy)]
enum Worker {
    Receive,
    Send,
    Answer,
    Show,
}

/// Reports the end of a worker even when it panics.
struct Ended(Worker, Sender<Worker>);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.1.send(self.0);
    }
}

/// What the chat shows once the core has taken a pressed button.
struct Answer {
    callback: String,
    notice: Option<String>,
    approval: ApprovalId,
    /// The message with the buttons, which go away once the approval is closed.
    message: Option<i64>,
}

/// Where the threads that answer the owner take their work from.
struct Waiting {
    pressed: SyncSender<Answer>,
    shown: SyncSender<Vec<String>>,
}

/// An update in the form the core stores.
struct Inbound {
    key: OnceKey,
    body: Json,
    answer: Option<Answer>,
}

impl Bridge {
    /// `owner` is the only account whose messages and buttons count, and the only chat that is written to.
    pub fn new(
        telegram: &str,
        token: &str,
        core: &str,
        core_token: &str,
        owner: i64,
        offset: &Path,
        words: Words,
    ) -> Result<Self, String> {
        let bot = token
            .split_once(':')
            .filter(|(_, secret)| {
                let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
                !secret.is_empty() && secret.bytes().all(allowed)
            })
            .and_then(|(id, _)| id.parse().ok())
            .filter(|bot| *bot > 0)
            .ok_or("the bot token is not valid")?;
        if core_token.is_empty() || !core_token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("the core token is not valid".into());
        }
        if owner <= 0 {
            return Err("the owner must be a Telegram user id".into());
        }
        Ok(Self {
            telegram: Endpoint::new(telegram)
                .map_err(|error| format!("Bot API {error}"))?
                .under(&format!("/bot{token}")),
            core: Endpoint::new(core)
                .map_err(|error| format!("core {error}"))?
                .header("x-lina-token", core_token)
                .header("x-lina-client", "telegram"),
            bot,
            owner,
            words,
            stop: beside(offset, ".stop"),
            long_ids: LongIds::new(beside(offset, ".approvals")),
            offset: Offset::load(offset, bot)
                .map_err(|error| format!("cannot read the offset file: {error}"))?,
        })
    }

    /// Works until a part of it stops, which only a fault does. The service manager starts it again.
    pub fn run(self) -> &'static str {
        let (ended, end) = mpsc::channel();
        let (pressed, presses) = mpsc::sync_channel(MAX_ANSWERS);
        let (shown, texts) = mpsc::sync_channel(MAX_ANSWERS);
        let waiting = Waiting { pressed, shown };
        let mut sender = Outbound {
            telegram: self.telegram.clone(),
            core: self.core.clone(),
            bot: self.bot,
            owner: self.owner,
            long_ids: self.long_ids.clone(),
            words: self.words,
            first: None,
        };
        let (telegram, owner) = (self.telegram.clone(), self.owner);
        let chat = telegram.clone();
        let core = self.core.clone();
        start(Worker::Receive, &ended, move || self.receive(&waiting));
        start(Worker::Send, &ended, move || sender.work());
        start(Worker::Answer, &ended, move || {
            answer(&telegram, &core, owner, &presses);
        });
        start(Worker::Show, &ended, move || show(&chat, owner, &texts));
        match end.recv() {
            Ok(Worker::Receive) => "receiving stopped",
            Ok(Worker::Send) => "sending stopped",
            Ok(Worker::Show) => "answering commands stopped",
            Ok(Worker::Answer) | Err(_) => "answering buttons stopped",
        }
    }

    fn receive(mut self, waiting: &Waiting) {
        loop {
            let mut ask = vec![
                ("timeout".to_owned(), POLL_SECONDS.into()),
                (
                    "allowed_updates".to_owned(),
                    Json::List(vec!["message".into(), "callback_query".into()]),
                ),
            ];
            if let Some(offset) = self.offset.current(SystemTime::now()) {
                ask.push(("offset".to_owned(), offset.into()));
            }
            let updates = match call(&self.telegram, "getUpdates", &Json::Object(ask), POLL) {
                Ok(updates) => updates,
                Err(failure) => {
                    log("getUpdates", &failure);
                    thread::sleep(failure.wait());
                    continue;
                }
            };
            for update in updates.as_list().unwrap_or_default() {
                let Some(id) = update.get("update_id").as_i64() else {
                    log("getUpdates", &"an update has no id");
                    thread::sleep(RETRY);
                    break;
                };
                let stored = match self.command(update) {
                    Some((key, command)) => Some((None, split(&self.carry_out(&key, command)))),
                    None => self.inbound(update).map(|inbound| self.store(inbound)),
                };
                // Not written down, so this update and the ones after it are asked for again.
                // The core knows their keys.
                if let Err(error) = self.offset.pass(id, SystemTime::now()) {
                    log("offset", &error);
                    thread::sleep(RETRY);
                    break;
                }
                let Some((pressed, shown)) = stored else {
                    continue;
                };
                if let Some(answer) = pressed
                    && waiting.pressed.try_send(answer).is_err()
                {
                    log("answerCallbackQuery", &"dropped, too many are waiting");
                }
                if !shown.is_empty() && waiting.shown.try_send(shown).is_err() {
                    log("an answer", &"dropped, too many are waiting");
                }
            }
        }
    }

    /// Asks until the core has the update. Its key makes asking again safe, and a later
    /// update must not overtake it. Returns what the chat shows for it.
    fn store(&self, inbound: Inbound) -> (Option<Answer>, Vec<String>) {
        loop {
            match self.core.post("telegram/inbound", &inbound.body, CALL) {
                // The key has to come back, so another service on this port cannot confirm a message by accident.
                Ok(reply)
                    if reply.is_success()
                        && reply.body.get("accepted").as_str() == Some(inbound.key.as_str()) =>
                {
                    let pressed = inbound.answer.map(|answer| Answer {
                        notice: reply
                            .body
                            .get("notice")
                            .as_str()
                            .map(|notice| shorten(&self.words.notice(notice))),
                        ..answer
                    });
                    let shown = reply.body.get("answer").as_list().unwrap_or_default();
                    let shown: Vec<_> = shown.iter().filter_map(Json::as_str).collect();
                    if shown.is_empty() {
                        return (pressed, Vec::new());
                    }
                    let command = inbound.body.get("text").as_str().unwrap_or_default();
                    return (pressed, self.words.answer(commands::name(command), &shown));
                }
                Ok(reply) => log("core did not store an update, status", &reply.status),
                Err(error) => log("core", &error),
            }
            thread::sleep(RETRY);
        }
    }

    /// Whether the owner wrote or pressed this in their private chat with the bot.
    fn owned(&self, from: &Json, message: &Json) -> bool {
        from.get("id").as_i64() == Some(self.owner)
            && message.get("chat").get("id").as_i64() == Some(self.owner)
    }

    fn message_key(&self, message: &Json) -> Option<OnceKey> {
        let id = message.get("message_id").as_i64()?;
        OnceKey::new(format!("telegram:{}:message:{id}", self.bot)).ok()
    }

    /// A command that the owner typed. One in a forwarded message or a caption goes to the core like any other text.
    fn command(&self, update: &Json) -> Option<(OnceKey, Command)> {
        let message = update.get("message");
        let typed = self.owned(message.get("from"), message)
            && message.get("forward_origin") == &Json::Null;
        let command = typed.then(|| Command::read(message.get("text").as_str()?))??;
        Some((self.message_key(message)?, command))
    }

    /// Returns what the chat shows. The words do not become part of the conversation.
    fn carry_out(&self, key: &OnceKey, command: Command) -> String {
        let refused = |status| {
            let korean = format!("코어가 이 명령을 받지 않았어요 (상태 {status}).");
            let english = format!("The core refused this command (status {status}).");
            self.words.pick(&korean, &english).to_owned()
        };
        match command {
            Command::Goals => {
                match self.settled(|core| core.get("goals/items?kind=goal&final=false", CALL)) {
                    Ok(items) => commands::goals(&items, self.words),
                    Err(status) => refused(status),
                }
            }
            Command::Stop => {
                let talk = format!("agents/{AGENT}/talk");
                let message = match self.target(key, &talk) {
                    Ok(message) => message,
                    Err(status) => return refused(status),
                };
                let Some(message) = message else {
                    let words = self.words.pick("멈출 답변이 없어요.", "Nothing to stop.");
                    return words.to_owned();
                };
                let stop = format!("{talk}/stop?message_id={}", encode(&message));
                match self.settled(|core| core.post(&stop, &Json::object([]), CALL)) {
                    Ok(_) => {
                        let words = ("답변을 멈추도록 했어요.", "Asked Lina to stop.");
                        self.words.pick(words.0, words.1).to_owned()
                    }
                    Err(status) => refused(status),
                }
            }
        }
    }

    /// The message that the `/stop` with this key ends, or `None` when nothing was pending. The choice is on disk before
    /// anything is stopped, so the same update after a crash cannot end a newer reply.
    fn target(&self, key: &OnceKey, talk: &str) -> Result<Option<String>, u16> {
        let kept = std::fs::read_to_string(&self.stop).unwrap_or_default();
        let kept = Json::parse(&kept).unwrap_or(Json::Null);
        if kept.get("key").as_str() == Some(key.as_str()) {
            return Ok(kept.get("message").as_str().map(str::to_owned));
        }
        let history = self.settled(|core| core.get(&format!("{talk}?limit=100"), CALL))?;
        let message = commands::pending(&history);
        let choice = Json::object([
            ("key", key.as_str().into()),
            ("message", message.map_or(Json::Null, Json::from)),
        ]);
        while let Err(error) = replace(&self.stop, &choice.to_string()) {
            log("the message to stop", &error);
            thread::sleep(RETRY);
        }
        Ok(message.map(str::to_owned))
    }

    /// Asks until the core answers, or gives the status with which it refuses. Asking again must be safe.
    fn settled(&self, ask: impl Fn(&Endpoint) -> Result<Reply, CallError>) -> Result<Json, u16> {
        loop {
            match ask(&self.core) {
                Ok(reply) if reply.is_success() => return Ok(reply.body),
                Ok(reply) if (400..500).contains(&reply.status) => return Err(reply.status),
                Ok(reply) => log("core did not take a command, status", &reply.status),
                Err(error) => log("core", &error),
            }
            thread::sleep(RETRY);
        }
    }

    /// `None` for anything that is not the owner's own message or button in their private chat with the bot.
    fn inbound(&self, update: &Json) -> Option<Inbound> {
        let message = update.get("message");
        if self.owned(message.get("from"), message) {
            let key = self.message_key(message)?;
            let text = match message.get("text") {
                Json::Null => message.get("caption"),
                text => text,
            };
            let body = Json::object([
                ("key", key.as_str().into()),
                ("kind", "message".into()),
                ("text", text.clone()),
                // Someone else's words are never the owner's instruction.
                (
                    "forwarded",
                    Json::Bool(message.get("forward_origin") != &Json::Null),
                ),
                ("message", message.clone()),
            ]);
            return Some(Inbound {
                key,
                body,
                answer: None,
            });
        }
        let pressed = update.get("callback_query");
        let message = pressed.get("message");
        if !self.owned(pressed.get("from"), message) {
            return None;
        }
        let callback = pressed.get("id").as_str()?.to_owned();
        let data = pressed.get("data").as_str()?;
        let Some(button) = Button::read(data, &self.long_ids) else {
            log("a pressed button names no known approval", &data);
            return None;
        };
        // Both buttons share the key. Whichever the core stores first uses the approval up.
        let key = OnceKey::new(format!(
            "telegram:{}:approval:{}:{}",
            self.bot, button.version, button.approval
        ))
        .ok()?;
        let body = Json::object([
            ("key", key.as_str().into()),
            ("kind", "approval".into()),
            ("approval", button.approval.as_str().into()),
            ("version", button.version.into()),
            ("decision", button.decision().into()),
        ]);
        Some(Inbound {
            key,
            body,
            answer: Some(Answer {
                callback,
                notice: None,
                approval: button.approval,
                message: message.get("message_id").as_i64(),
            }),
        })
    }
}

fn start(worker: Worker, ended: &Sender<Worker>, work: impl FnOnce() + Send + 'static) {
    let ended = Ended(worker, ended.clone());
    thread::spawn(move || {
        let _ended = ended;
        work();
    });
}

fn log(what: &str, detail: &dyn std::fmt::Display) {
    eprintln!("lina-telegram: {what}: {detail}");
}

/// Telegram counts UTF-16 units.
fn shorten(text: &str) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|ch| {
            units += ch.len_utf16();
            units <= MAX_NOTICE
        })
        .collect()
}

/// Why a Bot API call gave no result.
enum Failure {
    /// Telegram did not do it.
    Refused {
        code: Option<i64>,
        reason: String,
        wait: Option<Duration>,
    },
    /// Telegram may have done it.
    Unknown(String),
}

impl Failure {
    fn wait(&self) -> Duration {
        match self {
            Self::Refused { wait, .. } => wait.unwrap_or(RETRY).max(RETRY),
            Self::Unknown(_) => RETRY,
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused { reason, .. } => write!(f, "refused: {reason}"),
            Self::Unknown(reason) => write!(f, "outcome unknown: {reason}"),
        }
    }
}

fn call(telegram: &Endpoint, method: &str, body: &Json, limit: Duration) -> Result<Json, Failure> {
    let Reply { status, body } =
        telegram
            .post(method, body, limit)
            .map_err(|error| match error {
                CallError::NotSent(error) => Failure::Refused {
                    code: None,
                    reason: error.to_string(),
                    wait: None,
                },
                CallError::Lost(error) => Failure::Unknown(error.to_string()),
            })?;
    if body.get("ok") == &Json::Bool(true) {
        return Ok(body.get("result").clone());
    }
    let reason = body
        .get("description")
        .as_str()
        .unwrap_or("no reason given");
    match body.get("error_code").as_i64() {
        Some(code) if (400..500).contains(&code) => Err(Failure::Refused {
            code: Some(code),
            reason: reason.to_owned(),
            wait: body
                .get("parameters")
                .get("retry_after")
                .as_u64()
                .map(Duration::from_secs),
        }),
        // A server error or a stranger's page says nothing about the call.
        _ => Err(Failure::Unknown(format!("status {status}, {reason}"))),
    }
}

/// Whether nothing is left to decide. Without a clear answer the buttons stay: a press on a closed approval only
/// tells what became of it, but an open one without buttons could no longer be decided here.
fn closed(core: &Endpoint, approval: &ApprovalId) -> bool {
    match core.get(&format!("goals/items/{}", encode(approval.as_str())), CALL) {
        Ok(reply) if reply.is_success() => match reply.body.get("state").as_str() {
            Some(state) => state != "waiting",
            None => false,
        },
        Ok(reply) if reply.status == 404 => {
            reply.body.get("error").get("code").as_str() == Some("unknown_item")
        }
        Ok(reply) => {
            log("core did not show an approval, status", &reply.status);
            false
        }
        Err(error) => {
            log("core", &error);
            false
        }
    }
}

/// Tries each answer once. The core has already taken the press, so a lost answer costs only the notice.
fn answer(telegram: &Endpoint, core: &Endpoint, owner: i64, waiting: &Receiver<Answer>) {
    for answer in waiting {
        let mut body = vec![("callback_query_id".to_owned(), Json::Text(answer.callback))];
        if let Some(notice) = answer.notice {
            body.push(("text".to_owned(), Json::Text(notice)));
        }
        if let Err(failure) = call(telegram, "answerCallbackQuery", &Json::Object(body), CALL) {
            log("answerCallbackQuery", &failure);
        }
        let Some(message) = answer.message else {
            continue;
        };
        if !closed(core, &answer.approval) {
            continue;
        }
        // Without `reply_markup` the buttons go away.
        let body = Json::object([("chat_id", owner.into()), ("message_id", message.into())]);
        if let Err(failure) = call(telegram, "editMessageReplyMarkup", &body, CALL) {
            log("editMessageReplyMarkup", &failure);
        }
    }
}

/// Tries each text once. The owner can repeat the command.
fn show(telegram: &Endpoint, owner: i64, waiting: &Receiver<Vec<String>>) {
    for texts in waiting {
        for text in texts {
            let body = Json::object([
                ("chat_id", owner.into()),
                ("text", text.as_str().into()),
                // A preview would make Telegram open links from other people's messages.
                (
                    "link_preview_options",
                    Json::object([("is_disabled", Json::Bool(true))]),
                ),
            ]);
            if let Err(failure) = call(telegram, "sendMessage", &body, CALL) {
                log("an answer", &failure);
                break;
            }
        }
    }
}

struct Outbound {
    telegram: Endpoint,
    core: Endpoint,
    bot: i64,
    owner: i64,
    long_ids: LongIds,
    words: Words,
    /// The last text that went out as the first part of an alert.
    first: Option<First>,
}

struct First {
    alert: String,
    message: i64,
    text: String,
}

impl Outbound {
    fn work(&mut self) {
        let claim = Json::object([("bot", self.bot.into())]);
        loop {
            // A lost answer may have reserved a send. The core keeps it as `outcome_unknown`, never due again by itself.
            let wait = match self.core.post("telegram/outbox/claim", &claim, CALL) {
                Ok(reply) if reply.is_success() => match reply.body.get("send") {
                    Json::Null => Some(RETRY),
                    due => self.deliver(due),
                },
                Ok(reply) => {
                    log("core gave no send, status", &reply.status);
                    Some(RETRY)
                }
                Err(error) => {
                    log("core", &error);
                    Some(RETRY)
                }
            };
            if let Some(wait) = wait {
                thread::sleep(wait);
            }
        }
    }

    /// Tries the reserved send once and reports what is known. Returns how long to hold the next one back.
    fn deliver(&mut self, due: &Json) -> Option<Duration> {
        self.translate_first(due);
        let sent = match self.message(due) {
            Ok(message) => call(&self.telegram, "sendMessage", &message, CALL).and_then(|sent| {
                sent.get("message_id")
                    .as_i64()
                    .ok_or_else(|| Failure::Unknown("no message id".into()))
            }),
            Err(reason) => Err(Failure::Refused {
                code: None,
                reason,
                wait: None,
            }),
        };
        if let Ok(message) = &sent
            && let Some(alert) = due
                .get("key")
                .as_str()
                .and_then(|key| key.strip_suffix(":0"))
        {
            self.first = Some(First {
                alert: alert.to_owned(),
                message: *message,
                text: due.get("text").as_str().unwrap_or_default().to_owned(),
            });
        }
        let (outcome, detail) = match &sent {
            Ok(message) => ("received", ("message_id", (*message).into())),
            Err(Failure::Refused { code, .. }) => (
                "not_received",
                ("error_code", code.map_or(Json::Null, Json::from)),
            ),
            Err(Failure::Unknown(_)) => ("outcome_unknown", ("error_code", Json::Null)),
        };
        // The core keeps it too, because this bridge can end before the time has come.
        let wait = match &sent {
            Err(Failure::Refused { wait, .. }) => wait.map(|wait| wait.as_secs().into()),
            _ => None,
        };
        self.report(&Json::object([
            ("bot", self.bot.into()),
            ("key", due.get("key").clone()),
            ("attempt", due.get("attempt").clone()),
            ("outcome", outcome.into()),
            detail,
            ("retry_after", wait.unwrap_or(Json::Null)),
        ]));
        let failure = sent.err()?;
        log("sendMessage", &failure);
        Some(failure.wait())
    }

    /// The first part of a long approval looks like any other text. Only the last part, `<alert>:<number>`, says that it
    /// is an approval, so the question is put into Korean then, before its buttons are shown. This is tried once, and
    /// after a restart the question stays in English.
    fn translate_first(&mut self, due: &Json) {
        let key = due.get("key").as_str().unwrap_or_default();
        let alert = key.rsplit_once(':').map(|(alert, _)| alert);
        if due.get("approval") == &Json::Null || key.ends_with(":0") {
            return;
        }
        let Some(first) = self.first.take_if(|first| Some(&*first.alert) == alert) else {
            return;
        };
        let text = self.words.question(&first.text);
        if text == first.text {
            return;
        }
        let body = Json::object([
            ("chat_id", self.owner.into()),
            ("message_id", first.message.into()),
            ("text", text.as_str().into()),
        ]);
        if let Err(failure) = call(&self.telegram, "editMessageText", &body, CALL) {
            log("editMessageText", &failure);
        }
    }

    fn message(&self, due: &Json) -> Result<Json, String> {
        let incomplete = || "the core's send is incomplete".to_owned();
        // Without both, no receipt could name this attempt.
        let key = due.get("key").as_str().ok_or_else(incomplete)?;
        OnceKey::new(key).map_err(|error| error.to_string())?;
        due.get("attempt").as_u64().ok_or_else(incomplete)?;
        let text = due.get("text").as_str().ok_or_else(incomplete)?;
        let approval = due.get("approval");
        // The question of an approval is the core's, and only the first part of a long one, `<alert>:0`, starts with it.
        // Any other text without the core's mark can be the agent's, so it stays as it is.
        let text = if approval != &Json::Null && key.ends_with(":0") {
            self.words.question(text)
        } else {
            let own = self.words.alert(due.get("own"));
            own.unwrap_or_else(|| text.to_owned())
        };
        let mut message = vec![
            ("chat_id".to_owned(), self.owner.into()),
            ("text".to_owned(), Json::Text(text)),
        ];
        if approval != &Json::Null {
            let id = approval.get("id").as_str().ok_or_else(incomplete)?;
            let id = ApprovalId::new(id).map_err(|error| error.to_string())?;
            let version = approval.get("version").as_u64().ok_or_else(incomplete)?;
            let mut row = Vec::new();
            for (approve, words) in [(true, "approve"), (false, "decline")] {
                let words = approval.get(words).as_str().ok_or_else(incomplete)?;
                let button = Button {
                    approve,
                    version,
                    approval: id.clone(),
                };
                let data = button
                    .write(&self.long_ids)
                    .map_err(|error| format!("cannot keep the approval id: {error}"))?;
                row.push(Json::object([
                    ("text", self.words.button(words).into()),
                    ("callback_data", data.as_str().into()),
                ]));
            }
            message.push((
                "reply_markup".to_owned(),
                Json::object([("inline_keyboard", Json::List(vec![Json::List(row)]))]),
            ));
        }
        Ok(Json::Object(message))
    }

    /// Repeats a receipt until the core has it. A second one for the same attempt changes nothing.
    fn report(&self, receipt: &Json) {
        loop {
            match self.core.post("telegram/outbox/receipt", receipt, CALL) {
                Ok(reply) if reply.is_success() => return,
                // The core will not take it later either. The send stays `outcome_unknown` there.
                Ok(reply) if (400..500).contains(&reply.status) => {
                    log("core refused a receipt, status", &reply.status);
                    return;
                }
                Ok(reply) => log("core did not store a receipt, status", &reply.status),
                Err(error) => log("core", &error),
            }
            thread::sleep(RETRY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_notice_is_cut_between_characters() {
        assert_eq!(shorten(&"\u{1f600}".repeat(150)).chars().count(), 100);
        assert_eq!(shorten("승인했어요"), "승인했어요");
    }
}
