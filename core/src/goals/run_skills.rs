//! Skills shipped in a run claim (`<LINA home>/skills`), versioned as one folder hash.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::{fs, io};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_norway::Value;
use sha2::{Digest, Sha256};

use crate::goals::{Needs, TaskNeeds};
use crate::skills::frontmatter_yaml;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skills {
    pub version: String,
    pub skills: Vec<Skill>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub files: Vec<SkillFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFile {
    pub path: String,
    /// Preserved across the node boundary because the node never sees the core's skills folder.
    pub executable: bool,
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    pub content: Vec<u8>,
}

pub(crate) fn encode<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&STANDARD.encode(bytes))
}

pub(crate) fn decode<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    STANDARD
        .decode(String::deserialize(deserializer)?)
        .map_err(serde::de::Error::custom)
}

#[derive(Debug, thiserror::Error)]
pub enum GatherError {
    #[error("the skill {0} is not in the core's skills folder")]
    Missing(String),
    #[error("the skill {0} is not one the agent's role may start")]
    Role(String),
    #[error("the skill {0} is for a machine's human user and is never given to a run")]
    Withheld(String),
    #[error("the {kind} kit is unavailable: {code}: {reason}")]
    Unavailable {
        kind: String,
        code: String,
        reason: String,
    },
    #[error("the core's skills folder holds more than one skill {0}")]
    Ambiguous(String),
    #[error("the core's skills folder was not read: {0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Frontmatter(String),
}

pub struct Folder {
    pub version: String,
    all: BTreeMap<String, Vec<SkillFile>>,
}

impl Folder {
    pub(crate) fn from_snapshot(saved: Skills) -> Self {
        Self {
            version: saved.version,
            all: saved
                .skills
                .into_iter()
                .map(|s| (s.name, s.files))
                .collect(),
        }
    }

    pub fn from_entries(all: BTreeMap<String, Vec<SkillFile>>) -> Self {
        Self {
            version: version(&all),
            all,
        }
    }

    pub fn entries(&self) -> &BTreeMap<String, Vec<SkillFile>> {
        &self.all
    }

    pub fn read(folder: &Path) -> Result<Self, GatherError> {
        let mut all = BTreeMap::new();
        if folder.try_exists()? {
            scan(folder, &mut all)?;
        }
        Ok(Folder {
            version: version(&all),
            all,
        })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.all.keys().map(String::as_str)
    }

    /// A `lina-engine` run's skills are its kit's, given by the task's kind of work and not by the goal agent's role
    /// (#538): the kit refuses a skill it withholds when the run is given (`goals::worker::kit`).
    pub(crate) fn requirements(
        &self,
        names: &[String],
        role: &str,
        own: &Needs,
        tool: Option<&str>,
        task: super::guidance::Task,
    ) -> Result<TaskNeeds, String> {
        let engine = tool == Some(super::node_tools::ENGINE);
        let selected = self
            .gather(names, |_, text| {
                engine || crate::skills::role_may_start(text, role)
            })
            .map_err(|error| error.to_string())?;
        let mut needs = join(own, tool, &selected)?;
        if engine && let Some(manifest) = super::kit::selected(task, names) {
            needs.joined = needs.joined.with(&manifest.machine).map_err(|conflict| {
                conflict.describe(&format!("the {} kit", manifest.kind.as_str()))
            })?;
        }
        Ok(needs)
    }

    /// Breadth-first closure of `names` and their `related_skills`, checking `may_start` on every skill.
    pub fn gather(
        &self,
        names: &[String],
        may_start: impl Fn(&str, &str) -> bool,
    ) -> Result<Skills, GatherError> {
        let mut wanted = Vec::new();
        for name in names {
            push_unique(&mut wanted, name);
        }
        let mut skills = Vec::new();
        while let Some(name) = wanted.get(skills.len()).cloned() {
            let files = self
                .all
                .get(&name)
                .ok_or_else(|| GatherError::Missing(name.clone()))?;
            let text = files
                .iter()
                .find(|f| f.path == "SKILL.md")
                .map(|f| String::from_utf8_lossy(&f.content))
                .unwrap_or_default();
            if !may_start(&name, &text) {
                return Err(GatherError::Role(name));
            }
            for called in calls(&name, files)? {
                push_unique(&mut wanted, &called);
            }
            skills.push(Skill {
                files: files.clone(),
                name,
            });
        }
        Ok(Skills {
            version: self.version.clone(),
            skills,
        })
    }
}

fn push_unique(wanted: &mut Vec<String>, name: &str) {
    if !wanted.iter().any(|w| w == name) {
        wanted.push(name.to_owned());
    }
}

fn scan(folder: &Path, all: &mut BTreeMap<String, Vec<SkillFile>>) -> Result<(), GatherError> {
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
            let on_disk = entry.path();
            files.push(SkillFile {
                path,
                executable: fs::metadata(&on_disk)?.permissions().mode() & 0o111 != 0,
                content: fs::read(on_disk)?,
            });
        }
    }
    Ok(())
}

fn calls(name: &str, files: &[SkillFile]) -> Result<Vec<String>, GatherError> {
    let front = front(name, files).map_err(GatherError::Frontmatter)?;
    Ok(crate::skills::related_skills_in(&front))
}

fn front(name: &str, files: &[SkillFile]) -> Result<Value, String> {
    let Some(file) = files.iter().find(|f| f.path == "SKILL.md") else {
        return Ok(Value::Null);
    };
    let Some(yaml) = frontmatter_yaml(&String::from_utf8_lossy(&file.content)) else {
        return Ok(Value::Null);
    };
    serde_norway::from_str(&yaml)
        .map_err(|e| format!("the frontmatter of the skill {name} does not parse: {e}"))
}

pub fn join(own: &Needs, tool: Option<&str>, skills: &Skills) -> Result<TaskNeeds, String> {
    let mut joined = own.with_tool(tool)?;
    for skill in &skills.skills {
        let front = front(&skill.name, &skill.files)?;
        if !front["needs"].is_null() {
            let needs = serde_norway::from_value::<Needs>(front["needs"].clone())
                .map_err(|e| format!("the needs of the skill {}: {e}", skill.name))?;
            joined = joined
                .with(&needs)
                .map_err(|conflict| conflict.describe(&format!("the skill {}", skill.name)))?;
        }
    }
    Ok(TaskNeeds {
        instruction: None,
        replaces: None,
        review_of: None,
        own: own.clone(),
        joined,
        skills: Some(skills.version.clone()),
        work_kit: None,
        work_size: None,
        no_wake: false,
        paths: Vec::new(),
        at_delivery: false,
        delivery_check: None,
    })
}

fn version(all: &BTreeMap<String, Vec<SkillFile>>) -> String {
    let mut hash = Sha256::new();
    for (name, files) in all {
        for f in files {
            hash.update(name.as_bytes());
            hash.update([0]);
            hash.update(f.path.as_bytes());
            hash.update([0, u8::from(f.executable)]);
            hash.update((f.content.len() as u64).to_le_bytes());
            hash.update(&f.content);
        }
    }
    base16ct::lower::encode_string(&hash.finalize())[..16].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_gather(review: bool) -> Result<Skills, GatherError> {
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
        let res = Folder::read(&folder)
            .unwrap()
            .gather(&["plan".to_owned()], |_, _| true);
        fs::remove_dir_all(folder).unwrap();
        res
    }

    #[test]
    fn a_called_skill_comes_with_its_caller() {
        let names: Vec<_> = test_gather(true)
            .unwrap()
            .skills
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["plan", "review"]);
    }

    #[test]
    fn only_the_task_s_own_needs_ask_for_a_preview() {
        let skill = |front: &str| Skills {
            version: "v1".into(),
            skills: vec![Skill {
                name: "web".into(),
                files: vec![SkillFile {
                    path: "SKILL.md".into(),
                    executable: false,
                    content: format!("---\n{front}---\n# Web\n").into_bytes(),
                }],
            }],
        };
        let asked = Needs {
            preview: true,
            ..Needs::NONE
        };
        let by_skill = skill("needs:\n  preview: true\n  steady: true\n");
        let unasked = join(&Needs::NONE, Some("claude"), &by_skill).unwrap();
        assert!(unasked.joined.steady, "a skill's other needs still join");
        assert!(!unasked.own.preview && !unasked.joined.preview);
        let kept = join(&asked, Some("claude"), &skill("name: web\n")).unwrap();
        assert!(
            kept.own.preview && kept.joined.preview,
            "a rejoin keeps the task's own ask"
        );
    }

    #[test]
    fn a_skill_marked_for_no_model_joins_an_engine_task_and_no_other() {
        let library =
            Folder::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills")).unwrap();
        let arena = ["arena".to_owned()];
        let engine = library.requirements(
            &arena,
            "lead",
            &Needs::NONE,
            Some(crate::goals::node_tools::ENGINE),
            crate::goals::guidance::Task::Code,
        );
        assert_eq!(
            engine.unwrap().skills.as_deref(),
            Some(library.version.as_str())
        );
        let other = library.requirements(
            &arena,
            "lead",
            &Needs::NONE,
            Some("claude"),
            crate::goals::guidance::Task::Code,
        );
        assert!(other.unwrap_err().contains("arena"));
    }

    #[test]
    fn engine_requirements_join_the_selected_kit_manifest_machine_needs() {
        let library =
            Folder::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills")).unwrap();
        let transcribe = ["transcribe".to_owned()];
        let joined = library
            .requirements(
                &transcribe,
                "lead",
                &Needs::NONE,
                Some(crate::goals::node_tools::ENGINE),
                crate::goals::guidance::Task::Other,
            )
            .unwrap();
        assert_eq!(joined.joined.gpu_memory, Some(8000));
        assert!(joined.joined.steady);
        let generic = library
            .requirements(
                &["tdd".to_owned()],
                "lead",
                &Needs::NONE,
                Some(crate::goals::node_tools::ENGINE),
                crate::goals::guidance::Task::Other,
            )
            .unwrap();
        assert_eq!(generic.joined.gpu_memory, None);
        assert!(!generic.joined.steady);
    }

    #[test]
    fn a_called_skill_that_is_not_there_is_missing() {
        assert!(
            matches!(test_gather(false).unwrap_err(), GatherError::Missing(n) if n == "review")
        );
    }
}
