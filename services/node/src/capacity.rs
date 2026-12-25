use super::{Facts, disk};
use lina_core::goals::contract::sizing::capacity::{
    Live, Pressure, Reservation, WORKSPACE_MIB, host_share,
};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

const MIB: u64 = 1 << 20;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Policy {
    pub cap: Option<u32>,
    pub host_mib: u64,
    #[serde(default, rename = "extra_reserve_mib", alias = "extra_mib")]
    pub extra_mib: u64,
    pub role_mib: u64,
    pub host_cpus: u32,
    pub floor_mib: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            cap: None,
            host_mib: 2048,
            extra_mib: 0,
            role_mib: 0,
            host_cpus: 2,
            floor_mib: 20480,
        }
    }
}

#[derive(Clone)]
pub struct Charge {
    pub task: Uuid,
    pub baseline: u64,
    pub size: Reservation,
    pub gpu: Option<u32>,
    pub samples: Arc<OnceLock<File>>,
}

pub trait Host {
    fn available(&self) -> Option<u64>;
    fn disk(&self, charges: &[Charge]) -> io::Result<(disk::Held, u64)>;
}

pub struct WorkVolume<'a> {
    pub folder: &'a Path,
    pub limit: u64,
    pub floor: u64,
}

impl WorkVolume<'_> {
    fn disk_with(
        &self,
        charges: &[Charge],
        volume_free: impl Fn() -> io::Result<u64>,
    ) -> io::Result<(disk::Held, u64)> {
        const BY: &str = "disk capacity check";
        let gate = disk::Lock::Gate.try_hold(self.folder, BY)??;
        // Fetch releases the gate while streaming bytes already admitted by its sweep.
        // Never wait here: the downloader needs the gate again to publish the file.
        let _downloads = disk::Lock::Downloads.try_hold(self.folder, BY)??;
        let mut budget =
            disk::Budget::load(self.folder, self.limit, self.floor.saturating_mul(MIB))?;
        for charge in charges {
            budget.reserve(
                charge.task,
                charge.baseline,
                charge.size.disk_mib.saturating_mul(MIB),
            )?;
        }
        let free = budget.workspace_with(WORKSPACE_MIB * MIB, volume_free)?;
        Ok((gate, free / MIB))
    }
}

impl Host for WorkVolume<'_> {
    #[cfg(not(target_os = "macos"))]
    fn available(&self) -> Option<u64> {
        let mem = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb = mem
            .lines()
            .find_map(|line| line.strip_prefix("MemAvailable:"))?;
        Some(kb.split_whitespace().next()?.parse::<u64>().ok()? / 1024)
    }

    #[cfg(target_os = "macos")]
    fn available(&self) -> Option<u64> {
        let out = std::process::Command::new("/usr/bin/vm_stat")
            .output()
            .ok()?;
        let text = std::str::from_utf8(&out.stdout).ok()?;
        let page = text
            .split_once("page size of ")?
            .1
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?;
        let pages = |label| {
            text.lines()
                .find_map(|line| line.strip_prefix(label))?
                .trim()
                .trim_end_matches('.')
                .parse::<u64>()
                .ok()
        };
        Some(
            (pages("Pages free:")? + pages("Pages inactive:")? + pages("Pages speculative:")?)
                * page
                / MIB,
        )
    }

    fn disk(&self, charges: &[Charge]) -> io::Result<(disk::Held, u64)> {
        let tasks = self.folder.join("tasks");
        self.disk_with(charges, || disk::free(&tasks))
    }
}

impl Policy {
    #[cfg(test)]
    pub fn report(&self, host: &impl Host, facts: &Facts, charges: &[Charge]) -> Live {
        self.measured(host, facts, charges, host.available())
    }

    pub fn measured(
        &self,
        host: &impl Host,
        facts: &Facts,
        charges: &[Charge],
        available: Option<u64>,
    ) -> Live {
        let disk = host
            .disk(charges)
            .map(|(_, free)| free)
            .inspect_err(|err| eprintln!("lina-node: cannot measure work volume: {err}"))
            .ok();
        let mut budget = facts
            .memory
            .saturating_sub(self.host_mib)
            .saturating_sub(self.role_mib);
        let mut reserved_cpus = self.host_cpus;
        for gpu in &facts.gpus {
            budget = budget.saturating_sub(host_share(gpu));
            reserved_cpus = reserved_cpus.saturating_add(4);
        }
        budget = budget.saturating_sub(self.extra_mib);
        // Only running builds may consume the last CPU.
        let reserved_cpus = reserved_cpus.min(facts.cpus.saturating_sub(1));
        let mut cpus = f64::from(facts.cpus - reserved_cpus);
        let idle = budget;
        let mut unrealized = 0u64;
        let mut builds = 0;
        for charge in charges {
            let gpu = facts.gpus.iter().find(|g| Some(g.index) == charge.gpu);
            if gpu.is_none() {
                builds += 1;
                cpus -= charge.size.parallelism;
            }
            let memory = charge
                .size
                .memory_mib
                .saturating_sub(gpu.map_or(0, host_share));
            budget = budget.saturating_sub(memory);
            let peak = charge
                .samples
                .get()
                .and_then(crate::measure::peak_mib)
                .unwrap_or_default();
            unrealized = unrealized.saturating_add(memory.saturating_sub(peak));
        }
        let live = available
            .unwrap_or_default()
            .saturating_sub(self.host_mib)
            .saturating_sub(unrealized);
        let open = available.is_some()
            && disk.is_some_and(|free| free > 0)
            && self.cap.is_none_or(|cap| charges.len() < cap as usize);
        Live {
            warm: Vec::new(),
            avail_memory_mib: if open { budget.min(live) } else { 0 },
            avail_cpus: if open { cpus.max(0.0) } else { 0.0 },
            pressure: if open {
                Pressure::Ok
            } else {
                Pressure::Backpressure
            },
            build_runs: builds,
            free_gpus: Vec::new(),
            unrealized_memory_mib: unrealized,
            disk_mib: disk,
            cap: self.cap,
            idle_memory_mib: Some(idle),
        }
    }
}

#[cfg(test)]
mod tests;
