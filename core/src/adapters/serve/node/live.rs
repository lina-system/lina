use super::{MachineId, Refusal};
pub(super) use crate::goals::sizing::capacity::Live;
use crate::goals::sizing::capacity::{Offer, Pressure};
use std::collections::HashMap;
use std::time::SystemTime;
use uuid::Uuid;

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
    pub(super) idle: HashMap<Uuid, super::wait::Idle>,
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
            idle: HashMap::new(),
        }
    }

    pub(super) fn record(&mut self, machine: MachineId, at: SystemTime, live: Option<Offer>) {
        self.idle.remove(&machine.0);
        self.current.insert(machine.0, (at, live));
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
