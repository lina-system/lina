use super::{MachineId, Refusal};
use serde::Deserialize;
use std::collections::HashMap;
use std::time::SystemTime;
use uuid::Uuid;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Pressure {
    Ok,
    Backpressure,
    Drain,
}

#[derive(Debug, Deserialize, PartialEq)]
pub(super) struct Live {
    avail_memory_mib: u64,
    avail_cpus: serde_json::Number,
    free_gpus: Vec<u32>,
    pressure: Pressure,
    build_runs: u32,
    unrealized_memory_mib: u64,
}

impl Live {
    pub(super) fn validate(&self) -> Result<(), Refusal> {
        let cpus = self.avail_cpus.as_f64();
        if cpus.is_none_or(|n| n < 0.0)
            || (self.pressure != Pressure::Ok && (self.avail_memory_mib != 0 || cpus != Some(0.0)))
        {
            return Err(Refusal::unprocessable(
                "invalid_live",
                "Invalid available capacity.",
            ));
        }
        Ok(())
    }
}

pub(in crate::serve) struct Reports {
    recorded_since: f64,
    current: HashMap<Uuid, (SystemTime, Option<Live>)>,
}

impl Reports {
    pub(in crate::serve) fn new(hold: std::time::Duration) -> Self {
        let started = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap();
        Self {
            recorded_since: started.saturating_sub(hold).as_secs_f64(),
            current: HashMap::new(),
        }
    }

    pub(super) fn record(&mut self, machine: MachineId, at: SystemTime, live: Option<Live>) {
        self.current.insert(machine.0, (at, live));
    }

    pub(in crate::serve) fn forget(&mut self, machine: MachineId) {
        self.current.remove(&machine.0);
    }

    pub(in crate::serve) fn timestamps(&self) -> serde_json::Value {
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
        times
    }

    pub(in crate::serve) fn contacts(&self) -> crate::nodes::Contacts {
        self.current
            .iter()
            .map(|(&id, (at, live))| (id, (*at, live.is_some())))
            .collect()
    }
}
