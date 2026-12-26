//! Read-only placement for a waiting node. Only a subsequent poll can claim.
use super::{
    Availability, MachineId, PIN_HOLD, StoreError, TaskId, Transaction, candidates, indexes,
    node_tools, queued_match,
};
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

static MATCH: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT FROM goals.runs q JOIN goals.tasks t USING (task_id), {} f
         WHERE {} AND (q.started_runtime->>'node' = $3 OR (q.started_runtime IS NULL AND $7))
         LIMIT 1",
        crate::nodes::ACTIVE_OFFERS,
        queued_match()
    )
});

// Time alone can open a wait, release a pin or end the warm preference.
static NEXT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT extract(epoch FROM min(at) - now())::float8
         FROM goals.runs q CROSS JOIN LATERAL (VALUES
            (q.not_before),
            (CASE WHEN $1 THEN q.state_at + interval '20 seconds' END),
            (CASE WHEN q.pin IS NOT NULL THEN coalesce(q.limit_until,q.state_at) + {PIN_HOLD} END)
         ) deadlines(at) WHERE q.state='queued' AND at > now()"
    )
});

pub(crate) enum Check {
    Ready,
    Wait(Option<Duration>),
}

pub(crate) struct Offer {
    pub machine: MachineId,
    pub tools: Vec<String>,
    pub free_gpus: Vec<u32>,
}

impl Offer {
    pub async fn check(
        &self,
        tx: &Transaction<'_>,
        availability: Availability<'_>,
    ) -> Result<Check, StoreError> {
        let live = availability.fleet.is_some();
        let skills = availability.skills;
        let build = availability.build;
        let backed_off = availability.backed_off;
        let (rows, mut placement) = candidates(tx, self.machine, None, availability).await?;
        let free = indexes(&self.free_gpus);
        let tool = node_tools::default_of(&self.tools);
        for row in rows {
            let run: Uuid = row.get(0);
            if backed_off.is_some_and(|set| set.contains(&(self.machine.0, run))) {
                continue;
            }
            if row.get("legacy_wait")
                || crate::goals::drive::task_held(tx, TaskId(row.get(1))).await?
            {
                continue;
            }
            let selected;
            let (reservation, cards) = if let Some(queue) = &mut placement {
                let Some((size, gpu)) = queue.choose(tx, &row, tool).await? else {
                    continue;
                };
                selected = gpu.map(i64::from);
                (Some(tokio_postgres::types::Json(size)), selected.as_slice())
            } else {
                (None, free.as_slice())
            };
            let run: Uuid = row.get(0);
            if tx
                .query_opt(
                    &*MATCH,
                    &[
                        &self.machine.0,
                        &self.tools,
                        &build,
                        &run,
                        &skills,
                        &cards,
                        &crate::nodes::window::takes(build),
                        &reservation,
                    ],
                )
                .await?
                .is_some()
            {
                return Ok(Check::Ready);
            }
        }
        let next: Option<f64> = tx.query_one(&*NEXT, &[&live]).await?.get(0);
        Ok(Check::Wait(
            next.and_then(|s| Duration::try_from_secs_f64(s).ok()),
        ))
    }
}
