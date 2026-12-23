//! Official scenarios (lina#851): the reviewed definitions in `toolbox/scenarios/` (toolbox/scenarios/README.md), parsed
//! from the text the build holds. Nothing here reads a file, so a definition written at runtime is never one. A
//! definition promises a result and names the playbook and kits behind it; it approves nothing and runs nothing.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::kits::{self, Host, SpendLimit, Text, Write};
use super::playbook::Pair;
use crate::permissions::redact;

/// `(file name without .yaml, file text)` of each definition, by name.
const FILES: &[(&str, &str)] = &include!(concat!(env!("OUT_DIR"), "/scenarios.rs"));
const RETIRED: &str = include_str!("../../../../toolbox/scenarios/retired.txt");

/// The definitions of one release and the IDs no release may use again.
#[derive(Debug, Serialize)]
pub struct Catalog {
    scenarios: Vec<Scenario>,
    retired: BTreeSet<Id>,
}

/// Why [`Catalog::find`] has no definition to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    Retired,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub id: Id,
    /// Goes up with every change of the definition (scripts/ci/check_scenarios.py).
    pub version: NonZeroU32,
    pub category: Category,
    pub name: Words,
    pub summary: Words,
    pub search_words: SearchWords,
    /// What a run asks the person for. The values belong to the run, never here.
    pub inputs: Vec<Input>,
    pub playbook: Playbook,
    /// The kinds of work whose kit a run may use. Empty for a scenario the conversation finishes itself.
    pub kits: Vec<String>,
    /// The services a person must have connected.
    pub connections: Vec<Connection>,
    pub effects: Effects,
    pub modes: Vec<Mode>,
    pub availability: Availability,
    pub steps: Vec<Step>,
    pub result: ResultExample,
    pub handoff: Handoff,
}

/// Lowercase ASCII words of letters and digits joined by single `-`, at most 64 characters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(try_from = "Text")]
pub struct Id(String);

impl Id {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<Text> for Id {
    type Error = String;

    fn try_from(Text(text): Text) -> Result<Self, String> {
        let word = |word: &str| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        };
        if text.len() <= 64 && text.split('-').all(word) {
            Ok(Id(text))
        } else {
            Err(format!("`{text}` is not an ID"))
        }
    }
}

/// One line for a person to read, 1 to 200 characters: too short to carry a procedure.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "Text")]
pub struct Line(String);

impl Line {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<Text> for Line {
    type Error = String;

    fn try_from(Text(text): Text) -> Result<Self, String> {
        let short = (1..=200).contains(&text.chars().count());
        if short && text.trim() == text && !text.contains(char::is_control) {
            Ok(Line(text))
        } else {
            Err(format!("`{text}` is not one line of 1 to 200 characters"))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Words {
    pub ko: Line,
    pub en: Line,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SearchWords {
    pub ko: Vec<Line>,
    pub en: Vec<Line>,
}

/// Where a person browses for it. It says nothing about how the work is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Travel,
    DailyLife,
    Shopping,
    Work,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub key: Id,
    #[serde(rename = "type")]
    pub kind: InputType,
    pub label: Words,
    pub required: bool,
    /// Of a text, in characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_length: Option<NonZeroU32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<Unit>,
    /// Of a number, in its unit, both ends included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
    /// How a document may be handed over. A conversation reads no other file's content (docs/core/talk.md).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepts: Vec<DocumentForm>,
    /// Another input of the same type whose value must not be the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub differs_from: Option<Id>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputType {
    Text,
    Number,
    /// A calendar day.
    Date,
    /// A start and an end time on one day, the start first.
    TimeWindow,
    Document,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Krw,
    Pieces,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentForm {
    PastedText,
    TextFile,
}

/// The method and the target of `toolbox/workflows/index.yaml` that hold the procedure.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Playbook {
    pub how: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
}

/// The services the core has a reader for (`settings.channel_readers`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    Calendar,
    Discord,
    Mail,
    Slack,
}

/// What a run may do, told to the person before it starts. A run holds everything its kits declare, so `writes`,
/// `delivers` and `charges` say neither more nor less than those kits do.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Effects {
    pub reads: Vec<Read>,
    /// Whether what the person handed over is changed. Only a kit that writes can, and a reviewer judges whether it does.
    pub changes_source: bool,
    pub writes: Vec<Write>,
    pub delivers: bool,
    pub charges: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Read {
    GivenDocuments,
    PublicWeb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Once,
    Recurring,
    Conditional,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Availability {
    pub status: Status,
    /// Why an example cannot be run. A runnable definition has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Words>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Runnable,
    ExampleOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub by: Doer,
    pub text: Words,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Doer {
    Lina,
    Person,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResultExample {
    /// Always `true`: an example is invented, never someone's result.
    pub synthetic: bool,
    pub text: Words,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub text: Words,
    /// The official page to go on with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<Address>,
}

/// An https address on a public host, with no sign-in in it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "Text")]
pub struct Address(String);

impl TryFrom<Text> for Address {
    type Error = String;

    fn try_from(Text(text): Text) -> Result<Self, String> {
        let public = url::Url::parse(&text).is_ok_and(|url| {
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.host_str().is_some_and(|host| Host::parse(host).is_ok())
        });
        if public {
            Ok(Address(text))
        } else {
            Err(format!("`{text}` is not a public https address"))
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("toolbox/scenarios/{file}: {fault}")]
pub struct Error {
    pub file: String,
    pub fault: Fault,
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("the definition is not read: {0}")]
    Unread(#[from] serde_norway::Error),
    #[error("{0}")]
    RetiredLine(String),
    #[error("the ID {0} is retired twice")]
    RetiredTwice(String),
    #[error("another definition has the ID {0}")]
    Duplicate(String),
    #[error("the ID {0} is not the file's name")]
    FileName(String),
    #[error("the ID {0} is retired and is never used again")]
    Reused(String),
    #[error("toolbox/workflows/index.yaml has no such method or target: {0:?}")]
    Playbook(Playbook),
    #[error("toolbox/kits has no kit {0}")]
    Kit(String),
    #[error("the kits declare the writes {kits:?}, and effects.writes says {declared:?}")]
    Writes {
        kits: Vec<Write>,
        declared: Vec<Write>,
    },
    #[error("effects.changes_source is true, and no kit writes")]
    ChangesSource,
    #[error("effects.delivers is not what the kits' writes and outbound hosts say")]
    Delivers,
    #[error("effects.charges is not what the kits' spend_limit says")]
    Charges,
    #[error("effects.reads names given_documents exactly when an input is a document")]
    Reads,
    #[error("the input {0} is declared twice")]
    InputTwice(String),
    #[error(
        "the input {0} has the wrong constraints: a text takes max_length, a number takes unit, min and max, \
         a document takes accepts, and a date or a time_window takes none"
    )]
    Constraints(String),
    #[error("the input {0} differs_from no other input of its type")]
    DiffersFrom(String),
    #[error("{0} names one value twice")]
    Repeated(&'static str),
    #[error("modes, steps and the search words of each language each name at least one")]
    Empty,
    #[error("an example_only definition gives a reason, and a runnable one gives none")]
    Reason,
    #[error("the result example is marked synthetic: true")]
    NotSynthetic,
    #[error("the file holds what looks like a secret")]
    Secret,
    #[error("the file holds what looks like a real account, number or address: {0}")]
    Personal(String),
}

/// Shapes of a person's data a definition has no use for: a mail address outside the reserved example domains, a
/// resident or account number, a phone or card number, and any run of nine digits. Spaces, dots, dashes and a closing
/// bracket part their digits. A date written year first passes with a day, a time or another year after its month. Some
/// harmless text is refused too, such as a month followed by a price of five digits or a price of nine: write a comma.
/// Other shapes pass, so a reviewer looks for these numbers as well.
static PERSONAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (?P<mail>[a-z0-9._%+-]+@(?P<domain>[a-z0-9.-]+\.[a-z]{2,}))
        | \d{2,6}-\d{2,6}-\d{4,}
        | \d{2,6}[\p{Pd}\p{Zs}.)]{1,3}\d{3,6}[\p{Pd}\p{Zs}.)]{1,3}\d{4,}
        | \d{3,6}[\p{Pd}\p{Zs}.)]{1,3}\d{2}[\p{Pd}\p{Zs}.)]{1,3}\d{5,}
        | \d{6}[\p{Pd}\p{Zs}.)]{1,3}\d{2}[\p{Pd}\p{Zs}.)]{1,3}\d{3,}
        | \d{6}[\p{Pd}\p{Zs}.)]{1,3}\d{7}
        | \d{3}[\p{Pd}\p{Zs}.)]{1,3}\d{2}[\p{Pd}\p{Zs}.)]{1,3}\d{4}[\p{Pd}\p{Zs}.)]{1,3}\d{3}
        | \d{3}[\p{Pd}\p{Zs}.)]{1,3}\d{6}[\p{Pd}\p{Zs}.)]{1,3}\d{3}
        | (?-u:\b)0\d{1,2}[\p{Pd}\p{Zs}.)]{1,3}\d{7,8}
        | \+(?:\d[\p{Pd}\p{Zs}.()]{0,3}){9,}\d
        | \d{9,}",
    )
    .unwrap()
});

fn personal(text: &str) -> Option<&str> {
    let reserved = |domain: &str| {
        let domain = domain.to_ascii_lowercase();
        ["example.com", "example.org", "example.net"].contains(&domain.as_str())
            || domain.ends_with(".example")
            || domain.ends_with(".test")
    };
    PERSONAL
        .captures_iter(text)
        .find(|found| {
            !found
                .name("domain")
                .is_some_and(|domain| reserved(domain.as_str()))
        })
        .map(|found| found.get(0).unwrap().as_str())
}

fn screen(text: &str) -> Result<(), Fault> {
    if redact::stored(text) != text {
        return Err(Fault::Secret);
    }
    match personal(text) {
        Some(found) => Err(Fault::Personal(found.to_owned())),
        None => Ok(()),
    }
}

fn screen_strings(value: &Value) -> Result<(), Fault> {
    match value {
        Value::String(text) => screen(text),
        Value::Array(items) => items.iter().try_for_each(screen_strings),
        Value::Object(fields) => fields.values().try_for_each(screen_strings),
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

fn repeats<T: PartialEq>(values: &[T]) -> bool {
    (1..values.len()).any(|at| values[..at].contains(&values[at]))
}

impl Scenario {
    fn parse(text: &str) -> Result<Self, Fault> {
        // The file as written covers its comments; each value alone covers what YAML quotes and escapes hide.
        screen(text)?;
        let scenario: Self = serde_norway::from_str(text)?;
        screen_strings(&serde_json::to_value(&scenario).expect("a definition is JSON"))?;
        scenario.check()?;
        Ok(scenario)
    }

    fn check(&self) -> Result<(), Fault> {
        if Pair::of(&self.playbook.how, self.playbook.what.as_deref()).is_none() {
            return Err(Fault::Playbook(self.playbook.clone()));
        }
        self.check_inputs()?;
        self.check_effects()?;
        if self.modes.is_empty()
            || self.steps.is_empty()
            || self.search_words.ko.is_empty()
            || self.search_words.en.is_empty()
        {
            return Err(Fault::Empty);
        }
        for (field, repeated) in [
            ("search_words.ko", repeats(&self.search_words.ko)),
            ("search_words.en", repeats(&self.search_words.en)),
            ("kits", repeats(&self.kits)),
            ("connections", repeats(&self.connections)),
            ("effects.reads", repeats(&self.effects.reads)),
            ("effects.writes", repeats(&self.effects.writes)),
            ("modes", repeats(&self.modes)),
        ] {
            if repeated {
                return Err(Fault::Repeated(field));
            }
        }
        if (self.availability.status == Status::ExampleOnly) != self.availability.reason.is_some() {
            return Err(Fault::Reason);
        }
        if !self.result.synthetic {
            return Err(Fault::NotSynthetic);
        }
        Ok(())
    }

    fn check_inputs(&self) -> Result<(), Fault> {
        let mut seen = BTreeSet::new();
        for input in &self.inputs {
            let key = || input.key.0.clone();
            if !seen.insert(&input.key) {
                return Err(Fault::InputTwice(key()));
            }
            let (text, number, document) = match input.kind {
                InputType::Text => (true, false, false),
                InputType::Number => (false, true, false),
                InputType::Document => (false, false, true),
                InputType::Date | InputType::TimeWindow => (false, false, false),
            };
            if input.max_length.is_some() != text
                || input.unit.is_some() != number
                || input.min.is_some() != number
                || input.max.is_some() != number
                || input.accepts.is_empty() == document
                || input.min > input.max
            {
                return Err(Fault::Constraints(key()));
            }
            if repeats(&input.accepts) {
                return Err(Fault::Repeated("accepts"));
            }
            if let Some(other) = &input.differs_from
                && !self
                    .inputs
                    .iter()
                    .any(|i| i.key == *other && i.key != input.key && i.kind == input.kind)
            {
                return Err(Fault::DiffersFrom(key()));
            }
        }
        Ok(())
    }

    fn check_effects(&self) -> Result<(), Fault> {
        let effects = &self.effects;
        let mut writes: Vec<Write> = Vec::new();
        let (mut delivers, mut charges) = (false, false);
        for name in &self.kits {
            let kit = kits::bundled()
                .iter()
                .find(|kit| kit.kind.as_str() == name)
                .ok_or_else(|| Fault::Kit(name.clone()))?;
            writes.extend(&kit.writes);
            delivers |= !kit.writes.is_empty() || !kit.outbound.is_empty();
            charges |= kit.spend_limit == SpendLimit::Budget;
        }
        if !writes.iter().all(|w| effects.writes.contains(w))
            || !effects.writes.iter().all(|w| writes.contains(w))
        {
            return Err(Fault::Writes {
                kits: writes,
                declared: effects.writes.clone(),
            });
        }
        if effects.changes_source && writes.is_empty() {
            return Err(Fault::ChangesSource);
        }
        if effects.delivers != delivers {
            return Err(Fault::Delivers);
        }
        if effects.charges != charges {
            return Err(Fault::Charges);
        }
        let documents = self.inputs.iter().any(|i| i.kind == InputType::Document);
        if effects.reads.contains(&Read::GivenDocuments) != documents {
            return Err(Fault::Reads);
        }
        Ok(())
    }
}

impl Catalog {
    /// The catalog of `files`, each a file name without `.yaml` and its text, and of the text of `retired.txt`.
    pub fn parse(files: &[(&str, &str)], retired: &str) -> Result<Self, Error> {
        let of_retired = |fault| Error {
            file: "retired.txt".to_owned(),
            fault,
        };
        let mut gone = BTreeSet::new();
        for line in retired.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let id = Id::try_from(Text(line.to_owned()))
                .map_err(|message| of_retired(Fault::RetiredLine(message)))?;
            if !gone.insert(id) {
                return Err(of_retired(Fault::RetiredTwice(line.to_owned())));
            }
        }
        let mut scenarios: Vec<Scenario> = Vec::new();
        for (name, text) in files {
            let of_file = |fault| Error {
                file: format!("{name}.yaml"),
                fault,
            };
            let scenario = Scenario::parse(text).map_err(of_file)?;
            let id = scenario.id.as_str();
            if scenarios.iter().any(|other| other.id == scenario.id) {
                return Err(of_file(Fault::Duplicate(id.to_owned())));
            }
            if id != *name {
                return Err(of_file(Fault::FileName(id.to_owned())));
            }
            if gone.contains(&scenario.id) {
                return Err(of_file(Fault::Reused(id.to_owned())));
            }
            scenarios.push(scenario);
        }
        Ok(Self {
            scenarios,
            retired: gone,
        })
    }

    pub fn scenarios(&self) -> &[Scenario] {
        &self.scenarios
    }

    pub fn find(&self, id: &str) -> Result<&Scenario, Missing> {
        self.scenarios
            .iter()
            .find(|scenario| scenario.id.as_str() == id)
            .ok_or_else(|| {
                if self.retired.iter().any(|gone| gone.as_str() == id) {
                    Missing::Retired
                } else {
                    Missing::Unknown
                }
            })
    }

    /// SHA-256 in hex of every definition and retired ID: two catalogs with one digest offer the same.
    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("a catalog is JSON");
        base16ct::lower::encode_string(&Sha256::digest(bytes))
    }
}

/// The official scenarios this build ships.
pub fn catalog() -> &'static Catalog {
    static CATALOG: LazyLock<Catalog> =
        LazyLock::new(|| Catalog::parse(FILES, RETIRED).unwrap_or_else(|error| panic!("{error}")));
    &CATALOG
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "compare-contract-revisions";

    fn shipped(id: &str) -> &'static str {
        FILES.iter().find(|(name, _)| *name == id).unwrap().1
    }

    /// Why the shipped comparison is refused once `from` reads `to`.
    fn refused(from: &str, to: &str) -> String {
        refused_in(ID, from, to)
    }

    fn refused_in(id: &str, from: &str, to: &str) -> String {
        let text = shipped(id).replacen(from, to, 1);
        assert_ne!(text, shipped(id), "{from:?} is in the definition");
        match Catalog::parse(&[(id, &text)], "") {
            Ok(_) => panic!("{to:?} was accepted"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn the_shipped_catalog_reuses_one_method_and_offers_no_unadopted_lookup() {
        let catalog = catalog();
        let runnable: Vec<&Scenario> = catalog
            .scenarios()
            .iter()
            .filter(|s| s.availability.status == Status::Runnable)
            .collect();
        let shared = |a: &Scenario, b: &Scenario| {
            a.playbook.how == b.playbook.how
                && a.playbook.what != b.playbook.what
                && a.category != b.category
        };
        assert!(
            runnable
                .iter()
                .any(|a| runnable.iter().any(|b| shared(a, b)))
        );
        // Until lina#873 adopts the timetable lookup.
        let korail = catalog.find("book-korail-train").unwrap();
        assert_eq!(korail.availability.status, Status::ExampleOnly);
    }

    #[test]
    fn a_definition_outside_the_reviewed_shape_is_refused() {
        let kits = |kits: &str, effects: &str| {
            let text = shipped(ID)
                .replace("kits: []", &format!("kits: {kits}"))
                .replace("writes: [], delivers: false, charges: false", effects)
                .replace("changes_source: false, changes_source", "changes_source");
            Catalog::parse(&[(ID, &text)], "").map_err(|error| error.to_string())
        };
        let all =
            "writes: [upload, mail_send, message_send, order_place], delivers: true, charges: true";
        kits("[image]", all).unwrap();
        kits("[image]", &format!("changes_source: true, {all}")).unwrap();
        kits("[research]", "writes: [], delivers: false, charges: false").unwrap();
        for (names, effects, why) in [
            ("[nowhere]", all, "no kit nowhere"),
            (
                "[image]",
                "writes: [], delivers: true, charges: true",
                "writes",
            ),
            (
                "[]",
                "writes: [mail_send], delivers: true, charges: false",
                "writes",
            ),
            (
                "[image]",
                &all.replace("charges: true", "charges: false"),
                "charges",
            ),
            (
                "[]",
                "writes: [], delivers: false, charges: true",
                "charges",
            ),
            (
                "[image]",
                &all.replace("[upload", "[upload, upload"),
                "effects.writes names",
            ),
            (
                "[research]",
                "changes_source: true, writes: [], delivers: false, charges: false",
                "no kit writes",
            ),
            (
                "[image]",
                &all.replace("delivers: true", "delivers: false"),
                "delivers",
            ),
        ] {
            let error = kits(names, effects).unwrap_err();
            assert!(error.contains(why), "{names} {effects}: {error}");
        }

        for (from, to, why) in [
            ("how: review", "how: guess", "no such method or target"),
            (
                "what: document",
                "what: contract",
                "no such method or target",
            ),
            (
                "type: document",
                "type: password",
                "unknown variant `password`",
            ),
            ("type: document", "type: date", "wrong constraints"),
            ("    max_length: 200\n", "", "wrong constraints"),
            ("max_length: 200", "max_length: 0", "nonzero"),
            ("key: revised", "key: previous", "declared twice"),
            (
                "[pasted_text, text_file]",
                "[text_file, text_file]",
                "accepts names",
            ),
            ("\"조항\"", "\"계약서\"", "search_words.ko names"),
            ("\"clause\"", "\"contract\"", "search_words.en names"),
            ("kits: []", "kits: [research, research]", "kits names"),
            (
                "connections: []",
                "connections: [mail, mail]",
                "connections names",
            ),
            (
                "[given_documents]",
                "[given_documents, given_documents]",
                "effects.reads names",
            ),
            ("modes: [once]", "modes: [once, once]", "modes names"),
            (
                "differs_from: previous",
                "differs_from: scope",
                "differs_from",
            ),
            ("reads: [given_documents]", "reads: []", "effects.reads"),
            (
                "connections: []",
                "connections: [korail]",
                "unknown variant `korail`",
            ),
            ("modes: [once]", "modes: []", "at least one"),
            ("status: runnable", "status: example_only", "gives a reason"),
            ("synthetic: true", "synthetic: false", "marked synthetic"),
            ("version: 1", "version: 0", "not read"),
            (
                "kits: []",
                "kits: []\nscript: run.sh",
                "unknown field `script`",
            ),
            (
                "kits: []",
                "kits: []\nschedule: daily",
                "unknown field `schedule`",
            ),
            (
                "handoff:\n",
                "handoff:\n  url: http://example.com/\n",
                "public https address",
            ),
            (
                "handoff:\n",
                "handoff:\n  url: https://10.0.0.1/\n",
                "public https address",
            ),
        ] {
            let error = refused(from, to);
            assert!(error.contains(why), "{to:?}: {error}");
        }
    }

    #[test]
    fn a_number_without_a_unit_and_a_range_is_refused() {
        for (from, to) in [
            ("    unit: pieces\n", ""),
            ("    min: 1\n", ""),
            ("    max: 1000\n", ""),
            ("    max: 1000\n", "    max: 0\n"),
        ] {
            let error = refused_in("compare-household-goods", from, to);
            assert!(error.contains("wrong constraints"), "{from:?}: {error}");
        }
    }

    #[test]
    fn secrets_and_real_looking_account_data_are_refused_and_invented_data_is_not() {
        let example = "지어낸 계약서로 만든 예시:";
        for secret in [
            "ghp_0123456789abcdefghij",
            "비밀번호: hunter2",
            "password=hunter2",
        ] {
            assert!(refused(example, secret).contains("a secret"), "{secret}");
        }
        for data in [
            "someone@shop.invalid",
            "010-1234-5678",
            "010 1234 5678",
            "010.1234.5678",
            "02)123-4567",
            "010 - 1234 - 5678",
            "110-123-456789",
            "110 123 456789",
            "1002.123.456789",
            "123 45 67890",
            "123456-78-901-234",
            "900101-1234567",
            "900101 1234567",
            "900101.1234567",
            "1234 5678 9012 3456",
            "1234.5678.9012.3456",
            "예약 1234567890",
            "123-45-6789-012",
            "123 45 6789 012",
            "123.45.6789.012",
            "123 - 45 - 6789 - 012",
            "123–45–6789–012",
            "+82-2-123-4567",
            "+82 2 1234 5678",
            "+82-10-1234-5678",
            "+82-2-1234567",
            "+82 (0)2-1234-5678",
            "+14155550123",
            "123-456789-012",
            "123 456789 012",
            "123.456789.012",
            "010-12345678",
            "연락처010 12345678번",
            "02-1234567",
        ] {
            assert!(refused(example, data).contains("a real account"), "{data}");
        }
        for invented in [
            "owner@example.com",
            "2032-01-02 08:10",
            "2032.01.02 08:10",
            "2032. 1. 2. - 2032. 1. 5.",
            "2032-01-02 2032-01-05",
            "2031.12 - 2032.01",
            "08:10 - 09:30",
            "18,000원 + 3,000원 = 21,000원",
            "18000원 3000원",
            "2032.12 10,000원",
            "100,000,000원",
            "100 1000000원",
        ] {
            let text = shipped(ID).replace(example, invented);
            Catalog::parse(&[(ID, &text)], "").unwrap();
        }
    }

    #[test]
    fn an_id_names_one_definition_and_a_retired_one_names_none() {
        let text = shipped(ID);
        let parse = |files: &[(&str, &str)], retired: &str| {
            Catalog::parse(files, retired).map_err(|error| error.to_string())
        };
        let twice = parse(&[(ID, text), ("copy", text)], "").unwrap_err();
        assert!(twice.contains("another definition has the ID"), "{twice}");
        let misnamed = parse(&[("copy", text)], "").unwrap_err();
        assert!(misnamed.contains("not the file's name"), "{misnamed}");
        let reused = parse(&[(ID, text)], ID).unwrap_err();
        assert!(reused.contains("never used again"), "{reused}");
        assert!(parse(&[], "old\nold").unwrap_err().contains("twice"));
        assert!(parse(&[], "Not an ID").unwrap_err().contains("not an ID"));

        let catalog = parse(&[], "# Removed\nold\n").unwrap();
        assert_eq!(catalog.find("old"), Err(Missing::Retired));
        assert_eq!(catalog.find("never"), Err(Missing::Unknown));
    }

    #[test]
    fn each_release_offers_its_own_definitions_and_a_rollback_restores_them() {
        let goods = "compare-household-goods";
        let korail = "book-korail-train";
        let shorter = shipped(ID).replace("max_length: 200", "max_length: 100");
        let changed = shorter.replace("version: 1", "version: 2");
        let first = || Catalog::parse(&[(ID, shipped(ID)), (goods, shipped(goods))], "").unwrap();
        let next = Catalog::parse(&[(korail, shipped(korail)), (ID, &changed)], goods).unwrap();
        let limit = |catalog: &Catalog| {
            let scenario = catalog.find(ID).unwrap();
            let max_length = scenario.inputs[2].max_length.map(NonZeroU32::get);
            (scenario.version.get(), max_length)
        };

        let before = first();
        assert_eq!(limit(&before), (1, Some(200)));
        assert_eq!(before.find(korail), Err(Missing::Unknown));

        let limited = Catalog::parse(&[(ID, &shorter), (goods, shipped(goods))], "").unwrap();
        assert_ne!(limited.digest(), before.digest());
        assert_ne!(next.digest(), before.digest());
        assert_eq!(limit(&next), (2, Some(100)));
        assert!(next.find(korail).is_ok());
        assert_eq!(next.find(goods), Err(Missing::Retired));

        let back = first();
        assert_eq!(back.digest(), before.digest());
        assert_eq!(back.scenarios(), before.scenarios());
        assert!(back.find(goods).is_ok());
    }
}
