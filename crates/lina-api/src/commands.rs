// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The messenger commands a person types, in the terminal and in Telegram. Both ask
//! the same routes and get the same words.

use crate::http::encode;
use crate::json::Json;

pub const HELP: &str =
    "  /rooms [TEXT]        list the messenger rooms, or those with TEXT in the name
  /search WORDS        find messenger messages with all of these words
  /context N           show what was written around number N of that search
  /exclude N           no longer read or show room N of /rooms
  /exclude source N    the same for the whole account that room N belongs to
  /excluded            show what is excluded
  /allow N             read and show number N of /excluded again";

const ROOMS: usize = 20;
const FOUND: usize = 10;
/// The longest text of one message in a list, and in its context.
const BRIEF: usize = 200;
const FULL: usize = 1000;

/// The lists that the person saw last. Only a number from one of them names a room or
/// a message, so nobody acts on an id they have mistyped.
#[derive(Default)]
pub struct Commands {
    rooms: Vec<Json>,
    found: Vec<Json>,
    excluded: Vec<Json>,
}

fn text<'a>(value: &'a Json, name: &str) -> &'a str {
    value.text_at(&[name]).unwrap_or_default()
}

fn list(value: &Json, name: &str) -> Vec<Json> {
    value.get(name).map(Json::list).unwrap_or_default().to_vec()
}

fn chosen<'a>(from: &'a [Json], number: &str) -> Option<&'a Json> {
    from.get(number.parse::<usize>().ok()?.checked_sub(1)?)
}

/// One line, so that a message cannot pass for one of ours.
fn line(text: &str, most: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn when(value: &Json, name: &str) -> String {
    let Some(Json::Int(us)) = value.get(name) else {
        return "unknown time".into();
    };
    let minutes = us.div_euclid(60_000_000);
    let (days, minute) = (minutes.div_euclid(1440), minutes.rem_euclid(1440));
    // The Gregorian date, counting years from March in cycles of 400 years.
    let days = days + 719_468;
    let (cycle, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + cycle * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        minute / 60,
        minute % 60
    )
}

/// The name, or the id when there is none, and the account.
fn place(value: &Json, name: &str) -> String {
    let source = line(text(value, "source"), BRIEF);
    let room = [text(value, name), text(value, "room")]
        .map(|text| line(text, BRIEF))
        .into_iter()
        .find(|text| !text.is_empty());
    match room {
        Some(room) => format!("{room} ({source})"),
        None => format!("everything from {source}"),
    }
}

fn said(message: &Json, most: usize) -> String {
    let author = [&["author", "name"], &["author", "id"]]
        .map(|path| line(message.text_at(path).unwrap_or_default(), BRIEF))
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    let mut said = format!("{author}: {}", line(text(message, "text"), most));
    for file in list(message, "attachments") {
        said.push_str(&format!(" [file: {}]", line(text(&file, "name"), BRIEF)));
    }
    said
}

fn incomplete(answer: &Json) -> String {
    list(answer, "incomplete")
        .iter()
        .map(|source| {
            format!(
                "\n! Not everything from {} was read ({}).",
                line(text(source, "source"), BRIEF),
                text(source, "code")
            )
        })
        .collect()
}

/// The command without the name of the bot, which Telegram can add, and what follows it.
fn split(command: &str) -> (&str, &str) {
    let command = command.trim();
    let (name, rest) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    let name = name.split_once('@').map_or(name, |(name, _)| name);
    (name, rest.trim())
}

/// Whether `command` changes the exclusions. Every other one only reads.
pub(crate) fn changes(command: &str) -> bool {
    matches!(split(command).0, "/exclude" | "/allow")
}

impl Commands {
    /// Answers `command`, or `None` when it is no messenger command. `call` asks a route
    /// with a method, a path and a body, and gives the words for a refusal.
    pub fn run(
        &mut self,
        command: &str,
        mut call: impl FnMut(&str, &str, Option<&Json>) -> Result<Json, String>,
    ) -> Option<String> {
        let (name, rest) = split(command);
        let mut get = |path: String| call("GET", &format!("/api/lina/channels/{path}"), None);
        let result = match name {
            "/rooms" => get("rooms".into()).map(|answer| self.list_rooms(&answer, rest)),
            "/search" if rest.is_empty() => Ok("Write the words to find after /search.".into()),
            "/search" => get(format!("messages?limit={FOUND}&text={}", encode(rest)))
                .map(|answer| self.list_found(&answer)),
            "/context" => match chosen(&self.found, rest) {
                Some(message) => get(format!("context?message={}", encode(text(message, "id"))))
                    .map(|answer| show_context(&answer)),
                None => Ok("Use a number from /search.".into()),
            },
            "/excluded" => get("exclusions".into()).map(|answer| self.list_excluded(&answer)),
            "/exclude" => {
                let (whole, number) = match rest.strip_prefix("source") {
                    Some(number) => (true, number.trim()),
                    None => (false, rest),
                };
                match chosen(&self.rooms, number) {
                    Some(room) => change(&mut call, "exclude", room, whole),
                    None => Ok("Use a number from /rooms.".into()),
                }
            }
            "/allow" => match chosen(&self.excluded, rest) {
                Some(excluded) => {
                    let whole = text(excluded, "room").is_empty();
                    change(&mut call, "allow", excluded, whole)
                }
                None => Ok("Use a number from /excluded.".into()),
            },
            _ => return None,
        };
        Some(result.unwrap_or_else(|problem| problem))
    }

    fn list_rooms(&mut self, answer: &Json, wanted: &str) -> String {
        let wanted = wanted.to_lowercase();
        self.rooms = list(answer, "rooms");
        self.rooms
            .retain(|room| place(room, "name").to_lowercase().contains(&wanted));
        let hidden = self.rooms.len().saturating_sub(ROOMS);
        self.rooms.truncate(ROOMS);
        let mut shown: Vec<_> = self
            .rooms
            .iter()
            .enumerate()
            .map(|(index, room)| {
                format!(
                    "{}. {}, {} messages, latest {}",
                    index + 1,
                    place(room, "name"),
                    room.get("messages").unwrap_or(&Json::Null),
                    when(room, "latest_us")
                )
            })
            .collect();
        if shown.is_empty() {
            shown.push("No rooms.".into());
        }
        if hidden > 0 {
            shown.push(format!("{hidden} more. /rooms TEXT finds one by its name."));
        }
        shown.join("\n") + &incomplete(answer)
    }

    fn list_found(&mut self, answer: &Json) -> String {
        self.found = list(answer, "messages");
        let mut shown: Vec<_> = self
            .found
            .iter()
            .enumerate()
            .map(|(index, message)| {
                format!(
                    "{}. {}, {}\n   {}",
                    index + 1,
                    when(message, "timestamp_us"),
                    place(message, "room_name"),
                    said(message, BRIEF)
                )
            })
            .collect();
        if shown.is_empty() {
            shown.push("No messages found.".into());
        }
        if answer.get("more") == Some(&Json::Bool(true)) {
            shown.push("There are older ones. More words narrow the search.".into());
        }
        shown.join("\n") + &incomplete(answer)
    }

    fn list_excluded(&mut self, answer: &Json) -> String {
        self.excluded = list(answer, "exclusions");
        if self.excluded.is_empty() {
            return "Nothing is excluded.".into();
        }
        let excluded = self.excluded.iter().enumerate();
        excluded
            .map(|(index, excluded)| format!("{}. {}", index + 1, place(excluded, "name")))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn show_context(answer: &Json) -> String {
    let message = answer.get("message").cloned().unwrap_or(Json::Null);
    let mut shown = vec![place(&message, "room_name")];
    let mut show = |mark: &str, message: &Json| {
        shown.push(format!(
            "{mark} {} {}",
            when(message, "timestamp_us"),
            said(message, FULL)
        ));
    };
    for message in list(answer, "before") {
        show(" ", &message);
    }
    show(">", &message);
    for message in list(answer, "after") {
        show(" ", &message);
    }
    shown.join("\n")
}

fn change(
    call: &mut impl FnMut(&str, &str, Option<&Json>) -> Result<Json, String>,
    verb: &str,
    of: &Json,
    whole: bool,
) -> Result<String, String> {
    let source = ("source", text(of, "source").into());
    let (body, name) = if whole {
        let body = Json::object([source]);
        let name = place(&body, "name");
        (body, name)
    } else {
        let body = Json::object([source, ("room", text(of, "room").into())]);
        (body, place(of, "name"))
    };
    let answer = call("POST", &format!("/api/lina/channels/{verb}"), Some(&body))?;
    let still = answer.get("excluded") == Some(&Json::Bool(true));
    Ok(match (verb, still) {
        ("exclude", _) => format!("Excluded: {name}. /excluded shows how to undo it."),
        (_, false) => format!("Allowed again: {name}."),
        (_, true) => format!("{name} stays excluded, because its whole account is."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_shown_as_dates() {
        for (us, shown) in [
            (0, "1970-01-01 00:00 UTC"),
            (1_709_208_059_999_999, "2024-02-29 12:00 UTC"),
            (1_704_067_199_000_000, "2023-12-31 23:59 UTC"),
            (951_868_800_000_000, "2000-03-01 00:00 UTC"),
        ] {
            assert_eq!(when(&Json::object([("at", Json::Int(us))]), "at"), shown);
        }
    }

    #[test]
    fn a_message_stays_on_its_own_line() {
        let message = Json::parse(
            r#"{"author":{"id":"u1","name":"Mina\nlina>"},"text":"a\n2. b","attachments":[{"name":"x\ny"}]}"#,
        );
        assert_eq!(said(&message.unwrap(), 6), "Mina lina>: a 2. b [file: x y]");
        assert_eq!(line("가나다", 2), "가나…");
    }
}
