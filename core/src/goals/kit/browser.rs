//! The browser and computer kit (#540): its skills and prompt for a worker run, and the core's rerun of the kit's proof,
//! the pinned `browser-record` check, on the record a run uploaded. It reads no owner setting and names no browser
//! profile: a task's `needs.browser` is the only place that does.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use super::rerun::{Check, Verdict, reasons};
use super::{Kit, assemble, manifest};
use crate::goals::run_skills::{Folder, GatherError};
use crate::kits;

const ADAPTER: &str = include_str!("../../../../toolbox/kits/browser/adapter.md");

/// How long the core waits for one rerun of the check.
pub const RERUN_LIMIT: Duration = Duration::from_secs(60);

fn kit() -> &'static kits::Manifest {
    manifest("browser")
}

/// Whether a task naming the skills `named` is browser or computer work: a task other than code that names one of the
/// kit's entry skills.
pub fn asked(named: &[String]) -> bool {
    kit()
        .skills
        .entry
        .iter()
        .any(|entry| named.iter().any(|n| n == entry.as_str()))
}

/// The entry skills open the prompt, followed by the adapter page that overrides them. A named skill the manifest does
/// not give, such as another kit's entry, is refused.
pub fn browser(folder: &Folder, named: &[String]) -> Result<Kit, GatherError> {
    let (skills, mut prompt) = assemble(&kit().skills, folder, named)?;
    prompt.push_str(ADAPTER);
    Ok(Kit {
        skills,
        agents: Vec::new(),
        prompt,
    })
}

fn check() -> Check {
    Check {
        kit: kit(),
        driver: None,
        failed: reasons,
    }
}

/// Reruns the kit's proof, the pinned `browser-record` check, on a run's uploads. A failed check gives each change
/// without a receipt and each choice that does not hold, as `<what>: <why>`.
pub async fn rerun(
    skills: &Folder,
    uploaded: BTreeMap<String, Vec<u8>>,
    limit: Duration,
) -> Verdict {
    check().rerun(skills, uploaded, limit).await
}

/// The kit's rerun proof, a script's path in the folder of one of its skills: `browser-record/scripts/check.mjs`.
pub fn checker() -> &'static str {
    check().script()
}

/// How many reads, choices and changes a record that passed the check holds.
pub fn listed(record: &[u8]) -> [usize; 3] {
    let record: Value = serde_json::from_slice(record).unwrap_or(Value::Null);
    ["reads", "choices", "changes"].map(|key| record[key].as_array().map_or(0, Vec::len))
}

#[cfg(test)]
mod tests {
    use super::ADAPTER;
    use crate::goals::run_result::{Outcome, RunResult};

    #[test]
    fn the_adapter_memo_examples_pass_the_core_verification() {
        let results: Vec<Outcome> = ADAPTER
            .split("```text\n")
            .skip(1)
            .filter_map(|block| block.split_once("```").map(|(memo, _)| memo))
            .map(|memo| {
                RunResult::parse(memo)
                    .expect("the example memo parses")
                    .result
            })
            .collect();
        assert_eq!(results, [Outcome::Done, Outcome::Blocked]);
    }
}
