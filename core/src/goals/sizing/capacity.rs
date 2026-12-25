use serde::{Deserialize, Serialize};

pub const WORKSPACE_MIB: u64 = 16 * 1024;

#[derive(Clone)]
pub(crate) struct Offer {
    pub healthy_since: std::time::SystemTime,
    pub stable: bool,
    pub live: Live,
    pub claims: Vec<uuid::Uuid>,
    pub build: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Pressure {
    Ok,
    Backpressure,
    Drain,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Warm {
    pub repo: String,
    pub base: String,
    pub commit: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Live {
    #[serde(default)]
    pub warm: Vec<Warm>,
    pub avail_memory_mib: u64,
    #[serde(deserialize_with = "read_cpus")]
    pub avail_cpus: f64,
    pub free_gpus: Vec<u32>,
    pub pressure: Pressure,
    pub build_runs: u32,
    pub unrealized_memory_mib: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_memory_mib: Option<u64>,
}

impl Live {
    /// Whether the core takes this report: a node under pressure must offer nothing. It refuses the whole poll otherwise.
    pub fn is_valid(&self) -> bool {
        self.avail_cpus.is_finite()
            && self.avail_cpus >= 0.0
            && (self.pressure == Pressure::Ok
                || (self.avail_memory_mib == 0 && self.avail_cpus == 0.0))
    }
}

// Untagged poll requests buffer fractional values as arbitrary-precision JSON numbers.
fn read_cpus<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    serde_json::Number::deserialize(d)?
        .as_f64()
        .ok_or_else(|| serde::de::Error::custom("invalid CPU count"))
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Reservation {
    pub memory_mib: u64,
    pub parallelism: f64,
    pub limit_mib: u64,
    pub disk_mib: u64,
}

pub fn host_share(gpu: &crate::nodes::Gpu) -> u64 {
    if gpu.vendor == Some(crate::nodes::GpuVendor::Apple) {
        0
    } else {
        gpu.memory.max(8192)
    }
}
