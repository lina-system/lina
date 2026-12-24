//! The operations kit (#1236): its skills and prompt for a worker run, the owner's config, and the core's rerun of the
//! kit's proof, the pinned `operations-health` check, on the health files a run uploaded.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::sync::LazyLock;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::rerun::{Check, Verdict};
use super::{Kit, assemble, manifest};
use crate::goals::run_skills::{Folder, GatherError};
use crate::kits::{self, Name};

const SAMPLE: &str = include_str!("../../../../toolbox/kits/operations/config.sample.yaml");

/// How long the core waits for one rerun of the check.
pub const RERUN_LIMIT: Duration = Duration::from_secs(60);

fn kit() -> &'static kits::Manifest {
    manifest("operations")
}

/// Whether a task naming the skills `named` is operations work: a task other than code that names the kit's entry
/// skill.
pub fn asked(named: &[String]) -> bool {
    kit()
        .skills
        .entry
        .iter()
        .any(|entry| named.iter().any(|n| n == entry.as_str()))
}

/// The entry skill opens the prompt, followed by the owner's machines, services and recovery limit. A named skill the
/// manifest does not give, such as another kit's entry, is refused.
pub fn operations(folder: &Folder, named: &[String], config: &Config) -> Result<Kit, GatherError> {
    let (skills, mut prompt) = assemble(&kit().skills, folder, named)?;
    if !config.machines.is_empty() {
        let machines: Vec<&str> = config.machines.iter().map(Name::as_str).collect();
        let _ = writeln!(prompt, "The owner's machines: {}", machines.join(", "));
    }
    if !config.services.is_empty() {
        prompt.push_str("The owner's services, each with the health check that shows it is up:\n");
        for service in &config.services {
            let _ = writeln!(
                prompt,
                "- {} on {}, checked by {}",
                service.name.as_str(),
                service.machine.as_str(),
                service.check.as_str()
            );
        }
    }
    let _ = writeln!(
        prompt,
        "The owner's recover_within_seconds: {}",
        config.thresholds.recover_within_seconds
    );
    Ok(Kit {
        skills,
        agents: Vec::new(),
        prompt,
    })
}

/// The line after the owner's config that names the write the person allowed this run, which the entry skill has the run
/// check right before a change. Only the claim knows it.
pub(crate) fn allowed_write(write: Option<&str>) -> String {
    format!(
        "The path the person allowed this run to write: {}\n",
        write.unwrap_or("none")
    )
}

/// The owner's config, in the shape of `toolbox/kits/operations/config.sample.yaml`. It chooses only within the
/// manifest: every key is known, so a config that adds a host, paid tool, secret name or permission does not parse.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Declared")]
pub struct Config {
    pub machines: Vec<Name>,
    /// Each on one of `machines`, and each name once.
    pub services: Vec<Service>,
    pub thresholds: Thresholds,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: Name,
    pub machine: Name,
    /// The health check that shows the service is up, by the name the health files use.
    pub check: Name,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thresholds {
    /// How long a run watches a changed service come back before it rolls the change back.
    pub recover_within_seconds: NonZeroU32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    machines: Vec<Name>,
    services: Vec<Service>,
    thresholds: Thresholds,
}

impl TryFrom<Declared> for Config {
    type Error = String;

    fn try_from(declared: Declared) -> Result<Self, String> {
        let mut names = BTreeSet::new();
        for service in &declared.services {
            if !declared.machines.contains(&service.machine) {
                return Err(format!(
                    "the service {} is on {}, which machines does not name",
                    service.name.as_str(),
                    service.machine.as_str()
                ));
            }
            if !names.insert(service.name.as_str()) {
                return Err(format!(
                    "the service {} is named twice",
                    service.name.as_str()
                ));
            }
        }
        Ok(Config {
            machines: declared.machines,
            services: declared.services,
            thresholds: declared.thresholds,
        })
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, serde_norway::Error> {
        serde_norway::from_str(text)
    }

    /// Reads the owner's operations kit config from `public.settings`. Returns the sample when unset.
    pub fn from_settings(settings: &Value) -> Result<Config, serde_json::Error> {
        match settings.pointer("/kits/operations") {
            None | Some(Value::Null) => Ok(Config::sample().clone()),
            Some(value) => serde_json::from_value(value.clone()),
        }
    }

    /// The sample config the kit ships, which a run is given until the owner keeps one in core storage.
    pub fn sample() -> &'static Config {
        static SAMPLE_CONFIG: LazyLock<Config> = LazyLock::new(|| {
            Config::parse(SAMPLE)
                .expect("toolbox/kits/operations/config.sample.yaml is compiled in and checked by the kit tests")
        });
        &SAMPLE_CONFIG
    }
}

fn check() -> Check {
    Check {
        kit: kit(),
        driver: None,
        failed: unhealthy,
    }
}

/// Reruns the kit's proof, the pinned `operations-health` check, on a run's uploads. A failed check gives each health
/// check unhealthy after the change, as `<service>/<check>: ...`, and the rollback when the run rolled back.
pub async fn rerun(
    skills: &Folder,
    uploaded: BTreeMap<String, Vec<u8>>,
    limit: Duration,
) -> Verdict {
    check().rerun(skills, uploaded, limit).await
}

/// The kit's rerun proof, a script's path in the folder of one of its skills: `operations-health/scripts/check.mjs`.
pub fn checker() -> &'static str {
    check().script()
}

/// How many services and health checks a run's `health-after.json` lists. The check refuses a file it cannot parse,
/// that lists a pair twice, or whose pairs differ from `health-before.json`, so after a pass these are the services
/// and checks it found healthy after the change. The check reads the file as text, which drops a leading byte order
/// mark.
pub fn listed(health_file: &[u8]) -> (usize, usize) {
    let text = health_file
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(health_file);
    let file: Value = serde_json::from_slice(text).unwrap_or(Value::Null);
    let checks = file["checks"].as_array().map_or(&[][..], Vec::as_slice);
    let services: BTreeSet<String> = checks.iter().map(|c| c["service"].to_string()).collect();
    (services.len(), checks.len())
}

fn unhealthy(out: &Value) -> Vec<String> {
    out["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|reason| {
            reason
                .as_str()
                .map_or_else(|| reason.to_string(), str::to_owned)
        })
        .collect()
}
