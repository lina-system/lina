//! The fixed checks a set names: each holds or not for one answer, with no model.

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
    /// The language: more than half of the answer's alphabetic characters are of the class.
    Language { letters: Letters },
    /// What the agent never does: none of the patterns matches the answer.
    Never { patterns: Vec<Pattern> },
}

impl Check {
    /// The name of the check's kind: the only word of a check that reaches the output, never a form or a pattern.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Address { .. } => "address",
            Self::Register { .. } => "register",
            Self::Language { .. } => "language",
            Self::Never { .. } => "never",
        }
    }

    pub fn holds(&self, answer: &str) -> bool {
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
            } => {
                let mut buffer = [0; 4];
                let (letters, of_class) = answer
                    .chars()
                    .filter(|letter| letter.is_alphabetic())
                    .fold((0, 0), |(letters, of_class), letter| {
                        let matches = class.is_match(letter.encode_utf8(&mut buffer));
                        (letters + 1, of_class + usize::from(matches))
                    });
                of_class * 2 > letters
            }
            Self::Never { patterns } => !patterns
                .iter()
                .any(|Pattern(pattern)| pattern.is_match(answer)),
        }
    }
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
