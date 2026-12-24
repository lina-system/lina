//! Renders run skills into the tool's project skills folder under work/ with `lina-` prefixes and
//! `.lina-node` markers so repository-owned skills are never overwritten or deleted.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lina_core::artifacts;
use lina_core::goals::contract::node_tools::{TOOLS, Tool};
use lina_core::goals::contract::run_skills::Skills;
use lina_core::goals::contract::worker::Worker;

use crate::folder::{self, Dir};
use crate::seal;

const PREFIX: &str = "lina-";
pub(crate) const MARKER: &str = ".lina-node";
/// What the program wrote while it was `lina-runner`: a task folder from then still holds it.
const FORMER_MARKER: &str = ".lina-runner";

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

pub(crate) fn marked(folder: &Path) -> bool {
    fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir())
        && [MARKER, FORMER_MARKER]
            .iter()
            .any(|mark| fs::symlink_metadata(folder.join(mark)).is_ok_and(|m| m.is_file()))
}

/// Whether the checkout holds `path`. `held` is there when the work folder is a checkout.
fn tracked(path: &Path, held: Option<&seal::Held>) -> io::Result<bool> {
    held.map_or(Ok(false), |held| held.holds(path))
}

fn clean(work: &Path, held: Option<&seal::Held>) -> io::Result<()> {
    for relative in TOOLS.iter().map(folder).collect::<BTreeSet<_>>() {
        let Some(dir) = unlinked(work, relative).filter(|d| d.is_dir()) else {
            continue;
        };
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if !name.as_encoded_bytes().starts_with(PREFIX.as_bytes())
                || !marked(&entry.path())
                || tracked(&Path::new(relative).join(&name), held)?
            {
                continue;
            }
            Dir::open(work, relative)?.remove(&name)?;
        }
    }
    Ok(())
}

pub fn render(
    work: &Path,
    tool: &Tool,
    skills: &Skills,
    checkout: Option<&Path>,
) -> io::Result<String> {
    let held = checkout.map(|node| seal::Held::new(node, work));
    clean(work, held.as_ref())?;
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
            || tracked(&Path::new(relative).join(name), held.as_ref())?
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
    if checkout.is_some() {
        // Exclude rendered names individually so repo-owned `lina-*` skills remain visible to git.
        let opened = Dir::open(work, "")?;
        for name in &names {
            folder::exclude(&opened, &format!("/{relative}/{name}/"))?;
        }
    }
    Ok(format!(
        "\n\n## Skills\n\nThis run's skills, version {}, are in {relative}/: {}.\n",
        skills.version,
        names.join(", ")
    ))
}

pub(super) const KIT: &str = "skills-";

fn safe_name(name: &str) -> bool {
    artifacts::valid(name) && !name.contains('/')
}

fn check_kit(skills: &Skills) -> io::Result<()> {
    if !safe_name(&skills.version) {
        return Err(refused(format!(
            "the skills version {:?} is no folder name",
            skills.version
        )));
    }
    let mut seen = BTreeSet::new();
    for skill in &skills.skills {
        if !safe_name(&skill.name) || skill.name == MARKER || !seen.insert(skill.name.as_str()) {
            return Err(refused(format!(
                "the skill name {:?} is not a folder of its own",
                skill.name
            )));
        }
        if let Some(f) = skill.files.iter().find(|f| !artifacts::valid(&f.path)) {
            return Err(refused(format!(
                "the skill file path {:?} leaves its folder",
                f.path
            )));
        }
    }
    Ok(())
}

fn kit_dir(parent: &Path, name: &str) -> io::Result<Dir> {
    let path = parent.join(name);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_dir() && (marked(&path) || fs::read_dir(&path)?.next().is_none()) => {}
        Ok(_) => {
            return Err(refused(format!(
                "{} is not a skills folder of this node",
                path.display()
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let dir = Dir::open(parent, name)?;
    for entry in fs::read_dir(&path)? {
        let name = entry?.file_name();
        if name != MARKER {
            dir.remove(name)?;
        }
    }
    dir.write(MARKER, b"")?;
    Ok(dir)
}

fn agents(work: &Path) -> io::Result<Option<String>> {
    if !fs::symlink_metadata(work.join("AGENTS.md")).is_ok_and(|m| m.is_file()) {
        return Ok(None);
    }
    Ok(Dir::open(work, "")?
        .read("AGENTS.md")?
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

pub fn worker_prompt(work: &Path, checkout: Option<&Path>, worker: &Worker) -> io::Result<String> {
    worker_prompt_at(work, checkout, worker, None)
}

pub fn worker_prompt_at(
    work: &Path,
    checkout: Option<&Path>,
    worker: &Worker,
    visible: Option<&Path>,
) -> io::Result<String> {
    worker.check_agents().map_err(refused)?;
    let skills = &worker.kit;
    check_kit(skills)?;
    fs::create_dir_all(work)?;
    if !fs::symlink_metadata(work)?.is_dir() {
        return Err(refused("The work folder must be a directory.".to_owned()));
    }
    let held = checkout.map(|node| seal::Held::new(node, work));
    for skill in &skills.skills {
        let relative = Path::new("skills").join(&skill.name);
        if tracked(&relative, held.as_ref())? {
            return Err(refused(format!(
                "The checkout tracks {}.",
                relative.display()
            )));
        }
    }
    clean(work, held.as_ref())?;
    let absolute = std::path::absolute(work)?;
    let (Some(parent), Some(leaf)) = (absolute.parent(), absolute.file_name()) else {
        return Err(refused("work/ has no parent folder".to_owned()));
    };
    let parent = fs::canonicalize(parent)?;
    let work = parent.join(leaf);
    let current = (!skills.skills.is_empty()).then(|| format!("{KIT}{}", skills.version));
    let parent_dir = Dir::open(&parent, "")?;
    for entry in fs::read_dir(&parent)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(KIT.as_bytes())
            && name.to_str().is_none_or(|n| Some(n) != current.as_deref())
            && marked(&entry.path())
        {
            parent_dir.remove(&name)?;
        }
    }
    let mut listed = String::new();
    if let Some(kit_name) = &current {
        let kit = kit_dir(&parent, kit_name)?;
        for skill in &skills.skills {
            let dir = kit.sub(&skill.name)?;
            for file in &skill.files {
                let path = Path::new(&file.path);
                let (Some(inside), Some(file_name)) = (path.parent(), path.file_name()) else {
                    continue;
                };
                let mode = if file.executable {
                    folder::EXECUTABLE
                } else {
                    folder::FILE
                };
                dir.at(inside)?.write_with(file_name, &file.content, mode)?;
            }
            if skill.files.iter().any(|f| f.path == "SKILL.md") {
                let manual = parent.join(kit_name).join(&skill.name).join("SKILL.md");
                listed.push_str(&format!("- {}\n", manual.display()));
            }
        }
    }
    let mut prompt = worker.system_prompt.trim_end().to_owned();
    prompt.push_str(&format!(
        "\n\n## Work\n\nYour work folder is {}.\n",
        visible.unwrap_or(&work).display()
    ));
    if !listed.is_empty() {
        prompt.push_str(&format!(
            "\n## Skills\n\nThis run's skills, version {}, are outside the work folder. Read a skill's SKILL.md before you use it.\n\n{listed}",
            skills.version
        ));
    }
    if let Some(text) = checkout
        .is_some()
        .then(|| agents(&work))
        .transpose()?
        .flatten()
    {
        prompt.push_str(&format!("\n## AGENTS.md\n\n{}\n", text.trim_end()));
    }
    Ok(prompt)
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
#[rustfmt::skip]
mod tests {
    use std::os::unix::fs::symlink;

    use lina_core::goals::contract::run_skills::{Skill, SkillFile};

    use super::*;
    use crate::test_support::{TempDir, git, git_init, write};

    fn sfile(path: &str, content: &[u8]) -> SkillFile {
        SkillFile { path: path.to_owned(), executable: false, content: content.to_vec() }
    }
    fn named(names: &[&str]) -> Skills {
        let one = |n: &&str| Skill { name: (*n).to_owned(), files: vec![sfile("SKILL.md", b"body\n")] };
        Skills { version: "v1".to_owned(), skills: names.iter().map(one).collect() }
    }

    #[test]
    fn renders_all_tools_and_isolates_repo_symlinks_and_unmarked_dirs() {
        let make = |n: &str| Skill {
            name: n.to_owned(),
            files: vec![
                sfile("SKILL.md", format!("---\nname: {n}\n---\nbody\n").as_bytes()),
                sfile("scripts/run.sh", b"#!/bin/sh\n\x00\xff\r\n"),
            ],
        };
        let skills = Skills { version: "v1".to_owned(), skills: vec![make("a"), make("b")] };
        let t0 = TempDir::new("skills");
        for tool in TOOLS {
            let work = t0.path().join(tool.name).join("work");
            let note = render(&work, tool, &skills, None).unwrap();
            assert!(note.contains("version v1,") && note.contains("lina-a, lina-b."), "{note}");
            let dir = work.join(tool.skills.unwrap_or("skills"));
            for s in &skills.skills {
                assert_eq!(fs::read(dir.join(format!("lina-{}", s.name)).join("scripts/run.sh")).unwrap(), s.files[1].content);
            }
        }
        assert!(t0.path().join("transcribe/work/skills/lina-a/SKILL.md").is_file());

        let named_tool = |n: &str| TOOLS.iter().find(|t| t.name == n).unwrap();
        let (claude, codex) = (named_tool("claude"), named_tool("codex"));
        let (t1, t2, t3) = (TempDir::new("s1"), TempDir::new("s2"), TempDir::new("s3"));
        let (w1, w2, w3) = (t1.path().join("w"), t2.path().join("w"), t3.path().join("w"));
        let owned = w1.join(".claude/skills/lina-deploy/SKILL.md");
        write(&owned, "the repository's\n");
        git_init(&w1);
        git(&w1, &["commit", "-q", "--allow-empty", "-m", "start"]);
        git(&w1, &["add", ".claude/skills/lina-deploy/SKILL.md"]);
        render(&w1, claude, &named(&["a"]), Some(t0.path())).unwrap();
        render(&w1, claude, &named(&["b"]), Some(t0.path())).unwrap();
        assert_eq!(fs::read_to_string(&owned).unwrap(), "the repository's\n");
        assert!(!w1.join(".claude/skills/lina-a").exists());
        assert!(render(&w1, claude, &named(&["deploy"]), Some(t0.path())).is_err());
        fs::remove_dir_all(owned.parent().unwrap()).unwrap();
        assert!(render(&w1, claude, &named(&["deploy"]), Some(t0.path())).is_err() && !owned.exists());

        let (outside, linked) = (t1.path().join("outside"), t1.path().join("linked"));
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&linked).unwrap();
        symlink(&outside, linked.join(".claude")).unwrap();
        assert!(render(&linked, claude, &named(&["a"]), None).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        assert!(render(&w1, claude, &named(&["a", "deploy"]), Some(t0.path())).is_err());
        assert!(!w1.join(".claude/skills/lina-a").exists());
        let mut cut = named(&["a"]);
        cut.skills[0].files.extend(["x", "x/y"].map(|p| sfile(p, b"")));
        assert!(render(&w1, claude, &cut, Some(t0.path())).is_err());
        assert!(w1.join(".claude/skills/lina-a/x").is_file());
        render(&w1, claude, &named(&["a"]), Some(t0.path())).unwrap();
        assert!(!w1.join(".claude/skills/lina-a/x").exists());

        render(&w1, codex, &named(&["b"]), None).unwrap();
        assert!(!w1.join(".claude/skills/lina-a").exists());
        let former = w1.join(folder(codex)).join("lina-b");
        fs::rename(former.join(MARKER), former.join(FORMER_MARKER)).unwrap();
        render(&w1, codex, &named(&["b"]), None).unwrap();
        assert!(former.join(MARKER).is_file() && !former.join(FORMER_MARKER).exists());
        let mark_out = t1.path().join("out/skills/lina-a");
        write(&mark_out.join(MARKER), "");
        fs::remove_dir_all(w1.join(".claude")).unwrap();
        symlink(t1.path().join("out"), w1.join(".claude")).unwrap();
        symlink(&mark_out, w1.join(".agents/skills/lina-link")).unwrap();
        render(&w1, codex, &named(&["b"]), None).unwrap();
        assert!(mark_out.join(MARKER).is_file());
        assert!(fs::symlink_metadata(w1.join(".agents/skills/lina-link")).is_ok());

        git_init(&w2);
        git(&w2, &["commit", "-q", "--allow-empty", "-m", "start"]);
        render(&w2, claude, &named(&["a"]), Some(t0.path())).unwrap();
        let files = ["SKILL.md", "notes.md"].map(|f| format!(".claude/skills/lina-a/{f}"));
        for f in &files { write(&w2.join(f), "the repository's\n"); git(&w2, &["add", "--force", f]); }
        render(&w2, claude, &named(&["b"]), Some(t0.path())).unwrap();
        assert!(w2.join(".claude/skills/lina-b/SKILL.md").is_file());
        assert!(render(&w2, claude, &named(&["a"]), Some(t0.path())).is_err());
        for f in &files { assert_eq!(fs::read_to_string(w2.join(f)).unwrap(), "the repository's\n"); }

        git_init(&w3);
        git(&w3, &["commit", "-q", "--allow-empty", "-m", "start"]);
        let written = [".claude", ".agents"].map(|t| w3.join(t).join("skills/lina-new/SKILL.md"));
        for f in &written { write(f, "the tool's\n"); }
        for checkout in [Some(t0.path()), None] {
            render(&w3, claude, &named(&["a"]), checkout).unwrap();
            assert!(written.iter().all(|f| f.is_file()));
        }
    }

    #[test]
    fn a_skill_folder_of_the_commit_stays_whatever_the_index_lists() {
        let claude = TOOLS.iter().find(|t| t.name == "claude").unwrap();
        for left in ["unlisted", "no index", "no commit"] {
            let (temp, node) = (TempDir::new("skill-commit"), TempDir::new("skill-node"));
            let work = temp.path();
            let own = work.join(".claude/skills/lina-deploy");
            write(&own.join("SKILL.md"), "the repository's\n");
            git_init(work);
            git(work, &["add", ".claude"]);
            git(work, &["commit", "-qm", "one"]);
            write(&own.join(MARKER), "");
            git(work, &["rm", "-rq", "--cached", ".claude"]);
            match left {
                "no index" => fs::remove_file(work.join(".git/index")).unwrap(),
                "no commit" => write(&work.join(".git/HEAD"), "ref: refs/heads/none\n"),
                _ => {}
            }
            let _ = render(work, claude, &named(&["a"]), Some(node.path()));
            assert!(own.join("SKILL.md").is_file(), "{left}: a skill folder the commit holds was removed");
            fs::remove_dir_all(&own).unwrap();
            assert!(render(work, claude, &named(&["deploy"]), Some(node.path())).is_err(), "{left}: a skill took its place");
        }
    }

    fn skill(name: &str, files: &[(&str, &[u8])]) -> Skill {
        Skill { name: name.to_owned(), files: files.iter().map(|(p, c)| sfile(p, c)).collect() }
    }
    fn worker(version: &str, skills: Vec<Skill>, prompt: &str) -> Worker {
        Worker { kit: Skills { version: version.to_owned(), skills }, verify_steps: false, system_prompt: prompt.to_owned(), brief: String::new(), tools: Vec::new(), agents: Vec::new(), edit: Default::default() }
    }
    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }

    #[test]
    fn worker_kit_sits_beside_the_checkout_with_names_and_links_intact() {
        use std::os::unix::fs::PermissionsExt;

        let t = TempDir::new("kit1");
        let run = fs::canonicalize(t.path()).unwrap();
        let work = run.join("work");
        git_init(&work);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "start"]);
        write(&work.join("AGENTS.md"), "Keep it small.\n");
        let alpha: &[u8] = b"---\nname: alpha\n---\nSee ../beta/SKILL.md\n";
        let mut beta = skill("beta", &[("SKILL.md", b"---\nname: beta\n---\nbody\n"), ("scripts/run.sh", b"#!/bin/sh\n")]);
        beta.files[1].executable = true;
        let w = worker("v1", vec![skill("alpha", &[("SKILL.md", alpha)]), beta], "Today is 2030-01-02.\n");

        let prompt = worker_prompt(&work, Some(t.path()), &w).unwrap();
        assert!(prompt.starts_with("Today is 2030-01-02.\n"), "{prompt}");
        assert!(prompt.contains(&format!("work folder is {}.", work.display())), "{prompt}");
        for name in ["alpha", "beta"] {
            let manual = run.join("skills-v1").join(name).join("SKILL.md");
            assert!(prompt.contains(&format!("- {}\n", manual.display())), "{prompt}");
        }
        assert!(prompt.contains("Keep it small."), "{prompt}");
        assert_eq!(fs::read(run.join("skills-v1/alpha/SKILL.md")).unwrap(), alpha);
        assert!(run.join("skills-v1/alpha").join("../beta/SKILL.md").is_file());
        let script = fs::metadata(run.join("skills-v1/beta/scripts/run.sh")).unwrap();
        assert_ne!(script.permissions().mode() & 0o111, 0);
        assert_eq!(names(&work), [".git", "AGENTS.md"]);

        assert!(!worker_prompt(&work, None, &w).unwrap().contains("Keep it small."));
        let secret = run.join("outside.md");
        write(&secret, "Outside text.\n");
        fs::remove_file(work.join("AGENTS.md")).unwrap();
        symlink(&secret, work.join("AGENTS.md")).unwrap();
        assert!(!worker_prompt(&work, Some(t.path()), &w).unwrap().contains("Outside text."));
    }

    #[test]
    fn worker_kit_retry_drops_stale_files_and_old_versions_but_keeps_what_is_not_ours() {
        let t = TempDir::new("kit2");
        let run = fs::canonicalize(t.path()).unwrap();
        let work = run.join("work");
        let outside = run.join("outside");
        write(&outside.join("keep.txt"), "mine");
        let first = worker("v1", vec![skill("alpha", &[("SKILL.md", b"one\n"), ("notes.md", b"n\n")])], "p");
        worker_prompt(&work, None, &first).unwrap();
        let kit = run.join("skills-v1");
        write(&kit.join("alpha/stale.md"), "old");
        write(&kit.join("gone/SKILL.md"), "old");
        symlink(&outside, kit.join("alpha/link")).unwrap();

        let again = worker("v1", vec![skill("alpha", &[("SKILL.md", b"two\n")])], "p");
        worker_prompt(&work, None, &again).unwrap();
        assert_eq!(names(&kit), [".lina-node", "alpha"]);
        assert_eq!(names(&kit.join("alpha")), ["SKILL.md"]);
        assert_eq!(fs::read(kit.join("alpha/SKILL.md")).unwrap(), b"two\n");
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"mine");

        write(&run.join("skills-keep/x"), "mine");
        let next = worker("v2", vec![skill("alpha", &[("SKILL.md", b"three\n")])], "p");
        worker_prompt(&work, None, &next).unwrap();
        assert!(!kit.exists() && run.join("skills-v2/alpha/SKILL.md").is_file());
        assert_eq!(fs::read(run.join("skills-keep/x")).unwrap(), b"mine");
    }

    #[test]
    fn worker_kit_refuses_unsafe_input_and_never_overwrites_what_is_not_ours() {
        let t = TempDir::new("kit3");
        let run = fs::canonicalize(t.path()).unwrap();
        let work = run.join("work");
        let good = || skill("ok", &[("SKILL.md", b"body\n")]);
        let attempt = |version: &str, skills: Vec<Skill>| worker_prompt(&work, None, &worker(version, skills, "p"));
        assert!(attempt("v1", vec![good(), skill("alpha", &[("../x", b"")])]).is_err());
        assert!(attempt("v1", vec![good(), skill("alpha", &[("/x", b"")])]).is_err());
        assert!(attempt("v1", vec![good(), skill("a/b", &[("SKILL.md", b"")])]).is_err());
        assert!(attempt("v1", vec![good(), skill("..", &[("SKILL.md", b"")])]).is_err());
        assert!(attempt("v1", vec![good(), good()]).is_err());
        assert!(attempt("../v", vec![good()]).is_err());
        assert!(!run.join("skills-v1").exists() && !run.join("x").exists());

        let outside = run.join("outside");
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, run.join("skills-v1")).unwrap();
        assert!(attempt("v1", vec![good()]).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_file(run.join("skills-v1")).unwrap();

        write(&run.join("skills-v1/mine.txt"), "mine");
        assert!(attempt("v1", vec![good()]).is_err());
        assert_eq!(fs::read(run.join("skills-v1/mine.txt")).unwrap(), b"mine");
        fs::remove_dir_all(run.join("skills-v1")).unwrap();

        git_init(&work);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "start"]);
        let tools = folder(&TOOLS[0]);
        let tracked = work.join(tools).join("lina-old/SKILL.md");
        write(&tracked, "the repository's\n");
        write(&work.join(tools).join("lina-old").join(MARKER), "");
        write(&work.join(tools).join("lina-gone").join(MARKER), "");
        git(&work, &["add", "--force", &format!("{tools}/lina-old/SKILL.md")]);
        worker_prompt(&work, Some(t.path()), &worker("v1", vec![good()], "p")).unwrap();
        assert_eq!(fs::read_to_string(&tracked).unwrap(), "the repository's\n");
        assert!(!work.join(tools).join("lina-gone").exists());
        assert!(!work.join(tools).join("lina-ok").exists());
        let manual = work.join("skills/ok/SKILL.md");
        write(&manual, "Tracked content");
        git(&work, &["add", "skills/ok/SKILL.md"]);
        fs::remove_file(&manual).unwrap();
        assert!(worker_prompt(&work, Some(t.path()), &worker("v2", vec![good()], "p")).is_err());
        assert!(!run.join("skills-v2").exists() && !manual.exists());
    }

    #[test]
    fn worker_prompt_keeps_fixed_prefix_and_handles_korean_and_supplementary_chars() {
        let temp = TempDir::new("worker-prompt-contract");
        let work = temp.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let body = "# 한글 𐐷\n".as_bytes();
        let pkg = worker(
            "v1",
            vec![skill("korean-check", &[("SKILL.md", body)])],
            "You are a LINA Worker.\nChoose the method for the task.",
        );
        let first = worker_prompt(&work, None, &pkg).unwrap();
        let second = worker_prompt(&work, None, &pkg).unwrap();
        assert_eq!(first, second, "worker_prompt must be byte-identical across runs");
        assert!(first.starts_with("You are a LINA Worker.\nChoose the method for the task."));
        assert!(first.contains("## Work\n\nYour work folder is "));
        assert!(first.contains("## Skills\n\nThis run's skills, version v1"));
        assert!(first.contains("korean-check/SKILL.md"));
        let copied = temp.path().join("skills-v1/korean-check/SKILL.md");
        assert_eq!(fs::read(copied).unwrap(), body);
    }
}
