//! Reads a product's folder. It is taken as a whole or refused as a whole, and a refusal names everything that is wrong.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_norway::Value;

use super::{Agent, Contract, FORMAT, Feature, Methods, Texts, World};
use crate::Duty;

const PRODUCT: &str = "product.yaml";
const WORLD: &str = "world.yaml";
const EVERY_AGENT: &str = "every-agent.md";
const APP_WORDS: &str = "app-words.md";

/// One thing that is wrong, and the file it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// Relative to the product's folder.
    pub file: String,
    pub problem: String,
}

/// The folder is not a contract this core can take.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub struct Refused(pub Vec<Fault>);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the product's contract is refused")?;
        for Fault { file, problem } in &self.0 {
            write!(f, "\n  {file}: {problem}")?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Product {
    format: String,
    name: String,
    #[serde(default)]
    former_names: Vec<String>,
    made_for: Version,
    #[serde(default)]
    features: BTreeSet<Feature>,
}

impl Contract {
    /// Reads the contract in `folder` for a core of the version `running`.
    pub fn read(folder: &Path, running: &Version) -> Result<Self, Refused> {
        let mut reader = Reader {
            folder,
            faults: Vec::new(),
        };
        let contract = reader.contract(running);
        match contract {
            Some(contract) if reader.faults.is_empty() => Ok(contract),
            _ => Err(Refused(reader.faults)),
        }
    }
}

struct Reader<'a> {
    folder: &'a Path,
    faults: Vec<Fault>,
}

impl Reader<'_> {
    /// None only after a fault.
    fn contract(&mut self, running: &Version) -> Option<Contract> {
        let known = [PRODUCT, WORLD, "README.md", "agents/", "texts/", "methods/"];
        let root = self.entries("", &known);
        let product = self.product(running);
        let world = if root.contains(WORLD) {
            self.world()
        } else {
            None
        };
        let agents = if root.contains("agents/") {
            self.agents()
        } else {
            Vec::new()
        };
        let texts = if root.contains("texts/") {
            self.texts()
        } else {
            Texts::default()
        };
        let methods = if root.contains("methods/") {
            self.methods()
        } else {
            Methods::default()
        };
        let product = product?;
        Some(Contract {
            name: product.name,
            former_names: product.former_names,
            made_for: product.made_for,
            features: product.features,
            agents,
            world,
            texts,
            methods,
        })
    }

    fn product(&mut self, running: &Version) -> Option<Product> {
        let product: Product = self.yaml(PRODUCT)?;
        if product.format != FORMAT {
            self.fault(
                PRODUCT,
                format!(
                    "format is {:?}, and this core reads {FORMAT:?}",
                    product.format
                ),
            );
        }
        self.line(PRODUCT, "name", &product.name);
        for name in &product.former_names {
            self.line(PRODUCT, "former_names", name);
        }
        if let Some(remedy) = misfit(&product.made_for, running) {
            self.fault(
                PRODUCT,
                format!(
                    "made_for is {}, and the running version is {running}: {remedy}",
                    product.made_for
                ),
            );
        }
        Some(product)
    }

    fn world(&mut self) -> Option<World> {
        let world: World = self.yaml(WORLD)?;
        self.filled(WORLD, "setting", &world.setting);
        for place in &world.places {
            self.line(WORLD, "places", place);
        }
        Some(world)
    }

    fn agents(&mut self) -> Vec<Agent> {
        let mut agents = Vec::new();
        let mut defaults: BTreeMap<String, String> = BTreeMap::new();
        for entry in self.list("agents") {
            let file = format!("agents/{entry}");
            let Some(id) = entry.strip_suffix(".yaml").filter(|id| is_id(id)) else {
                self.fault(
                    &file,
                    "an agent's file is <id>.yaml, the id in small letters, digits, - and _",
                );
                continue;
            };
            let Some(mut agent) = self.yaml::<Agent>(&file) else {
                continue;
            };
            id.clone_into(&mut agent.id);
            self.line(&file, "name", &agent.name);
            if agent.color.as_deref().is_some_and(|color| !is_color(color)) {
                self.fault(
                    &file,
                    "color must be # and six hexadecimal digits, as #1a2b3c",
                );
            }
            let mut areas = BTreeSet::new();
            for domain in &agent.domains {
                self.line(&file, "area", &domain.area);
                self.line(&file, "label", &domain.label);
                // The core compares areas without regard to case.
                let area = domain.area.trim().to_lowercase();
                if !areas.insert(area.clone()) {
                    self.fault(&file, format!("the area {area:?} stands twice"));
                } else if domain.default
                    && let Some(other) = defaults.insert(area.clone(), agent.id.clone())
                {
                    self.fault(
                        &file,
                        format!("{other} is already the default agent of the area {area:?}"),
                    );
                }
            }
            agents.push(agent);
        }
        agents
    }

    fn texts(&mut self) -> Texts {
        let found = self.entries("texts", &[EVERY_AGENT, APP_WORDS]);
        let mut text = |name: &str| -> Option<(String, String)> {
            let file = format!("texts/{name}");
            let text = found.contains(name).then(|| self.text(&file)).flatten()?;
            Some((file, text))
        };
        let (every_agent, app_words) = (text(EVERY_AGENT), text(APP_WORDS));
        if let Some((file, text)) = &every_agent {
            self.filled(file, "the text", text);
        }
        // An editor ends the file with a line break, which is no part of the words.
        let app_words = app_words.map(|(file, text)| (file, text.trim().to_owned()));
        if let Some((file, words)) = &app_words {
            self.line(file, "the text", words);
        }
        Texts {
            every_agent: every_agent.map(|(_, text)| text),
            app_words: app_words.map(|(_, words)| words),
        }
    }

    fn methods(&mut self) -> Methods {
        let found = self.entries("methods", &["skills/", "kits/", "scenarios/"]);
        let folder = |name: &str| -> Option<PathBuf> {
            found
                .contains(&format!("{name}/"))
                .then(|| self.folder.join("methods").join(name))
        };
        Methods {
            skills: folder("skills"),
            kits: folder("kits"),
            scenarios: folder("scenarios"),
        }
    }

    /// The names in a folder, sorted. A folder's name ends with `/`.
    fn list(&mut self, folder: &str) -> BTreeSet<String> {
        let read = || -> std::io::Result<BTreeSet<String>> {
            fs::read_dir(self.folder.join(folder))?
                .map(|entry| {
                    let path = entry?.path();
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let end = if path.is_dir() { "/" } else { "" };
                    Ok(format!("{name}{end}"))
                })
                .collect()
        };
        match read() {
            Ok(names) => names,
            Err(error) => {
                let folder = if folder.is_empty() { "." } else { folder };
                self.fault(folder, format!("cannot be read: {error}"));
                BTreeSet::new()
            }
        }
    }

    /// The same, with a fault for every name that is not known.
    fn entries(&mut self, folder: &str, known: &[&str]) -> BTreeSet<String> {
        let names = self.list(folder);
        for name in names.iter().filter(|name| !known.contains(&name.as_str())) {
            let file = if folder.is_empty() {
                name.clone()
            } else {
                format!("{folder}/{name}")
            };
            self.fault(
                &file,
                format!(
                    "is not part of a contract; known here: {}",
                    known.join(", ")
                ),
            );
        }
        names
    }

    fn text(&mut self, file: &str) -> Option<String> {
        match fs::read_to_string(self.folder.join(file)) {
            Ok(text) => Some(text),
            Err(error) => {
                self.fault(file, format!("cannot be read: {error}"));
                None
            }
        }
    }

    fn yaml<T: DeserializeOwned>(&mut self, file: &str) -> Option<T> {
        let text = self.text(file)?;
        // Broken YAML gets its error from the second reading, which names the line.
        if let Ok(value) = serde_norway::from_str::<Value>(&text) {
            // A duty gets an answer of its own, not only "unknown field".
            if let Some(named) = duty_named(&value) {
                self.fault(
                    file,
                    format!(
                        "names {named:?}: the duties of a core ({}) always hold, and no contract can change or \
                         switch one off",
                        Duty::ALL.map(Duty::name).join(", ")
                    ),
                );
                return None;
            }
            // Read as a type, such a field would count as left out.
            let mut empty = BTreeSet::new();
            fields_without_value(&value, "", &mut empty);
            if !empty.is_empty() {
                for field in empty {
                    let hint = if field == "color" {
                        ": a # begins a comment, so write the color in quotes, as \"#1a2b3c\""
                    } else {
                        ": give it one, or leave the field out"
                    };
                    self.fault(file, format!("{field} has no value{hint}"));
                }
                return None;
            }
        }
        match serde_norway::from_str(&text) {
            Ok(value) => Some(value),
            Err(error) => {
                self.fault(file, error.to_string());
                None
            }
        }
    }

    fn filled(&mut self, file: &str, field: &str, value: &str) {
        if value.trim().is_empty() {
            self.fault(file, format!("{field} must not be empty"));
        }
    }

    /// A value that stands inside a sentence.
    fn line(&mut self, file: &str, field: &str, value: &str) {
        self.filled(file, field, value);
        if value.chars().any(char::is_control) {
            self.fault(file, format!("{field} must be one line"));
        }
    }

    fn fault(&mut self, file: &str, problem: impl Into<String>) {
        self.faults.push(Fault {
            file: file.to_owned(),
            problem: problem.into(),
        });
    }
}

/// The fields that are written but have no value, at any depth: `domains.label` for a label of one of the domains.
fn fields_without_value(value: &Value, field: &str, empty: &mut BTreeSet<String>) {
    match value {
        Value::Null if !field.is_empty() => {
            empty.insert(field.to_owned());
        }
        Value::Mapping(map) => {
            for (key, value) in map {
                let key = key.as_str().unwrap_or_default();
                let inner = if field.is_empty() {
                    key.to_owned()
                } else {
                    format!("{field}.{key}")
                };
                fields_without_value(value, &inner, empty);
            }
        }
        Value::Sequence(items) => {
            for item in items {
                fields_without_value(item, field, empty);
            }
        }
        _ => {}
    }
}

/// A field or a feature with the name of a duty, at any depth.
fn duty_named(value: &Value) -> Option<String> {
    let is_duty = |word: &str| word == "duties" || Duty::ALL.iter().any(|duty| duty.name() == word);
    match value {
        Value::Mapping(map) => map.iter().find_map(|(key, value)| {
            let key = key.as_str().unwrap_or_default();
            let listed = value.as_sequence().filter(|_| key == "features");
            let feature = listed
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find(|word| is_duty(word));
            if is_duty(key) {
                Some(key.to_owned())
            } else {
                feature.map(str::to_owned).or_else(|| duty_named(value))
            }
        }),
        Value::Sequence(items) => items.iter().find_map(duty_named),
        _ => None,
    }
}

/// What to raise when a product made for one version does not run on another. A version fits when major and minor are
/// the same and it is not older. What stands after a `+` names a build and does not count.
fn misfit(made_for: &Version, running: &Version) -> Option<String> {
    if running.cmp_precedence(made_for).is_lt() {
        let Version { major, minor, .. } = made_for;
        Some(format!(
            "raise the running version to {made_for} or a later one of {major}.{minor}"
        ))
    } else if (made_for.major, made_for.minor) != (running.major, running.minor) {
        let Version { major, minor, .. } = running;
        Some(format!(
            "check the contract against {major}.{minor}, then raise made_for to a version of {major}.{minor}"
        ))
    } else {
        None
    }
}

fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn is_color(color: &str) -> bool {
    color
        .strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}
