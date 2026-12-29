// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The language and the time zone in which the owner reads the core's fixed English words. What the agent, the owner
//! or other people wrote passes through unchanged, and so do words of the core that are not known here.

use std::fmt;
use std::str::FromStr;

/// Telegram's limit for one message, in UTF-16 units.
const MAX_MESSAGE: usize = 4096;
const DAY: i32 = 24 * 60;

/// English stays the default until the integration tests of `apps/lina-core` no longer expect it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    Korean,
    #[default]
    English,
}

impl FromStr for Language {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "ko" => Ok(Self::Korean),
            "en" => Ok(Self::English),
            _ => Err("the language is ko or en".into()),
        }
    }
}

/// A fixed distance from UTC. It knows no daylight saving time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    minutes: i32,
}

impl Default for Zone {
    /// Korean Standard Time.
    fn default() -> Self {
        Self { minutes: 9 * 60 }
    }
}

impl FromStr for Zone {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let minutes = || {
            let (sign, rest) = match text.as_bytes().first()? {
                b'+' => (1, &text[1..]),
                b'-' => (-1, &text[1..]),
                _ => return None,
            };
            let (hours, minutes) = rest.split_once(':')?;
            let number = |digits: &str| -> Option<i32> {
                let plain = digits.len() == 2 && digits.bytes().all(|b| b.is_ascii_digit());
                plain.then(|| digits.parse().ok())?
            };
            let (hours, minutes) = (number(hours)?, number(minutes)?);
            (minutes < 60 && hours * 60 + minutes <= 14 * 60)
                .then_some(sign * (hours * 60 + minutes))
        };
        minutes()
            .map(|minutes| Self { minutes })
            .ok_or_else(|| "the UTC offset looks like +09:00".into())
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.minutes {
            0 => f.write_str("UTC"),
            540 => f.write_str("KST"),
            minutes => {
                let sign = if minutes < 0 { '-' } else { '+' };
                let minutes = minutes.abs();
                write!(f, "UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
            }
        }
    }
}

impl Zone {
    /// `text` with the time at its start, `2024-02-29 12:00 UTC`, moved to this zone. `None` without one.
    fn moved(self, text: &str) -> Option<String> {
        const SHAPE: &[u8] = b"0000-00-00 00:00 UTC";
        let time = text.as_bytes().get(..SHAPE.len())?;
        let fits = time.iter().zip(SHAPE).all(|(byte, shape)| match shape {
            b'0' => byte.is_ascii_digit(),
            _ => byte == shape,
        });
        if !fits {
            return None;
        }
        let number = |from: usize, to: usize| text[from..to].parse::<i32>().ok();
        let (mut year, mut month, mut day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
        let minute = number(11, 13)? * 60 + number(14, 16)? + self.minutes;
        day += minute.div_euclid(DAY);
        if day < 1 {
            month -= 1;
            if month < 1 {
                (year, month) = (year - 1, 12);
            }
            day = days_in(year, month)?;
        } else if day > days_in(year, month)? {
            (month, day) = (month + 1, 1);
            if month > 12 {
                (year, month) = (year + 1, 1);
            }
        }
        let minute = minute.rem_euclid(DAY);
        Some(format!(
            "{year:04}-{month:02}-{day:02} {:02}:{:02} {self}{}",
            minute / 60,
            minute % 60,
            &text[SHAPE.len()..]
        ))
    }
}

fn days_in(year: i32, month: i32) -> Option<i32> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    Some(match month {
        2 => 28 + i32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    })
}

/// How this owner reads what the bridge shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Words {
    pub language: Language,
    pub zone: Zone,
}

/// The core's fixed sentences. A sentence is replaced only as a whole.
const SENTENCES: [(&str, &str); 26] = [
    ("Approve", "승인"),
    ("Reject", "거절"),
    (
        "It still waits for your answer.",
        "아직 결정을 기다리고 있어요.",
    ),
    (
        "Rejected. Nothing was sent.",
        "거절했어요. 아무것도 보내지 않았어요.",
    ),
    (
        "The request behind it was corrected. Nothing was sent.",
        "요청이 수정되어 이 승인은 닫혔어요. 아무것도 보내지 않았어요.",
    ),
    (
        "Approved. It is being sent.",
        "승인했어요. 보내는 중이에요.",
    ),
    (
        "Approved, but it is unknown whether it went out.",
        "승인했지만 실제로 보내졌는지 확인되지 않았어요.",
    ),
    ("Approved and sent.", "승인했고, 보냈어요."),
    (
        "Approved, but it did not go out.",
        "승인했지만 보내지 못했어요.",
    ),
    (
        "This approval is not known any more. Nothing was sent.",
        "더 이상 없는 승인이에요. 아무것도 보내지 않았어요.",
    ),
    (
        "the account is not confirmed to be the owner's",
        "보내는 계정이 본인 것인지 확인되지 않았어요.",
    ),
    (
        "the account is not confirmed to belong to this sender",
        "보내는 계정이 본인 것인지 확인되지 않았어요.",
    ),
    ("this act was done already", "이미 처리한 일이에요."),
    (
        "an earlier attempt may have gone out; check the receiver first",
        "앞선 시도가 이미 전달됐을 수 있어요. 받는 쪽을 먼저 확인해 주세요.",
    ),
    (
        "I kept this in our conversation but did not act on it. I can only take text that you write yourself.",
        "대화에는 남겼지만 실행하지는 않았어요. 직접 쓴 글만 요청으로 받을 수 있어요.",
    ),
    (
        "The reply took too long.",
        "답변이 너무 오래 걸려 멈췄어요.",
    ),
    (
        "I restarted before I could reply. Send the message again.",
        "답하기 전에 다시 시작됐어요. 메시지를 다시 보내 주세요.",
    ),
    (
        "I already took this command. /excluded shows what is excluded now.",
        "이미 처리한 명령이에요. 지금 제외된 목록은 /excluded 로 볼 수 있어요.",
    ),
    (
        "Write the words to find after /search.",
        "/search 뒤에 찾을 말을 적어 주세요.",
    ),
    (
        "Use a number from /search.",
        "/search 결과의 번호를 적어 주세요.",
    ),
    (
        "Use a number from /rooms.",
        "/rooms 목록의 번호를 적어 주세요.",
    ),
    (
        "Use a number from /excluded.",
        "/excluded 목록의 번호를 적어 주세요.",
    ),
    ("No rooms.", "대화방이 없어요."),
    ("No messages found.", "찾은 메시지가 없어요."),
    (
        "There are older ones. More words narrow the search.",
        "더 오래된 메시지도 있어요. 낱말을 더하면 범위가 좁아져요.",
    ),
    ("Nothing is excluded.", "제외한 곳이 없어요."),
];

impl Words {
    /// The Korean or the English one of two texts of the bridge itself.
    pub(crate) fn pick<'a>(self, korean: &'a str, english: &'a str) -> &'a str {
        match self.language {
            Language::Korean => korean,
            Language::English => english,
        }
    }

    fn sentence(self, text: &str) -> &str {
        let known = SENTENCES.iter().find(|(english, _)| *english == text);
        known.map_or(text, |(english, korean)| self.pick(korean, english))
    }

    pub(crate) fn button(self, text: &str) -> &str {
        self.sentence(text)
    }

    /// What a pressed button shows.
    pub(crate) fn notice(self, text: &str) -> String {
        match text.strip_prefix("Nothing was sent: ") {
            Some(why) if self.language == Language::Korean => {
                format!("보내지 않았어요: {}", self.sentence(why))
            }
            _ => self.sentence(text).to_owned(),
        }
    }

    /// What the core sends on its own. Only an approval has the question about a send at its start.
    pub(crate) fn alert(self, text: &str, approval: bool) -> String {
        if self.language == Language::English {
            return text.to_owned();
        }
        let korean = if approval {
            question(text)
        } else {
            text.strip_prefix("The reply failed: ")
                .map(|why| format!("답변하지 못했어요: {why}"))
                .or_else(|| finished(text))
        };
        korean
            .filter(|korean| korean.encode_utf16().count() <= MAX_MESSAGE)
            .unwrap_or_else(|| self.sentence(text).to_owned())
    }

    /// The core's answer to a messenger command, in the parts Telegram takes.
    pub(crate) fn answer(self, command: &str, parts: &[&str]) -> Vec<String> {
        let whole = parts.concat();
        let lines = whole.split('\n').enumerate();
        let lines: Vec<_> = lines
            .map(|(index, line)| {
                match command {
                    "/rooms" => self.room(line),
                    "/search" => self.found(line),
                    // The first line is the name of the room.
                    "/context" if index > 0 => self.said(line),
                    "/exclude" | "/allow" => self.changed(line),
                    _ => None,
                }
                .unwrap_or_else(|| self.sentence(line).to_owned())
            })
            .collect();
        split(&lines.join("\n"))
    }

    /// `1. family (imessage/owner), 2 messages, latest 2024-02-29 12:00 UTC`
    fn room(self, line: &str) -> Option<String> {
        if let Some(more) = line.strip_suffix(" more. /rooms TEXT finds one by its name.") {
            let korean = format!("{more}곳이 더 있어요. /rooms 뒤에 이름을 적으면 찾을 수 있어요.");
            return Some(self.pick(&korean, line).to_owned());
        }
        let Some((room, latest)) = line.rsplit_once(" messages, latest ") else {
            return self.unread(line);
        };
        let latest = self.zone.moved(latest);
        let latest = latest.as_deref().unwrap_or(match self.language {
            Language::Korean => "시각 모름",
            Language::English => "unknown time",
        });
        let (room, count) = room.rsplit_once(", ")?;
        Some(
            self.pick(
                &format!("{room}, 메시지 {count}개, 최근 {latest}"),
                &format!("{room}, {count} messages, latest {latest}"),
            )
            .to_owned(),
        )
    }

    /// `1. 2024-02-29 12:00 UTC, family (imessage/owner)`, and the message below it, which is indented.
    fn found(self, line: &str) -> Option<String> {
        if line.starts_with(' ') {
            return Some(line.to_owned());
        }
        match line.split_once(". ") {
            Some((number, rest)) if number.bytes().all(|b| b.is_ascii_digit()) => {
                Some(format!("{number}. {}", self.zone.moved(rest)?))
            }
            _ => self.unread(line),
        }
    }

    /// `> 2024-02-29 12:00 UTC mina: dinner at seven`
    fn said(self, line: &str) -> Option<String> {
        let (mark, rest) = line.split_at_checked(2)?;
        let moved = self.zone.moved(rest);
        // Nothing here is a sentence of the core.
        Some(moved.map_or_else(|| line.to_owned(), |rest| format!("{mark}{rest}")))
    }

    fn changed(self, line: &str) -> Option<String> {
        if self.language == Language::English {
            return None;
        }
        if let Some(name) = line
            .strip_prefix("Excluded: ")
            .and_then(|rest| rest.strip_suffix(". /excluded shows how to undo it."))
        {
            return Some(format!(
                "제외했어요: {}. 되돌리는 방법은 /excluded 로 볼 수 있어요.",
                place(name)
            ));
        }
        if let Some(name) = line
            .strip_prefix("Allowed again: ")
            .and_then(|rest| rest.strip_suffix('.'))
        {
            return Some(format!("다시 읽어요: {}.", place(name)));
        }
        let name = line.strip_suffix(" stays excluded, because its whole account is.")?;
        Some(format!("계정 전체가 제외되어 있어 계속 제외돼요: {name}."))
    }

    /// `! Not everything from imessage/owner was read (stopped).`
    fn unread(self, line: &str) -> Option<String> {
        let rest = line.strip_prefix("! Not everything from ")?;
        let (source, code) = rest.rsplit_once(" was read (")?;
        let korean = format!("! {source}에서 읽지 못한 메시지가 있어요 ({code}");
        Some(self.pick(&korean, line).to_owned())
    }
}

/// A whole account has no name in brackets.
fn place(name: &str) -> String {
    match name.strip_prefix("everything from ") {
        Some(source) if !name.ends_with(')') => format!("{source} 전체"),
        _ => name.to_owned(),
    }
}

/// `Send this from me to you?`, an empty line and what is sent.
fn question(text: &str) -> Option<String> {
    let (head, body) = text.split_once("?\n\n")?;
    let names = head.strip_prefix("Send this from ")?;
    let (from, to) = names.split_once(" to ")?;
    // With a second " to " it is unclear where the account ends. Approving must not rest on a guess.
    (!to.contains(" to "))
        .then(|| format!("이대로 보낼까요?\n보내는 계정: {from}\n받는 곳: {to}\n\n{body}"))
}

/// The end of work, `Finished "title".`, and its result.
fn finished(text: &str) -> Option<String> {
    let (head, result) = match text.split_once('\n') {
        Some((head, result)) => (head, format!("\n{result}")),
        None => (text, String::new()),
    };
    if let Some(title) = head
        .strip_prefix("Finished \"")
        .and_then(|rest| rest.strip_suffix("\"."))
    {
        return Some(format!("\"{title}\" 작업을 마쳤어요.{result}"));
    }
    let rest = head
        .strip_prefix("Could not finish \"")?
        .strip_suffix('.')?;
    let (title, why) = rest.rsplit_once("\": ")?;
    let why = match why.strip_prefix("the work ended with exit code ") {
        Some(code) => format!("종료 코드 {code}"),
        None if why == "the work was cut off" => "도중에 끊김".into(),
        None => return None,
    };
    Some(format!(
        "\"{title}\" 작업을 마치지 못했어요: {why}.{result}"
    ))
}

/// Cuts between characters, so each part fits in one message.
pub(crate) fn split(text: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut units = 0;
    for ch in text.chars() {
        units += ch.len_utf16();
        if units > MAX_MESSAGE {
            units = ch.len_utf16();
            parts.push(String::new());
        }
        parts.last_mut().expect("one part").push(ch);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    const KOREAN: Words = Words {
        language: Language::Korean,
        zone: Zone { minutes: 540 },
    };

    #[test]
    fn a_time_moves_over_the_ends_of_days_months_and_years() {
        for (zone, utc, local) in [
            ("+09:00", "2024-02-28 15:00 UTC", "2024-02-29 00:00 KST"),
            ("+09:00", "2023-02-28 15:00 UTC", "2023-03-01 00:00 KST"),
            (
                "+09:00",
                "2023-12-31 23:59 UTC, x",
                "2024-01-01 08:59 KST, x",
            ),
            (
                "-05:30",
                "2024-01-01 05:00 UTC",
                "2023-12-31 23:30 UTC-05:30",
            ),
            (
                "-01:00",
                "2024-03-01 00:10 UTC",
                "2024-02-29 23:10 UTC-01:00",
            ),
            ("+00:00", "2024-03-01 00:10 UTC", "2024-03-01 00:10 UTC"),
        ] {
            let zone: Zone = zone.parse().unwrap();
            assert_eq!(zone.moved(utc).as_deref(), Some(local));
        }
        for text in [
            "",
            "가",
            "unknown time",
            "2024-13-01 23:00 UTC",
            "2024-02-29 12:00",
        ] {
            assert_eq!(Zone::default().moved(text), None, "{text}");
        }
        for text in [
            "", "9", "+9:00", "+09:60", "+15:00", "+0９:00", "++9:00", "09:00",
        ] {
            assert!(text.parse::<Zone>().is_err(), "{text}");
        }
    }

    #[test]
    fn a_command_answer_is_local_but_what_people_wrote_is_unchanged() {
        let answer = |command, text: &str| KOREAN.answer(command, &[text]).concat();
        assert_eq!(
            answer(
                "/search",
                "1. 2024-02-29 15:02 UTC, team (im/me)\n   mina: No rooms.\n2. unknown time, a (b)\n   \
                 1. 2024-02-29 12:02 UTC\nThere are older ones. More words narrow the search."
            ),
            "1. 2024-03-01 00:02 KST, team (im/me)\n   mina: No rooms.\n2. unknown time, a (b)\n   \
             1. 2024-02-29 12:02 UTC\n더 오래된 메시지도 있어요. 낱말을 더하면 범위가 좁아져요."
        );
        assert_eq!(
            answer(
                "/context",
                "No rooms. (im/me)\n  2024-02-29 12:00 UTC mina: at 2024-02-29 12:00 UTC\n> 2024-02-29 12:01 UTC 가: b"
            ),
            "No rooms. (im/me)\n  2024-02-29 21:00 KST mina: at 2024-02-29 12:00 UTC\n> 2024-02-29 21:01 KST 가: b"
        );
        assert_eq!(
            answer(
                "/rooms",
                "1. a, 1 messages, latest (im), 2 messages, latest 2024-02-29 12:00 UTC"
            ),
            "1. a, 1 messages, latest (im), 메시지 2개, 최근 2024-02-29 21:00 KST"
        );
        assert_eq!(
            answer(
                "/exclude",
                "Excluded: everything from im/me. /excluded shows how to undo it."
            ),
            "제외했어요: im/me 전체. 되돌리는 방법은 /excluded 로 볼 수 있어요."
        );
    }

    #[test]
    fn a_long_answer_loses_nothing_and_a_time_cut_in_two_still_moves() {
        let text = format!(
            "a (b)\n> 2024-02-29 12:00 UTC m: {}",
            "\u{1f600}".repeat(3000)
        );
        let (first, second) = text.split_at(20);
        let parts = KOREAN.answer("/context", &[first, second]);
        assert!(
            parts.len() == 2
                && parts
                    .iter()
                    .all(|part| part.encode_utf16().count() <= MAX_MESSAGE)
        );
        assert_eq!(parts.concat(), text.replace("12:00 UTC", "21:00 KST"));
    }

    #[test]
    fn an_approval_keeps_its_exact_account_receiver_and_text() {
        assert_eq!(
            KOREAN.alert("Send this from me to mina?\n\nApprove?\n\nyes", true),
            "이대로 보낼까요?\n보내는 계정: me\n받는 곳: mina\n\nApprove?\n\nyes"
        );
        for unclear in ["Send this from a to b to c?\n\nx", "the end of a long text"] {
            assert_eq!(KOREAN.alert(unclear, true), unclear);
        }
        assert_eq!(
            KOREAN.alert(
                "Could not finish \"a\": the work ended with exit code 3.\nlog",
                false
            ),
            "\"a\" 작업을 마치지 못했어요: 종료 코드 3.\nlog"
        );
        assert_eq!(
            KOREAN.alert("I sent it. Approve", false),
            "I sent it. Approve"
        );
    }
}
