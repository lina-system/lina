//! Renders run skills into the tool's project skills folder under work/ with `lina-` prefixes and
//! `.lina-runner` markers so repository-owned skills are never overwritten or deleted.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lina_core::artifacts;
use lina_core::run_skills::Skills;
use lina_core::runner_tools::{TOOLS, Tool};

use crate::folder::{self, Dir};

const PREFIX: &str = "lina-";
pub(crate) const MARKER: &str = ".lina-runner";

pub(crate) fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn folder(tool: &Tool) -> &'static str {
    tool.skills.unwrap_or("skills")
}

/// Returns None if any path component under `work` is a symlink.
fn unlinked(work: &Path, relative: &str) -> Option<PathBuf> {
    let mut dir = work.to_path_buf();
    for part in Path::new(relative).components() {
        dir.push(part);
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_symlink()) {
            return None;
        }
    }
    Some(dir)
}

pub(crate) fn tracked(work: &Path, path: &Path) -> io::Result<bool> {
    crate::seal::tracks(work, path)
}

pub(crate) fn marked(folder: &Path) -> bool {
    fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir())
        && fs::symlink_metadata(folder.join(MARKER)).is_ok_and(|m| m.is_file())
}

fn clean(work: &Path, checkout: bool) -> io::Result<()> {
    for relative in TOOLS.iter().map(folder).collect::<BTreeSet<_>>() {
        let Some(dir) = unlinked(work, relative).filter(|d| d.is_dir()) else {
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
            Dir::open(work, relative)?.remove(&name)?;
        }
    }
    Ok(())
}

pub fn render(work: &Path, tool: &Tool, skills: &Skills, checkout: bool) -> io::Result<String> {
    clean(work, checkout)?;
    let relative = folder(tool);
    let dir = unlinked(work, relative)
        .ok_or_else(|| refused(format!("{relative} leads out of work/")))?;
    fs::create_dir_all(work)?;
    let skills_dir = Dir::open(work, relative)?;
    let names: Vec<String> = skills
        .skills
        .iter()
        .map(|s| format!("{PREFIX}{}", s.name))
        .collect();
    // Validate all skills before writing any so a refused render leaves nothing behind.
    for (skill, name) in skills.skills.iter().zip(&names) {
        if fs::symlink_metadata(dir.join(name)).is_ok()
            || checkout && tracked(work, &Path::new(relative).join(name))?
        {
            return Err(refused(format!(
                "the checkout already holds {relative}/{name}"
            )));
        }
        if let Some(f) = skill
            .files
            .iter()
            .find(|f| !artifacts::valid(&f.path) || f.path == MARKER)
        {
            return Err(refused(format!(
                "the skill file path {:?} leaves its folder",
                f.path
            )));
        }
    }
    for (skill, name) in skills.skills.iter().zip(&names) {
        // Marker first so an interrupted render is cleaned on the next run.
        let dir = skills_dir.sub(name)?;
        dir.write(MARKER, b"")?;
        for file in &skill.files {
            let path = Path::new(&file.path);
            let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            let content = if file.path == "SKILL.md" {
                renamed(&file.content, name)
            } else {
                file.content.clone()
            };
            let mode = if file.executable {
                folder::EXECUTABLE
            } else {
                folder::FILE
            };
            dir.at(parent)?.write_with(file_name, &content, mode)?;
        }
    }
    if checkout {
        // Exclude rendered names individually so repo-owned `lina-*` skills remain visible to git.
        for name in &names {
            folder::exclude(work, &format!("/{relative}/{name}/"))?;
        }
    }
    Ok(format!(
        "\n\n## Skills\n\nThis run's skills, version {}, are in {relative}/: {}.\n",
        skills.version,
        names.join(", ")
    ))
}

fn renamed(content: &[u8], name: &str) -> Vec<u8> {
    let (mut out, mut frontmatter) = (Vec::new(), false);
    for (index, line) in content.split_inclusive(|&b| b == b'\n').enumerate() {
        let text = line.trim_ascii_end();
        if text == b"---" {
            frontmatter = index == 0;
        } else if frontmatter && text.starts_with(b"name:") {
            out.extend_from_slice(format!("name: {name}").as_bytes());
            out.extend_from_slice(&line[text.len()..]);
            continue;
        }
        out.extend_from_slice(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use lina_core::run_skills::{Skill, SkillFile};

    use super::*;
    use crate::test_support::{TempDir, git, git_init, write};

    fn sfile(path: &str, content: &[u8]) -> SkillFile {
        SkillFile {
            path: path.to_owned(),
            executable: false,
            content: content.to_vec(),
        }
    }
    fn named(names: &[&str]) -> Skills {
        let one = |n: &&str| Skill {
            name: (*n).to_owned(),
            files: vec![sfile("SKILL.md", b"body\n")],
        };
        Skills {
            version: "v1".to_owned(),
            skills: names.iter().map(one).collect(),
        }
    }

    #[test]
    fn renders_all_tools_and_isolates_repo_symlinks_and_unmarked_dirs() {
        let make = |n: &str| Skill {
            name: n.to_owned(),
            files: vec![
                sfile(
                    "SKILL.md",
                    format!("---\nname: {n}\n---\nbody\n").as_bytes(),
                ),
                sfile("scripts/run.sh", b"#!/bin/sh\n\x00\xff\r\n"),
            ],
        };
        let skills = Skills {
            version: "v1".to_owned(),
            skills: vec![make("a"), make("b")],
        };
        let t0 = TempDir::new("skills");
        for tool in TOOLS {
            let work = t0.path().join(tool.name).join("work");
            let note = render(&work, tool, &skills, false).unwrap();
            assert!(
                note.contains("version v1,") && note.contains("lina-a, lina-b."),
                "{note}"
            );
            let dir = work.join(tool.skills.unwrap_or("skills"));
            for s in &skills.skills {
                let rendered = dir.join(format!("lina-{}", s.name)).join("scripts/run.sh");
                assert_eq!(fs::read(rendered).unwrap(), s.files[1].content);
            }
        }
        assert!(
            t0.path()
                .join("aside/work/skills/lina-a/SKILL.md")
                .is_file()
        );

        let claude = &TOOLS[0];
        let (t1, t2, t3) = (TempDir::new("s1"), TempDir::new("s2"), TempDir::new("s3"));
        let (w1, w2, w3) = (
            t1.path().join("w"),
            t2.path().join("w"),
            t3.path().join("w"),
        );
        let owned = w1.join(".claude/skills/lina-deploy/SKILL.md");
        write(&owned, "the repository's\n");
        git_init(&w1);
        git(&w1, &["add", ".claude/skills/lina-deploy/SKILL.md"]);
        render(&w1, claude, &named(&["a"]), true).unwrap();
        render(&w1, claude, &named(&["b"]), true).unwrap();
        assert_eq!(fs::read_to_string(&owned).unwrap(), "the repository's\n");
        assert!(!w1.join(".claude/skills/lina-a").exists());
        assert!(render(&w1, claude, &named(&["deploy"]), true).is_err());
        fs::remove_dir_all(owned.parent().unwrap()).unwrap();
        assert!(render(&w1, claude, &named(&["deploy"]), true).is_err() && !owned.exists());

        let (outside, linked) = (t1.path().join("outside"), t1.path().join("linked"));
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&linked).unwrap();
        symlink(&outside, linked.join(".claude")).unwrap();
        assert!(render(&linked, claude, &named(&["a"]), false).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        assert!(render(&w1, claude, &named(&["a", "deploy"]), true).is_err());
        assert!(!w1.join(".claude/skills/lina-a").exists());
        let mut cut = named(&["a"]);
        cut.skills[0]
            .files
            .extend(["x", "x/y"].map(|p| sfile(p, b"")));
        assert!(render(&w1, claude, &cut, true).is_err());
        assert!(w1.join(".claude/skills/lina-a/x").is_file());
        render(&w1, claude, &named(&["a"]), true).unwrap();
        assert!(!w1.join(".claude/skills/lina-a/x").exists());

        let codex = &TOOLS[1];
        render(&w1, codex, &named(&["b"]), false).unwrap();
        assert!(!w1.join(".claude/skills/lina-a").exists());
        let mark_out = t1.path().join("out/skills/lina-a");
        write(&mark_out.join(MARKER), "");
        fs::remove_dir_all(w1.join(".claude")).unwrap();
        symlink(t1.path().join("out"), w1.join(".claude")).unwrap();
        symlink(&mark_out, w1.join(".agents/skills/lina-link")).unwrap();
        render(&w1, codex, &named(&["b"]), false).unwrap();
        assert!(mark_out.join(MARKER).is_file());
        assert!(fs::symlink_metadata(w1.join(".agents/skills/lina-link")).is_ok());

        git_init(&w2);
        render(&w2, claude, &named(&["a"]), true).unwrap();
        let files = ["SKILL.md", "notes.md"].map(|f| format!(".claude/skills/lina-a/{f}"));
        for f in &files {
            write(&w2.join(f), "the repository's\n");
            git(&w2, &["add", "--force", f]);
        }
        render(&w2, claude, &named(&["b"]), true).unwrap();
        assert!(w2.join(".claude/skills/lina-b/SKILL.md").is_file());
        assert!(render(&w2, claude, &named(&["a"]), true).is_err());
        for f in &files {
            assert_eq!(
                fs::read_to_string(w2.join(f)).unwrap(),
                "the repository's\n"
            );
        }

        git_init(&w3);
        let written = [".claude", ".agents"].map(|t| w3.join(t).join("skills/lina-new/SKILL.md"));
        for f in &written {
            write(f, "the tool's\n");
        }
        for checkout in [true, false] {
            render(&w3, claude, &named(&["a"]), checkout).unwrap();
            assert!(written.iter().all(|f| f.is_file()));
        }
    }
}
