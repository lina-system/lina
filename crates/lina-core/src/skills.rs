//! The skills an agent can load: folders that hold a SKILL.md, in two tiers, the agent's own folder
//! `<home>/profiles/<agent>/skills` over the library `<home>/skills`. skills_list and skill_view read them here, and a
//! turn's note tells the model of the skills its conversation has not been told of. Read from disk on every call, so a
//! skill added mid-conversation is there for the next one. An agent sees only the skills its stored role may start.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::json;

use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::{self, Turn};

/// The note rows the conversation already has, which its next request carries.
const TOLD: &str =
    "SELECT content FROM memory.messages WHERE conversation_id = $1 AND native ? 'skills'";

const NOTE: &str = "[LINA skills]\n\nSkills new to this conversation. Scan them before you reply, and load each one \
                    that fits the task, even partly, with skill_view(name): a skill holds the steps and conventions \
                    for its kind of work.\n";

/// The note of a goal's turn on the engine, which has no skills_list: the list that tool returns for a goal.
const LIBRARY_NOTE: &str = "[LINA skills]\n\nThe library skills a worker is given, each as its folder name and one \
                            line. These are the names a task in plan may carry: a name that is not here is refused, \
                            and no run is made. A subagent task names none. This list stands in for skills_list, \
                            which this session does not have.\n";

/// The longest description of a note line, in characters.
const NOTE_DESCRIPTION: usize = 60;

/// One skill: its folder and what its SKILL.md says.
pub struct Skill {
    pub description: String,
    /// The folder that holds SKILL.md.
    pub dir: PathBuf,
    pub name: String,
    /// The variables the skill needs set, in the order its frontmatter gives them.
    pub required: Vec<Required>,
    /// The names it gives that no answer may set ([`settable`]), in its order.
    pub unsettable: Vec<String>,
    /// The roles that may start the skill; None is every role, and an empty list none, a skill only the person starts.
    pub roles: Option<Vec<String>>,
    /// The whole SKILL.md; empty when it is not readable text.
    pub text: String,
}

/// A variable a skill needs, and what to tell the person who is asked for it.
pub struct Required {
    pub name: String,
    pub prompt: Option<String>,
}

/// What a name resolves to: one skill, or the folders of the tier where several share it.
pub enum Found {
    One(Skill),
    Many(Vec<PathBuf>),
}

/// The part of the frontmatter the core reads; the rest of the Python frontmatter is not read.
#[derive(Deserialize)]
struct Frontmatter {
    description: Option<String>,
    name: Option<String>,
    #[serde(default)]
    required_environment_variables: Vec<Variable>,
    roles: Option<Vec<String>>,
    /// The skill set's mark of a skill only the person starts; it reads as `roles: []`.
    #[serde(rename = "disable-model-invocation", default)]
    person_only: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Variable {
    Name(String),
    Named {
        name: String,
        prompt: Option<String>,
    },
}

/// The tiers, highest first.
pub fn folders(home: &Path, agent: &AgentId) -> [PathBuf; 2] {
    [
        home.join("profiles").join(agent.as_str()).join("skills"),
        home.join("skills"),
    ]
}

/// Every skill name of the agent and what it resolves to, without the skills its `role` may not start. The first tier
/// that holds a name decides: a lower tier is not consulted, so a name two folders share in that tier stays ambiguous
/// rather than falling through to a guess, and a skill the role may not start hides the lower tier's skill of its name.
pub fn resolve(home: &Path, agent: &AgentId, role: &str) -> BTreeMap<String, Found> {
    let mut resolved = BTreeMap::new();
    for folder in folders(home, agent) {
        let mut dirs = Vec::new();
        walk(&folder, &mut dirs);
        let mut tier: BTreeMap<String, Vec<Skill>> = BTreeMap::new();
        for dir in dirs {
            let skill = read(dir);
            tier.entry(skill.name.clone()).or_default().push(skill);
        }
        for (name, skills) in tier {
            resolved
                .entry(name)
                .or_insert_with(|| match <[Skill; 1]>::try_from(skills) {
                    Ok([skill]) => Found::One(skill),
                    Err(skills) => Found::Many(skills.into_iter().map(|skill| skill.dir).collect()),
                });
        }
    }
    resolved.retain(|_, found| match found {
        Found::One(skill) => allows(skill.roles.as_ref(), role),
        Found::Many(_) => true,
    });
    resolved
}

/// The library skills a worker is given, named by folder under `<home>/skills`, without the ones `role` may not start.
/// A profile skill is not here. The claim looks up the folder name in this folder, not a frontmatter name. A name two
/// folders share is left out. Each description is on one line.
pub fn worker_index(home: &Path, role: &str) -> BTreeMap<String, String> {
    let mut dirs = Vec::new();
    walk(&home.join("skills"), &mut dirs);
    let mut tier: BTreeMap<String, Vec<Skill>> = BTreeMap::new();
    for dir in dirs {
        let name = dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        tier.entry(name).or_default().push(read(dir));
    }
    tier.into_iter()
        .filter_map(|(name, skills)| {
            let Ok([skill]) = <[Skill; 1]>::try_from(skills) else {
                return None;
            };
            allows(skill.roles.as_ref(), role).then(|| (name, one_line(&skill.description)))
        })
        .collect()
}

/// The first of `names` that [`worker_index`] does not hold. An empty list names nothing.
pub fn missing(home: &Path, role: &str, names: &[&str]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let index = worker_index(home, role);
    names
        .iter()
        .find(|name| !index.contains_key(**name))
        .map(|name| (*name).to_owned())
}

/// Whether `role` may start the skill whose SKILL.md is `text`, by the same reading [`resolve`] uses. No frontmatter,
/// or frontmatter with no `roles`, is every role. `disable-model-invocation: true` is none.
pub fn role_may_start(text: &str, role: &str) -> bool {
    let roles = frontmatter(text).as_ref().and_then(marked_roles);
    allows(roles.as_ref(), role)
}

/// The name of the skill that holds `path` when `role` may not start it, by the reading [`resolve`] uses: the skill
/// is the first folder with a SKILL.md on the way from a skills folder of `home`, the library or any agent's own, down
/// to `path`. None for a path in no skill, and for one in a skill the role may start. On the engine a skill is read
/// as a file, so this is what keeps a role's skills to that role there.
pub fn kept_from(home: &Path, path: &Path, role: &str) -> Option<String> {
    let below = path.strip_prefix(home).ok()?;
    let inside = match below.strip_prefix("skills") {
        Ok(inside) => inside,
        Err(_) => {
            let mut own = below.strip_prefix("profiles").ok()?.components();
            own.next()?;
            own.as_path().strip_prefix("skills").ok()?
        }
    };
    let mut dir = path
        .ancestors()
        .nth(inside.components().count())?
        .to_path_buf();
    for part in inside.components() {
        dir.push(part);
        if dir.join("SKILL.md").is_file() {
            let skill = read(dir);
            return (!allows(skill.roles.as_ref(), role)).then_some(skill.name);
        }
    }
    None
}

fn marked_roles(front: &Frontmatter) -> Option<Vec<String>> {
    if front.person_only {
        Some(Vec::new())
    } else {
        front.roles.clone()
    }
}

fn allows(roles: Option<&Vec<String>>, role: &str) -> bool {
    roles.is_none_or(|roles| roles.iter().any(|allowed| allowed == role))
}

/// The skill folders under `dir`, in path order. A missing folder holds none; a dot folder and a symlinked one are
/// passed over, and a skill's own folders are not searched for more skills.
fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && !entry.file_name().as_encoded_bytes().starts_with(b".")
        })
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for child in children {
        if child.join("SKILL.md").is_file() {
            found.push(child);
        } else {
            walk(&child, found);
        }
    }
}

fn read(dir: PathBuf) -> Skill {
    let text = fs::read_to_string(dir.join("SKILL.md")).unwrap_or_default();
    let frontmatter = frontmatter(&text);
    let name = frontmatter
        .as_ref()
        .and_then(|front| front.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            dir.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
    let roles = frontmatter.as_ref().and_then(marked_roles);
    let (description, variables) = frontmatter.map_or_else(Default::default, |front| {
        (
            front.description.unwrap_or_default(),
            front.required_environment_variables,
        )
    });
    let (required, unsettable): (Vec<Required>, Vec<Required>) = variables
        .into_iter()
        .map(|variable| match variable {
            Variable::Name(name) => Required { name, prompt: None },
            Variable::Named { name, prompt } => Required { name, prompt },
        })
        .partition(|variable| settable(&variable.name));
    Skill {
        description,
        dir,
        name,
        required,
        unsettable: unsettable
            .into_iter()
            .map(|variable| variable.name)
            .collect(),
        roles,
        text,
    }
}

/// The variables a command depends on that the core lets the engine inherit (docs/core/engine.md, "The engine's
/// environment"), and others a shell reads as it starts or as it splits words.
const KEPT: &[&str] = &[
    "PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR", "BASH_ENV", "ENV", "IFS", "SHELL", "PWD",
];

/// The prefixes of the variables of the dynamic loader and of LINA and the engine themselves.
const KEPT_PREFIXES: &[&str] = &["LD_", "LINA_", "PI_"];

/// Whether an answer may set a skill's variable `name`: a shell name, and none a command, the shell or the engine
/// depends on. A value set for such a name would change how every later command of the conversation runs.
pub fn settable(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|rest| rest.is_ascii_alphanumeric() || rest == '_')
        && !KEPT.contains(&name)
        && !KEPT_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// The YAML between a first line `---` and the next line that is `---`; None when there is none or it does not parse.
fn frontmatter(text: &str) -> Option<Frontmatter> {
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        return None;
    }
    let mut yaml = String::new();
    for line in lines {
        if line == "---" {
            return serde_norway::from_str(&yaml).ok();
        }
        yaml.push_str(line);
        yaml.push('\n');
    }
    None
}

/// Writes the turn's note: one user row, hidden from the person, that lists the skills the agent's `role` may start and
/// the conversation has not been told of yet. The system prompt stays as the conversation was created, so its cached prefix holds; a skill
/// added mid-conversation reaches the model once, here, and every later request carries the row as stored. Either loop
/// loads a skill it names with skill_view.
pub async fn note(
    transaction: &Transaction<'_>,
    home: &Path,
    turn: &Turn,
    role: &str,
) -> Result<(), StoreError> {
    let conversation = turn.conversation.to_string();
    let told: Vec<String> = transaction
        .query(TOLD, &[&conversation])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let told: HashSet<&str> = told.iter().flat_map(|content| content.lines()).collect();
    let fresh: Vec<String> = resolve(home, &turn.agent, role)
        .into_values()
        .filter_map(|found| match found {
            Found::One(skill) => Some(skill),
            Found::Many(_) => None,
        })
        .map(|skill| line(&skill))
        .filter(|line| !told.contains(line.as_str()))
        .collect();
    if fresh.is_empty() {
        return Ok(());
    }
    let content = format!("{NOTE}{}", fresh.join("\n"));
    talk::insert_note(transaction, turn, &content, json!({"skills": true})).await
}

/// Writes the note of a goal's turn on the engine, every time, since each such turn is a new session:
/// [`worker_index`], or that it is empty.
pub async fn library_note(
    transaction: &Transaction<'_>,
    home: &Path,
    turn: &Turn,
    role: &str,
) -> Result<(), StoreError> {
    let mut lines: Vec<String> = worker_index(home, role)
        .into_iter()
        .map(|(name, description)| format!("- {name}: {description}"))
        .collect();
    if lines.is_empty() {
        lines.push("The library holds none: name no skill.".to_owned());
    }
    let content = format!("{LIBRARY_NOTE}{}", lines.join("\n"));
    talk::insert_note(transaction, turn, &content, json!({"skills": true})).await
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `- name: description`, the description on one line and cut to NOTE_DESCRIPTION characters.
fn line(skill: &Skill) -> String {
    let description = one_line(&skill.description);
    if description.is_empty() {
        return format!("- {}", skill.name);
    }
    if description.chars().count() <= NOTE_DESCRIPTION {
        return format!("- {}: {description}", skill.name);
    }
    let cut: String = description.chars().take(NOTE_DESCRIPTION - 3).collect();
    format!("- {}: {}...", skill.name, cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::settable;

    #[test]
    fn a_shell_name_no_command_depends_on_is_settable_and_nothing_else_is() {
        for name in ["DEPLOY_TOKEN", "_token", "a1"] {
            assert!(settable(name), "{name}");
        }
        for name in [
            "",
            "1TOKEN",
            "DEPLOY-TOKEN",
            "A B",
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "BASH_ENV",
            "ENV",
            "IFS",
            "SHELL",
            "PWD",
            "LD_PRELOAD",
            "LINA_HOME",
            "PI_NATIVES_DIR",
        ] {
            assert!(!settable(name), "{name}");
        }
    }
}
