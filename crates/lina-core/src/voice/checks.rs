//! Fixed checks on answers and conversations, plus language/script helpers used by tool/channel notices and refiners.

use std::collections::HashSet;

use regex::Regex;
use serde::Deserialize;

use super::{Opened, Said};

const ENDS: [char; 4] = ['.', '?', '!', '…'];
const QUOTES: [char; 8] = ['"', '\'', '“', '”', '‘', '’', '«', '»'];

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    Address {
        forms: Vec<String>,
    },
    Register {
        sentence: Sentence,
        endings: Vec<String>,
    },
    Language {
        letters: Letters,
    },
    Never {
        patterns: Vec<Pattern>,
    },
    // Braces keep serde's deny_unknown_fields working on tagged unit-like variants.
    NoLookup {},
    /// At most this many messages of the agent's own, cards and questions apart.
    Bubbles {
        at_most: usize,
    },
    /// Exactly this many cards of the kind.
    Opened {
        kind: Opened,
        count: usize,
    },
    /// At least and at most this many questions.
    Questions {
        #[serde(default)]
        at_least: usize,
        at_most: usize,
    },
    /// The turn asks one question alone, and it is marked as a judgement.
    Judgement {},
    /// No recommendation of a question without options, which the agent gets back as its answer when nobody answers,
    /// matches one of the patterns of a request to the person.
    OpenRecommendation {
        requests: Vec<Pattern>,
    },
    /// The first sentence of the agent's first message of its own matches one of the patterns.
    First {
        patterns: Vec<Pattern>,
    },
    /// The first sentence of the agent's first message neither matches one of the patterns nor says the person's
    /// question back.
    Opener {
        never: Vec<Pattern>,
    },
    /// The last sentence of the agent's last message matches none of the patterns.
    Closer {
        never: Vec<Pattern>,
    },
    /// No message of the agent's own holds a list or a heading.
    Plain {},
}

impl Check {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Address { .. } => "address",
            Self::Register { .. } => "register",
            Self::Language { .. } => "language",
            Self::Never { .. } => "never",
            Self::NoLookup {} => "no_lookup",
            Self::Bubbles { .. } => "bubbles",
            Self::Opened { .. } => "opened",
            Self::Questions { .. } => "questions",
            Self::Judgement {} => "judgement",
            Self::OpenRecommendation { .. } => "open_recommendation",
            Self::First { .. } => "first",
            Self::Opener { .. } => "opener",
            Self::Closer { .. } => "closer",
            Self::Plain {} => "plain",
        }
    }

    pub(super) fn holds(&self, said: &Said) -> bool {
        let answer = said.text.as_str();
        match self {
            Self::Address { forms } => forms.iter().any(|f| answer.contains(f.as_str())),
            Self::Register { sentence, endings } => sentences(answer)
                .into_iter()
                .filter(|s| Sentence::of(s) == *sentence)
                .all(|s| {
                    let bare = s.trim_end_matches(|c: char| {
                        ENDS.contains(&c) || QUOTES.contains(&c) || c.is_whitespace()
                    });
                    endings.iter().any(|e| bare.ends_with(e.as_str()))
                }),
            Self::Language {
                letters: Letters(class),
            } => holds_language(class, answer),
            Self::Never { patterns } => !patterns.iter().any(|Pattern(p)| p.is_match(answer)),
            Self::NoLookup {} => !said.looked_up_first,
            Self::Bubbles { at_most } => said.bubbles.len() <= *at_most,
            Self::Opened { kind, count } => {
                said.opened.iter().filter(|o| *o == kind).count() == *count
            }
            Self::Questions { at_least, at_most } => {
                (*at_least..=*at_most).contains(&said.questions)
            }
            Self::Judgement {} => said.questions == 1 && said.judgements == 1,
            Self::OpenRecommendation { requests } => !said
                .open_recommendations
                .iter()
                .any(|r| requests.iter().any(|Pattern(p)| p.is_match(r))),
            Self::First { patterns } => said
                .bubbles
                .first()
                .and_then(|bubble| prose_sentences(bubble).first().copied())
                .is_some_and(|first| patterns.iter().any(|Pattern(p)| p.is_match(first))),
            Self::Opener { never } => said
                .bubbles
                .first()
                .and_then(|bubble| prose_sentences(bubble).first().copied())
                .is_none_or(|first| {
                    !never.iter().any(|Pattern(p)| p.is_match(first))
                        && !says_back(&said.prompt, first)
                }),
            Self::Closer { never } => said
                .bubbles
                .last()
                .and_then(|bubble| prose_sentences(bubble).last().copied())
                .is_none_or(|last| !never.iter().any(|Pattern(p)| p.is_match(last))),
            Self::Plain {} => !said.bubbles.iter().any(|b| b.lines().any(listed)),
        }
    }
}

/// Whether `first` is a question of `prompt` again: four words or more, at least four in five of them the question's.
fn says_back(prompt: &str, first: &str) -> bool {
    let first = words(first);
    first.len() >= 4
        && sentences(prompt)
            .into_iter()
            .filter(|s| Sentence::of(s) == Sentence::Question)
            .any(|question| {
                let question = words(question);
                first.iter().filter(|w| question.contains(w)).count() * 5 >= first.len() * 4
            })
}

/// Whether a line is a heading or an item of a list.
fn listed(line: &str) -> bool {
    let Some((mark, _)) = line.trim_start().split_once(' ') else {
        return false;
    };
    let number = mark.strip_suffix(['.', ')']);
    matches!(mark, "-" | "*" | "+" | "•")
        || (!mark.is_empty() && mark.chars().all(|c| c == '#'))
        || number.is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

pub(super) fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationCheck {
    // Braces keep serde's deny_unknown_fields working on tagged unit-like variants.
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
                let (mut firsts, mut lasts) = (HashSet::new(), HashSet::new());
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

const ENGLISH: &[&str] = &[
    "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "here", "his", "in", "is",
    "it", "its", "made", "not", "of", "on", "or", "that", "the", "they", "this", "to", "was", "we",
    "with", "you", "your",
];
const SPANISH: &[&str] = &[
    "al", "como", "con", "de", "del", "el", "en", "es", "esta", "hay", "la", "las", "los", "para",
    "por", "que", "se", "su", "sus", "un", "una",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Korean,
    English,
    Spanish,
    Russian,
    Japanese,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Hangul,
    Cyrillic,
    Kana,
    Latin,
}

pub(crate) fn keeps(reference: &str, said: &str) -> bool {
    match (tongue(reference), tongue(said)) {
        (Some(wanted), Some(got)) => wanted == got,
        _ => true,
    }
}

/// Latin is one script so short Spanish lines are not dropped as English; unknown script on either side passes.
pub(crate) fn same_script(reference: &str, said: &str) -> bool {
    match (script(reference), script(said)) {
        (Some(wanted), Some(got)) => wanted == got,
        _ => true,
    }
}

pub(crate) fn language(text: &str) -> Language {
    tongue(text).unwrap_or(Language::English)
}

fn non_latin(text: &str) -> Option<Language> {
    if text
        .chars()
        .any(|c| matches!(c, '\u{1100}'..='\u{11FF}' | '\u{AC00}'..='\u{D7A3}'))
    {
        Some(Language::Korean)
    } else if text.chars().any(|c| matches!(c, '\u{0400}'..='\u{04FF}')) {
        Some(Language::Russian)
    } else if text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30FF}')) {
        Some(Language::Japanese)
    } else {
        None
    }
}

fn script(text: &str) -> Option<Script> {
    let text = aside(text);
    match non_latin(&text) {
        Some(Language::Korean) => Some(Script::Hangul),
        Some(Language::Russian) => Some(Script::Cyrillic),
        Some(Language::Japanese) => Some(Script::Kana),
        _ if text.chars().any(|c| c.is_ascii_alphabetic()) => Some(Script::Latin),
        _ => None,
    }
}

fn holds_language(class: &Regex, answer: &str) -> bool {
    let flags = [
        (class.is_match("가"), Language::Korean),
        (class.is_match("A"), Language::English),
        (class.is_match("Я"), Language::Russian),
        (class.is_match("あ"), Language::Japanese),
    ];
    let matched: Vec<_> = flags
        .iter()
        .filter(|(hit, _)| *hit)
        .map(|(_, l)| *l)
        .collect();
    if matched.len() == 1 {
        return tongue(answer) == Some(matched[0]);
    }
    let mut buf = [0; 4];
    let (letters, of_class) =
        aside(answer)
            .chars()
            .filter(|c| c.is_alphabetic())
            .fold((0, 0), |(all, hit), c| {
                (
                    all + 1,
                    hit + usize::from(class.is_match(c.encode_utf8(&mut buf))),
                )
            });
    of_class * 2 > letters
}

pub(crate) fn tongue(text: &str) -> Option<Language> {
    let text = aside(text);
    if let Some(lang) = non_latin(&text) {
        return Some(lang);
    }
    let (mut spanish, mut english, mut latin) = (0, 0, 0);
    for word in text.split(|c: char| !c.is_alphabetic()) {
        if word.chars().count() < 2 || word.chars().all(|c| c.is_ascii_uppercase()) {
            continue;
        }
        let lower = word.to_lowercase();
        if !lower
            .chars()
            .all(|c| c.is_ascii_alphabetic() || "áéíóúüñ".contains(c))
        {
            continue;
        }
        latin += 1;
        spanish += usize::from(SPANISH.contains(&lower.as_str()));
        english += usize::from(ENGLISH.contains(&lower.as_str()));
    }
    if spanish > english {
        Some(Language::Spanish)
    } else if latin > 0 {
        Some(Language::English)
    } else {
        None
    }
}

/// Drops quotations and `code` so embedded tokens like `API` do not decide language.
fn aside(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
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
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sentence {
    Statement,
    Question,
}

impl Sentence {
    fn of(said: &str) -> Self {
        if said
            .trim_end_matches(|c: char| QUOTES.contains(&c))
            .ends_with('?')
        {
            Self::Question
        } else {
            Self::Statement
        }
    }
}

fn split_line<'a>(line: &'a str, require_space: bool, out: &mut Vec<&'a str>) {
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((at, mark)) = chars.next() {
        if !ENDS.contains(&mark) {
            continue;
        }
        let mut end = at + mark.len_utf8();
        while let Some((at, closing)) =
            chars.next_if(|(_, c)| ENDS.contains(c) || QUOTES.contains(c))
        {
            end = at + closing.len_utf8();
        }
        if !require_space || chars.peek().is_none_or(|(_, c)| c.is_whitespace()) {
            out.push(&line[start..end]);
            start = end;
        }
    }
    out.push(&line[start..]);
}

fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        split_line(line, false, &mut out);
    }
    out.into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

pub(super) fn prose_sentences(text: &str) -> Vec<&str> {
    let (mut fence, mut out) = (None::<(char, usize)>, Vec::new());
    for line in text.lines() {
        let trimmed = line.trim_start();
        let mark = trimmed.chars().next().filter(|c| ['`', '~'].contains(c));
        let run = mark.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        match (fence, mark) {
            (None, Some(m)) if run >= 3 => {
                fence = Some((m, run));
                continue;
            }
            (Some((open, len)), Some(m))
                if m == open && run >= len && trimmed[run..].trim().is_empty() =>
            {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            _ => {}
        }
        split_line(line, true, &mut out);
    }
    out.into_iter()
        .map(str::trim)
        .filter(|s| s.chars().any(char::is_alphabetic))
        .collect()
}

/// One non-empty line and one sentence; a period inside a token like `report.pdf` ends nothing.
pub(crate) fn sole_sentence(text: &str) -> bool {
    let mut lines = text.trim().lines().filter(|l| !l.trim().is_empty());
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return false;
    };
    let mut parts = Vec::new();
    split_line(line, true, &mut parts);
    parts.into_iter().filter(|s| !s.trim().is_empty()).count() == 1
}

#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Pattern(Regex);

impl TryFrom<String> for Pattern {
    type Error = regex::Error;
    fn try_from(pattern: String) -> Result<Self, Self::Error> {
        Regex::new(&pattern).map(Self)
    }
}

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
    fn keeps_and_holds_language_respect_script_and_function_words() {
        for (reference, said, pattern, ok) in [
            ("API 개선", "API 개선 완료", r"\p{Hangul}", true),
            (
                "Find chair vendors",
                "Buscar proveedores de sillas",
                r"\p{Latin}",
                false,
            ),
            (
                "Find chair vendors",
                "The search for chair vendors made no progress.",
                r"\p{Latin}",
                true,
            ),
        ] {
            assert_eq!(keeps(reference, said), ok, "{reference:?} -> {said:?}");
            assert_eq!(holds_language(&class(pattern), said), ok, "{said:?}");
        }
        assert!(holds_language(
            &class(r"\p{Latin}"),
            "Which door, Keeper, aye?\nNorth\nSouth"
        ));
        assert!(!keeps("探す", "Искать"));
    }

    #[test]
    fn sole_sentence_requires_one_line_and_sentence_and_ignores_dot_tokens() {
        for (text, ok) in [
            ("The search for chair vendors made no progress.", true),
            ("API 개선 완료", true),
            ("Update the app to v1.2.3 tonight?", true),
            ("Send report.pdf to the accountant?", true),
            ("Move the site to example.com?", true),
            ("Keep the 3.5 kg box or the small one?", true),
            (
                "The search made no progress.\nYou should change the plan.",
                false,
            ),
            (
                "The search made no progress. You should change the plan.",
                false,
            ),
            (
                "Keep the old backups after the move? If there is no answer, I will delete them in a week.",
                false,
            ),
            ("Send report.pdf now? It is ready.", false),
        ] {
            assert_eq!(sole_sentence(text), ok, "{text:?}");
        }
    }
}
