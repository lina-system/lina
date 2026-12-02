//! Splits a streamed reply into messages at marker lines, and holds back a reply that may be only a bare marker such as
//! `[read_file]`, which a model sometimes says before its tool calls.

pub const MARKER: &str = "[next]";

pub enum Piece {
    /// A message begins; its first text follows.
    Start,
    Text(String),
}

/// The line being read.
enum Line {
    /// Nothing of it has gone on, because it could still be the marker line.
    Held(String),
    /// It is not the marker line; its text goes on as it comes.
    Passed,
}

pub struct Splitter {
    /// The reply so far while all of it could still be a bare marker line; nothing of it has gone on.
    bare: Option<String>,
    line: Line,
    /// A message has started and not yet ended at a marker line.
    open: bool,
    /// Whitespace at the end of the open message, passed on only if more of its text follows.
    gap: String,
    /// Text passed on since the last piece.
    text: String,
    pieces: Vec<Piece>,
}

impl Default for Splitter {
    fn default() -> Self {
        Self {
            bare: Some(String::new()),
            line: Line::Held(String::new()),
            open: false,
            gap: String::new(),
            text: String::new(),
            pieces: Vec::new(),
        }
    }
}

impl Splitter {
    pub fn push(&mut self, delta: &str) -> Vec<Piece> {
        for ch in delta.chars() {
            match &mut self.bare {
                Some(held) => {
                    held.push(ch);
                    if !could_be_bare(held) {
                        self.release();
                    }
                }
                None => self.read(ch),
            }
        }
        self.flush();
        std::mem::take(&mut self.pieces)
    }

    /// Ends the reply. A reply that ended with tool calls and said only a bare marker says nothing.
    pub fn finish(mut self, calls: bool) -> Vec<Piece> {
        if calls && self.bare.as_deref().is_some_and(is_bare) {
            return Vec::new();
        }
        self.release();
        if let Line::Held(line) = std::mem::replace(&mut self.line, Line::Passed)
            && line.trim() != MARKER
        {
            self.pass(&line);
        }
        self.flush();
        self.pieces
    }

    /// Passes the held reply on unchanged; from here on text goes on as it comes.
    fn release(&mut self) {
        for ch in self.bare.take().unwrap_or_default().chars() {
            self.read(ch);
        }
    }

    fn read(&mut self, ch: char) {
        let Line::Held(line) = &mut self.line else {
            self.pass(ch.encode_utf8(&mut [0; 4]));
            if ch == '\n' {
                self.line = Line::Held(String::new());
            }
            return;
        };
        if ch == '\n' {
            let line = std::mem::take(line);
            if line.trim() == MARKER {
                self.open = false;
                self.gap.clear();
            } else {
                self.pass(&line);
                self.pass("\n");
            }
        } else {
            line.push(ch);
            if !could_be_marker(line) {
                let line = std::mem::take(line);
                self.line = Line::Passed;
                self.pass(&line);
            }
        }
    }

    /// Passes text on, so that no message starts or ends with whitespace.
    fn pass(&mut self, text: &str) {
        for ch in text.chars() {
            if ch.is_whitespace() {
                if self.open {
                    self.gap.push(ch);
                }
                continue;
            }
            if !self.open {
                self.open = true;
                self.flush();
                self.pieces.push(Piece::Start);
            }
            self.text.push_str(&self.gap);
            self.gap.clear();
            self.text.push(ch);
        }
    }

    fn flush(&mut self) {
        if !self.text.is_empty() {
            self.pieces
                .push(Piece::Text(std::mem::take(&mut self.text)));
        }
    }
}

fn could_be_marker(line: &str) -> bool {
    let line = line.trim_start();
    MARKER.starts_with(line)
        || line
            .strip_prefix(MARKER)
            .is_some_and(|rest| rest.trim().is_empty())
}

/// Whether the text could still grow into a bare marker line: `[`, a name, `]`, with whitespace around it.
fn could_be_bare(text: &str) -> bool {
    let text = text.trim_start();
    let Some(rest) = text.strip_prefix('[') else {
        return text.is_empty();
    };
    let mut chars = rest.chars();
    match chars.next() {
        None => return true,
        Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {}
        Some(_) => return false,
    }
    let rest = chars.as_str();
    let end = rest
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-')))
        .unwrap_or(rest.len());
    rest[end..]
        .strip_prefix(']')
        .map_or(end == rest.len(), |after| after.trim().is_empty())
}

fn is_bare(text: &str) -> bool {
    could_be_bare(text) && text.trim_end().ends_with(']')
}
