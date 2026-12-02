//! The quote and escape state machine every detection pass shares, and the passes that need only it:
//! masking quoted text, finding where commands start, reading one shell word.
//!
//! A port of `_scan_shell` and its users in `tools/approval_detection.py`. Nothing is expanded or run.
//! Offsets are byte offsets into UTF-8 text; every character the scanner decides on is ASCII.

use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Char,
    /// A backslash and the character it escapes.
    Esc,
    /// An opening or closing quote.
    Quote,
    /// A balanced `$(...)`, backtick or `${...}` span.
    Subst,
    /// A substitution opener with no closer; with `stop_unterminated` the scan ends there.
    OpenSubst,
    /// From an unquoted `#` that starts a word to the end of the line.
    Comment,
}

#[derive(Clone, Copy)]
pub(super) struct Step {
    pub(super) kind: Kind,
    pub(super) i: usize,
    pub(super) j: usize,
    /// The quote the step was read in.
    pub(super) quote: Option<u8>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Opts {
    pub(super) subst_unquoted: bool,
    pub(super) subst_quoted: bool,
    pub(super) brace: bool,
    pub(super) stop_unterminated: bool,
    /// Close a backtick at the next backtick even if escaped (the prose masker's behaviour).
    pub(super) naive_backtick: bool,
    pub(super) comments: bool,
}

pub(super) struct Scan<'a> {
    text: &'a str,
    i: usize,
    end: usize,
    quote: Option<u8>,
    opts: Opts,
    done: bool,
}

pub(super) fn scan(text: &str, start: usize, end: usize, opts: Opts) -> Scan<'_> {
    Scan {
        text,
        i: start,
        end,
        quote: None,
        opts,
        done: false,
    }
}

impl Iterator for Scan<'_> {
    type Item = Step;

    fn next(&mut self) -> Option<Step> {
        if self.done || self.i >= self.end {
            return None;
        }
        let (text, i, quote) = (self.text, self.i, self.quote);
        let ch = text.as_bytes()[i];
        let (mut kind, mut j) = (Kind::Char, next_char(text, i));
        if self.opts.comments && quote.is_none() && is_comment_start(text, i) {
            kind = Kind::Comment;
            j = text[i..self.end].find('\n').map_or(self.end, |k| i + k);
        } else if quote != Some(b'\'') && ch == b'\\' && i + 1 < self.end {
            kind = Kind::Esc;
            j = next_char(text, i + 1);
        } else if Some(ch) == quote || (quote.is_none() && matches!(ch, b'\'' | b'"')) {
            kind = Kind::Quote;
        } else if self.opens_subst(i) {
            match self.subst_close(i) {
                Some(close) => (kind, j) = (Kind::Subst, close),
                None if self.opts.stop_unterminated => {
                    self.done = true;
                    return Some(Step {
                        kind: Kind::OpenSubst,
                        i,
                        j: i,
                        quote,
                    });
                }
                None => {}
            }
        }
        if kind == Kind::Quote {
            self.quote = if quote.is_some() { None } else { Some(ch) };
        }
        self.i = j;
        Some(Step { kind, i, j, quote })
    }
}

impl Scan<'_> {
    fn opens_subst(&self, i: usize) -> bool {
        let enabled = match self.quote {
            None => self.opts.subst_unquoted,
            Some(b'"') => self.opts.subst_quoted,
            Some(_) => false,
        };
        let rest = &self.text[i..];
        enabled
            && (rest.starts_with('`')
                || rest.starts_with("$(")
                || (self.opts.brace && self.quote.is_none() && rest.starts_with("${")))
    }

    fn subst_close(&self, i: usize) -> Option<usize> {
        let text = self.text;
        if text.as_bytes()[i] == b'`' {
            if self.opts.naive_backtick {
                text[i + 1..].find('`').map(|k| i + k + 2)
            } else {
                backtick_end(text, i)
            }
        } else if text.as_bytes()[i + 1] == b'(' {
            dollar_paren_end(text, i)
        } else {
            text[i + 2..].find('}').map(|k| i + k + 3)
        }
    }
}

/// The offset after the `)` that closes the `$(` at `start`.
fn dollar_paren_end(text: &str, start: usize) -> Option<usize> {
    let mut depth = 1;
    for step in scan(text, start + 2, text.len(), Opts::default()) {
        if step.kind == Kind::Char && step.quote.is_none() {
            if text[step.i..].starts_with("$(") {
                depth += 1;
            } else if text.as_bytes()[step.i] == b')' {
                depth -= 1;
            }
            if depth == 0 {
                return Some(step.i + 1);
            }
        }
    }
    None
}

/// The offset after the backtick closing the one at `start`. Backticks know no quotes: only a
/// backslash escapes the next character.
fn backtick_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => return Some(i + 1),
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'\\' => return None,
            _ => i += 1,
        }
    }
    None
}

pub(super) fn next_char(text: &str, i: usize) -> usize {
    i + text[i..].chars().next().map_or(1, char::len_utf8)
}

fn is_comment_start(text: &str, i: usize) -> bool {
    text.as_bytes()[i] == b'#'
        && (i == 0
            || text[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || ";&|()<>".contains(c)))
}

pub(super) fn skip_space(text: &str, mut pos: usize) -> usize {
    while let Some(c) = text.get(pos..).and_then(|rest| rest.chars().next()) {
        if !c.is_whitespace() {
            break;
        }
        pos += c.len_utf8();
    }
    pos
}

/// One shell word starting at or after `pos`, as `(start, end)`.
pub(super) fn read_word(text: &str, pos: usize) -> (usize, usize) {
    let start = skip_space(text, pos);
    let mut end = start;
    let opts = Opts {
        subst_unquoted: true,
        brace: true,
        ..Opts::default()
    };
    for step in scan(text, start, text.len(), opts) {
        if step.kind == Kind::Char && step.quote.is_none() {
            let c = text[step.i..].chars().next().unwrap_or_default();
            if c.is_whitespace() || ";&|<>()".contains(c) {
                break;
            }
        }
        end = step.j;
    }
    (start, end)
}

/// Offsets where a command starts, quote-aware: after `( ; newline`, a `{` word, `& | && ||`, inside
/// every `$(...)` and backtick body, and after `if then else elif do while until !`.
pub(super) fn command_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    collect_starts(text, 0, text.len(), &mut starts);
    let (mut found, mut seen) = (Vec::new(), HashSet::new());
    let mut k = 0;
    while k < starts.len() {
        let start = skip_space(text, starts[k]);
        k += 1;
        if start >= text.len() || is_comment_start(text, start) || !seen.insert(start) {
            continue;
        }
        found.push(start);
        let (word_start, word_end) = read_word(text, start);
        if matches!(
            &text[word_start..word_end],
            "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!"
        ) {
            starts.push(word_end);
        }
    }
    found
}

fn collect_starts(text: &str, start: usize, end: usize, starts: &mut Vec<usize>) {
    let bytes = text.as_bytes();
    let opts = Opts {
        subst_unquoted: true,
        subst_quoted: true,
        stop_unterminated: true,
        comments: true,
        ..Opts::default()
    };
    let mut skip = None;
    for step in scan(text, start, end, opts) {
        let i = step.i;
        match step.kind {
            Kind::Subst | Kind::OpenSubst => {
                let inner = i + if bytes[i] == b'`' { 1 } else { 2 };
                starts.push(inner);
                let inner_end = if step.kind == Kind::Subst {
                    step.j - 1
                } else {
                    end
                };
                collect_starts(text, inner, inner_end, starts);
            }
            Kind::Char if step.quote.is_none() && skip != Some(i) => match bytes[i] {
                b'(' | b';' | b'\n' => starts.push(i + 1),
                // `{` opens a group only as its own word: `${IFS}` and `-{delete,print}` stay whole.
                b'{' if i == 0
                    || text[..i]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_whitespace() || "(;&|)".contains(c)) =>
                {
                    starts.push(i + 1);
                }
                c @ (b'&' | b'|') => {
                    let repeated = i + 1 < end && bytes[i + 1] == c;
                    if repeated {
                        skip = Some(i + 1);
                    }
                    starts.push(i + 1 + usize::from(repeated));
                }
                _ => {}
            },
            _ => {}
        }
    }
}

/// Insert `marker` before every command start after the first, so the patterns anchored on a
/// newline see `(cmd)`, `{ cmd; }` and `a && cmd`, while quoted prose gets no start.
pub(super) fn mark_command_starts(text: &str, marker: &str) -> String {
    let mut offsets: Vec<usize> = command_starts(text)
        .into_iter()
        .filter(|&o| o > 0)
        .collect();
    offsets.sort_unstable();
    let mut out = String::with_capacity(text.len() + offsets.len() * marker.len());
    let mut previous = 0;
    for offset in offsets {
        out.push_str(&text[previous..offset]);
        out.push_str(marker);
        previous = offset;
    }
    out.push_str(&text[previous..]);
    out
}

/// Turn every newline inside quotes into a space: a quoted newline is data, yet the patterns read
/// any newline as a command start. Substitutions inside double quotes are code and keep theirs.
pub(super) fn mask_quoted_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    if text.contains('\n') {
        mask_newlines_span(text, 0, text.len(), &mut out);
    } else {
        out.push_str(text);
    }
    out
}

fn mask_newlines_span(text: &str, start: usize, end: usize, out: &mut String) {
    let opts = Opts {
        subst_quoted: true,
        ..Opts::default()
    };
    for step in scan(text, start, end, opts) {
        let (i, j) = (step.i, step.j);
        if step.kind == Kind::Subst {
            let body_start = i + if text[i..].starts_with("$(") { 2 } else { 1 };
            out.push_str(&text[i..body_start]);
            mask_newlines_span(text, body_start, j - 1, out);
            out.push_str(&text[j - 1..j]);
        } else if step.quote.is_some() && step.kind == Kind::Char && text.as_bytes()[i] == b'\n' {
            out.push(' ');
        } else {
            out.push_str(&text[i..j]);
        }
    }
}

/// Blank quoted text, keeping the quotes and any `$(...)` or backtick inside double quotes (the
/// shell runs those). An unclosed quote blanks to the end; the shell would not run that text either.
pub(super) fn mask_quoted_prose(text: &str) -> String {
    let opts = Opts {
        subst_quoted: true,
        naive_backtick: true,
        ..Opts::default()
    };
    let mut out = String::with_capacity(text.len());
    for step in scan(text, 0, text.len(), opts) {
        let piece = &text[step.i..step.j];
        if step.quote.is_none() || matches!(step.kind, Kind::Quote | Kind::Subst) {
            out.push_str(piece);
        } else {
            out.extend(std::iter::repeat_n(' ', piece.chars().count()));
        }
    }
    out
}

/// A word with its quotes and escapes removed (`"r"\m` reads `rm`).
pub(super) fn strip_word_syntax(word: &str) -> String {
    scan(word, 0, word.len(), Opts::default())
        .filter(|step| step.kind != Kind::Quote)
        .map(|step| {
            if step.kind == Kind::Esc {
                &word[next_char(word, step.i)..step.j]
            } else {
                &word[step.i..step.j]
            }
        })
        .collect()
}
