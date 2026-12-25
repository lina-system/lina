//! Per-user private work kits sharing the `toolbox/kits` manifest contract, with immutable version snapshots,
//! verification- and approval-gated candidate revisions from the `#1145` completion/learning loop, and per-run
//! version pinning (lina#1183).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::crypto::domain::Domain;
use crate::goals::kit::{self, Kit, Verdict};
use crate::goals::run_skills::{Folder, GatherError, Skill, SkillFile, Skills, join as join_needs};
use crate::goals::{self, RunId, TaskId, TaskNeeds};
use crate::kits::{self, Listed, Manifest, Name, Origin, Proof, SpendLimit};
use crate::memory::learn::findings;
use crate::permissions::redact;
use crate::store::{AgentId, StoreError, Transaction};

/// Default timeout for running a candidate's `checks.proof` rerun script during deterministic verification.
pub const DEFAULT_VERIFY_LIMIT: Duration = Duration::from_secs(10);

const CREATE_KIT: &str = "SELECT kit_id, version FROM goals.create_private_kit($1, $2, $3, $4, $5)";
const DRAFT_CANDIDATE: &str =
    "SELECT goals.draft_private_kit_candidate($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)";
const RECORD_VERIFICATION: &str = "SELECT goals.record_private_kit_verification($1, $2, $3)";
const APPROVE_CANDIDATE: &str =
    "SELECT outcome, kit_id, version FROM goals.approve_private_kit_candidate($1, $2, $3)";
const REJECT_CANDIDATE: &str = "SELECT goals.reject_private_kit_candidate($1)";
const ROLLBACK_KIT: &str = "SELECT outcome, previous_version, active_version, content_hash FROM goals.rollback_private_kit($1, $2)";
const PIN_RUN: &str =
    "SELECT outcome, kit_id, version, content_hash FROM goals.pin_run_private_kit($1, $2, $3)";

const SELECT_KIT: &str = "SELECT kit_id, agent_id, holder, kind, active_version
    FROM goals.private_kits WHERE kit_id = $1";
const LIST_KITS: &str = "SELECT kit_id, agent_id, holder, kind, active_version
    FROM goals.private_kits ORDER BY kind";
const SELECT_VERSION: &str =
    "SELECT v.kit_id, k.kind, v.version, v.agent_id, v.holder, v.content_hash,
        v.manifest_yaml, v.skills, v.secret_names, v.created_by, v.source_candidate_id
    FROM goals.private_kit_versions v
    JOIN goals.private_kits k ON k.kit_id = v.kit_id
    WHERE v.kit_id = $1 AND v.version = $2";
const SELECT_CANDIDATE: &str =
    "SELECT c.candidate_id, c.kit_id, k.kind, c.base_version, c.content_hash,
        c.manifest_yaml, c.skills, c.secret_names, c.source_run_id, c.source_finding_id,
        c.learning_summary, c.diff_summary, c.escalations, c.requires_escalation_confirm,
        c.verification_status, c.verification_evidence, c.status, c.approved_version,
        c.escalation_confirmed, c.approved_by
    FROM goals.private_kit_candidates c
    JOIN goals.private_kits k ON k.kit_id = c.kit_id
    WHERE c.candidate_id = $1";
const SELECT_RUN_PIN: &str =
    "SELECT r.kit_origin, r.private_kit_id, r.private_kit_version, r.private_kit_hash
    FROM goals.runs r
    WHERE r.run_id = $1";
const SELECT_RUN_TASK_NEEDS: &str = "SELECT t.task_id, t.skills, t.needs, r.tool, r.state,
        r.started_runtime IS NOT NULL, r.private_kit_id IS NOT NULL,
        public.lina_current_person() = 'owner'
    FROM goals.runs r
    JOIN goals.tasks t USING (task_id)
    JOIN goals.goals g USING (goal_id)
    WHERE r.run_id = $1 AND g.agent = public.lina_current_agent()";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("private kit kind `{0}` collides with a built-in kit")]
    BuiltinCollision(String),
    #[error("invalid private kit manifest: {0}")]
    Manifest(#[from] kits::Error),
    #[error(
        "private kit manifest must declare origin private with approval owner and sandbox true"
    )]
    InvalidOrigin,
    #[error("invalid private kit skill `{0}`")]
    InvalidSkill(String),
    #[error("private kit references missing skill `{0}`")]
    MissingSkill(String),
    #[error("private kit rerun check `{0}` is missing from its skills")]
    MissingCheck(String),
    #[error("private kit must not store secret values or credential files: {0}")]
    SecretValue(String),
    #[error("private kit not found")]
    MissingKit,
    #[error("private kit version {0} not found")]
    MissingVersion(i32),
    #[error("private kit candidate not found")]
    MissingCandidate,
    #[error("learning finding not found")]
    MissingFinding,
    #[error("candidate is not in draft state")]
    NotDraft,
    #[error("candidate base version does not match active version {0}")]
    StaleBase(i32),
    #[error("candidate cannot be approved without explicit user approval")]
    ApprovalRequired,
    #[error("candidate verification has not passed")]
    NotVerified,
    #[error("candidate expands permissions or spend and requires explicit escalation confirmation")]
    EscalationConfirmationRequired,
    #[error("run cannot be pinned: {0}")]
    PinRefused(String),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

impl From<tokio_postgres::Error> for Error {
    fn from(err: tokio_postgres::Error) -> Self {
        Self::Store(StoreError::from(err))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateKit {
    pub kit_id: Uuid,
    pub agent_id: String,
    pub holder: String,
    pub kind: String,
    pub active_version: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateKitVersion {
    pub kit_id: Uuid,
    pub kind: String,
    pub version: i32,
    pub agent_id: String,
    pub holder: String,
    pub content_hash: String,
    pub manifest_yaml: String,
    pub skills: Vec<Skill>,
    pub secret_names: Vec<String>,
    pub created_by: String,
    pub source_candidate_id: Option<Uuid>,
}

impl PrivateKitVersion {
    pub fn parse_manifest(&self) -> Result<Manifest, Error> {
        let manifest = kits::parse(&self.kind, &self.manifest_yaml)?;
        if manifest.origin != Origin::Private {
            return Err(Error::InvalidOrigin);
        }
        Ok(manifest)
    }

    pub fn to_folder(&self) -> Folder {
        Folder::from_snapshot(Skills {
            version: self.content_hash.clone(),
            skills: self.skills.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateKitCandidate {
    pub candidate_id: Uuid,
    pub kit_id: Uuid,
    pub kind: String,
    pub base_version: i32,
    pub content_hash: String,
    pub manifest_yaml: String,
    pub skills: Vec<Skill>,
    pub secret_names: Vec<String>,
    pub source_run_id: Option<RunId>,
    pub source_finding_id: Option<Uuid>,
    pub learning_summary: String,
    pub diff_summary: DiffSummary,
    pub escalations: Vec<Escalation>,
    pub requires_escalation_confirm: bool,
    pub verification_status: String,
    pub verification_evidence: Option<VerificationEvidence>,
    pub status: String,
    pub approved_version: Option<i32>,
    pub escalation_confirmed: bool,
    pub approved_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Escalation {
    pub field: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSummary {
    pub manifest_fields_changed: Vec<String>,
    pub added_skills: Vec<String>,
    pub removed_skills: Vec<String>,
    pub modified_skills: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofCheckResult {
    pub check: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationEvidence {
    pub content_hash: String,
    pub manifest_valid: bool,
    pub static_checks_passed: bool,
    pub static_errors: Vec<String>,
    pub proof_results: Vec<ProofCheckResult>,
    pub passed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Approval {
    pub explicit_user_approval: bool,
    pub confirm_escalations: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateDraft<'a> {
    pub kit_id: Uuid,
    pub base_version: i32,
    pub manifest_yaml: &'a str,
    pub skills: &'a [Skill],
    pub source_run_id: Option<RunId>,
    pub source_finding_id: Option<Uuid>,
    pub learning_summary: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackResult {
    pub previous_version: i32,
    pub active_version: i32,
    pub content_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunKitPin {
    Bundled,
    Plugin,
    Private {
        kit_id: Uuid,
        version: i32,
        content_hash: String,
    },
}

/// Validates a private kit's manifest, skills, secrets boundary, and returns `(manifest, secret_names, content_hash)`.
pub fn validate_kit(
    kind: &str,
    manifest_yaml: &str,
    skills: &[Skill],
) -> Result<(Manifest, Vec<String>, String), Error> {
    if kind.eq_ignore_ascii_case("other")
        || kits::bundled()
            .iter()
            .any(|k| k.kind.as_str().eq_ignore_ascii_case(kind))
    {
        return Err(Error::BuiltinCollision(kind.to_owned()));
    }
    let manifest = kits::parse(kind, manifest_yaml)?;
    if manifest.origin != Origin::Private {
        return Err(Error::InvalidOrigin);
    }
    let by_name = validate_skills(skills)?;
    validate_skill_refs(&manifest, &by_name)?;
    validate_no_secret_values(manifest_yaml, &manifest, skills)?;
    let secret_names = manifest
        .secrets
        .iter()
        .map(|s| s.as_str().to_owned())
        .collect();
    let hash = content_hash(manifest_yaml, skills);
    Ok((manifest, secret_names, hash))
}

/// Computes deterministic permission/spend escalations between `base` and `candidate`.
/// Covers `tools`, `outbound`, `secrets`, `paid_tools`, and `spend_limit`.
pub fn permission_escalations(base: &Manifest, candidate: &Manifest) -> Vec<Escalation> {
    let mut escalations = Vec::new();
    let base_tools: BTreeSet<&str> = base.tools.iter().map(Name::as_str).collect();
    for tool in &candidate.tools {
        if !base_tools.contains(tool.as_str()) {
            escalations.push(Escalation {
                field: "tools".to_owned(),
                detail: format!("added tool `{}`", tool.as_str()),
            });
        }
    }
    let base_hosts: BTreeSet<&str> = base.outbound.iter().map(|h| h.as_str()).collect();
    for host in &candidate.outbound {
        if !base_hosts.contains(host.as_str()) {
            escalations.push(Escalation {
                field: "outbound".to_owned(),
                detail: format!("added outbound host `{}`", host.as_str()),
            });
        }
    }
    let base_secrets: BTreeSet<&str> = base.secrets.iter().map(Name::as_str).collect();
    for secret in &candidate.secrets {
        if !base_secrets.contains(secret.as_str()) {
            escalations.push(Escalation {
                field: "secrets".to_owned(),
                detail: format!("added secret name `{}`", secret.as_str()),
            });
        }
    }
    for change in candidate.paid_tools.escalations_over(&base.paid_tools) {
        escalations.push(Escalation {
            field: "paid_tools".to_owned(),
            detail: format!("expanded paid tool `{change}`"),
        });
    }
    if base.spend_limit == SpendLimit::None && candidate.spend_limit == SpendLimit::Budget {
        escalations.push(Escalation {
            field: "spend_limit".to_owned(),
            detail: "changed spend_limit from `none` to `budget`".to_owned(),
        });
    }
    escalations
}

/// Computes a concise structural diff between two validated kit snapshots.
pub fn diff_versions(
    base: &Manifest,
    base_skills: &[Skill],
    next: &Manifest,
    next_skills: &[Skill],
) -> DiffSummary {
    let mut manifest_fields_changed = Vec::new();
    if base.skills != next.skills {
        manifest_fields_changed.push("skills".to_owned());
    }
    if base.tools != next.tools {
        manifest_fields_changed.push("tools".to_owned());
    }
    if base.machine != next.machine {
        manifest_fields_changed.push("machine".to_owned());
    }
    if base.outbound != next.outbound {
        manifest_fields_changed.push("outbound".to_owned());
    }
    if base.writes != next.writes {
        manifest_fields_changed.push("writes".to_owned());
    }
    if base.secrets != next.secrets {
        manifest_fields_changed.push("secrets".to_owned());
    }
    if base.spend_limit != next.spend_limit {
        manifest_fields_changed.push("spend_limit".to_owned());
    }
    if base.paid_tools != next.paid_tools {
        manifest_fields_changed.push("paid_tools".to_owned());
    }
    if base.ask_first != next.ask_first {
        manifest_fields_changed.push("ask_first".to_owned());
    }
    if base.checks != next.checks {
        manifest_fields_changed.push("checks".to_owned());
    }
    if base.result != next.result {
        manifest_fields_changed.push("result".to_owned());
    }

    let base_map = skill_digests(base_skills);
    let next_map = skill_digests(next_skills);
    let added_skills = next_map
        .keys()
        .filter(|name| !base_map.contains_key(*name))
        .cloned()
        .collect();
    let removed_skills = base_map
        .keys()
        .filter(|name| !next_map.contains_key(*name))
        .cloned()
        .collect();
    let modified_skills = next_map
        .iter()
        .filter(|(name, digest)| base_map.get(*name).is_some_and(|prev| prev != *digest))
        .map(|(name, _)| name.clone())
        .collect();

    DiffSummary {
        manifest_fields_changed,
        added_skills,
        removed_skills,
        modified_skills,
    }
}

/// Runs deterministic validation, static checks, and `checks.proof` checks against a candidate snapshot.
pub async fn verify_snapshot(
    kind: &str,
    manifest_yaml: &str,
    skills: &[Skill],
    fixture_uploads: &BTreeMap<String, Vec<u8>>,
    limit: Duration,
) -> VerificationEvidence {
    let content_hash = content_hash(manifest_yaml, skills);
    let (manifest, _, _) = match validate_kit(kind, manifest_yaml, skills) {
        Ok(validated) => validated,
        Err(err) => {
            return VerificationEvidence {
                content_hash,
                manifest_valid: false,
                static_checks_passed: false,
                static_errors: vec![err.to_string()],
                proof_results: Vec::new(),
                passed: false,
            };
        }
    };

    let mut static_errors = Vec::new();
    let by_name: BTreeMap<&str, &Skill> = skills.iter().map(|s| (s.name.as_str(), s)).collect();
    for skill in skills {
        let has_md = skill.files.iter().any(|f| f.path == "SKILL.md");
        if !has_md {
            static_errors.push(format!("skill `{}` is missing SKILL.md", skill.name));
        }
    }
    // Exercise the same worker assembly and needs-joining path as pin_run so broken frontmatter,
    // missing related_skills, or conflicting machine needs fail before candidate promotion.
    let folder = Folder::from_snapshot(Skills {
        version: content_hash.clone(),
        skills: skills.to_vec(),
    });
    match kit::assemble(&manifest.skills, &folder, &[]) {
        Ok((assembled, _)) => match join_needs(&goals::Needs::NONE, None, &assembled) {
            Ok(joined) => {
                if let Err(conflict) = joined.joined.with(&manifest.machine) {
                    static_errors.push(conflict.describe(&format!("the {kind} private kit")));
                }
            }
            Err(err) => static_errors.push(err),
        },
        Err(err) => static_errors.push(err.to_string()),
    }
    let static_checks_passed = static_errors.is_empty();

    let mut proof_results = Vec::new();
    for proof in &manifest.checks.proof {
        match proof {
            Proof::Artifacts => {
                let bad: Vec<&str> = manifest
                    .result
                    .artifacts
                    .iter()
                    .map(Name::as_str)
                    .filter(|name| !crate::artifacts::valid(name) || name.contains('\\'))
                    .collect();
                if manifest.result.artifacts.is_empty() || !bad.is_empty() {
                    proof_results.push(ProofCheckResult {
                        check: "artifacts".to_owned(),
                        passed: false,
                        detail: if manifest.result.artifacts.is_empty() {
                            "result.artifacts names no artifact".to_owned()
                        } else {
                            format!("invalid artifact names: {}", bad.join(", "))
                        },
                    });
                } else {
                    proof_results.push(ProofCheckResult {
                        check: "artifacts".to_owned(),
                        passed: true,
                        detail: format!(
                            "validated {} declared artifact name(s)",
                            manifest.result.artifacts.len()
                        ),
                    });
                }
            }
            Proof::Forge => {
                proof_results.push(ProofCheckResult {
                    check: "forge".to_owned(),
                    passed: true,
                    detail: "forge branch check is declared and enforced at run time".to_owned(),
                });
            }
            Proof::Rerun(script) => {
                let Some((skill_name, rel_path)) = script.as_str().split_once('/') else {
                    proof_results.push(ProofCheckResult {
                        check: script.as_str().to_owned(),
                        passed: false,
                        detail: "rerun script path is invalid".to_owned(),
                    });
                    continue;
                };
                let files = by_name
                    .get(skill_name)
                    .map(|s| s.files.clone())
                    .unwrap_or_default();
                let verdict =
                    kit::rerun::run_script(files, rel_path, fixture_uploads.clone(), limit).await;
                match verdict {
                    Verdict::Passed => proof_results.push(ProofCheckResult {
                        check: script.as_str().to_owned(),
                        passed: true,
                        detail: "passed".to_owned(),
                    }),
                    Verdict::Failed(reasons) => proof_results.push(ProofCheckResult {
                        check: script.as_str().to_owned(),
                        passed: false,
                        detail: format!("failed: {}", reasons.join("; ")),
                    }),
                    Verdict::Refused(problems) => proof_results.push(ProofCheckResult {
                        check: script.as_str().to_owned(),
                        passed: false,
                        detail: format!("refused: {}", problems.join("; ")),
                    }),
                    Verdict::Broken(why) => proof_results.push(ProofCheckResult {
                        check: script.as_str().to_owned(),
                        passed: false,
                        detail: format!("broken: {why}"),
                    }),
                }
            }
        }
    }

    let passed = static_checks_passed && proof_results.iter().all(|r| r.passed);
    VerificationEvidence {
        content_hash,
        manifest_valid: true,
        static_checks_passed,
        static_errors,
        proof_results,
        passed,
    }
}

/// Assembles a worker kit from a pinned immutable private kit snapshot using the exact same assembly path as built-in kits.
pub fn assemble_worker(
    version: &PrivateKitVersion,
    requested: &[String],
) -> Result<Kit, GatherError> {
    let manifest = version
        .parse_manifest()
        .map_err(|err| GatherError::Frontmatter(err.to_string()))?;
    kit::check_available(&manifest)?;
    let folder = version.to_folder();
    let (skills, prompt) = kit::assemble(&manifest.skills, &folder, requested)?;
    Ok(Kit {
        skills,
        agents: Vec::new(),
        prompt,
    })
}

/// Canonical SHA-256 content hash over the manifest YAML and sorted skill files (including executable bits).
pub fn content_hash(manifest_yaml: &str, skills: &[Skill]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(Domain::PrivateKit.as_bytes());
    hasher.update(b"\0");
    hasher.update((manifest_yaml.len() as u64).to_le_bytes());
    hasher.update(manifest_yaml.as_bytes());

    let mut ordered_skills: Vec<&Skill> = skills.iter().collect();
    ordered_skills.sort_by(|a, b| a.name.cmp(&b.name));
    hasher.update((ordered_skills.len() as u64).to_le_bytes());
    for skill in ordered_skills {
        hasher.update((skill.name.len() as u64).to_le_bytes());
        hasher.update(skill.name.as_bytes());
        let mut files: Vec<&SkillFile> = skill.files.iter().collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        hasher.update((files.len() as u64).to_le_bytes());
        for file in files {
            hasher.update((file.path.len() as u64).to_le_bytes());
            hasher.update(file.path.as_bytes());
            hasher.update([u8::from(file.executable)]);
            hasher.update((file.content.len() as u64).to_le_bytes());
            hasher.update(&file.content);
        }
    }
    base16ct::lower::encode_string(&hasher.finalize())
}

pub async fn create_kit(
    tx: &Transaction<'_>,
    kind: &str,
    manifest_yaml: &str,
    skills: &[Skill],
) -> Result<PrivateKitVersion, Error> {
    let (_, secret_names, hash) = validate_kit(kind, manifest_yaml, skills)?;
    let row = tx
        .query_one(
            CREATE_KIT,
            &[&kind, &hash, &manifest_yaml, &Json(skills), &secret_names],
        )
        .await?;
    let kit_id: Uuid = row.get(0);
    let version: i32 = row.get(1);
    get_version(tx, kit_id, version)
        .await?
        .ok_or(Error::MissingVersion(version))
}

pub async fn get_kit(tx: &Transaction<'_>, kit_id: Uuid) -> Result<Option<PrivateKit>, Error> {
    Ok(tx
        .query_opt(SELECT_KIT, &[&kit_id])
        .await?
        .map(|row| PrivateKit {
            kit_id: row.get(0),
            agent_id: row.get(1),
            holder: row.get(2),
            kind: row.get(3),
            active_version: row.get(4),
        }))
}

pub async fn list_kits(tx: &Transaction<'_>) -> Result<Vec<PrivateKit>, Error> {
    Ok(tx
        .query(LIST_KITS, &[])
        .await?
        .into_iter()
        .map(|row| PrivateKit {
            kit_id: row.get(0),
            agent_id: row.get(1),
            holder: row.get(2),
            kind: row.get(3),
            active_version: row.get(4),
        })
        .collect())
}

pub async fn get_version(
    tx: &Transaction<'_>,
    kit_id: Uuid,
    version: i32,
) -> Result<Option<PrivateKitVersion>, Error> {
    let Some(row) = tx.query_opt(SELECT_VERSION, &[&kit_id, &version]).await? else {
        return Ok(None);
    };
    let Json(skills): Json<Vec<Skill>> = row.get(7);
    Ok(Some(PrivateKitVersion {
        kit_id: row.get(0),
        kind: row.get(1),
        version: row.get(2),
        agent_id: row.get(3),
        holder: row.get(4),
        content_hash: row.get(5),
        manifest_yaml: row.get(6),
        skills,
        secret_names: row.get(8),
        created_by: row.get(9),
        source_candidate_id: row.get(10),
    }))
}

pub async fn get_active(
    tx: &Transaction<'_>,
    kit_id: Uuid,
) -> Result<Option<PrivateKitVersion>, Error> {
    let Some(kit) = get_kit(tx, kit_id).await? else {
        return Ok(None);
    };
    get_version(tx, kit_id, kit.active_version).await
}

pub async fn get_candidate(
    tx: &Transaction<'_>,
    candidate_id: Uuid,
) -> Result<Option<PrivateKitCandidate>, Error> {
    let Some(row) = tx.query_opt(SELECT_CANDIDATE, &[&candidate_id]).await? else {
        return Ok(None);
    };
    let Json(skills): Json<Vec<Skill>> = row.get(6);
    let Json(diff_summary): Json<DiffSummary> = row.get(11);
    let Json(escalations): Json<Vec<Escalation>> = row.get(12);
    let verification_evidence = row
        .get::<_, Option<Json<VerificationEvidence>>>(15)
        .map(|Json(v)| v);
    Ok(Some(PrivateKitCandidate {
        candidate_id: row.get(0),
        kit_id: row.get(1),
        kind: row.get(2),
        base_version: row.get(3),
        content_hash: row.get(4),
        manifest_yaml: row.get(5),
        skills,
        secret_names: row.get(7),
        source_run_id: row.get::<_, Option<Uuid>>(8).map(RunId),
        source_finding_id: row.get(9),
        learning_summary: row.get(10),
        diff_summary,
        escalations,
        requires_escalation_confirm: row.get(13),
        verification_status: row.get(14),
        verification_evidence,
        status: row.get(16),
        approved_version: row.get(17),
        escalation_confirmed: row.get(18),
        approved_by: row.get(19),
    }))
}

pub async fn draft_candidate(
    tx: &Transaction<'_>,
    draft: CandidateDraft<'_>,
) -> Result<PrivateKitCandidate, Error> {
    let base = get_version(tx, draft.kit_id, draft.base_version)
        .await?
        .ok_or(Error::MissingVersion(draft.base_version))?;
    let base_manifest = base.parse_manifest()?;
    let (next_manifest, secret_names, hash) =
        validate_kit(&base.kind, draft.manifest_yaml, draft.skills)?;
    let diff = diff_versions(&base_manifest, &base.skills, &next_manifest, draft.skills);
    let escalations = permission_escalations(&base_manifest, &next_manifest);
    let candidate_id: Option<Uuid> = tx
        .query_one(
            DRAFT_CANDIDATE,
            &[
                &draft.kit_id,
                &draft.base_version,
                &hash,
                &draft.manifest_yaml,
                &Json(draft.skills),
                &secret_names,
                &draft.source_run_id.map(|r| r.0),
                &draft.source_finding_id,
                &draft.learning_summary,
                &Json(&diff),
                &Json(&escalations),
            ],
        )
        .await?
        .get(0);
    let candidate_id = candidate_id.ok_or(Error::MissingKit)?;
    get_candidate(tx, candidate_id)
        .await?
        .ok_or(Error::MissingCandidate)
}

/// Drafts a candidate revision anchored to a `#1145` / `#155` learning finding stored in Memory.
pub struct FindingDraft<'a> {
    pub kit_id: Uuid,
    pub base_version: i32,
    pub source_run_id: Option<RunId>,
    pub finding_id: Uuid,
    pub finding_version: i32,
    pub manifest_yaml: &'a str,
    pub skills: &'a [Skill],
}

pub async fn draft_candidate_from_finding(
    tx: &Transaction<'_>,
    draft: FindingDraft<'_>,
) -> Result<PrivateKitCandidate, Error> {
    let finding = findings::read_version(tx, draft.finding_id, draft.finding_version)
        .await?
        .ok_or(Error::MissingFinding)?;
    draft_candidate(
        tx,
        CandidateDraft {
            kit_id: draft.kit_id,
            base_version: draft.base_version,
            manifest_yaml: draft.manifest_yaml,
            skills: draft.skills,
            source_run_id: draft.source_run_id,
            source_finding_id: Some(draft.finding_id),
            learning_summary: &format!("{}: {}", finding.title, finding.summary),
        },
    )
    .await
}

pub async fn record_verification(
    tx: &Transaction<'_>,
    candidate_id: Uuid,
    evidence: &VerificationEvidence,
) -> Result<bool, Error> {
    let status = if evidence.passed { "passed" } else { "failed" };
    Ok(tx
        .query_one(
            RECORD_VERIFICATION,
            &[&candidate_id, &status, &Json(evidence)],
        )
        .await?
        .get(0))
}

pub async fn approve_candidate(
    tx: &Transaction<'_>,
    candidate_id: Uuid,
    approval: Approval,
) -> Result<PrivateKitVersion, Error> {
    let row = tx
        .query_one(
            APPROVE_CANDIDATE,
            &[
                &candidate_id,
                &approval.explicit_user_approval,
                &approval.confirm_escalations,
            ],
        )
        .await?;
    let outcome: &str = row.get(0);
    let kit_id: Option<Uuid> = row.get(1);
    let version: Option<i32> = row.get(2);
    match (outcome, kit_id, version) {
        ("approved", Some(kit_id), Some(version)) => get_version(tx, kit_id, version)
            .await?
            .ok_or(Error::MissingVersion(version)),
        ("missing", _, _) => Err(Error::MissingCandidate),
        ("not_draft", _, _) => Err(Error::NotDraft),
        ("stale_base", _, Some(active)) => Err(Error::StaleBase(active)),
        ("approval_required", _, _) => Err(Error::ApprovalRequired),
        ("not_verified", _, _) => Err(Error::NotVerified),
        ("escalation_confirmation_required", _, _) => Err(Error::EscalationConfirmationRequired),
        _ => Err(Error::MissingCandidate),
    }
}

pub async fn reject_candidate(tx: &Transaction<'_>, candidate_id: Uuid) -> Result<bool, Error> {
    Ok(tx
        .query_one(REJECT_CANDIDATE, &[&candidate_id])
        .await?
        .get(0))
}

pub async fn rollback(
    tx: &Transaction<'_>,
    kit_id: Uuid,
    target_version: i32,
) -> Result<RollbackResult, Error> {
    let row = tx
        .query_one(ROLLBACK_KIT, &[&kit_id, &target_version])
        .await?;
    let outcome: &str = row.get(0);
    match outcome {
        "rolled_back" => Ok(RollbackResult {
            previous_version: row.get(1),
            active_version: row.get(2),
            content_hash: row.get(3),
        }),
        "missing_kit" => Err(Error::MissingKit),
        _ => Err(Error::MissingVersion(target_version)),
    }
}

/// Pins a queued run to the active version (when `version` is `None`) or to an explicit prior immutable version,
/// joining the pinned manifest's machine requirements and skill needs into the task before scheduling.
pub async fn pin_run(
    tx: &Transaction<'_>,
    run: RunId,
    kit_id: Uuid,
    version: Option<i32>,
) -> Result<RunKitPin, Error> {
    let kit = get_kit(tx, kit_id).await?.ok_or(Error::MissingKit)?;
    let target_version = version.unwrap_or(kit.active_version);
    let snapshot = get_version(tx, kit_id, target_version)
        .await?
        .ok_or(Error::MissingVersion(target_version))?;
    let Some(task_row) = tx.query_opt(SELECT_RUN_TASK_NEEDS, &[&run.0]).await? else {
        return Err(Error::PinRefused("missing_run".to_owned()));
    };
    let is_owner: bool = task_row.get(7);
    if !is_owner {
        return Err(Error::PinRefused("unauthorized".to_owned()));
    }
    let state: &str = task_row.get(4);
    let started: bool = task_row.get(5);
    let already_pinned: bool = task_row.get(6);
    if already_pinned || started || state != "queued" {
        return Err(Error::PinRefused("already_pinned_or_started".to_owned()));
    }
    let task_id = TaskId(task_row.get(0));
    let task_skills: Vec<String> = task_row.get(1);
    let Json(task_needs): Json<TaskNeeds> = task_row.get(2);
    let task_tool: Option<String> = task_row.get(3);

    let manifest = snapshot.parse_manifest()?;
    let assembled = assemble_worker(&snapshot, &task_skills)
        .map_err(|err| Error::PinRefused(err.to_string()))?;
    let mut joined = join_needs(&task_needs.own, task_tool.as_deref(), &assembled.skills)
        .map_err(Error::PinRefused)?;
    joined.joined = joined.joined.with(&manifest.machine).map_err(|conflict| {
        Error::PinRefused(conflict.describe(&format!("the {} private kit", snapshot.kind)))
    })?;
    joined = joined.with_metadata_from(&task_needs);

    // Pin the exact version whose machine and skill needs were joined above, avoiding read-committed drift.
    let row = tx
        .query_one(PIN_RUN, &[&run.0, &kit_id, &Some(target_version)])
        .await?;
    let outcome: &str = row.get(0);
    match outcome {
        "pinned" => {
            goals::task_needs_set(tx, task_id, &joined).await?;
            Ok(RunKitPin::Private {
                kit_id: row.get(1),
                version: row.get(2),
                content_hash: row.get(3),
            })
        }
        "missing_kit" => Err(Error::MissingKit),
        "missing_version" => Err(Error::MissingVersion(target_version)),
        other => Err(Error::PinRefused(other.to_owned())),
    }
}

pub async fn run_kit_pin(tx: &Transaction<'_>, run: RunId) -> Result<Option<RunKitPin>, Error> {
    let Some(row) = tx.query_opt(SELECT_RUN_PIN, &[&run.0]).await? else {
        return Ok(None);
    };
    let origin: &str = row.get(0);
    Ok(Some(match origin {
        "private" => RunKitPin::Private {
            kit_id: row.get(1),
            version: row.get(2),
            content_hash: row.get(3),
        },
        "plugin" => RunKitPin::Plugin,
        _ => RunKitPin::Bundled,
    }))
}

pub(crate) async fn run_kit_hash(
    tx: &Transaction<'_>,
    run: RunId,
) -> Result<Option<String>, StoreError> {
    Ok(match run_kit_pin(tx, run).await.map_err(store_err)? {
        Some(RunKitPin::Private { content_hash, .. }) => Some(content_hash),
        _ => None,
    })
}

pub async fn load_run_kit(
    tx: &Transaction<'_>,
    run: RunId,
) -> Result<Option<PrivateKitVersion>, Error> {
    match run_kit_pin(tx, run).await? {
        Some(RunKitPin::Private {
            kit_id, version, ..
        }) => get_version(tx, kit_id, version).await,
        _ => Ok(None),
    }
}

/// Loads the pinned private kit snapshot for an owner run from a `Store::shared` transaction.
/// Returns `Ok(Some(Err(cause)))` when the run pins a private kit whose snapshot could not be loaded, so callers fail
/// closed instead of falling back to a built-in kit.
pub(crate) async fn load_run_kit_for_agent(
    tx: &Transaction<'_>,
    agent: &AgentId,
    run: RunId,
) -> Result<Option<Result<PrivateKitVersion, String>>, StoreError> {
    let Some(RunKitPin::Private {
        kit_id,
        version,
        content_hash,
    }) = run_kit_pin(tx, run).await.map_err(store_err)?
    else {
        return Ok(None);
    };
    tx.query_one(
        "SELECT set_config('lina.agent_id', $1, true), set_config('lina.holder', 'owner', true)",
        &[&agent.as_str()],
    )
    .await?;
    let loaded = get_version(tx, kit_id, version).await.map_err(store_err);
    let _ = tx
        .query_one(
            "SELECT set_config('lina.agent_id', '', true), set_config('lina.holder', '', true)",
            &[],
        )
        .await;
    match loaded? {
        Some(found) if found.content_hash == content_hash => Ok(Some(Ok(found))),
        Some(_) => Ok(Some(Err(format!(
            "private kit {kit_id} v{version} hash does not match the run pin"
        )))),
        None => Ok(Some(Err(format!(
            "private kit {kit_id} v{version} is unavailable for this run"
        )))),
    }
}

fn store_err(err: Error) -> StoreError {
    match err {
        Error::Store(err) => err,
        other => unreachable!("query helper returned non-store error: {other}"),
    }
}

fn validate_skills(skills: &[Skill]) -> Result<BTreeMap<&str, &Skill>, Error> {
    let mut by_name = BTreeMap::new();
    for skill in skills {
        if !valid_name(&skill.name) {
            return Err(Error::InvalidSkill(skill.name.clone()));
        }
        if by_name.insert(skill.name.as_str(), skill).is_some() {
            return Err(Error::InvalidSkill(format!(
                "duplicate skill `{}`",
                skill.name
            )));
        }
        let mut seen_paths = BTreeSet::new();
        for file in &skill.files {
            if !crate::artifacts::valid(&file.path) || file.path.contains('\\') {
                return Err(Error::InvalidSkill(format!(
                    "{}/{} is not a safe relative path",
                    skill.name, file.path
                )));
            }
            let base = file.path.rsplit('/').next().unwrap_or(&file.path);
            if base == ".env" || base.starts_with(".env.") {
                return Err(Error::SecretValue(format!(
                    "{}/{} is an environment file",
                    skill.name, file.path
                )));
            }
            if !seen_paths.insert(file.path.as_str()) {
                return Err(Error::InvalidSkill(format!(
                    "duplicate file `{}/{}`",
                    skill.name, file.path
                )));
            }
        }
    }
    Ok(by_name)
}

fn validate_skill_refs(manifest: &Manifest, by_name: &BTreeMap<&str, &Skill>) -> Result<(), Error> {
    let listed = match &manifest.skills.listed {
        Listed::All => &[][..],
        Listed::Names(names) => names.as_slice(),
    };
    for name in manifest
        .skills
        .entry
        .iter()
        .chain(listed)
        .chain(&manifest.skills.on_request)
        .chain(&manifest.skills.never)
        .map(Name::as_str)
    {
        let has_md = by_name
            .get(name)
            .is_some_and(|s| s.files.iter().any(|f| f.path == "SKILL.md"));
        if !has_md {
            return Err(Error::MissingSkill(name.to_owned()));
        }
    }
    for proof in &manifest.checks.proof {
        if let Proof::Rerun(script) = proof {
            let Some((skill_name, rel_path)) = script.as_str().split_once('/') else {
                return Err(Error::MissingCheck(script.as_str().to_owned()));
            };
            let exists = by_name
                .get(skill_name)
                .is_some_and(|s| s.files.iter().any(|f| f.path == rel_path));
            if !exists {
                return Err(Error::MissingCheck(script.as_str().to_owned()));
            }
        }
    }
    Ok(())
}

fn validate_no_secret_values(
    manifest_yaml: &str,
    manifest: &Manifest,
    skills: &[Skill],
) -> Result<(), Error> {
    if redact::file_content(manifest_yaml, false) != manifest_yaml {
        return Err(Error::SecretValue("manifest.yaml".to_owned()));
    }
    for secret in &manifest.secrets {
        let name = secret.as_str();
        if redact::file_content(name, false) != name {
            return Err(Error::SecretValue(format!("secret declaration `{name}`")));
        }
    }
    for skill in skills {
        for file in &skill.files {
            if let Ok(text) = std::str::from_utf8(&file.content)
                && redact::file_content(text, false) != text
            {
                return Err(Error::SecretValue(format!("{}/{}", skill.name, file.path)));
            }
        }
    }
    Ok(())
}

fn valid_name(text: &str) -> bool {
    let rest = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    matches!(
        text.as_bytes(),
        [first, others @ ..]
            if first.is_ascii_alphanumeric() && others.len() < 64 && others.iter().copied().all(rest)
    )
}

fn skill_digests(skills: &[Skill]) -> BTreeMap<String, String> {
    skills
        .iter()
        .map(|skill| {
            let mut hasher = Sha256::new();
            let mut files: Vec<&SkillFile> = skill.files.iter().collect();
            files.sort_by(|a, b| a.path.cmp(&b.path));
            for file in files {
                hasher.update(file.path.as_bytes());
                hasher.update([0, u8::from(file.executable)]);
                hasher.update((file.content.len() as u64).to_le_bytes());
                hasher.update(&file.content);
            }
            (
                skill.name.clone(),
                base16ct::lower::encode_string(&hasher.finalize()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, body: &str) -> Skill {
        Skill {
            name: name.to_owned(),
            files: vec![SkillFile {
                path: "SKILL.md".to_owned(),
                executable: false,
                content: body.as_bytes().to_vec(),
            }],
        }
    }

    fn base_yaml() -> &'static str {
        "kind: personal-notes\n\
         skills: {entry: [notes], listed: [], on_request: [], never: []}\n\
         tools: [read]\n\
         machine: {}\n\
         outbound: []\n\
         secrets: [NOTES_KEY]\n\
         spend_limit: none\n\
         paid_tools: []\n\
         ask_first: []\n\
         checks: {proof: [artifacts], judged: []}\n\
         result: {artifacts: [summary.md]}\n\
         origin: {source: private, commit: private, approval: owner, sandbox: true}\n"
    }

    #[test]
    fn the_stored_content_hash_of_a_private_kit_does_not_change() {
        assert_eq!(
            content_hash("kind: notes\n", &[skill("notes", "# Notes\n")]),
            "6df737ca9e006420578cb3161bc98a9cef64ce31f02f2810d4046512ecdf051b"
        );
    }

    #[test]
    fn private_kit_validation_rejects_builtin_collision_and_spoofed_origin() {
        let skills = vec![skill("notes", "---\nname: notes\n---\n# Notes\n")];
        let (manifest, secret_names, hash) = validate_kit("personal-notes", base_yaml(), &skills)
            .expect("valid private kit manifest with secret name must pass");
        assert_eq!(manifest.origin, Origin::Private);
        assert_eq!(secret_names, ["NOTES_KEY"]);
        assert_eq!(hash.len(), 64);

        assert!(matches!(
            validate_kit(
                "code",
                &base_yaml().replace("personal-notes", "code"),
                &skills
            ),
            Err(Error::BuiltinCollision(_))
        ));
        let spoofed = base_yaml().replace(
            "{source: private, commit: private, approval: owner, sandbox: true}",
            "{source: lina, commit: lina, approval: merge, sandbox: true}",
        );
        assert!(matches!(
            validate_kit("personal-notes", &spoofed, &skills),
            Err(Error::InvalidOrigin)
        ));
    }

    #[test]
    fn secrets_boundary_rejects_values_tokens_and_env_files() {
        let clean = vec![skill("notes", "---\nname: notes\n---\n# Notes\n")];
        let mapping_secrets =
            base_yaml().replace("secrets: [NOTES_KEY]", "secrets: {NOTES_KEY: val}");
        assert!(validate_kit("personal-notes", &mapping_secrets, &clean).is_err());

        let assignment_secret = base_yaml().replace(
            "secrets: [NOTES_KEY]",
            "secrets: [\"NOTES_KEY=supersecret\"]",
        );
        assert!(validate_kit("personal-notes", &assignment_secret, &clean).is_err());

        let literal_token = vec![skill(
            "notes",
            "---\nname: notes\n---\nUse token sk-1234567890abcdef1234567890abcdef\n",
        )];
        assert!(matches!(
            validate_kit("personal-notes", base_yaml(), &literal_token),
            Err(Error::SecretValue(_))
        ));

        let env_file = vec![Skill {
            name: "notes".to_owned(),
            files: vec![
                SkillFile {
                    path: "SKILL.md".to_owned(),
                    executable: false,
                    content: b"# Notes\n".to_vec(),
                },
                SkillFile {
                    path: ".env".to_owned(),
                    executable: false,
                    content: b"KEY=123\n".to_vec(),
                },
            ],
        }];
        assert!(matches!(
            validate_kit("personal-notes", base_yaml(), &env_file),
            Err(Error::SecretValue(_))
        ));
    }

    #[test]
    fn permission_escalations_cover_all_guarded_fields_and_ignore_reductions() {
        let base = kits::parse("personal-notes", base_yaml()).unwrap();
        let same = kits::parse("personal-notes", base_yaml()).unwrap();
        assert!(permission_escalations(&base, &same).is_empty());

        let expanded_yaml = "kind: personal-notes\n\
            skills: {entry: [notes], listed: [], on_request: [], never: []}\n\
            tools: [read, bash]\n\
            machine: {}\n\
            outbound: [api.notes.example]\n\
            secrets: [NOTES_KEY, EXTRA_KEY]\n\
            spend_limit: budget\n\
            paid_tools: [{tool: search.deep, service: searchco, kind: metered, price: {per_call: 5000}}]\n\
            ask_first: []\n\
            checks: {proof: [artifacts], judged: []}\n\
            result: {artifacts: [summary.md]}\n\
            origin: {source: private, commit: private, approval: owner, sandbox: true}\n";
        let expanded = kits::parse("personal-notes", expanded_yaml).unwrap();
        let fields: BTreeSet<String> = permission_escalations(&base, &expanded)
            .into_iter()
            .map(|e| e.field)
            .collect();
        assert_eq!(
            fields,
            BTreeSet::from([
                "tools".to_owned(),
                "outbound".to_owned(),
                "secrets".to_owned(),
                "paid_tools".to_owned(),
                "spend_limit".to_owned(),
            ])
        );

        // Price increase on existing paid tool escalates; price decrease does not.
        let cheaper_yaml = expanded_yaml.replace("per_call: 5000", "per_call: 2000");
        let pricier_yaml = expanded_yaml.replace("per_call: 5000", "per_call: 9000");
        let unpriced_yaml = expanded_yaml.replace("{per_call: 5000}", "unpriced");
        let cheaper = kits::parse("personal-notes", &cheaper_yaml).unwrap();
        let pricier = kits::parse("personal-notes", &pricier_yaml).unwrap();
        let unpriced = kits::parse("personal-notes", &unpriced_yaml).unwrap();
        assert!(permission_escalations(&expanded, &cheaper).is_empty());
        assert!(permission_escalations(&expanded, &base).is_empty());
        assert_eq!(
            permission_escalations(&expanded, &pricier)[0].field,
            "paid_tools"
        );
        assert_eq!(
            permission_escalations(&expanded, &unpriced)[0].field,
            "paid_tools"
        );
    }

    #[tokio::test]
    async fn verify_snapshot_rejects_unusable_frontmatter_related_skills_and_needs() {
        let valid = vec![skill("notes", "---\nname: notes\n---\n# Notes\n")];
        let ok = verify_snapshot(
            "personal-notes",
            base_yaml(),
            &valid,
            &BTreeMap::new(),
            DEFAULT_VERIFY_LIMIT,
        )
        .await;
        assert!(ok.passed && ok.static_checks_passed, "{ok:?}");

        let malformed = vec![skill("notes", "---\nname: [unclosed\n---\n# Notes\n")];
        let bad_yaml = verify_snapshot(
            "personal-notes",
            base_yaml(),
            &malformed,
            &BTreeMap::new(),
            DEFAULT_VERIFY_LIMIT,
        )
        .await;
        assert!(
            !bad_yaml.passed && bad_yaml.manifest_valid && !bad_yaml.static_checks_passed,
            "{bad_yaml:?}"
        );
        assert!(
            bad_yaml
                .static_errors
                .iter()
                .any(|e| e.contains("frontmatter")),
            "{bad_yaml:?}"
        );

        let missing_dep = vec![skill(
            "notes",
            "---\nmetadata:\n  hermes:\n    related_skills: [missing-helper]\n---\n# Notes\n",
        )];
        let bad_dep = verify_snapshot(
            "personal-notes",
            base_yaml(),
            &missing_dep,
            &BTreeMap::new(),
            DEFAULT_VERIFY_LIMIT,
        )
        .await;
        assert!(
            !bad_dep.passed && bad_dep.manifest_valid && !bad_dep.static_checks_passed,
            "{bad_dep:?}"
        );
        assert!(
            bad_dep
                .static_errors
                .iter()
                .any(|e| e.contains("missing-helper")),
            "{bad_dep:?}"
        );

        let conflicting_needs = vec![skill("notes", "---\nneeds:\n  os: linux\n---\n# Notes\n")];
        let mac_yaml = base_yaml().replace("machine: {}", "machine: {os: macos}");
        let bad_needs = verify_snapshot(
            "personal-notes",
            &mac_yaml,
            &conflicting_needs,
            &BTreeMap::new(),
            DEFAULT_VERIFY_LIMIT,
        )
        .await;
        assert!(
            !bad_needs.passed && bad_needs.manifest_valid && !bad_needs.static_checks_passed,
            "{bad_needs:?}"
        );
        assert!(
            bad_needs
                .static_errors
                .iter()
                .any(|e| e.contains("personal-notes")),
            "{bad_needs:?}"
        );
    }
}
