use super::{MachineId, Refusal};
pub(super) use crate::goals::sizing::capacity::Live;
use crate::goals::sizing::capacity::{Offer, Pressure};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::SystemTime;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CleanupPhase {
    Preparing,
    Active,
    Reclaiming,
    Reclaimed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CleanupReport {
    pub(super) run_id: Uuid,
    pub(super) claim_generation: i64,
    pub(super) phase: CleanupPhase,
    pub(super) remaining_ids: Vec<String>,
    pub(super) reclaimed_bytes: u64,
    pub(super) last_checked_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cleanup_error: Option<String>,
}

impl CleanupReport {
    pub(super) fn outcome(&self) -> crate::goals::CleanupOutcome<'_> {
        if let Some(err) = self
            .cleanup_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            crate::goals::CleanupOutcome::Failed(err)
        } else if self.phase == CleanupPhase::Reclaimed && self.remaining_ids.is_empty() {
            crate::goals::CleanupOutcome::Ok
        } else {
            crate::goals::CleanupOutcome::Pending
        }
    }
}

impl Live {
    pub(super) fn validate(&self) -> Result<(), Refusal> {
        if !self.avail_cpus.is_finite()
            || self.avail_cpus < 0.0
            || (self.pressure != Pressure::Ok
                && (self.avail_memory_mib != 0 || self.avail_cpus != 0.0))
        {
            return Err(Refusal::unprocessable(
                "invalid_live",
                "Invalid available capacity.",
            ));
        }
        Ok(())
    }
}

pub(in crate::adapters::serve) struct Reports {
    recorded_since: f64,
    current: HashMap<Uuid, (SystemTime, Option<Offer>)>,
    reclaims: HashMap<(Uuid, Uuid, i64), CleanupReport>,
    limited: HashMap<Uuid, String>,
    pub(super) idle: HashMap<Uuid, super::wait::Idle>,
    /// By name, what the machines that run no node last reported.
    pub(in crate::adapters::serve) machines:
        HashMap<String, crate::adapters::serve::machines::Report>,
}

impl Reports {
    pub(super) fn offer(
        &self,
        machine: MachineId,
        at: SystemTime,
        lease: std::time::Duration,
        poll: &super::Poll,
    ) -> Option<Offer> {
        let live = poll.live.as_ref()?;
        let healthy_since = match self.current.get(&machine.0) {
            Some((last, Some(prev)))
                if live.pressure == Pressure::Ok
                    && prev.live.pressure == Pressure::Ok
                    && at.duration_since(*last).is_ok_and(|gap| gap <= lease) =>
            {
                prev.healthy_since
            }
            _ => at,
        };
        Some(Offer {
            healthy_since,
            stable: at
                .duration_since(healthy_since)
                .is_ok_and(|d| d.as_secs() >= 30),
            live: live.clone(),
            claims: poll.claims.iter().map(|c| c.claim).collect(),
            build: poll.build.clone().unwrap_or_default(),
        })
    }

    pub(in crate::adapters::serve) fn new(hold: std::time::Duration) -> Self {
        let started = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap();
        Self {
            recorded_since: started.saturating_sub(hold).as_secs_f64(),
            current: HashMap::new(),
            reclaims: HashMap::new(),
            limited: HashMap::new(),
            idle: HashMap::new(),
            machines: HashMap::new(),
        }
    }

    pub(super) fn record(&mut self, machine: MachineId, at: SystemTime, live: Option<Offer>) {
        self.idle.remove(&machine.0);
        self.current.insert(machine.0, (at, live));
    }

    /// Keeps why the node gets no new work, for the node list and the log, until it does.
    pub(super) fn limit(&mut self, machine: MachineId, reason: Option<&str>) {
        if !self.changes(machine, reason) {
            return;
        }
        match reason {
            Some(reason) => {
                eprintln!("lina-core: node {} gets no new work: {reason}", machine.0);
                self.limited.insert(machine.0, reason.to_owned());
            }
            None => {
                self.limited.remove(&machine.0);
            }
        }
    }

    pub(super) fn changes(&self, machine: MachineId, reason: Option<&str>) -> bool {
        self.limited.get(&machine.0).map(String::as_str) != reason
    }

    /// Whether the node gets new work by the version of its last poll. Before its first poll no version is known.
    pub(super) fn takes(&self, machine: MachineId) -> bool {
        self.has_report(machine) && !self.limited.contains_key(&machine.0)
    }

    /// Stores the latest cleanup status reported by an authenticated node without touching any run result.
    pub(super) fn record_reclaims(&mut self, machine: MachineId, reports: &[CleanupReport]) {
        for report in reports {
            let key = (machine.0, report.run_id, report.claim_generation);
            if report.phase == CleanupPhase::Reclaimed
                && report.remaining_ids.is_empty()
                && report.cleanup_error.is_none()
            {
                self.reclaims.remove(&key);
            } else {
                self.reclaims.insert(key, report.clone());
            }
        }
    }

    pub(super) fn has_report(&self, machine: MachineId) -> bool {
        self.current.contains_key(&machine.0)
    }

    pub(super) fn fresh(&self, at: SystemTime, lease: std::time::Duration) -> HashMap<Uuid, Offer> {
        self.current
            .iter()
            .filter_map(|(&id, (seen, offer))| {
                (at.duration_since(*seen).ok()? <= lease / 3)
                    .then_some((id, offer.as_ref()?.clone()))
            })
            .collect()
    }

    pub(in crate::adapters::serve) fn forget(&mut self, machine: MachineId) {
        self.idle.remove(&machine.0);
        self.current.remove(&machine.0);
        self.limited.remove(&machine.0);
        self.reclaims.retain(|&(m, _, _), _| m != machine.0);
    }

    pub(in crate::adapters::serve) fn timestamps(&self) -> serde_json::Value {
        let mut times: serde_json::Value = self
            .current
            .iter()
            .map(|(id, (at, _))| {
                (
                    id.to_string(),
                    serde_json::json!(at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()),
                )
            })
            .collect();
        times["recorded_since"] = serde_json::json!(self.recorded_since);
        times["refused"] = serde_json::json!(self.limited);
        times["live"] = self
            .current
            .iter()
            .filter_map(|(id, (_, offer))| {
                Some((id.to_string(), serde_json::json!(offer.as_ref()?.live)))
            })
            .collect();
        times
    }

    pub(in crate::adapters::serve) fn contacts(&self) -> crate::nodes::Contacts {
        self.current
            .iter()
            .map(|(&id, (at, live))| (id, (*at, live.is_some())))
            .collect()
    }
}
