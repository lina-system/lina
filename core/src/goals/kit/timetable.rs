//! The timetable kit (#873): the core's rerun of the kit's proof, the pinned `timetable-lookup` check, which searches
//! the workbook a run kept again and compares.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use super::manifest;
use super::rerun::{Check, Verdict};
use crate::goals::run_skills::Folder;

/// How long the core waits for one rerun of the check.
pub const RERUN_LIMIT: Duration = Duration::from_secs(60);

/// Whether a task naming the skills `named` is a timetable lookup.
pub fn asked(named: &[String]) -> bool {
    manifest("timetable")
        .skills
        .entry
        .iter()
        .any(|entry| named.iter().any(|n| n == entry.as_str()))
}

fn check() -> Check {
    Check {
        kit: manifest("timetable"),
        driver: None,
        failed: |out| {
            out["reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| r.as_str().map_or_else(|| r.to_string(), str::to_owned))
                .collect()
        },
    }
}

/// Reruns the kit's proof on a run's uploads. A lookup that gave no answer fails, so it never proves a run.
pub async fn rerun(
    skills: &Folder,
    uploaded: BTreeMap<String, Vec<u8>>,
    limit: Duration,
) -> Verdict {
    check().rerun(skills, uploaded, limit).await
}

/// The kit's rerun proof, a script's path in the folder of one of its skills.
pub fn checker() -> &'static str {
    check().script()
}

/// How many trains a run's `timetable.json` lists.
pub fn listed(result_file: &[u8]) -> usize {
    let file: Value = serde_json::from_slice(result_file).unwrap_or(Value::Null);
    file["trains"].as_array().map_or(0, Vec::len)
}
