//! Splits a streamed reply into messages at `[next]` outside code and, in a turn the person opened, at a blank line
//! between two blocks. Holds back a reply that may be only a bare marker such as `[read]` before tool calls, and in a
//! turn the person opened in another script than Latin, a message in Latin letters only until a message in their script
//! shows it is a reply.

use crate::world::voice::checks::aside;

pub const MARKER: &str = "[next]";

/// How a reply is cut into messages. The live stream and the stored rows cut with the same value, so they agree.
#[derive(Clone, Copy)]
pub struct Cut {
    /// Blank lines between blocks end a message.
    pub blank: bool,
    /// The person writes in another script than Latin ([`other_script`]), so a message in Latin letters only before
    /// tool calls is narration that does not reach them. Only a turn the person opened (`blank`) is cut so.
    pub(crate) other_script: bool,
}

/// Whether most words of the person's message hold a letter that is not Latin, with code, quotes, links and one-letter
/// tokens set aside. Words, not letters, are counted: one Hangul or Han character carries what a Latin word does, and a
/// Korean particle on a Latin name ("PR을") is the person's own speech. A message with no words left, or mostly Latin
/// ones ("ok", a bare link), does not count.
pub(crate) fn other_script(message: &str) -> bool {
    let (mut latin, mut other) = (0, 0);
    for word in aside(message)
        .split_whitespace()
        .filter(|w| !w.contains("://") && !w.starts_with("www."))
    {
        let mut letters = word.chars().filter(|c| c.is_alphabetic());
        if letters.clone().nth(1).is_none() {
            continue;
        }
        if letters.all(latin_letter) {
            latin += 1;
        } else {
            other += 1;
        }
    }
    other > latin
}

fn latin_letter(c: char) -> bool {
    matches!(c, 'A'..='Z' | 'a'..='z' | '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}')
}

/// Whether a message, code and quotes set aside, is in Latin letters only: `None` while it has no letters.
fn latin_only(text: &str) -> Option<bool> {
    let text = aside(text);
    let mut letters = text.chars().filter(|c| c.is_alphabetic()).peekable();
    letters.peek()?;
    Some(letters.all(latin_letter))
}

pub enum Piece {
    Start,
    Text(String),
}

pub(crate) fn collect(pieces: Vec<Piece>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Start => out.push(String::new()),
            Piece::Text(t) => out.last_mut().expect("text follows a start").push_str(&t),
        }
    }
    out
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
    narration: Option<Narration>,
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
    pub fn new(cut: Cut) -> Self {
        Self {
            bare: Some(String::new()),
            blank: cut.blank,
            narration: (cut.blank && cut.other_script).then(Narration::default),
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
        let pieces = std::mem::take(&mut self.pieces);
        match &mut self.narration {
            Some(narration) => narration.push(pieces),
            None => pieces,
        }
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
        match self.narration.take() {
            Some(mut narration) => {
                let mut pieces = narration.push(self.pieces);
                pieces.extend(narration.finish(calls));
                pieces
            }
            None => self.pieces,
        }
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

/// Holds each message until its text so far holds a letter of the person's script. A message in Latin letters only is
/// narration when tool calls follow the reply, so it is dropped there; a later message in the person's script shows the text
/// goes on as a reply, and releases the ones before it. The decision reads the text one character at a time, so it
/// does not depend on how the engine cut the stream.
#[derive(Default)]
struct Narration {
    /// Text of the messages not yet sent, oldest first.
    held: Vec<String>,
    /// The open message is in the person's script and streams as it comes.
    shown: bool,
}

impl Narration {
    fn push(&mut self, pieces: Vec<Piece>) -> Vec<Piece> {
        let mut out = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Start => {
                    self.shown = false;
                    self.held.push(String::new());
                }
                Piece::Text(text) if self.shown => out.push(Piece::Text(text)),
                Piece::Text(text) => {
                    let open = self.held.last_mut().expect("text follows a start");
                    let before = open.len();
                    open.push_str(&text);
                    // Whitespace never changes the language of the text before it.
                    self.shown = text.char_indices().any(|(at, ch)| {
                        !ch.is_whitespace()
                            && latin_only(&open[..before + at + ch.len_utf8()]) == Some(false)
                    });
                    if self.shown {
                        out.extend(self.release(|_| true));
                    }
                }
            }
        }
        out
    }

    /// Ends the reply. With tool calls after it, a message still in Latin letters only was narration.
    fn finish(mut self, calls: bool) -> Vec<Piece> {
        self.release(|text| !calls || latin_only(text) != Some(true))
    }

    fn release(&mut self, keep: impl Fn(&str) -> bool) -> Vec<Piece> {
        self.held
            .drain(..)
            .filter(|text| keep(text))
            .flat_map(|text| [Piece::Start, Piece::Text(text)])
            .collect()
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
        r.strip_prefix(['.', ')'])?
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
#[rustfmt::skip]
mod tests {
    use super::*;

    fn cut(blank: bool, deltas: &[&str], person: &str, calls: bool) -> Vec<String> {
        let person = Cut { blank, other_script: other_script(person) };
        let mut s = Splitter::new(person);
        let mut pieces: Vec<Piece> = deltas.iter().flat_map(|d| s.push(d)).collect();
        pieces.extend(s.finish(calls));
        collect(pieces)
    }

    fn messages(blank: bool, deltas: &[&str]) -> Vec<String> {
        cut(blank, deltas, "", false)
    }

    fn split(blank: bool, reply: &str) -> Vec<String> {
        let whole = messages(blank, &[reply]);
        for (cut, _) in reply.char_indices().skip(1) {
            assert_eq!(messages(blank, &[&reply[..cut], &reply[cut..]]), whole, "cut at {cut} of {reply:?}");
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
        let cases: &[(bool, &str, &[&str])] = &[
            (true, "One.\n\nTwo is longer.\n\n\nThree.\n", &["One.", "Two is longer.", "Three."]),
            (true, &format!("You need:\n\n{list}\n\nThat is all."), &["You need:", list, "That is all."]),
            (true, &format!("{code_list}\n\nThen:\n\n- c"), &[code_list, "Then:", "- c"]),
            (true, "- apples\n\n2026", &["- apples", "2026"]),
            (true, "- apples\n\n2026\n", &["- apples", "2026"]),
            (true, &format!("{heading}\n\nAfter."), &[heading, "After."]),
            (true, &format!("{ltable}\n\nAfter."), &[ltable, "After."]),
            (true, &format!("{code}\n\nDone."), &[code, "Done."]),
            (true, &format!("{table}\n\nOK."), &[table, "OK."]),
            (false, "One.\n\nTwo.", &["One.\n\nTwo."]),
            (false, "One.\n[next]\nTwo.", &["One.", "Two."]),
            (true, "\n[next]\nOne.\n  [next]  \n[next]\nTwo.\n[next]", &["One.", "Two."]),
            (false, "Hi! [next]\nThere.", &["Hi!", "There."]),
            (false, "Hi!\n[next] There.", &["Hi!", "There."]),
            (false, "Hi![next]There. [nex[next]", &["Hi!", "There. [nex"]),
            (true, "Write `[next]` or ``a ` [next]``.", &["Write `[next]` or ``a ` [next]``."]),
            (false, "```\n[next]\n```", &["```\n[next]\n```"]),
            (false, "a[next]```\nb\n\n[next]\n```", &["a", "```\nb\n\n[next]\n```"]),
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
            (true, &["- a\n\n", "- b\n\n", "After."], &["- a\n\n- b", "After."]),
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
            assert!(whole.len() > 1 && messages(true, &chars) == whole, "{reply:?}");
        }
    }

    const HANGUL: &str = "근처 맛집 찾아줘";

    /// What reaches a person who wrote `person` when the model writes `reply`, before tool calls or not, however the
    /// engine cut the stream: a character at a time gives the bubbles the whole reply gives.
    fn heard(person: &str, calls: bool, reply: &str) -> Vec<String> {
        let whole = cut(true, &[reply], person, calls);
        let chars: Vec<String> = reply.chars().map(String::from).collect();
        let chars: Vec<&str> = chars.iter().map(String::as_str).collect();
        assert_eq!(cut(true, &chars, person, calls), whole, "{reply:?}");
        for (at, _) in reply.char_indices().skip(1) {
            assert_eq!(cut(true, &[&reply[..at], &reply[at..]], person, calls), whole, "cut at {at} of {reply:?}");
        }
        whole
    }

    #[test]
    fn narration_in_another_language_than_the_persons_does_not_reach_them() {
        let narration = "Let me try a few other words.";
        let fenced = "```\nA quiet street at dusk, soft light, 35mm\n```";
        let cases: &[(&str, bool, &str, &[&str])] = &[
            (HANGUL, true, narration, &[]),
            (HANGUL, false, narration, &[narration]),
            ("find a cafe near me", true, narration, &[narration]),
            (HANGUL, true, "다른 말로 찾아볼게요.", &["다른 말로 찾아볼게요."]),
            (HANGUL, true, &format!("{narration}\n\n다른 말로 찾아볼게요."), &[narration, "다른 말로 찾아볼게요."]),
            (HANGUL, true, &format!("다른 말로 찾아볼게요.\n\n{narration}"), &["다른 말로 찾아볼게요."]),
            (HANGUL, true, fenced, &[fenced]),
            (HANGUL, true, &format!("이미지를 만들게요.\n\n{fenced}"), &["이미지를 만들게요.", fenced]),
            (HANGUL, true, "[read]", &[]),
            (HANGUL, true, "👍", &["👍"]),
            ("", true, narration, &[narration]),
            ("ok", true, "다른 말로 찾아볼게요.", &["다른 말로 찾아볼게요."]),
            ("https://example.com/menu", true, "메뉴를 열어 볼게요.", &["메뉴를 열어 볼게요."]),
            ("帮我找附近的餐厅", true, narration, &[]),
            ("帮我找附近的餐厅", true, "我换个词再找找。", &["我换个词再找找。"]),
            ("近くのカフェを探して", true, narration, &[]),
            ("مطعم قريب من فضلك", true, narration, &[]),
            ("Docker 컨테이너 다시 띄워 줘 https://example.com/compose.yaml", true, narration, &[]),
            ("docker compose up 해줘", true, narration, &[narration]),
            ("Cargo.toml을 읽어줘", true, narration, &[]),
        ];
        for &(person, calls, reply, expected) in cases {
            assert_eq!(heard(person, calls, reply), expected, "{person:?} calls={calls} {reply:?}");
        }
    }
}
