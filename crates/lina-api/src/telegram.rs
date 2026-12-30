// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The three routes of `apps/lina-telegram`: what the owner writes there, what is due to them, and what
//! became of each send. The conversation always has the content. A send is only the alert about it.

use lina_talk::sdk::TurnState;

use crate::backend::*;
use crate::commands::changes;
use crate::engine::{CardState, Core, Engine, Refusal, now};
use crate::http::Request;
use crate::json::Json;

/// Telegram's limit for one message, in UTF-16 units.
const MESSAGE: usize = 4096;
/// A card never changes. What replaces it is another card.
const VERSION: i64 = 1;
const KEPT: &str = "I kept this in our conversation but did not act on it. I can only take text that you write yourself.";

const REPEATED: &str = "I already took this command. /excluded shows what is excluded now.";

pub(crate) enum Source {
    Reply(usize),
    Card(usize),
    Note(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Due,
    /// Handed out. It blocks a repeat until Telegram is known not to have it.
    Unknown,
    Sent,
    Refused,
}

pub(crate) struct Alert {
    pub(crate) id: Uuid,
    source: Source,
    /// A long text goes out as several messages, each after the one before it arrived.
    part: usize,
    /// Whether the attempted part is the last one.
    last: bool,
    attempts: u64,
    state: State,
    next_seq: u64,
}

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

/// Marks an alert as the core's own words, so the bridge can say it in the owner's language. An agent
/// may write the same words, so the text alone proves nothing.
#[derive(Clone)]
pub(crate) struct Own {
    code: &'static str,
    /// The goal or the receiver it is about.
    title: Option<String>,
    /// What the core did not write itself: a fault or a result.
    detail: Option<String>,
    exit_code: Option<i64>,
}

impl Own {
    fn new(code: &'static str) -> Self {
        Self {
            code,
            title: None,
            detail: None,
            exit_code: None,
        }
    }

    pub(crate) fn work(end: &JobEnd, title: &str) -> Self {
        let result = end.result.as_deref().unwrap_or_default().trim();
        Self {
            title: Some(title.to_owned()),
            detail: (!result.is_empty()).then(|| result.to_owned()),
            exit_code: end.exit_code.filter(|_| !end.finished),
            ..Self::new(if end.finished {
                "work_finished"
            } else {
                "work_failed"
            })
        }
    }

    fn map(self, change: impl Fn(&str) -> String) -> Self {
        Self {
            title: self.title.as_deref().map(&change),
            detail: self.detail.as_deref().map(&change),
            ..self
        }
    }

    fn json(self) -> Json {
        let mut own = Json::object([("code", self.code.into())]);
        for (name, text) in [("title", self.title), ("detail", self.detail)] {
            if let Some(text) = text {
                own = own.with(name, text);
            }
        }
        match self.exit_code {
            Some(code) => own.with("exit_code", Json::Int(code)),
            None => own,
        }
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

fn parts(text: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut units = 0;
    for c in text.chars() {
        units += c.len_utf16();
        if units > MESSAGE {
            units = c.len_utf16();
            parts.push(String::new());
        }
        parts.last_mut().expect("one part").push(c);
    }
    parts
}

/// The start of a long text. The conversation has all of it.
pub(crate) fn cut(text: &str) -> String {
    let mut first = parts(text);
    if first.len() > 1 {
        first[0].pop();
        first[0].push('…');
    }
    first.swap_remove(0)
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
        self.alerts.push(Alert {
            id: Uuid::derived("alert", of, 0),
            source,
            part: 0,
            last: false,
            attempts: 0,
            state: State::Due,
            next_seq: 0,
        });
    }

    pub(crate) fn push_note(&mut self, id: Uuid, text: String, origin: Origin, at: u64) {
        self.notes.push(Note {
            id,
            after: self.turns.len(),
            at,
            text,
            own: None,
            origin,
        });
        self.push_alert(id, Source::Note(self.notes.len() - 1));
        self.talk_changed(at);
    }

    /// Masked before it is cut or split, which could leave a part of a secret that nobody
    /// recognises. `None` when the alert no longer holds or belongs to another bot.
    fn alert_text(&self, source: &Source, bot: i64) -> Option<(String, Option<Own>)> {
        let is_note = matches!(source, Source::Note(_));
        let mask = |text: &str| self.config.secrets.mask(text);
        let fit = |text: &str| if is_note { cut(text) } else { text.to_owned() };
        let (text, own) = self.alert_words(source, bot)?;
        let text = mask(&text);
        // The words around a secret can be what gives it away, so the mark shows nothing that the whole text hides.
        // Without the mark the bridge shows the text.
        let own = own.map(|own| own.map(mask)).filter(|own| {
            let mut parts = own.title.iter().chain(&own.detail);
            parts.all(|part| text.contains(part.as_str()))
        });
        Some((fit(&text), own.map(|own| own.map(fit))))
    }

    fn alert_words(&self, source: &Source, bot: i64) -> Option<(String, Option<Own>)> {
        let own = |code, text: &str| Some((text.to_owned(), Some(Own::new(code))));
        match *source {
            Source::Reply(turn) => {
                let row = &self.turns[turn];
                if row.telegram != Some(bot) || row.withdrawn {
                    return None;
                }
                match (&self.thread.turns()[turn].state, &row.failure) {
                    (TurnState::Answered(_), _) => {
                        self.answer(turn).map(|text| (text.to_owned(), None))
                    }
                    (TurnState::TimedOut, _) => own("reply_timed_out", "The reply took too long."),
                    (TurnState::Interrupted, Some(fault)) => {
                        let own = Own {
                            detail: Some(fault.message.clone()),
                            ..Own::new("reply_failed")
                        };
                        Some((format!("The reply failed: {}", fault.message), Some(own)))
                    }
                    (TurnState::Interrupted, None) => own(
                        "restarted",
                        "I restarted before I could reply. Send the message again.",
                    ),
                    _ => None,
                }
            }
            Source::Card(card) => {
                let card = &self.cards[card];
                (card.state == CardState::Open).then(|| {
                    let question = format!(
                        "Send this from {} to {}?\n\n{}",
                        card.act.account,
                        card.target(),
                        card.body
                    );
                    (question, None)
                })
            }
            Source::Note(note) => {
                let note = &self.notes[note];
                match &note.origin {
                    Origin::Report => {
                        let about = note.own.clone().or_else(|| self.send_report(note.id));
                        Some((note.text.clone(), about))
                    }
                    Origin::Telegram { bot: from, .. } if *from == bot => own("kept", KEPT),
                    Origin::Telegram { .. } => None,
                }
            }
        }
    }

    /// What a note says about a send. The note's id is derived from the card.
    fn send_report(&self, note: Uuid) -> Option<Own> {
        self.cards.iter().find_map(|card| {
            let code = if card.question() == note {
                "send_unknown"
            } else if Uuid::derived("altered", card.id, 0) == note {
                "send_altered"
            } else {
                return None;
            };
            Some(Own {
                title: Some(card.target()),
                ..Own::new(code)
            })
        })
    }

    pub(crate) fn apply_alerted(
        &mut self,
        alert: Uuid,
        step: AlertStep,
    ) -> Result<(), &'static str> {
        let index = self.alerts.iter().position(|row| row.id == alert);
        let index = index.ok_or("no such alert")?;
        let wanted = match step {
            AlertStep::Attempted { .. } => State::Due,
            _ => State::Unknown,
        };
        if self.alerts[index].state != wanted {
            return Err("the alert was settled");
        }
        let state = match step {
            AlertStep::Attempted { last } => {
                self.alerts[index].attempts += 1;
                self.alerts[index].last = last;
                State::Unknown
            }
            AlertStep::Received if self.alerts[index].last => State::Sent,
            AlertStep::Received => {
                self.alerts[index].part += 1;
                State::Due
            }
            AlertStep::NotReceived => State::Due,
            AlertStep::Refused => State::Refused,
        };
        self.alerts[index].state = state;
        self.alerts[index].next_seq += 1;
        Ok(())
    }

    fn record_alert(&mut self, alert: usize, step: AlertStep) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.alerts[alert].id,
            log_seq: self.alerts[alert].next_seq,
        };
        self.record(key, Entry::Alerted { step, at: now() })
    }

    /// What the chat shows for a press on a card that is no longer open.
    fn decided(&self, card: usize) -> &'static str {
        match self.cards[card].state {
            CardState::Open => "It still waits for your answer.",
            CardState::Rejected => "Rejected. Nothing was sent.",
            CardState::Withdrawn if self.cards[card].withdrawn => {
                "You withdrew the request behind it. Nothing was sent."
            }
            CardState::Withdrawn => "The request behind it was corrected. Nothing was sent.",
            CardState::Sending => "Approved. It is being sent.",
            CardState::Unknown => "Approved, but it is unknown whether it went out.",
            CardState::Sent => "Approved and sent.",
            CardState::NotSent => "Approved, but it did not go out.",
        }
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
                    let answer = self.secrets.mask(&answer);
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
            return self.ask(id, text, None, Some(bot)).map(|_| None);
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

    /// Hands out the next alert, and has written the attempt before anyone can make it.
    pub(crate) fn telegram_claim(&self, body: &Json) -> Result<Json, Refusal> {
        let Some(Json::Int(bot)) = body.get("bot") else {
            return Err(invalid("no bot"));
        };
        let mut core = self.core();
        core.ready()?;
        let due = core.alerts.iter().enumerate().find_map(|(index, alert)| {
            (alert.state == State::Due)
                .then(|| core.alert_text(&alert.source, *bot))
                .flatten()
                .map(|(text, own)| (index, text, own))
        });
        let Some((index, text, own)) = due else {
            return Ok(Json::object([("send", Json::Null)]));
        };
        let part = core.alerts[index].part;
        let mut parts = parts(&text);
        let last = part + 1 == parts.len();
        let rest = parts[part + 1..].concat();
        let text = parts.swap_remove(part);
        // Only the first part has the core's words. What follows them there is the start of the detail.
        let own = own.filter(|_| part == 0).and_then(|mut own| {
            if let Some(detail) = &mut own.detail {
                detail.truncate(detail.strip_suffix(&rest)?.len());
            }
            Some(own)
        });
        core.record_alert(index, AlertStep::Attempted { last })?;
        let alert = &core.alerts[index];
        let mut send = Json::object([
            ("key", format!("{}:{part}", alert.id).into()),
            ("attempt", Json::Int(alert.attempts as i64)),
            ("text", text.into()),
        ]);
        if let Some(own) = own {
            send = send.with("own", own.json());
        }
        // Below the last part, so nobody approves what they have not been shown.
        if let (Source::Card(card), true) = (&alert.source, last) {
            let approval = Json::object([
                ("id", core.cards[*card].id.to_string().into()),
                ("version", Json::Int(VERSION)),
                ("approve", "Approve".into()),
                ("decline", "Reject".into()),
            ]);
            send = send.with("approval", approval);
        }
        Ok(Json::object([("send", send)]))
    }

    /// Only the outstanding attempt can change anything.
    pub(crate) fn telegram_receipt(&self, body: &Json) -> Result<Json, Refusal> {
        let step = match (body.text_at(&["outcome"]), body.get("error_code")) {
            (Some("received"), _) => Some(AlertStep::Received),
            // Telegram will not take this message later either.
            (Some("not_received"), Some(Json::Int(400 | 403))) => Some(AlertStep::Refused),
            (Some("not_received"), _) => Some(AlertStep::NotReceived),
            (Some("outcome_unknown"), _) => None,
            _ => return Err(invalid("no known outcome")),
        };
        let Some(Json::Int(attempt)) = body.get("attempt") else {
            return Err(invalid("no attempt"));
        };
        let unknown = || Refusal::new(404, "unknown_send", "no such send");
        let (id, part) = body
            .text_at(&["key"])
            .and_then(|key| key.split_once(':'))
            .and_then(|(id, part)| Some((Uuid::parse(id)?, part.parse::<usize>().ok()?)))
            .ok_or_else(unknown)?;
        let mut core = self.core();
        core.ready()?;
        let index = core.alerts.iter().position(|alert| alert.id == id);
        let index = index.ok_or_else(unknown)?;
        let alert = &core.alerts[index];
        let made = alert.attempts as i64;
        if part > alert.part || !(1..=made).contains(attempt) {
            return Err(unknown());
        }
        if let Some(step) = step
            && alert.state == State::Unknown
            && (part, *attempt) == (alert.part, made)
        {
            core.record_alert(index, step)?;
        }
        Ok(Json::object([]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_is_split_without_losing_a_character_and_an_alert_is_cut() {
        let text = "\u{1f600}가".repeat(3000);
        let split = parts(&text);
        assert_eq!(split.concat(), text);
        assert_eq!(split.len(), 3);
        for part in split.iter().chain([&cut(&text)]) {
            assert!(part.encode_utf16().count() <= MESSAGE);
        }
        assert!(cut(&text).ends_with('…'));
        assert_eq!(cut("short"), "short");
    }
}
