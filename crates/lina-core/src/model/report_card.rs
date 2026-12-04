//! The body is a JSON string, so a quote inside it is escaped. A search of the raw text for `"title"` would treat
//! that escaped quote as a key. This scan only reads keys of the top-level object.

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Start,
    Between,
    Colon,
    Value,
    String(Field),
    Nested {
        depth: u32,
        in_string: bool,
    },
    Literal,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Key,
    Title,
    Line,
    Discard,
}

enum Control {
    More,
    Stop,
}

enum Read {
    Closed,
    Pending,
}

#[derive(Default)]
pub(super) struct Scan {
    at: usize,
    phase: Phase,
    key: String,
    title: String,
    line: String,
    /// A high surrogate waiting for its low pair, which may arrive in a later fragment.
    high: Option<u16>,
}

impl Scan {
    /// `arguments` is the whole argument text so far and only grows by appending.
    pub(super) fn push(&mut self, arguments: &str) -> bool {
        let (title, line) = (self.title.len(), self.line.len());
        while let Control::More = self.step(arguments) {}
        self.title.len() > title || self.line.len() > line
    }

    pub(super) fn title(&self) -> &str {
        &self.title
    }

    pub(super) fn line(&self) -> &str {
        &self.line
    }

    fn step(&mut self, arguments: &str) -> Control {
        match self.phase {
            Phase::Start => self.start(arguments),
            Phase::Between => self.between(arguments),
            Phase::Colon => self.colon(arguments),
            Phase::Value => self.value(arguments),
            Phase::String(field) => match self.read_string(arguments, field) {
                Read::Closed => {
                    self.phase = if field == Field::Key {
                        Phase::Colon
                    } else {
                        Phase::Between
                    };
                    Control::More
                }
                Read::Pending => Control::Stop,
            },
            Phase::Nested { .. } => self.nested(arguments),
            Phase::Literal => {
                if self.literal(arguments) {
                    self.phase = Phase::Between;
                    Control::More
                } else {
                    Control::Stop
                }
            }
            Phase::Done => Control::Stop,
        }
    }

    fn start(&mut self, arguments: &str) -> Control {
        let bytes = arguments.as_bytes();
        while self.at < bytes.len() {
            match bytes[self.at] {
                b' ' | b'\n' | b'\r' | b'\t' => self.at += 1,
                b'{' => {
                    self.at += 1;
                    self.phase = Phase::Between;
                    return Control::More;
                }
                _ => self.bump(arguments),
            }
        }
        Control::Stop
    }

    fn between(&mut self, arguments: &str) -> Control {
        let bytes = arguments.as_bytes();
        while self.at < bytes.len() {
            match bytes[self.at] {
                b' ' | b'\n' | b'\r' | b'\t' | b',' => self.at += 1,
                b'"' => {
                    self.at += 1;
                    self.key.clear();
                    self.phase = Phase::String(Field::Key);
                    return Control::More;
                }
                b'}' => {
                    self.at += 1;
                    self.phase = Phase::Done;
                    return Control::Stop;
                }
                _ => self.bump(arguments),
            }
        }
        Control::Stop
    }

    fn colon(&mut self, arguments: &str) -> Control {
        let bytes = arguments.as_bytes();
        while self.at < bytes.len() {
            match bytes[self.at] {
                b' ' | b'\n' | b'\r' | b'\t' => self.at += 1,
                b':' => {
                    self.at += 1;
                    self.phase = Phase::Value;
                    return Control::More;
                }
                _ => self.bump(arguments),
            }
        }
        Control::Stop
    }

    fn value(&mut self, arguments: &str) -> Control {
        let bytes = arguments.as_bytes();
        while self.at < bytes.len() {
            match bytes[self.at] {
                b' ' | b'\n' | b'\r' | b'\t' => self.at += 1,
                b'"' => {
                    self.at += 1;
                    self.phase = Phase::String(self.field());
                    return Control::More;
                }
                b'{' | b'[' => {
                    self.at += 1;
                    self.phase = Phase::Nested {
                        depth: 1,
                        in_string: false,
                    };
                    return Control::More;
                }
                _ => {
                    self.phase = Phase::Literal;
                    return Control::More;
                }
            }
        }
        Control::Stop
    }

    fn field(&self) -> Field {
        match self.key.as_str() {
            "title" => Field::Title,
            "line" => Field::Line,
            _ => Field::Discard,
        }
    }

    fn read_string(&mut self, arguments: &str, field: Field) -> Read {
        let bytes = arguments.as_bytes();
        while self.at < bytes.len() {
            match bytes[self.at] {
                b'"' => {
                    self.at += 1;
                    self.lone(field);
                    return Read::Closed;
                }
                b'\\' => match escaped(arguments, self.at + 1) {
                    Some((unit, next)) => {
                        self.at = next;
                        self.take(field, unit);
                    }
                    None => return Read::Pending,
                },
                _ => {
                    self.lone(field);
                    let ch = arguments[self.at..].chars().next().expect("at a character");
                    self.at += ch.len_utf8();
                    self.capture(field, ch);
                }
            }
        }
        Read::Pending
    }

    fn capture(&mut self, field: Field, ch: char) {
        match field {
            Field::Key => self.key.push(ch),
            Field::Title => self.title.push(ch),
            Field::Line => self.line.push(ch),
            Field::Discard => {}
        }
    }

    fn take(&mut self, field: Field, unit: Unit) {
        match unit {
            Unit::High(next) => {
                if self.high.replace(next).is_some() {
                    self.capture(field, '\u{FFFD}');
                }
            }
            Unit::Low(low) => {
                let ch = self.high.take().map_or('\u{FFFD}', |high| pair(high, low));
                self.capture(field, ch);
            }
            Unit::Char(ch) => {
                self.lone(field);
                self.capture(field, ch);
            }
        }
    }

    fn lone(&mut self, field: Field) {
        if self.high.take().is_some() {
            self.capture(field, '\u{FFFD}');
        }
    }

    fn nested(&mut self, arguments: &str) -> Control {
        let Phase::Nested { depth, in_string } = self.phase else {
            return Control::Stop;
        };
        let bytes = arguments.as_bytes();
        if self.at >= bytes.len() {
            return Control::Stop;
        }
        if in_string {
            return self.nested_string(arguments, depth);
        }
        match bytes[self.at] {
            b'"' => {
                self.at += 1;
                self.phase = Phase::Nested {
                    depth,
                    in_string: true,
                };
            }
            b'{' | b'[' => {
                self.at += 1;
                self.phase = Phase::Nested {
                    depth: depth + 1,
                    in_string: false,
                };
            }
            b'}' | b']' => {
                self.at += 1;
                if depth == 1 {
                    self.phase = Phase::Between;
                    return Control::More;
                }
                self.phase = Phase::Nested {
                    depth: depth - 1,
                    in_string: false,
                };
            }
            _ => self.bump(arguments),
        }
        Control::More
    }

    /// An escape that is not all here yet waits, so a quote that follows a backslash is not the end of the string.
    fn nested_string(&mut self, arguments: &str, depth: u32) -> Control {
        let bytes = arguments.as_bytes();
        match bytes[self.at] {
            b'"' => {
                self.at += 1;
                self.phase = Phase::Nested {
                    depth,
                    in_string: false,
                };
                Control::More
            }
            b'\\' => match escaped(arguments, self.at + 1) {
                Some((_, next)) => {
                    self.at = next;
                    Control::More
                }
                None => Control::Stop,
            },
            _ => {
                self.bump(arguments);
                Control::More
            }
        }
    }

    fn literal(&mut self, arguments: &str) -> bool {
        let bytes = arguments.as_bytes();
        while self.at < bytes.len() {
            match bytes[self.at] {
                b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t' => return true,
                _ => self.bump(arguments),
            }
        }
        false
    }

    fn bump(&mut self, arguments: &str) {
        let ch = arguments[self.at..].chars().next().expect("at a character");
        self.at += ch.len_utf8();
    }
}

enum Unit {
    Char(char),
    High(u16),
    Low(u16),
}

/// The unit an escape encodes, and the index just after it. None when the escape is not all here yet.
fn escaped(arguments: &str, at: usize) -> Option<(Unit, usize)> {
    let bytes = arguments.as_bytes();
    let next = *bytes.get(at)?;
    if next == b'u' {
        let digits = arguments.get(at + 1..at + 5)?;
        let unit = match u32::from_str_radix(digits, 16) {
            Ok(n) if (0xD800..=0xDBFF).contains(&n) => Unit::High(n as u16),
            Ok(n) if (0xDC00..=0xDFFF).contains(&n) => Unit::Low(n as u16),
            Ok(n) => Unit::Char(char::from_u32(n).unwrap_or('\u{FFFD}')),
            Err(_) => Unit::Char('\u{FFFD}'),
        };
        return Some((unit, at + 5));
    }
    let ch = match next {
        b'"' => '"',
        b'\\' => '\\',
        b'/' => '/',
        b'b' => '\u{0008}',
        b'f' => '\u{000c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        _ => {
            let ch = arguments[at..].chars().next()?;
            return Some((Unit::Char('\u{FFFD}'), at + ch.len_utf8()));
        }
    };
    Some((Unit::Char(ch), at + 1))
}

fn pair(high: u16, low: u16) -> char {
    let n = 0x10000 + (((high as u32) - 0xD800) << 10) + ((low as u32) - 0xDC00);
    char::from_u32(n).unwrap_or('\u{FFFD}')
}

#[cfg(test)]
mod tests {
    use super::Scan;

    #[test]
    fn a_surrogate_pair_in_a_title_is_one_character() {
        let mut scan = Scan::default();
        let prefix = "{\"title\":\"\\uD83D";
        scan.push(prefix);
        assert_eq!(scan.title(), "");
        scan.push("{\"title\":\"\\uD83D\\uDE80\"}");
        assert_eq!(scan.title(), "🚀");

        let mut lone = Scan::default();
        lone.push("{\"title\":\"\\uDE80\"}");
        assert_eq!(lone.title(), "\u{FFFD}");
    }
}
