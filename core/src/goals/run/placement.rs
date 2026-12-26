//! Compare fresh offers inside the same transaction as the final locked claim.
use super::{
    MachineId, StoreError, TaskNeeds, Transaction, gpu_candidates_sql, machine_can_take,
    pin_allows_claim, write_grant,
};
use crate::goals::browser_profiles;
use crate::goals::sizing::{
    self,
    capacity::{Live, Offer, Pressure, Reservation, WORKSPACE_MIB, host_share},
};
use crate::nodes::{ACTIVE_OFFERS, Facts};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use tokio_postgres::{Row, types::Json};
use uuid::Uuid;

pub(crate) type Fleet = HashMap<Uuid, Offer>;

struct Node {
    stable: bool,
    facts: Facts,
    live: Live,
    active: u64,
}

impl Node {
    fn charge(&mut self, size: Reservation, gpu: Option<u32>) {
        let share = self
            .facts
            .gpus
            .iter()
            .find(|g| Some(g.index) == gpu)
            .map_or(0, host_share);
        let live = &mut self.live;
        live.avail_memory_mib = live
            .avail_memory_mib
            .saturating_sub(size.memory_mib.saturating_sub(share));
        if gpu.is_none() {
            live.avail_cpus -= size.parallelism;
        }
        live.disk_mib = live.disk_mib.map(|free| free.saturating_sub(size.disk_mib));
    }
}

pub(super) struct Queue {
    here: Uuid,
    nodes: HashMap<Uuid, Node>,
    held: HashSet<(bool, bool)>,
    eligible: HashMap<Uuid, Vec<Row>>,
    sizes: HashMap<(String, Option<u64>), Reservation>,
    backed_off: HashSet<(Uuid, Uuid)>,
}

static ELIGIBLE: LazyLock<String> = LazyLock::new(|| {
    let fit = machine_can_take(
        "f.tools",
        "f.facts",
        "f.os_only",
        "q.tool",
        "t.needs->'joined'",
    );
    let pin = pin_allows_claim("q", "t", "f.node_id");
    let write = write_grant::allows_claim_sql("t.task_id", "f.node_id", "q");
    let browser = browser_profiles::allows_claim_sql("t", "f.node_id", "f.facts");
    let gpu = gpu_candidates_sql(
        "f",
        "t.needs->'joined'",
        "ARRAY(SELECT jsonb_array_elements_text($2::jsonb->f.node_id::text)::bigint)",
        "q",
    );
    format!(
        "SELECT f.node_id, ARRAY({gpu}) AS gpus, q.run_id,
        ($3::jsonb->f.node_id::text) @> jsonb_build_array(
          jsonb_build_object('repo',t.repo,'base',COALESCE(t.base,'HEAD'))) OR
        EXISTS (SELECT FROM goals.runs old JOIN goals.tasks prior USING(task_id)
          WHERE old.node_id=f.node_id AND old.started_runtime IS NOT NULL AND
          (prior.task_id=t.task_id OR (prior.repo=t.repo AND prior.base IS NOT DISTINCT FROM t.base
           AND old.state_at > now()-interval '24 hours'))) AS warm
        FROM goals.runs q JOIN goals.tasks t USING(task_id), {ACTIVE_OFFERS} f
        WHERE q.run_id=ANY($1) AND $2::jsonb ? f.node_id::text AND {fit} AND {pin} AND {write} AND {browser}"
    )
});

impl Queue {
    pub(super) async fn new(
        tx: &Transaction<'_>,
        here: MachineId,
        fleet: &Fleet,
        candidates: &[Row],
        backed_off: Option<&HashSet<(Uuid, Uuid)>>,
    ) -> Result<Self, StoreError> {
        let ids: Vec<_> = fleet
            .iter()
            .filter(|(_, o)| o.build == fleet[&here.0].build)
            .map(|(id, _)| *id)
            .collect();
        let rows = tx
            .query(
                &format!(
                    "SELECT f.node_id,f.facts,r.claim,r.gpu,r.reservation,r.run_id
            FROM {ACTIVE_OFFERS} f LEFT JOIN goals.runs r ON r.node_id=f.node_id
              AND (r.state='running' OR r.exit_claim_hash IS NOT NULL)
            WHERE f.node_id=ANY($1)"
                ),
                &[&ids],
            )
            .await?;
        let mut nodes = HashMap::new();
        for row in rows {
            let id: Uuid = row.get(0);
            let report = &fleet[&id];
            let node = nodes.entry(id).or_insert_with(|| Node {
                stable: report.stable,
                facts: row.get::<_, Json<Facts>>(1).0,
                live: report.live.clone(),
                active: 0,
            });
            if row.get::<_, Option<Uuid>>(5).is_none() {
                continue;
            }
            node.active += 1;
            let gpu = row
                .get::<_, Option<i64>>(3)
                .and_then(|g| u32::try_from(g).ok());
            node.live.free_gpus.retain(|g| Some(*g) != gpu);
            // A lost response leaves a reservation on the core but no local
            // charge. Once acknowledged the node's bounds already include it.
            if row
                .get::<_, Option<Uuid>>(2)
                .is_some_and(|claim| report.claims.contains(&claim))
            {
                continue;
            }
            let Some(Json(size)) = row.get::<_, Option<Json<Reservation>>>(4) else {
                node.live.pressure = Pressure::Backpressure;
                continue;
            };
            node.charge(size, gpu);
        }
        let free: serde_json::Value = nodes
            .iter()
            .map(|(id, node)| (id.to_string(), serde_json::json!(node.live.free_gpus)))
            .collect();
        let generations: serde_json::Value = nodes
            .iter()
            .map(|(id, node)| (id.to_string(), serde_json::json!(node.live.warm)))
            .collect();
        let runs: Vec<Uuid> = candidates.iter().map(|r| r.get("run_id")).collect();
        let mut eligible = HashMap::<Uuid, Vec<Row>>::new();
        for row in tx.query(&*ELIGIBLE, &[&runs, &free, &generations]).await? {
            eligible.entry(row.get("run_id")).or_default().push(row);
        }
        Ok(Self {
            eligible,
            sizes: HashMap::new(),
            here: here.0,
            nodes,
            held: HashSet::new(),
            backed_off: backed_off.cloned().unwrap_or_default(),
        })
    }

    pub(super) async fn choose(
        &mut self,
        tx: &Transaction<'_>,
        candidate: &Row,
        default: Option<&str>,
    ) -> Result<Option<(Reservation, Option<u32>)>, StoreError> {
        let needs = candidate.get::<_, Json<TaskNeeds>>("needs").0;
        let gpu = needs.joined.gpu_memory.is_some() || needs.joined.gpu_vendor.is_some();
        let tier = (candidate.get::<_, bool>("ops"), gpu);
        if self.held.contains(&tier) {
            return Ok(None);
        }
        let tool = candidate
            .get::<_, Option<&str>>("tool")
            .or(default)
            .unwrap_or_default();
        let script =
            crate::goals::shell_script(candidate.get("task_brief"), candidate.get("brief"));
        let class = sizing::class_of(tool, script);
        let key = (class, needs.joined.memory);
        let size = match self.sizes.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let estimate = sizing::estimate(tx, &entry.key().0, &needs).await?;
                let memory_mib = estimate.memory_mib.unwrap_or(4096);
                *entry.insert(Reservation {
                    memory_mib,
                    parallelism: estimate.parallelism,
                    limit_mib: memory_mib.saturating_mul(2).max(4096),
                    disk_mib: WORKSPACE_MIB,
                })
            }
        };
        let run: Uuid = candidate.get("run_id");
        let aged: bool = candidate.get("aged");
        let former: Option<Uuid> = candidate.get("requeue_from");
        let repeated = candidate.get::<_, i32>("requeue_count") >= 2;
        let mut best = None;
        let mut wait_warm = false;
        for row in self.eligible.remove(&run).unwrap_or_default() {
            let id: Uuid = row.get(0);
            if self.backed_off.contains(&(id, run)) {
                continue;
            }
            let node = &self.nodes[&id];
            let live = &node.live;
            if live.pressure != Pressure::Ok
                || (repeated && !node.stable)
                || live.disk_mib.is_none_or(|disk| disk < size.disk_mib)
            {
                continue;
            }
            // SQL orders by card size then index. The first zero shortfall wins.
            // If none fit, use the smallest shortfall for the warm wait decision.
            let shortfall = size.memory_mib.saturating_sub(live.avail_memory_mib);
            let card = row
                .get::<_, Vec<i64>>("gpus")
                .into_iter()
                .filter_map(|idx| node.facts.gpus.iter().find(|g| i64::from(g.index) == idx))
                .filter(|g| live.free_gpus.contains(&g.index))
                .min_by_key(|g| shortfall.saturating_sub(host_share(g)));
            if gpu && card.is_none() {
                continue;
            }
            let needed = size.memory_mib.saturating_sub(card.map_or(0, host_share));
            let warm = row.get::<_, bool>("warm") && Some(id) != former;
            let idle = live.idle_memory_mib.unwrap_or(node.facts.memory);
            if live.avail_memory_mib < needed
                || (!gpu && live.avail_cpus <= 0.0)
                || live.cap.is_some_and(|cap| node.active >= u64::from(cap))
            {
                if needed <= idle && (node.active > 0 || live.build_runs > 0) {
                    if id == self.here && aged {
                        self.held.insert(tier);
                    }
                    wait_warm |= warm && !aged;
                }
                continue;
            }
            let memory = (live.avail_memory_mib - needed) as f64 / idle.max(1) as f64;
            let cpu = (live.avail_cpus - if gpu { 0.0 } else { size.parallelism }).max(0.0)
                / f64::from(node.facts.cpus.max(1));
            let score = (
                Some(id) != former,
                warm,
                gpu || node.facts.gpus.is_empty(),
                memory.min(cpu),
                memory + cpu,
                id == self.here,
                id,
                card.map(|g| g.index),
            );
            if best.is_none_or(|prior| score > prior) {
                best = Some(score);
            }
        }
        let Some((_, warm, _, _, _, here, id, card)) = best else {
            return Ok(None);
        };
        if wait_warm && !warm {
            return Ok(None);
        }
        if here {
            return Ok(Some((size, card)));
        }
        // Only within this scan: leaving one run for a better peer must not
        // leave the entire backlog for that same unchanging report.
        if let Some(peer) = self.nodes.get_mut(&id) {
            peer.active += 1;
            peer.live.free_gpus.retain(|g| Some(*g) != card);
            peer.charge(size, card);
        }
        Ok(None)
    }
}
