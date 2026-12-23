//! What the pages of the library name, read both ways: forward, the skills a page sends its reader to; backward, the
//! kits, pages and checks a change reaches. Both come from the manifests and the pages themselves, so there is no list
//! to keep beside them. A reference that cannot be read for certain widens what a change reaches, never narrows it.
//! Checks of the library read this; no run and no conversation does.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::{fs, io};

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Listed, Manifest, Name, Proof};
use crate::goals::guidance::Task;
use crate::goals::run_skills::Folder;
use crate::goals::{kit, worker};
use crate::skills::frontmatter_yaml;

/// The kind of a run no kit claims; its default skills are [`worker::OTHER_SKILLS`].
pub const OTHER: &str = "other";

/// What one page names.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Named {
    pub skills: BTreeSet<String>,
    /// The page builds a skill's path from a placeholder such as `../<name>/SKILL.md`, so it may send its reader to
    /// any skill.
    pub any: bool,
}

/// The skills of `known` that `text` names: in a path (`../tdd/SKILL.md`), between backticks or asterisks (`tdd`,
/// **Prove It Works** for `principle-prove-it-works`), or under `related_skills`.
pub fn named<'a>(text: &str, known: impl Fn(&str) -> bool + 'a) -> Named {
    let mut named = Named::default();
    for path in text.split(|c: char| !(c.is_ascii_alphanumeric() || "-_./<>".contains(c))) {
        let parts: Vec<&str> = path.split('/').collect();
        for pair in parts.windows(2) {
            if !(pair[1] == "SKILL.md" || matches!(pair[1], "scripts" | "references" | "playbooks"))
            {
                continue;
            }
            if pair[0].contains('<') {
                named.any |= pair[1] == "SKILL.md";
            } else if known(pair[0]) {
                named.skills.insert(pair[0].to_owned());
            }
        }
    }
    for line in text.lines() {
        for mark in ["`", "**"] {
            for marked in line.split(mark).skip(1).step_by(2) {
                let name = kebab(marked);
                let principle = format!("principle-{name}");
                named
                    .skills
                    .extend([name, principle].into_iter().filter(|name| known(name)));
            }
        }
    }
    if let Some(yaml) = frontmatter_yaml(text) {
        match serde_norway::from_str::<serde_norway::Value>(&yaml) {
            Ok(front) => named.skills.extend(
                crate::skills::related_skills_in(&front)
                    .into_iter()
                    .filter(|name| known(name)),
            ),
            Err(_) if yaml.contains("related_skills") => named.any = true,
            Err(_) => {}
        }
    }
    named
}

fn kebab(title: &str) -> String {
    title
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// A `library` folder: the digest of each file, and the text of those that hold text, by their path inside it.
#[derive(Default)]
pub struct Library {
    pub(super) digests: BTreeMap<String, String>,
    pages: BTreeMap<String, String>,
    folder: Option<Folder>,
}

/// The skills a run of one kind of work chooses among at a step.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Offer {
    /// The kit's entry skills and those the step opened.
    pub open: BTreeSet<String>,
    /// What the open skills send the run to, with when each applies and what it asks for.
    pub offered: BTreeMap<String, String>,
    /// The run is given these too, though no open skill names them.
    pub held: BTreeSet<String>,
    /// The step or an open skill names these, and a run of this kind is not given them.
    pub withheld: BTreeSet<String>,
}

/// What a change to some files of the library reaches.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Impact {
    /// The skills that changed, and every skill that sends its reader to one of them, directly or through another.
    pub skills: BTreeSet<String>,
    /// The kinds of work whose runs are given one of `skills`. `other` is a run no kit claims.
    pub kits: BTreeSet<String>,
    /// The pages outside `skills/` that changed or name one of the changed skills.
    pub pages: BTreeSet<String>,
    /// The scripts to run again: the proofs of `kits` and the tests beside `skills`.
    pub checks: BTreeSet<String>,
    /// Why the change reaches the whole library, when what it reaches cannot be told.
    pub everything: Vec<String>,
}

impl Library {
    pub fn read(root: &Path) -> io::Result<Self> {
        fn walk(root: &Path, dir: &Path, library: &mut Library) -> io::Result<()> {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let (path, name) = (entry.path(), entry.file_name());
                if name.as_encoded_bytes().starts_with(b".") || name == "node_modules" {
                    continue;
                }
                if entry.file_type()?.is_dir() {
                    walk(root, &path, library)?;
                } else {
                    let inside = path.strip_prefix(root).unwrap_or(&path);
                    let executable = fs::metadata(&path)?.permissions().mode() & 0o111 != 0;
                    let name = inside.to_string_lossy().into_owned();
                    library.insert(name, fs::read(&path)?, executable);
                }
            }
            Ok(())
        }
        let mut library = Self::default();
        walk(root, root, &mut library)?;
        let folder = Folder::read(&root.join("skills")).map_err(io::Error::other)?;
        library.folder = Some(folder);
        Ok(library)
    }

    pub fn of(files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        let mut library = Self::default();
        for (path, bytes) in files {
            library.insert(path, bytes, false);
        }
        library
    }

    fn insert(&mut self, path: String, bytes: Vec<u8>, executable: bool) {
        // The worker preserves whether a file can run, even when its contents stay the same.
        let mut hash = Sha256::new();
        hash.update([u8::from(executable)]);
        hash.update(&bytes);
        let digest = base16ct::lower::encode_string(&hash.finalize());
        self.digests.insert(path.clone(), digest);
        if let Ok(text) = String::from_utf8(bytes) {
            self.pages.insert(path, text);
        }
    }

    /// What a run of `kind` chooses among once a step has opened `opened`, or `None` for an invalid selection.
    pub fn offer(&self, kind: &str, opened: &[String], kits: &[Manifest]) -> Option<Offer> {
        let kit = kits.iter().find(|kit| kit.kind.as_str() == kind);
        let skills = self.skills();
        let given: BTreeSet<String> = if let Some(kit) = kit {
            skills
                .iter()
                .filter(|name| kit.skills.gives(name, opened, kits))
                .map(|name| (*name).to_owned())
                .collect()
        } else {
            if kind != OTHER || kit::selected(Task::Other, opened).is_some() {
                return None;
            }
            // No manifest covers this case. Use the worker's own selection and dependency checks.
            worker::kit(self.folder.as_ref()?, Task::Other, opened)
                .ok()?
                .skills
                .skills
                .into_iter()
                .map(|skill| skill.name)
                .collect()
        };
        let entry = kit.into_iter().flat_map(|kit| &kit.skills.entry);
        let (open, refused): (BTreeSet<String>, BTreeSet<String>) = entry
            .map(|name| name.as_str().to_owned())
            .chain(opened.iter().cloned())
            .partition(|name| given.contains(name));
        let mut names = BTreeSet::new();
        for (page, text) in &self.pages {
            if skill_of(page).is_some_and(|skill| open.contains(skill)) {
                names.extend(named(text, |name| skills.contains(name)).skills);
            }
        }
        if kit.is_none() {
            names.extend(worker::OTHER_SKILLS.map(str::to_owned));
        }
        let (named, mut withheld): (BTreeSet<String>, BTreeSet<String>) =
            names.into_iter().partition(|name| given.contains(name));
        withheld.extend(refused);
        let offered: BTreeMap<String, String> = named
            .difference(&open)
            .map(|name| (name.clone(), self.described(name)))
            .collect();
        let held = given
            .into_iter()
            .filter(|name| !open.contains(name) && !offered.contains_key(name))
            .collect();
        Some(Offer {
            open,
            offered,
            held,
            withheld,
        })
    }

    /// What a skill's page says of when it applies and what it asks for.
    fn described(&self, skill: &str) -> String {
        self.pages
            .get(&format!("skills/{skill}/SKILL.md"))
            .and_then(|text| frontmatter_yaml(text))
            .and_then(|yaml| serde_norway::from_str::<serde_norway::Value>(&yaml).ok())
            .and_then(|front| front["description"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    pub(super) fn skills(&self) -> BTreeSet<&str> {
        self.pages
            .keys()
            .filter_map(|path| path.strip_prefix("skills/")?.strip_suffix("/SKILL.md"))
            .filter(|name| !name.contains('/'))
            .collect()
    }

    /// Every link that leads nowhere: a relative link or a principle's name with no skill behind it, and a link from
    /// a skill a kit gives to one that no run of the kit holds.
    pub fn broken(&self, kits: &[Manifest]) -> Vec<String> {
        let skills = self.skills();
        let mut broken = Vec::new();
        for (page, text) in &self.pages {
            let Some(inside) = page.strip_prefix("skills/").filter(|p| p.ends_with(".md")) else {
                continue;
            };
            let from = inside.split('/').next().unwrap_or_default();
            for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
                if word
                    .strip_prefix("principle-")
                    .is_some_and(|rest| rest.contains('-') && !rest.ends_with('-'))
                    && !skills.contains(word)
                {
                    broken.push(format!("{page} names {word}, which is no skill"));
                }
            }
            for link in links(text) {
                let Some(target) = resolve(page, link) else {
                    continue;
                };
                let found = self.pages.contains_key(&target)
                    || self.pages.keys().any(|p| {
                        p.strip_prefix(&target)
                            .is_some_and(|rest| rest.starts_with('/'))
                    });
                if !found {
                    broken.push(format!("{page} links to {link}, which is not there"));
                    continue;
                }
                let Some(to) = skill_of(&target) else {
                    continue;
                };
                for kit in kits {
                    if given(kit, from, kits) && !given(kit, to, kits) {
                        let kind = kit.kind.as_str();
                        broken.push(format!(
                            "{page} links to {to}, which no {kind} run is given with {from}"
                        ));
                    }
                }
            }
        }
        broken
    }

    /// What a change to `changed` reaches: paths as `git diff --name-only` gives them, starting with `toolbox/`.
    pub fn impact(&self, changed: &[&str], kits: &[Manifest]) -> Impact {
        let skills = self.skills();
        let mut impact = Impact::default();
        let mut seeds = BTreeSet::new();
        for path in changed {
            // Diffs that span the move still name removed files under the old root.
            let inside = path
                .strip_prefix("toolbox/")
                .or_else(|| path.strip_prefix("library/"))
                .unwrap_or(path);
            let parts: Vec<&str> = inside.split('/').collect();
            match parts.as_slice() {
                // A removed skill is still a name that pages may carry.
                ["skills", name, _, ..] => {
                    seeds.insert((*name).to_owned());
                }
                // `listed: all` leaves out what the other kits enter through, so one manifest moves another's list.
                ["kits", kind, file, ..] => {
                    impact.kits.insert((*kind).to_owned());
                    if *file == "manifest.yaml" {
                        impact.kits.extend(
                            kits.iter()
                                .filter(|kit| kit.skills.listed == Listed::All)
                                .map(|kit| kit.kind.as_str().to_owned()),
                        );
                    }
                    impact.pages.insert(inside.to_owned());
                }
                ["README.md" | "NOTICES.md" | "LIBRARY-GUIDE.md" | "LIBRARY-GUIDE.ko.md"]
                | ["kits", "README.md"] => {
                    impact.pages.insert(inside.to_owned());
                }
                ["base", ..] => impact
                    .everything
                    .push(format!("{inside} is read by every conversation and goal")),
                ["workers", ..] => impact
                    .everything
                    .push(format!("{inside} is read by every run with workers")),
                _ => impact
                    .everything
                    .push(format!("what reads {inside} is not known")),
            }
        }
        let known = |name: &str| skills.contains(name) || seeds.contains(name);
        let mut callers: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        let mut any = BTreeSet::new();
        for (page, text) in &self.pages {
            let names = named(text, known);
            let Some(skill) = skill_of(page) else {
                if names.skills.iter().any(|name| seeds.contains(name)) {
                    impact.pages.insert(page.clone());
                }
                continue;
            };
            if names.any {
                any.insert(skill);
            }
            for name in names.skills {
                callers.entry(name).or_default().insert(skill);
            }
        }
        let direct = seeds.clone();
        let mut todo: Vec<String> = seeds.into_iter().collect();
        if !todo.is_empty() {
            todo.extend(any.into_iter().map(str::to_owned));
        }
        while let Some(name) = todo.pop() {
            if impact.skills.insert(name.clone()) {
                let from = callers.get(&name).into_iter().flatten();
                todo.extend(from.map(|caller| (*caller).to_owned()));
            }
        }
        // A kit is reached through a skill its runs hold. A caller counts only where the run can open what it names.
        for kit in kits {
            if direct.iter().any(|name| given(kit, name, kits)) {
                impact.kits.insert(kit.kind.as_str().to_owned());
            }
        }
        if direct
            .iter()
            .any(|name| worker::OTHER_SKILLS.contains(&name.as_str()))
        {
            impact.kits.insert(OTHER.to_owned());
        }
        if !impact.everything.is_empty() {
            impact.skills = skills.iter().map(|name| (*name).to_owned()).collect();
            impact.kits = kits.iter().map(|k| k.kind.as_str().to_owned()).collect();
            impact.kits.insert(OTHER.to_owned());
        }
        for kit in kits {
            if impact.kits.contains(kit.kind.as_str()) {
                impact
                    .checks
                    .extend(kit.checks.proof.iter().filter_map(|proof| match proof {
                        Proof::Rerun(script) => Some(format!("toolbox/skills/{}", script.as_str())),
                        Proof::Forge | Proof::Artifacts => None,
                    }));
            }
        }
        impact.checks.extend(
            self.pages
                .keys()
                .filter(|page| page.contains(".test."))
                .filter(|page| skill_of(page).is_some_and(|skill| impact.skills.contains(skill)))
                .map(|page| format!("toolbox/{page}")),
        );
        impact
    }
}

/// The skill whose folder holds the file at `path`.
fn skill_of(path: &str) -> Option<&str> {
    path.strip_prefix("skills/")?.split('/').next()
}

/// Whether some run of `kit` is given the skill, its gated ones included.
fn given(kit: &Manifest, skill: &str, kits: &[Manifest]) -> bool {
    let asked: Vec<String> = kit
        .skills
        .on_request
        .iter()
        .map(Name::as_str)
        .map(str::to_owned)
        .collect();
    kit.skills.gives(skill, &asked, kits)
}

/// The targets of a page's relative Markdown links, without those built from a placeholder.
fn links(text: &str) -> impl Iterator<Item = &str> {
    text.split("](")
        .skip(1)
        .filter_map(|rest| rest.split([')', '#', ' ']).next())
        .filter(|link| link.starts_with("../") || link.starts_with("./"))
        .filter(|link| !link.contains('<'))
}

fn resolve(page: &str, link: &str) -> Option<String> {
    let mut path = PathBuf::from(page);
    path.pop();
    for part in Path::new(link).components() {
        match part {
            Component::ParentDir => {
                if !path.pop() {
                    return None;
                }
            }
            Component::Normal(name) => path.push(name),
            _ => {}
        }
    }
    Some(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goals::run_skills::GatherError;
    use crate::kits;
    use crate::kits::evidence::{Evidence, Ran};

    struct TempLibrary(PathBuf);

    impl TempLibrary {
        fn new(caller_frontmatter: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("lina-kits-refs-{}", uuid::Uuid::new_v4().simple()));
            let temp = Self(root);
            temp.write("follow-playbook", "# Follow a playbook\n");
            temp.write("caller", &format!("{caller_frontmatter}# Caller\n"));
            temp.write(
                "review",
                "---\ndescription: Check the work.\n---\n# Review\n",
            );
            temp.write("unrelated", "# Unrelated\n");
            temp
        }

        fn write(&self, skill: &str, text: &str) {
            let dir = self.0.join("skills").join(skill);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), text).unwrap();
        }
    }

    impl Drop for TempLibrary {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_offer_holds_the_skills_a_worker_of_that_kind_is_given() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox");
        let library = Library::read(&root).unwrap();
        let folder = Folder::read(&root.join("skills")).unwrap();
        for (kind, task, named) in [
            ("code", Task::Code, &[][..]),
            ("code", Task::Code, &["arena"][..]),
            (OTHER, Task::Other, &[]),
            (OTHER, Task::Other, &["operations-health"]),
            ("browser", Task::Other, &["computer-work"]),
            ("operations", Task::Other, &["operations-change"]),
            ("research", Task::Other, &["research-report"]),
            ("image", Task::Other, &["image-generate"]),
            ("transcribe", Task::Other, &["transcribe"]),
        ] {
            let named: Vec<String> = named.iter().map(|name| (*name).to_owned()).collect();
            let offer = library.offer(kind, &named, kits::bundled()).unwrap();
            let mut offered: BTreeSet<String> = offer.offered.into_keys().collect();
            offered.extend(offer.open);
            offered.extend(offer.held);
            let kit = worker::kit(&folder, task, &named).unwrap();
            let given: BTreeSet<String> = kit.skills.skills.into_iter().map(|s| s.name).collect();
            assert_eq!(offered, given, "{kind} {named:?}");
        }
    }

    #[test]
    fn block_and_inline_related_skills_drive_worker_preview_impact_and_recheck() {
        let forms = [
            (
                "block",
                "---\nmetadata:\n  hermes:\n    related_skills:\n      - review\n---\n",
            ),
            (
                "inline",
                "---\nmetadata:\n  hermes:\n    related_skills: [review]\n---\n",
            ),
        ];
        for (form, front) in forms {
            let temp = TempLibrary::new(front);
            let skills_dir = temp.0.join("skills");
            let before = Library::read(&temp.0).unwrap();
            let folder = Folder::read(&skills_dir).unwrap();
            let asked = ["caller".to_owned()];

            for (kind, task) in [(OTHER, Task::Other), ("code", Task::Code)] {
                let packaged: BTreeSet<String> = worker::kit(&folder, task, &asked)
                    .unwrap()
                    .skills
                    .skills
                    .into_iter()
                    .map(|skill| skill.name)
                    .collect();
                assert!(packaged.contains("review"), "{form} {kind}: {packaged:?}");
                let offer = before.offer(kind, &asked, kits::bundled()).unwrap();
                assert_eq!(
                    offer.offered.get("review").map(String::as_str),
                    Some("Check the work."),
                    "{form} {kind}: {offer:?}"
                );
            }

            let impact = before.impact(&["toolbox/skills/review/SKILL.md"], kits::bundled());
            assert!(impact.skills.contains("caller"), "{form}: {impact:?}");
            assert!(!impact.skills.contains("unrelated"), "{form}: {impact:?}");

            let evidence = Evidence::of(
                vec![
                    Ran {
                        check: "caller-check".to_owned(),
                        passed: true,
                        skills: BTreeSet::from(["caller".to_owned()]),
                        kits: BTreeSet::new(),
                        conditions: BTreeMap::new(),
                    },
                    Ran {
                        check: "unrelated-check".to_owned(),
                        passed: true,
                        skills: BTreeSet::from(["unrelated".to_owned()]),
                        kits: BTreeSet::new(),
                        conditions: BTreeMap::new(),
                    },
                ],
                &before,
            );
            temp.write(
                "review",
                "---\ndescription: Check the work carefully.\n---\n# Review\nChanged.\n",
            );
            let after = Library::read(&temp.0).unwrap();
            let standing = evidence.against(&after, &BTreeMap::new(), kits::bundled());
            let again: Vec<&str> = standing.again.iter().map(|a| a.check.as_str()).collect();
            assert_eq!(again, ["caller-check"], "{form}: {standing:?}");
            assert_eq!(standing.stands, ["unrelated-check"], "{form}: {standing:?}");

            fs::remove_dir_all(skills_dir.join("review")).unwrap();
            let missing_folder = Folder::read(&skills_dir).unwrap();
            let missing_library = Library::read(&temp.0).unwrap();
            for (kind, task) in [(OTHER, Task::Other), ("code", Task::Code)] {
                assert!(
                    matches!(
                        worker::kit(&missing_folder, task, &asked),
                        Err(GatherError::Missing(name)) if name == "review"
                    ),
                    "{form} {kind}"
                );
            }
            assert_eq!(
                missing_library.offer(OTHER, &asked, kits::bundled()),
                None,
                "{form}"
            );
            let removed =
                missing_library.impact(&["toolbox/skills/review/SKILL.md"], kits::bundled());
            assert!(removed.skills.contains("caller"), "{form}: {removed:?}");
        }
    }

    #[test]
    fn other_defaults_match_between_worker_preview_and_impact() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox");
        let library = Library::read(&root).unwrap();
        let folder = Folder::read(&root.join("skills")).unwrap();
        let packaged: BTreeSet<String> = worker::kit(&folder, Task::Other, &[])
            .unwrap()
            .skills
            .skills
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        let offer = library.offer(OTHER, &[], kits::bundled()).unwrap();
        for default in worker::OTHER_SKILLS {
            assert!(packaged.contains(default), "worker missing {default}");
            assert!(
                offer.offered.contains_key(default),
                "offer missing {default}"
            );
            let path = format!("toolbox/skills/{default}/SKILL.md");
            let impact = library.impact(&[&path], kits::bundled());
            assert!(
                impact.kits.contains(OTHER),
                "impact for {default} missed {OTHER}: {impact:?}"
            );
        }
    }
}
