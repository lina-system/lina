//! A lease reserves a slot. Only a matching observation of that slot authorizes a start.
use super::activity::privacy;
use super::{Claim, Claimed, RunId, TaskId, answers, lock, resume, run};
use crate::forge::{Git, Served};
use crate::permissions::write_grant;
use crate::store::{StoreError, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

// Only claims already running at migration have neither an offer nor a runtime.
macro_rules! started {
    () => {
        "(start_accepted OR (runtime_offer IS NULL AND started_runtime IS NULL))"
    };
}
pub(crate) use started;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub node: String,
    pub engine: Option<String>,
    pub protocol: Option<u32>,
    pub kit: Option<String>,
    pub checkout: Option<String>,
    pub setup: String,
    pub image: Option<String>,
    /// The `--version` line of the tool the run started on, when it is not the engine (lina#1827). A run started by a
    /// node that sends none has none: unknown, never read as the version the node offers now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_version: Option<String>,
}
#[derive(Deserialize)]
pub struct Start {
    pub run: Uuid,
    pub claim: Uuid,
    pub observed: Runtime,
}
#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedVersions {
    #[default]
    Unknown,
    Complete(Vec<Runtime>),
}
impl ProtectedVersions {
    pub fn permits_collection(&self, build: &str) -> bool {
        matches!(self, Self::Complete(entries) if !entries.iter().any(|e| e.node==build || e.engine.as_deref()==Some(build) || e.kit.as_deref()==Some(build) || e.image.as_deref()==Some(build)))
    }
}

pub fn setup(
    tool: Option<&str>,
    repo: Option<&str>,
    base: Option<&str>,
    branch: Option<&str>,
    kit: Option<&str>,
) -> String {
    resume::hash(
        json!([tool, repo, base, branch, kit])
            .to_string()
            .as_bytes(),
    )
}

/// The task's repository when the core serves it to nodes (lina#2084). Only a node that says it knows such a repository
/// is offered it. A run resumes on the build it started on, so it is offered the same after an upgrade of the core.
pub(crate) async fn served(
    tx: &Transaction<'_>,
    forge: Option<&Git>,
    repo: Option<&str>,
) -> Result<Option<Served>, StoreError> {
    let (Some(forge), Some(repo)) = (forge, repo) else {
        return Ok(None);
    };
    Ok(forge.served(repo, &super::area_repos(tx).await?))
}

/// What a node may reach of a code task over git, as its run's claim holds it.
pub(crate) struct Code {
    pub repo: String,
    pub branch: String,
}

/// The repository and the branch of the running run `claim` holds for `machine`, from the claim on: its node clones
/// before it starts the run. The lease alone refuses nothing here either (see [`claimed`]).
pub(crate) async fn code(
    tx: &Transaction<'_>,
    machine: Uuid,
    run: Uuid,
    claim: Claim,
) -> Result<Option<Code>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT t.repo, t.task_id, r.branch_n FROM goals.runs r JOIN goals.tasks t USING (task_id)
            WHERE r.run_id=$1 AND r.node_id=$2 AND r.claim=$3 AND r.state='running' AND t.repo IS NOT NULL",
            &[&run, &machine, &claim.0],
        )
        .await?
        .map(|row| Code {
            repo: row.get(0),
            branch: super::branch::name(row.get(1), row.get(2)),
        }))
}

pub(crate) async fn protected(tx: &Transaction<'_>) -> Result<ProtectedVersions, StoreError> {
    let mut values = Vec::new();
    for row in tx
        .query(
            "SELECT DISTINCT started_runtime,
         state='running' AND NOT start_accepted AS pending
        FROM goals.runs WHERE state IN ('running','checking','unverified')
        OR (state='queued' AND (started_runtime IS NOT NULL OR limit_waited>interval '0'))",
            &[],
        )
        .await?
    {
        if row.get::<_, bool>(1) {
            return Ok(ProtectedVersions::Unknown);
        }
        let Some(value) = row
            .get::<_, Option<Value>>(0)
            .and_then(|v| serde_json::from_value(v).ok())
        else {
            return Ok(ProtectedVersions::Unknown);
        };
        values.push(value);
    }
    Ok(ProtectedVersions::Complete(values))
}

pub(crate) async fn reserve(
    tx: &Transaction<'_>,
    claim: &Claimed,
    kit: Option<&str>,
    node: &str,
    machine: Uuid,
    tracks_exit: bool,
) -> Result<Option<Value>, StoreError> {
    // A node of the previous release would take the address (lina#2733).
    if claim
        .repo
        .as_deref()
        .is_some_and(super::branch::carries_sign_in)
    {
        let why = super::branch::SIGN_IN_REFUSED;
        super::run_unstarted(tx, claim.run, claim.claim, why).await?;
        return Ok(None);
    }
    let setup = setup(
        claim.tool.as_deref(),
        claim.repo.as_deref(),
        claim.base.as_deref(),
        claim.branch.as_deref(),
        kit,
    );
    let write = write_grant::granted_target(tx, claim.task.0, claim.run.0, machine, None).await?;
    let offer = json!({"node":node,"setup":setup,"kit":kit,"write":write,"tracks_exit":tracks_exit,"repo_from_core":claim.repo_from_core});
    let row = tx
        .query_one(
            "UPDATE goals.runs SET runtime_offer=$3
        WHERE run_id=$1 AND claim=$2 RETURNING started_runtime, reservation,
        (SELECT pair->>'workspace_head' FROM goals.resume_points p WHERE p.run_id=$1
         AND p.revision=goals.runs.resume_revision AND p.state='committed') AS workspace_head",
            &[&claim.run.0, &claim.claim.0, &offer],
        )
        .await?;
    let first: Option<Value> = row.get(0);
    if first.as_ref().is_some_and(|r| r["kit"] != offer["kit"]) {
        super::run_unstarted(tx, claim.run, claim.claim, KIT_CHANGED).await?;
        return Ok(None);
    }
    if first
        .as_ref()
        .is_some_and(|r| r["node"] != node || r["setup"] != setup)
    {
        release(tx, claim.run.0, claim.claim.0, machine, None).await?;
        return Ok(None);
    }
    let mut prepare = json!({"run":claim.run.0,"claim":claim.claim.0,"claim_generation":claim.claim_generation,"task":claim.task.0,"goal":claim.goal.0,"tool":claim.tool,"branch":claim.branch,"branch_pushed":claim.branch_pushed,"branch_at":claim.branch_at,"repo":claim.repo,"repo_from_core":claim.repo_from_core,"base":claim.base,"gpu":claim.gpu,"setup":setup,"kit":kit,"pinned":first,"workspace_head":row.get::<_,Option<String>>("workspace_head")});
    if let Some(size) = row.get::<_, Option<Value>>("reservation") {
        prepare["reservation"] = size;
    }
    Ok(Some(prepare))
}

pub(crate) async fn disk_refused(
    tx: &Transaction<'_>,
    machine: Uuid,
    run: Uuid,
    claim: Uuid,
) -> Result<(), StoreError> {
    lock(tx).await?;
    if tx
        .query_opt(
            "SELECT FROM goals.runs WHERE run_id=$1 AND claim=$2 AND node_id=$3
        AND state='running' AND NOT start_accepted AND reservation IS NOT NULL
        AND lease_until>clock_timestamp() FOR UPDATE",
            &[&run, &claim, &machine],
        )
        .await?
        .is_some()
    {
        super::run_waits(
            tx,
            RunId(run),
            super::Claim(claim),
            std::time::SystemTime::now(),
            super::Wait::Unstarted("disk space unavailable"),
        )
        .await?;
    }
    Ok(())
}

pub(crate) const KIT_CHANGED: &str =
    "skills: the skills folder changed while the run waited at a usage limit";
/// Ends a run whose checkout its node could not make. One that started before may find its repository again on a later
/// try, so its node gives it back instead; but no try mends an address the node refuses.
pub(crate) async fn checkout_failed(
    tx: &Transaction<'_>,
    run: Uuid,
    claim: Uuid,
    machine: Uuid,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let sql = "SELECT t.repo, r.started_runtime IS NULL FROM goals.runs r JOIN goals.tasks t USING(task_id)
        WHERE r.run_id=$1 AND r.claim=$2 AND r.node_id=$3 AND r.state='running'
          AND r.lease_until>clock_timestamp()
          AND r.runtime_offer IS NOT NULL AND t.repo IS NOT NULL FOR UPDATE OF r";
    let Some(row) = tx.query_opt(sql, &[&run, &claim, &machine]).await? else {
        return Ok(());
    };
    let cause = if super::branch::carries_sign_in(row.get(0)) {
        super::branch::SIGN_IN_REFUSED
    } else if row.get(1) {
        "repository checkout failed"
    } else {
        return Ok(());
    };
    super::run_unstarted(tx, RunId(run), super::Claim(claim), cause).await?;
    Ok(())
}

pub(crate) async fn not_handed(
    tx: &Transaction<'_>,
    run: Uuid,
    claim: Uuid,
    machine: Uuid,
) -> Result<(), StoreError> {
    lock(tx).await?;
    if tx
        .query_opt(
            "SELECT 1 FROM goals.runs r JOIN goals.tasks t USING(task_id)
        WHERE r.run_id=$1 AND r.claim=$2 AND r.node_id=$3 AND r.state='running'
          AND NOT r.start_accepted AND r.lease_until>clock_timestamp()
          AND r.started_by='person' AND t.branch_holder='owner' AND t.handed_head IS NOT NULL
        FOR UPDATE OF r",
            &[&run, &claim, &machine],
        )
        .await?
        .is_some()
    {
        super::run_not_handed(tx, RunId(run), super::Claim(claim)).await?;
    }
    Ok(())
}

pub(crate) struct Released {
    pub offer: String,
    pub missing_commit: bool,
}

pub(crate) async fn release(
    tx: &Transaction<'_>,
    run: Uuid,
    claim: Uuid,
    machine: Uuid,
    missing_commit: Option<&str>,
) -> Result<Option<Released>, StoreError> {
    lock(tx).await?;
    let missing = missing_commit.filter(|c| hex(c, 40) || hex(c, 64));
    let row = tx
        .query_opt(
            "WITH prior AS (
                SELECT r.run_id, r.runtime_offer, r.started_runtime, r.resume_revision
                FROM goals.runs r
                WHERE r.run_id=$1 AND r.claim=$2 AND r.node_id=$3
                  AND NOT r.start_accepted AND r.state='running'
                FOR UPDATE
            ), updated AS (
                UPDATE goals.runs r SET state='queued', state_at=now(), claim=NULL,
                    node_id=NULL, gpu=NULL, lease_until=NULL, runtime_offer=NULL,
                    cause=CASE WHEN $4::text IS NOT NULL AND p.started_runtime IS NOT NULL
                               THEN 'runtime unavailable: missing commit ' || $4
                               ELSE 'runtime unavailable' END,
                    tool=t.tool
                FROM goals.tasks t, prior p
                WHERE r.run_id=p.run_id AND r.task_id=t.task_id
                RETURNING pg_notify('lina_run_queued', '')
            )
            SELECT coalesce(p.runtime_offer::text, '') || '|' || coalesce(p.started_runtime::text, '') || '|' || coalesce(p.resume_revision::text, ''),
                   ($4::text IS NOT NULL AND p.started_runtime IS NOT NULL)
            FROM prior p, updated",
            &[&run, &claim, &machine, &missing],
        )
        .await?;
    Ok(row.map(|r| Released {
        offer: r.get(0),
        missing_commit: r.get(1),
    }))
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())
}
impl Runtime {
    fn compatible(&self, offer: &Value, engine: bool, repo: bool) -> bool {
        offer["node"] == self.node
            && offer["kit"] == json!(self.kit)
            && offer["setup"] == self.setup
            && self.protocol == engine.then_some(crate::wire::frame::VERSION)
            && match &self.engine {
                Some(e) => engine && !e.is_empty() && e.len() <= 128,
                None => !engine,
            }
            && match &self.checkout {
                Some(c) => repo && (hex(c, 40) || hex(c, 64)),
                None => !repo,
            }
            && self
                .image
                .as_ref()
                .is_none_or(|d| d.strip_prefix("sha256:").is_some_and(|h| hex(h, 64)))
    }
}

pub(crate) async fn accept(
    tx: &Transaction<'_>,
    machine: Uuid,
    start: &Start,
    forge: Option<&Git>,
) -> Result<Option<Claimed>, StoreError> {
    lock(tx).await?;
    let Some(row)=tx.query_opt("SELECT r.run_id,r.claim,r.task_id,r.brief,r.tool,t.goal_id,t.repo,t.base,t.skills,t.secrets,r.gpu,r.branch_n,
        CASE WHEN r.started_by='person' AND t.branch_holder='owner' THEN t.handed_head END,
        r.resume_revision IS NULL,t.brief,CASE WHEN r.started_by='person' THEN t.branch_start END,
        r.runtime_offer,r.started_runtime,r.start_accepted,
        CASE WHEN r.started_scope ? 'hosts' THEN r.started_scope->>'write'
             ELSE r.runtime_offer->>'write' END AS requested_write,
        r.claim_generation
        FROM goals.runs r JOIN goals.tasks t USING(task_id)
        WHERE r.run_id=$1 AND r.claim=$2 AND r.node_id=$3 AND r.state='running'
        AND r.lease_until>clock_timestamp() FOR UPDATE OF r",&[&start.run,&start.claim,&machine]).await? else {return Ok(None)};
    let Some(offer) = row.get::<_, Option<Value>>("runtime_offer") else {
        return Ok(None);
    };
    let mut expected: Option<Value> = row.get("started_runtime");
    let branch = row
        .get::<_, Option<&str>>(6)
        .map(|_| super::branch::name(row.get(2), row.get(11)));
    let served = match offer["repo_from_core"] == true {
        true => served(tx, forge, row.get(6)).await?,
        false => None,
    };
    let current = setup(
        row.get(4),
        served.as_ref().map(|s| s.area.as_str()).or(row.get(6)),
        row.get(7),
        branch.as_deref(),
        start.observed.kit.as_deref(),
    );
    // A node of an older version sends the version line as its tool printed it, and a run may have been stored with it.
    let masked = |line: &str| privacy::masked_end(line, false, usize::MAX);
    let mut observed = start.observed.clone();
    observed.tool_version = observed.tool_version.as_deref().map(masked);
    if let Some(Value::String(first)) = expected.as_mut().and_then(|e| e.get_mut("tool_version")) {
        *first = masked(first);
    }
    let observation = json!(&observed);
    let tool: Option<&str> = row.get(4);
    let engine = tool == Some("lina-engine");
    if !start
        .observed
        .compatible(&offer, engine, row.get::<_, Option<&str>>(6).is_some())
        || current != start.observed.setup
    {
        release(tx, start.run, start.claim, machine, None).await?;
        return Ok(None);
    }
    // Ended, not released: the queue would hand the run to the same program again (lina#2036).
    if !row.get::<_, bool>("start_accepted")
        && let Some(why) = tool.and_then(|t| {
            let first = expected.as_ref().and_then(|e| e["tool_version"].as_str());
            super::node_tools::off_pin(t, first, observed.tool_version.as_deref())
        })
    {
        super::run::run_off_pin(tx, RunId(start.run), super::Claim(start.claim), &why).await?;
        return Ok(None);
    }
    // A first start whose version was not recorded cannot differ in it: releasing the run would only offer it again.
    let differs = expected.is_some_and(|mut first| {
        if first.get("tool_version").is_none()
            && let Some(version) = observation.get("tool_version")
        {
            first["tool_version"] = version.clone();
        }
        first != observation
    });
    if differs {
        release(tx, start.run, start.claim, machine, None).await?;
        return Ok(None);
    }
    if !row.get::<_, bool>("start_accepted") {
        tx.execute(
            "UPDATE goals.runs SET started_runtime=coalesce(started_runtime,$2),
            start_accepted=true,limit_until=NULL WHERE run_id=$1",
            &[&start.run, &observation],
        )
        .await?;
    }
    let answers = answers::claimed(
        tx,
        RunId(start.run),
        TaskId(row.get(2)),
        !row.get::<_, bool>("start_accepted") && row.get(13),
    )
    .await?;
    let write = match row.get::<_, Option<&str>>("requested_write") {
        Some(target) => {
            write_grant::granted_target(tx, row.get(2), start.run, machine, Some(target)).await?
        }
        None => None,
    };
    let mut claimed = run::delivery(row, write, answers);
    if let Some(served) = served {
        claimed.serve(served);
    }
    Ok(Some(claimed))
}

/// Keep rule text in scoped memory receipts. Only the winning assignment's keys
/// and the revision it inherited belong beside its result.
pub(crate) async fn record_delivery(
    tx: &Transaction<'_>,
    run: RunId,
    rules: &[(Uuid, i32)],
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE goals.runs SET delivered_rules=jsonb_build_object(
        'generation',claim_generation,'revision',resume_revision,'rules',$2::jsonb)
        WHERE run_id=$1 AND start_accepted AND delivered_rules IS NULL",
        &[&run.0, &json!(rules)],
    )
    .await?;
    Ok(())
}

pub(crate) async fn renew(
    tx: &Transaction<'_>,
    machine: Option<crate::nodes::MachineId>,
    run: RunId,
    claim: super::Claim,
    lease: std::time::Duration,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    Ok(tx
        .execute(
            "UPDATE goals.runs SET lease_until=now()+make_interval(secs=>$4)
        WHERE run_id=$1 AND ($2::uuid IS NULL OR node_id=$2) AND claim=$3 AND state='running'",
            &[
                &run.0,
                &machine.map(|m| m.0),
                &claim.0,
                &lease.as_secs_f64(),
            ],
        )
        .await?
        == 1)
}

pub(crate) async fn started_scope(
    tx: &Transaction<'_>,
    run: RunId,
) -> Result<Option<Value>, StoreError> {
    Ok(tx
        .query_one(
            "SELECT started_scope FROM goals.runs WHERE run_id = $1",
            &[&run.0],
        )
        .await?
        .get(0))
}

pub(crate) async fn pin_kit_settings(
    tx: &Transaction<'_>,
    run: RunId,
    claim: super::Claim,
    rev: i32,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE goals.runs
         SET started_scope = coalesce(started_scope, jsonb_build_object('kit_settings_rev', $3::int))
         WHERE run_id = $1 AND claim = $2 AND start_accepted AND lease_until > clock_timestamp()",
        &[&run.0, &claim.0, &rev],
    )
    .await?;
    Ok(())
}

pub(crate) async fn authorized(
    tx: &Transaction<'_>,
    machine: Uuid,
    run: Uuid,
    claim: Uuid,
) -> Result<bool, StoreError> {
    Ok(leased(tx, machine, run, claim).await? == Some(true))
}

/// Whether the claim still holds the run, also after its lease. Finished work is taken on this: refusing a file or a
/// push for the lease alone would reject the run once its end report, which needs no live lease either, arrives.
pub(crate) async fn claimed(
    tx: &Transaction<'_>,
    machine: Uuid,
    run: Uuid,
    claim: Uuid,
) -> Result<bool, StoreError> {
    Ok(leased(tx, machine, run, claim).await?.is_some())
}

/// Whether the lease of the claim that holds the run is live; `None` when the claim does not hold it.
async fn leased(
    tx: &Transaction<'_>,
    machine: Uuid,
    run: Uuid,
    claim: Uuid,
) -> Result<Option<bool>, StoreError> {
    lock(tx).await?;
    Ok(tx
        .query_opt(
            concat!(
                "SELECT coalesce(lease_until>clock_timestamp(), false) FROM goals.runs
        WHERE run_id=$1 AND node_id=$2 AND claim=$3 AND state='running' AND ",
                crate::goals::runtime::started!(),
                " FOR UPDATE"
            ),
            &[&run, &machine, &claim],
        )
        .await?
        .map(|row| row.get(0)))
}

impl Claimed {
    pub(crate) fn serve(&mut self, served: Served) {
        self.repo = Some(served.area);
        self.repo_from_core = true;
    }
}

#[cfg(test)]
mod tests {
    use super::Runtime;
    use serde_json::json;

    // lina#1827: a start recorded before runs kept the tool's version reads as unknown, and reads back unchanged, so a
    // resume compared against it is not refused for a field the old node never sent.
    #[test]
    fn a_start_recorded_without_a_tool_version_reads_as_unknown_and_unchanged() {
        let old = json!({"node": "1.0.0", "engine": null, "protocol": null, "kit": null, "checkout": null, "setup": "s", "image": null});
        let read: Runtime = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(read.tool_version, None);
        assert_eq!(json!(&read), old);
    }
}
