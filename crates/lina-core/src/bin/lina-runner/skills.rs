//! The skills of a run, written into the project skills folder of the tool the run starts, under work/. Each skill's
//! folder and name carry the prefix lina-, which keeps them apart from the skills of the repository.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use lina_core::artifacts;
use lina_core::run_skills::Skills;

use crate::tools::Tool;

/// The start of every folder and name the runner renders.
const PREFIX: &str = "lina-";

/// Beside work/: the folders, relative to work/, that the runner rendered for the task's last run.
const RECORD: &str = "skills.txt";

fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// Writes the skills for `tool` and returns the note the brief ends with. A checkout excludes them from git.
pub fn render(work: &Path, tool: &Tool, skills: &Skills, checkout: bool) -> io::Result<String> {
    // A tool with no project skills folder reads them where the brief says.
    let relative = tool.skills.unwrap_or("skills");
    // The checkout is the task's repository, and a link it holds must not lead the skills out of the task's folder, so
    // no part of the way is a link before anything is made on it.
    let mut dir = work.to_path_buf();
    for part in Path::new(relative).components() {
        dir.push(part);
        if fs::symlink_metadata(&dir).is_ok_and(|metadata| metadata.is_symlink()) {
            return Err(refused(format!("{relative} leads out of work/")));
        }
    }
    fs::create_dir_all(&dir)?;
    // A run of the same task may continue in this folder, so a skill the task no longer names must not linger. Only
    // what the runner itself rendered goes: the repository may hold lina- folders of its own.
    let record = work
        .parent()
        .expect("work/ is in its task's folder")
        .join(RECORD);
    for rendered in fs::read_to_string(&record).unwrap_or_default().lines() {
        let path = work.join(rendered);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path)?,
            Ok(_) => fs::remove_file(path)?,
            Err(_) => {}
        }
    }
    fs::remove_file(&record).or_else(|error| match error.kind() {
        io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    })?;
    let mut names = Vec::new();
    for skill in &skills.skills {
        let name = format!("{PREFIX}{}", skill.name);
        let folder = dir.join(&name);
        if fs::symlink_metadata(&folder).is_ok() {
            return Err(refused(format!(
                "the checkout already holds {relative}/{name}"
            )));
        }
        for file in &skill.files {
            if !artifacts::valid(&file.path) {
                return Err(refused(format!(
                    "the skill file path {:?} leaves its folder",
                    file.path
                )));
            }
            let path = folder.join(&file.path);
            fs::create_dir_all(
                path.parent()
                    .expect("a skill file is in its skill's folder"),
            )?;
            if file.path == "SKILL.md" {
                fs::write(path, renamed(&file.content, &name))?;
            } else {
                fs::write(path, &file.content)?;
            }
        }
        names.push(name);
    }
    let rendered: String = names
        .iter()
        .map(|name| format!("{relative}/{name}\n"))
        .collect();
    fs::write(&record, rendered)?;
    if checkout {
        exclude(work, &format!("/{relative}/{PREFIX}*/"))?;
    }
    Ok(format!(
        "\n\n## Skills\n\nThis run's skills, version {}, are in {relative}/: {}.\n",
        skills.version,
        names.join(", ")
    ))
}

/// SKILL.md with the `name:` of its frontmatter replaced, so the tool knows the skill by its prefixed name.
fn renamed(content: &[u8], name: &str) -> Vec<u8> {
    let mut renamed = Vec::new();
    let mut frontmatter = false;
    for (index, line) in content.split_inclusive(|&byte| byte == b'\n').enumerate() {
        let text = line.trim_ascii_end();
        if text == b"---" {
            // Only a fence on the first line opens the frontmatter.
            frontmatter = index == 0;
        } else if frontmatter && text.starts_with(b"name:") {
            renamed.extend_from_slice(format!("name: {name}").as_bytes());
            renamed.extend_from_slice(&line[text.len()..]);
            continue;
        }
        renamed.extend_from_slice(line);
    }
    renamed
}

/// Adds the line to the clone's own exclude file, once.
fn exclude(work: &Path, line: &str) -> io::Result<()> {
    let path = work.join(".git/info/exclude");
    let text = fs::read_to_string(&path)?;
    if text.lines().any(|had| had == line) {
        return Ok(());
    }
    let start = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    writeln!(OpenOptions::new().append(true).open(path)?, "{start}{line}")
}

#[cfg(test)]
mod tests {
    use lina_core::run_skills::{Skill, SkillFile};

    use super::*;
    use crate::tools::TOOLS;

    #[test]
    fn every_tool_renders_the_same_version_and_files() {
        let file = |path: &str, content: &[u8]| SkillFile {
            path: path.to_owned(),
            content: content.to_vec(),
        };
        let skill = |name: &str| Skill {
            name: name.to_owned(),
            files: vec![
                file(
                    "SKILL.md",
                    format!("---\nname: {name}\n---\nbody\n").as_bytes(),
                ),
                file("scripts/run.sh", b"#!/bin/sh\n\x00\xff\r\n"),
            ],
        };
        let skills = Skills {
            version: "v1".to_owned(),
            skills: vec![skill("a"), skill("b")],
        };
        let root = std::env::temp_dir().join(format!("lina-runner-skills-{}", std::process::id()));
        for tool in &TOOLS {
            let work = root.join(tool.name).join("work");
            let note = render(&work, tool, &skills, false).unwrap();
            assert!(note.contains("version v1,"), "{note}");
            assert!(note.contains("lina-a, lina-b."), "{note}");
            let dir = work.join(tool.skills.unwrap_or("skills"));
            for skill in &skills.skills {
                for source in skill.files.iter().filter(|file| file.path != "SKILL.md") {
                    let rendered = dir.join(format!("lina-{}", skill.name)).join(&source.path);
                    assert_eq!(fs::read(rendered).unwrap(), source.content);
                }
            }
        }
        assert!(root.join("aside/work/skills/lina-a/SKILL.md").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_repository_s_own_skills_stay_and_a_link_out_is_refused() {
        let skills = |name: &str| Skills {
            version: "v1".to_owned(),
            skills: vec![Skill {
                name: name.to_owned(),
                files: vec![SkillFile {
                    path: "SKILL.md".to_owned(),
                    content: b"body\n".to_vec(),
                }],
            }],
        };
        let root = std::env::temp_dir().join(format!("lina-runner-owned-{}", std::process::id()));
        let work = root.join("work");
        let owned = work.join(".claude/skills/lina-worker/SKILL.md");
        fs::create_dir_all(owned.parent().unwrap()).unwrap();
        fs::write(&owned, "the repository's\n").unwrap();
        let claude = &TOOLS[0];
        render(&work, claude, &skills("a"), false).unwrap();
        render(&work, claude, &skills("b"), false).unwrap();
        assert_eq!(fs::read_to_string(&owned).unwrap(), "the repository's\n");
        assert!(!work.join(".claude/skills/lina-a").exists());
        assert!(render(&work, claude, &skills("worker"), false).is_err());
        assert_eq!(fs::read_to_string(&owned).unwrap(), "the repository's\n");

        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let linked = root.join("linked");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&outside, linked.join(".claude")).unwrap();
        assert!(render(&linked, claude, &skills("a"), false).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }
}
