//! Scoped Korean term corrections owned by one person and one subject (`lina#1582`).
//!
//! Terminology stays separate from an agent's voice or persona: entries live in
//! `memory.corrections` (`about = 'work'`, `detail.terms`) and enter a turn only as an ephemeral
//! per-request slot when the same person returns to the matching subject.

use std::collections::HashSet;
use std::iter::Peekable;
use std::str::Chars;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::permissions::redact;

const MAX_TERM_CHARS: usize = 80;
const MAX_SUBJECT_CHARS: usize = 120;
const MAX_TERM_QUOTE_CHARS: usize = 40;
const SLOT_CHAR_CAP: usize = 1_500;
const SLOT_HEADING: &str = "## Applicable terms for this person and subject";
const SLOT_RULE: &str = "These entries apply to terminology only for this person and subject; keep the agent's own voice and tone unchanged. For any concept without an established term here, explain what it does in plain words without inventing a name.";

const PARTICLES: &[&str] = &[
    "에서는",
    "으로는",
    "이라고",
    "에서의",
    "이라는",
    "부터는",
    "까지는",
    "에게는",
    "한테는",
    "에서",
    "으로",
    "부터",
    "까지",
    "에게",
    "한테",
    "처럼",
    "보다",
    "하고",
    "이나",
    "이랑",
    "라도",
    "라고",
    "은",
    "는",
    "이",
    "가",
    "을",
    "를",
    "에",
    "의",
    "도",
    "만",
    "와",
    "과",
    "로",
    "나",
    "랑",
];

const COPULA_ENDINGS: &[&str] = &[
    "이었습니다",
    "이었는데",
    "이었어요",
    "이었지만",
    "이었으나",
    "이었으며",
    "였습니다",
    "였는데",
    "였어요",
    "였지만",
    "였으나",
    "였으며",
    "이었다",
    "입니다",
    "입니까",
    "이에요",
    "이예요",
    "이네요",
    "이군요",
    "이지만",
    "이거나",
    "이면서",
    "이므로",
    "이어서",
    "이니까",
    "이라면",
    "이라서",
    "인가요",
    "였다",
    "예요",
    "이야",
    "이죠",
    "이고",
    "이며",
    "이다",
    "인지",
    "인가",
    "야",
    "죠",
];

const SUBJECT_STOPWORDS: &[&str] = &[
    "관련",
    "얘기",
    "이야기",
    "대해",
    "대한",
    "부분",
    "경우",
    "쪽",
    "건",
    "것",
    "때",
    "내",
];

const QUOTE_DIRECTIVE_MARKERS: &[&str] = &[
    "대신",
    "말고",
    "바꿔",
    "불러",
    "써 ",
    "써줘",
    "써 줘",
    "쓰라",
    "쓰래",
    "부르라",
    "부르래",
    "사용",
    "표기",
    "instead",
    "call it",
    "do not say",
    "don't say",
    "replace",
];

static RELAY_OR_SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (?:라고|이라고|라|이라)\s*(?:하더라|하셨|했|해요|하던데|한다더라|전해|들었|적혀|적었|쓰여|나와|말했|보냈)
        | (?:쓰래|부르래|바꾸래|달래|달래요|하래|하래요|라더라|라던데|이래|이래요)
        | (?:에\s*따르면|전달받은|전해\s*들은|공유받은\s*메시지|원문\s*인용|인용\s*[:：]|발췌\s*[:：])
        | (?:자동\s*요약|생성된\s*요약|회의\s*요약|요약\s*결과|요약본|요약\s*[:：]|summary\s*[:：]|generated\s+summary|tl;dr\s*[:：])
        | \b(?:he|she|they)\s+said\b
        | \baccording\s+to\b
        | \bforwarded\b
        | \bquoted\s+from\b
        | \bsum:[0-9a-z-]+
        ",
    )
    .expect("valid relay/summary regex")
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TermStatus {
    Active,
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TermInput {
    #[serde(default)]
    pub avoid: Option<String>,
    #[serde(rename = "use")]
    pub use_term: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TermEntry {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoid: Option<String>,
    #[serde(rename = "use")]
    pub use_term: String,
    pub subject: String,
    pub person: String,
    pub status: TermStatus,
    pub source_uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by_uid: Option<String>,
}

/// Validates a term correction against the owner's own unquoted text in the current message.
/// Short single-term mention quotes (such as `'슬롯' 대신 '시간대'라고 불러 줘`) stay allowed;
/// blockquotes, quoted directives, relayed speech, and generated summaries are refused.
pub fn validate_owner_correction(
    words: &str,
    input: &TermInput,
) -> Result<TermInput, &'static str> {
    let use_term = input.use_term.trim();
    let subject = input.subject.trim();
    let avoid = input
        .avoid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if use_term.is_empty() || use_term.chars().count() > MAX_TERM_CHARS {
        return Err("Give a non-empty term of at most 80 characters in term.use.");
    }
    if subject.is_empty() || subject.chars().count() > MAX_SUBJECT_CHARS {
        return Err("Give a non-empty subject of at most 120 characters in term.subject.");
    }
    if let Some(a) = avoid {
        if a.chars().count() > MAX_TERM_CHARS {
            return Err("Keep term.avoid at 80 characters or fewer.");
        }
        if normalize_term(a) == normalize_term(use_term) {
            return Err("term.avoid and term.use must differ.");
        }
    }
    if redact::would_mask(use_term)
        || redact::would_mask(subject)
        || avoid.is_some_and(redact::would_mask)
    {
        return Err("Term corrections cannot contain secret-like values.");
    }

    let own = owner_authored_text(words);
    if own.trim().is_empty() {
        return Err(
            "A quotation, relayed message, or generated summary cannot create a term preference.",
        );
    }
    if RELAY_OR_SUMMARY.is_match(&own) {
        return Err(
            "A quotation, relayed message, or generated summary cannot create a term preference.",
        );
    }
    if !contains_verbatim(&own, use_term) {
        return Err(
            "term.use must quote the person's own term from this message (do not invent a name).",
        );
    }
    if let Some(a) = avoid
        && !contains_verbatim(&own, a)
    {
        return Err("term.avoid must quote the wording the person rejected in this message.");
    }
    if !subject_matches(subject, &own) {
        return Err("term.subject must match the subject named in the person's message.");
    }
    if subject_tokens(subject).is_empty() {
        return Err("Name the specific subject this term correction applies to.");
    }

    Ok(TermInput {
        avoid: avoid.map(str::to_owned),
        use_term: use_term.to_owned(),
        subject: subject.to_owned(),
    })
}

/// Drops blockquote lines, directive/long quotes (including multiline spans), and relay/summary
/// blocks (including headings followed by lines or a blank line) while unwrapping short term
/// mentions.
fn owner_authored_text(words: &str) -> String {
    #[derive(Clone, Copy)]
    enum Block {
        None,
        ExpectingBody,
        Body,
    }

    let non_blockquote = words
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect::<Vec<_>>()
        .join("\n");
    let unwrapped = unwrap_term_quotes(&non_blockquote);
    let mut kept = Vec::new();
    let mut block = Block::None;
    for line in unwrapped.lines() {
        let trimmed = line.trim();
        match block {
            Block::ExpectingBody => {
                if !trimmed.is_empty() {
                    block = Block::Body;
                }
            }
            Block::Body => {
                if trimmed.is_empty() {
                    block = Block::None;
                    kept.push(line);
                }
            }
            Block::None => {
                if let Some(m) = RELAY_OR_SUMMARY.find(trimmed) {
                    let heading_only = trimmed.ends_with(':')
                        || trimmed.ends_with('：')
                        || (m.start() == 0 && m.end() == trimmed.len());
                    block = if heading_only {
                        Block::ExpectingBody
                    } else {
                        Block::Body
                    };
                } else {
                    kept.push(line);
                }
            }
        }
    }
    kept.join("\n")
}

/// What a run of backticks or tildes is.
enum Marks {
    /// Part of a fence: the run and everything up to the closing line is code.
    Fence,
    /// The start of a span that ends at the next run of the same length.
    Span,
    Text,
}

/// The one rule for code marks. Three or more at the very start of a line open a fence, unless the line itself closes
/// them. A line that starts with as many of the same mark closes it, except one that names a language ("~~~text").
/// Anywhere else, as in a list or after a label, a run opens a span when an equal run follows. A tilde also ends words
/// in Korean ("네~~~") and joins numbers, so fewer than three, or three right after a word, are text, and so are three
/// that `opens_a_tilde_span` refuses. `before` and `after` are the text around the run, `line_start` says that nothing
/// stands before it on its line, and `blank` that only spaces do.
fn read_marks(
    fence: &mut Option<(char, usize)>,
    before: &str,
    after: &Peekable<Chars<'_>>,
    (mark, run): (char, usize),
    line_start: bool,
    blank: bool,
) -> Marks {
    let line = || after.clone().take_while(|c| *c != '\n');
    if let Some((open, length)) = *fence {
        if blank && mark == open && run >= length && !names_a_language(line()) {
            *fence = None;
        }
        return Marks::Fence;
    }
    if mark == '~' && run < 3 {
        return Marks::Text;
    }
    if run >= 3 && line_start && !has_closing_run(line().peekable(), mark, run) {
        *fence = Some((mark, run));
        return Marks::Fence;
    }
    let opens = if mark == '~' && !line_start {
        !before.ends_with(char::is_alphanumeric) && opens_a_tilde_span(after, run)
    } else {
        has_closing_run(after.clone(), mark, run)
    };
    if opens { Marks::Span } else { Marks::Text }
}

/// Whether tildes inside a line start code, not a drawn-out "안녕!~~~". They end their line or name a language, and the
/// next equal run has nothing but a quote mark before it on its own line. Or that run is on the same line, with no space
/// just inside ("~~~코드~~~").
fn opens_a_tilde_span(after: &Peekable<Chars<'_>>, run: usize) -> bool {
    let line = || after.clone().take_while(|c| *c != '\n');
    let block = line().all(char::is_whitespace)
        || names_a_language(line().skip_while(|c| c.is_whitespace()));
    let mut chars = after.clone();
    if !block && chars.peek().is_none_or(|c| c.is_whitespace()) {
        return false;
    }
    let mut last = ' ';
    let mut word = false;
    while let Some(c) = chars.next() {
        if c == '~' && 1 + take_run(&mut chars, '~') == run {
            return if block { !word } else { !last.is_whitespace() };
        }
        if c == '\n' {
            if !block {
                return false;
            }
            word = false;
        }
        word |= !c.is_whitespace() && c != '>';
        last = c;
    }
    false
}

fn names_a_language(mut rest: impl Iterator<Item = char>) -> bool {
    rest.next().is_some_and(|c| c.is_ascii_alphabetic())
        && rest
            .skip_while(|c| c.is_ascii_alphanumeric() || "+#_.-".contains(*c))
            .all(char::is_whitespace)
}

fn take_run(chars: &mut Peekable<impl Iterator<Item = char>>, mark: char) -> usize {
    let mut n = 0;
    while chars.peek() == Some(&mark) {
        chars.next();
        n += 1;
    }
    n
}

fn is_ascii_apostrophe(out: &str, ch: char, chars: &mut Peekable<Chars<'_>>) -> bool {
    ch == '\''
        && out
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.peek().is_some_and(|c| c.is_ascii_alphanumeric())
}

fn unwrap_term_quotes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut fence = None;
    let mut line_start = true;
    let mut blank = true;
    while let Some(ch) = chars.next() {
        if ch == '`' || ch == '~' {
            let count = 1 + take_run(&mut chars, ch);
            let marks = read_marks(&mut fence, &out, &chars, (ch, count), line_start, blank);
            line_start = false;
            blank = false;
            if matches!(marks, Marks::Fence) {
                out.push(' ');
                continue;
            }
            if matches!(marks, Marks::Span) {
                let mut inner = String::new();
                while let Some(next) = chars.next() {
                    if next == ch {
                        let n = 1 + take_run(&mut chars, ch);
                        if n == count {
                            break;
                        }
                        for _ in 0..n {
                            inner.push(ch);
                        }
                    } else {
                        inner.push(next);
                    }
                }
                push_unwrapped_quote(&mut out, &inner);
            } else {
                for _ in 0..count {
                    out.push(ch);
                }
            }
            continue;
        }
        if ch == '\n' {
            out.push('\n');
            line_start = true;
            blank = true;
            continue;
        }
        line_start = false;
        blank &= ch.is_whitespace();
        if fence.is_some() {
            continue;
        }
        let close = match ch {
            '"' => Some('"'),
            '\'' => Some('\''),
            '“' => Some('”'),
            '‘' => Some('’'),
            '「' => Some('」'),
            '『' => Some('』'),
            _ => None,
        };
        let Some(end) = close.filter(|_| !is_ascii_apostrophe(&out, ch, &mut chars)) else {
            out.push(ch);
            continue;
        };
        let mut inner = String::new();
        let mut closed = false;
        for next in chars.by_ref() {
            if next == end {
                closed = true;
                break;
            }
            inner.push(next);
        }
        if !closed {
            // Unmatched apostrophe or quote mark stays intact as ordinary prose.
            out.push(ch);
            out.push_str(&inner);
            continue;
        }
        push_unwrapped_quote(&mut out, &inner);
    }
    out
}

fn push_unwrapped_quote(out: &mut String, inner: &str) {
    let lower = inner.to_lowercase();
    let is_directive = QUOTE_DIRECTIVE_MARKERS.iter().any(|m| lower.contains(m));
    let is_long = inner.chars().count() > MAX_TERM_QUOTE_CHARS;
    if is_directive || is_long || inner.contains('\n') || RELAY_OR_SUMMARY.is_match(inner) {
        // Keep line breaks so subsequent line-level relay/summary checks stay aligned.
        out.push(' ');
        for c in inner.chars() {
            if c == '\n' {
                out.push('\n');
            }
        }
        out.push(' ');
    } else {
        out.push(' ');
        out.push_str(inner);
        out.push(' ');
    }
}

fn contains_verbatim(haystack: &str, needle: &str) -> bool {
    haystack.contains(needle) || haystack.to_lowercase().contains(&needle.to_lowercase())
}

pub fn normalize_term(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn is_hangul(c: char) -> bool {
    matches!(c, '\u{AC00}'..='\u{D7A3}')
}

/// Strips one trailing Korean particle when enough stem remains.
pub fn strip_particle(token: &str) -> &str {
    for particle in PARTICLES {
        if let Some(stem) = token.strip_suffix(particle) {
            let min_stem = if particle.chars().count() >= 2 { 2 } else { 1 };
            if stem.chars().count() >= min_stem && stem.chars().all(is_hangul) {
                return stem;
            }
        }
    }
    token
}

fn raw_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn subject_tokens(subject: &str) -> Vec<(String, String)> {
    raw_tokens(subject)
        .into_iter()
        .filter(|raw| !SUBJECT_STOPWORDS.contains(&raw.as_str()))
        .map(|raw| {
            let stem = strip_particle(&raw).to_owned();
            (raw, stem)
        })
        .collect()
}

/// Returns true when every non-stopword token of `subject` matches `text` without stripping
/// Korean noun endings like `의` in `회의` or `가` in `휴가`, or when the spaceless compound matches.
pub fn subject_matches(subject: &str, text: &str) -> bool {
    let want = subject_tokens(subject);
    if want.is_empty() {
        return false;
    }
    let text_raw = raw_tokens(text);
    let text_raw_set: HashSet<&str> = text_raw.iter().map(String::as_str).collect();
    let mut text_forms: HashSet<String> = HashSet::with_capacity(text_raw.len() * 2);
    let mut text_stems = Vec::with_capacity(text_raw.len());
    for raw in &text_raw {
        text_forms.insert(raw.clone());
        let stem = strip_particle(raw).to_owned();
        text_forms.insert(stem.clone());
        text_stems.push(stem);
    }
    // Preserve the literal subject token first so nouns ending in `의`/`가` (`회의`, `휴가`)
    // match `회의에서는`/`휴가에서는` without collapsing to `회`/`휴`. Only fall back to the
    // subject's stripped stem against a literal text token when the subject itself carried a particle.
    let all_tokens_match = want.iter().all(|(raw, stem)| {
        text_forms.contains(raw) || (raw != stem && text_raw_set.contains(stem.as_str()))
    });
    if all_tokens_match {
        return true;
    }
    let compact_want: String = want.iter().map(|(raw, _)| raw.as_str()).collect();
    if compact_want.chars().count() < 2 {
        return false;
    }
    // Match spaceless compounds only on whole token boundaries (allowing one particle on the
    // final token) so `회의` never matches inside `국회의원` and `휴가` never matches `휴가철`.
    let mut joined = String::new();
    for start in 0..text_raw.len() {
        joined.clear();
        for end in start..text_raw.len() {
            let prefix_len = joined.len();
            joined.push_str(&text_raw[end]);
            if joined == compact_want {
                return true;
            }
            if text_stems[end] != text_raw[end] {
                joined.truncate(prefix_len);
                joined.push_str(&text_stems[end]);
                if joined == compact_want {
                    return true;
                }
                joined.truncate(prefix_len);
                joined.push_str(&text_raw[end]);
            }
            if joined.len() > compact_want.len() {
                break;
            }
        }
    }
    false
}

fn subject_key(subject: &str) -> String {
    subject_tokens(subject)
        .into_iter()
        .map(|(raw, _)| raw)
        .collect()
}

/// Selects and reconciles active term corrections for `person` and `message_text`.
/// Expects `entries` sorted newest-first; redirects or cancels earlier entries when a newer
/// correction supersedes their accepted term (e.g. `슬롯 -> 시간대` then `시간대 -> 구간`
/// yields `슬롯 -> 구간` and `시간대 -> 구간`, never instructing the rejected term `시간대`).
pub fn select_for_turn(entries: &[TermEntry], person: &str, message_text: &str) -> Vec<TermEntry> {
    let mut kept: Vec<TermEntry> = Vec::new();
    for entry in entries.iter().rev() {
        if entry.status != TermStatus::Active || entry.person != person {
            continue;
        }
        if !subject_matches(&entry.subject, message_text) {
            continue;
        }
        let subj = subject_key(&entry.subject);
        let cur_use = normalize_term(&entry.use_term);
        let cur_avoid = entry.avoid.as_deref().map(normalize_term);
        let mut next_kept = Vec::with_capacity(kept.len() + 1);
        for mut prev in kept {
            if subject_key(&prev.subject) != subj {
                next_kept.push(prev);
                continue;
            }
            let prev_use = normalize_term(&prev.use_term);
            let prev_avoid = prev.avoid.as_deref().map(normalize_term);
            if let Some(ref avoid) = cur_avoid {
                if prev_avoid.as_deref() == Some(avoid.as_str()) {
                    continue;
                }
                if prev_use == *avoid {
                    if prev_avoid.is_none() || prev_avoid.as_deref() == Some(cur_use.as_str()) {
                        continue;
                    }
                    prev.use_term = entry.use_term.clone();
                }
            } else if prev_use == cur_use && prev_avoid.is_none() {
                continue;
            }
            next_kept.push(prev);
        }
        next_kept.push(entry.clone());
        kept = next_kept;
    }
    kept.reverse();
    kept
}

/// Renders the ephemeral per-request terminology slot, keeping terminology separate from voice.
pub fn render_slot(entries: &[TermEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut out = format!("{SLOT_HEADING}\n{SLOT_RULE}");
    let mut kept = 0usize;
    for entry in entries {
        let line = match entry.avoid.as_deref() {
            Some(avoid) => format!(
                "\n- For {}: use \"{}\" instead of \"{avoid}\".",
                entry.subject, entry.use_term
            ),
            None => format!("\n- For {}: call it \"{}\".", entry.subject, entry.use_term),
        };
        if out.chars().count() + line.chars().count() > SLOT_CHAR_CAP {
            break;
        }
        out.push_str(&line);
        kept += 1;
    }
    (kept > 0).then_some(out)
}

/// A non-quoted, non-code occurrence of a tracked term with any attached Korean particle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermHit {
    pub start: usize,
    pub end: usize,
    pub matched: String,
    pub particle: String,
}

fn has_closing_run(
    mut chars: Peekable<impl Iterator<Item = char>>,
    mark: char,
    run: usize,
) -> bool {
    while let Some(c) = chars.next() {
        if c == mark && 1 + take_run(&mut chars, mark) == run {
            return true;
        }
    }
    false
}

/// Masks quoted spans and inline/fenced code with spaces while preserving UTF-8 byte offsets.
pub(crate) fn mask_quotes_and_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut fence = None;
    let mut line_start = true;
    let mut blank = true;
    while let Some(ch) = chars.next() {
        if ch == '`' || ch == '~' {
            let count = 1 + take_run(&mut chars, ch);
            let marks = read_marks(&mut fence, &out, &chars, (ch, count), line_start, blank);
            line_start = false;
            blank = false;
            if matches!(marks, Marks::Fence) {
                for _ in 0..count {
                    out.push(' ');
                }
                continue;
            }
            if matches!(marks, Marks::Span) {
                for _ in 0..count {
                    out.push(' ');
                }
                while let Some(next) = chars.next() {
                    if next == ch {
                        let n = 1 + take_run(&mut chars, ch);
                        for _ in 0..n {
                            out.push(' ');
                        }
                        if n == count {
                            break;
                        }
                    } else if next == '\n' {
                        out.push('\n');
                    } else {
                        push_blank(&mut out, next);
                    }
                }
            } else {
                for _ in 0..count {
                    out.push(ch);
                }
            }
            continue;
        }
        if ch == '\n' {
            out.push('\n');
            line_start = true;
            blank = true;
            continue;
        }
        line_start = false;
        blank &= ch.is_whitespace();
        if fence.is_some() {
            push_blank(&mut out, ch);
            continue;
        }
        let close = match ch {
            '"' => Some('"'),
            '\'' => Some('\''),
            '“' => Some('”'),
            '‘' => Some('’'),
            '「' => Some('」'),
            '『' => Some('』'),
            _ => None,
        };
        let apostrophe = is_ascii_apostrophe(&out, ch, &mut chars);
        if let Some(end) = close
            && !apostrophe
            && chars.clone().any(|c| c == end)
        {
            push_blank(&mut out, ch);
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                } else {
                    push_blank(&mut out, next);
                    if next == end {
                        break;
                    }
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn push_blank(out: &mut String, ch: char) {
    for _ in 0..ch.len_utf8() {
        out.push(' ');
    }
}

/// Finds unquoted occurrences of `term` at a word boundary or followed by a Korean particle.
pub fn find_term_hits(text: &str, term: &str) -> Vec<TermHit> {
    let term = term.trim();
    if term.is_empty() {
        return Vec::new();
    }
    let masked = mask_quotes_and_code(text);
    let mut hits = Vec::new();
    let mut from = 0;
    while let Some(rel) = masked[from..].find(term) {
        let start = from + rel;
        let end = start + term.len();
        from = end;
        let before_ok = masked[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        if !before_ok {
            continue;
        }
        let after = &masked[end..];
        let particle = match after.chars().next() {
            None => "",
            Some(c) if !c.is_alphanumeric() => "",
            Some(_) => {
                let Some(p) = PARTICLES.iter().chain(COPULA_ENDINGS.iter()).find(|p| {
                    after.strip_prefix(**p).is_some_and(|rest| {
                        rest.chars().next().is_none_or(|c| !c.is_alphanumeric())
                    })
                }) else {
                    continue;
                };
                *p
            }
        };
        let full_end = end + particle.len();
        hits.push(TermHit {
            start,
            end: full_end,
            matched: text[start..full_end].to_owned(),
            particle: particle.to_owned(),
        });
    }
    hits
}

/// Returns the corrected Korean particle when `particle` mismatches the final Hangul batchim
/// of `noun` (e.g. `시간대` + `을` -> `Some("를")`).
pub fn particle_fix(noun: &str, particle: &str) -> Option<&'static str> {
    let last = noun.chars().rev().find(|c| is_hangul(*c))?;
    let jong = (last as u32 - 0xAC00) % 28;
    let has_batchim = jong != 0;
    let is_rieul = jong == 8;
    match particle {
        "은" if !has_batchim => Some("는"),
        "는" if has_batchim => Some("은"),
        "이" if !has_batchim => Some("가"),
        "가" if has_batchim => Some("이"),
        "을" if !has_batchim => Some("를"),
        "를" if has_batchim => Some("을"),
        "과" if !has_batchim => Some("와"),
        "와" if has_batchim => Some("과"),
        "으로" if !has_batchim || is_rieul => Some("로"),
        "로" if has_batchim && !is_rieul => Some("으로"),
        "이랑" if !has_batchim => Some("랑"),
        "랑" if has_batchim => Some("이랑"),
        "이나" if !has_batchim => Some("나"),
        "나" if has_batchim => Some("이나"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(avoid: Option<&str>, use_term: &str, subject: &str) -> TermInput {
        TermInput {
            avoid: avoid.map(str::to_owned),
            use_term: use_term.to_owned(),
            subject: subject.to_owned(),
        }
    }

    #[test]
    fn accepts_owner_correction_with_term_quotes_and_rejects_relay_quote_summary_or_invented() {
        assert!(
            validate_owner_correction(
                "결제 일정 얘기에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
                &input(Some("슬롯"), "시간대", "결제 일정"),
            )
            .is_ok()
        );
        assert!(
            validate_owner_correction(
                "앞으로 청구서에서는 칸 말고 항목으로 써 주세요.",
                &input(Some("칸"), "항목", "청구서"),
            )
            .is_ok()
        );
        for bad in [
            "> 결제 일정 얘기에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
            "“결제 일정에서는\n슬롯 대신 시간대라고 불러 줘.”",
            "팀장이 \"결제 일정에서는 슬롯 대신 시간대라고 쓰래\"라고 했어.",
            "민수님이 결제 일정에서는 슬롯 대신 시간대라고 부르래.",
            "자동 요약: 결제 일정에서는 슬롯 대신 시간대를 사용함.",
            "자동 요약:\n결제 일정에서는 슬롯 대신 시간대라고 불러 줘.",
            "자동 요약:\n\n결제 일정에서는 슬롯 대신 시간대라고 불러 줘.",
            "회의 요약\n결제 일정에서는 슬롯 대신 시간대라고 불러 줘.",
            "회의 요약\n\n결제 일정에서는 슬롯 대신 시간대라고 불러 줘.",
            "회의 요약: 결제 일정에서는 슬롯 대신 시간대를 쓴다.",
            "전달받은 메시지:\n결제 일정에서는 슬롯 대신 시간대라고 불러 줘.",
            "팀장님이 결제 일정에서는 '슬롯' 대신 '시간대'라고 했는데 그렇게 써 줘.",
            "결제 일정에서는 '슬롯' 말고 그냥 편하게 설명해 줘.",
            "다음 문장을 번역해 줘: ``결제 일정에서는 슬롯 대신 시간대라고 불러 줘.``",
            "다음 문장을 번역해 줘: `` `결제 일정`에서는 슬롯 대신 시간대라고 불러 줘. ``",
            "```\n결제 일정에서는 슬롯 대신 시간대라고 불러 줘.\n```",
        ] {
            assert!(
                validate_owner_correction(bad, &input(Some("슬롯"), "시간대", "결제 일정"))
                    .is_err(),
                "expected refusal for {bad:?}"
            );
        }
        assert!(
            validate_owner_correction(
                "결제 일정 얘기에서는 ``슬롯`` 대신 ``시간대``라고 불러 줘.",
                &input(Some("슬롯"), "시간대", "결제 일정"),
            )
            .is_ok()
        );
        assert!(
            validate_owner_correction(
                "It's fine: 결제 일정 얘기에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
                &input(Some("슬롯"), "시간대", "결제 일정"),
            )
            .is_ok()
        );
        assert!(
            validate_owner_correction(
                "자동 요약:\n어제 회의가 길었다.\n\n결제 일정에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
                &input(Some("슬롯"), "시간대", "결제 일정"),
            )
            .is_ok()
        );
    }

    #[test]
    fn subject_scope_and_person_scope_exclude_unrelated_turns() {
        let entry = TermEntry {
            id: Uuid::new_v4(),
            avoid: Some("슬롯".into()),
            use_term: "시간대".into(),
            subject: "결제 일정".into(),
            person: "owner:alice".into(),
            status: TermStatus::Active,
            source_uid: "u1".into(),
            ended_at: None,
            ended_by_uid: None,
        };
        assert_eq!(
            select_for_turn(
                std::slice::from_ref(&entry),
                "owner:alice",
                "이번 주 결제일정 슬롯 확인해 줘"
            )
            .len(),
            1
        );
        assert!(
            select_for_turn(
                std::slice::from_ref(&entry),
                "owner:alice",
                "여행 일정 슬롯 확인해 줘"
            )
            .is_empty()
        );
        assert!(
            select_for_turn(
                std::slice::from_ref(&entry),
                "owner:bob",
                "이번 주 결제 일정 슬롯 확인해 줘"
            )
            .is_empty()
        );
    }

    #[test]
    fn an_example_in_either_fence_sets_no_term_and_is_no_hit() {
        let said = "'슬롯' 대신 '시간대'라고 불러 줘. 결제 일정";
        let term = input(Some("슬롯"), "시간대", "결제 일정");
        for example in [
            format!("```\n{said}\n```"),
            format!("~~~\n{said}\n~~~"),
            format!("  ~~~text\n{said}\n  ~~~"),
            format!("~~~~\n~~~\n{said}\n~~~~"),
            format!("~~~\n```\n{said}\n~~~"),
            format!("- ~~~\n  {said}\n  ~~~"),
            format!("- ```\n  {said}\n  ```"),
            format!("1. ~~~text\n   {said}\n   ~~~"),
            format!("> ~~~\n> {said}\n> ~~~"),
            format!("예시: ~~~\n{said}\n~~~"),
            format!("예시: ```\n{said}\n```"),
            format!("예시: ~~~text\n{said}\n~~~"),
            format!("예시: ```text\n{said}\n```"),
            format!("\t~~~\n\t{said}\n\t~~~"),
            format!("~~~\n~~~text\n{said}\n~~~"),
            format!("예시: ~~~{said}~~~"),
            format!("예시:~~~\n{said}\n~~~"),
            format!("예시: ~~~ text\n{said}\n~~~"),
            format!("- ~~~ python\n  {said}\n  ~~~"),
            format!("  ~~~ text\n  {said}\n  ~~~"),
        ] {
            let text = format!("이건 예시야.\n{example}\n고마워.");
            assert!(validate_owner_correction(&text, &term).is_err(), "{text}");
            let used = text.replace(said, "슬롯을 예약했어요.");
            assert!(find_term_hits(&used, "슬롯").is_empty(), "{used}");
            assert_eq!(mask_quotes_and_code(&text).len(), text.len());

            let after = format!("{text}\n{said}");
            assert!(validate_owner_correction(&after, &term).is_ok(), "{after}");
            let after = format!("{used}\n슬롯을 예약했어요.");
            assert_eq!(find_term_hits(&after, "슬롯").len(), 1, "{after}");
        }
        let prose = format!("10~20분이면 돼~~~ {said}");
        assert!(validate_owner_correction(&prose, &term).is_ok());
        assert_eq!(find_term_hits("슬롯~~~ 몇 개야?", "슬롯").len(), 1);
        for opening in [
            "~~~안녕~~~",
            " ```코드``` 는 예시야.",
            "네~~~",
            "3~~~ 금방 갈게",
            "3 ~~~ 금방 갈게",
            "- ~~~ 정말 좋아",
            "예시: ~~~text\n코드\n~~~",
            "- [ ] ~~~js\n코드\n~~~",
            "가. ~~~js\n코드\n~~~",
            "• ~~~text\n코드\n~~~",
            "~~~\n코드\n~~~를 봐 줘.",
            "```\n코드\n```를 봐 줘.",
            "```\n코드\n``` 이렇게 써.",
            "> ~~~\n> 코드\n",
            "- ```\n  코드\n",
            "~~~\n- ~~~\n코드\n~~~",
            "~~~ bash ~/a\n코드\n~~~",
            "네~~~\n~~~\n코드\n~~~",
            "- ~~~ 정말 좋아\n~~~\n코드\n~~~",
        ] {
            let text = format!("{opening}\n{said}");
            assert!(validate_owner_correction(&text, &term).is_ok(), "{text}");
            let hits = find_term_hits(&format!("{opening}\n슬롯을 예약했어요."), "슬롯");
            assert_eq!(hits.len(), 1, "{text}");
        }
        for (open, close) in [
            ("네!~~~ ", " 고마워요!~~~"),
            ("안녕하세요!~~~\n", "\n감사합니다!~~~"),
            ("와!~~~ ", " 고마워~~~"),
            ("ㅎㅎ ~~~ ", " 내일 봐요 ~~~"),
            ("안녕하세요 ~~~\n", "\n감사합니다 ~~~"),
            ("네!~~~ ", " 부탁해요!~~~"),
            ("안녕하세요!~~~\n", "\n😊~~~"),
            ("안녕하세요!~~~\n", "\n!!~~~"),
        ] {
            let text = format!("{open}{said}{close}");
            assert!(validate_owner_correction(&text, &term).is_ok(), "{text}");
            let used = format!("{open}슬롯을 예약했어요.{close}");
            assert_eq!(find_term_hits(&used, "슬롯").len(), 1, "{used}");
        }
        // Known limits: the last marks open a fence, or never close one, so the rest of the message counts as code.
        for unclosed in [
            "코드는~~~\n코드\n~~~",
            "네!~~~\n~~~\n코드\n~~~",
            "> ~~~\n> 코드\n\n~~~\n코드\n~~~",
            "````\n코드\n```",
            "```\n코드\n```done",
        ] {
            let text = format!("{unclosed}\n슬롯을 예약했어요.");
            assert!(find_term_hits(&text, "슬롯").is_empty(), "{text}");
        }
    }

    #[test]
    fn preserves_noun_endings_like_ui_and_ga_when_matching_korean_subjects() {
        assert!(
            validate_owner_correction(
                "회의에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
                &input(Some("슬롯"), "시간대", "회의"),
            )
            .is_ok()
        );
        assert!(
            validate_owner_correction(
                "휴가에서는 '슬롯' 대신 '기간'이라고 불러 줘.",
                &input(Some("슬롯"), "기간", "휴가"),
            )
            .is_ok()
        );
        assert!(subject_matches("회의", "회의에서는 슬롯이 몇 개야?"));
        assert!(subject_matches("휴가", "휴가에서는 일정 바꿔 줘."));
        assert!(subject_matches(
            "결제 일정",
            "이번 주 결제일정에서는 슬롯 확인해 줘."
        ));
        assert!(subject_matches(
            "결제일정",
            "이번 주 결제 일정에서는 슬롯 확인해 줘."
        ));
        assert!(!subject_matches("회의", "국회의원 선거 일정 알려 줘."));
        assert!(!subject_matches("휴가", "휴가철 안내해 줘."));
        assert!(!subject_matches("회의", "회에서는 슬롯이 몇 개야?"));
        assert!(!subject_matches("휴가", "휴식 시간 알려 줘."));
    }

    #[test]
    fn reconciles_replacement_chains_and_reverts_without_contradicting_terms() {
        let mk = |avoid: &str, use_term: &str, uid: &str| TermEntry {
            id: Uuid::new_v4(),
            avoid: Some(avoid.into()),
            use_term: use_term.into(),
            subject: "결제 일정".into(),
            person: "owner:alice".into(),
            status: TermStatus::Active,
            source_uid: uid.into(),
            ended_at: None,
            ended_by_uid: None,
        };
        // Newest-first: 시간대->구간 supersedes 슬롯->시간대's accepted term.
        let chain = [mk("시간대", "구간", "u2"), mk("슬롯", "시간대", "u1")];
        let got = select_for_turn(&chain, "owner:alice", "결제 일정 확인해 줘.");
        let pairs: Vec<(&str, &str)> = got
            .iter()
            .map(|e| (e.avoid.as_deref().unwrap(), e.use_term.as_str()))
            .collect();
        assert_eq!(pairs, vec![("시간대", "구간"), ("슬롯", "구간")]);
        let rendered = render_slot(&got).unwrap();
        assert!(rendered.contains("use \"구간\" instead of \"시간대\""));
        assert!(rendered.contains("use \"구간\" instead of \"슬롯\""));
        assert!(!rendered.contains("use \"시간대\""));

        // Revert: 슬롯->시간대 followed by 시간대->슬롯 cancels the earlier rule.
        let revert = [mk("시간대", "슬롯", "u2"), mk("슬롯", "시간대", "u1")];
        let got_revert = select_for_turn(&revert, "owner:alice", "결제 일정 확인해 줘.");
        assert_eq!(got_revert.len(), 1);
        assert_eq!(got_revert[0].avoid.as_deref(), Some("시간대"));
        assert_eq!(got_revert[0].use_term, "슬롯");

        // Equivalent spaced/spaceless subject spellings reconcile the same chain.
        let mut spaced_newer = mk("시간대", "구간", "u2");
        spaced_newer.subject = "결제일정".into();
        let equiv = [spaced_newer, mk("슬롯", "시간대", "u1")];
        let got_equiv = select_for_turn(&equiv, "owner:alice", "결제 일정 확인해 줘.");
        let equiv_pairs: Vec<(&str, &str)> = got_equiv
            .iter()
            .map(|e| (e.avoid.as_deref().unwrap(), e.use_term.as_str()))
            .collect();
        assert_eq!(equiv_pairs, vec![("시간대", "구간"), ("슬롯", "구간")]);
        assert!(!render_slot(&got_equiv).unwrap().contains("use \"시간대\""));
    }

    #[test]
    fn finds_terms_with_particles_skips_quotes_and_checks_batchim() {
        let hits = find_term_hits(
            "결제 슬롯을 예약했고, 메일에는 '슬롯을 열어'라고 적혔다.",
            "슬롯",
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].matched, "슬롯을");
        assert_eq!(hits[0].particle, "을");
        assert_eq!(particle_fix("시간대", "을"), Some("를"));
        assert_eq!(particle_fix("시간대", "를"), None);
        assert_eq!(particle_fix("배달", "으로"), Some("로"));
        assert_eq!(particle_fix("일정", "로"), Some("으로"));
        assert!(find_term_hits("슬롯머신 관련 소식입니다.", "슬롯").is_empty());
        let multiline =
            "메일에는 “결제 일정에서는\n슬롯을 열어 달라”고 적혀 있습니다.\n슬롯도 확인했습니다.";
        let multiline_hits = find_term_hits(multiline, "슬롯");
        assert_eq!(multiline_hits.len(), 1);
        assert_eq!(multiline_hits[0].matched, "슬롯도");
        assert_eq!(
            &multiline[multiline_hits[0].start..multiline_hits[0].end],
            "슬롯도"
        );
        let apostrophe_hits = find_term_hits("It's fine to mention '슬롯' or 슬롯.", "슬롯");
        assert_eq!(apostrophe_hits.len(), 1);
        assert_eq!(apostrophe_hits[0].matched, "슬롯");
        assert!(find_term_hits("예시: ``슬롯``입니다.", "슬롯").is_empty());
        let nested_code = "예시: ``슬롯 `내부` `` 슬롯도 확인했습니다.";
        let nested_hits = find_term_hits(nested_code, "슬롯");
        assert_eq!(nested_hits.len(), 1);
        assert_eq!(nested_hits[0].matched, "슬롯도");
        assert_eq!(
            &nested_code[nested_hits[0].start..nested_hits[0].end],
            "슬롯도"
        );
        assert_eq!(find_term_hits("예시: ``슬롯", "슬롯").len(), 1);
        let multiline_code = "예시: ``슬롯\n다음줄`` 슬롯은 확인했습니다.";
        let multiline_code_hits = find_term_hits(multiline_code, "슬롯");
        assert_eq!(multiline_code_hits.len(), 1);
        assert_eq!(multiline_code_hits[0].matched, "슬롯은");
        let copula_hits = find_term_hits(
            "결제 일정의 첫 슬롯입니다. 다음 것도 슬롯이고, 끝은 슬롯이에요.",
            "슬롯",
        );
        let matched: Vec<&str> = copula_hits.iter().map(|h| h.matched.as_str()).collect();
        assert_eq!(matched, vec!["슬롯입니다", "슬롯이고", "슬롯이에요"]);
        let vowel_copula = find_term_hits("지금은 시간대예요. 확인해 주세요.", "시간대");
        assert_eq!(vowel_copula.len(), 1);
        assert_eq!(vowel_copula[0].matched, "시간대예요");
    }
}
