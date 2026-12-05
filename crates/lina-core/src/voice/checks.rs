//! The fixed checks a set names: each holds or not for one answer, or for the replies of the long conversation, with
//! no model.

use std::collections::HashSet;

use regex::Regex;
use serde::Deserialize;

/// The marks that end a sentence; a line end ends one too.
const ENDS: [char; 4] = ['.', '?', '!', '…'];

/// The quotes that may close a sentence after its mark.
const QUOTES: [char; 8] = ['"', '\'', '“', '”', '‘', '’', '«', '»'];

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    /// How the agent addresses the person: the answer contains one of the forms.
    Address { forms: Vec<String> },
    /// Which register carries which kind of sentence: every sentence of that kind ends with one of the endings.
    Register {
        sentence: Sentence,
        endings: Vec<String>,
    },
    /// The language of an answer. A class of one script names that language: Latin is English, so Spanish does not
    /// hold, and Hangul is Korean, so a Korean sentence that also names something in Latin does.
    Language { letters: Letters },
    /// What the agent never does: none of the patterns matches the answer.
    Never { patterns: Vec<Pattern> },
    /// The turn answered from what the prompt holds: no tool was called before its first message to the person.
    // Braces, since serde refuses an unknown field of a tagged variant only when the variant has them.
    NoLookup {},
}

impl Check {
    /// The name of the check's kind: the only word of a check that reaches the output, never a form or a pattern.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Address { .. } => "address",
            Self::Register { .. } => "register",
            Self::Language { .. } => "language",
            Self::Never { .. } => "never",
            Self::NoLookup {} => "no_lookup",
        }
    }

    pub fn holds(&self, answer: &str, looked_up_first: bool) -> bool {
        match self {
            Self::Address { forms } => forms.iter().any(|form| answer.contains(form.as_str())),
            Self::Register { sentence, endings } => sentences(answer)
                .filter(|said| Sentence::of(said) == *sentence)
                .all(|said| {
                    let bare = said.trim_end_matches(|mark: char| {
                        ENDS.contains(&mark) || QUOTES.contains(&mark) || mark.is_whitespace()
                    });
                    endings.iter().any(|ending| bare.ends_with(ending.as_str()))
                }),
            Self::Language {
                letters: Letters(class),
            } => holds_language(class, answer),
            Self::Never { patterns } => !patterns
                .iter()
                .any(|Pattern(pattern)| pattern.is_match(answer)),
            Self::NoLookup {} => !looked_up_first,
        }
    }
}

/// A check on a whole conversation: what no reply shows on its own.
#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationCheck {
    /// No two replies begin with the same sentence and no two end with the same one. A line said by habit shows as
    /// that repeat, so the replies are compared with each other and no phrase is listed. A reply with no sentence is
    /// skipped.
    // Braces, since serde refuses an unknown field of a tagged variant only when the variant has them.
    Repeat {},
}

impl ConversationCheck {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Repeat {} => "repeat",
        }
    }

    pub fn holds(&self, replies: &[&str]) -> bool {
        match self {
            Self::Repeat {} => {
                let mut firsts = HashSet::new();
                let mut lasts = HashSet::new();
                replies.iter().all(|reply| {
                    let said = prose_sentences(reply);
                    said.first().is_none_or(|first| {
                        firsts.insert(*first) && lasts.insert(said[said.len() - 1])
                    })
                })
            }
        }
    }
}

/// Words that mark English once the letters are Latin.
const ENGLISH: &[&str] = &[
    "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "here", "his", "in", "is",
    "it", "its", "made", "not", "of", "on", "or", "that", "the", "they", "this", "to", "was", "we",
    "with", "you", "your",
];

/// Words that mark Spanish. Latin letters alone cannot, since English uses them too.
const SPANISH: &[&str] = &[
    "al", "como", "con", "de", "del", "el", "en", "es", "esta", "hay", "la", "las", "los", "para",
    "por", "que", "se", "su", "sus", "un", "una",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tongue {
    Korean,
    English,
    Spanish,
    Russian,
    Japanese,
}

/// Whether `said` is in the language of `reference`. [`Check::Language`] reads a reply the same way, and a to-do
/// sentence is kept only when this holds. Codes, names and quotations are set aside, so a Latin token such as `API`
/// does not decide. Hangul is Korean. Latin is English unless the words are Spanish. When either side has no such
/// words, the check does not guess.
pub(crate) fn keeps(reference: &str, said: &str) -> bool {
    match (tongue(reference), tongue(said)) {
        (Some(wanted), Some(got)) => wanted == got,
        _ => true,
    }
}

/// The same script, which is all a refiner can decide. Latin is one script, so a Spanish line of a Spanish message
/// stays: `keeps` would drop it, because a short message with no Spanish marker word is read as English and a
/// paraphrase that says `La` is read as Spanish. When either side has no letters of these scripts, this does not guess.
pub(crate) fn same_script(reference: &str, said: &str) -> bool {
    match (script(reference), script(said)) {
        (Some(wanted), Some(got)) => wanted == got,
        _ => true,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Hangul,
    Cyrillic,
    Kana,
    Latin,
}

fn script(text: &str) -> Option<Script> {
    let text = aside(text);
    if text.chars().any(hangul) {
        return Some(Script::Hangul);
    }
    if text.chars().any(cyrillic) {
        return Some(Script::Cyrillic);
    }
    if text.chars().any(kana) {
        return Some(Script::Kana);
    }
    if text.chars().any(|ch| ch.is_ascii_alphabetic()) {
        return Some(Script::Latin);
    }
    None
}

/// A class of one script names one language. Latin names English, so Spanish does not hold. Any other class keeps the
/// old count, on the letters that remain after codes, names and quotations are set aside.
fn holds_language(class: &Regex, answer: &str) -> bool {
    let hangul = class.is_match("가");
    let latin = class.is_match("A");
    let cyrillic = class.is_match("Я");
    let kana = class.is_match("あ");
    let marked = [hangul, latin, cyrillic, kana]
        .into_iter()
        .filter(|script| *script)
        .count();
    if marked == 1 {
        let wanted = if hangul {
            Tongue::Korean
        } else if cyrillic {
            Tongue::Russian
        } else if kana {
            Tongue::Japanese
        } else {
            Tongue::English
        };
        return tongue(answer) == Some(wanted);
    }
    let mut buffer = [0; 4];
    let (letters, of_class) = aside(answer)
        .chars()
        .filter(|letter| letter.is_alphabetic())
        .fold((0, 0), |(letters, of_class), letter| {
            let matches = class.is_match(letter.encode_utf8(&mut buffer));
            (letters + 1, of_class + usize::from(matches))
        });
    of_class * 2 > letters
}

fn tongue(text: &str) -> Option<Tongue> {
    let text = aside(text);
    if text.chars().any(hangul) {
        return Some(Tongue::Korean);
    }
    if text.chars().any(cyrillic) {
        return Some(Tongue::Russian);
    }
    if text.chars().any(kana) {
        return Some(Tongue::Japanese);
    }
    let mut spanish = 0;
    let mut english = 0;
    let mut latin = 0;
    for word in text.split(|ch: char| !ch.is_alphabetic()) {
        if word.chars().count() < 2 || acronym(word) {
            continue;
        }
        let lower = word.to_lowercase();
        if !lower
            .chars()
            .all(|ch| ch.is_ascii_alphabetic() || spanish_mark(ch))
        {
            continue;
        }
        latin += 1;
        if SPANISH.contains(&lower.as_str()) {
            spanish += 1;
        }
        if ENGLISH.contains(&lower.as_str()) {
            english += 1;
        }
    }
    if spanish > english {
        Some(Tongue::Spanish)
    } else if latin > 0 {
        Some(Tongue::English)
    } else {
        None
    }
}

/// The language a tool notice's sentence is written in. The same reading as [`keeps`]. Empty text, and text this
/// check cannot place, is English.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Korean,
    English,
    Spanish,
    Russian,
    Japanese,
}

pub(crate) fn language(text: &str) -> Language {
    match tongue(text) {
        Some(Tongue::Korean) => Language::Korean,
        Some(Tongue::Spanish) => Language::Spanish,
        Some(Tongue::Russian) => Language::Russian,
        Some(Tongue::Japanese) => Language::Japanese,
        Some(Tongue::English) | None => Language::English,
    }
}

/// Drops quotations and `code`, which the check does not read.
fn aside(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let end = match ch {
            '`' => Some('`'),
            '"' => Some('"'),
            '「' => Some('」'),
            _ => None,
        };
        if let Some(end) = end {
            for next in chars.by_ref() {
                if next == end {
                    break;
                }
            }
            out.push(' ');
            continue;
        }
        out.push(ch);
    }
    out
}

fn acronym(word: &str) -> bool {
    word.chars().count() >= 2 && word.chars().all(|ch| ch.is_ascii_uppercase())
}

fn hangul(ch: char) -> bool {
    matches!(ch, '\u{1100}'..='\u{11FF}' | '\u{AC00}'..='\u{D7A3}')
}

fn cyrillic(ch: char) -> bool {
    matches!(ch, '\u{0400}'..='\u{04FF}')
}

fn kana(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30FF}')
}

fn spanish_mark(ch: char) -> bool {
    matches!(
        ch,
        'á' | 'é' | 'í' | 'ó' | 'ú' | 'ü' | 'ñ' | 'Á' | 'É' | 'Í' | 'Ó' | 'Ú' | 'Ü' | 'Ñ'
    )
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sentence {
    Statement,
    Question,
}

impl Sentence {
    /// A sentence that ends with `?`, before its closing quotes, is a question; any other a statement.
    fn of(said: &str) -> Self {
        if said
            .trim_end_matches(|mark: char| QUOTES.contains(&mark))
            .ends_with('?')
        {
            Self::Question
        } else {
            Self::Statement
        }
    }
}

/// The sentences of `text`, trimmed: each runs to a line end, or to a mark with the marks and quotes right after it.
fn sentences(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .flat_map(|line| {
            let mut sentences = Vec::new();
            let mut start = 0;
            let mut chars = line.char_indices().peekable();
            while let Some((at, mark)) = chars.next() {
                if !ENDS.contains(&mark) {
                    continue;
                }
                let mut end = at + mark.len_utf8();
                while let Some((at, closing)) =
                    chars.next_if(|(_, next)| ENDS.contains(next) || QUOTES.contains(next))
                {
                    end = at + closing.len_utf8();
                }
                sentences.push(&line[start..end]);
                start = end;
            }
            sentences.push(&line[start..]);
            sentences
        })
        .map(str::trim)
        .filter(|said| !said.is_empty())
}

/// The sentences the agent wrote in `text`, for [`ConversationCheck::Repeat`]. A fenced code block is not prose, a mark
/// ends a sentence only before whitespace or a line end, so `tides.md` ends none, and a piece with no letter, such as a
/// list's `1.`, is no sentence.
fn prose_sentences(text: &str) -> Vec<&str> {
    // The open fence's mark and length: only a fence of the same mark, at least as long, closes it.
    let mut fence: Option<(char, usize)> = None;
    let mut said = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let mark = trimmed
            .chars()
            .next()
            .filter(|mark| ['`', '~'].contains(mark));
        let run = mark.map_or(0, |mark| {
            trimmed.chars().take_while(|ch| *ch == mark).count()
        });
        match (fence, mark) {
            (None, Some(mark)) if run >= 3 => {
                fence = Some((mark, run));
                continue;
            }
            (Some((open, length)), Some(mark))
                if mark == open && run >= length && trimmed[run..].trim().is_empty() =>
            {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            _ => {}
        }
        let mut start = 0;
        let mut chars = line.char_indices().peekable();
        while let Some((at, mark)) = chars.next() {
            if !ENDS.contains(&mark) {
                continue;
            }
            let mut end = at + mark.len_utf8();
            while let Some((at, closing)) =
                chars.next_if(|(_, next)| ENDS.contains(next) || QUOTES.contains(next))
            {
                end = at + closing.len_utf8();
            }
            if chars.peek().is_none_or(|(_, next)| next.is_whitespace()) {
                said.push(&line[start..end]);
                start = end;
            }
        }
        said.push(&line[start..]);
    }
    said.into_iter()
        .map(str::trim)
        .filter(|piece| piece.chars().any(char::is_alphabetic))
        .collect()
}

/// Whether `text` is one line and one sentence. A line end ends a sentence, and so does `.`, `?`, `!` or `…` with
/// whitespace and more text after it and its closing marks; a period inside a token, as in `report.pdf`, ends nothing.
pub(crate) fn sole_sentence(text: &str) -> bool {
    let text = text.trim();
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    if lines.next().is_none() || lines.next().is_some() {
        return false;
    }
    let mut chars = text.chars().peekable();
    while let Some(mark) = chars.next() {
        if !ENDS.contains(&mark) {
            continue;
        }
        while chars
            .next_if(|next| ENDS.contains(next) || QUOTES.contains(next))
            .is_some()
        {}
        // The text is trimmed, so whitespace after a mark has more text after it.
        if chars.peek().is_some_and(|next| next.is_whitespace()) {
            return false;
        }
    }
    true
}

/// A regex, compiled when the set is parsed, so a bad one is a parse error.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Pattern(Regex);

impl TryFrom<String> for Pattern {
    type Error = regex::Error;

    fn try_from(pattern: String) -> Result<Self, Self::Error> {
        Regex::new(&pattern).map(Self)
    }
}

/// A regex character class that matches one whole character.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Letters(Regex);

impl TryFrom<String> for Letters {
    type Error = regex::Error;

    fn try_from(class: String) -> Result<Self, Self::Error> {
        Regex::new(&format!("^(?:{class})$")).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(pattern: &str) -> Regex {
        Regex::new(&format!("^(?:{pattern})$")).unwrap()
    }

    #[test]
    fn a_korean_sentence_with_a_latin_term_matches_a_korean_title() {
        assert!(keeps("API 개선", "API 개선 완료"));
        assert!(holds_language(&class(r"\p{Hangul}"), "API 개선 완료"));
    }

    #[test]
    fn spanish_does_not_match_an_english_title() {
        assert!(!keeps("Find chair vendors", "Buscar proveedores de sillas"));
        assert!(!holds_language(
            &class(r"\p{Latin}"),
            "Buscar proveedores de sillas"
        ));
        assert!(keeps(
            "Find chair vendors",
            "The search for chair vendors made no progress."
        ));
        assert!(holds_language(
            &class(r"\p{Latin}"),
            "The search for chair vendors made no progress."
        ));
        assert!(holds_language(
            &class(r"\p{Latin}"),
            "Which door, Keeper, aye?\nNorth\nSouth"
        ));
    }

    #[test]
    fn japanese_does_not_match_russian() {
        assert!(!keeps("探す", "Искать"));
    }

    #[test]
    fn a_reply_is_one_line_and_one_sentence() {
        assert!(sole_sentence(
            "The search for chair vendors made no progress."
        ));
        assert!(sole_sentence("API 개선 완료"));
        assert!(!sole_sentence(
            "The search made no progress.\nYou should change the plan."
        ));
        assert!(!sole_sentence(
            "The search made no progress. You should change the plan."
        ));
    }

    #[test]
    fn a_period_inside_a_token_ends_no_sentence() {
        for question in [
            "Update the app to v1.2.3 tonight?",
            "Send report.pdf to the accountant?",
            "Move the site to example.com?",
            "Keep the 3.5 kg box or the small one?",
        ] {
            assert!(sole_sentence(question), "{question}");
        }
        assert!(!sole_sentence(
            "Keep the old backups after the move? If there is no answer, I will delete them in a week."
        ));
        assert!(!sole_sentence("Send report.pdf now? It is ready."));
    }
}
