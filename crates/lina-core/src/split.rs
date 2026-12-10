//! Splits a streamed reply into messages at `[next]` outside code and, in a turn the person opened, at a blank line
//! between two blocks. Holds back a reply that may be only a bare marker such as `[read]` before tool calls.

pub const MARKER: &str = "[next]";

pub enum Piece {
    Start,
    Text(String),
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Block {
    #[default]
    Text,
    Heading,
    List,
    Table,
}

#[derive(Default)]
pub struct Splitter {
    /// Reply so far while it could still be a bare marker line; nothing has been emitted.
    bare: Option<String>,
    /// Whether a blank line between blocks ends the message.
    blank: bool,
    line: String,
    fence: Option<(char, usize)>,
    /// Backtick count of the open inline code span, or 0 outside one.
    span: usize,
    ticks: usize,
    /// Prefix of [`MARKER`] read outside code while it could still complete the marker.
    mark: String,
    block: Block,
    /// Text after a blank line below a list or table, held until it shows whether it continues that block.
    after: Option<String>,
    open: bool,
    /// Trailing whitespace held so no message ends with whitespace.
    gap: String,
    text: String,
    pieces: Vec<Piece>,
}

impl Splitter {
    pub fn new(blank: bool) -> Self {
        Self {
            bare: Some(String::new()),
            blank,
            ..Default::default()
        }
    }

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
        if calls
            && self
                .bare
                .as_deref()
                .is_some_and(|t| could_be_bare(t) && t.trim_end().ends_with(']'))
        {
            return Vec::new();
        }
        self.release();
        // Nothing more comes, so held text that has not yet shown it carries the block on does not.
        if let Some(after) = self.after.take() {
            if carries_on(self.block, &after) != Some(true) {
                self.end();
            }
            for ch in after.chars() {
                self.read_line(ch);
            }
        }
        let mark = std::mem::take(&mut self.mark);
        self.pass(&mark);
        self.flush();
        self.pieces
    }

    fn release(&mut self) {
        for ch in self.bare.take().unwrap_or_default().chars() {
            self.read(ch);
        }
    }

    fn read(&mut self, ch: char) {
        let Some(after) = &mut self.after else {
            return self.read_line(ch);
        };
        after.push(ch);
        let Some(carries) = carries_on(self.block, after) else {
            return;
        };
        let after = self.after.take().unwrap_or_default();
        if !carries {
            self.end();
        }
        for ch in after.chars() {
            self.read(ch);
        }
    }

    fn read_line(&mut self, ch: char) {
        if ch == '\n' {
            self.settle_ticks();
            self.span = 0;
            let mark = std::mem::take(&mut self.mark);
            self.pass(&mark);
            self.pass("\n");
            let line = std::mem::take(&mut self.line);
            self.end_line(&line);
            return;
        }
        self.line.push(ch);
        if self.fence.is_some() {
            return self.pass(ch.encode_utf8(&mut [0; 4]));
        }
        if ch == '`' {
            let mark = std::mem::take(&mut self.mark);
            self.pass(&mark);
            self.ticks += 1;
            return self.pass("`");
        }
        self.settle_ticks();
        if self.span == 0 {
            let mut mark = std::mem::take(&mut self.mark);
            mark.push(ch);
            if mark == MARKER {
                self.line.clear();
                return self.end();
            }
            if MARKER.starts_with(&mark) {
                self.mark = mark;
                return;
            }
            mark.pop();
            self.pass(&mark);
            if MARKER.starts_with(ch) {
                self.mark.push(ch);
                return;
            }
        }
        self.pass(ch.encode_utf8(&mut [0; 4]));
    }

    fn settle_ticks(&mut self) {
        if self.ticks == 0 {
            return;
        }
        if self.span == 0 {
            self.span = self.ticks;
        } else if self.span == self.ticks {
            self.span = 0;
        }
        self.ticks = 0;
    }

    fn end_line(&mut self, line: &str) {
        let text = line.trim();
        if let Some((fence, length)) = self.fence {
            if text.len() >= length && text.chars().all(|ch| ch == fence) {
                self.fence = None;
            }
            return;
        }
        if let Some(fence) = text.chars().next().filter(|ch| matches!(ch, '`' | '~')) {
            let length = text.chars().take_while(|&ch| ch == fence).count();
            if length >= 3 && !(fence == '`' && text[length..].contains('`')) {
                self.fence = Some((fence, length));
                if !line.starts_with([' ', '\t']) {
                    self.block = Block::Text;
                }
                return;
            }
        }
        if text.is_empty() {
            if self.blank && self.open {
                match self.block {
                    Block::Text => self.end(),
                    Block::Heading => {}
                    Block::List | Block::Table => self.after = Some(String::new()),
                }
            }
            return;
        }
        // An indented line under a list is part of its item, whatever block it holds.
        if self.block == Block::List && line.starts_with([' ', '\t']) {
            return;
        }
        let heading = text
            .trim_start_matches('#')
            .chars()
            .next()
            .is_none_or(char::is_whitespace);
        self.block = if heading {
            Block::Heading
        } else if text.starts_with('|') {
            Block::Table
        } else if list_item(text) == Some(true) || self.block == Block::List {
            Block::List
        } else {
            Block::Text
        };
    }

    fn end(&mut self) {
        self.open = false;
        self.gap.clear();
        self.block = Block::Text;
    }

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

fn carries_on(block: Block, after: &str) -> Option<bool> {
    let start = after.len() - after.trim_start().len();
    let text = &after[start..];
    if text.is_empty() {
        return None;
    }
    if block == Block::Table {
        return Some(text.starts_with('|'));
    }
    if start > after[..start].rfind('\n').map_or(0, |n| n + 1) {
        return Some(true);
    }
    list_item(text)
}

fn list_item(text: &str) -> Option<bool> {
    let rest = if let Some(r) = text.strip_prefix(['-', '*', '+']) {
        r
    } else {
        let r = text.trim_start_matches(|c: char| c.is_ascii_digit());
        if r.len() == text.len() {
            return Some(false);
        }
        if r.is_empty() {
            return None;
        }
        let Some(r) = r.strip_prefix(['.', ')']) else {
            return Some(false);
        };
        r
    };
    rest.chars().next().map(|ch| ch == ' ' || ch == '\t')
}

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
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
        .unwrap_or(rest.len());
    rest[end..]
        .strip_prefix(']')
        .map_or(end == rest.len(), |after| after.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(blank: bool, deltas: &[&str]) -> Vec<String> {
        let mut s = Splitter::new(blank);
        let mut pieces: Vec<Piece> = deltas.iter().flat_map(|d| s.push(d)).collect();
        pieces.extend(s.finish(false));
        let mut out: Vec<String> = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Start => out.push(String::new()),
                Piece::Text(t) => out.last_mut().expect("text follows a start").push_str(&t),
            }
        }
        out
    }

    fn split(blank: bool, reply: &str) -> Vec<String> {
        let whole = messages(blank, &[reply]);
        for (cut, _) in reply.char_indices().skip(1) {
            let two = messages(blank, &[&reply[..cut], &reply[cut..]]);
            assert_eq!(two, whole, "cut at {cut} of {reply:?}");
        }
        whole
    }

    #[test]
    fn split_cases_across_all_two_delta_cuts() {
        let list = "- milk\n\n- eggs,\n  two dozen\n\n  and fresh\n\n1. bread";
        let code_list = "1. a\n\n   ```\n   x\n   ```\n\n2. b";
        let heading = "- first\n\n  ## Details\n\n  More detail.\n\n- second";
        let ltable = "- first\n\n  | a | b |\n  |---|---|\n  | 1 | 2 |\n\n- second";
        let code = "```python\nx = 1\n\n\ny = 2\n```";
        let table = "## Totals\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n| 3 | 4 |";
        let s_list = format!("You need:\n\n{list}\n\nThat is all.");
        let s_code_list = format!("{code_list}\n\nThen:\n\n- c");
        let s_heading = format!("{heading}\n\nAfter.");
        let s_ltable = format!("{ltable}\n\nAfter.");
        let s_code = format!("{code}\n\nDone.");
        let s_table = format!("{table}\n\nOK.");
        let cases: &[(bool, &str, &[&str])] = &[
            (
                true,
                "One.\n\nTwo is longer.\n\n\nThree.\n",
                &["One.", "Two is longer.", "Three."],
            ),
            (true, &s_list, &["You need:", list, "That is all."]),
            (true, &s_code_list, &[code_list, "Then:", "- c"]),
            (true, "- apples\n\n2026", &["- apples", "2026"]),
            (true, "- apples\n\n2026\n", &["- apples", "2026"]),
            (true, &s_heading, &[heading, "After."]),
            (true, &s_ltable, &[ltable, "After."]),
            (true, &s_code, &[code, "Done."]),
            (true, &s_table, &[table, "OK."]),
            (false, "One.\n\nTwo.", &["One.\n\nTwo."]),
            (false, "One.\n[next]\nTwo.", &["One.", "Two."]),
            (
                true,
                "\n[next]\nOne.\n  [next]  \n[next]\nTwo.\n[next]",
                &["One.", "Two."],
            ),
            (false, "Hi! [next]\nThere.", &["Hi!", "There."]),
            (false, "Hi!\n[next] There.", &["Hi!", "There."]),
            (false, "Hi![next]There. [nex[next]", &["Hi!", "There. [nex"]),
            (
                true,
                "Write `[next]` or ``a ` [next]``.",
                &["Write `[next]` or ``a ` [next]``."],
            ),
            (false, "```\n[next]\n```", &["```\n[next]\n```"]),
            (
                false,
                "a[next]```\nb\n\n[next]\n```",
                &["a", "```\nb\n\n[next]\n```"],
            ),
            (true, "```a``` b\n\nc [next] d", &["```a``` b", "c", "d"]),
        ];
        for &(blank, reply, expected) in cases {
            assert_eq!(split(blank, reply), expected, "blank={blank} {reply:?}");
        }
    }

    #[test]
    fn split_markers_and_blank_lines_across_deltas() {
        let cases: &[(bool, &[&str], &[&str])] = &[
            (true, &["One.\n", "\nTwo."], &["One.", "Two."]),
            (
                true,
                &["- a\n\n", "- b\n\n", "After."],
                &["- a\n\n- b", "After."],
            ),
            (false, &["One. [ne", "xt] Two."], &["One.", "Two."]),
        ];
        for &(blank, deltas, expected) in cases {
            assert_eq!(messages(blank, deltas), expected);
        }
    }

    #[test]
    fn a_reply_pushed_whole_has_the_bubbles_it_has_pushed_a_character_at_a_time() {
        // A stored answer is split whole; its stream was split as the pieces came. The bubbles must be the same.
        for reply in [
            "One.\n\nTwo is longer.\n\n\nThree.",
            "Run this:\n\n```sh\nmake\n\nmake test\n```\n\nThen tell me.",
            "You need:\n\n- milk\n\n- eggs,\n  two dozen\n\n1. bread\n\nThat is all.",
        ] {
            let chars: Vec<String> = reply.chars().map(String::from).collect();
            let chars: Vec<&str> = chars.iter().map(String::as_str).collect();
            let whole = messages(true, &[reply]);
            assert!(whole.len() > 1, "{reply:?} splits");
            assert_eq!(messages(true, &chars), whole, "{reply:?}");
        }
    }
}
