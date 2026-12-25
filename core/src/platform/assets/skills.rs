//! Agent skills: `<home>/agents/<agent>/skills` over `<home>/skills`, read from disk each call.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::{self, Turn};

const NOTE: &str = "[LINA skills]\n\nSkills new to this conversation. Scan them before you reply, and load each one \
                    that fits the task, even partly, with skill_view(name): a skill holds the steps and conventions \
                    for its kind of work.\n";
const LIBRARY_NOTE: &str = "[LINA skills]\n\nThe library skills a worker is given, each as its folder name and one \
                            line. These are the names a task in plan may carry: a name that is not here is refused, \
                            and no run is made. This list stands in for skills_list, \
                            which this session does not have.\n";
const NOTE_DESCRIPTION: usize = 100;
/// Scalar-character cap on the skills index note (the bundled skills a conversation can see fit with headroom).
pub const SKILLS_NOTE_CAP: usize = 10_000;
const KEPT: &[&str] = &[
    "PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR", "BASH_ENV", "ENV", "IFS", "SHELL", "PWD",
];
const KEPT_PREFIXES: &[&str] = &["LD_", "LINA_", "PI_"];

pub struct Skill {
    pub description: String,
    /// What the conversation note says instead of the description.
    pub session_note: Option<String>,
    pub dir: PathBuf,
    pub name: String,
    pub required: Vec<Required>,
    pub unsettable: Vec<String>,
    /// None allows every role; an empty list allows none (person-only).
    pub roles: Option<Vec<String>>,
    pub text: String,
}

pub struct Required {
    pub name: String,
    pub prompt: Option<String>,
}

pub enum Found {
    One(Skill),
    Many(Vec<PathBuf>),
}

#[derive(Deserialize)]
struct Frontmatter {
    description: Option<String>,
    name: Option<String>,
    #[serde(default)]
    required_environment_variables: Vec<Variable>,
    roles: Option<Vec<String>>,
    #[serde(rename = "session-note")]
    session_note: Option<String>,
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

pub fn folders(home: &Path, agent: &AgentId) -> [PathBuf; 2] {
    [
        home.join("agents").join(agent.as_str()).join("skills"),
        home.join("skills"),
    ]
}

/// Content-addressed version of a skill folder from its sorted files.
pub fn version(dir: &Path) -> String {
    let mut paths = Vec::new();
    collect_files(dir, Path::new(""), &mut paths);
    paths.sort();
    let mut hasher = Sha256::new();
    for rel in paths {
        hasher.update(rel.as_bytes());
        hasher.update([0]);
        if let Ok(bytes) = fs::read(dir.join(&rel)) {
            hasher.update((bytes.len() as u64).to_be_bytes());
            hasher.update(bytes);
        }
    }
    base16ct::lower::encode_string(&hasher.finalize())
}

fn collect_files(dir: &Path, rel: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = rel.join(entry.file_name());
        if kind.is_dir() {
            collect_files(&entry.path(), &path, out);
        } else if kind.is_file() {
            out.push(path.to_string_lossy().into_owned());
        }
    }
}

/// First tier holding a name decides (ambiguous or disallowed skills stay there instead of falling through).
pub fn resolve(home: &Path, agent: &AgentId, role: &str) -> BTreeMap<String, Found> {
    let mut resolved = BTreeMap::new();
    for folder in folders(home, agent) {
        for (name, skills) in read_tier(&folder, false) {
            resolved
                .entry(name)
                .or_insert_with(|| match <[Skill; 1]>::try_from(skills) {
                    Ok([skill]) => Found::One(skill),
                    Err(skills) => Found::Many(skills.into_iter().map(|s| s.dir).collect()),
                });
        }
    }
    resolved.retain(|_, f| !matches!(f, Found::One(s) if !allows(s.roles.as_ref(), role)));
    resolved
}

/// Library skills under `<home>/skills` keyed by folder name; ambiguous names are omitted.
pub fn worker_index(home: &Path, role: &str) -> BTreeMap<String, String> {
    read_tier(&home.join("skills"), true)
        .into_iter()
        .filter_map(|(name, skills)| {
            let [skill] = <[Skill; 1]>::try_from(skills).ok()?;
            allows(skill.roles.as_ref(), role).then(|| (name, one_line(&skill.description)))
        })
        .collect()
}

/// Only explicit multi-model requests belong in the goal's index. The kit supplies the rest.
pub const GATED: [&str; 3] = ["arena", "swarm", "interrogate"];

pub fn goal_index(home: &Path, _role: &str) -> BTreeMap<String, String> {
    let mut index = BTreeMap::new();
    for (name, skills) in read_tier(&home.join("skills"), true) {
        if GATED.contains(&name.as_str())
            && let Ok([skill]) = <[Skill; 1]>::try_from(skills)
        {
            index.insert(name, one_line(&skill.description));
        }
    }
    index
}

pub fn missing(home: &Path, role: &str, names: &[&str]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let index = worker_index(home, role);
    names
        .iter()
        .find(|n| !index.contains_key(**n))
        .map(|n| (*n).to_owned())
}

pub fn role_may_start(text: &str, role: &str) -> bool {
    let roles = frontmatter(text).as_ref().and_then(marked_roles);
    allows(roles.as_ref(), role)
}

/// Name of the skill holding `path` when `role` may not start it (guards raw file reads on the engine).
pub fn kept_from(home: &Path, path: &Path, role: &str) -> Option<String> {
    let below = path.strip_prefix(home).ok()?;
    let inside = match below.strip_prefix("skills") {
        Ok(inside) => inside,
        Err(_) => {
            let mut own = below.strip_prefix("agents").ok()?.components();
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

fn read_tier(folder: &Path, by_folder: bool) -> BTreeMap<String, Vec<Skill>> {
    let mut dirs = Vec::new();
    walk(folder, &mut dirs);
    let mut tier: BTreeMap<String, Vec<Skill>> = BTreeMap::new();
    for dir in dirs {
        let skill = read(dir);
        let key = if by_folder {
            dir_name(&skill.dir)
        } else {
            skill.name.clone()
        };
        tier.entry(key).or_default().push(skill);
    }
    tier
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn marked_roles(front: &Frontmatter) -> Option<Vec<String>> {
    front
        .person_only
        .then(Vec::new)
        .or_else(|| front.roles.clone())
}

fn allows(roles: Option<&Vec<String>>, role: &str) -> bool {
    roles.is_none_or(|r| r.iter().any(|allowed| allowed == role))
}

/// Skips dot folders, symlinks (`file_type().is_dir()`), and folders inside a skill.
fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|k| k.is_dir())
                && !e.file_name().as_encoded_bytes().starts_with(b".")
        })
        .map(|e| e.path())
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
    let front = frontmatter(&text);
    let name = front
        .as_ref()
        .and_then(|f| f.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| dir_name(&dir));
    let roles = front.as_ref().and_then(marked_roles);
    let (description, session_note, vars) = front.map_or_else(Default::default, |f| {
        (
            f.description.unwrap_or_default(),
            f.session_note,
            f.required_environment_variables,
        )
    });
    let (required, unsettable): (Vec<Required>, Vec<Required>) = vars
        .into_iter()
        .map(|v| match v {
            Variable::Name(name) => Required { name, prompt: None },
            Variable::Named { name, prompt } => Required { name, prompt },
        })
        .partition(|v| settable(&v.name));
    Skill {
        description,
        session_note,
        dir,
        name,
        required,
        unsettable: unsettable.into_iter().map(|v| v.name).collect(),
        roles,
        text,
    }
}

/// Shell-safe identifier that commands, the shell, loader, LINA, and the engine do not depend on.
pub fn settable(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEPT.contains(&name)
        && !KEPT_PREFIXES.iter().any(|p| name.starts_with(p))
}

pub(crate) fn frontmatter_yaml(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        return None;
    }
    let mut yaml = String::new();
    for line in lines {
        if line == "---" {
            return Some(yaml);
        }
        yaml.push_str(line);
        yaml.push('\n');
    }
    None
}

/// The text of a page below its front matter.
pub(crate) fn page_body(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(text, |(_, body)| body)
}

pub(crate) fn related_skills_in(front: &serde_norway::Value) -> Vec<String> {
    front["metadata"]["hermes"]["related_skills"]
        .as_sequence()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str().map(str::to_owned))
        .collect()
}

fn frontmatter(text: &str) -> Option<Frontmatter> {
    serde_norway::from_str(&frontmatter_yaml(text)?).ok()
}

fn skills_omitted(count: usize) -> String {
    if count == 1 {
        "1 more skill does not fit here and is not shown.".to_owned()
    } else {
        format!("{count} more skills do not fit here and are not shown.")
    }
}

/// Fits whole skill index lines inside [`SKILLS_NOTE_CAP`] scalar characters, leaving an omission
/// line counted inside that same budget when any skill does not fit.
pub fn fit_skills_note(prefix: &str, lines: &[String]) -> (String, usize, usize) {
    if lines.is_empty() {
        return (String::new(), 0, 0);
    }
    let all = format!("{prefix}{}", lines.join("\n"));
    if all.chars().count() <= SKILLS_NOTE_CAP {
        return (all, lines.len(), 0);
    }
    let max_tail = skills_omitted(lines.len()).chars().count() + 1;
    let room = SKILLS_NOTE_CAP.saturating_sub(max_tail);
    let mut size = prefix.chars().count();
    let mut kept = 0usize;
    let mut body = String::new();
    for line in lines {
        let sep = usize::from(kept > 0);
        let next = size + sep + line.chars().count();
        if next > room {
            break;
        }
        if kept > 0 {
            body.push('\n');
        }
        body.push_str(line);
        size = next;
        kept += 1;
    }
    let omitted = lines.len() - kept;
    let tail = skills_omitted(omitted);
    let rendered = if kept == 0 {
        format!("{prefix}{tail}")
    } else {
        format!("{prefix}{body}\n{tail}")
    };
    (rendered, kept, omitted)
}

async fn insert_skills_note(
    transaction: &Transaction<'_>,
    turn: &Turn,
    prefix: &str,
    lines: Vec<String>,
) -> Result<(), StoreError> {
    let (content, _, _) = fit_skills_note(prefix, &lines);
    if content.is_empty() {
        return Ok(());
    }
    talk::insert_note(transaction, turn, &content, json!({"skills": true})).await
}

/// Inserts a hidden user note listing allowed skills not yet told in this conversation (keeps system prompt cached).
pub async fn note(
    transaction: &Transaction<'_>,
    home: &Path,
    turn: &Turn,
    role: &str,
) -> Result<(), StoreError> {
    let told = talk::queries::skills_told(transaction, &turn.conversation.to_string()).await?;
    let told: HashSet<&str> = told.iter().flat_map(|c| c.lines()).collect();
    let fresh: Vec<String> = resolve(home, &turn.agent, role)
        .into_values()
        .filter_map(|f| match f {
            Found::One(s) => Some(line(&s)),
            Found::Many(_) => None,
        })
        .filter(|l| !told.contains(l.as_str()))
        .collect();
    if fresh.is_empty() {
        return Ok(());
    }
    let (_, kept, omitted) = fit_skills_note(NOTE, &fresh);
    if kept == 0 && omitted > 0 && told.contains(skills_omitted(omitted).as_str()) {
        return Ok(());
    }
    insert_skills_note(transaction, turn, NOTE, fresh).await
}

/// Writes the goal session's skill list every turn (each goal turn starts a fresh engine session).
pub async fn library_note(
    transaction: &Transaction<'_>,
    home: &Path,
    turn: &Turn,
    role: &str,
) -> Result<(), StoreError> {
    let mut lines: Vec<String> = goal_index(home, role)
        .into_iter()
        .map(|(name, desc)| format!("- {name}: {desc}"))
        .collect();
    if lines.is_empty() {
        lines.push("The library holds none: name no skill.".to_owned());
    }
    insert_skills_note(transaction, turn, LIBRARY_NOTE, lines).await
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn line(skill: &Skill) -> String {
    let desc = one_line(skill.session_note.as_deref().unwrap_or(&skill.description));
    if desc.is_empty() {
        return format!("- {}", skill.name);
    }
    if desc.chars().count() <= NOTE_DESCRIPTION {
        return format!("- {}: {desc}", skill.name);
    }
    let cut: String = desc.chars().take(NOTE_DESCRIPTION - 3).collect();
    format!("- {}: {}...", skill.name, cut.trim_end())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use uuid::Uuid;

    use super::{settable, version};

    #[test]
    fn a_skill_folder_keeps_its_known_version() {
        let dir = std::env::temp_dir().join(format!("lina-skill-version-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "steps\n").unwrap();
        let found = version(&dir);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            found,
            "8ed3dcb01c9557c767386e6be3b2bfbdf4cb14388ed622db4cd7e9c2e0f55d35"
        );
    }

    #[test]
    fn a_shell_name_no_command_depends_on_is_settable_and_nothing_else_is() {
        for name in ["DEPLOY_TOKEN", "_token", "a1"] {
            assert!(settable(name), "{name}");
        }
        for name in "|1TOKEN|DEPLOY-TOKEN|A B|PATH|HOME|USER|LANG|LC_ALL|TMPDIR|BASH_ENV|ENV|IFS|SHELL|PWD|LD_PRELOAD|LINA_HOME|PI_CONFIG_DIR|LINA_AGENT_RUNTIME_NATIVES_DIR|LINA_ENGINE_NATIVES_DIR".split('|') {
            assert!(!settable(name), "{name}");
        }
    }
}
