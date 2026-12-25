//! report_guide: how a report in Korean is written (lina#69), read only when one is about to be written.

use std::future;

use serde_json::json;

use super::{Needs, Step, Tools, report};
use crate::skills;

const RULES: &str = include_str!("../../../../toolbox/skills/report-document/SKILL.md");
const PROTOCOL: &str = include_str!(
    "../../../../toolbox/skills/report-document/references/korean-protocol/protocol.md"
);

pub fn register(tools: &mut Tools, _needs: &Needs) {
    let (description, parameters) = report::definition("report_guide");
    tools.add(
        "report_guide",
        description,
        parameters,
        Step::Report,
        None,
        |_| String::new(),
        (),
        |(), _, _| future::ready(Ok(json!({"guide": guide()}))),
    );
    tools.read_only("report_guide");
}

fn guide() -> String {
    format!(
        "{}\n{}",
        skills::page_body(RULES).trim(),
        skills::page_body(PROTOCOL)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine puts a result above this in a file (`tools.artifactSpillThreshold` in `agent-runtime/lina/host.ts`),
    /// and a goal session has no tool to read that file.
    const SPILL: usize = 24 * 1024;

    #[test]
    fn the_guide_reaches_the_model_whole_with_lina_s_rules_before_kp() {
        let guide = guide();
        assert!(json!({"guide": guide}).to_string().len() < SPILL);
        let (rules, protocol) = guide.split_once("\n# Korean Protocol\n").unwrap();
        assert!(rules.starts_with("# ") && !rules.contains("disable-model-invocation"));
        assert!(protocol.contains("## 5."));
    }
}
