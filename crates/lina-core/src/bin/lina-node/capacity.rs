use super::{Facts, disk, try_lock};
use lina_core::goals::sizing::capacity::{Live, Pressure, Reservation, WORKSPACE_MIB, host_share};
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
    fn disk(&self, charges: &[Charge]) -> io::Result<(disk::UnlockOnDrop, u64)>;
}

pub struct WorkVolume<'a> {
    pub folder: &'a Path,
    pub limit: u64,
    pub floor: u64,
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

    fn disk(&self, charges: &[Charge]) -> io::Result<(disk::UnlockOnDrop, u64)> {
        let gate = disk::gate(self.folder)?;
        if !try_lock(&gate)? {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let gate = disk::UnlockOnDrop(gate);
        let downloads = disk::downloads(self.folder)?;
        // Fetch releases the gate while streaming bytes already admitted by its sweep.
        // Never wait here: the downloader needs the gate again to publish the file.
        if !try_lock(&downloads)? {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let _downloads = disk::UnlockOnDrop(downloads);
        let tasks = self.folder.join("tasks");
        let mut reserved = Vec::with_capacity(charges.len());
        let mut pending = 0u64;
        for charge in charges {
            let path = tasks.join(charge.task.to_string());
            let growth = disk::size(&path)?.saturating_sub(charge.baseline);
            pending = pending.saturating_add(
                charge
                    .size
                    .disk_mib
                    .saturating_mul(MIB)
                    .saturating_sub(growth),
            );
            reserved.push(path);
        }
        // Sweep before advertising space. Don't evict caches for an offer
        // that could never fit, even with an empty managed folder.
        let target = pending.saturating_add(WORKSPACE_MIB * MIB);
        let volume_free = || -> io::Result<u64> {
            let volume = rustix::fs::statvfs(&tasks)?;
            Ok(volume.f_bavail.saturating_mul(volume.f_frsize))
        };
        let floor = self.floor.saturating_mul(MIB);
        let shortfall = floor.saturating_add(target).saturating_sub(volume_free()?);
        let used = disk::sweep_usage(
            self.folder,
            |used| {
                if target > self.limit || shortfall > used {
                    return self.limit;
                }
                (self.limit - target).min(used - shortfall)
            },
            true,
            &reserved,
        )?;
        // Sparse files and separate mounts can free fewer blocks than their logical size.
        let physical = volume_free()?.saturating_sub(floor);
        let free = physical
            .min(self.limit.saturating_sub(used))
            .saturating_sub(pending);
        Ok((gate, free / MIB))
    }
}

impl Policy {
    pub fn report(&self, host: &impl Host, facts: &Facts, charges: &[Charge]) -> Live {
        let available = host.available();
        let disk = host
            .disk(charges)
            .map(|(_, free)| free)
            .unwrap_or_else(|err| {
                eprintln!("lina-node: cannot measure work volume: {err}");
                0
            });
        let mut budget = facts
            .memory
            .saturating_sub(self.host_mib)
            .saturating_sub(self.extra_mib)
            .saturating_sub(self.role_mib);
        let mut cpus = f64::from(
            facts
                .cpus
                .saturating_sub(self.host_cpus.min(facts.cpus.saturating_sub(1))),
        );
        for gpu in &facts.gpus {
            budget = budget.saturating_sub(host_share(gpu));
            cpus -= 4.0;
        }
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
            && disk > 0
            && self.cap.is_none_or(|cap| charges.len() < cap as usize);
        Live {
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
            disk_mib: Some(disk),
            cap: self.cap,
            idle_memory_mib: Some(idle),
        }
    }
}

#[cfg(test)]
mod tests;
