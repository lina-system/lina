//! Agent-maintained versioned skills kept separate from official library files, user-owned skills
//! (#655), and personal work kit review (#1183). Uses the library skill format, enforces existing
//! role/secret/RLS checks, resolves source collisions deterministically so kit, worker, and verifier
//! agree on the effective revision, and copies only explicitly selected skills with provenance on
//! an explicit area transfer (lina#2214).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::crypto::domain::Domain;
use crate::goals::kit::{self, Verdict};
use crate::goals::run_skills::{Folder, SkillFile};
use crate::goals::{Needs, RunId};
use crate::permissions::{desk, redact};
use crate::skills::frontmatter_yaml;
use crate::store::{AgentId, StoreError, Transaction};
use crate::views::{Can, FileRef};
use crate::world::responsibilities;

/// Default timeout for running an agent skill's optional deterministic check script.
pub const DEFAULT_CHECK_LIMIT: Duration = Duration::from_secs(10);

const CREATE_SKILL: &str =
    "SELECT skill_id, version FROM goals.create_agent_skill($1, $2, $3, $4, $5)";
const DRAFT_REVISION: &str = "SELECT goals.draft_agent_skill_revision($1, $2, $3, $4, $5, $6, $7)";
const RECORD_CHECK: &str = "SELECT goals.record_agent_skill_check($1, $2, $3)";
const PROMOTE_REVISION: &str =
    "SELECT outcome, skill_id, version FROM goals.promote_agent_skill_revision($1)";
const REJECT_REVISION: &str = "SELECT goals.reject_agent_skill_revision($1)";
const ROLLBACK_SKILL: &str = "SELECT outcome, from_version, active_version, content_hash FROM goals.rollback_agent_skill($1, $2, $3)";
const RECORD_RUN_REVISIONS: &str = "SELECT goals.record_run_skill_revisions($1, $2)";
const TRANSFER_SKILLS: &str =
    "SELECT new_skill_id, name, source_skill_id, source_version, source_content_hash
     FROM goals.transfer_agent_skills($1, $2, $3, $4, $5)";

const SELECT_SKILL: &str =
    "SELECT skill_id, agent_id, name, active_version FROM goals.agent_skills WHERE skill_id = $1";
const SELECT_SKILL_BY_NAME: &str =
    "SELECT skill_id, agent_id, name, active_version FROM goals.agent_skills WHERE name = $1";
const LIST_SKILLS: &str =
    "SELECT skill_id, agent_id, name, active_version FROM goals.agent_skills ORDER BY name";
const SELECT_VERSION: &str =
    "SELECT v.skill_id, s.name, v.version, v.agent_id, v.content_hash, v.files, v.origin,
        v.parent_version, v.source_revision_id, v.source_run_id, v.source_agent_id,
        v.source_skill_id, v.source_version, v.source_content_hash, v.transfer_area,
        v.transfer_scope, v.note
     FROM goals.agent_skill_versions v
     JOIN goals.agent_skills s ON s.skill_id = v.skill_id
     WHERE v.skill_id = $1 AND v.version = $2";
const LIST_ACTIVE_VERSIONS: &str =
    "SELECT v.skill_id, s.name, v.version, v.agent_id, v.content_hash, v.files, v.origin,
        v.parent_version, v.source_revision_id, v.source_run_id, v.source_agent_id,
        v.source_skill_id, v.source_version, v.source_content_hash, v.transfer_area,
        v.transfer_scope, v.note
     FROM goals.agent_skills s
     JOIN goals.agent_skill_versions v
       ON v.skill_id = s.skill_id AND v.version = s.active_version
     ORDER BY s.name";
const SELECT_REVISION: &str =
    "SELECT r.revision_id, r.skill_id, s.name, r.base_version, r.content_hash, r.files,
        r.summary, r.diff_summary, r.source_run_id, r.check_status, r.check_evidence,
        r.status, r.promoted_version
     FROM goals.agent_skill_revisions r
     JOIN goals.agent_skills s ON s.skill_id = r.skill_id
     WHERE r.revision_id = $1";
const LIST_ROLLBACKS: &str = "SELECT rollback_id, skill_id, from_version, to_version, reason
     FROM goals.agent_skill_rollbacks
     WHERE skill_id = $1
     ORDER BY rolled_back_at DESC, rollback_id DESC";
const SELECT_RUN_REVISIONS: &str =
    "SELECT run_id, skill_name, source, skill_id, skill_version, private_kit_id,
        private_kit_version, content_hash, revision_key, shadowed_sources
     FROM goals.run_skill_revisions
     WHERE run_id = $1
     ORDER BY skill_name";
const VERIFY_AGENT_VERSION_HASH: &str = "SELECT content_hash FROM goals.agent_skill_versions
     WHERE skill_id = $1 AND version = $2";

const CREDENTIAL_FILES: &[&str] = &[
    "credentials.json",
    "id_rsa",
    "id_ed25519",
    ".netrc",
    ".pgpass",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid agent skill `{0}`")]
    InvalidSkill(String),
    #[error("agent skill must not store secret values or credential files: {0}")]
    SecretValue(String),
    #[error("agent skill not found")]
    MissingSkill,
    #[error("agent skill version {0} not found")]
    MissingVersion(i32),
    #[error("agent skill revision not found")]
    MissingRevision,
    #[error("revision is not in draft state")]
    NotDraft,
    #[error("revision base version does not match active version {0}")]
    StaleBase(i32),
    #[error("revision checks have not passed")]
    NotChecked,
    #[error("rollback reason is required")]
    EmptyReason,
    #[error("run skill revision recording refused: {0}")]
    RunRecordRefused(String),
    #[error("transfer refused: {0}")]
    TransferRefused(String),
    #[error("receiving agent lacks a live grant for source {repo}/{path}")]
    SourceGrantMissing { repo: String, path: String },
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("database error: {0}")]
    Postgres(#[from] tokio_postgres::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    PrivateKit,
    Official,
    User,
    Agent,
}

impl SkillSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PrivateKit => "private_kit",
            Self::Official => "official",
            Self::User => "user",
            Self::Agent => "agent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "private_kit" => Some(Self::PrivateKit),
            "official" => Some(Self::Official),
            "user" => Some(Self::User),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSkill {
    pub skill_id: Uuid,
    pub agent_id: String,
    pub name: String,
    pub active_version: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferProvenance {
    pub source_agent_id: String,
    pub source_skill_id: Uuid,
    pub source_version: i32,
    pub source_content_hash: String,
    pub transfer_area: String,
    pub transfer_scope: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSkillVersion {
    pub skill_id: Uuid,
    pub name: String,
    pub version: i32,
    pub agent_id: String,
    pub content_hash: String,
    pub files: Vec<SkillFile>,
    pub origin: String,
    pub parent_version: Option<i32>,
    pub source_revision_id: Option<Uuid>,
    pub source_run_id: Option<RunId>,
    pub provenance: Option<TransferProvenance>,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSummary {
    pub added_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub modified_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptCheckResult {
    pub script: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckEvidence {
    pub content_hash: String,
    pub format_valid: bool,
    pub frontmatter_valid: bool,
    pub secrets_clean: bool,
    pub errors: Vec<String>,
    pub script_result: Option<ScriptCheckResult>,
    pub passed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSkillRevision {
    pub revision_id: Uuid,
    pub skill_id: Uuid,
    pub name: String,
    pub base_version: i32,
    pub content_hash: String,
    pub files: Vec<SkillFile>,
    pub summary: String,
    pub diff_summary: DiffSummary,
    pub source_run_id: Option<RunId>,
    pub check_status: String,
    pub check_evidence: Option<CheckEvidence>,
    pub status: String,
    pub promoted_version: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackRecord {
    pub rollback_id: Uuid,
    pub skill_id: Uuid,
    pub from_version: i32,
    pub to_version: i32,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevisionDraft<'a> {
    pub skill_id: Uuid,
    pub base_version: i32,
    pub files: &'a [SkillFile],
    pub summary: &'a str,
    pub source_run_id: Option<RunId>,
}

/// One resolved skill with a single winning source and revision key shared by kit, worker, and verifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveSkill {
    pub name: String,
    pub source: SkillSource,
    pub files: Vec<SkillFile>,
    pub skill_id: Option<Uuid>,
    pub skill_version: Option<i32>,
    pub private_kit_id: Option<Uuid>,
    pub private_kit_version: Option<i32>,
    pub content_hash: String,
    pub revision_key: String,
    pub shadowed_sources: Vec<SkillSource>,
}

pub struct EffectiveResolution {
    pub folder: Folder,
    pub skills: BTreeMap<String, EffectiveSkill>,
}

impl EffectiveResolution {
    pub fn entries_for(&self, names: impl IntoIterator<Item = String>) -> Vec<EffectiveSkill> {
        names
            .into_iter()
            .filter_map(|name| self.skills.get(&name).cloned())
            .collect()
    }
}

/// Persisted effective skill revision record attached to a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRunSkill {
    pub run_id: RunId,
    pub skill_name: String,
    pub source: SkillSource,
    pub skill_id: Option<Uuid>,
    pub skill_version: Option<i32>,
    pub private_kit_id: Option<Uuid>,
    pub private_kit_version: Option<i32>,
    pub content_hash: String,
    pub revision_key: String,
    pub shadowed_sources: Vec<String>,
}

/// Live Desk file pin checked afresh for the receiving agent during transfer; never copies grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceGrantCheck {
    pub file: FileRef,
    pub born: String,
}

#[derive(Clone, Debug)]
pub struct TransferRequest<'a> {
    pub from_agent: &'a str,
    pub to_agent: &'a str,
    pub area: &'a str,
    pub scope: Option<&'a str>,
    pub selected_skill_ids: &'a [Uuid],
    pub required_source_grants: &'a [SourceGrantCheck],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferredSkill {
    pub new_skill_id: Uuid,
    pub name: String,
    pub source_skill_id: Uuid,
    pub source_version: i32,
    pub source_content_hash: String,
}

/// Pinned private kit inputs for [`resolve_effective`].
pub struct PrivateKitSource<'a> {
    pub kit_id: Uuid,
    pub version: i32,
    pub skills: &'a [crate::goals::run_skills::Skill],
}

/// Canonical SHA-256 content hash over the skill name and sorted files (including executable bits).
pub fn skill_content_hash(name: &str, files: &[SkillFile]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(Domain::AgentSkill.as_bytes());
    hasher.update(b"\0");
    hasher.update((name.len() as u64).to_le_bytes());
    hasher.update(name.as_bytes());
    let mut ordered: Vec<&SkillFile> = files.iter().collect();
    ordered.sort_by(|a, b| a.path.cmp(&b.path));
    hasher.update((ordered.len() as u64).to_le_bytes());
    for file in ordered {
        hasher.update((file.path.len() as u64).to_le_bytes());
        hasher.update(file.path.as_bytes());
        hasher.update([u8::from(file.executable)]);
        hasher.update((file.content.len() as u64).to_le_bytes());
        hasher.update(&file.content);
    }
    base16ct::lower::encode_string(&hasher.finalize())
}

/// Validates library skill structure, frontmatter YAML, and the secrets/credentials boundary.
pub fn validate_skill(name: &str, files: &[SkillFile]) -> Result<String, Error> {
    if !valid_name(name) {
        return Err(Error::InvalidSkill(name.to_owned()));
    }
    let mut seen_paths = BTreeSet::new();
    let mut skill_md = None;
    for file in files {
        if !crate::artifacts::valid(&file.path) || file.path.contains('\\') {
            return Err(Error::InvalidSkill(format!(
                "{name}/{} is not a safe relative path",
                file.path
            )));
        }
        if is_credential_file(&file.path) {
            return Err(Error::SecretValue(format!(
                "{name}/{} is a credential file",
                file.path
            )));
        }
        if !seen_paths.insert(file.path.as_str()) {
            return Err(Error::InvalidSkill(format!(
                "duplicate file `{name}/{}`",
                file.path
            )));
        }
        if let Ok(text) = std::str::from_utf8(&file.content)
            && redact::file_content(text, false) != text
        {
            return Err(Error::SecretValue(format!("{name}/{}", file.path)));
        }
        if file.path == "SKILL.md" {
            skill_md = Some(file);
        }
    }
    let Some(md) = skill_md else {
        return Err(Error::InvalidSkill(format!("{name} is missing SKILL.md")));
    };
    let text = std::str::from_utf8(&md.content)
        .map_err(|_| Error::InvalidSkill(format!("{name}/SKILL.md is not UTF-8")))?;
    if let Some(yaml) = frontmatter_yaml(text) {
        let value: serde_norway::Value = serde_norway::from_str(&yaml).map_err(|err| {
            Error::InvalidSkill(format!("{name}/SKILL.md frontmatter invalid: {err}"))
        })?;
        if let Some(declared) = value["name"].as_str()
            && !declared.trim().is_empty()
            && declared != name
        {
            return Err(Error::InvalidSkill(format!(
                "{name}/SKILL.md declares mismatched name `{declared}`"
            )));
        }
        if !value["needs"].is_null() {
            serde_norway::from_value::<Needs>(value["needs"].clone()).map_err(|err| {
                Error::InvalidSkill(format!("{name}/SKILL.md needs invalid: {err}"))
            })?;
        }
    }
    Ok(skill_content_hash(name, files))
}

/// Computes file-level differences between two skill snapshots.
pub fn diff_files(base: &[SkillFile], next: &[SkillFile]) -> DiffSummary {
    fn digest(files: &[SkillFile]) -> BTreeMap<&str, (bool, [u8; 32])> {
        files
            .iter()
            .map(|f| {
                let mut h = Sha256::new();
                h.update(&f.content);
                (f.path.as_str(), (f.executable, h.finalize().into()))
            })
            .collect()
    }
    let b = digest(base);
    let n = digest(next);
    DiffSummary {
        added_files: n
            .keys()
            .filter(|k| !b.contains_key(*k))
            .map(|k| (*k).to_owned())
            .collect(),
        removed_files: b
            .keys()
            .filter(|k| !n.contains_key(*k))
            .map(|k| (*k).to_owned())
            .collect(),
        modified_files: n
            .iter()
            .filter(|(k, v)| b.get(*k).is_some_and(|prev| prev != *v))
            .map(|(k, _)| (*k).to_owned())
            .collect(),
    }
}

/// Runs deterministic validation and an optional sandboxed check script against a candidate revision.
pub async fn check_revision(
    name: &str,
    files: &[SkillFile],
    fixture_uploads: &BTreeMap<String, Vec<u8>>,
    check_script: Option<&str>,
    limit: Duration,
) -> CheckEvidence {
    let hash = skill_content_hash(name, files);
    let (format_valid, frontmatter_valid, secrets_clean, mut errors) =
        match validate_skill(name, files) {
            Ok(_) => (true, true, true, Vec::new()),
            Err(Error::SecretValue(msg)) => (true, true, false, vec![msg]),
            Err(Error::InvalidSkill(msg)) => {
                if msg.contains("frontmatter") || msg.contains("needs invalid") {
                    (true, false, true, vec![msg])
                } else {
                    (false, false, true, vec![msg])
                }
            }
            Err(err) => (false, false, false, vec![err.to_string()]),
        };

    let script_result = if errors.is_empty()
        && let Some(rel_path) = check_script
    {
        if !files.iter().any(|f| f.path == rel_path) {
            errors.push(format!("check script `{rel_path}` is missing"));
            Some(ScriptCheckResult {
                script: rel_path.to_owned(),
                passed: false,
                detail: "script missing".to_owned(),
            })
        } else {
            match kit::rerun::run_script(files.to_vec(), rel_path, fixture_uploads.clone(), limit)
                .await
            {
                Verdict::Passed => Some(ScriptCheckResult {
                    script: rel_path.to_owned(),
                    passed: true,
                    detail: "passed".to_owned(),
                }),
                Verdict::Failed(reasons) => Some(ScriptCheckResult {
                    script: rel_path.to_owned(),
                    passed: false,
                    detail: format!("failed: {}", reasons.join("; ")),
                }),
                Verdict::Refused(problems) => Some(ScriptCheckResult {
                    script: rel_path.to_owned(),
                    passed: false,
                    detail: format!("refused: {}", problems.join("; ")),
                }),
                Verdict::Broken(why) => Some(ScriptCheckResult {
                    script: rel_path.to_owned(),
                    passed: false,
                    detail: format!("broken: {why}"),
                }),
            }
        }
    } else {
        None
    };

    let passed = errors.is_empty() && script_result.as_ref().is_none_or(|r| r.passed);
    CheckEvidence {
        content_hash: hash,
        format_valid,
        frontmatter_valid,
        secrets_clean,
        errors,
        script_result,
        passed,
    }
}

/// Resolves skills across sources using one deterministic precedence order so kit selection,
/// worker assembly, and verification agree on the effective revision under name collisions:
/// `private_kit` > `user` > `official` > `agent`.
/// When `private_kit` is `Some`, only that isolated snapshot populates `folder`, while collisions
/// against lower tiers are still recorded in `shadowed_sources`.
pub fn resolve_effective(
    private_kit: Option<PrivateKitSource<'_>>,
    user: Option<&Folder>,
    official: Option<&Folder>,
    agent_skills: &[AgentSkillVersion],
) -> EffectiveResolution {
    let mut skills: BTreeMap<String, EffectiveSkill> = BTreeMap::new();
    let mut folder_entries: BTreeMap<String, Vec<SkillFile>> = BTreeMap::new();
    let isolate_private = private_kit.is_some();

    let mut insert = |entry: EffectiveSkill| {
        if let Some(existing) = skills.get_mut(&entry.name) {
            if !existing.shadowed_sources.contains(&entry.source) {
                existing.shadowed_sources.push(entry.source);
            }
        } else if !isolate_private || entry.source == SkillSource::PrivateKit {
            folder_entries.insert(entry.name.clone(), entry.files.clone());
            skills.insert(entry.name.clone(), entry);
        }
    };

    if let Some(pk) = private_kit {
        for skill in pk.skills {
            let hash = skill_content_hash(&skill.name, &skill.files);
            let rev = format!("private_kit:{}:v{}:{hash}", pk.kit_id, pk.version);
            insert(EffectiveSkill {
                name: skill.name.clone(),
                source: SkillSource::PrivateKit,
                files: skill.files.clone(),
                skill_id: None,
                skill_version: None,
                private_kit_id: Some(pk.kit_id),
                private_kit_version: Some(pk.version),
                content_hash: hash,
                revision_key: rev,
                shadowed_sources: Vec::new(),
            });
        }
    }

    if let Some(user_folder) = user {
        for (name, files) in user_folder.entries() {
            let hash = skill_content_hash(name, files);
            insert(EffectiveSkill {
                name: name.clone(),
                source: SkillSource::User,
                files: files.clone(),
                skill_id: None,
                skill_version: None,
                private_kit_id: None,
                private_kit_version: None,
                content_hash: hash.clone(),
                revision_key: format!("user:{hash}"),
                shadowed_sources: Vec::new(),
            });
        }
    }

    if let Some(official_folder) = official {
        for (name, files) in official_folder.entries() {
            let hash = skill_content_hash(name, files);
            insert(EffectiveSkill {
                name: name.clone(),
                source: SkillSource::Official,
                files: files.clone(),
                skill_id: None,
                skill_version: None,
                private_kit_id: None,
                private_kit_version: None,
                content_hash: hash.clone(),
                revision_key: format!("official:{hash}"),
                shadowed_sources: Vec::new(),
            });
        }
    }

    for skill in agent_skills {
        let rev = format!(
            "agent:{}:{}:v{}:{}",
            skill.agent_id, skill.skill_id, skill.version, skill.content_hash
        );
        insert(EffectiveSkill {
            name: skill.name.clone(),
            source: SkillSource::Agent,
            files: skill.files.clone(),
            skill_id: Some(skill.skill_id),
            skill_version: Some(skill.version),
            private_kit_id: None,
            private_kit_version: None,
            content_hash: skill.content_hash.clone(),
            revision_key: rev,
            shadowed_sources: Vec::new(),
        });
    }

    EffectiveResolution {
        folder: Folder::from_entries(folder_entries),
        skills,
    }
}

/// Worker-run resolution omits disk profile folders (`<home>/agents/<agent>/skills`) so user files
/// cannot bypass role checks on official skills (`node_suite/skills.rs`).
pub fn resolve_effective_for_worker(
    official: &Folder,
    private_kit: Option<PrivateKitSource<'_>>,
    agent_skills: &[AgentSkillVersion],
) -> EffectiveResolution {
    resolve_effective(private_kit, None, Some(official), agent_skills)
}

pub async fn create_skill(
    tx: &Transaction<'_>,
    name: &str,
    files: &[SkillFile],
    source_run_id: Option<RunId>,
    note: &str,
) -> Result<AgentSkillVersion, Error> {
    let hash = validate_skill(name, files)?;
    let row = tx
        .query_one(
            CREATE_SKILL,
            &[
                &name,
                &hash,
                &Json(files),
                &source_run_id.map(|r| r.0),
                &note,
            ],
        )
        .await?;
    let skill_id: Uuid = row.get(0);
    let version: i32 = row.get(1);
    get_version(tx, skill_id, version)
        .await?
        .ok_or(Error::MissingVersion(version))
}

pub async fn get_skill(tx: &Transaction<'_>, skill_id: Uuid) -> Result<Option<AgentSkill>, Error> {
    Ok(tx
        .query_opt(SELECT_SKILL, &[&skill_id])
        .await?
        .map(row_skill))
}

pub async fn get_skill_by_name(
    tx: &Transaction<'_>,
    name: &str,
) -> Result<Option<AgentSkill>, Error> {
    Ok(tx
        .query_opt(SELECT_SKILL_BY_NAME, &[&name])
        .await?
        .map(row_skill))
}

pub async fn list_skills(tx: &Transaction<'_>) -> Result<Vec<AgentSkill>, Error> {
    Ok(tx
        .query(LIST_SKILLS, &[])
        .await?
        .into_iter()
        .map(row_skill)
        .collect())
}

pub async fn get_version(
    tx: &Transaction<'_>,
    skill_id: Uuid,
    version: i32,
) -> Result<Option<AgentSkillVersion>, Error> {
    Ok(tx
        .query_opt(SELECT_VERSION, &[&skill_id, &version])
        .await?
        .map(row_version))
}

pub async fn get_active(
    tx: &Transaction<'_>,
    skill_id: Uuid,
) -> Result<Option<AgentSkillVersion>, Error> {
    let Some(skill) = get_skill(tx, skill_id).await? else {
        return Ok(None);
    };
    get_version(tx, skill_id, skill.active_version).await
}

pub async fn list_active_skills(tx: &Transaction<'_>) -> Result<Vec<AgentSkillVersion>, Error> {
    Ok(tx
        .query(LIST_ACTIVE_VERSIONS, &[])
        .await?
        .into_iter()
        .map(row_version)
        .collect())
}

pub(crate) async fn list_active_store(
    tx: &Transaction<'_>,
) -> Result<Vec<AgentSkillVersion>, StoreError> {
    list_active_skills(tx).await.map_err(store_err)
}

/// Reads active agent-maintained skills for `agent` from a `Store::shared` transaction.
pub(crate) async fn list_active_for_agent(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<AgentSkillVersion>, StoreError> {
    let prev: Option<String> = tx
        .query_one("SELECT current_setting('lina.agent_id', true)", &[])
        .await?
        .get(0);
    tx.query_one(
        "SELECT set_config('lina.agent_id', $1, true)",
        &[&agent.as_str()],
    )
    .await?;
    let loaded = list_active_skills(tx).await.map_err(store_err);
    let _ = tx
        .query_one(
            "SELECT set_config('lina.agent_id', $1, true)",
            &[&prev.unwrap_or_default()],
        )
        .await;
    loaded
}

pub async fn get_revision(
    tx: &Transaction<'_>,
    revision_id: Uuid,
) -> Result<Option<AgentSkillRevision>, Error> {
    let Some(row) = tx.query_opt(SELECT_REVISION, &[&revision_id]).await? else {
        return Ok(None);
    };
    let Json(files): Json<Vec<SkillFile>> = row.get(5);
    let Json(diff_summary): Json<DiffSummary> = row.get(7);
    let check_evidence = row
        .get::<_, Option<Json<CheckEvidence>>>(10)
        .map(|Json(v)| v);
    Ok(Some(AgentSkillRevision {
        revision_id: row.get(0),
        skill_id: row.get(1),
        name: row.get(2),
        base_version: row.get(3),
        content_hash: row.get(4),
        files,
        summary: row.get(6),
        diff_summary,
        source_run_id: row.get::<_, Option<Uuid>>(8).map(RunId),
        check_status: row.get(9),
        check_evidence,
        status: row.get(11),
        promoted_version: row.get(12),
    }))
}

pub async fn draft_revision(
    tx: &Transaction<'_>,
    draft: RevisionDraft<'_>,
) -> Result<AgentSkillRevision, Error> {
    let base = get_version(tx, draft.skill_id, draft.base_version)
        .await?
        .ok_or(Error::MissingVersion(draft.base_version))?;
    let hash = validate_skill(&base.name, draft.files)?;
    let diff = diff_files(&base.files, draft.files);
    let revision_id: Option<Uuid> = tx
        .query_one(
            DRAFT_REVISION,
            &[
                &draft.skill_id,
                &draft.base_version,
                &hash,
                &Json(draft.files),
                &draft.summary,
                &Json(&diff),
                &draft.source_run_id.map(|r| r.0),
            ],
        )
        .await?
        .get(0);
    let revision_id = revision_id.ok_or(Error::MissingSkill)?;
    get_revision(tx, revision_id)
        .await?
        .ok_or(Error::MissingRevision)
}

pub async fn record_check(
    tx: &Transaction<'_>,
    revision_id: Uuid,
    evidence: &CheckEvidence,
) -> Result<bool, Error> {
    let status = if evidence.passed { "passed" } else { "failed" };
    Ok(tx
        .query_one(RECORD_CHECK, &[&revision_id, &status, &Json(evidence)])
        .await?
        .get(0))
}

pub async fn promote_revision(
    tx: &Transaction<'_>,
    revision_id: Uuid,
) -> Result<AgentSkillVersion, Error> {
    let row = tx.query_one(PROMOTE_REVISION, &[&revision_id]).await?;
    let outcome: &str = row.get(0);
    let skill_id: Option<Uuid> = row.get(1);
    let version: Option<i32> = row.get(2);
    match (outcome, skill_id, version) {
        ("promoted", Some(skill_id), Some(version)) => get_version(tx, skill_id, version)
            .await?
            .ok_or(Error::MissingVersion(version)),
        ("missing", _, _) => Err(Error::MissingRevision),
        ("not_draft", _, _) => Err(Error::NotDraft),
        ("stale_base", _, Some(active)) => Err(Error::StaleBase(active)),
        ("not_checked", _, _) => Err(Error::NotChecked),
        _ => Err(Error::MissingRevision),
    }
}

pub async fn reject_revision(tx: &Transaction<'_>, revision_id: Uuid) -> Result<bool, Error> {
    Ok(tx.query_one(REJECT_REVISION, &[&revision_id]).await?.get(0))
}

pub async fn rollback_skill(
    tx: &Transaction<'_>,
    skill_id: Uuid,
    target_version: i32,
    reason: &str,
) -> Result<RollbackRecord, Error> {
    if reason.trim().is_empty() {
        return Err(Error::EmptyReason);
    }
    let row = tx
        .query_one(ROLLBACK_SKILL, &[&skill_id, &target_version, &reason])
        .await?;
    let outcome: &str = row.get(0);
    match outcome {
        "rolled_back" => {
            let from_version: i32 = row.get(1);
            let to_version: i32 = row.get(2);
            let list = list_rollbacks(tx, skill_id).await?;
            Ok(list
                .into_iter()
                .find(|r| r.from_version == from_version && r.to_version == to_version)
                .expect("rollback audit row was inserted inside this transaction"))
        }
        "missing_skill" => Err(Error::MissingSkill),
        _ => Err(Error::MissingVersion(target_version)),
    }
}

pub async fn list_rollbacks(
    tx: &Transaction<'_>,
    skill_id: Uuid,
) -> Result<Vec<RollbackRecord>, Error> {
    Ok(tx
        .query(LIST_ROLLBACKS, &[&skill_id])
        .await?
        .into_iter()
        .map(|row| RollbackRecord {
            rollback_id: row.get(0),
            skill_id: row.get(1),
            from_version: row.get(2),
            to_version: row.get(3),
            reason: row.get(4),
        })
        .collect())
}

/// Records the exact effective skill revisions chosen for `run`. Write-once (idempotent on exact match).
pub async fn record_run_revisions(
    tx: &Transaction<'_>,
    run: RunId,
    revisions: &[EffectiveSkill],
) -> Result<(), Error> {
    let payload: Vec<serde_json::Value> = revisions
        .iter()
        .map(|s| {
            serde_json::json!({
                "skill_name": s.name,
                "source": s.source.as_str(),
                "skill_id": s.skill_id,
                "skill_version": s.skill_version,
                "private_kit_id": s.private_kit_id,
                "private_kit_version": s.private_kit_version,
                "content_hash": s.content_hash,
                "revision_key": s.revision_key,
                "shadowed_sources": s.shadowed_sources.iter().map(|src| src.as_str()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let outcome: String = tx
        .query_one(RECORD_RUN_REVISIONS, &[&run.0, &Json(payload)])
        .await?
        .get(0);
    match outcome.as_str() {
        "recorded" | "already_recorded" => Ok(()),
        other => Err(Error::RunRecordRefused(other.to_owned())),
    }
}

/// Records run skill revisions from a `Store::shared` transaction using `agent`'s RLS context.
/// Returns `Ok(Err(cause))` on policy/mismatch refusal so callers fail closed.
pub(crate) async fn record_run_revisions_for_agent(
    tx: &Transaction<'_>,
    agent: &AgentId,
    run: RunId,
    revisions: &[EffectiveSkill],
) -> Result<Result<(), String>, StoreError> {
    let prev: Option<String> = tx
        .query_one("SELECT current_setting('lina.agent_id', true)", &[])
        .await?
        .get(0);
    tx.query_one(
        "SELECT set_config('lina.agent_id', $1, true)",
        &[&agent.as_str()],
    )
    .await?;
    let res = record_run_revisions(tx, run, revisions).await;
    let _ = tx
        .query_one(
            "SELECT set_config('lina.agent_id', $1, true)",
            &[&prev.unwrap_or_default()],
        )
        .await;
    match res {
        Ok(()) => Ok(Ok(())),
        Err(Error::Store(err)) => Err(err),
        Err(Error::Postgres(err)) => Err(StoreError::from(err)),
        Err(other) => Ok(Err(other.to_string())),
    }
}

pub async fn run_revisions(
    tx: &Transaction<'_>,
    run: RunId,
) -> Result<Vec<RecordedRunSkill>, Error> {
    Ok(tx
        .query(SELECT_RUN_REVISIONS, &[&run.0])
        .await?
        .into_iter()
        .filter_map(|row| {
            let source = SkillSource::parse(row.get(2))?;
            Some(RecordedRunSkill {
                run_id: RunId(row.get(0)),
                skill_name: row.get(1),
                source,
                skill_id: row.get(3),
                skill_version: row.get(4),
                private_kit_id: row.get(5),
                private_kit_version: row.get(6),
                content_hash: row.get(7),
                revision_key: row.get(8),
                shadowed_sources: row.get(9),
            })
        })
        .collect())
}

/// Loads recorded run skill revisions and checks every `agent`-sourced entry still matches its
/// immutable version snapshot hash.
pub(crate) async fn verify_run_revisions_for_agent(
    tx: &Transaction<'_>,
    agent: &AgentId,
    run: RunId,
) -> Result<Result<Vec<RecordedRunSkill>, String>, StoreError> {
    let prev: Option<String> = tx
        .query_one("SELECT current_setting('lina.agent_id', true)", &[])
        .await?
        .get(0);
    tx.query_one(
        "SELECT set_config('lina.agent_id', $1, true)",
        &[&agent.as_str()],
    )
    .await?;
    let outcome = async {
        let rows = run_revisions(tx, run).await.map_err(store_err)?;
        for rec in &rows {
            if rec.source == SkillSource::Agent {
                let (Some(skill_id), Some(skill_version)) = (rec.skill_id, rec.skill_version) else {
                    return Ok(Err(format!(
                        "recorded agent skill `{}` is missing id/version",
                        rec.skill_name
                    )));
                };
                let stored: Option<String> = tx
                    .query_opt(VERIFY_AGENT_VERSION_HASH, &[&skill_id, &skill_version])
                    .await?
                    .map(|r| r.get(0));
                match stored {
                    Some(hash) if hash == rec.content_hash => {}
                    Some(_) => {
                        return Ok(Err(format!(
                            "agent skill `{}` v{skill_version} hash mismatch against recorded revision",
                            rec.skill_name
                        )));
                    }
                    None => {
                        return Ok(Err(format!(
                            "agent skill `{}` v{skill_version} is unavailable for verification",
                            rec.skill_name
                        )));
                    }
                }
            }
        }
        Ok(Ok(rows))
    }
    .await;
    let _ = tx
        .query_one(
            "SELECT set_config('lina.agent_id', $1, true)",
            &[&prev.unwrap_or_default()],
        )
        .await;
    outcome
}

/// Copies only explicitly selected skills from `from_agent` to `to_agent` with immutable provenance
/// on an explicit area transfer. Runs on the owner PostgreSQL connection (never `lina_app`), verifies
/// `to_agent` holds the current default responsibility for `(area, scope)`, re-checks secrets and
/// credential boundaries, and performs fresh `permissions.desk_grants` checks for `to_agent` without
/// transferring credentials, grants, run history, or private source material.
pub async fn transfer_selected_skills(
    client: &mut Client,
    req: &TransferRequest<'_>,
) -> Result<Vec<TransferredSkill>, Error> {
    let from = req.from_agent.trim();
    let to = req.to_agent.trim();
    if from.is_empty() || to.is_empty() || from == to {
        return Err(Error::TransferRefused(
            "area transfer requires two distinct agents".to_owned(),
        ));
    }
    let area = responsibilities::normalize_area(req.area)
        .map_err(|err| Error::TransferRefused(err.to_string()))?;
    let scope = responsibilities::normalize_scope(req.scope)
        .map_err(|err| Error::TransferRefused(err.to_string()))?;
    if req.selected_skill_ids.is_empty() {
        return Err(Error::TransferRefused(
            "at least one skill must be selected".to_owned(),
        ));
    }
    let unique: BTreeSet<Uuid> = req.selected_skill_ids.iter().copied().collect();
    if unique.len() != req.selected_skill_ids.len() {
        return Err(Error::TransferRefused(
            "selected skill ids must be unique".to_owned(),
        ));
    }

    let tx = client.transaction().await?;
    tx.execute(crate::events::LOCK, &[]).await?;

    // Fresh grant check for every Desk source declared with this transfer; never copy source agent grants.
    for pin in req.required_source_grants {
        if !desk::granted_in(&tx, to, &pin.file, &pin.born, Can::Read).await? {
            return Err(Error::SourceGrantMissing {
                repo: pin.file.repo.clone(),
                path: pin.file.path.clone(),
            });
        }
    }

    // Re-validate every selected skill's current active snapshot against secrets and credential files.
    for skill_id in req.selected_skill_ids {
        let Some(row) = tx
            .query_opt(
                "SELECT s.name, v.files
                 FROM goals.agent_skills s
                 JOIN goals.agent_skill_versions v
                   ON v.skill_id = s.skill_id AND v.version = s.active_version
                 WHERE s.skill_id = $1 AND s.agent_id = $2",
                &[skill_id, &from],
            )
            .await?
        else {
            return Err(Error::TransferRefused(format!(
                "selected skill {skill_id} is not owned by {from}"
            )));
        };
        let name: String = row.get(0);
        let Json(files): Json<Vec<SkillFile>> = row.get(1);
        validate_skill(&name, &files)?;
    }

    let rows = tx
        .query(
            TRANSFER_SKILLS,
            &[&from, &to, &area, &scope, &req.selected_skill_ids],
        )
        .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .map(|row| TransferredSkill {
            new_skill_id: row.get(0),
            name: row.get(1),
            source_skill_id: row.get(2),
            source_version: row.get(3),
            source_content_hash: row.get(4),
        })
        .collect())
}

fn row_skill(row: tokio_postgres::Row) -> AgentSkill {
    AgentSkill {
        skill_id: row.get(0),
        agent_id: row.get(1),
        name: row.get(2),
        active_version: row.get(3),
    }
}

fn row_version(row: tokio_postgres::Row) -> AgentSkillVersion {
    let Json(files): Json<Vec<SkillFile>> = row.get(5);
    let source_agent_id: Option<String> = row.get(10);
    let provenance = source_agent_id.map(|source_agent_id| TransferProvenance {
        source_agent_id,
        source_skill_id: row.get(11),
        source_version: row.get(12),
        source_content_hash: row.get(13),
        transfer_area: row.get(14),
        transfer_scope: row.get(15),
    });
    AgentSkillVersion {
        skill_id: row.get(0),
        name: row.get(1),
        version: row.get(2),
        agent_id: row.get(3),
        content_hash: row.get(4),
        files,
        origin: row.get(6),
        parent_version: row.get(7),
        source_revision_id: row.get(8),
        source_run_id: row.get::<_, Option<Uuid>>(9).map(RunId),
        provenance,
        note: row.get(16),
    }
}

fn store_err(err: Error) -> StoreError {
    match err {
        Error::Store(err) => err,
        Error::Postgres(err) => StoreError::from(err),
        other => unreachable!("query helper returned non-store error: {other}"),
    }
}

fn valid_name(text: &str) -> bool {
    let rest = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    matches!(
        text.as_bytes(),
        [first, others @ ..]
            if first.is_ascii_alphanumeric() && others.len() < 64 && others.iter().copied().all(rest)
    )
}

fn is_credential_file(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    base == ".env"
        || base.starts_with(".env.")
        || base.ends_with(".pem")
        || base.ends_with(".key")
        || base.ends_with(".p12")
        || base.ends_with(".pfx")
        || CREDENTIAL_FILES.contains(&base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goals::run_skills::Skill;

    fn mk_files(md: &str) -> Vec<SkillFile> {
        vec![SkillFile {
            path: "SKILL.md".to_owned(),
            executable: false,
            content: md.as_bytes().to_vec(),
        }]
    }

    #[test]
    fn the_stored_content_hash_of_a_skill_does_not_change() {
        assert_eq!(
            skill_content_hash("notes", &mk_files("# Notes\n")),
            "c977ffdd9416884600958000e8a79b56ae0399358681a4846a4ade8851641200"
        );
    }

    #[test]
    fn validate_skill_enforces_format_frontmatter_and_secrets_boundary() {
        let ok = mk_files("---\nname: ledger\ndescription: Checks ledgers.\n---\n# Ledger\n");
        assert_eq!(validate_skill("ledger", &ok).unwrap().len(), 64);

        let missing_md = vec![SkillFile {
            path: "notes.md".to_owned(),
            executable: false,
            content: b"hi".to_vec(),
        }];
        assert!(matches!(
            validate_skill("ledger", &missing_md),
            Err(Error::InvalidSkill(_))
        ));

        let bad_fm = mk_files("---\nname: [unclosed\n---\n# Ledger\n");
        assert!(matches!(
            validate_skill("ledger", &bad_fm),
            Err(Error::InvalidSkill(_))
        ));

        let mismatch = mk_files("---\nname: other\n---\n# Ledger\n");
        assert!(matches!(
            validate_skill("ledger", &mismatch),
            Err(Error::InvalidSkill(_))
        ));

        let token =
            mk_files("---\nname: ledger\n---\nBearer sk-1234567890abcdef1234567890abcdef\n");
        assert!(matches!(
            validate_skill("ledger", &token),
            Err(Error::SecretValue(_))
        ));

        let mut env_files = ok.clone();
        env_files.push(SkillFile {
            path: "config/.env.local".to_owned(),
            executable: false,
            content: b"KEY=123\n".to_vec(),
        });
        assert!(matches!(
            validate_skill("ledger", &env_files),
            Err(Error::SecretValue(_))
        ));
    }

    #[test]
    fn resolve_effective_breaks_name_collisions_deterministically_and_records_shadowed() {
        let official_files = mk_files("---\nname: shared\n---\n# Official\n");
        let user_files = mk_files("---\nname: shared\n---\n# User\n");
        let agent_files = mk_files("---\nname: shared\n---\n# Agent\n");
        let agent_only_files = mk_files("---\nname: agent-only\n---\n# Agent only\n");

        let official = Folder::from_entries(BTreeMap::from([(
            "shared".to_owned(),
            official_files.clone(),
        )]));
        let user =
            Folder::from_entries(BTreeMap::from([("shared".to_owned(), user_files.clone())]));
        let agent_versions = vec![
            AgentSkillVersion {
                skill_id: Uuid::new_v4(),
                name: "shared".to_owned(),
                version: 2,
                agent_id: "alpha".to_owned(),
                content_hash: skill_content_hash("shared", &agent_files),
                files: agent_files.clone(),
                origin: "revision_promoted".to_owned(),
                parent_version: Some(1),
                source_revision_id: Some(Uuid::new_v4()),
                source_run_id: None,
                provenance: None,
                note: String::new(),
            },
            AgentSkillVersion {
                skill_id: Uuid::new_v4(),
                name: "agent-only".to_owned(),
                version: 1,
                agent_id: "alpha".to_owned(),
                content_hash: skill_content_hash("agent-only", &agent_only_files),
                files: agent_only_files.clone(),
                origin: "created".to_owned(),
                parent_version: None,
                source_revision_id: None,
                source_run_id: None,
                provenance: None,
                note: String::new(),
            },
        ];

        // General resolution: user > official > agent.
        let general = resolve_effective(None, Some(&user), Some(&official), &agent_versions);
        let shared = &general.skills["shared"];
        assert_eq!(shared.source, SkillSource::User);
        assert_eq!(
            shared.content_hash,
            skill_content_hash("shared", &user_files)
        );
        assert_eq!(
            shared.shadowed_sources,
            vec![SkillSource::Official, SkillSource::Agent]
        );
        assert_eq!(general.skills["agent-only"].source, SkillSource::Agent);

        // Worker resolution: official > agent (omits user folder).
        let worker = resolve_effective_for_worker(&official, None, &agent_versions);
        let w_shared = &worker.skills["shared"];
        assert_eq!(w_shared.source, SkillSource::Official);
        assert_eq!(
            w_shared.content_hash,
            skill_content_hash("shared", &official_files)
        );
        assert_eq!(w_shared.shadowed_sources, vec![SkillSource::Agent]);
        assert_eq!(worker.folder.entries()["shared"], official_files);
        assert_eq!(worker.folder.entries()["agent-only"], agent_only_files);

        // Private kit resolution: private_kit wins and isolates its folder while noting shadowed tiers.
        let pk_files = mk_files("---\nname: shared\n---\n# Private\n");
        let pk_skills = vec![Skill {
            name: "shared".to_owned(),
            files: pk_files.clone(),
        }];
        let kit_id = Uuid::new_v4();
        let pk = resolve_effective_for_worker(
            &official,
            Some(PrivateKitSource {
                kit_id,
                version: 3,
                skills: &pk_skills,
            }),
            &agent_versions,
        );
        assert_eq!(pk.skills.len(), 1);
        let p_shared = &pk.skills["shared"];
        assert_eq!(p_shared.source, SkillSource::PrivateKit);
        assert_eq!(p_shared.private_kit_id, Some(kit_id));
        assert_eq!(p_shared.private_kit_version, Some(3));
        assert_eq!(
            p_shared.shadowed_sources,
            vec![SkillSource::Official, SkillSource::Agent]
        );
        assert!(!pk.folder.entries().contains_key("agent-only"));
    }

    #[tokio::test]
    async fn check_revision_fails_closed_on_invalid_script_or_secret() {
        let ok = mk_files("---\nname: calc\n---\n# Calc\n");
        let passed = check_revision("calc", &ok, &BTreeMap::new(), None, DEFAULT_CHECK_LIMIT).await;
        assert!(passed.passed && passed.format_valid && passed.secrets_clean);

        let bad_secret =
            mk_files("---\nname: calc\n---\nkey=sk-1234567890abcdef1234567890abcdef\n");
        let failed = check_revision(
            "calc",
            &bad_secret,
            &BTreeMap::new(),
            None,
            DEFAULT_CHECK_LIMIT,
        )
        .await;
        assert!(!failed.passed && !failed.secrets_clean);

        let missing_script = check_revision(
            "calc",
            &ok,
            &BTreeMap::new(),
            Some("scripts/missing.mjs"),
            DEFAULT_CHECK_LIMIT,
        )
        .await;
        assert!(!missing_script.passed);
    }
}
