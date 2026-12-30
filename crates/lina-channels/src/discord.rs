// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::io::BufRead;

use crate::exclusion::ChannelExclusionPolicy;
use crate::message::{Author, AuthorId, MessageDraft, NativeId, RoomId, RoomKey, SourceId};
use crate::plugin::{
    Collected, Line, Lines, PassStatus, PluginBatch, attachment, optional_text, present, text,
};
use lina_contract::json::Json;

/// Reads Discord message objects, one per line, as the REST API returns them.
///
/// An exporter may add `channel_name`. A thread has a channel id of its own, so
/// it is a room of its own, and excluding its parent does not exclude it.
/// Attachment addresses are signed, so they are not kept.
pub fn read_discord_jsonl(
    input: impl BufRead,
    source: &SourceId,
    policy: &ChannelExclusionPolicy,
    now_us: i64,
) -> PluginBatch {
    let mut lines = Lines::new(input);
    let mut collected = Collected::new(source, policy, now_us);
    loop {
        let draft = match lines.next() {
            Ok(Some(Line::Text(line))) => {
                Json::parse(&line).and_then(|line| message(&line, source))
            }
            Ok(Some(Line::Refused)) => None,
            Ok(None) => return collected.finish(PassStatus::Complete, None),
            Err(code) => return collected.finish(PassStatus::Partial(code), None),
        };
        if let Err(code) = collected.add(draft) {
            return collected.finish(PassStatus::Partial(code), None);
        }
    }
}

fn message(line: &Json, source: &SourceId) -> Option<MessageDraft> {
    let author = line.get("author")?;
    let name = match optional_text(author, "global_name")? {
        Some(name) => Some(name),
        None => optional_text(author, "username")?,
    };
    let attachments = match present(line, "attachments") {
        None => vec![],
        Some(Json::List(items)) => items
            .iter()
            .map(|item| attachment(item, "filename", "content_type"))
            .collect::<Option<_>>()?,
        Some(_) => return None,
    };
    Some(MessageDraft {
        room: RoomKey::new(
            source.clone(),
            RoomId::new(snowflake(line, "channel_id")?).ok()?,
        ),
        room_name: optional_text(line, "channel_name")?,
        native_id: NativeId::new(snowflake(line, "id")?).ok()?,
        author: Author {
            id: AuthorId::new(snowflake(author, "id")?).ok()?,
            name,
        },
        timestamp_us: timestamp_us(text(line, "timestamp")?)?,
        edited_us: match optional_text(line, "edited_timestamp")? {
            Some(at) => Some(timestamp_us(&at)?),
            None => None,
        },
        body: text(line, "content")?.to_owned(),
        attachments,
    })
}

/// Discord ids are decimal strings.
fn snowflake<'a>(value: &'a Json, name: &str) -> Option<&'a str> {
    text(value, name).filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// Microseconds since the epoch of an RFC 3339 time. An impossible date is refused.
fn timestamp_us(text: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let digits = text.get(range)?;
        digits
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| digits.parse().ok())?
    };
    let bytes = text.as_bytes();
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if separators.iter().any(|(at, b)| bytes.get(*at) != Some(b)) {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1..=days_in_month).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut at = 19;
    let mut micros = 0;
    if bytes.get(at) == Some(&b'.') {
        let digits = bytes[at + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        let kept = digits.min(6);
        micros = number(at + 1..at + 1 + kept)? * 10_i64.pow(6 - kept as u32);
        at += 1 + digits;
    }
    let offset_minutes = match bytes.get(at)? {
        b'Z' if text.len() == at + 1 => 0,
        sign @ (b'+' | b'-') if text.len() == at + 6 && bytes[at + 3] == b':' => {
            let (hours, minutes) = (number(at + 1..at + 3)?, number(at + 4..at + 6)?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            (hours * 60 + minutes) * if *sign == b'-' { -1 } else { 1 }
        }
        _ => return None,
    };

    // Days since the epoch in the Gregorian calendar, counting years from March.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days =
        365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day
            - 1
            - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + (minute - offset_minutes) * 60 + second;
    Some(seconds * 1_000_000 + micros)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_to_the_microsecond_and_impossible_ones_refused() {
        for (text, us) in [
            ("1970-01-01T00:00:00Z", 0),
            ("2024-02-29T12:00:00.123456+00:00", 1_709_208_000_123_456),
            ("2024-02-29T21:00:00.123+09:00", 1_709_208_000_123_000),
            ("2024-02-29T11:30:00.1234567-00:30", 1_709_208_000_123_456),
            ("2023-12-31T23:59:59Z", 1_704_067_199_000_000),
        ] {
            assert_eq!(timestamp_us(text), Some(us), "{text}");
        }
        for text in [
            "",
            "2024-02-29",
            "2023-02-29T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:00:00",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00Zjunk",
            "2024-01-01T00:00:00+9:00",
            "2024-01-01T00:00:0한",
            "+024-01-01T00:00:00Z",
        ] {
            assert_eq!(timestamp_us(text), None, "{text}");
        }
    }
}
