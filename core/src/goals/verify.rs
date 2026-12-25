//! Checking runs stay `checking` until verified so a crash leaves work for the next pass.

pub(crate) mod code;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::SystemTime;

use tokio_postgres::types::Json;

use crate::artifacts;
use crate::forge::Git;
use crate::goals::agent_skills::{self, RecordedRunSkill, SkillSource};
use crate::goals::check::record::{self, Evidence};
use crate::goals::check::{self, Condition, Observation};
use crate::goals::drive::{or_report, shared_or};
use crate::goals::kit::{self, Verdict, browser, operations, research, timetable};
use crate::goals::private_kits::{self, PrivateKitVersion};
use crate::goals::run_result::{Outcome, RunResult};
use crate::goals::run_skills::{Folder, Skills};
use crate::goals::steps::{self, OUTPUTS_FILE, Recorded};
use crate::goals::{self, Artifact, Check, End, RunId, node_tools};
use crate::kits::Proof;
use crate::store::{AgentId, Store, StoreError, Transaction};

const RUN: &str = "SELECT g.agent, t.kind, t.repo, t.done_when, t.skills, r.tool, r.cause, r.exit_code, r.result,
        r.head, coalesce(r.head ~ $2, false) AS pushed, r.started_runtime->>'kit' AS revision, r.kit_checker,
        r.kit_origin,
        r.started_scope->'kit_settings_rev' AS settings_rev,
        floor(extract(epoch FROM coalesce($3::timestamptz, statement_timestamp()) - r.state_at))::bigint AS waited,
        (SELECT coalesce(json_object_agg(a.name, a.bytes), '{}') FROM goals.artifacts a WHERE a.run_id = r.run_id) AS uploaded
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE r.run_id = $1 AND r.state = 'checking'";
const CHECKING: &str = "SELECT run_id FROM goals.runs WHERE state = 'checking' ORDER BY state_at";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Proven,
    /// Proven, with the check and the evidence it read.
    ProvenOn(String),
    Rejected(String),
    Unverified(String),
}

impl Found {
    pub fn as_check(&self) -> Check<'_> {
        match self {
            Found::Proven => Check::Proven,
            Found::ProvenOn(cause) => Check::ProvenOn(cause),
            Found::Rejected(cause) => Check::Rejected(cause),
            Found::Unverified(cause) => Check::Unverified(cause),
        }
    }
}

fn blocked(cause: &str, needs: &str) -> Found {
    Found::Unverified(if needs.is_empty() {
        format!("{cause}: the run says it is blocked")
    } else {
        format!("{cause}: the run says it is blocked, needs {needs}")
    })
}

fn worker_failure(cause: &str) -> Option<Found> {
    matches!(
        cause,
        "authentication" | "permission denied" | "executable not found"
    )
    .then(|| Found::Unverified(cause.to_owned()))
}

fn reported(ended: &str, report: Option<RunResult>) -> Result<RunResult, Found> {
    let Some(rr) = report else {
        return Err(Found::Unverified(format!(
            "{ended}: RESULT.md is missing or does not parse"
        )));
    };
    if rr.result == Outcome::Blocked {
        return Err(blocked(ended, &rr.needs));
    }
    Ok(rr)
}

fn check(
    ended: &str,
    exit_code: Option<i32>,
    report: Option<RunResult>,
    done_when: &str,
    uploaded: &HashMap<String, i64>,
    evidence: &Evidence,
    outputs: Option<&Recorded>,
) -> Found {
    let rr = match reported(ended, report) {
        Ok(rr) => rr,
        Err(found) => return found,
    };
    if ended != "exit" && !ended.starts_with("exit ") {
        return Found::Unverified(format!("{ended}: the run did not exit cleanly"));
    }
    match exit_code {
        Some(0) => {}
        Some(c) => return Found::Unverified(format!("{ended}: the run exited with code {c}")),
        None => return Found::Unverified(format!("{ended}: the run has no exit code")),
    }
    if let Some(name) = rr
        .artifacts
        .iter()
        .find(|name| !uploaded.contains_key(*name))
    {
        return Found::Rejected(format!("{ended}: {name} was not uploaded"));
    }
    match outputs {
        Some(Recorded::Invalid(why)) => {
            return Found::Rejected(format!("{ended}: {OUTPUTS_FILE}: {why}"));
        }
        // Another attempt would read the same result, so the goal session decides. It cannot accept the run.
        Some(Recorded::Failed(why)) => {
            return Found::Unverified(format!("{ended}: {OUTPUTS_FILE}: {why}"));
        }
        Some(Recorded::Unread(why)) => {
            return Found::Unverified(format!("{ended}: {OUTPUTS_FILE} was not read: {why}"));
        }
        Some(Recorded::Valid(_)) | None => {}
    }
    let condition = check::parse_condition(done_when).ok().flatten();
    if rr.artifacts.is_empty() && matches!(condition, None | Some(Condition::NonemptyFiles(_))) {
        return Found::Unverified(format!("{ended}: RESULT.md names no files"));
    }
    let Some(condition) = condition else {
        return Found::Unverified(format!(
            "{ended}: done_when needs review by the goal session"
        ));
    };
    let outcome = if let (Evidence::ReadyAll(readings), Condition::All(_)) = (evidence, &condition)
    {
        let obs: Vec<_> = readings.iter().map(Observation::Node).collect();
        check::evaluate(&condition, &Observation::All(&obs))
    } else {
        let observation = match (evidence, &condition) {
            (Evidence::Ready(reading), _) => Observation::Node(reading),
            (_, Condition::NonemptyFiles(_)) => Observation::Uploads {
                named: &rr.artifacts,
                bytes: uploaded,
            },
            (_, Condition::Command { .. }) => {
                Observation::Unavailable("no command result from the node")
            }
            (_, Condition::File { .. }) => {
                Observation::Unavailable("no file observation from the node")
            }
            (_, Condition::Url { .. }) => Observation::Unavailable("no GET response from the node"),
            (_, Condition::ForgeChecks(_)) => {
                Observation::Unavailable("no Forge checks for this run")
            }
            (_, Condition::All(_)) => {
                Observation::Unavailable("no check observations from the node")
            }
        };
        check::evaluate(&condition, &observation)
    };
    match outcome {
        check::Outcome::Passed => Found::Proven,
        check::Outcome::Failed(why) => Found::Rejected(format!("{ended}: {why}")),
        check::Outcome::Unavailable(why) => Found::Unverified(format!("{ended}: {why}")),
    }
}

pub(super) fn with_branch_check(found: Found, spec: &str, evidence: &Evidence) -> Found {
    if let Found::Unverified(cause) = &found
        && let Ok(Some(condition)) = check::parse_condition(spec)
    {
        let outcome = match evidence {
            Evidence::Ready(reading) => {
                Some(check::evaluate(&condition, &Observation::Node(reading)))
            }
            Evidence::ReadyAll(readings) => {
                let obs: Vec<_> = readings.iter().map(Observation::Node).collect();
                Some(check::evaluate(&condition, &Observation::All(&obs)))
            }
            _ => None,
        };
        if let Some(outcome) = outcome {
            return match outcome {
                check::Outcome::Failed(why) => Found::Rejected(why),
                check::Outcome::Unavailable(why) => Found::Unverified(format!("{cause}. {why}")),
                check::Outcome::Passed => match evidence {
                    Evidence::Ready(check::Reading::OfflineCommand { reason, .. }) => {
                        Found::Unverified(format!("{cause}. {reason}"))
                    }
                    _ => found,
                },
            };
        }
    }
    found
}

async fn upload_mismatch(
    tx: &Transaction<'_>,
    run: RunId,
    spec: &str,
    evidence: &Evidence,
) -> Result<Option<String>, StoreError> {
    let Ok(Some(condition)) = check::parse_condition(spec) else {
        return Ok(None);
    };
    let pairs: Vec<(&Condition, &check::Reading)> = match (&condition, evidence) {
        (Condition::File { .. }, Evidence::Ready(reading)) => vec![(&condition, reading)],
        (Condition::All(items), Evidence::ReadyAll(readings)) => {
            items.iter().zip(readings).collect()
        }
        _ => return Ok(None),
    };
    for (item, reading) in pairs {
        if let (Condition::File { path, .. }, check::Reading::File { sha256, .. }) = (item, reading)
            && let Some(file) = goals::artifact(tx, run, path).await?
            && !base16ct::lower::encode_string(&file.sha256).eq_ignore_ascii_case(sha256)
        {
            return Ok(Some(format!(
                "the uploaded {path} differs from the checked file"
            )));
        }
    }
    Ok(None)
}

/// A kit whose proof the core reruns on the uploads of a run every other check proves.
#[derive(Clone, Copy)]
enum Rerun {
    /// #539: the research kit's source check.
    Research,
    /// #1236: the operations kit's health check.
    Operations,
    /// #540: the browser and computer kit's record check.
    Browser,
    /// #873: the timetable kit's second search of the kept workbook.
    Timetable,
}

impl Rerun {
    /// The kit whose check decides a `lina-engine` run of a task other than code that names `skills`: the kit the
    /// worker's assembly gives that run (`goals::worker::kit`), which refuses a task naming two kits' entry skills.
    fn of(skills: &[String]) -> Option<Self> {
        if research::asked(skills) {
            Some(Self::Research)
        } else if operations::asked(skills) {
            Some(Self::Operations)
        } else if browser::asked(skills) {
            Some(Self::Browser)
        } else if timetable::asked(skills) {
            Some(Self::Timetable)
        } else {
            None
        }
    }

    fn checker(self) -> &'static str {
        match self {
            Self::Research => research::checker(),
            Self::Operations => operations::checker(),
            Self::Browser => browser::checker(),
            Self::Timetable => timetable::checker(),
        }
    }

    fn check_settings(self, settings: &serde_json::Value) -> Result<(), String> {
        match self {
            Self::Research => research::Config::from_settings(settings)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Self::Operations => operations::Config::from_settings(settings)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Self::Browser => Ok(()),
            Self::Timetable => Ok(()),
        }
    }

    async fn rerun(self, skills: &Folder, uploaded: BTreeMap<String, Vec<u8>>) -> Verdict {
        match self {
            Self::Research => research::rerun(skills, uploaded, research::RERUN_LIMIT).await,
            Self::Operations => operations::rerun(skills, uploaded, operations::RERUN_LIMIT).await,
            Self::Browser => browser::rerun(skills, uploaded, browser::RERUN_LIMIT).await,
            Self::Timetable => timetable::rerun(skills, uploaded, timetable::RERUN_LIMIT).await,
        }
    }

    /// What a passing check verified, read from the uploads it passed.
    fn verified(self, uploaded: &BTreeMap<String, Vec<u8>>) -> String {
        let file = |name: &str| uploaded.get(name).map_or(&[][..], Vec::as_slice);
        match self {
            Self::Research => {
                let (sources, claims) = research::listed(file("sources.json"));
                format!(
                    "{} verified against {}",
                    counted(claims, "claim"),
                    counted(sources, "source")
                )
            }
            Self::Operations => {
                let (services, checks) = operations::listed(file("health-after.json"));
                format!(
                    "{} of {} healthy after the change",
                    counted(checks, "health check"),
                    counted(services, "service")
                )
            }
            Self::Browser => {
                let [reads, choices, changes] = browser::listed(file("record.json"));
                format!(
                    "{}, {} and {} settled",
                    counted(reads, "read"),
                    counted(choices, "choice"),
                    counted(changes, "change")
                )
            }
            Self::Timetable => format!(
                "{} found again in the reviewed timetable",
                counted(timetable::listed(file("timetable.json")), "planned train")
            ),
        }
    }
}

/// Keep only the checker and its dependencies from the same folder used to authorize the start.
pub(crate) async fn pin_checker(
    tx: &Transaction<'_>,
    run: RunId,
    named: &[String],
    folder: &Folder,
) -> Result<(), StoreError> {
    let Some(kit) = Rerun::of(named) else {
        return Ok(());
    };
    let (skill, script) = kit.checker().split_once('/').expect("kit checker path");
    let snapshot = folder
        .gather(&[skill.to_owned()], |_, _| true)
        .expect("worker assembly already gathered the checker");
    if !snapshot.skills[0].files.iter().any(|f| f.path == script) {
        return Ok(());
    }
    tx.execute(
        "UPDATE goals.runs SET kit_checker=$2 WHERE run_id=$1 AND kit_checker IS NULL
            AND started_runtime->>'kit'=$3",
        &[&run.0, &Json(snapshot), &folder.version],
    )
    .await?;
    Ok(())
}

/// A run whose kit's check decides it: its uploads as listed under the lock, and how the run ended.
struct Rerunning {
    kit: Rerun,
    revision: Option<String>,
    settings_rev: Option<i32>,
    snapshot: Option<Json<Skills>>,
    recorded_checker: Option<RecordedRunSkill>,
    ended: String,
    uploads: Vec<(String, Artifact)>,
}

impl Rerunning {
    /// Reads the uploads and reruns the kit's check on them, outside every transaction: a rerun takes up to the kit's
    /// `RERUN_LIMIT`.
    async fn check(
        self,
        store: &Store,
        home: &Path,
        run: RunId,
        forge: Option<&Git>,
    ) -> Result<Found, StoreError> {
        let (kit, ended) = (self.kit, self.ended);
        let checker = kit.checker();
        let Some(revision) = self.revision else {
            return Ok(Found::Unverified(format!(
                "{ended}: {checker} did not run: no kit revision was recorded"
            )));
        };
        // Runs started before the snapshot migration can still use an identical installation.
        let skills = match self.snapshot {
            Some(Json(saved)) => Folder::from_snapshot(saved),
            None => match Folder::read(&home.join("skills")) {
                Ok(folder) => folder,
                Err(error) => {
                    return Ok(Found::Unverified(format!(
                        "{ended}: {checker} did not run: kit revision {revision} is unreadable: {error}"
                    )));
                }
            },
        };
        if skills.version != revision {
            return Ok(Found::Unverified(format!(
                "{ended}: {checker} did not run: kit revision {revision} is unavailable"
            )));
        }
        if let Some(ref rec) = self.recorded_checker {
            let checker_skill = checker.split_once('/').map(|(s, _)| s).unwrap_or(checker);
            let actual_hash = skills
                .entries()
                .get(checker_skill)
                .map(|files| agent_skills::skill_content_hash(checker_skill, files));
            if rec.source != SkillSource::Official
                || actual_hash.as_deref() != Some(rec.content_hash.as_str())
            {
                return Ok(Found::Unverified(format!(
                    "{ended}: {checker} did not run: recorded skill revision {} disagrees with pinned checker",
                    rec.revision_key
                )));
            }
        }
        let mut uploaded = BTreeMap::new();
        for (name, artifact) in self.uploads {
            if artifact.large {
                return Ok(Found::Unverified(format!(
                    "{ended}: {checker} did not run: {name} is a large file, which it does not read"
                )));
            }
            match artifacts::read_settled(store, home, forge, run, &name, &artifact).await? {
                Ok(bytes) => uploaded.insert(name, bytes),
                Err(unread) => {
                    return Ok(Found::Unverified(format!(
                        "{ended}: {checker} did not run: {name} was not read: {unread}"
                    )));
                }
            };
        }
        let names = uploaded.keys().cloned().collect::<Vec<_>>().join(", ");
        let verified = kit.verified(&uploaded);
        let verdict = kit.rerun(&skills, uploaded).await;
        let settings = self
            .settings_rev
            .map_or_else(String::new, |rev| format!(" (settings r{rev})"));
        Ok(match verdict {
            Verdict::Passed => Found::ProvenOn(format!(
                "{ended}: {checker} passed{settings}: {verified} in {names}"
            )),
            Verdict::Failed(reasons) => Found::Rejected(format!(
                "{ended}: {checker} failed{settings}: {}",
                reasons.join("; ")
            )),
            Verdict::Refused(problems) => Found::Rejected(format!(
                "{ended}: {checker} refused the uploads{settings}: {}",
                problems.join("; ")
            )),
            Verdict::Broken(why) => {
                Found::Unverified(format!("{ended}: {checker} did not run{settings}: {why}"))
            }
        })
    }
}

enum PendingCheck {
    Bundled(Rerunning),
    Private(PrivateChecking),
}

struct PrivateChecking {
    version: PrivateKitVersion,
    ended: String,
    uploads: Vec<(String, Artifact)>,
}

impl PrivateChecking {
    async fn check(
        self,
        store: &Store,
        home: &Path,
        run: RunId,
        forge: Option<&Git>,
    ) -> Result<Found, StoreError> {
        let ended = self.ended;
        let manifest = match self.version.parse_manifest() {
            Ok(manifest) => manifest,
            Err(error) => {
                return Ok(Found::Unverified(format!(
                    "{ended}: private kit check did not run: {error}"
                )));
            }
        };
        let present: std::collections::BTreeSet<&str> =
            self.uploads.iter().map(|(name, _)| name.as_str()).collect();
        let missing_artifacts = || -> Option<String> {
            let missing: Vec<&str> = manifest
                .result
                .artifacts
                .iter()
                .map(|n| n.as_str())
                .filter(|name| !present.contains(*name))
                .collect();
            (!missing.is_empty()).then(|| {
                format!(
                    "{ended}: private kit missing declared artifact(s): {}",
                    missing.join(", ")
                )
            })
        };
        let mut uploaded: Option<BTreeMap<String, Vec<u8>>> = None;
        let mut ran_proof = false;
        let mut passed_notes = Vec::new();
        for proof in &manifest.checks.proof {
            match proof {
                Proof::Forge => {
                    return Ok(Found::Unverified(format!(
                        "{ended}: private kit {} v{} declares forge proof, which requires a code task with Forge checks",
                        self.version.kind, self.version.version
                    )));
                }
                Proof::Artifacts => {
                    if let Some(reason) = missing_artifacts() {
                        return Ok(Found::Rejected(reason));
                    }
                    ran_proof = true;
                    passed_notes.push("artifacts".to_owned());
                }
                Proof::Rerun(script) => {
                    let Some((skill_name, rel_path)) = script.as_str().split_once('/') else {
                        return Ok(Found::Unverified(format!(
                            "{ended}: private kit check {} is invalid",
                            script.as_str()
                        )));
                    };
                    if let Some(reason) = missing_artifacts() {
                        return Ok(Found::Rejected(reason));
                    }
                    if uploaded.is_none() {
                        let mut loaded = BTreeMap::new();
                        for (name, artifact) in &self.uploads {
                            if artifact.large {
                                return Ok(Found::Unverified(format!(
                                    "{ended}: private kit check did not run: {name} is a large file, which it does not read"
                                )));
                            }
                            match artifacts::read_settled(store, home, forge, run, name, artifact)
                                .await?
                            {
                                Ok(bytes) => loaded.insert(name.clone(), bytes),
                                Err(unread) => {
                                    return Ok(Found::Unverified(format!(
                                        "{ended}: private kit check did not run: {name} was not read: {unread}"
                                    )));
                                }
                            };
                        }
                        for name in loaded.keys() {
                            if !artifacts::valid(name) || name.contains('\\') {
                                return Ok(Found::Rejected(format!(
                                    "{ended}: {name:?} is not a path inside the result folder"
                                )));
                            }
                            if loaded
                                .range(format!("{name}/")..)
                                .next()
                                .is_some_and(|(other, _)| other.starts_with(&format!("{name}/")))
                            {
                                return Ok(Found::Rejected(format!(
                                    "{ended}: {name:?} is both a file and a folder"
                                )));
                            }
                        }
                        uploaded = Some(loaded);
                    }
                    let files = self
                        .version
                        .skills
                        .iter()
                        .find(|s| s.name == skill_name)
                        .map(|s| s.files.clone())
                        .unwrap_or_default();
                    let verdict = kit::rerun::run_script(
                        files,
                        rel_path,
                        uploaded.as_ref().expect("loaded above").clone(),
                        private_kits::DEFAULT_VERIFY_LIMIT,
                    )
                    .await;
                    match verdict {
                        Verdict::Passed => {
                            ran_proof = true;
                            passed_notes.push(script.as_str().to_owned());
                        }
                        Verdict::Failed(reasons) => {
                            return Ok(Found::Rejected(format!(
                                "{ended}: {} failed: {}",
                                script.as_str(),
                                reasons.join("; ")
                            )));
                        }
                        Verdict::Refused(problems) => {
                            return Ok(Found::Rejected(format!(
                                "{ended}: {} refused the uploads: {}",
                                script.as_str(),
                                problems.join("; ")
                            )));
                        }
                        Verdict::Broken(why) => {
                            return Ok(Found::Unverified(format!(
                                "{ended}: {} did not run: {why}",
                                script.as_str()
                            )));
                        }
                    }
                }
            }
        }
        if ran_proof {
            Ok(Found::ProvenOn(format!(
                "{ended}: private kit {} v{} passed: {}",
                self.version.kind,
                self.version.version,
                passed_notes.join(", ")
            )))
        } else {
            Ok(Found::Proven)
        }
    }
}

fn counted(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

pub async fn one(
    store: &Store,
    home: &Path,
    run: RunId,
    forge: Option<&Git>,
) -> Result<(), StoreError> {
    one_opt(store, home, run, forge, None).await
}

pub async fn one_at(
    store: &Store,
    home: &Path,
    run: RunId,
    forge: Option<&Git>,
    at: SystemTime,
) -> Result<(), StoreError> {
    one_opt(store, home, run, forge, Some(at)).await
}

async fn one_opt(
    store: &Store,
    home: &Path,
    run: RunId,
    forge: Option<&Git>,
    at: Option<SystemTime>,
) -> Result<(), StoreError> {
    let outputs = steps::read_outputs(store, home, run, forge).await?;
    let rerunning = store
        .shared(async |tx| {
            goals::lock(tx).await?;
            let Some(r) = tx.query_opt(RUN, &[&run.0, &code::FULL_HEAD, &at]).await? else {
                return Ok(None);
            };
            let spec: &str = r.get("done_when");
            let evidence = record::read_opt(tx, run, spec, at).await?;
            if matches!(evidence, Evidence::Pending) {
                return Ok(None);
            }
            if let Some(Recorded::Valid(values)) = &outputs {
                steps::keep_outputs(tx, run, values).await?;
            }
            let end = End {
                cause: r.get("cause"),
                exit_code: r.get("exit_code"),
                result: r.get("result"),
                head: r.get("head"),
            };
            let found = if r.get::<_, &str>("kind") == "code" {
                let pushed = r.get("pushed");
                let done = reported(end.cause, end.result.and_then(RunResult::parse)).is_ok();
                let found = code::check(end, r.get("tool"), pushed);
                if let Some(timeout) =
                    code::verification_timeout(tx, run, r.get("waited"), at).await?
                {
                    timeout
                } else if let Some(Recorded::Invalid(why)) = &outputs
                    && done
                    && matches!(found, Found::Unverified(_))
                {
                    // Its branch is good, but `accept` would be refused, so it goes back with the difference.
                    Found::Rejected(format!("{}: {OUTPUTS_FILE}: {why}", end.cause))
                } else if pushed
                    && let Some(forge) = forge
                    && forge
                        .area_named(r.get("repo"), &goals::area_repos(tx).await?)
                        .is_some()
                {
                    // The Forge records the checks, pull request and decision in one transaction.
                    return Ok(None);
                } else {
                    with_branch_check(found, spec, &evidence)
                }
            } else if let Some(failure) = worker_failure(end.cause) {
                failure
            } else {
                let Json(uploaded) = r.get("uploaded");
                check(
                    end.cause,
                    end.exit_code,
                    end.result.and_then(RunResult::parse),
                    spec,
                    &uploaded,
                    &evidence,
                    outputs.as_ref(),
                )
            };
            // The worker can change a file between upload and observation. A check of a
            // private file is valid, but must never certify different bytes under its name.
            let found = if found == Found::Proven
                && let Some(why) = upload_mismatch(tx, run, spec, &evidence).await?
            {
                Found::Rejected(why)
            } else {
                found
            };
            // Every proof the task names must be in the result, whatever kind: a passing file check alone
            // does not close a task that also asked for a source or a picture.
            let found = if matches!(found, Found::Proven)
                && let Some(why) = goals::proof_missing(tx, run).await?.first()
            {
                Found::Unverified(format!("{}: {why}", end.cause))
            } else {
                found
            };
            if found == Found::Proven
                && r.get::<_, &str>("kind") != "code"
                && r.get::<_, &str>("kit_origin") == "private"
            {
                let ended = match &evidence {
                    Evidence::Ready(check::Reading::OfflineCommand { reason, .. }) => {
                        format!("{}. {reason}", end.cause)
                    }
                    _ => end.cause.to_owned(),
                };
                let agent: String = r.get("agent");
                let agent_id = AgentId::new(agent);
                let version = match private_kits::load_run_kit_for_agent(tx, &agent_id, run).await?
                {
                    Some(Ok(version)) => version,
                    Some(Err(why)) => {
                        let found = Found::Unverified(format!("{ended}: {why}"));
                        goals::run_check(tx, run, found.as_check()).await?;
                        return Ok(None);
                    }
                    None => {
                        let found = Found::Unverified(format!(
                            "{ended}: pinned private kit snapshot is unavailable"
                        ));
                        goals::run_check(tx, run, found.as_check()).await?;
                        return Ok(None);
                    }
                };
                match agent_skills::verify_run_revisions_for_agent(tx, &agent_id, run).await? {
                    Ok(recorded) => {
                        if let Some(bad) = recorded.iter().find(|rec| {
                            rec.source != SkillSource::PrivateKit
                                || rec.private_kit_id != Some(version.kit_id)
                                || rec.private_kit_version != Some(version.version)
                        }) {
                            let found = Found::Unverified(format!(
                                "{ended}: recorded skill revision {} disagrees with private kit {} v{}",
                                bad.revision_key, version.kind, version.version
                            ));
                            goals::run_check_opt(tx, run, found.as_check(), at).await?;
                            return Ok(None);
                        }
                    }
                    Err(why) => {
                        let found = Found::Unverified(format!("{ended}: {why}"));
                        goals::run_check_opt(tx, run, found.as_check(), at).await?;
                        return Ok(None);
                    }
                }
                let Json(uploaded) = r.get::<_, Json<HashMap<String, i64>>>("uploaded");
                let mut uploads = Vec::with_capacity(uploaded.len());
                for name in uploaded.into_keys().filter(|n| n != "RESULT.md") {
                    if let Some(artifact) = goals::artifact(tx, run, &name).await? {
                        uploads.push((name, artifact));
                    }
                }
                return Ok(Some(PendingCheck::Private(PrivateChecking {
                    version,
                    ended,
                    uploads,
                })));
            }
            if found == Found::Proven
                && r.get::<_, &str>("kind") != "code"
                && r.get::<_, &str>("kit_origin") == "bundled"
                && r.get::<_, Option<&str>>("tool") == Some(node_tools::ENGINE)
                && let Some(kit) = Rerun::of(&r.get::<_, Vec<String>>("skills"))
            {
                let Json(uploaded) = r.get::<_, Json<HashMap<String, i64>>>("uploaded");
                let mut uploads = Vec::with_capacity(uploaded.len());
                for name in uploaded.into_keys().filter(|n| n != "RESULT.md") {
                    if let Some(artifact) = goals::artifact(tx, run, &name).await? {
                        uploads.push((name, artifact));
                    }
                }
                let ended = match &evidence {
                    Evidence::Ready(check::Reading::OfflineCommand { reason, .. }) => {
                        format!("{}. {reason}", end.cause)
                    }
                    _ => end.cause.to_owned(),
                };
                let settings_rev = match r.try_get::<_, Option<serde_json::Value>>("settings_rev")?
                {
                    None => None,
                    Some(val) => {
                        let Some(rev) = val
                            .as_i64()
                            .and_then(|n| i32::try_from(n).ok())
                            .filter(|&n| n >= 0)
                        else {
                            let found = Found::Unverified(format!(
                                "{ended}: {} did not run: kit settings revision is invalid",
                                kit.checker()
                            ));
                            goals::run_check_opt(tx, run, found.as_check(), at).await?;
                            return Ok(None);
                        };
                        let Some(stored) = crate::settings::settings_revision(tx, Some(rev)).await?
                        else {
                            let found = Found::Unverified(format!(
                                "{ended}: {} did not run: kit settings revision r{rev} is unavailable",
                                kit.checker()
                            ));
                            goals::run_check_opt(tx, run, found.as_check(), at).await?;
                            return Ok(None);
                        };
                        if let Err(error) = kit.check_settings(&stored.settings) {
                            let found = Found::Unverified(format!(
                                "{ended}: {} did not run: kit settings revision r{rev} is invalid: {error}",
                                kit.checker()
                            ));
                            goals::run_check_opt(tx, run, found.as_check(), at).await?;
                            return Ok(None);
                        }
                        Some(rev)
                    }
                };
                let agent: String = r.get("agent");
                let recorded = match agent_skills::verify_run_revisions_for_agent(
                    tx,
                    &AgentId::new(agent),
                    run,
                )
                .await?
                {
                    Ok(rows) => rows,
                    Err(why) => {
                        let found = Found::Unverified(format!(
                            "{ended}: {} did not run: {why}",
                            kit.checker()
                        ));
                        goals::run_check_opt(tx, run, found.as_check(), at).await?;
                        return Ok(None);
                    }
                };
                let checker_skill = kit
                    .checker()
                    .split_once('/')
                    .map(|(s, _)| s)
                    .unwrap_or_else(|| kit.checker());
                let had_recorded = !recorded.is_empty();
                let recorded_checker = recorded
                    .into_iter()
                    .find(|rec| rec.skill_name == checker_skill);
                if had_recorded && recorded_checker.is_none() {
                    let found = Found::Unverified(format!(
                        "{ended}: {} did not run: recorded skill revisions omit checker {checker_skill}",
                        kit.checker()
                    ));
                    goals::run_check_opt(tx, run, found.as_check(), at).await?;
                    return Ok(None);
                }
                return Ok(Some(PendingCheck::Bundled(Rerunning {
                    kit,
                    revision: r.get("revision"),
                    settings_rev,
                    snapshot: r.try_get("kit_checker")?,
                    recorded_checker,
                    ended,
                    uploads,
                })));
            }
            let found = if found == Found::Proven {
                let agent: String = r.get("agent");
                match agent_skills::verify_run_revisions_for_agent(
                    tx,
                    &AgentId::new(agent),
                    run,
                )
                .await?
                {
                    Ok(recorded) => {
                        let agent_revs: Vec<String> = recorded
                            .iter()
                            .filter(|rec| rec.source == SkillSource::Agent)
                            .map(|rec| {
                                format!(
                                    "{}@v{}",
                                    rec.skill_name,
                                    rec.skill_version.unwrap_or_default()
                                )
                            })
                            .collect();
                        if !agent_revs.is_empty() {
                            Found::ProvenOn(format!(
                                "{}: verified agent skill revisions: {}",
                                end.cause,
                                agent_revs.join(", ")
                            ))
                        } else {
                            found
                        }
                    }
                    Err(why) => Found::Unverified(format!("{}: {why}", end.cause)),
                }
            } else {
                found
            };
            let found = match (found, evidence) {
                (Found::Proven, Evidence::Ready(check::Reading::OfflineCommand { reason, .. })) => {
                    Found::ProvenOn(format!("command passed. {reason}"))
                }
                (found, _) => found,
            };
            goals::run_check_opt(tx, run, found.as_check(), at).await?;
            Ok(None)
        })
        .await?;
    if let Some(pending) = rerunning {
        let found = match pending {
            PendingCheck::Bundled(rerunning) => rerunning.check(store, home, run, forge).await?,
            PendingCheck::Private(private) => private.check(store, home, run, forge).await?,
        };
        // `run_check_opt` stores the verdict only while the run is still `checking`.
        store
            .shared(async |tx| goals::run_check_opt(tx, run, found.as_check(), at).await)
            .await?;
    }
    Ok(())
}

pub async fn drive(store: &Store, home: &Path, forge: Option<&Git>) {
    drive_opt(store, home, forge, None).await;
}

pub async fn drive_at(store: &Store, home: &Path, forge: Option<&Git>, at: SystemTime) {
    drive_opt(store, home, forge, Some(at)).await;
}

async fn drive_opt(store: &Store, home: &Path, forge: Option<&Git>, at: Option<SystemTime>) {
    for run in shared_or(store, async |tx| {
        Ok(tx
            .query(CHECKING, &[])
            .await?
            .iter()
            .map(|r| RunId(r.get(0)))
            .collect::<Vec<_>>())
    })
    .await
    {
        or_report(one_opt(store, home, run, forge, at).await);
    }
}
