//! The skills a run needs, as the claim's answer carries them: the files of each skill its task names, and of each
//! skill those call, read from the core's skills folder (`<LINA home>/skills`). One version names the whole folder, so
//! every tool that renders a skill renders the same text.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::{fs, io};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_norway::Value;
use sha2::{Digest, Sha256};

/// The skills of one run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skills {
    /// The version of the core's skills folder the files were read from.
    pub version: String,
    pub skills: Vec<Skill>,
}

/// One skill: a folder that holds a SKILL.md, named by the folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub files: Vec<SkillFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFile {
    /// Relative to the skill's folder, with `/` between its parts.
    pub path: String,
    /// Whether any execute bit is set on the file in the core's skills folder. The runner never sees that folder, so
    /// the claim carries the bit and sets it on the file it writes.
    pub executable: bool,
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    pub content: Vec<u8>,
}

pub(crate) fn encode<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&STANDARD.encode(bytes))
}

pub(crate) fn decode<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let text = String::deserialize(deserializer)?;
    STANDARD.decode(text).map_err(serde::de::Error::custom)
}

/// Why a run cannot be given its skills.
#[derive(Debug, thiserror::Error)]
pub enum GatherError {
    #[error("the skill {0} is not in the core's skills folder")]
    Missing(String),
    #[error("the skill {0} is not one the agent's role may start")]
    Role(String),
    #[error("the core's skills folder holds more than one skill {0}")]
    Ambiguous(String),
    #[error("the core's skills folder was not read: {0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Frontmatter(String),
}

/// Every skill of the folder by its name, each with its files in path order.
type Folder = BTreeMap<String, Vec<SkillFile>>;

/// The skills `names` names, in that order, then those they call, breadth first, each once. A folder that does not
/// exist holds no skill. `may_start` sees the skill's name and its SKILL.md. A skill it refuses is not given, and
/// neither is a skill that one calls.
pub fn gather(
    folder: &Path,
    names: &[String],
    may_start: impl Fn(&str, &str) -> bool,
) -> Result<Skills, GatherError> {
    let mut all = Folder::new();
    if folder.try_exists()? {
        scan(folder, &mut all)?;
    }
    let version = version(&all);
    let mut wanted: Vec<String> = Vec::new();
    for name in names {
        if !wanted.contains(name) {
            wanted.push(name.clone());
        }
    }
    let mut skills = Vec::new();
    while let Some(name) = wanted.get(skills.len()).cloned() {
        let Some(files) = all.get(&name) else {
            return Err(GatherError::Missing(name));
        };
        let text = files
            .iter()
            .find(|file| file.path == "SKILL.md")
            .map(|file| String::from_utf8_lossy(&file.content))
            .unwrap_or_default();
        if !may_start(&name, &text) {
            return Err(GatherError::Role(name));
        }
        for called in calls(&name, files)? {
            if !wanted.contains(&called) {
                wanted.push(called);
            }
        }
        skills.push(Skill {
            files: files.clone(),
            name,
        });
    }
    Ok(Skills { version, skills })
}

/// Adds the skills under `folder`. A skill's own folders are its files, never more skills.
fn scan(folder: &Path, all: &mut Folder) -> Result<(), GatherError> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        if !path.join("SKILL.md").is_file() {
            scan(&path, all)?;
            continue;
        }
        let mut files = Vec::new();
        read(&path, "", &mut files)?;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        if all.insert(name.clone(), files).is_some() {
            return Err(GatherError::Ambiguous(name));
        }
    }
    Ok(())
}

/// Adds the regular files under `folder`, their paths led by `prefix`.
fn read(folder: &Path, prefix: &str, files: &mut Vec<SkillFile>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        let path = format!("{prefix}{name}");
        if kind.is_dir() {
            read(&entry.path(), &format!("{path}/"), files)?;
        } else if kind.is_file() {
            let path_on_disk = entry.path();
            files.push(SkillFile {
                path,
                executable: fs::metadata(&path_on_disk)?.permissions().mode() & 0o111 != 0,
                content: fs::read(path_on_disk)?,
            });
        }
    }
    Ok(())
}

/// The skills a skill calls: `metadata.hermes.related_skills` of its SKILL.md's frontmatter.
fn calls(name: &str, files: &[SkillFile]) -> Result<Vec<String>, GatherError> {
    let Some(file) = files.iter().find(|file| file.path == "SKILL.md") else {
        return Ok(Vec::new());
    };
    let text = String::from_utf8_lossy(&file.content);
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        return Ok(Vec::new());
    }
    let mut yaml = String::new();
    loop {
        match lines.next() {
            Some("---") => break,
            Some(line) => {
                yaml.push_str(line);
                yaml.push('\n');
            }
            None => return Ok(Vec::new()),
        }
    }
    let front: Value = serde_norway::from_str(&yaml).map_err(|error| {
        GatherError::Frontmatter(format!(
            "the frontmatter of the skill {name} does not parse: {error}"
        ))
    })?;
    Ok(front["metadata"]["hermes"]["related_skills"]
        .as_sequence()
        .into_iter()
        .flatten()
        .filter_map(|called| called.as_str().map(str::to_owned))
        .collect())
}

/// The first 8 bytes, in hex, of a sha256 over every skill of the folder: one folder state is one version, whatever
/// the task.
fn version(all: &Folder) -> String {
    let mut hash = Sha256::new();
    for (name, files) in all {
        for file in files {
            hash.update(name.as_bytes());
            hash.update([0]);
            hash.update(file.path.as_bytes());
            hash.update([0]);
            hash.update([u8::from(file.executable)]);
            hash.update((file.content.len() as u64).to_le_bytes());
            hash.update(&file.content);
        }
    }
    hash.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A skills folder in which `plan` calls `review`.
    fn folder(review: bool) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "lina-core-skills-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let write = |skill: &str, text: &str| {
            fs::create_dir_all(folder.join(skill)).unwrap();
            fs::write(folder.join(skill).join("SKILL.md"), text).unwrap();
        };
        write(
            "work/plan",
            "---\nmetadata:\n  hermes:\n    related_skills: [review]\n---\n",
        );
        if review {
            write("review", "# Review\n");
        }
        folder
    }

    #[test]
    fn a_called_skill_comes_with_its_caller() {
        let folder = folder(true);
        let given = gather(&folder, &["plan".to_owned()], |_, _| true).unwrap();
        let names: Vec<_> = given.skills.iter().map(|skill| &skill.name).collect();
        assert_eq!(names, ["plan", "review"]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_called_skill_that_is_not_there_is_missing() {
        let folder = folder(false);
        let error = gather(&folder, &["plan".to_owned()], |_, _| true).unwrap_err();
        assert!(matches!(error, GatherError::Missing(name) if name == "review"));
        fs::remove_dir_all(folder).unwrap();
    }
}
