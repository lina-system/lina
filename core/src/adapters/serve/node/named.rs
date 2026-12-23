//! The model a chat event names and the usage it gives, read while its bytes pass. The event is not held, so one of any
//! length is read in the same small memory (lina#1501), and it is checked to the end: one that is no JSON object names
//! and gives nothing, as it does for the engine, which cannot parse it.

/// What the events of an answer named so far.
#[derive(Debug, Default, PartialEq)]
pub(super) enum Named {
    #[default]
    NotYet,
    Model(String),
    /// An event named a model that is no model id; the engine leaves it out, and so does the record.
    Other,
}

/// A model id of 128 characters as JSON writes it at most: each escaped, and the quotes. A longer string is no id.
const TOKEN: usize = 128 * 6 + 2;
/// The bytes of a `usage` object kept at most. A gateway's is a few hundred; a longer one is no usage.
const USAGE: usize = 16 * 1024;
/// How deep an event nests at most, as `serde_json` has it.
const DEPTH: u32 = 127;

/// One event. Only a member of the object itself names the model or gives the usage. A repeated member counts as its last
/// one, as a JSON parser reads it.
#[derive(Default)]
pub(super) struct Event {
    at: At,
    depth: u32,
    /// One bit for each open value, the innermost last: an object, or a list.
    objects: u128,
    /// The last string among the members of the object or of a choice, with its quotes, up to more than [`TOKEN`].
    token: Vec<u8>,
    member: Member,
    named: Named,
    /// `choices` is an empty list.
    bare: bool,
    /// The choice's member being read is `finish_reason`.
    reason: bool,
    /// The choice being read gave its reason.
    ends: bool,
    /// A choice gave its reason.
    finished: bool,
    /// The text of the `usage` member when it is an object or a list, up to more than [`USAGE`].
    usage: Vec<u8>,
}

/// The object's member being read.
#[derive(Clone, Copy, Default, PartialEq)]
enum Member {
    #[default]
    Other,
    Model,
    Usage,
    Choices,
}

/// What may come next.
#[derive(Clone, Copy, Default)]
enum At {
    #[default]
    Start,
    Key {
        first: bool,
    },
    Colon,
    Value {
        first: bool,
    },
    Text {
        key: bool,
        part: Part,
    },
    Number(Number),
    /// What is left of `true`, `false` or `null`.
    Word(&'static [u8]),
    /// A value has ended inside another.
    Next,
    End,
    Broken,
}

#[derive(Clone, Copy)]
enum Part {
    Plain,
    Escape,
    /// The hex digits left.
    Hex(u8),
    /// The bytes of a UTF-8 character left, and the range of the next.
    Utf8(u8, u8, u8),
}

#[derive(Clone, Copy)]
enum Number {
    Minus,
    Zero,
    Whole,
    Point,
    Fraction,
    E,
    Sign,
    Exponent,
}

impl Number {
    fn next(self, byte: u8) -> Option<Self> {
        Some(match (self, byte) {
            (Self::Minus, b'0') => Self::Zero,
            (Self::Minus | Self::Whole, b'0'..=b'9') => Self::Whole,
            (Self::Zero | Self::Whole, b'.') => Self::Point,
            (Self::Point | Self::Fraction, b'0'..=b'9') => Self::Fraction,
            (Self::Zero | Self::Whole | Self::Fraction, b'e' | b'E') => Self::E,
            (Self::E, b'+' | b'-') => Self::Sign,
            (Self::E | Self::Sign | Self::Exponent, b'0'..=b'9') => Self::Exponent,
            _ => return None,
        })
    }

    fn may_end(self) -> bool {
        matches!(
            self,
            Self::Zero | Self::Whole | Self::Fraction | Self::Exponent
        )
    }
}

impl Part {
    /// The part after `byte`, which is not the closing quote.
    fn next(self, byte: u8) -> Option<Self> {
        Some(match (self, byte) {
            (Self::Plain, b'\\') => Self::Escape,
            (Self::Plain, 0x20..=0x7f) => Self::Plain,
            (Self::Plain, 0xc2..=0xdf) => Self::Utf8(1, 0x80, 0xbf),
            (Self::Plain, 0xe0) => Self::Utf8(2, 0xa0, 0xbf),
            (Self::Plain, 0xed) => Self::Utf8(2, 0x80, 0x9f),
            (Self::Plain, 0xe1..=0xef) => Self::Utf8(2, 0x80, 0xbf),
            (Self::Plain, 0xf0) => Self::Utf8(3, 0x90, 0xbf),
            (Self::Plain, 0xf1..=0xf3) => Self::Utf8(3, 0x80, 0xbf),
            (Self::Plain, 0xf4) => Self::Utf8(3, 0x80, 0x8f),
            (Self::Utf8(left, low, high), _) if (low..=high).contains(&byte) => match left {
                1 => Self::Plain,
                _ => Self::Utf8(left - 1, 0x80, 0xbf),
            },
            (Self::Escape, b'u') => Self::Hex(4),
            (Self::Escape, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => Self::Plain,
            (Self::Hex(left), _) if byte.is_ascii_hexdigit() => match left {
                1 => Self::Plain,
                _ => Self::Hex(left - 1),
            },
            _ => return None,
        })
    }
}

impl Event {
    pub(super) fn read(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let nested = self.depth > 1;
            match self.next(byte) {
                Some(at) => self.at = at,
                None => {
                    self.at = At::Broken;
                    return;
                }
            }
            if self.member == Member::Usage
                && (nested || self.depth > 1)
                && self.usage.len() <= USAGE
            {
                self.usage.push(byte);
            }
        }
    }

    /// What may come after `byte`; none when `byte` may not come here.
    fn next(&mut self, byte: u8) -> Option<At> {
        let own = self.depth == 1;
        match self.at {
            At::Text { key, part } => {
                let held = own || self.in_choice();
                if held && self.token.len() <= TOKEN {
                    self.token.push(byte);
                }
                if matches!(part, Part::Plain) && byte == b'"' {
                    if held {
                        self.text(key);
                    }
                    return Some(if key { At::Colon } else { At::Next });
                }
                let part = part.next(byte)?;
                return Some(At::Text { key, part });
            }
            At::Word(left) => {
                let (next, left) = left.split_first()?;
                return (byte == *next).then_some(match left {
                    [] => At::Next,
                    _ => At::Word(left),
                });
            }
            At::Number(number) => {
                if let Some(number) = number.next(byte) {
                    return Some(At::Number(number));
                }
                if !number.may_end() {
                    return None;
                }
                self.at = At::Next;
            }
            _ => {}
        }
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            return Some(self.at);
        }
        let object = self.objects & 1 == 1;
        match (self.at, byte) {
            (At::Start, b'{') => self.open(true),
            (At::Key { .. }, b'"') => Some(self.string(true)),
            (At::Key { first: true }, b'}') => Some(self.close()),
            (At::Value { first: true }, b']') => {
                self.bare |= self.depth == 2 && self.member == Member::Choices;
                Some(self.close())
            }
            (At::Colon, b':') => Some(At::Value { first: false }),
            (At::Value { .. }, _) => {
                if own {
                    match self.member {
                        Member::Model => self.named = Named::NotYet,
                        Member::Usage => self.usage.clear(),
                        Member::Choices => (self.bare, self.finished) = (false, false),
                        Member::Other => {}
                    }
                } else if self.in_choice() && self.reason {
                    self.ends = false;
                }
                match byte {
                    b'"' => Some(self.string(false)),
                    b'{' => self.open(true),
                    b'[' => self.open(false),
                    b't' => Some(At::Word(b"rue")),
                    b'f' => Some(At::Word(b"alse")),
                    b'n' => Some(At::Word(b"ull")),
                    b'-' => Some(At::Number(Number::Minus)),
                    _ => Number::Minus.next(byte).map(At::Number),
                }
            }
            (At::Next, b',') if object => Some(At::Key { first: false }),
            (At::Next, b',') => Some(At::Value { first: false }),
            (At::Next, b'}') if object => Some(self.close()),
            (At::Next, b']') if !object => Some(self.close()),
            _ => None,
        }
    }

    fn open(&mut self, object: bool) -> Option<At> {
        if self.depth == DEPTH {
            return None;
        }
        self.depth += 1;
        self.objects = self.objects << 1 | u128::from(object);
        Some(if object {
            At::Key { first: true }
        } else {
            At::Value { first: true }
        })
    }

    fn close(&mut self) -> At {
        if self.in_choice() {
            self.finished |= std::mem::take(&mut self.ends);
        }
        self.depth -= 1;
        self.objects >>= 1;
        if self.depth == 0 { At::End } else { At::Next }
    }

    /// The innermost open value is one of the objects in the `choices` list.
    fn in_choice(&self) -> bool {
        self.depth == 3 && self.objects == 0b101 && self.member == Member::Choices
    }

    fn string(&mut self, key: bool) -> At {
        if self.depth == 1 || self.in_choice() {
            self.token.clear();
            self.token.push(b'"');
        }
        let part = Part::Plain;
        At::Text { key, part }
    }

    /// A string among the members of the object or of a choice has ended: a key, or a value.
    fn text(&mut self, key: bool) {
        let text = serde_json::from_slice::<String>(&self.token).ok();
        if self.in_choice() {
            if key {
                self.reason = text.as_deref() == Some("finish_reason");
            } else if self.reason {
                // Some gateways give an empty one with each part of an answer that goes on.
                self.ends = text.as_deref() != Some("");
            }
        } else if key {
            self.member = match text.as_deref() {
                Some("model") => Member::Model,
                Some("usage") => Member::Usage,
                Some("choices") => Member::Choices,
                _ => Member::Other,
            };
        } else if self.member == Member::Model {
            self.named = match text {
                Some(text) if text.is_empty() => Named::NotYet,
                Some(text) if super::usage::model_id(&text) => Named::Model(text),
                _ => Named::Other,
            };
        }
    }

    /// The JSON text of the usage the event gave, cut off when it is longer than one is: nothing when the event broke off,
    /// is no JSON object or gave none, as each event before the last does with `null`.
    pub(super) fn usage(&self) -> Option<&[u8]> {
        (matches!(self.at, At::End) && !self.usage.is_empty()).then_some(&self.usage)
    }

    /// Whether the event has an empty list of choices, as the one with the total that `include_usage` asks for does.
    pub(super) fn bare(&self) -> bool {
        matches!(self.at, At::End) && self.bare
    }

    /// Whether a choice of the event gave the reason it finished.
    pub(super) fn finished(&self) -> bool {
        matches!(self.at, At::End) && self.finished
    }

    /// What the event named: nothing when it broke off or is no JSON object.
    pub(super) fn named(self) -> Named {
        match self.at {
            At::End => self.named,
            _ => Named::NotYet,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{Event, Named};

    /// The model an event named, its usage, whether its choices are an empty list and whether one of them finished.
    type Said = (Named, Option<Value>, bool, bool);

    /// The same answer from the event parsed whole.
    fn parsed(event: &[u8]) -> Said {
        let Ok(Value::Object(event)) = serde_json::from_slice(event) else {
            return (Named::NotYet, None, false, false);
        };
        let named = match event.get("model").and_then(Value::as_str) {
            None | Some("") => Named::NotYet,
            Some(id) if super::super::usage::model_id(id) => Named::Model(id.to_owned()),
            Some(_) => Named::Other,
        };
        let usage = event.get("usage");
        let choices = event.get("choices").and_then(Value::as_array);
        let finished = |choice: &Value| {
            choice["finish_reason"]
                .as_str()
                .is_some_and(|r| !r.is_empty())
        };
        (
            named,
            usage.filter(|u| u.is_object() || u.is_array()).cloned(),
            choices.is_some_and(Vec::is_empty),
            choices.is_some_and(|choices| choices.iter().any(finished)),
        )
    }

    fn read(parts: &[&[u8]]) -> Said {
        let mut event = Event::default();
        parts.iter().for_each(|part| event.read(part));
        let usage = event
            .usage()
            .map(|usage| serde_json::from_slice(usage).unwrap());
        let (bare, finished) = (event.bare(), event.finished());
        (event.named(), usage, bare, finished)
    }

    #[test]
    fn an_event_read_as_it_passes_names_what_the_whole_event_names_however_it_is_cut() {
        let longest = "m".repeat(128);
        let events = [
            r#"{"model":"gw-1","choices":[]}"#.to_owned(),
            r#" { "choices" : [ { "delta" : { "content" : "a\"}]\\" } } ] , "model" : "gw-1" } "#
                .into(),
            r#"{"mod\u0065l":"gw\u002d1"}"#.into(),
            r#"{"model":"gw-1","model":"gw-2"}"#.into(),
            r#"{"model":"gw-1","model":null}"#.into(),
            r#"{"model":"gw-1","model":["gw-2"]}"#.into(),
            r#"{"model":{"model":"gw-1"},"x":"model"}"#.into(),
            r#"{"x":"model","y":"gw-1","choices":[{"model":"gw-1"},"model","gw-1"]}"#.into(),
            r#"{"model":""}"#.into(),
            r#"{"model":7}"#.into(),
            r#"{"model":"Some Model (free)"}"#.into(),
            format!(r#"{{"model":"{longest}"}}"#),
            format!(r#"{{"model":"{longest}m"}}"#),
            format!(r#"{{"model":"{}"}}"#, "\\u006d".repeat(128)),
            format!(r#"{{"model":"{}"}}"#, "m".repeat(9000)),
            r#"{"choices":[{"finish_reason":"stop","finish_reason":null}],"usage":{"total_tokens":7}}"#.into(),
            r#"{"choices":[{"finish_reason":null,"finish_reason":"stop"}]}"#.into(),
            r#"{"choices":[{"finish_reason":"stop"},{"finish_reason":null}]}"#.into(),
            r#"{"choices":[{"finish_reason":"stop","finish_reason":{"finish_reason":"stop"}},{"finish_reason":""}]}"#.into(),
            r#"{"choices":[{"f\u0069nish_reason":"stop","delta":{"finish_reason":null}}],"us\u0061ge":{"a":[{}]}}"#.into(),
            r#"{"choices":[{"finish_reason":"stop"}],"choices":[]}"#.into(),
            r#"{"choices":[],"choices":[{"delta":{}}]}"#.into(),
            r#"{"choices":{"finish_reason":"stop"},"finish_reason":"stop"}"#.into(),
            r#"{"choices":[[{"finish_reason":"stop"}],"finish_reason","stop"]}"#.into(),
            r#"{"usage":{"total_tokens":7},"usage":null}"#.into(),
            r#"{"usage":[1],"usage":{"usage":{"total_tokens":8}},"x":{"usage":{"total_tokens":9}}}"#.into(),
            r#"[{"model":"gw-1"}]"#.into(),
            r#""model""#.into(),
            "[DONE]".into(),
            String::new(),
        ];
        for event in &events {
            let bytes = event.as_bytes();
            for at in 0..=bytes.len() {
                let (head, tail) = bytes.split_at(at);
                assert_eq!(read(&[head, tail]), parsed(bytes), "{event} cut at {at}");
            }
        }
    }

    /// Every event one byte away from a good one: a byte left out, put in or changed.
    #[test]
    fn an_event_that_is_no_json_names_nothing() {
        let good = "{\"model\":\"gw-1\",\"a\":[1,-0.5e+3,10E2,true,false,null,{},[],\"\\n\\u00e9 \u{e9}\u{20ac}\u{1f34b}\"],\"b\":{\"c\":0},\"usage\":{\"n\":7},\"choices\":[{\"finish_reason\":\"stop\"}]}";
        let good = good.as_bytes();
        let usage = serde_json::json!({"n": 7});
        assert_eq!(
            read(&[good]),
            (Named::Model("gw-1".into()), Some(usage), false, true)
        );
        let puts = b" \"\\/{}[]:,.+-0129eEutfnalsr\x00\x1f\x7f\x80\xa0\xbf\xc1\xc3\xe0\xed\xf0\xf4\xf5\xff";
        let check = |event: Vec<u8>| {
            let shown = String::from_utf8_lossy(&event).into_owned();
            assert_eq!(read(&[&event]), parsed(&event), "{shown}");
        };
        for at in 0..good.len() {
            let (head, tail) = good.split_at(at);
            check([head, &tail[1..]].concat());
            check(head.to_vec());
            for put in puts {
                check([head, &[*put], tail].concat());
                check([head, &[*put], &tail[1..]].concat());
            }
        }
        for left_open in [&good[..good.len() - 1], b"{\"model\":\"gw-1\" oops}"] {
            assert_eq!(read(&[left_open]), (Named::NotYet, None, false, false));
        }
        let deep = |depth: usize| {
            let (open, close) = ("[".repeat(depth), "]".repeat(depth));
            format!("{{\"model\":\"gw-1\",\"a\":{open}{close}}}").into_bytes()
        };
        for depth in [1, 100, 126, 127, 128, 5000] {
            check(deep(depth));
        }
    }
}
