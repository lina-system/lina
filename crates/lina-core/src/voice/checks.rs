//! The fixed checks a set names: each holds or not for one answer, with no model.

use regex::Regex;
use serde::Deserialize;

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

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sentence {
    Statement,
    Question,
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
