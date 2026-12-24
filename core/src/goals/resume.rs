//! Private worker state. Only the live claim receives the current revision.
use std::collections::BTreeMap;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::run_skills::{decode, encode};
use super::{Claim, RunId, Wait, activity, lock, run_unstarted, run_waits};
use crate::permissions::redact;
use crate::store::{StoreError, Transaction};
use crate::wire::worker::Journal;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Workspace,
    LargeFileMismatch,
    LargeFileUnavailable,
    Journal,
    MissingJournal,
    SessionFiles,
    Snapshot,
    Confirmation,
    /// No clone could be made to restore into. The saved revision is still good.
    Repository,
}
impl Failure {
    pub fn cause(self) -> &'static str {
        match self {
            Self::LargeFileMismatch => "resume: large file failed integrity verification",
            Self::LargeFileUnavailable => "resume: could not retrieve the large file",
            Self::Workspace => "resume: workspace manifest mismatch",
            Self::Journal => "resume: journal digest mismatch",
            Self::MissingJournal => "resume: missing journal",
            Self::SessionFiles => "resume: missing or inconsistent session files",
            Self::Snapshot => "resume: could not save a safe workspace and journal",
            Self::Confirmation => "resume: restoration not confirmed",
            Self::Repository => "resume: could not clone the repository",
        }
    }
}

pub(crate) async fn end_guard(
    tx: &Transaction<'_>,
    run: RunId,
    node: Uuid,
    claim: Claim,
) -> Result<Option<(bool, bool)>, StoreError> {
    lock(tx).await?;
    let sql = concat!(
        "SELECT tool IS NOT DISTINCT FROM 'lina-engine',
        state='checking' OR limit_waited <= interval '0' OR
        (restored_claim = claim AND EXISTS (SELECT FROM goals.resume_points p
            WHERE p.run_id=r.run_id AND p.revision=r.resume_revision
              AND p.state='committed' AND p.pins=r.resume_pins)) IS TRUE
        FROM goals.runs r WHERE run_id=$1 AND node_id=$2 AND
        ((claim=$3 AND state='running' AND lease_until>clock_timestamp()
          AND ",
        crate::goals::runtime::started!(),
        ") OR
         (state='checking' AND EXISTS (SELECT FROM goals.run_checks c
             WHERE c.run_id=r.run_id AND c.end_claim=$3))) FOR UPDATE"
    );
    let row = tx.query_opt(sql, &[&run.0, &node, &claim.0]).await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

pub const REPORT_LIMIT: usize = 64 * 1024 * 1024;
pub const MAX_UNENCODED_BYTES: usize = REPORT_LIMIT / 2;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedFile {
    pub executable: bool,
    pub size: usize,
    pub sha256: String,
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    pub bytes: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
pub struct Pair {
    pub run: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_head: Option<String>,
    pub generation: i64,
    pub parent: Option<i64>,
    pub files: BTreeMap<String, SavedFile>,
    pub local: BTreeMap<String, SavedFile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub large: BTreeMap<String, String>,
    pub deleted: Vec<String>,
    pub journal: String,
    pub journal_size: usize,
    pub journal_digest: String,
}

#[derive(Serialize, Deserialize)]
pub struct Save {
    pub pair: Pair,
    pub digest: String,
}

#[derive(Serialize, Deserialize)]
pub struct Assignment {
    pub generation: i64,
    pub revision: Option<i64>,
    pub restore: Option<Save>,
}

#[derive(Serialize, Deserialize)]
pub struct Restored {
    pub revision: i64,
    pub digest: String,
}

pub fn hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    base16ct::lower::encode_string(&Sha256::digest(bytes))
}

pub fn allowed(path: &str) -> bool {
    path.split('/').all(|part| {
        !matches!(part, "" | "." | ".." | ".git" | ".env" | ".ssh" | ".gnupg")
            && !part.contains(['\\', '\0'])
    }) && redact::stored(path) == path
}

pub fn local_name(name: &str) -> bool {
    allowed(name)
        && name.len() <= 4096
        && !name.chars().any(char::is_control)
        && name.split('/').count() <= 64
        && name.split('/').all(|part| {
            !part.starts_with('.')
                && !matches!(
                    part.to_ascii_lowercase().as_str(),
                    "agent.db"
                        | "auth.json"
                        | "credentials"
                        | "credentials.json"
                        | "secrets"
                        | "grants"
                        | "session.jsonl"
                )
        })
}

impl Pair {
    pub fn digest(&self) -> String {
        hash(&serde_json::to_vec(self).expect("string keys"))
    }
}

impl Save {
    pub fn check(&self, run: Uuid) -> Result<Vec<Uuid>, &'static str> {
        let p = &self.pair;
        if p.run != run
            || p.journal.len() != p.journal_size
            || hash(p.journal.as_bytes()) != p.journal_digest
        {
            return Err("resume: journal identity or digest changed");
        }
        if p.workspace_head.as_ref().is_some_and(|head| {
            !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit())
        }) || p.digest() != self.digest
            || p.deleted
                .iter()
                .any(|name| !allowed(name) || p.files.contains_key(name))
        {
            return Err("resume: workspace manifest changed");
        }
        if p.journal_size > MAX_UNENCODED_BYTES || p.deleted.windows(2).any(|w| w[0] >= w[1]) {
            return Err("resume: invalid snapshot size or deletion list");
        }
        for (name, text) in &p.large {
            let Some(under) = name.strip_prefix("large/") else {
                return Err("resume: invalid large file path");
            };
            let pointer = crate::large_files::Pointer::parse(text.as_bytes())
                .ok_or("resume: invalid large file pointer")?;
            if !allowed(name)
                || p.files.contains_key(name)
                || p.deleted.binary_search(name).is_ok()
                || pointer.size > crate::large_files::LARGEST
                || (under != pointer.sha256.to_string()
                    && !p
                        .files
                        .get(under)
                        .is_some_and(|file| file.bytes == text.as_bytes()))
            {
                return Err("resume: inconsistent large file reference");
            }
        }
        let mut total = p.journal_size;
        if p.local.iter().any(|(name, file)| {
            !local_name(name)
                || file.executable
                || file.bytes.contains(&0)
                || std::str::from_utf8(&file.bytes).is_err()
        }) {
            return Err("resume: invalid session file");
        }
        for (name, file) in p.files.iter().chain(&p.local) {
            total = total.saturating_add(file.bytes.len());
            if !allowed(name)
                || std::str::from_utf8(&file.bytes).is_ok_and(|s| redact::stored(s) != s)
                || file.size != file.bytes.len()
                || file.sha256 != hash(&file.bytes)
                || total > MAX_UNENCODED_BYTES
            {
                return Err("resume: invalid workspace or session file");
            }
        }
        Journal::validate_snapshot(&p.journal).map_err(|_| "resume: invalid session journal")
    }
}

pub(crate) async fn assign(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    pins: &Value,
) -> Result<Option<Assignment>, StoreError> {
    lock(tx).await?;
    let sql = "UPDATE goals.runs SET resume_pins=$3
        WHERE run_id=$1 AND claim=$2 AND state='running' AND start_accepted AND lease_until>clock_timestamp()
        RETURNING claim_generation,resume_revision,resume_revision IS NOT NULL";
    let Some(row) = tx.query_opt(sql, &[&run.0, &claim.0, pins]).await? else {
        return Ok(None);
    };
    let generation = row.get(0);
    let revision: Option<i64> = row.get(1);
    if !row.get::<_, bool>(2) {
        return Ok(Some(Assignment {
            generation,
            revision,
            restore: None,
        }));
    }
    let saved = tx
        .query_opt(
            "SELECT pair,digest,pins,claim_generation,parent_revision
        FROM goals.resume_points WHERE run_id=$1 AND revision=$2 AND state='committed'",
            &[&run.0, &revision],
        )
        .await?;
    let restore = (|| {
        let r = saved.ok_or("resume: no committed workspace and journal")?;
        if &r.get::<_, Value>(2) != pins {
            return Err("resume: inputs, package or access changed");
        }
        let pair: Pair = serde_json::from_value(r.get(0))
            .map_err(|_| "resume: incomplete workspace or journal")?;
        if pair.generation != r.get::<_, i64>(3) || pair.parent != r.get::<_, Option<i64>>(4) {
            return Err("resume: revision mismatch");
        }
        let save = Save {
            pair,
            digest: r.get(1),
        };
        save.check(run.0)?;
        Ok(save)
    })();
    match restore {
        Ok(save) => Ok(Some(Assignment {
            generation,
            revision,
            restore: Some(save),
        })),
        Err(reason) => {
            invalidate(tx, run, claim, reason).await?;
            Ok(None)
        }
    }
}

pub(crate) async fn invalidate(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    reason: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    tx.execute("UPDATE goals.resume_points p SET state='invalid' FROM goals.runs r WHERE r.run_id=$1 AND r.claim=$2 AND r.state='running' AND p.run_id=r.run_id AND p.revision=r.resume_revision AND p.state='committed'",&[&run.0,&claim.0]).await?;
    run_unstarted(tx, run, claim, reason).await
}

pub(crate) async fn confirm(
    tx: &Transaction<'_>,
    run: RunId,
    node: Uuid,
    claim: Claim,
    ack: &Restored,
) -> Result<bool, StoreError> {
    Ok(tx.execute(concat!("UPDATE goals.runs r SET restored_claim=r.claim FROM goals.resume_points p WHERE r.run_id=$1 AND r.node_id=$2 AND r.claim=$3 AND r.state='running' AND ", crate::goals::runtime::started!(), " AND r.lease_until>clock_timestamp() AND r.resume_revision=$4 AND p.run_id=r.run_id AND p.revision=r.resume_revision AND p.digest=$5 AND p.pins=r.resume_pins AND p.state='committed'"),&[&run.0,&node,&claim.0,&ack.revision,&ack.digest]).await?==1)
}

pub(crate) async fn publish(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    until: SystemTime,
    save: Option<&Save>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let sql = concat!(
        "SELECT claim_generation,resume_revision,resume_pins,task_id FROM goals.runs
        WHERE run_id=$1 AND claim=$2 AND state='running' AND lease_until>clock_timestamp()
          AND ",
        crate::goals::runtime::started!(),
        " FOR UPDATE"
    );
    let Some(r) = tx.query_opt(sql, &[&run.0, &claim.0]).await? else {
        return Ok(false);
    };
    let generation: i64 = r.get(0);
    let parent: Option<i64> = r.get(1);
    let Some(pins) = r.get::<_, Option<Value>>(2) else {
        return run_unstarted(tx, run, claim, "resume: missing original assignment inputs").await;
    };
    let task: Uuid = r.get(3);
    let Some(save) = save else {
        return run_unstarted(
            tx,
            run,
            claim,
            "resume: workspace and journal were not saved",
        )
        .await;
    };
    if save.pair.parent != parent || save.pair.generation != generation {
        return Ok(false);
    }
    let revision = parent.unwrap_or(0) + 1;
    let checked = save.check(run.0);
    let pending = checked.as_ref().cloned().unwrap_or_default();
    let cursor = activity::cursor(tx, run).await?;
    tx.execute("INSERT INTO goals.resume_points(run_id,revision,parent_revision,claim_generation,state,pins,activity_after,confirmed_keys,proof_refs,progress_ref,pending_usage_ids,digest,pair)
        SELECT $1,$2,$3,$4,'staging',$5,$6,
        coalesce((SELECT jsonb_agg(jsonb_build_array(key,attempt) ORDER BY key) FROM goals.acts WHERE task_id=$7 AND state='done'),'[]'),
        coalesce((SELECT jsonb_agg(seq ORDER BY seq) FROM goals.run_activity WHERE run_id=$1 AND kind='step'),'[]'),
        (SELECT data->>'text' FROM goals.run_activity WHERE run_id=$1 AND kind='text' AND data->>'message'='PROGRESS.md'),$8,$9,$10",
        &[&run.0,&revision,&parent,&generation,&pins,&cursor,&task,&pending,&save.digest,&serde_json::json!(&save.pair)]).await?;
    let accepted = match checked {
        Err(reason) => run_unstarted(tx, run, claim, reason).await?,
        Ok(_) => run_waits(tx, run, claim, until, Wait::Limit).await?,
    };
    let committed=accepted && tx.execute("UPDATE goals.runs SET resume_revision=$2,restored_claim=NULL WHERE run_id=$1 AND state='queued' AND claim IS NULL AND limit_until IS NOT NULL",&[&run.0,&revision]).await?==1;
    tx.execute("UPDATE goals.resume_points SET state=CASE WHEN $3 THEN 'committed' ELSE 'discarded' END, pair=CASE WHEN $3 THEN pair END WHERE run_id=$1 AND revision=$2",&[&run.0,&revision,&committed]).await?;
    Ok(accepted)
}
