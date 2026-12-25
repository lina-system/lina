//! Splits a streamed reply into messages at `[next]` outside code and, in a turn the person opened, at a blank line
//! between two blocks. Holds back a reply that may be only a bare marker such as `[read]` before tool calls.

use crate::voice::checks::{self, Language};

pub const MARKER: &str = "[next]";

#[derive(Clone, Copy, Debug, Default)]
pub struct Cut {
    blank: bool,
    language: Option<Language>,
}

impl Cut {
    pub(crate) fn new(blank: bool, person: &str) -> Self {
        Self {
            blank,
            language: blank.then(|| checks::tongue(person)).flatten(),
        }
    }

    pub(crate) fn stopped(self) -> Self {
        Self {
            language: None,
            ..self
        }
    }
}

// A line tells us whether tools followed only after the last delta. Once a possible
// aside is held, later bubbles wait behind it so a final answer keeps its order.
#[derive(Default)]
struct Pending {
    bubbles: Vec<String>,
    streaming: bool,
}

impl Pending {
    fn push(&mut self, language: Language, pieces: Vec<Piece>) -> Vec<Piece> {
        let mut out = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Start => {
                    // A new bubble also settles a trailing period in the previous one.
                    if let [previous] = self.bubbles.as_slice()
                        && addressed(language, previous, false)
                    {
                        out.push(Piece::Start);
                        out.push(Piece::Text(self.bubbles.pop().expect("one pending bubble")));
                    }
                    self.streaming = false;
                    self.bubbles.push(String::new());
                }
                Piece::Text(text) if self.streaming => out.push(Piece::Text(text)),
                Piece::Text(text) => {
                    let first = self.bubbles.len() == 1;
                    let bubble = self.bubbles.last_mut().expect("text follows a start");
                    let offset = bubble.len();
                    bubble.push_str(&text);
                    if first && ready(language, bubble, offset) {
                        self.streaming = true;
                        out.push(Piece::Start);
                        out.push(Piece::Text(self.bubbles.pop().expect("one pending bubble")));
                    }
                }
            }
        }
        out
    }
}

fn narration(text: &str, partial: bool) -> bool {
    // A modal alone can introduce a correction or a request to the person.
    // Hold a possible lead-in, but only discard a description of the next search.
    const LEADS: &[&str] = &["let me ", "i need to ", "i should ", "i'll "];
    let prefix: String = text
        .chars()
        .take(32)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let action = LEADS.iter().find_map(|lead| prefix.strip_prefix(lead));
    if partial {
        return action.is_some() || LEADS.iter().any(|lead| lead.starts_with(&prefix));
    }
    let Some(action) = action else {
        return false;
    };
    action.starts_with("look up ")
        || matches!(
            action.split([' ', '.', '!']).next(),
            Some("search" | "check" | "try" | "read" | "fetch")
        )
}

const ENDS: [char; 4] = ['.', '!', '?', '。'];

fn ready(language: Language, text: &str, offset: usize) -> bool {
    if language == Language::English {
        return text.starts_with(|c: char| c.is_ascii()) && !narration(text, true);
    }
    (text[offset..].contains(ENDS) || text[..offset].ends_with(ENDS))
        && addressed(language, text, true)
}

// Only the agent's prose decides the language. Keep source material intact in the
// actual bubble, including punctuation inside link destinations and code.
fn prose(text: &str) -> String {
    use pulldown_cmark::{Event, Parser, Tag};

    let mut out = String::new();
    let mut skip_until = 0;
    for (event, span) in Parser::new(text).into_offset_iter() {
        if span.start < skip_until {
            continue;
        }
        match event {
            Event::Start(
                Tag::BlockQuote(_) | Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. },
            ) => {
                skip_until = span.end;
                out.push(' ');
            }
            Event::Text(value) => out.push_str(&value),
            Event::Code(_) | Event::SoftBreak | Event::HardBreak => out.push(' '),
            _ => {}
        }
    }
    out
}

fn addressed(language: Language, text: &str, partial: bool) -> bool {
    let plain;
    let text = if text.contains(['>', '`', '~', '[']) {
        // A partial link or fence can still become a different Markdown node.
        if partial {
            return false;
        }
        plain = prose(text);
        plain.trim()
    } else {
        text
    };
    // A version or domain can precede the first word in the person's language.
    let sentence = text.match_indices(ENDS).find_map(|(at, mark)| {
        let (sentence, rest) = text.split_at(at + mark.len());
        (mark == "。" || rest.starts_with(char::is_whitespace)).then_some(sentence)
    });
    if partial && sentence.is_none() {
        return false;
    }
    let text = sentence.unwrap_or(text);
    let Some(found) = checks::tongue(text) else {
        return true;
    };
    if found != language {
        return false;
    }
    match language {
        Language::Korean => !text.trim_end_matches(['.', '!', '…']).ends_with("야겠다"),
        Language::English => !narration(text, false),
        _ => true,
    }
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
    language: Option<Language>,
    pending: Pending,
    /// Reply so far while it could still be a bare marker line; nothing has been emitted.
    bare: Option<String>,
    /// Whether a blank line between blocks ends the message.
    blank: bool,
    line: String,
    fence: Option<(char, usize)>,
    /// Backtick count of the open inline code span, or 0 outside one.
    span: usize,
    ticks: usize,
    /// Length of the prefix of [`MARKER`] matched outside code so far.
    mark: usize,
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
            language: cut.language,
            ..Default::default()
        }
    }

    pub fn push(&mut self, delta: &str) -> Vec<Piece> {
        let bytes = delta.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if self.bare.is_none() && self.after.is_none() && self.ticks == 0 && self.mark == 0 {
                let start = i;
                while i < bytes.len()
                    && bytes[i].is_ascii_graphic()
                    && bytes[i] != b'`'
                    && bytes[i] != b'['
                {
                    i += 1;
                }
                if i > start {
                    let run = &delta[start..i];
                    self.line.push_str(run);
                    if !self.open {
                        self.open = true;
                        self.flush();
                        self.pieces.push(Piece::Start);
                    }
                    if !self.gap.is_empty() {
                        self.text.push_str(&self.gap);
                        self.gap.clear();
                    }
                    self.text.push_str(run);
                    continue;
                }
            }
            let ch = delta[i..].chars().next().expect("non-empty tail");
            i += ch.len_utf8();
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
        match self.language {
            Some(language) => self.pending.push(language, pieces),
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
        self.pass(&MARKER[..mark]);
        self.flush();
        let Some(language) = self.language else {
            return self.pieces;
        };
        let mut out = self.pending.push(language, self.pieces);
        for text in self.pending.bubbles {
            if !calls || addressed(language, &text, false) {
                out.extend([Piece::Start, Piece::Text(text)]);
            }
        }
        out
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
            self.pass(&MARKER[..mark]);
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
            self.pass(&MARKER[..mark]);
            self.ticks += 1;
            return self.pass("`");
        }
        self.settle_ticks();
        if self.span == 0 {
            if ch.is_ascii() && MARKER.as_bytes().get(self.mark) == Some(&(ch as u8)) {
                self.mark += 1;
                if self.mark == MARKER.len() {
                    self.mark = 0;
                    self.line.clear();
                    return self.end();
                }
                return;
            }
            if self.mark > 0 {
                let mark = std::mem::take(&mut self.mark);
                self.pass(&MARKER[..mark]);
                if ch == '[' {
                    self.mark = 1;
                    return;
                }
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

    fn messages(blank: bool, deltas: &[&str]) -> Vec<String> {
        let mut s = Splitter::new(Cut::new(blank, ""));
        let mut pieces: Vec<Piece> = deltas.iter().flat_map(|d| s.push(d)).collect();
        pieces.extend(s.finish(false));
        collect(pieces)
    }

    fn split(blank: bool, reply: &str) -> Vec<String> {
        let whole = messages(blank, &[reply]);
        for (cut, _) in reply.char_indices().skip(1) {
            assert_eq!(messages(blank, &[&reply[..cut], &reply[cut..]]), whole, "cut at {cut} of {reply:?}");
        }
        whole
    }

    #[test]
    fn pre_tool_bubbles_agree_at_every_delta_boundary() {
        let code = "~~~python\nprint(1)\n~~~";
        let link = "[API docs](https://example.org/?q=test)에서 확인했어요.";
        let reply = format!("한국어 자료는 example.org에서 찾아봐야겠다.[next]결과는 두 개예요.[next]다음 안내예요.[next]{code}\n[next]{link}");
        for (cut, _) in reply.char_indices() {
            let mut s = Splitter::new(Cut::new(true, "자료를 찾아줘."));
            let mut pieces = s.push(&reply[..cut]);
            pieces.extend(s.push(&reply[cut..]));
            pieces.extend(s.finish(true));
            assert_eq!(collect(pieces), ["결과는 두 개예요.", "다음 안내예요.", code, link], "cut at {cut}");
        }
        let mut s = Splitter::new(Cut::new(true, "자료를 찾아줘."));
        assert_eq!(collect(s.push("결과는 두 개예요.[next]다음")), ["결과는 두 개예요."]);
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

    #[test]
    fn a_16_mib_stream_splits_within_half_a_second() {
        let chunk = "x".repeat(32 << 10);
        let chunks = (16 << 20) / chunk.len();
        let started = std::time::Instant::now();
        let mut s = Splitter::new(Cut::new(true, "Say a lot."));
        let mut pieces = Vec::new();
        for _ in 0..chunks {
            pieces.extend(s.push(&chunk));
        }
        pieces.extend(s.finish(false));
        let elapsed = started.elapsed();
        eprintln!("16 MiB split elapsed: {elapsed:?}");
        let out = collect(pieces);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 16 << 20);
        assert!(out[0].bytes().all(|b| b == b'x'));
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "16 MiB split took {elapsed:?}"
        );
    }
}
