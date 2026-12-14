//! A node's proof (lina#1032, docs/core/nodes.md#proving-a-node): the owner asks one joined node to run a pinned,
//! harmless check, the node takes it on its next poll and reports it, and a pass dates the node's `proven_at`. A probe
//! opens no goal, task or to-do and calls no model. It owns `public.node_probes`.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{MachineId, event, lock};
use crate::store::{Store, StoreError, Transaction};

/// How long `lina-core node probe` waits: one default lease, in which a polling node asks at least twice.
pub const PROBE_WAIT: Duration = Duration::from_secs(90);
const RECHECK: Duration = Duration::from_millis(250);

const NODE: &str = "SELECT node_id, token_sha256 IS NOT NULL FROM public.nodes WHERE name = $1 AND removed_at IS NULL";
/// Ends the node's open probe once its deadline has passed, and with it the node's proof.
const EXPIRE: &str = "WITH ended AS (
        UPDATE public.node_probes SET state = 'timed_out', ended_at = deadline_at
        WHERE node_id = $1 AND ended_at IS NULL AND deadline_at <= now() RETURNING node_id)
    UPDATE public.nodes SET proven_at = NULL
    WHERE node_id IN (SELECT node_id FROM ended) AND proven_at IS NOT NULL";
/// Pins the tools the node last reported as working. A second ask while one is open joins it.
const ASK: &str = "INSERT INTO public.node_probes (probe_id, node_id, tools, deadline_at)
    SELECT $1, m.node_id, ARRAY(SELECT jsonb_object_keys(
            CASE WHEN jsonb_typeof(m.tools) = 'object' THEN m.tools ELSE '{}' END) AS k ORDER BY k),
        now() + make_interval(secs => $3)
    FROM public.nodes m WHERE m.node_id = $2
    ON CONFLICT (node_id) WHERE ended_at IS NULL DO NOTHING";
const OPEN: &str =
    "SELECT probe_id FROM public.node_probes WHERE node_id = $1 AND ended_at IS NULL";
const STATE: &str = "SELECT p.node_id, p.state, p.reason, p.elapsed_ms,
        floor(extract(epoch FROM n.proven_at))::bigint
    FROM public.node_probes p JOIN public.nodes n USING (node_id) WHERE p.probe_id = $1";
const GIVE: &str = "UPDATE public.node_probes SET state = 'given'
    WHERE node_id = $1 AND state = 'asked' AND deadline_at > now() RETURNING probe_id, tools";
const END: &str = "UPDATE public.node_probes
    SET state = CASE WHEN $3 THEN 'passed' ELSE 'failed' END, reason = $4, elapsed_ms = $5, ended_at = now()
    WHERE probe_id = $1 AND node_id = $2 AND state = 'given' AND deadline_at > now()";
const PROVEN: &str = "UPDATE public.nodes SET proven_at = now() WHERE node_id = $1";
const UNPROVEN: &str =
    "UPDATE public.nodes SET proven_at = NULL WHERE node_id = $1 AND proven_at IS NOT NULL";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeId(pub Uuid);

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("no node has this name")]
    NotFound,
    #[error("the node has not joined")]
    NotJoined,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ProbeOutcome {
    Passed {
        elapsed_ms: i64,
        proven_at: Option<i64>,
    },
    Failed {
        reason: String,
        elapsed_ms: i64,
    },
    TimedOut,
}

/// The probe as the poll answer gives it to the node.
#[derive(Debug, Serialize)]
pub struct GivenProbe {
    pub probe: Uuid,
    pub tools: Vec<String>,
}

/// What the node reports: `reason` is a short code, present exactly when the probe failed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeReport {
    pub passed: bool,
    pub reason: Option<String>,
    pub elapsed_ms: u32,
}

impl ProbeReport {
    pub fn valid(&self) -> bool {
        match &self.reason {
            None => self.passed,
            Some(reason) => {
                !self.passed
                    && (1..=64).contains(&reason.len())
                    && reason.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_:.-".contains(&b)
                    })
            }
        }
    }
}

async fn expire(tx: &Transaction<'_>, node: Uuid) -> Result<(), StoreError> {
    if tx.execute(EXPIRE, &[&node]).await? > 0 {
        event(tx, node).await?;
    }
    Ok(())
}

/// Opens a probe of the named node that ends by `wait` from now, or returns the one already open.
pub async fn probe_ask(
    tx: &Transaction<'_>,
    name: &str,
    wait: Duration,
) -> Result<Result<ProbeId, ProbeError>, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(NODE, &[&name]).await? else {
        return Ok(Err(ProbeError::NotFound));
    };
    let (node, joined): (Uuid, bool) = (row.get(0), row.get(1));
    if !joined {
        return Ok(Err(ProbeError::NotJoined));
    }
    expire(tx, node).await?;
    tx.execute(ASK, &[&Uuid::new_v4(), &node, &wait.as_secs_f64()])
        .await?;
    Ok(Ok(ProbeId(tx.query_one(OPEN, &[&node]).await?.get(0))))
}

/// The probe's result once it ended, or `None` while the node may still report it.
pub async fn probe_outcome(
    tx: &Transaction<'_>,
    probe: ProbeId,
) -> Result<Option<ProbeOutcome>, StoreError> {
    lock(tx).await?;
    let node: Uuid = tx.query_one(STATE, &[&probe.0]).await?.get(0);
    expire(tx, node).await?;
    let row = tx.query_one(STATE, &[&probe.0]).await?;
    let elapsed_ms = || row.get::<_, Option<i64>>(3).unwrap_or_default();
    Ok(match row.get::<_, &str>(1) {
        "passed" => Some(ProbeOutcome::Passed {
            elapsed_ms: elapsed_ms(),
            proven_at: row.get(4),
        }),
        "failed" => Some(ProbeOutcome::Failed {
            reason: row.get(2),
            elapsed_ms: elapsed_ms(),
        }),
        "timed_out" => Some(ProbeOutcome::TimedOut),
        _ => None,
    })
}

/// Asks the named node for a probe and waits until it ends: the node reports, or `wait` runs out.
pub async fn probe(
    store: &Store,
    name: &str,
    wait: Duration,
) -> Result<Result<ProbeOutcome, ProbeError>, StoreError> {
    let probe = match store
        .shared(async |tx| probe_ask(tx, name, wait).await)
        .await?
    {
        Ok(probe) => probe,
        Err(error) => return Ok(Err(error)),
    };
    loop {
        if let Some(outcome) = store
            .shared(async |tx| probe_outcome(tx, probe).await)
            .await?
        {
            return Ok(Ok(outcome));
        }
        tokio::time::sleep(RECHECK).await;
    }
}

/// Hands the node its asked probe, once: a later poll gets nothing until the owner asks again. A probe whose deadline
/// passed with no one waiting ends here, so the poll keeps the store's proof true after a restart.
pub async fn probe_give(
    tx: &Transaction<'_>,
    machine: MachineId,
) -> Result<Option<GivenProbe>, StoreError> {
    lock(tx).await?;
    expire(tx, machine.0).await?;
    Ok(tx
        .query_opt(GIVE, &[&machine.0])
        .await?
        .map(|row| GivenProbe {
            probe: row.get(0),
            tools: row.get(1),
        }))
}

/// Records the node's report. `false` when the probe is not this node's given probe or its deadline passed.
pub async fn probe_end(
    tx: &Transaction<'_>,
    machine: MachineId,
    probe: Uuid,
    report: &ProbeReport,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let elapsed = i64::from(report.elapsed_ms);
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 5] =
        [&probe, &machine.0, &report.passed, &report.reason, &elapsed];
    if tx.execute(END, &params).await? == 0 {
        return Ok(false);
    }
    let proof = if report.passed { PROVEN } else { UNPROVEN };
    if tx.execute(proof, &[&machine.0]).await? > 0 {
        event(tx, machine.0).await?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::ProbeReport;

    #[test]
    fn a_report_names_a_short_reason_exactly_when_it_failed() {
        let long = "a".repeat(65);
        for (passed, reason, ok) in [
            (true, None, true),
            (false, Some("version:claude"), true),
            (false, Some("scratch_cleanup"), true),
            (true, Some("version:claude"), false),
            (false, None, false),
            (false, Some(""), false),
            (false, Some(long.as_str()), false),
            (false, Some("Version"), false),
            (false, Some("bad reason"), false),
            (false, Some("tail\n"), false),
        ] {
            let report = ProbeReport {
                passed,
                reason: reason.map(str::to_owned),
                elapsed_ms: 1,
            };
            assert_eq!(report.valid(), ok, "{passed} {reason:?}");
        }
    }
}
