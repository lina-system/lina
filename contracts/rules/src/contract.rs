//! What a product tells a core. The README beside this crate shows the folder a product writes.

use std::collections::BTreeSet;
use std::path::PathBuf;

use semver::Version;
use serde::Deserialize;

mod read;

pub use read::{Fault, Refused};

/// The one format this version reads. It stays `unstable` as long as the rules do.
pub const FORMAT: &str = "unstable-1";

/// A product's whole contract, read and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contract {
    /// The product's name, as a person and a model read it.
    pub name: String,
    /// Names the product had before. What was stored under them is still read.
    pub former_names: Vec<String>,
    /// The version the product was made for.
    pub made_for: Version,
    /// What the product may use. A switch the person has still decides.
    pub features: BTreeSet<Feature>,
    /// Sorted by id.
    pub agents: Vec<Agent>,
    pub world: Option<World>,
    pub texts: Texts,
    pub methods: Methods,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// Agents have feelings toward the person and each other.
    Feelings,
    /// Agents live in a simulated world.
    World,
}

/// One agent. A field left out keeps the core's default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// The name of its file.
    #[serde(skip)]
    pub id: String,
    pub name: String,
    /// What it is good at, in a line.
    #[serde(default)]
    pub specialty: String,
    /// Its character and way of speaking. It adds no rules.
    #[serde(default)]
    pub voice: String,
    pub model: Option<String>,
    /// How hard the model thinks, in a word the model takes.
    pub effort: Option<String>,
    pub timezone: Option<String>,
    /// `#` and six hexadecimal digits.
    pub color: Option<String>,
    #[serde(default)]
    pub domains: Vec<Domain>,
}

/// An area an agent handles.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Domain {
    pub area: String,
    pub label: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    /// New work of this area goes to this agent. One agent at most has it for an area.
    #[serde(default)]
    pub default: bool,
}

/// What the product's World is like. Without the file the World has no setting of its own.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct World {
    pub setting: String,
    #[serde(default)]
    pub places: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Texts {
    /// Instructions every agent of the product gets, after those of the core.
    pub every_agent: Option<String>,
    /// The words the product's screen uses for its places, as part of one sentence. The core's rule on naming them takes
    /// it as an example, and has none without it.
    pub app_words: Option<String>,
}

/// Folders with the product's own methods. The method engine reads and checks what is inside.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Methods {
    pub skills: Option<PathBuf>,
    pub kits: Option<PathBuf>,
    pub scenarios: Option<PathBuf>,
}
