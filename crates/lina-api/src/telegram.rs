// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The three routes of `apps/lina-telegram`: what the owner writes there, what is due to them, and what
//! became of each send. The conversation always has the content. A send is only the alert about it.
//!
//! [`queue`] hands out alerts without knowing what they say. Psyche's delivery ledger keeps what became of
//! them (LINA 0001), behind [`AlertLedger`].
//! [`words`] says what an alert is about without knowing whether it was sent, and stays in LINA with the
//! routing of what the owner writes, below.

use crate::backend::*;
use crate::commands::changes;
use crate::engine::{Core, Engine, Refusal, now};
use crate::http::Request;
use crate::json::Json;

mod queue;
mod words;

pub(crate) use words::{Own, Source, cut};
use words::{VERSION, parts};

const REPEATED: &str = "I already took this command. /excluded shows what is excluded now.";

pub(crate) type Alert = queue::Alert<Source>;

/// Something in the conversation that is no request and no reply to one.
pub(crate) struct Note {
    pub(crate) id: Uuid,
    /// The number of turns before it.
    pub(crate) after: usize,
    pub(crate) at: u64,
    pub(crate) text: String,
    /// What the text says, when it is about the end of work.
    pub(crate) own: Option<Own>,
    pub(crate) origin: Origin,
}

impl Note {
    /// The text without the result that a report of work quotes.
    pub(crate) fn headline(&self) -> &str {
        let result = self.own.as_ref().and_then(Own::detail);
        result
            .and_then(|result| self.text.strip_suffix(result))
            .unwrap_or(&self.text)
    }
}

pub(crate) enum Origin {
    /// The core reports the end of work.
    Report,
    Telegram {
        bot: i64,
        forwarded_from: Option<String>,
    },
}

fn invalid(message: &str) -> Refusal {
    Refusal::new(400, "invalid_telegram_body", message)
}

/// The bot in the bridge's key `telegram:<bot>:message:<id>`.
fn bot_of(key: &str) -> Option<i64> {
    let mut fields = key.split(':');
    let bot = (fields.next()? == "telegram").then(|| fields.next())??;
    (fields.next()? == "message" && fields.count() == 1)
        .then(|| bot.parse().ok())
        .flatten()
}

fn forwarded_from(message: Option<&Json>) -> String {
    let origin = message.and_then(|message| message.get("forward_origin"));
    [
        &["sender_user", "first_name"][..],
        &["sender_user_name"],
        &["sender_chat", "title"],
        &["chat", "title"],
    ]
    .iter()
    .find_map(|path| origin?.text_at(path))
    .unwrap_or("unknown")
    .to_owned()
}

impl Core {
    pub(crate) fn push_alert(&mut self, of: Uuid, source: Source) {
        self.alerts.push(Alert::new(of, source));
    }

    pub(crate) fn push_note(&mut self, id: Uuid, text: String, origin: Origin, at: u64) {
        self.show_note(id, text, origin, at);
        self.push_alert(id, Source::Note(self.notes.len() - 1));
    }

    /// Tells the owner in the app that no alert and no mail goes out. The journal has nothing of it,
    /// so it is gone after a start that found the ledger again, and it is no alert itself.
    pub(crate) fn say_when_alerts_stopped(&mut self) {
        if let Some(reason) = self.store.alerts().stopped() {
            let at = now();
            let id = Uuid::derived("alerts stopped", Uuid::NIL, at);
            let text = format!(
                "I send nothing to Telegram and no mail for now, and the rest goes on. {reason}"
            );
            self.show_note(id, text, Origin::Report, at);
        }
    }

    fn show_note(&mut self, id: Uuid, text: String, origin: Origin, at: u64) {
        // The app lists the reports as notices too.
        if matches!(origin, Origin::Report) {
            self.feed.push("goals", "notice", id.to_string(), at);
        }
        self.notes.push(Note {
            id,
            after: self.turns.len(),
            at,
            text,
            own: None,
            origin,
        });
        self.talk_changed(at);
    }
}

impl Engine {
    /// Everything the core has understood is accepted, because the bridge holds back
    /// all later updates until it is.
    pub(crate) fn telegram_inbound(&self, body: &Json) -> Result<Json, Refusal> {
        let key = body.text_at(&["key"]).ok_or_else(|| invalid("no key"))?;
        let accepted = Json::object([("accepted", key.into())]);
        match body.text_at(&["kind"]) {
            Some("message") => Ok(match self.telegram_message(key, body)? {
                Some(answer) => {
                    let parts: Vec<Json> = parts(&answer).into_iter().map(Into::into).collect();
                    accepted.with("answer", parts)
                }
                None => accepted,
            }),
            Some("approval") => Ok(accepted.with("notice", self.telegram_press(body)?)),
            _ => Err(invalid("the kind is message or approval")),
        }
    }

    /// Returns the answer to a messenger command. It shows what others wrote, so it goes
    /// to the chat only and stays out of the conversation and its journal. The journal only
    /// learns that a change was made for message `id`, so a repeat reads again but changes nothing.
    fn messenger_command(&self, bot: i64, id: Uuid, text: &str) -> Result<Option<String>, Refusal> {
        // Held to the end, so a repeat waits until the first one is recorded.
        let mut commands = self.commands.lock().expect("messenger commands");
        let changes = changes(text);
        if changes && self.core().commanded.contains(&id) {
            return Ok(Some(REPEATED.into()));
        }
        let answer = commands
            .entry(bot)
            .or_default()
            .run(text, |method, path, body| {
                let request = Request::local(method, path);
                let answer = request.as_ref().and_then(|request| {
                    let path: Vec<&str> = request.path.iter().map(String::as_str).collect();
                    let path = path.strip_prefix(&["api", "lina", "channels"])?;
                    let body = |_| Ok(body.map(Json::to_string).unwrap_or_default().into_bytes());
                    self.messengers.answer(request, path, body)
                });
                answer
                    .expect("a messenger route")
                    .map_err(|refusal| format!("! {} ({})", refusal.message, refusal.code))
            });
        if changes {
            // After the change, because a crash in between may repeat an exclusion but not lose it.
            let key = LogKey {
                request_id: id,
                log_seq: 0,
            };
            self.core().record(key, Entry::Commanded { at: now() })?;
        }
        Ok(answer)
    }

    fn telegram_message(&self, key: &str, body: &Json) -> Result<Option<String>, Refusal> {
        let bot = bot_of(key).ok_or_else(|| invalid("the key names no bot and message"))?;
        let id = Uuid::derived(&format!("inbound/{key}"), Uuid::NIL, 0);
        let mut core = self.core();
        core.ready()?;
        if core.knows(id) || core.notes.iter().any(|note| note.id == id) {
            return Ok(None);
        }
        let text = body.text_at(&["text"]).unwrap_or_default();
        let forwarded = body.get("forwarded") != Some(&Json::Bool(false));
        // A caption without its picture would ask for something else.
        let written = body.text_at(&["message", "text"]).is_some();
        if !forwarded && written && !text.trim().is_empty() {
            drop(core);
            if let Some(answer) = self.messenger_command(bot, id, text)? {
                return Ok(Some(answer));
            }
            return self.ask(id, text, None, Some(bot), false).map(|_| None);
        }
        let entry = Entry::Kept {
            text: text.to_owned(),
            forwarded_from: forwarded.then(|| forwarded_from(body.get("message"))),
            bot,
            at: now(),
        };
        let key = LogKey {
            request_id: id,
            log_seq: 0,
        };
        core.record(key, entry)?;
        drop(core);
        self.notify();
        Ok(None)
    }

    /// The first press that counts decides. Any later one, of either button, learns what became of it.
    fn telegram_press(&self, body: &Json) -> Result<String, Refusal> {
        let approve = match body.text_at(&["decision"]) {
            Some("approve") => true,
            Some("decline") => false,
            _ => return Err(invalid("the decision is approve or decline")),
        };
        let id = body.text_at(&["approval"]).and_then(Uuid::parse);
        let card = {
            let core = self.core();
            core.ready()?;
            id.and_then(|id| Some((id, core.card(id)?)))
        };
        let Some((id, card)) = card.filter(|_| body.get("version") == Some(&Json::Int(VERSION)))
        else {
            return Ok("This approval is not known any more. Nothing was sent.".into());
        };
        match self.decide(id, approve) {
            Ok(()) => {}
            // It can be decided later, or a restart has to find out.
            Err(refusal) if refusal.status == 503 || refusal.code == "outcome_unknown" => {
                return Err(refusal);
            }
            Err(refusal) if refusal.code != "not_open" => {
                return Ok(format!("Nothing was sent: {}", refusal.message));
            }
            Err(_) => {}
        }
        Ok(self.core().decided(card).into())
    }
}
