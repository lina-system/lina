//! What the checks of the library were run on, and which of their results a later change leaves behind. It reads a file
//! of results and says what to run again. No run, goal or conversation reads it, and it decides nothing for them.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::Manifest;
use super::refs::{Library, OTHER};

/// One result of a check, as whoever ran it says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ran {
    pub check: String,
    /// A check that was stopped did not pass.
    pub passed: bool,
    /// The skills and the kinds of work it was run on. With neither, any change to the library reaches it.
    #[serde(default)]
    pub skills: BTreeSet<String>,
    #[serde(default)]
    pub kits: BTreeSet<String>,
    /// What else it was run under, such as a model, a permission or the revision of a source, each with its value then.
    #[serde(default)]
    pub conditions: BTreeMap<String, String>,
}

/// Results with the library and the core they were run on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub core: String,
    /// The digest of each file of the library.
    pub library: BTreeMap<String, String>,
    pub results: Vec<Ran>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Again {
    pub check: String,
    pub why: Vec<String>,
}

/// Which results still stand.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Standing {
    pub stands: Vec<String>,
    pub again: Vec<Again>,
}

impl Evidence {
    pub fn of(results: Vec<Ran>, library: &Library) -> Self {
        Self {
            core: crate::VERSION.to_owned(),
            library: library.digests.clone(),
            results,
        }
    }

    /// Holds each result against the library as it is and the conditions as they are `now`. What cannot be told to
    /// leave a result alone reaches it.
    pub fn against(
        &self,
        library: &Library,
        now: &BTreeMap<String, String>,
        kits: &[Manifest],
    ) -> Standing {
        let changed: Vec<String> = self
            .library
            .keys()
            .chain(library.digests.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|path| self.library.get(*path) != library.digests.get(*path))
            .map(|path| format!("toolbox/{path}"))
            .collect();
        let paths: Vec<&str> = changed.iter().map(String::as_str).collect();
        let impact = library.impact(&paths, kits);
        let mut all = impact.everything;
        if self.core != crate::VERSION {
            all.push(format!(
                "the core was {} and is {}",
                self.core,
                crate::VERSION
            ));
        }
        for name in now.keys() {
            if !self
                .results
                .iter()
                .any(|ran| ran.conditions.contains_key(name))
            {
                all.push(format!("no result says whether it was run under {name}"));
            }
        }
        let skills = library.skills();
        let kind = |name: &str| name == OTHER || kits.iter().any(|kit| kit.kind.as_str() == name);
        let mut standing = Standing::default();
        for ran in &self.results {
            let mut why = all.clone();
            if !ran.passed {
                why.push("it did not pass".to_owned());
            }
            for (name, then) in &ran.conditions {
                match now.get(name) {
                    Some(value) if value == then => {}
                    Some(value) => why.push(format!("{name} was {then} and is {value}")),
                    None => why.push(format!("{name} was {then} and is not known now")),
                }
            }
            for name in &ran.skills {
                if impact.skills.contains(name) {
                    why.push(format!("a change reached the skill {name}"));
                } else if !skills.contains(name.as_str()) {
                    why.push(format!("the library holds no skill {name}"));
                }
            }
            for name in &ran.kits {
                if impact.kits.contains(name) {
                    why.push(format!("a change reached the kit {name}"));
                } else if name == OTHER && ran.skills.is_empty() && !impact.skills.is_empty() {
                    why.push("the extra skills of this run are unknown".to_owned());
                } else if !kind(name) {
                    why.push(format!("the library holds no kit {name}"));
                }
            }
            if ran.skills.is_empty() && ran.kits.is_empty() && !changed.is_empty() {
                why.push("the library changed, and it does not say what it was run on".to_owned());
            }
            let check = ran.check.clone();
            if why.is_empty() {
                standing.stands.push(check);
            } else {
                standing.again.push(Again { check, why });
            }
        }
        standing
    }
}
