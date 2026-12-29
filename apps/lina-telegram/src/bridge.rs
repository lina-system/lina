// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One bot between Telegram and the core. The core keeps the ledger, the schedule, the approvals and the words.
//!
//! The bridge posts JSON to three core routes:
//!
//! - `telegram/inbound` stores a message or a pressed button under its once `key` and answers
//!   `{"accepted": key, "notice": text?, "answer": [text]?}`. A repeated key runs nothing twice. The chat shows a
//!   `notice` for a pressed button and an `answer` to a messenger command, which the core does not keep.
//! - `telegram/outbox/claim` checks the notification settings, reserves the next due send as
//!   `outcome_unknown` and answers `{"send": {"key", "attempt", "text", "approval"?} | null}`. An approval
//!   carries `id`, `version` and the button words `approve` and `decline`.
//! - `telegram/outbox/receipt` takes the `outcome` of one attempt: `received`, `not_received` or `outcome_unknown`.
//!   Only `not_received` lets the core hand the same key out again. Its `error_code` is Telegram's, so the core can
//!   give up on a send that Telegram will never take.

use crate::button::{Button, LongIds};
use crate::http::{CallError, Endpoint, Reply};
use crate::json::Json;
use crate::offset::{Offset, beside};
use lina_contract::{ApprovalId, OnceKey};
use std::path::Path;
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
    long_ids: LongIds,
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
    /// The message whose buttons are used up.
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
        let sender = Outbound {
            telegram: self.telegram.clone(),
            core: self.core.clone(),
            bot: self.bot,
            owner: self.owner,
            long_ids: self.long_ids.clone(),
        };
        let (telegram, owner) = (self.telegram.clone(), self.owner);
        let chat = telegram.clone();
        start(Worker::Receive, &ended, move || self.receive(&waiting));
        start(Worker::Send, &ended, move || sender.work());
        start(Worker::Answer, &ended, move || {
            answer(&telegram, owner, &presses);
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
                let stored = self.inbound(update).map(|inbound| self.store(inbound));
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
                        notice: reply.body.get("notice").as_str().map(shorten),
                        ..answer
                    });
                    let shown = reply.body.get("answer").as_list().unwrap_or_default();
                    let shown = shown.iter().filter_map(Json::as_str).map(str::to_owned);
                    return (pressed, shown.collect());
                }
                Ok(reply) => log("core did not store an update, status", &reply.status),
                Err(error) => log("core", &error),
            }
            thread::sleep(RETRY);
        }
    }

    /// `None` for anything that is not the owner's own message or button in their private chat with the bot.
    fn inbound(&self, update: &Json) -> Option<Inbound> {
        let owned = |from: &Json, message: &Json| {
            from.get("id").as_i64() == Some(self.owner)
                && message.get("chat").get("id").as_i64() == Some(self.owner)
        };
        let message = update.get("message");
        if owned(message.get("from"), message) {
            let id = message.get("message_id").as_i64()?;
            let key = OnceKey::new(format!("telegram:{}:message:{id}", self.bot)).ok()?;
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
        if !owned(pressed.get("from"), message) {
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

/// Tries each answer once. The decision is already stored, so a lost answer costs only the notice.
fn answer(telegram: &Endpoint, owner: i64, waiting: &Receiver<Answer>) {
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
}

impl Outbound {
    fn work(&self) {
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
    fn deliver(&self, due: &Json) -> Option<Duration> {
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
        let (outcome, detail) = match &sent {
            Ok(message) => ("received", ("message_id", (*message).into())),
            Err(Failure::Refused { code, .. }) => (
                "not_received",
                ("error_code", code.map_or(Json::Null, Json::from)),
            ),
            Err(Failure::Unknown(_)) => ("outcome_unknown", ("error_code", Json::Null)),
        };
        self.report(&Json::object([
            ("bot", self.bot.into()),
            ("key", due.get("key").clone()),
            ("attempt", due.get("attempt").clone()),
            ("outcome", outcome.into()),
            detail,
        ]));
        let failure = sent.err()?;
        log("sendMessage", &failure);
        Some(failure.wait())
    }

    fn message(&self, due: &Json) -> Result<Json, String> {
        let incomplete = || "the core's send is incomplete".to_owned();
        // Without both, no receipt could name this attempt.
        let key = due.get("key").as_str().ok_or_else(incomplete)?;
        OnceKey::new(key).map_err(|error| error.to_string())?;
        due.get("attempt").as_u64().ok_or_else(incomplete)?;
        let text = due.get("text").as_str().ok_or_else(incomplete)?;
        let mut message = vec![
            ("chat_id".to_owned(), self.owner.into()),
            ("text".to_owned(), text.into()),
        ];
        let approval = due.get("approval");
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
                    ("text", words.into()),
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
