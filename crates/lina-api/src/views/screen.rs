// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app reads when it opens: the agents, the notices, the decisions of the owner and the
//! two searches. All of it is made from the journal, so a restart gives the same answers.

use std::cmp::Reverse;
use std::ops::Range;

use super::{ItemFilter, id, seconds};
use crate::engine::{Core, Decision};
use crate::ids::Uuid;
use crate::json::Json;
use crate::telegram::{Note, Origin};

const NOTICES: usize = 100;
const TALK_MATCHES: usize = 50;
/// For each kind of work.
const WORK_MATCHES: usize = 20;

/// The text of a search, which ignores case.
pub(crate) struct Needle(String);

fn folded(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

impl Needle {
    /// `None` for a text that the contract does not take.
    pub(crate) fn new(text: &str) -> Option<Self> {
        let fits = !text.trim().is_empty() && text.chars().count() <= 256;
        fits.then(|| Self(folded(text.trim())))
    }

    /// Where `text` has it. A lowercase letter can be longer than its capital, so the place in
    /// the folded text is traced back letter by letter.
    fn find(&self, text: &str) -> Option<Range<usize>> {
        let from = folded(text).find(&self.0)?;
        let to = from + self.0.len();
        let (mut start, mut at) = (None, 0);
        for (i, c) in text.char_indices() {
            at += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            if at > from {
                let start = *start.get_or_insert(i);
                if at >= to {
                    return Some(start..i + c.len_utf8());
                }
            }
        }
        None
    }

    /// The match with up to 32 characters before it and 64 after it.
    fn excerpt(&self, text: &str) -> Option<String> {
        let hit = self.find(text)?;
        let before = text[..hit.start].char_indices().rev().nth(31);
        let after = text[hit.end..].char_indices().nth(64);
        let start = before.map_or(0, |(i, _)| i);
        let end = after.map_or(text.len(), |(i, _)| hit.end + i);
        Some(text[start..end].to_owned())
    }

    /// An exact title comes first, then the start of one, the rest of one and related text.
    fn rank(&self, title: &str, related: &[&str]) -> Option<u8> {
        let title = folded(title);
        if title == self.0 {
            Some(0)
        } else if title.starts_with(&self.0) {
            Some(1)
        } else if title.contains(&self.0) {
            Some(2)
        } else {
            let found = related.iter().any(|text| folded(text).contains(&self.0));
            found.then_some(3)
        }
    }
}

fn stamp(message: &Json) -> i64 {
    match message.get("timestamp") {
        Some(Json::Int(at)) => *at,
        _ => 0,
    }
}

impl Core {
    pub(crate) fn agents(&self) -> Json {
        let agent = self.config.agent.as_str();
        let mut card = Json::object([
            ("id", agent.into()),
            ("name", self.config.agent_name.as_str().into()),
            ("specialty", "".into()),
            // The runtime chooses the model, and the core does not know it.
            ("model", Json::Null),
            ("reasoning_effort", Json::Null),
            ("color", Json::Null),
        ]);
        let messages = self.messages();
        if let Some(at) = messages.iter().map(|(_, message)| stamp(message)).max() {
            card = card.with("last_message_at", at);
        }
        Json::object([("agents", vec![card].into())])
    }

    /// The newest reports of the core, before the notice `before`. `None` when there is no such notice.
    pub(crate) fn notices(&self, before: Option<&str>) -> Option<Json> {
        let reports = self.reports();
        let start = match before {
            None => 0,
            Some(before) => {
                let before = Uuid::parse(before)?;
                1 + reports.iter().position(|note| note.id == before)?
            }
        };
        let page = reports[start..].iter().take(NOTICES);
        let page: Vec<_> = page.map(|note| self.notice(note)).collect();
        Some(Json::object([
            ("notices", page.into()),
            ("unread", self.unread().into()),
        ]))
    }

    /// Newest first. The id settles the order within a moment, so no page skips or repeats one.
    pub(crate) fn reports(&self) -> Vec<&Note> {
        let reports = self.notes.iter();
        let mut reports: Vec<_> = reports
            .filter(|note| matches!(note.origin, Origin::Report))
            .collect();
        reports.sort_by_key(|note| Reverse((note.at, note.id)));
        reports
    }

    pub(crate) fn unread(&self) -> usize {
        let unread = |note: &&&Note| !self.read_notices.contains(&note.id);
        self.reports().iter().filter(unread).count()
    }

    pub(crate) fn notice(&self, note: &Note) -> Json {
        let words: Vec<_> = note.headline().split_whitespace().collect();
        Json::object([
            ("id", id(note.id)),
            ("agent", self.config.agent.as_str().into()),
            ("kind", "word".into()),
            ("sentence", words.join(" ").into()),
            ("data", Json::Null),
            ("item_id", self.item_of_report(note.id).map(id).into()),
            ("at", seconds(note.at)),
            ("read", self.read_notices.contains(&note.id).into()),
        ])
    }

    /// The item where the owner can go on from the report.
    fn item_of_report(&self, report: Uuid) -> Option<Uuid> {
        let job = self.jobs.iter().find(|job| job.report() == report);
        if let Some(job) = job {
            return Some(self.goals[job.goal].id);
        }
        if self.question(report).is_some() {
            return Some(report);
        }
        let altered = self.cards.iter().find(|card| card.altered() == report);
        altered.map(|card| card.id)
    }

    /// The newest `limit` decisions.
    pub(crate) fn decisions(&self, limit: usize) -> Vec<Json> {
        let decisions = self.decisions.iter().enumerate().rev().take(limit);
        decisions
            .map(|(index, decision)| self.decision_view(index, decision))
            .collect()
    }

    pub(crate) fn decision(&self, wanted: i64) -> Option<Json> {
        let index = usize::try_from(wanted).ok()?.checked_sub(1)?;
        let decision = self.decisions.get(index)?;
        let view = self.decision_view(index, decision);
        let item = self.item(decision.item);
        let title = item.as_ref().and_then(|item| item.text_at(&["title"]));
        Some(match title {
            Some(title) => view.with("label", title),
            None => view,
        })
    }

    /// Its place in the journal is its id. Nothing is ever taken out of the journal.
    fn decision_view(&self, index: usize, decision: &Decision) -> Json {
        let choice = if decision.approved {
            "approve"
        } else {
            "reject"
        };
        Json::object([
            ("id", (index + 1).into()),
            ("agent", self.config.agent.as_str().into()),
            ("conversation_id", id(self.session)),
            ("kind", "approval_answer".into()),
            ("what", "card".into()),
            ("choice", choice.into()),
            ("evidence", Json::object([("card", id(decision.item))])),
            // An answer holds for its own card only.
            ("standing", false.into()),
            ("at", seconds(decision.at)),
            ("spent_by", Json::Null),
        ])
    }

    pub(crate) fn search_talk(&self, needle: &Needle) -> Json {
        let mut matches: Vec<_> = self
            .messages()
            .into_iter()
            .rev()
            .filter_map(|(message, view)| {
                // What somebody else wrote is quoted in the content.
                let quoted = view.get("forwarded").and_then(|parts| parts.list().first());
                let text = quoted
                    .and_then(|part| part.text_at(&["text"]))
                    .or_else(|| view.text_at(&["content"]))?;
                Some((stamp(&view), message, needle.excerpt(text)?))
            })
            .collect();
        matches.sort_by_key(|(at, ..)| Reverse(*at));
        let matches = matches.into_iter().take(TALK_MATCHES);
        let matches: Vec<_> = matches
            .map(|(at, message, preview)| {
                Json::object([
                    ("agent", self.config.agent.as_str().into()),
                    ("session_id", id(self.session)),
                    ("id", message.into()),
                    ("timestamp", at.into()),
                    ("preview", preview.into()),
                ])
            })
            .collect();
        Json::object([("matches", matches.into())])
    }

    pub(crate) fn search_work(&self, needle: &Needle) -> Json {
        let everything = ItemFilter {
            kind: None,
            on_person: None,
            ended: None,
            in_conversation: false,
            limit: usize::MAX,
        };
        let items = self.items(&everything);
        let mut ranked: Vec<_> = items
            .iter()
            .filter_map(|item| {
                let text = |path: &[&str]| item.text_at(path);
                let (of, title) = (text(&["id"])?, text(&["title"])?);
                let goal = text(&["goal_id"]);
                let goal = self.goal_row(goal.unwrap_or(of));
                let mut related = vec![self.config.agent_name.as_str()];
                related.extend(text(&["line"]));
                related.extend(text(&["todo", "material"]));
                related.extend(text(&["todo", "approval", "words", "text"]));
                related.extend(goal.map(|goal| self.goals[goal].title.as_str()));
                let kind = if text(&["kind"]) == Some("goal") {
                    related.extend(self.job_texts(goal?));
                    "goal"
                } else if text(&["todo", "opened_by"]) == Some("person") {
                    "todo"
                } else {
                    // The agent asks, so the app calls it a card.
                    "card"
                };
                let found = Json::object([
                    ("kind", kind.into()),
                    ("title", title.into()),
                    ("id", of.into()),
                    ("agent", self.config.agent.as_str().into()),
                ]);
                Some((needle.rank(title, &related)?, kind, found))
            })
            .collect();
        // The newest are first within a rank, as the items are.
        ranked.sort_by_key(|(rank, ..)| *rank);
        let (mut goals, mut todos, mut cards) = (0, 0, 0);
        let matches: Vec<_> = ranked
            .into_iter()
            .filter(|(_, kind, _)| {
                let count = match *kind {
                    "goal" => &mut goals,
                    "todo" => &mut todos,
                    _ => &mut cards,
                };
                *count += 1;
                *count <= WORK_MATCHES
            })
            .map(|(.., found)| found)
            .collect();
        Json::object([("matches", matches.into())])
    }

    fn goal_row(&self, text: &str) -> Option<usize> {
        let wanted = Uuid::parse(text)?;
        self.goals.iter().position(|goal| goal.id == wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_cuts_between_letters_whatever_their_case_takes() {
        let needle = Needle::new(" X요 ").unwrap();
        // The small form of the first letter is longer than the letter itself.
        let text = format!("{}x요{}", "İ".repeat(40), "가".repeat(70));
        let wanted = format!("{}x요{}", "İ".repeat(32), "가".repeat(64));
        assert_eq!(needle.excerpt(&text), Some(wanted));
        assert_eq!(needle.excerpt("x 요"), None);
        assert_eq!(needle.excerpt("X요").as_deref(), Some("X요"));
    }
}
