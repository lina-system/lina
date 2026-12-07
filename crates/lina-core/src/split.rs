//! Splits a streamed reply into messages at a `[next]` outside code and, in a turn the person opened, at a blank line
//! between two blocks. Holds back a reply that may be only a bare marker such as `[read_file]`, which a model sometimes
//! says before its tool calls.

pub const MARKER: &str = "[next]";

pub enum Piece {
    /// A message begins; its first text follows.
    Start,
    Text(String),
}

/// The last line outside a code block that held text, which decides whether a blank line after it ends the message.
#[derive(Clone, Copy, PartialEq)]
enum Block {
    Text,
    Heading,
    List,
    Table,
}

pub struct Splitter {
    /// The reply so far while all of it could still be a bare marker line; nothing of it has gone on.
    bare: Option<String>,
    /// A blank line between two blocks ends the message.
    blank: bool,
    /// The line being read, as read so far.
    line: String,
    /// The open code block's fence character and length.
    fence: Option<(char, usize)>,
    /// The length of the backtick run that opened the code span the line is in; 0 outside one.
    span: usize,
    /// A run of backticks just read, not yet known to open or close a span.
    ticks: usize,
    /// A start of the marker read outside code, held while it could still become the marker.
    mark: String,
    block: Block,
    /// The text after a blank line below a list or a table, held until it shows whether it carries that block on.
    after: Option<String>,
    /// A message has started and not yet ended.
    open: bool,
    /// Whitespace at the end of the open message, passed on only if more of its text follows.
    gap: String,
    /// Text passed on since the last piece.
    text: String,
    pieces: Vec<Piece>,
}

impl Splitter {
    pub fn new(blank: bool) -> Self {
        Self {
            bare: Some(String::new()),
            blank,
            line: String::new(),
            fence: None,
            span: 0,
            ticks: 0,
            mark: String::new(),
            block: Block::Text,
            after: None,
            open: false,
            gap: String::new(),
            text: String::new(),
            pieces: Vec::new(),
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
        if calls && self.bare.as_deref().is_some_and(is_bare) {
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

    /// Passes the held reply on unchanged; from here on text goes on as it comes.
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

    /// A run of backticks opens a code span, or closes the open one when it is as long.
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
        self.block = if text
            .trim_start_matches('#')
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
        {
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

/// Whether the text after a blank line carries on the list or table above it: a table row, or a list item or an
/// indented line. None until its first text shows it.
fn carries_on(block: Block, after: &str) -> Option<bool> {
    let start = after.len() - after.trim_start().len();
    let text = &after[start..];
    if text.is_empty() {
        return None;
    }
    if block == Block::Table {
        return Some(text.starts_with('|'));
    }
    let indented = start > after[..start].rfind('\n').map_or(0, |newline| newline + 1);
    if indented {
        return Some(true);
    }
    list_item(text)
}

/// Whether a line's text starts a list item: `-`, `*`, `+` or a number with `.` or `)`, then a space. None while too
/// little of it has come to say.
fn list_item(text: &str) -> Option<bool> {
    let rest = match text.strip_prefix(['-', '*', '+']) {
        Some(rest) => rest,
        None => {
            let rest = text.trim_start_matches(|ch: char| ch.is_ascii_digit());
            if rest.len() == text.len() {
                return Some(false);
            }
            if rest.is_empty() {
                return None;
            }
            match rest.strip_prefix(['.', ')']) {
                Some(rest) => rest,
                None => return Some(false),
            }
        }
    };
    rest.chars().next().map(|ch| ch == ' ' || ch == '\t')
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The messages a reply streamed in these deltas becomes.
    fn messages(blank: bool, deltas: &[&str]) -> Vec<String> {
        let mut splitter = Splitter::new(blank);
        let mut pieces: Vec<Piece> = deltas
            .iter()
            .flat_map(|delta| splitter.push(delta))
            .collect();
        pieces.extend(splitter.finish(false));
        let mut messages: Vec<String> = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Start => messages.push(String::new()),
                Piece::Text(text) => messages
                    .last_mut()
                    .expect("text follows a start")
                    .push_str(&text),
            }
        }
        messages
    }

    /// The messages of the reply streamed whole, which every cut of it into two deltas also gives.
    fn split(blank: bool, reply: &str) -> Vec<String> {
        let whole = messages(blank, &[reply]);
        for (cut, _) in reply.char_indices().skip(1) {
            assert_eq!(
                messages(blank, &[&reply[..cut], &reply[cut..]]),
                whole,
                "cut at {cut} of {reply:?}"
            );
        }
        whole
    }

    #[test]
    fn three_paragraphs_are_three_messages() {
        assert_eq!(
            split(true, "One.\n\nTwo is longer.\n\n\nThree.\n"),
            ["One.", "Two is longer.", "Three."]
        );
    }

    #[test]
    fn a_loose_list_stays_one_message_between_two_paragraphs() {
        let list = "- milk\n\n- eggs,\n  two dozen\n\n  and fresh\n\n1. bread";
        assert_eq!(
            split(true, &format!("You need:\n\n{list}\n\nThat is all.")),
            ["You need:", list, "That is all."]
        );
    }

    #[test]
    fn a_list_with_a_code_block_stays_whole_and_ends_at_the_next_paragraph() {
        let list = "1. a\n\n   ```\n   x\n   ```\n\n2. b";
        assert_eq!(
            split(true, &format!("{list}\n\nThen:\n\n- c")),
            [list, "Then:", "- c"]
        );
    }

    #[test]
    fn a_paragraph_that_ends_the_reply_after_a_list_is_its_own_message() {
        assert_eq!(split(true, "- apples\n\n2026"), ["- apples", "2026"]);
        assert_eq!(split(true, "- apples\n\n2026\n"), ["- apples", "2026"]);
    }

    #[test]
    fn a_heading_or_a_table_inside_a_list_item_keeps_the_list_whole() {
        let heading = "- first\n\n  ## Details\n\n  More detail.\n\n- second";
        assert_eq!(
            split(true, &format!("{heading}\n\nAfter.")),
            [heading, "After."]
        );
        let table = "- first\n\n  | a | b |\n  |---|---|\n  | 1 | 2 |\n\n- second";
        assert_eq!(
            split(true, &format!("{table}\n\nAfter.")),
            [table, "After."]
        );
    }

    #[test]
    fn a_blank_line_inside_a_code_block_does_not_end_the_message() {
        let code = "```python\nx = 1\n\n\ny = 2\n```";
        assert_eq!(split(true, &format!("{code}\n\nDone.")), [code, "Done."]);
    }

    #[test]
    fn a_table_stays_whole_and_a_heading_stays_with_its_block() {
        let table = "## Totals\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n| 3 | 4 |";
        assert_eq!(split(true, &format!("{table}\n\nOK.")), [table, "OK."]);
    }

    #[test]
    fn a_blank_line_split_across_two_deltas_ends_the_message() {
        assert_eq!(messages(true, &["One.\n", "\nTwo."]), ["One.", "Two."]);
        assert_eq!(
            messages(true, &["- a\n\n", "- b\n\n", "After."]),
            ["- a\n\n- b", "After."]
        );
    }

    #[test]
    fn a_blank_line_does_not_end_the_message_outside_the_persons_turn() {
        assert_eq!(split(false, "One.\n\nTwo."), ["One.\n\nTwo."]);
        assert_eq!(split(false, "One.\n[next]\nTwo."), ["One.", "Two."]);
    }

    #[test]
    fn a_marker_on_its_own_line_ends_the_message_as_before() {
        assert_eq!(
            split(true, "\n[next]\nOne.\n  [next]  \n[next]\nTwo.\n[next]"),
            ["One.", "Two."]
        );
    }

    #[test]
    fn a_marker_beside_text_ends_the_message_and_is_never_shown() {
        assert_eq!(split(false, "Hi! [next]\nThere."), ["Hi!", "There."]);
        assert_eq!(split(false, "Hi!\n[next] There."), ["Hi!", "There."]);
        assert_eq!(
            split(false, "Hi![next]There. [nex[next]"),
            ["Hi!", "There. [nex"]
        );
    }

    #[test]
    fn a_marker_in_code_is_text() {
        assert_eq!(
            split(true, "Write `[next]` or ``a ` [next]``."),
            ["Write `[next]` or ``a ` [next]``."]
        );
        let code = "```\n[next]\n```";
        assert_eq!(split(false, code), [code]);
        assert_eq!(
            split(false, "a[next]```\nb\n\n[next]\n```"),
            ["a", "```\nb\n\n[next]\n```"]
        );
        assert_eq!(
            split(true, "```a``` b\n\nc [next] d"),
            ["```a``` b", "c", "d"]
        );
    }

    #[test]
    fn a_reply_pushed_whole_has_the_bubbles_it_has_pushed_a_character_at_a_time() {
        // A stored answer is split whole; its stream was split as the pieces came. The bubbles must be the same.
        for reply in [
            "One.\n\nTwo is longer.\n\n\nThree.",
            "Run this:\n\n```sh\nmake\n\nmake test\n```\n\nThen tell me.",
            "You need:\n\n- milk\n\n- eggs,\n  two dozen\n\n1. bread\n\nThat is all.",
        ] {
            let characters: Vec<String> = reply.chars().map(String::from).collect();
            let characters: Vec<&str> = characters.iter().map(String::as_str).collect();
            let whole = messages(true, &[reply]);
            assert!(whole.len() > 1, "{reply:?} splits");
            assert_eq!(messages(true, &characters), whole, "{reply:?}");
        }
    }

    #[test]
    fn a_marker_split_across_two_deltas_ends_the_message() {
        assert_eq!(messages(false, &["One. [ne", "xt] Two."]), ["One.", "Two."]);
    }
}
