// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What LINA says in the owner's Telegram chat. Nothing here reads or changes the state of a send.

use lina_talk::sdk::TurnState;

use super::Origin;
use super::queue::Message;
use crate::backend::*;
use crate::engine::{CardState, Core};
use crate::json::Json;

/// Telegram's limit for one message, in UTF-16 units.
const MESSAGE: usize = 4096;
/// A card never changes. What replaces it is another card.
pub(super) const VERSION: i64 = 1;
const KEPT: &str = "I kept this in our conversation but did not act on it. I can only take text that you write yourself.";

/// What an alert is about.
pub(crate) enum Source {
    Reply(usize),
    Card(usize),
    Note(usize),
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

    pub(crate) fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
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

pub(super) fn parts(text: &str) -> Vec<String> {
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

/// One part of a text and whether it is the last. Only the first part has the core's words. What follows
/// them there is the start of the detail. `None` when the text has become too short for that part.
fn part_of(text: &str, own: Option<Own>, part: usize) -> Option<(String, Option<Own>, bool)> {
    let mut parts = parts(text);
    if part >= parts.len() {
        return None;
    }
    let last = part + 1 == parts.len();
    let rest = parts[part + 1..].concat();
    let own = own.filter(|_| part == 0).and_then(|mut own| {
        if let Some(detail) = &mut own.detail {
            detail.truncate(detail.strip_suffix(&rest)?.len());
        }
        Some(own)
    });
    Some((parts.swap_remove(part), own, last))
}

impl Core {
    /// `None` when the alert no longer holds, has no such part or belongs to another bot.
    pub(super) fn alert_message(&self, source: &Source, bot: i64, part: usize) -> Option<Message> {
        let (text, own) = self.alert_text(source, bot)?;
        let (text, own, last) = part_of(&text, own, part)?;
        let mut fields = vec![];
        if let Some(own) = own {
            fields.push(("own", own.json()));
        }
        // Below the last part, so nobody approves what they have not been shown.
        if let (Source::Card(card), true) = (source, last) {
            let approval = Json::object([
                ("id", self.cards[*card].id.to_string().into()),
                ("version", Json::Int(VERSION)),
                ("approve", "Approve".into()),
                ("decline", "Reject".into()),
            ]);
            fields.push(("approval", approval));
        }
        Some(Message { text, last, fields })
    }

    fn alert_text(&self, source: &Source, bot: i64) -> Option<(String, Option<Own>)> {
        let is_note = matches!(source, Source::Note(_));
        let fit = |text: &str| if is_note { cut(text) } else { text.to_owned() };
        let (text, own) = self.alert_words(source, bot)?;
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
            } else if card.altered() == note {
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

    /// What the chat shows for a press on a card that is no longer open.
    pub(super) fn decided(&self, card: usize) -> &'static str {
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

    #[test]
    fn every_split_is_full_whole_and_the_same_part_by_part() {
        // A fixed sequence, so that a failure can be repeated.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let units = |text: &str| text.encode_utf16().count();
        for _ in 0..400 {
            let length = random(3) * MESSAGE + random(5);
            let mut text = String::new();
            while text.len() < length || units(&text) < length {
                let piece = ["a", "가", "\u{1f600}", "👩\u{200d}💻", "e\u{301}", "\n"][random(6)];
                // Mostly plain text, so that the pieces stand around the limits.
                let plain = length.saturating_sub(units(&text) + 4) * usize::from(random(2) > 0);
                text.push_str(&"b".repeat(plain.min(MESSAGE - 4)));
                text.push_str(piece);
            }
            let split = parts(&text);
            assert_eq!(split.concat(), text);
            for (place, part) in split.iter().enumerate() {
                assert!(units(part) <= MESSAGE);
                assert!(place == 0 || !part.is_empty());
                // Only a character of two units leaves a place free.
                assert!(place + 1 == split.len() || units(part) >= MESSAGE - 1);
                let own = Some(Own::new("kept"));
                let (one, own, last) = part_of(&text, own, place).expect("a part");
                let wanted = (part, place == 0, place + 1 == split.len());
                assert_eq!((&one, own.is_some(), last), wanted);
            }
            assert!(part_of(&text, None, split.len()).is_none());
            assert!(part_of(&text, None, usize::MAX).is_none());
            let short = cut(&text);
            assert!(units(&short) <= MESSAGE);
            let start = short.strip_suffix('…').unwrap_or(&short);
            assert!(text.starts_with(start) && (start == text) == (split.len() == 1));
        }
    }

    #[test]
    fn a_long_result_is_worded_the_same_for_every_attempt_at_a_part() {
        let end = "The work failed.\n\n";
        let detail = "가😀".repeat(3000);
        let text = format!("{end}{detail}");
        let own = Own {
            detail: Some(detail.clone()),
            ..Own::new("work_failed")
        };
        let made = |part| part_of(&text, Some(own.clone()), part).expect("a part");
        let (first, about, last) = made(0);
        let shown = about.and_then(|own| own.detail).expect("the first detail");
        assert_eq!(first, format!("{end}{shown}"));
        assert!(!last && detail.starts_with(&shown));
        let (second, about, last) = made(1);
        assert!(about.is_none() && !last);
        let (third, about, last) = made(2);
        assert!(about.is_none() && last);
        assert_eq!([first.clone(), second, third].concat(), text);
        assert_eq!(made(0).0, first);
    }
}
