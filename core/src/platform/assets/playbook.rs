//! The methods and targets a request is sorted by (lina#522, lina#537): the table in `toolbox/workflows/index.yaml` and
//! the part files beside it, compiled in. A conversation turn reads a pair's whole parts, a goal only their criteria.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::voice::checks::Language;

/// Embedded, never read from the home: a file written at runtime cannot change a part.
const SOURCE: &str = include_str!("../../../../toolbox/workflows/index.yaml");

/// `(key, file text)` of each part file, by key.
const HOW: &[(&str, &str)] = &include!(concat!(env!("OUT_DIR"), "/how_parts.rs"));
const WHAT: &[(&str, &str)] = &include!(concat!(env!("OUT_DIR"), "/what_parts.rs"));

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    pub how: Vec<How>,
    pub what: Vec<What>,
    pub rules: Vec<String>,
}

/// A method: what the person wants done, whatever it is done to.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct How {
    pub key: String,
    pub when: String,
    /// By language code. `with` holds `{what}` where the target's piece goes.
    pub label: BTreeMap<String, Phrases>,
    #[serde(skip)]
    pub part: Part,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phrases {
    pub with: String,
    pub alone: String,
}

/// A target: what the method is done to.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct What {
    pub key: String,
    pub when: String,
    /// The piece a method's `with` phrase takes, by language code.
    pub label: BTreeMap<String, String>,
    #[serde(skip)]
    pub part: Part,
}

#[derive(Default)]
pub struct Part {
    /// The whole text, which a conversation turn reads.
    pub text: &'static str,
    /// The lines of it a goal plans and checks by: the rest are steps of a conversation turn (lina#1573).
    pub criteria: Vec<&'static str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Front {
    #[serde(rename = "sources")]
    _sources: Vec<String>,
    /// The numbers of the part's list items that are its `criteria`, from 1.
    goal: Vec<usize>,
}

/// The text of a list item, numbered or not.
fn list_item(line: &'static str) -> Option<&'static str> {
    line.strip_prefix("- ").or_else(|| {
        let (number, text) = line.split_once(". ")?;
        number.parse::<usize>().is_ok().then_some(text)
    })
}

fn part(folder: &str, parts: &'static [(&str, &'static str)], key: &str) -> Part {
    let (_, file) = parts
        .iter()
        .find(|(name, _)| *name == key)
        .unwrap_or_else(|| panic!("toolbox/workflows/{folder}/{key}.md is missing"));
    let (front, text) = file
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .unwrap_or_else(|| {
            panic!(
                "toolbox/workflows/{folder}/{key}.md starts with no front matter between --- lines"
            )
        });
    let front: Front = serde_norway::from_str(front)
        .unwrap_or_else(|error| panic!("toolbox/workflows/{folder}/{key}.md: {error}"));
    let items: Vec<&str> = text.lines().filter_map(list_item).collect();
    Part {
        text: text.trim(),
        criteria: front.goal.iter().map(|n| items[n - 1]).collect(),
    }
}

pub fn table() -> &'static Table {
    static TABLE: LazyLock<Table> = LazyLock::new(|| {
        let mut table: Table = serde_norway::from_str(SOURCE)
            .expect("toolbox/workflows/index.yaml holds the table of methods and targets");
        for how in &mut table.how {
            assert!(
                how.label.contains_key("en"),
                "method {} has no en label",
                how.key
            );
            how.part = part("how", HOW, &how.key);
        }
        for what in &mut table.what {
            assert!(
                what.label.contains_key("en"),
                "target {} has no en label",
                what.key
            );
            what.part = part("what", WHAT, &what.key);
        }
        table
    });
    &TABLE
}

/// The method and the target a request is sorted by. The two are chosen on their own, so any pair is one.
#[derive(Clone, Copy)]
pub struct Pair {
    pub how: &'static How,
    pub what: Option<&'static What>,
}

impl Pair {
    /// `None` when a key is not in the table.
    pub fn of(how: &str, what: Option<&str>) -> Option<Self> {
        let table = table();
        Some(Self {
            how: table.how.iter().find(|how_of| how_of.key == how)?,
            what: match what {
                Some(key) => Some(table.what.iter().find(|what_of| what_of.key == key)?),
                None => None,
            },
        })
    }

    /// The short phrase a client shows, in the person's language; one the table has no words for reads as English.
    pub fn label(&self, language: Language) -> String {
        let code = match language {
            Language::Korean => "ko",
            Language::English => "en",
            Language::Spanish => "es",
            Language::Russian => "ru",
            Language::Japanese => "ja",
        };
        let phrases = self.how.label.get(code).unwrap_or(&self.how.label["en"]);
        match self.what {
            Some(what) => {
                let piece = what.label.get(code).unwrap_or(&what.label["en"]);
                phrases.with.replace("{what}", piece)
            }
            None => phrases.alone.clone(),
        }
    }

    /// What the `kind` tool hands the agent: the target's part and the method's part, the turn's playbook. Each part
    /// opens with its own heading, so the two are told apart without one added here.
    pub fn playbook(&self) -> String {
        let target = self
            .what
            .map_or_else(String::new, |what| format!("{}\n\n", what.part.text));
        format!("[LINA playbook]\n\n{target}{}", self.how.part.text)
    }

    /// What a goal opened for the pair plans and checks by: the target's criteria, then the method's.
    pub fn criteria(&self) -> impl Iterator<Item = &'static str> {
        let target = self.what.map_or(&[][..], |what| &what.part.criteria);
        target.iter().chain(&self.how.part.criteria).copied()
    }

    pub fn json(&self) -> Value {
        json!({"how": self.how.key, "what": self.what.map(|what| &what.key)})
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use super::*;

    const PART_MAX: usize = 1_500;

    fn files(folder: &str) -> BTreeSet<String> {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../toolbox/workflows")
            .join(folder);
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
            .map(|path| path.file_stem().unwrap().to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn keys_are_unique_and_every_key_has_a_part_and_every_part_a_key() {
        let table = table();
        let how: BTreeSet<_> = table.how.iter().map(|how| how.key.clone()).collect();
        let what: BTreeSet<_> = table.what.iter().map(|what| what.key.clone()).collect();
        assert_eq!(how.len(), table.how.len());
        assert_eq!(what.len(), table.what.len());
        assert!(
            how.is_disjoint(&what),
            "a key names a method or a target, not both"
        );
        assert_eq!(how, files("how"));
        assert_eq!(what, files("what"));
        let parts = table
            .how
            .iter()
            .map(|how| (&how.key, &how.part))
            .chain(table.what.iter().map(|what| (&what.key, &what.part)));
        for (key, part) in parts {
            assert!(
                !part.text.is_empty(),
                "{key} has no text after its front matter"
            );
            assert!(
                part.text.chars().count() <= PART_MAX,
                "{key} is longer than {PART_MAX} characters"
            );
            assert!(!part.criteria.is_empty(), "{key} gives a goal no criteria");
        }
    }

    #[test]
    fn every_method_and_target_has_english_and_korean_words() {
        let table = table();
        for how in &table.how {
            for code in ["en", "ko"] {
                let phrases = &how.label[code];
                assert_eq!(
                    phrases.with.matches("{what}").count(),
                    1,
                    "{} {code}",
                    how.key
                );
                assert!(
                    !phrases.alone.is_empty() && !phrases.alone.contains("{what}"),
                    "{} {code}",
                    how.key
                );
            }
        }
        for what in &table.what {
            for code in ["en", "ko"] {
                assert!(!what.label[code].is_empty(), "{} {code}", what.key);
            }
        }
    }

    #[test]
    fn a_pair_is_built_from_keys_and_read_in_the_language_of_the_person() {
        let table = table();
        let (how, what) = (&table.how[0], &table.what[0]);
        assert!(Pair::of("not-a-method", None).is_none());
        assert!(Pair::of(&how.key, Some("not-a-target")).is_none());
        let pair = Pair::of(&how.key, Some(&what.key)).unwrap();
        assert_eq!(
            pair.label(Language::English),
            how.label["en"].with.replace("{what}", &what.label["en"])
        );
        assert_eq!(
            pair.label(Language::Korean),
            how.label["ko"].with.replace("{what}", &what.label["ko"])
        );
        // A language the table has no words for reads as English.
        assert_eq!(pair.label(Language::Russian), pair.label(Language::English));
        let alone = Pair::of(&how.key, None).unwrap();
        assert_eq!(alone.label(Language::Korean), how.label["ko"].alone);
    }
}
