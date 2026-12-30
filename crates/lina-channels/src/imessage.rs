// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::io::BufRead;

use crate::exclusion::ChannelExclusionPolicy;
use crate::message::{
    Attachment, Author, AuthorId, MessageDraft, NativeId, RoomId, RoomKey, SourceId,
};
use crate::plugin::{
    Collected, Line, Lines, PassStatus, PluginBatch, optional_text, present, text,
};
use lina_contract::json::Json;

/// Seconds from the Unix epoch to 2001-01-01, where Apple's times start.
const APPLE_EPOCH: i64 = 978_307_200;
/// Older macOS stored seconds. As nanoseconds, this is within the first hour of 2001.
const MOST_SECONDS: i64 = 1_000_000_000_000;
/// Stands in the text where an attachment is shown.
const ATTACHMENT_MARK: char = '\u{fffc}';
/// From here on, `associated_message_type` is a sticker, a reaction, its removal or a vote.
const FIRST_REACTION: i64 = 1000;
/// The files behind a link preview, which the person did not send.
const PREVIEW: &str = ".pluginPayloadAttachment";

/// Reads rows of the macOS Messages store, one JSON object per line, with the
/// column names of that store. `README.md` describes the fields.
pub fn read_imessage_jsonl(
    input: impl BufRead,
    source: &SourceId,
    policy: &ChannelExclusionPolicy,
    now_us: i64,
) -> PluginBatch {
    let mut lines = Lines::new(input);
    let mut collected = Collected::new(source, policy, now_us);
    loop {
        let line = match lines.next() {
            Ok(Some(Line::Text(line))) => Json::parse(&line),
            Ok(Some(Line::Refused)) => None,
            Ok(None) => return collected.finish(PassStatus::Complete, None),
            Err(code) => return collected.finish(PassStatus::Partial(code), None),
        };
        if line.as_ref().and_then(is_event) == Some(true) {
            continue;
        }
        let draft = line.and_then(|line| message(&line, source));
        if let Err(code) = collected.add(draft) {
            return collected.finish(PassStatus::Partial(code), None);
        }
    }
}

/// A reaction or a group event, such as a new name for the room, is no message.
fn is_event(line: &Json) -> Option<bool> {
    let reaction = number(line, "associated_message_type")? >= FIRST_REACTION;
    Some(reaction || number(line, "item_type")? != 0)
}

fn message(line: &Json, source: &SourceId) -> Option<MessageDraft> {
    is_event(line)?;
    let edited = time_us(number(line, "date_edited")?);
    let retracted = time_us(number(line, "date_retracted")?);
    let mut body = optional_text(line, "text")?
        .unwrap_or_default()
        .replace(ATTACHMENT_MARK, "");
    let mut attachments = vec![];
    match present(line, "attachments") {
        None => {}
        Some(Json::List(items)) => {
            for item in items {
                attachments.extend(attachment(item)?);
            }
        }
        Some(_) => return None,
    }
    if retracted.is_some() {
        // An empty version replaces the text that an earlier pass stored.
        body.clear();
        attachments.clear();
    } else if body.trim().is_empty() && attachments.is_empty() {
        // The export missed the text, which newer systems keep in `attributedBody`.
        return None;
    }
    let author = if number(line, "is_from_me")? != 0 {
        "me".to_owned()
    } else {
        filled(line, "handle")?.unwrap_or_else(|| "unknown".to_owned())
    };
    Some(MessageDraft {
        room: RoomKey::new(source.clone(), RoomId::new(text(line, "chat_guid")?).ok()?),
        room_name: filled(line, "display_name")?,
        native_id: NativeId::new(text(line, "guid")?).ok()?,
        author: Author {
            id: AuthorId::new(author).ok()?,
            name: None,
        },
        timestamp_us: time_us(number(line, "date")?)?,
        edited_us: retracted.max(edited),
        body,
        attachments,
    })
}

/// SQLite has no booleans, but an exporter may write them. An absent number is 0,
/// as in the store. `None` is a field of the wrong type.
fn number(line: &Json, name: &str) -> Option<i64> {
    match present(line, name) {
        None => Some(0),
        Some(Json::Int(value)) => Some(*value),
        Some(Json::Bool(value)) => Some(i64::from(*value)),
        Some(_) => None,
    }
}

/// The store uses an empty text like an absent one.
fn filled(value: &Json, name: &str) -> Option<Option<String>> {
    Some(optional_text(value, name)?.filter(|text| !text.trim().is_empty()))
}

/// Microseconds since the Unix epoch. The store writes 0 for no time.
fn time_us(apple: i64) -> Option<i64> {
    if apple <= 0 {
        return None;
    }
    let us = if apple > MOST_SECONDS {
        apple / 1000
    } else {
        apple * 1_000_000
    };
    Some(us + APPLE_EPOCH * 1_000_000)
}

/// The inner `None` is a file that is no part of the message.
fn attachment(item: &Json) -> Option<Option<Attachment>> {
    let name = match filled(item, "transfer_name")? {
        Some(name) => name,
        None => filled(item, "filename")?.unwrap_or_else(|| "file".to_owned()),
    };
    // A path would tell where the file is on the owner's machine.
    let name = name.rsplit('/').next().unwrap_or_default();
    if name.ends_with(PREVIEW) {
        return Some(None);
    }
    Some(Some(Attachment {
        name: name.to_owned(),
        kind: match filled(item, "mime_type")? {
            Some(kind) => Some(kind),
            None => filled(item, "uti")?,
        },
        size: u64::try_from(number(item, "total_bytes")?)
            .ok()
            .filter(|size| *size > 0),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_times_in_seconds_and_nanoseconds_are_the_same_moment() {
        for (apple, us) in [
            (730_900_800, Some(1_709_208_000_000_000)),
            (730_900_800_123_456_789, Some(1_709_208_000_123_456)),
            (0, None),
            (-1, None),
        ] {
            assert_eq!(time_us(apple), us, "{apple}");
        }
        // Neither unit overflows.
        assert!(time_us(MOST_SECONDS).is_some() && time_us(i64::MAX).is_some());
    }
}
