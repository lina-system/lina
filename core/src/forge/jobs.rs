//! One expiring claim per check. The node receives only the objects reachable
//! from the selected tree, never the Forge's credentials or other branches.
use crate::goals::sizing::capacity::{Live, Pressure, WORKSPACE_MIB};
use crate::nodes::MachineId;
use crate::store::{StoreError, Transaction};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The last line is the repository wrapper's total across all test programs.
/// A command exit alone says nothing about how many tests actually ran.
pub(super) fn test_report(log: &str) -> (bool, String) {
    let counts = log.lines().next_back().and_then(|line| {
        let mut words = line.strip_prefix("LINA_TEST_COUNTS ")?.split_whitespace();
        let passed = words.next()?.parse::<u64>().ok()?;
        let failed = words.next()?.parse::<u64>().ok()?;
        words.next().is_none().then_some((passed, failed))
    });
    match counts {
        Some((passed, failed)) => (
            passed > 0 && failed == 0,
            format!("passed {passed}, failed {failed}"),
        ),
        None => (false, "missing or invalid test counts".into()),
    }
}

/// Whether the run `r` still stands behind the check `j`.
pub(crate) const ELIGIBLE: &str = "r.head=j.head AND
    ((NOT j.candidate AND r.state='checking') OR
     (j.candidate AND r.state IN ('accepted','proven')
      AND EXISTS (SELECT FROM goals.pull_requests p WHERE r.pull_request='/forge/pulls/'||p.pull_request_id::text
          AND p.head=j.head AND NOT EXISTS (SELECT FROM goals.pull_request_merges m
              WHERE m.pull_request_id=p.pull_request_id AND m.head=j.head
              AND (m.merged IS NOT NULL OR m.base_tip=j.tip)))
      AND NOT EXISTS (SELECT FROM goals.runs newer WHERE newer.task_id=r.task_id AND newer.attempt>r.attempt)
      AND NOT EXISTS (SELECT FROM goals.forge_decisions d WHERE d.run_id=j.run_id AND d.cancelled)))";

pub(super) async fn discard_abandoned(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(
        &format!(
            "UPDATE goals.forge_jobs j SET status='obsolete',pack=NULL,
        claim=NULL,deadline=NULL,node_id=NULL,finished_at=now()
        FROM goals.runs r WHERE r.run_id=j.run_id AND j.status IN ('waiting','running')
        AND ({ELIGIBLE}) IS NOT TRUE"
        ),
        &[],
    )
    .await?;
    Ok(())
}

/// Match capabilities before considering free memory. The check itself can
/// be the reason the regular claim did not fit on this poll.
pub(crate) async fn reclaim(
    tx: &Transaction<'_>,
    machine: MachineId,
    build: &str,
    skills: bool,
) -> Result<bool, StoreError> {
    static QUERY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let fit = crate::goals::machine_can_take(
            "f.tools",
            "f.facts",
            "f.os_only",
            "q.tool",
            "t.needs->'joined'",
        );
        let pin = crate::goals::pin_allows_claim("q", "t", "f.node_id");
        let write =
            crate::permissions::write_grant::allows_claim_sql("t.task_id", "f.node_id", "q");
        let browser = crate::goals::browser_profiles::allows_claim_sql("t", "f.node_id", "f.facts");
        let nodes = crate::nodes::ACTIVE_OFFERS;
        format!(
            "SELECT t.task_id FROM goals.runs q JOIN goals.tasks t USING(task_id)
             JOIN goals.goals g USING(goal_id), {nodes} f
             WHERE EXISTS (SELECT FROM goals.forge_jobs j WHERE j.node_id=$1 AND j.status='running')
               AND f.node_id=$1 AND q.state='queued' AND q.not_before<=now()
               AND ($2 OR cardinality(t.skills)=0)
               AND (q.started_runtime->>'node'=$3 OR (q.started_runtime IS NULL AND $4))
               AND t.doer IS NULL AND g.limit_reason IS NULL AND {fit} AND {pin} AND {write} AND {browser}"
        )
    });
    for row in tx
        .query(
            &*QUERY,
            &[
                &machine.0,
                &skills,
                &build,
                &crate::nodes::window::takes(build),
            ],
        )
        .await?
    {
        if !crate::goals::held_queued(tx, crate::goals::TaskId(row.get(0)), machine).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Serialize, Deserialize)]
pub struct Job {
    pub claim: Uuid,
    pub tree: String,
    pub pack: String,
    pub command: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Offer {
        platform: String,
        live: Live,
        memory: u64,
        cpus: f64,
    },
    End {
        claim: Uuid,
        passed: Option<bool>,
        log: String,
    },
}

pub async fn exchange(
    tx: &Transaction<'_>,
    machine: MachineId,
    request: &Request,
) -> Result<Option<Job>, StoreError> {
    match request {
        Request::Offer {
            platform,
            live,
            memory,
            cpus,
        } => {
            // An offer also tells a publication that a machine of this platform can check it.
            if !crate::nodes::takes_runs(tx, machine).await? {
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO goals.forge_offers(node_id,platform) VALUES ($1,$2)
                ON CONFLICT(node_id) DO UPDATE SET platform=$2,seen_at=now()",
                &[&machine.0, platform],
            )
            .await?;
            if live.pressure != Pressure::Ok
                || *memory == 0
                || *cpus <= 0.0
                || live.avail_memory_mib < *memory
                || live.avail_cpus < *cpus
                || live.disk_mib.is_none_or(|d| d < WORKSPACE_MIB)
                || live.cap == Some(0)
            {
                return Ok(None);
            }
            let claim = Uuid::new_v4();
            let row = tx
                .query_opt(
                    &format!(
                        "UPDATE goals.forge_jobs SET node_id=$1,claim=$2,status='running',
                 deadline=now()+interval '125 seconds' WHERE ctid=(
                   SELECT j.ctid FROM goals.forge_jobs j JOIN goals.runs r USING(run_id)
                   WHERE platform=$3 AND pack IS NOT NULL AND {ELIGIBLE}
                     AND (j.status='waiting' OR (j.status='running' AND deadline<now()))
                   ORDER BY candidate DESC,queued_at,name LIMIT 1 FOR UPDATE OF j SKIP LOCKED)
                 RETURNING tree,pack,command"
                    ),
                    &[&machine.0, &claim, platform],
                )
                .await?;
            Ok(row.map(|r| Job {
                claim,
                tree: r.get(0),
                pack: STANDARD.encode(r.get::<_, &[u8]>(1)),
                command: r.get(2),
            }))
        }
        Request::End { claim, passed, log } => {
            let mut passed = *passed;
            let report;
            let log = if let Some(success) = passed
                && tx.query_opt("SELECT FROM goals.forge_jobs WHERE node_id=$1 AND claim=$2 AND name='tests'",
                    &[&machine.0,claim]).await?.is_some()
            {
                let (green, summary) = test_report(log);
                passed = Some(success && green);
                // Preserve the totals when the database caps each log at 16 KiB.
                let start = log.ceil_char_boundary(log.len().saturating_sub(16384-summary.len()-1));
                report = format!("{summary}\n{}", &log[start..]);
                &report
            } else {
                log
            };
            // A lost slot or preemption spends no attempt. A second run can
            // classify the first failure, but cannot authorize publication.
            tx.execute(
                "WITH ended AS (
                  UPDATE goals.forge_jobs SET
                    status=CASE WHEN $3::boolean IS NULL THEN 'waiting'
                      WHEN cardinality(logs)>0 THEN CASE WHEN $3 THEN 'flaky' ELSE 'failed' END
                      WHEN $3 THEN 'passed' ELSE 'waiting' END,
                    logs=CASE WHEN $3 IS NULL THEN logs ELSE array_append(logs,left($4,16384)) END,
                    finished_at=CASE WHEN $3 IS NOT NULL AND ($3 OR cardinality(logs)>0) THEN now() END,
                    pack=CASE WHEN $3 IS NOT NULL AND ($3 OR cardinality(logs)>0) THEN NULL ELSE pack END,
                    claim=NULL, deadline=NULL
                  WHERE node_id=$1 AND claim=$2 AND status='running' AND deadline>=now()
                  RETURNING run_id,name,status)
                 INSERT INTO goals.todos (todo_id,keeper,goal_id,task_id,what,opened_by,state)
                 SELECT gen_random_uuid(),g.agent,g.goal_id,t.task_id,'Investigate flaky check '||e.name,'agent','open'
                 FROM ended e JOIN goals.runs r USING(run_id) JOIN goals.tasks t USING(task_id)
                 JOIN goals.goals g USING(goal_id) WHERE e.status='flaky'",
                &[&machine.0,claim,&passed,log],
            ).await?;
            Ok(None)
        }
    }
}
