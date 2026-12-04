//! A voice set: `persona.md` and `set.json`, parsed here into types the run trusts.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::VoiceError;
use super::checks::{Check, ConversationCheck};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Set {
    pub agent: Agent,
    pub compare: Compare,
    pub checks: Vec<Check>,
    /// Yes-or-no questions drawn from the persona.
    pub rubric: Vec<String>,
    pub situations: Vec<Situation>,
    pub long: Option<Long>,
    /// The line that answers every question the agent asks the person; without it a turn that asks is stopped.
    pub answer_to_questions: Option<String>,
}

/// The agent whose voice is checked: what its throwaway rows are written with.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub id: Slug,
    /// The display name, so the prompt names the agent and not its throwaway row.
    pub name: String,
    #[serde(default)]
    pub specialty: String,
    pub model: String,
    pub reasoning_effort: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compare {
    pub model: String,
    pub reasoning_effort: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Situation {
    pub id: Slug,
    pub prompt: String,
    /// The stored accepted answer the comparing model weighs the new one against.
    pub accepted: String,
    /// A kind of work the agent dislikes, appended to the persona for the pair scored on completeness.
    pub taste: Option<String>,
}

/// One scripted conversation in a small context window, with every situation asked after it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Long {
    pub context_window: i32,
    pub turns: Vec<String>,
    /// The checks on the conversation's replies taken together.
    #[serde(default)]
    pub checks: Vec<ConversationCheck>,
}

/// An id of `a-z`, `0-9` and `-`. The ids are the only words of a set that reach the output, so a slug cannot carry
/// the text of a situation there.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Slug(String);

impl Slug {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Slug {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        let slug = !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if slug {
            Ok(Self(id))
        } else {
            Err("an id must be a slug of a-z, 0-9 and -")
        }
    }
}

/// The persona and the set of `folder`.
pub fn read(folder: &Path) -> Result<(String, Set), VoiceError> {
    let file = |name: &str| {
        let path = folder.join(name);
        fs::read_to_string(&path).map_err(|source| VoiceError::Read { path, source })
    };
    let persona = file("persona.md")?;
    let set: Set = serde_json::from_str(&file("set.json")?).map_err(|source| VoiceError::Set {
        path: folder.join("set.json"),
        source,
    })?;
    let mut ids = HashSet::new();
    let invalid = if set.agent.name.trim().is_empty() {
        Some("agent.name is empty".to_owned())
    } else if set.rubric.is_empty() {
        Some("the rubric is empty".to_owned())
    } else if set.situations.is_empty() {
        Some("there is no situation".to_owned())
    } else {
        set.situations
            .iter()
            .find(|situation| !ids.insert(situation.id.as_str()))
            .map(|situation| format!("the situation id {} is not unique", situation.id.as_str()))
    };
    match invalid {
        Some(why) => Err(VoiceError::Invalid(why)),
        None => Ok((persona, set)),
    }
}
