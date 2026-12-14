//! The core's rerun of a kit's pinned check on the files a run uploaded, for every kit whose proof is a `rerun`: the
//! uploads are refused before anything runs when a name is unsafe, staged in a private folder beside the core's own
//! copy of the check, and the check runs there with no environment but `PATH` and a time limit.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;
use uuid::Uuid;

use crate::goals::run_skills::{Folder, SkillFile};
use crate::kits::{self, Proof};

/// What the core's rerun of a kit's check found on a run's uploads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The check exited 0 with `passed`.
    Passed,
    /// The check exited 1 with `failed`: why, in the kit's words.
    Failed(Vec<String>),
    /// The uploads cannot be checked: a required artifact is missing, a name is no path inside the result folder, or
    /// the check exited 2 with `invalid` and these problems.
    Refused(Vec<String>),
    /// The check gave no result it agrees with: it did not start, overran, crashed, or its exit and output disagree.
    /// Never a pass.
    Broken(String),
}

/// How one kit's check is run and read.
pub(super) struct Check {
    pub kit: &'static kits::Manifest,
    /// A core file staged as `rerun.mjs` and run in the check's place, with the check's path and the result's
    /// artifacts as arguments, for a check that needs something only the core gives it. Without one, the check runs
    /// itself with no argument.
    pub driver: Option<&'static str>,
    /// Why the check failed, from its output.
    pub failed: fn(&Value) -> Vec<String>,
}

impl Check {
    /// Reruns the kit's `rerun` proof on a run's uploads, by name, in a private folder removed afterwards. The script
    /// and its skill come from `skills`, the core's own folder, so no uploaded file is ever run.
    pub async fn rerun(
        &self,
        skills: &Folder,
        uploaded: BTreeMap<String, Vec<u8>>,
        limit: Duration,
    ) -> Verdict {
        let problems = self.unplaceable(&uploaded);
        if !problems.is_empty() {
            return Verdict::Refused(problems);
        }
        let script = self
            .kit
            .checks
            .proof
            .iter()
            .find_map(|proof| match proof {
                Proof::Rerun(script) => Some(script),
                _ => None,
            })
            .expect("a kit that reruns its check names it, as the kit tests check");
        let (skill, path) = script
            .as_str()
            .split_once('/')
            .expect("a rerun script is a path in a skill's folder");
        let files = match skills.gather(&[skill.to_owned()], |_, _| true) {
            Ok(gathered) => gathered
                .skills
                .into_iter()
                .find(|s| s.name == skill)
                .map(|s| s.files)
                .unwrap_or_default(),
            Err(error) => {
                return Verdict::Broken(format!("the check's skill is not read: {error}"));
            }
        };
        let root = std::env::temp_dir().join(format!("lina-rerun-{}", Uuid::new_v4().simple()));
        let driver = self.driver;
        // The blocking job owns the folder until it hands it back, so a rerun dropped while staging still removes it.
        let placed = tokio::task::spawn_blocking(move || {
            let staged = Staged(root);
            stage(&staged.0, &files, driver, &uploaded).map(|()| staged)
        })
        .await;
        match placed.map_err(io::Error::other).and_then(|placed| placed) {
            Ok(staged) => {
                self.run(&staged.0, &staged.0.join("skill").join(path), limit)
                    .await
            }
            Err(error) => Verdict::Broken(format!("the uploads were not staged: {error}")),
        }
    }

    /// Problems that keep the uploads out of a result folder: a required artifact that is missing, and a name that
    /// is not a relative path of plain parts or that another name uses as a folder.
    fn unplaceable(&self, uploaded: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
        let mut problems: Vec<String> = self
            .kit
            .result
            .artifacts
            .iter()
            .filter(|name| !uploaded.contains_key(name.as_str()))
            .map(|name| format!("{} was not uploaded", name.as_str()))
            .collect();
        for name in uploaded.keys() {
            if !crate::artifacts::valid(name) || name.contains('\\') {
                problems.push(format!("{name:?} is not a path inside the result folder"));
            } else if uploaded
                .range(format!("{name}/")..)
                .next()
                .is_some_and(|(other, _)| other.starts_with(&format!("{name}/")))
            {
                problems.push(format!("{name:?} is both a file and a folder"));
            }
        }
        problems
    }

    /// Runs the check, or its driver, from `root/result` with no environment but `PATH`, and reads its exit and
    /// output together.
    pub async fn run(&self, root: &Path, script: &Path, limit: Duration) -> Verdict {
        let mut command = Command::new("node");
        if self.driver.is_some() {
            command
                .arg(root.join("rerun.mjs"))
                .arg(script)
                .args(self.kit.result.artifacts.iter().map(kits::Name::as_str));
        } else {
            command.arg(script);
        }
        command
            .current_dir(root.join("result"))
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Verdict::Broken(format!("the check did not start: {error}")),
        };
        let output = match tokio::time::timeout(limit, child.wait_with_output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(error)) => return Verdict::Broken(format!("the check was not read: {error}")),
            Err(_) => {
                return Verdict::Broken(format!("the check did not end within {limit:?}"));
            }
        };
        let out: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        let code = output.status.code();
        match (code, out["result"].as_str()) {
            (Some(0), Some("passed")) => Verdict::Passed,
            (Some(1), Some("failed")) => Verdict::Failed(bounded((self.failed)(&out))),
            (Some(2), Some("invalid")) => Verdict::Refused(
                out["problems"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| p.as_str().map_or_else(|| p.to_string(), str::to_owned))
                    .collect(),
            ),
            _ => Verdict::Broken(match code {
                Some(code) => format!("the check exited {code} with no result that agrees"),
                None => "the check ended on a signal".to_owned(),
            }),
        }
    }
}

/// Removes the staging folder however the rerun ends.
pub(super) struct Staged(pub PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `root/skill` holds the check's skill, `root/rerun.mjs` the driver when there is one, and `root/result` the uploads.
/// Every file is new, so nothing an upload names can be a link out of the folder.
pub(super) fn stage(
    root: &Path,
    skill: &[SkillFile],
    driver: Option<&str>,
    uploaded: &BTreeMap<String, Vec<u8>>,
) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(root)?;
    let place = |path: PathBuf, bytes: &[u8]| -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(bytes)
    };
    for file in skill {
        place(root.join("skill").join(&file.path), &file.content)?;
    }
    if let Some(driver) = driver {
        place(root.join("rerun.mjs"), driver.as_bytes())?;
    }
    fs::create_dir(root.join("result"))?;
    for (name, bytes) in uploaded {
        place(root.join("result").join(name), bytes)?;
    }
    Ok(())
}

/// The most reasons a failed check reports, and the longest each is. The reasons quote the run's own text, so what
/// the core keeps of them is bounded here.
const REASONS: usize = 50;
const REASON_CHARS: usize = 300;

fn bounded(mut reasons: Vec<String>) -> Vec<String> {
    let more = reasons.len().saturating_sub(REASONS);
    reasons.truncate(REASONS);
    for reason in &mut reasons {
        if let Some((cut, _)) = reason.char_indices().nth(REASON_CHARS) {
            reason.truncate(cut);
            reason.push_str("...");
        }
    }
    if more > 0 {
        reasons.push(format!("and {more} more"));
    }
    reasons
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reasons_of_a_failed_check_are_bounded() {
        let reasons = bounded(vec!["c".repeat(10_000); 200]);
        assert_eq!(reasons.len(), REASONS + 1);
        assert_eq!(reasons[REASONS], "and 150 more");
        assert!(
            reasons
                .iter()
                .all(|r| r.chars().count() <= REASON_CHARS + 3)
        );
    }

    #[test]
    fn a_name_used_as_a_file_and_a_folder_is_refused() {
        let check = Check {
            kit: super::super::manifest("research"),
            driver: None,
            failed: |_| Vec::new(),
        };
        let uploaded: BTreeMap<String, Vec<u8>> = ["report.md", "sources.json", "a", "a/b", "ab"]
            .into_iter()
            .map(|n| (n.to_owned(), Vec::new()))
            .collect();
        assert_eq!(
            check.unplaceable(&uploaded),
            ["\"a\" is both a file and a folder"]
        );
    }
}
