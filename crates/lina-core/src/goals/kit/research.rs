//! The research kit (#539): its skills and prompt for a worker run, the owner's config, and the core's rerun of the
//! kit's proof, the pinned `sourcechk` check, on the files a run uploaded.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;
use uuid::Uuid;

use super::{Kit, assemble, manifest};
use crate::goals::run_skills::{Folder, GatherError, SkillFile};
use crate::kits::{self, Proof, Text};

const SAMPLE: &str = include_str!("../../../../../library/kits/research/config.sample.yaml");
/// Calls the pinned check with the core's read path: the run's own copies of its sources.
const DRIVER: &str = include_str!("research/rerun.mjs");

/// How long the core waits for one rerun of the check.
pub const RERUN_LIMIT: Duration = Duration::from_secs(60);

fn kit() -> &'static kits::Manifest {
    manifest("research")
}

/// Whether a task naming the skills `named` is research work. A task's kind in the store is `code` or `other`, so a
/// task other than code that names the kit's entry skill is the kit's to run.
pub fn asked(named: &[String]) -> bool {
    kit()
        .skills
        .entry
        .iter()
        .any(|entry| named.iter().any(|n| n == entry.as_str()))
}

/// The entry skills open the prompt, followed by the owner's preferred sources. A named skill the manifest does not
/// give, such as another kit's entry, is refused.
pub fn research(folder: &Folder, named: &[String], config: &Config) -> Result<Kit, GatherError> {
    let (skills, mut prompt) = assemble(&kit().skills, folder, named)?;
    if !config.sources.preferred.is_empty() {
        prompt.push_str("The owner's preferred sources, to search first:\n");
        for source in &config.sources.preferred {
            prompt.push_str("- ");
            prompt.push_str(source.as_str());
            prompt.push('\n');
        }
    }
    Ok(Kit {
        skills,
        agents: Vec::new(),
        prompt,
    })
}

/// The owner's config, in the shape of `library/kits/research/config.sample.yaml`. It chooses only within the
/// manifest: every key is known, so a config that adds a host, paid tool, secret name or permission does not parse.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub sources: Sources,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    /// Documents or sites to search first. Naming one grants no read, sign-in or spend.
    pub preferred: Vec<Preferred>,
}

/// One line naming a document or site, written as a YAML string. An address is http or https and carries no sign-in.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Text")]
pub struct Preferred(String);

impl Preferred {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<Text> for Preferred {
    type Error = &'static str;

    fn try_from(Text(text): Text) -> Result<Self, Self::Error> {
        let text = text.trim();
        if text.is_empty() || text.chars().any(char::is_control) {
            return Err("a preferred source is one line naming a document or site");
        }
        // A title may hold a colon ("Harbor Town: water"), which parses as an opaque URL. An address is a URL with a
        // known scheme, such as file:, or with a host.
        if let Ok(url) = url::Url::parse(text)
            && (url.is_special() || !url.cannot_be_a_base())
            && !(matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none())
        {
            return Err("a preferred address is http or https and carries no sign-in");
        }
        Ok(Preferred(text.to_owned()))
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, serde_norway::Error> {
        serde_norway::from_str(text)
    }

    /// The sample config the kit ships, which a run is given until the owner keeps one in core storage.
    pub fn sample() -> &'static Config {
        static SAMPLE_CONFIG: LazyLock<Config> = LazyLock::new(|| {
            Config::parse(SAMPLE)
                .expect("library/kits/research/config.sample.yaml is compiled in and checked by the kit tests")
        });
        &SAMPLE_CONFIG
    }
}

/// The kit's rerun proof, a script's path in the folder of one of its skills: `sourcechk/scripts/check.mjs`.
pub fn checker() -> &'static str {
    kit()
        .checks
        .proof
        .iter()
        .find_map(|proof| match proof {
            Proof::Rerun(script) => Some(script.as_str()),
            _ => None,
        })
        .expect("library/kits/research names its rerun, as the kit tests check")
}

/// What the core's rerun of the kit's check found on a run's uploads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The check exited 0 with `passed`: every claim is verified against the run's copies of its sources. The counts
    /// are the sources and claims the check read.
    Passed { sources: usize, claims: usize },
    /// The check exited 1 with `failed`: each claim it did not verify, as `<claim>: <why>` or
    /// `<claim> on <source>: <why>`.
    Failed(Vec<String>),
    /// The uploads cannot be checked: a required artifact is missing, a name is no path inside the result folder, or
    /// the check exited 2 with `invalid` and these problems.
    Refused(Vec<String>),
    /// The check gave no result it agrees with: it did not start, overran, crashed, or its exit and output disagree.
    /// Never a pass.
    Broken(String),
}

/// Reruns the kit's `rerun` proof on a run's uploads, by name, in a private folder removed afterwards. The script and
/// its skill come from `skills`, the core's own folder, so no uploaded file is ever run.
pub async fn rerun(
    skills: &Folder,
    uploaded: BTreeMap<String, Vec<u8>>,
    limit: Duration,
) -> Verdict {
    let problems = unplaceable(&uploaded);
    if !problems.is_empty() {
        return Verdict::Refused(problems);
    }
    let (skill, path) = checker()
        .split_once('/')
        .expect("a rerun script is a path in a skill's folder");
    let files = match skills.gather(&[skill.to_owned()], |_, _| true) {
        Ok(gathered) => gathered
            .skills
            .into_iter()
            .find(|s| s.name == skill)
            .map(|s| s.files)
            .unwrap_or_default(),
        Err(error) => return Verdict::Broken(format!("the check's skill is not read: {error}")),
    };
    let root = std::env::temp_dir().join(format!("lina-rerun-{}", Uuid::new_v4().simple()));
    // The blocking job owns the folder until it hands it back, so a rerun dropped while staging still removes it.
    let placed = tokio::task::spawn_blocking(move || {
        let staged = Staged(root);
        stage(&staged.0, &files, &uploaded).map(|()| staged)
    })
    .await;
    match placed.map_err(io::Error::other).and_then(|placed| placed) {
        Ok(staged) => run(&staged.0, &staged.0.join("skill").join(path), limit).await,
        Err(error) => Verdict::Broken(format!("the uploads were not staged: {error}")),
    }
}

/// Problems that keep the uploads out of a result folder: a required artifact that is missing, and a name that is
/// not a relative path of plain parts or that another name uses as a folder.
fn unplaceable(uploaded: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    let mut problems: Vec<String> = kit()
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

/// Removes the staging folder however the rerun ends.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `root/skill` holds the check's skill, `root/rerun.mjs` the driver and `root/result` the uploads. Every file is new,
/// so nothing an upload names can be a link out of the folder.
fn stage(root: &Path, skill: &[SkillFile], uploaded: &BTreeMap<String, Vec<u8>>) -> io::Result<()> {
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
    place(root.join("rerun.mjs"), DRIVER.as_bytes())?;
    fs::create_dir(root.join("result"))?;
    for (name, bytes) in uploaded {
        place(root.join("result").join(name), bytes)?;
    }
    Ok(())
}

/// Runs the driver from `root/result` with no environment but `PATH` and reads the check's exit and output together.
/// The driver is told the result's own artifacts, which are never a source's copy.
async fn run(root: &Path, script: &Path, limit: Duration) -> Verdict {
    let mut command = Command::new("node");
    command
        .arg(root.join("rerun.mjs"))
        .arg(script)
        .args(kit().result.artifacts.iter().map(kits::Name::as_str))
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
    let count = |key: &str| out[key].as_array().map_or(0, Vec::len);
    match (code, out["result"].as_str()) {
        (Some(0), Some("passed")) => Verdict::Passed {
            sources: count("sources"),
            claims: count("claims"),
        },
        (Some(1), Some("failed")) => Verdict::Failed(bounded(all_unverified(&out))),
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

/// The most reasons a failed or refusing check reports, and the longest each is. Claim and source ids and the problems
/// of a sources file are the run's own text, and the core keeps the reasons as the run's cause, so they are bounded
/// here.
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

/// Each claim the check did not verify, with why: a source that did not open, a quote not in its source, or a
/// computed value that differs.
fn all_unverified(out: &Value) -> Vec<String> {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let unopened: BTreeMap<String, String> = out["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["opens"] != Value::Bool(true))
        .map(|s| (text(&s["id"]), text(&s["reason"])))
        .collect();
    let mut reasons = Vec::new();
    for claim in out["claims"].as_array().into_iter().flatten() {
        let id = text(&claim["id"]);
        match claim["verdict"].as_str() {
            Some("verified") => continue,
            Some("unverified") => {
                reasons.push(format!("{id}: no evidence"));
                continue;
            }
            _ => {}
        }
        let before = reasons.len();
        for evidence in claim["evidence"].as_array().into_iter().flatten() {
            if evidence["found"] == Value::Bool(true) {
                continue;
            }
            let source = text(&evidence["source"]);
            let why = unopened
                .get(&source)
                .cloned()
                .unwrap_or_else(|| text(&evidence["reason"]));
            reasons.push(format!("{id} on {source}: {why}"));
        }
        if claim["calc"]["matches"] == Value::Bool(false) {
            reasons.push(format!(
                "{id}: the value {} differs from the computed {}",
                claim["calc"]["claimed"], claim["calc"]["computed"]
            ));
        }
        if reasons.len() == before {
            reasons.push(format!("{id}: failed"));
        }
    }
    reasons
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn library() -> Folder {
        Folder::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library/skills")).unwrap()
    }

    fn sources(capture: &str) -> String {
        serde_json::json!({
            "sources": [{"id": "s1", "title": "Harbor Town Water Report", "url": "https://reports.example/water",
                "published_on": null, "period_start": null, "period_end": null,
                "read_at": "2026-12-10T09:30:00+09:00", "capture": capture}],
            "claims": [{"id": "c1", "evidence": [{"source": "s1", "quote": "Rainfall in 2024 was 1,240 mm", "value": "1,240"}]}]
        })
        .to_string()
    }

    /// The driver on a result folder built by hand, which the staging never builds: a copy that is a link.
    async fn on_folder(build: impl FnOnce(&Path)) -> Verdict {
        let root =
            std::env::temp_dir().join(format!("lina-rerun-test-{}", Uuid::new_v4().simple()));
        let staged = Staged(root.clone());
        let skill = library()
            .gather(&["sourcechk".to_owned()], |_, _| true)
            .unwrap()
            .skills
            .remove(0)
            .files;
        stage(&root, &skill, &BTreeMap::new()).unwrap();
        build(&root);
        run(
            &staged.0,
            &root.join("skill/scripts/check.mjs"),
            RERUN_LIMIT,
        )
        .await
    }

    #[tokio::test]
    async fn a_copy_that_links_out_of_the_result_folder_does_not_open() {
        let page = "<p>Rainfall in 2024 was 1,240 mm</p>";
        let inside = on_folder(|root| {
            fs::write(root.join("result/page.html"), page).unwrap();
            fs::write(root.join("result/sources.json"), sources("page.html")).unwrap();
        })
        .await;
        assert_eq!(
            inside,
            Verdict::Passed {
                sources: 1,
                claims: 1
            }
        );
        let linked = on_folder(|root| {
            fs::write(root.join("outside.html"), page).unwrap();
            symlink(root.join("outside.html"), root.join("result/page.html")).unwrap();
            fs::write(root.join("result/sources.json"), sources("page.html")).unwrap();
        })
        .await;
        assert_eq!(
            linked,
            Verdict::Failed(vec![
                "c1 on s1: did not open: the copy is not a file inside the result folder".into()
            ])
        );
    }

    #[test]
    fn the_reasons_of_a_failed_check_are_bounded() {
        let id = "c".repeat(10_000);
        let claims: Vec<Value> = (0..200)
            .map(|_| serde_json::json!({"id": id, "verdict": "unverified"}))
            .collect();
        let reasons = bounded(all_unverified(
            &serde_json::json!({"result": "failed", "claims": claims}),
        ));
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
        let uploaded: BTreeMap<String, Vec<u8>> = ["report.md", "sources.json", "a", "a/b", "ab"]
            .into_iter()
            .map(|n| (n.to_owned(), Vec::new()))
            .collect();
        assert_eq!(
            unplaceable(&uploaded),
            ["\"a\" is both a file and a folder"]
        );
    }
}
