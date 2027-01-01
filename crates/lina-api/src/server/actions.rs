// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The bodies of the requests with which the owner acts on goals and to-dos.

use lina_goals::sdk::TodoContent;

use crate::backend::Uuid;
use crate::engine::Refusal;
use crate::json::Json;

/// The repositories that are no areas.
const RESERVED: [&str; 2] = ["inbox", "brain"];
const KEY_LIMIT: usize = 512;
const REFERENCE_LIMIT: usize = 2048;
const WORD_LIMIT: usize = 256;
const LABELS: usize = 100;

fn bad(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal::new(400, code, message)
}

/// Dropping a field silently would change what the person asked.
pub(super) fn only(body: &Json, fields: &[&str], code: &'static str) -> Result<(), Refusal> {
    let Json::Object(given) = body else {
        return Err(bad(code, "an object is required"));
    };
    match given.iter().find(|(name, _)| !fields.contains(&&**name)) {
        Some((name, _)) => Err(bad(code, format!("{name} is not a field of the request"))),
        None => Ok(()),
    }
}

pub(super) fn title(body: &Json) -> Result<String, Refusal> {
    only(body, &["title"], "invalid_title")?;
    let title = body.text_at(&["title"]).unwrap_or_default().trim();
    if title.is_empty() {
        return Err(bad("empty_title", "the title is empty"));
    }
    Ok(title.to_owned())
}

/// An area is a repository of its own, so its name has to be one.
pub(super) fn area(body: &Json) -> Result<String, Refusal> {
    only(body, &["area"], "invalid_area")?;
    let area = body.text_at(&["area"]).unwrap_or_default().trim();
    if area.is_empty() {
        return Err(bad("empty_area", "the area is empty"));
    }
    if RESERVED.contains(&area) {
        return Err(bad("reserved_area", format!("{area} is not an area")));
    }
    let broken = |c: char| r"/\?#:".contains(c) || c.is_whitespace() || c.is_control();
    if area.starts_with(['.', '-']) || area.contains(broken) {
        return Err(bad(
            "invalid_area",
            "the area must be a single repository name",
        ));
    }
    Ok(area.to_owned())
}

pub(super) fn hold(body: &Json) -> Result<bool, Refusal> {
    let message = "the body holds hold: true or false";
    match body {
        Json::Object(fields) if fields.len() == 1 => match body.get("hold") {
            Some(Json::Bool(hold)) => Ok(*hold),
            _ => Err(bad("invalid_hold", message)),
        },
        _ => Err(bad("invalid_hold", message)),
    }
}

/// The first of the to-dos to check off.
pub(super) fn check(body: &Json) -> Result<Uuid, Refusal> {
    let invalid = || {
        bad(
            "invalid_check",
            "the body holds items: the ids of the to-dos to check off",
        )
    };
    only(body, &["items"], "invalid_check")?;
    let items = body.get("items").map(Json::list).unwrap_or_default();
    let items = items.iter().map(|item| item.text().and_then(Uuid::parse));
    let items: Option<Vec<_>> = items.collect();
    items
        .and_then(|items| items.first().copied())
        .ok_or_else(invalid)
}

/// The words that end a to-do of the owner. Without any it is ticked off.
pub(super) fn words(body: &Json) -> Result<&str, Refusal> {
    let invalid = "the body holds exactly one of option, text and rest: as_recommended";
    let Json::Object(fields) = body else {
        return Err(bad("invalid_answer", "an object is required"));
    };
    if body.get("option").is_some() {
        return Err(bad("not_an_option", "the to-do offers no such option"));
    }
    if body.get("rest").is_some() {
        return Err(bad("no_recommendation", "the to-do has no recommendation"));
    }
    match body.text_at(&["text"]) {
        Some(text) if fields.len() == 1 => Ok(if text.trim().is_empty() { "" } else { text }),
        _ => Err(bad("invalid_answer", invalid)),
    }
}

/// The agent that the request names, and the to-do.
pub(super) fn new_item(body: &Json) -> Result<(Option<&str>, TodoContent), Refusal> {
    const FIELDS: [&str; 9] = [
        "agent",
        "text",
        "due",
        "once_key",
        "external_ref",
        "external_state",
        "external_revision",
        "milestone",
        "labels",
    ];
    only(body, &FIELDS, "invalid_item")?;
    let wrong = |name: &str| bad("invalid_item", format!("{name} has a value it cannot take"));
    let given = |name| body.get(name).filter(|value| **value != Json::Null);
    let text = |name| match given(name) {
        None => Ok(None),
        Some(Json::Text(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(wrong(name)),
    };
    let once_key = text("once_key")?;
    let revision = match given("external_revision") {
        None => None,
        Some(Json::Int(revision)) => Some(*revision),
        Some(_) => return Err(wrong("external_revision")),
    };
    let closed = match text("external_state")? {
        None => None,
        Some("open") => Some(false),
        Some("closed") => Some(true),
        Some(_) => return Err(wrong("external_state")),
    };
    let labels = match given("labels") {
        None => &[],
        Some(Json::List(labels)) => labels.as_slice(),
        Some(_) => return Err(wrong("labels")),
    };
    let labels = labels.iter().map(|label| label.text());
    let labels: Option<Vec<_>> = labels.collect();
    let labels = labels.ok_or_else(|| wrong("labels"))?;
    let (agent, what, due) = (text("agent")?, text("text")?, text("due")?);
    let (reference, milestone) = (text("external_ref")?, text("milestone")?);

    let external = |message: &str| bad("invalid_external", message);
    if once_key.is_some_and(|key| {
        key.trim().is_empty() || key.chars().count() > KEY_LIMIT || key.contains('\0')
    }) {
        return Err(external(
            "once_key takes 1 to 512 characters, not all spaces",
        ));
    }
    if revision.is_some() && once_key.is_none() {
        return Err(external(
            "external_revision needs the once_key of the item it is a revision of",
        ));
    }
    let long = |text: &str, most| text.chars().count() > most;
    if reference.is_some_and(|text| long(text, REFERENCE_LIMIT))
        || milestone.is_some_and(|text| long(text, WORD_LIMIT))
        || labels.iter().any(|text| long(text, WORD_LIMIT))
    {
        return Err(external(
            "external_ref takes 2,048 characters, a milestone and a label 256",
        ));
    }
    if labels.len() > LABELS || labels.iter().any(|label| label.trim().is_empty()) {
        return Err(external("labels takes at most 100, none of them empty"));
    }
    let what = what.unwrap_or_default().trim();
    if what.is_empty() {
        return Err(bad("empty_text", "text is empty"));
    }
    if due.is_some_and(|due| !is_day(due)) {
        return Err(bad("invalid_due", "due must be a date as YYYY-MM-DD"));
    }
    let filled = |text: Option<&str>| {
        let text = text.map(str::trim).filter(|text| !text.is_empty());
        text.map(str::to_owned)
    };
    let todo = TodoContent {
        text: what.to_owned(),
        due: due.map(str::to_owned),
        // Kept as it was sent, because it only names the item.
        once_key: once_key.map(str::to_owned),
        revision,
        reference: filled(reference),
        closed,
        milestone: filled(milestone),
        labels: labels.iter().map(|label| label.trim().to_owned()).collect(),
    };
    Ok((agent, todo))
}

/// Whether the text is a day of the calendar as `YYYY-MM-DD`.
fn is_day(text: &str) -> bool {
    let shape = text.len() == 10
        && text.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shape {
        return false;
    }
    let number = |range: std::ops::Range<usize>| -> u32 { text[range].parse().expect("digits") };
    let (year, month, day) = (number(0..4), number(5..7), number(8..10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    year > 0 && (1..=days).contains(&day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_due_day_is_one_of_the_calendar() {
        for day in ["2027-01-02", "2028-02-29", "2000-02-29", "2027-12-31"] {
            assert!(is_day(day), "{day}");
        }
        for text in [
            "",
            "2027-1-2",
            "2027-02-29",
            "1900-02-29",
            "2027-04-31",
            "2027-13-01",
            "2027-00-10",
            "2027-01-00",
            "0000-01-01",
            "2027/01/02",
            "2027-01-02T",
            "내일 가자",
        ] {
            assert!(!is_day(text), "{text}");
        }
    }
}
