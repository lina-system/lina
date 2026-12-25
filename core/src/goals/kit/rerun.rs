//! The core's rerun of a kit's pinned check on the files a run uploaded, for every kit whose proof is a `rerun`: the
//! uploads are refused before anything runs when a name is unsafe, staged in a private folder beside the core's own
//! copy of the check, and the check runs there with no environment but `PATH` and a time limit.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;
use uuid::Uuid;

use crate::goals::run_skills::{Folder, SkillFile};
use crate::kits::{self, Proof};
use crate::permissions::redact;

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
    /// The kit's rerun proof, a script's path in the folder of one of its skills, such as `sourcechk/scripts/check.mjs`.
    pub fn script(&self) -> &'static str {
        self.kit
            .checks
            .proof
            .iter()
            .find_map(|proof| match proof {
                Proof::Rerun(script) => Some(script.as_str()),
                _ => None,
            })
            .expect("a kit that reruns its check names it, as the kit tests check")
    }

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
            return Verdict::Refused(bounded(problems));
        }
        let (skill, path) = self
            .script()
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
        let root = match std::path::absolute(
            std::env::temp_dir().join(format!("lina-rerun-{}", Uuid::new_v4().simple())),
        ) {
            Ok(root) => root,
            Err(error) => return Verdict::Broken(format!("the uploads were not staged: {error}")),
        };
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
        let path = std::env::var_os("PATH");
        self.run_with_path(root, script, limit, path.as_deref())
            .await
    }

    /// Like [`Self::run`], passing `path` as the child's `PATH` so missing-interpreter failures can be exercised
    /// without mutating the process environment.
    pub(super) async fn run_with_path(
        &self,
        root: &Path,
        script: &Path,
        limit: Duration,
        path: Option<&OsStr>,
    ) -> Verdict {
        let cwd = root.join("result");
        let entry = if self.driver.is_some() {
            root.join("rerun.mjs")
        } else {
            script.to_path_buf()
        };
        if !entry.is_file() {
            return Verdict::Broken(format!(
                "the check did not start on the core: staged check {} is missing",
                entry.display()
            ));
        }
        let mut command = Command::new("node");
        if self.driver.is_some() {
            command
                .arg(&entry)
                .arg(script)
                .args(self.kit.result.artifacts.iter().map(kits::Name::as_str));
        } else {
            command.arg(&entry);
        }
        command
            .current_dir(&cwd)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Verdict::Broken(spawn_failure(&cwd, path, &error)),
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
            (Some(2), Some("invalid")) => Verdict::Refused(bounded(
                out["problems"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| p.as_str().map_or_else(|| p.to_string(), str::to_owned))
                    .collect(),
            )),
            _ => Verdict::Broken(match code {
                Some(code) => format!("the check exited {code} with no result that agrees"),
                None => "the check ended on a signal".to_owned(),
            }),
        }
    }
}

/// The `reasons` a failed check gives, in its own words.
pub(super) fn reasons(out: &Value) -> Vec<String> {
    out["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|reason| {
            reason
                .as_str()
                .map_or_else(|| reason.to_string(), str::to_owned)
        })
        .collect()
}

fn has_executable(name: &str, path: Option<&OsStr>) -> bool {
    let Some(path) = path else {
        return false;
    };
    std::env::split_paths(path).any(|dir| {
        dir.join(name)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Names the core: the verdict puts this after the work node's own reason, which it is not caused by.
fn spawn_failure(cwd: &Path, path: Option<&OsStr>, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        if !cwd.is_dir() {
            return format!(
                "the check did not start on the core: working directory {} is missing",
                cwd.display()
            );
        }
        if !has_executable("node", path) {
            return if path.is_none_or(OsStr::is_empty) {
                "the check did not start on the core: node was not found because PATH is not set"
            } else {
                "the check did not start on the core: node was not found on PATH"
            }
            .to_owned();
        }
    }
    format!("the check did not start on the core: {error}")
}

/// Runs a kit's `rerun` proof script in an isolated private staging folder with `env_clear()` and `PATH` only.
/// Supports `.mjs`/`.js` (via `node`) and `.sh` (via `sh`).
pub(crate) async fn run_script(
    skill_files: Vec<SkillFile>,
    script_path: &str,
    uploaded: BTreeMap<String, Vec<u8>>,
    limit: Duration,
) -> Verdict {
    let interpreter = if script_path.ends_with(".mjs") || script_path.ends_with(".js") {
        "node"
    } else if script_path.ends_with(".sh") {
        "sh"
    } else {
        return Verdict::Broken(format!("unsupported rerun script extension: {script_path}"));
    };
    let root = match std::path::absolute(
        std::env::temp_dir().join(format!("lina-rerun-{}", Uuid::new_v4().simple())),
    ) {
        Ok(root) => root,
        Err(error) => return Verdict::Broken(format!("the uploads were not staged: {error}")),
    };
    let placed = tokio::task::spawn_blocking(move || {
        let staged = Staged(root);
        stage(&staged.0, &skill_files, None, &uploaded).map(|()| staged)
    })
    .await;
    let staged = match placed.map_err(io::Error::other).and_then(|placed| placed) {
        Ok(staged) => staged,
        Err(error) => return Verdict::Broken(format!("the uploads were not staged: {error}")),
    };
    let entry = staged.0.join("skill").join(script_path);
    if !entry.is_file() {
        return Verdict::Broken(format!(
            "the check did not start on the core: staged check {} is missing",
            entry.display()
        ));
    }
    let path = std::env::var_os("PATH");
    let cwd = staged.0.join("result");
    let mut command = Command::new(interpreter);
    command
        .arg(&entry)
        .current_dir(&cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(path) = path.as_deref() {
        command.env("PATH", path);
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Verdict::Broken(spawn_failure(&cwd, path.as_deref(), &error)),
    };
    let output = match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Verdict::Broken(format!("the check was not read: {error}")),
        Err(_) => {
            return Verdict::Broken(format!("the check did not end within {limit:?}"));
        }
    };
    let out: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    match (output.status.code(), out["result"].as_str()) {
        (Some(0), Some("passed")) => Verdict::Passed,
        (Some(1), Some("failed")) => Verdict::Failed(bounded(
            out["problems"]
                .as_array()
                .or_else(|| out["reasons"].as_array())
                .into_iter()
                .flatten()
                .map(|p| p.as_str().map_or_else(|| p.to_string(), str::to_owned))
                .collect(),
        )),
        (Some(2), Some("invalid")) => Verdict::Refused(bounded(
            out["problems"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| p.as_str().map_or_else(|| p.to_string(), str::to_owned))
                .collect(),
        )),
        _ => Verdict::Broken(match output.status.code() {
            Some(code) => format!("the check exited {code} with no result that agrees"),
            None => "the check ended on a signal".to_owned(),
        }),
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
    let place = |path: PathBuf, bytes: &[u8], executable: bool| -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(bytes)?;
        if executable {
            let mut perms = file.metadata()?.permissions();
            perms.set_mode(perms.mode() | 0o111);
            file.set_permissions(perms)?;
        }
        Ok(())
    };
    for file in skill {
        place(
            root.join("skill").join(&file.path),
            &file.content,
            file.executable,
        )?;
    }
    if let Some(driver) = driver {
        place(root.join("rerun.mjs"), driver.as_bytes(), false)?;
    }
    fs::create_dir(root.join("result"))?;
    for (name, bytes) in uploaded {
        place(root.join("result").join(name), bytes, false)?;
    }
    Ok(())
}

/// The most reasons a failed or refusing check reports, and the longest each is. The reasons quote the run's own
/// text, so what the core keeps of them is masked and then bounded here. The mask also drops the NUL a JSON escape
/// decodes to and no text column holds.
pub(super) const REASONS: usize = 50;
pub(super) const REASON_CHARS: usize = 300;

pub(super) fn bounded(mut reasons: Vec<String>) -> Vec<String> {
    let more = reasons.len().saturating_sub(REASONS);
    reasons.truncate(REASONS);
    for reason in &mut reasons {
        *reason = redact::stored(reason);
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
    fn a_reason_is_masked_before_it_is_cut() {
        let secret = format!("ghp_{}", "a1B2c3".repeat(6));
        for lead in [0, REASON_CHARS - 12] {
            let lead = ".".repeat(lead);
            let [reason] = &bounded(vec![format!("{lead} {secret}")])[..] else {
                panic!("one reason");
            };
            assert!(
                reason.starts_with(&lead) && !reason.contains("a1B2c3"),
                "{reason}"
            );
        }
        let plain = "c1 on s1: the quote is not in the copy".to_owned();
        assert_eq!(bounded(vec![plain.clone()]), [plain]);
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

    #[tokio::test]
    async fn a_missing_working_directory_staged_check_or_node_is_named_when_startup_fails() {
        let check = Check {
            kit: super::super::manifest("operations"),
            driver: None,
            failed: |_| Vec::new(),
        };
        let root =
            std::env::temp_dir().join(format!("lina-rerun-diag-{}", Uuid::new_v4().simple()));
        let staged = Staged(root.clone());
        let skill = vec![SkillFile {
            path: "scripts/check.mjs".into(),
            executable: false,
            content: b"process.stdout.write(JSON.stringify({ result: 'passed' }));\n".to_vec(),
        }];
        stage(&root, &skill, None, &BTreeMap::new()).unwrap();
        let script = root.join("skill/scripts/check.mjs");
        let real_path = std::env::var_os("PATH");
        let empty_bin = root.join("empty-bin");
        fs::create_dir(&empty_bin).unwrap();

        let not_found = io::Error::from(io::ErrorKind::NotFound);
        let no_path = spawn_failure(&root.join("result"), None, &not_found);
        assert!(no_path.contains("PATH is not set"), "{no_path}");
        let empty_path = spawn_failure(&root.join("result"), Some(OsStr::new("")), &not_found);
        assert!(empty_path.contains("PATH is not set"), "{empty_path}");

        let no_node = check
            .run_with_path(
                &root,
                &script,
                Duration::from_secs(5),
                Some(empty_bin.as_os_str()),
            )
            .await;
        assert!(
            matches!(&no_node, Verdict::Broken(why) if why.contains("node was not found on PATH")),
            "{no_node:?}"
        );

        fs::remove_file(&script).unwrap();
        let no_script = check
            .run_with_path(&root, &script, Duration::from_secs(5), real_path.as_deref())
            .await;
        assert!(
            matches!(&no_script, Verdict::Broken(why) if why.contains("staged check") && why.contains("is missing")),
            "{no_script:?}"
        );

        fs::write(&script, &skill[0].content).unwrap();
        fs::remove_dir(root.join("result")).unwrap();
        let no_cwd = check
            .run_with_path(&root, &script, Duration::from_secs(5), real_path.as_deref())
            .await;
        assert!(
            matches!(&no_cwd, Verdict::Broken(why) if why.contains("working directory") && why.contains("is missing")),
            "{no_cwd:?}"
        );
        drop(staged);
    }

    /// The verdict joins this reason to the node's own (lina#2153), so it must say whose failure it is.
    #[test]
    fn a_core_without_node_is_named_instead_of_a_bare_missing_file() {
        let missing = io::Error::from_raw_os_error(libc::ENOENT);
        let why = spawn_failure(&std::env::temp_dir(), Some(OsStr::new("/absent")), &missing);
        assert!(why.contains("on the core"), "{why}");
        assert!(!why.contains("No such file or directory"), "{why}");
    }

    #[tokio::test]
    async fn run_script_preserves_executable_bits_on_skill_helpers() {
        let skill = vec![
            SkillFile {
                path: "scripts/check.mjs".into(),
                executable: false,
                content: concat!(
                    "import { execFileSync } from 'node:child_process';\n",
                    "import { fileURLToPath } from 'node:url';\n",
                    "import path from 'node:path';\n",
                    "const helper = path.join(path.dirname(fileURLToPath(import.meta.url)), 'helper.sh');\n",
                    "const out = execFileSync(helper, [], { encoding: 'utf8' }).trim();\n",
                    "const ok = out === 'ok';\n",
                    "process.stdout.write(JSON.stringify({ result: ok ? 'passed' : 'failed', problems: ok ? [] : [out] }));\n",
                    "process.exit(ok ? 0 : 1);\n",
                )
                .as_bytes()
                .to_vec(),
            },
            SkillFile {
                path: "scripts/helper.sh".into(),
                executable: true,
                content: b"#!/bin/sh\necho ok\n".to_vec(),
            },
        ];
        assert_eq!(
            run_script(
                skill,
                "scripts/check.mjs",
                BTreeMap::new(),
                Duration::from_secs(5)
            )
            .await,
            Verdict::Passed
        );
    }
}
