//! The skills of a run, written into the project skills folder of the tool the run starts, under work/. Each skill's
//! folder and name carry the prefix lina-, which keeps them apart from the skills of the repository.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lina_core::artifacts;
use lina_core::run_skills::Skills;

use lina_core::runner_tools::{TOOLS, Tool};

/// The start of every folder and name the runner renders.
const PREFIX: &str = "lina-";

/// The empty file in every folder the runner renders, by which a later run knows the folder as the runner's.
pub(crate) const MARKER: &str = ".lina-runner";

pub(crate) fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// The skills folder of a tool, relative to work/. A tool with no project skills folder reads them where the brief says.
fn folder(tool: &Tool) -> &'static str {
    tool.skills.unwrap_or("skills")
}

/// `relative` under work/, or None when a part of the way is a link. The checkout is the task's repository, and a link
/// it holds must not lead the runner out of the task's folder.
fn unlinked(work: &Path, relative: &str) -> Option<PathBuf> {
    let mut dir = work.to_path_buf();
    for part in Path::new(relative).components() {
        dir.push(part);
        if fs::symlink_metadata(&dir).is_ok_and(|metadata| metadata.is_symlink()) {
            return None;
        }
    }
    Some(dir)
}

/// Whether git tracks a file at or under `path`, relative to work/.
pub(crate) fn tracked(work: &Path, path: &Path) -> io::Result<bool> {
    let output = Command::new("git")
        .current_dir(work)
        .args(["--git-dir=.git", "--work-tree=.", "ls-files", "-z", "--"])
        .arg(path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(!output.stdout.is_empty())
}

/// Whether `folder` is one the runner rendered: a folder, not a link, that holds the marker as a file.
pub(crate) fn marked(folder: &Path) -> bool {
    fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir())
        && fs::symlink_metadata(folder.join(MARKER)).is_ok_and(|metadata| metadata.is_file())
}

/// Removes the skills of earlier runs from every tool's skills folder, as a run of the same task may continue in this
/// work/ with other skills or another tool. A lina- folder there is the runner's if it is marked and the checkout
/// tracks nothing in it.
fn clean(work: &Path, checkout: bool) -> io::Result<()> {
    let folders: BTreeSet<&str> = TOOLS.iter().map(folder).collect();
    for relative in folders {
        let Some(dir) = unlinked(work, relative).filter(|dir| dir.is_dir()) else {
            continue;
        };
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if !name.as_encoded_bytes().starts_with(PREFIX.as_bytes())
                || !marked(&entry.path())
                || checkout && tracked(work, &Path::new(relative).join(&name))?
            {
                continue;
            }
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Writes the skills for `tool` and returns the note the brief ends with. A checkout excludes them from git.
pub fn render(work: &Path, tool: &Tool, skills: &Skills, checkout: bool) -> io::Result<String> {
    clean(work, checkout)?;
    let relative = folder(tool);
    let dir = unlinked(work, relative)
        .ok_or_else(|| refused(format!("{relative} leads out of work/")))?;
    fs::create_dir_all(&dir)?;
    // Every skill is checked before any is written, so a render that is refused writes nothing.
    let names: Vec<String> = skills
        .skills
        .iter()
        .map(|skill| format!("{PREFIX}{}", skill.name))
        .collect();
    for (skill, name) in skills.skills.iter().zip(&names) {
        // What is still there after the cleanup is not the runner's. A tracked folder may be gone from the tree.
        if fs::symlink_metadata(dir.join(name)).is_ok()
            || checkout && tracked(work, &Path::new(relative).join(name))?
        {
            return Err(refused(format!(
                "the checkout already holds {relative}/{name}"
            )));
        }
        if let Some(file) = skill
            .files
            .iter()
            .find(|file| !artifacts::valid(&file.path) || file.path == MARKER)
        {
            return Err(refused(format!(
                "the skill file path {:?} leaves its folder",
                file.path
            )));
        }
    }
    for (skill, name) in skills.skills.iter().zip(&names) {
        let folder = dir.join(name);
        // The marker comes first, so a render cut off partway leaves a folder the next run removes.
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(MARKER), "")?;
        for file in &skill.files {
            let path = folder.join(&file.path);
            fs::create_dir_all(
                path.parent()
                    .expect("a skill file is in its skill's folder"),
            )?;
            if file.path == "SKILL.md" {
                fs::write(&path, renamed(&file.content, name))?;
            } else {
                fs::write(&path, &file.content)?;
            }
            if file.executable {
                let mut permissions = fs::metadata(&path)?.permissions();
                permissions.set_mode(permissions.mode() | 0o111);
                fs::set_permissions(&path, permissions)?;
            }
        }
    }
    // Each rendered folder by its name: a glob would also hide the tool's own lina- skills from its commits.
    if checkout {
        for name in &names {
            exclude(work, &format!("/{relative}/{name}/"))?;
        }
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

    fn named(names: &[&str]) -> Skills {
        let skill = |name: &&str| Skill {
            name: (*name).to_owned(),
            files: vec![SkillFile {
                path: "SKILL.md".to_owned(),
                executable: false,
                content: b"body\n".to_vec(),
            }],
        };
        Skills {
            version: "v1".to_owned(),
            skills: names.iter().map(skill).collect(),
        }
    }

    fn git(work: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(work)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// A checkout whose repository holds `file`.
    fn tracking(work: &Path, file: &str) -> PathBuf {
        let path = work.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "the repository's\n").unwrap();
        git(work, &["init", "--quiet"]);
        git(work, &["add", file]);
        path
    }

    #[test]
    fn every_tool_renders_the_same_version_and_files() {
        let file = |path: &str, content: &[u8]| SkillFile {
            path: path.to_owned(),
            executable: false,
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
        let root = std::env::temp_dir().join(format!("lina-runner-owned-{}", std::process::id()));
        let work = root.join("work");
        let owned = tracking(&work, ".claude/skills/lina-worker/SKILL.md");
        let claude = &TOOLS[0];
        render(&work, claude, &named(&["a"]), true).unwrap();
        render(&work, claude, &named(&["b"]), true).unwrap();
        assert_eq!(fs::read_to_string(&owned).unwrap(), "the repository's\n");
        assert!(!work.join(".claude/skills/lina-a").exists());
        assert!(render(&work, claude, &named(&["worker"]), true).is_err());
        assert_eq!(fs::read_to_string(&owned).unwrap(), "the repository's\n");
        // Deleted from the working tree, it is still the repository's.
        fs::remove_dir_all(owned.parent().unwrap()).unwrap();
        assert!(render(&work, claude, &named(&["worker"]), true).is_err());
        assert!(!owned.exists());

        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let linked = root.join("linked");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&outside, linked.join(".claude")).unwrap();
        assert!(render(&linked, claude, &named(&["a"]), false).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_refused_render_leaves_nothing_that_refuses_the_next() {
        let root = std::env::temp_dir().join(format!("lina-runner-partial-{}", std::process::id()));
        let work = root.join("work");
        tracking(&work, ".claude/skills/lina-worker/SKILL.md");
        let claude = &TOOLS[0];
        assert!(render(&work, claude, &named(&["a", "worker"]), true).is_err());
        assert!(!work.join(".claude/skills/lina-a").exists());
        // This render fails while writing: x/y needs a folder where x is a file.
        let mut cut = named(&["a"]);
        cut.skills[0]
            .files
            .extend(["x", "x/y"].map(|path| SkillFile {
                path: path.to_owned(),
                executable: false,
                content: Vec::new(),
            }));
        assert!(render(&work, claude, &cut, true).is_err());
        assert!(work.join(".claude/skills/lina-a/x").is_file());
        render(&work, claude, &named(&["a"]), true).unwrap();
        assert!(!work.join(".claude/skills/lina-a/x").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn another_tool_removes_the_old_skills_and_follows_no_link() {
        let root = std::env::temp_dir().join(format!("lina-runner-switch-{}", std::process::id()));
        let work = root.join("work");
        let (claude, codex) = (&TOOLS[0], &TOOLS[1]);
        render(&work, claude, &named(&["a"]), false).unwrap();
        render(&work, codex, &named(&["b"]), false).unwrap();
        assert!(!work.join(".claude/skills/lina-a").exists());

        let outside = root.join("outside/skills/lina-a");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join(MARKER), "").unwrap();
        fs::remove_dir_all(work.join(".claude")).unwrap();
        std::os::unix::fs::symlink(root.join("outside"), work.join(".claude")).unwrap();
        std::os::unix::fs::symlink(&outside, work.join(".agents/skills/lina-link")).unwrap();
        render(&work, codex, &named(&["b"]), false).unwrap();
        assert!(outside.join(MARKER).is_file());
        // The runner renders no link, so a link is not its to remove, even one to a marked folder.
        assert!(fs::symlink_metadata(work.join(".agents/skills/lina-link")).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_the_checkout_brings_to_a_rendered_path_stay() {
        let root = std::env::temp_dir().join(format!("lina-runner-pulled-{}", std::process::id()));
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "--quiet"]);
        let claude = &TOOLS[0];
        render(&work, claude, &named(&["a"]), true).unwrap();
        // A fast-forward writes over an excluded file.
        let files = ["SKILL.md", "notes.md"].map(|file| format!(".claude/skills/lina-a/{file}"));
        for file in &files {
            fs::write(work.join(file), "the repository's\n").unwrap();
            git(&work, &["add", "--force", file]);
        }
        let survive = || {
            for file in &files {
                assert_eq!(
                    fs::read_to_string(work.join(file)).unwrap(),
                    "the repository's\n"
                );
            }
        };
        render(&work, claude, &named(&["b"]), true).unwrap();
        survive();
        assert!(work.join(".claude/skills/lina-b/SKILL.md").is_file());
        assert!(render(&work, claude, &named(&["a"]), true).is_err());
        survive();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_lina_folder_the_runner_did_not_mark_stays() {
        let root =
            std::env::temp_dir().join(format!("lina-runner-unmarked-{}", std::process::id()));
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "--quiet"]);
        // What a tool wrote itself and did not commit.
        let written =
            [".claude", ".agents"].map(|tool| work.join(tool).join("skills/lina-new/SKILL.md"));
        for file in &written {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "the tool's\n").unwrap();
        }
        for checkout in [true, false] {
            render(&work, &TOOLS[0], &named(&["a"]), checkout).unwrap();
            for file in &written {
                assert!(file.is_file(), "checkout {checkout}: {file:?} is gone");
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
