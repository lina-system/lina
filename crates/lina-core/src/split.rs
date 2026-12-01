//! Splits a streamed reply into messages at marker lines.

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
            self.read(ch);
        }
        self.flush();
        std::mem::take(&mut self.pieces)
    }

    pub fn finish(mut self) -> Vec<Piece> {
        if let Line::Held(line) = std::mem::replace(&mut self.line, Line::Passed)
            && line.trim() != MARKER
        {
            self.pass(&line);
        }
        self.flush();
        self.pieces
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
