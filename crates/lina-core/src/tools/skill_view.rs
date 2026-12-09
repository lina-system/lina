//! skill_view: a skill's SKILL.md with the list of its other files, or one of those files (crate::skills). A skill
//! that needs a variable the person has not given the conversation asks them for it before the call runs, inline or as
//! a card (crate::host); the answer goes into the conversation's shell only (crate::shells), whose values the
//! conversation's commands get, so the value is in no row, event, log line or result, and a restart forgets it.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::ask::Question;
use crate::shells::Shells;
use crate::skills::{self, Found, Required, Skill};
use crate::store::AgentId;

/// The choice that leaves a variable unset.
const SKIP: &str = "Skip";

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.register(
        "skill_view",
        entry(View {
            agent: needs.agent.clone(),
            asked: Arc::default(),
            conversation: needs.conversation,
            home: needs.services.home.clone(),
            role: needs.role.to_owned(),
            shells: needs.services.shells.clone(),
        }),
    );
}

/// What a call reads the skills and the conversation's shell with.
#[derive(Clone)]
struct View {
    agent: AgentId,
    /// The variable each skill's question named, for the body that takes its answer. A reply's questions are all asked
    /// before any of its calls runs, so by then another call may have set that variable, and the skill's first unset
    /// one is no longer the one the person answered for.
    asked: Arc<Mutex<HashMap<String, String>>>,
    conversation: Uuid,
    home: PathBuf,
    /// The agent's stored role; a skill it may not start is refused as unknown.
    role: String,
    shells: Shells,
}

fn entry(view: View) -> Entry {
    let folders = skills::folders(&view.home, &view.agent);
    let asker = view.clone();
    Entry {
        description: "Load a skill: its instructions (SKILL.md) and the list of its other files. Pass file_path to read one of those files.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "The skill's name, as skills_list gives it"},
                "file_path": {"type": "string", "description": "A file inside the skill's folder, e.g. 'references/api.md'; omit for SKILL.md"},
                "ask": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Names of this skill's variables the person skipped earlier and now wants to give: each is asked again on a card. Omit unless the person asks to give one."
                }
            },
            "required": ["name"]
        }),
        step: Step::ReadingAFile,
        preview: Box::new(|args| match file_path(args) {
            Some(file_path) => format!("{} {file_path}", name(args)),
            None => name(args).to_owned(),
        }),
        sharing: Box::new(move |_| Sharing {
            paths: folders.to_vec(),
            writes: false,
        }),
        budget: Some(100_000),
        ask: Box::new(move |args| asker.question(args)),
        body: Box::new(move |args, answer, _, _| {
            let view = view.clone();
            Box::pin(async move { view.view(&args, answer) })
        }),
    }
}

fn name(args: &Value) -> &str {
    args["name"].as_str().unwrap_or_default().trim()
}

fn file_path(args: &Value) -> Option<&str> {
    args["file_path"].as_str()
}

/// The variable names the call asks to be asked for again; a value that is not a list of names asks for none.
fn ask_again(args: &Value) -> Vec<&str> {
    args["ask"]
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .collect()
        })
        .unwrap_or_default()
}

impl View {
    /// The skill `name` resolves to, or the refusal.
    fn skill(&self, name: &str) -> Result<Skill, String> {
        if name.is_empty() {
            return Err("skill_view requires a skill name.".to_owned());
        }
        match skills::resolve(&self.home, &self.agent, &self.role).remove(name) {
            Some(Found::One(skill)) => Ok(skill),
            Some(Found::Many(dirs)) => Err(format!(
                "Ambiguous skill name '{name}': {} different skills share this name in the same folder tier ({}). \
                 Refusing to guess; rename one so each name is unique.",
                dirs.len(),
                dirs.iter()
                    .map(|dir| dir.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            None => Err(format!(
                "Skill '{name}' not found. Use skills_list to see the skills."
            )),
        }
    }

    /// The first variable the skill needs that the conversation's shell does not have and the person did not choose to
    /// give no value, unless the call names it in `again`. A name in `again` that is not one of the skill's variables,
    /// or is given, or was never skipped, changes nothing.
    fn unset<'a>(&self, skill: &'a Skill, again: &[&str]) -> Option<&'a Required> {
        skill.required.iter().find(|variable| {
            !self.shells.has(self.conversation, &variable.name)
                && (!self.shells.declined(self.conversation, &variable.name)
                    || again.contains(&variable.name.as_str()))
        })
    }

    /// The question for the first unset variable of the skill a SKILL.md call names; one question per call. None once
    /// each is set or the person chose to give it no value and the call does not ask again (`ask`): the skill comes
    /// with its note, which says how to ask again.
    fn question(&self, args: &Value) -> Option<Question> {
        if file_path(args).is_some() {
            return None;
        }
        let skill = self.skill(name(args)).ok()?;
        let variable = self.unset(&skill, &ask_again(args))?;
        let prompt = variable
            .prompt
            .as_deref()
            .map(|prompt| prompt.trim().trim_end_matches('.'))
            .filter(|prompt| !prompt.is_empty())
            .unwrap_or("Enter its value");
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(skill.name.clone(), variable.name.clone());
        Some(Question::Clarify {
            question: format!(
                "The skill '{}' needs {}. {prompt}. Your answer is kept for this conversation's commands only and is \
                 not stored.",
                skill.name, variable.name
            ),
            choices: vec![SKIP.to_owned()],
            recommend: None,
            judgement: false,
            secret: Some(variable.name.clone()),
        })
    }

    fn view(&self, args: &Value, answer: Option<String>) -> Value {
        let skill = match self.skill(name(args)) {
            Ok(skill) => skill,
            Err(refusal) => return json!({"error": refusal}),
        };
        if let Some(file_path) = file_path(args) {
            return linked(&skill, file_path);
        }
        let value = answer
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != SKIP);
        let asked = self
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&skill.name);
        if let (Some(value), Some(variable)) = (value, asked) {
            self.shells.set(self.conversation, &variable, value);
        }
        self.whole(&skill)
    }

    /// SKILL.md with its folder and session filled in, the skill's other files, and what it still needs set.
    fn whole(&self, skill: &Skill) -> Value {
        let path = skill.dir.display().to_string();
        let content = skill
            .text
            .replace("${HERMES_SKILL_DIR}", &path)
            .replace("${HERMES_SESSION_ID}", &self.conversation.to_string());
        let mut linked_files = Vec::new();
        files(&skill.dir, Path::new(""), &mut linked_files);
        linked_files.retain(|file| file != "SKILL.md");
        linked_files.sort();
        let mut result = json!({
            "name": skill.name,
            "description": skill.description,
            "content": content,
            "path": path,
            "linked_files": linked_files,
        });
        let missing: Vec<&str> = skill
            .required
            .iter()
            .map(|variable| variable.name.as_str())
            .filter(|name| !self.shells.has(self.conversation, name))
            .collect();
        let mut notes = Vec::new();
        if !missing.is_empty() {
            let verb = if missing.len() == 1 { "is" } else { "are" };
            notes.push(format!(
                "Setup needed before using this skill: {} {verb} not set.",
                missing.join(", ")
            ));
            result["missing_environment_variables"] = json!(missing);
        }
        let skipped: Vec<&str> = missing
            .iter()
            .copied()
            .filter(|name| self.shells.declined(self.conversation, name))
            .collect();
        if !skipped.is_empty() {
            notes.push(format!(
                "The person skipped {}. If they want to give the value, call skill_view again with ask set to the \
                 variable names, for example ask: [\"{}\"]; that opens its card again.",
                skipped.join(", "),
                skipped[0]
            ));
        }
        if !skill.unsettable.is_empty() {
            notes.push(format!(
                "This skill names {} as a variable it needs, which cannot be set here: the name is not a shell \
                 variable name, or the commands of this conversation depend on that variable.",
                skill.unsettable.join(", ")
            ));
        }
        if !notes.is_empty() {
            result["note"] = json!(notes.join(" "));
        }
        result
    }
}

/// The regular files under `dir`, as paths relative to the skill's folder; a symlink is not followed.
fn files(dir: &Path, relative: &Path, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = relative.join(entry.file_name());
        if kind.is_dir() {
            files(&entry.path(), &path, found);
        } else if kind.is_file() {
            found.push(path.to_string_lossy().into_owned());
        }
    }
}

/// One file of the skill's folder. A path that leaves the folder is refused before it is looked for, and one that
/// leaves it through a symlink once it is found.
fn linked(skill: &Skill, file_path: &str) -> Value {
    let leaves = || json!({"error": format!("'{file_path}' leaves the skill's folder; pass a path inside it.")});
    let missing =
        || json!({"error": format!("File '{file_path}' not found in skill '{}'.", skill.name)});
    let relative = Path::new(file_path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return leaves();
    }
    let path = skill.dir.join(relative);
    if !path.is_file() {
        return missing();
    }
    let file = match (fs::canonicalize(&path), fs::canonicalize(&skill.dir)) {
        (Ok(file), Ok(dir)) if file.starts_with(&dir) => file,
        _ => return leaves(),
    };
    let Ok(bytes) = fs::read(&file) else {
        return missing();
    };
    match String::from_utf8(bytes) {
        Ok(content) => json!({"name": skill.name, "file": file_path, "content": content}),
        Err(_) => json!({"error": format!("File '{file_path}' is not text.")}),
    }
}
