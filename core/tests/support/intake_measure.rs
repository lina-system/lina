//! A candidate measured by the offline evaluation and recorded for live intake, the way an operator does it (lina#1247).

use lina_core::intake::{IntakeConfig, Source, eval};
use lina_core::store::AgentId;
use lina_mock_magpie::{Magpie as MockMagpie, Reply};
use serde_json::json;
use uuid::Uuid;

use crate::support::Database;

/// How the candidate did against the rules on the labelled item.
#[derive(Clone, Copy, Debug)]
pub enum Against {
    Win,
    Tie,
    Loss,
}

/// Measures `model` on one item of `source` that no rule places, and records the report with `lina-core intake record`.
pub async fn measure(db: &Database, source: Source, model: &str, against: Against) {
    // The rules leave the item at `pass`, so the label and the candidate's answer decide who is right.
    let (label, answer) = match against {
        Against::Win => ("idea", "idea"),
        Against::Tie => ("idea", "aside"),
        Against::Loss => ("pass", "idea"),
    };
    let sample = json!({
        "id": "measured",
        "source": source,
        "text": "The quarterly figures look different",
        "expected": {"route": label}
    });
    let items = eval::parse_sample(&sample.to_string()).unwrap();
    let mock = MockMagpie::answering(move |_| {
        Reply::Stream(
            vec![json!({"route": answer, "reason": "measured"}).to_string()],
            None,
        )
    });
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-key").unwrap();
    let config = IntakeConfig::default();
    let opts = eval::EvaluateOptions {
        sample_path: None,
        config: &config,
        reasoning_effort: &config.reasoning_effort,
        eval_agent: &AgentId::new(eval::DEFAULT_EVAL_AGENT),
    };
    let output = eval::evaluate(&items, Some(&gateway), &[model.to_owned()], &opts).await;
    let dir = std::env::temp_dir().join(format!("lina-intake-measure-{}", Uuid::new_v4()));
    eval::write_outputs(&dir, &output).unwrap();
    db.lina_core(&[
        "intake",
        "record",
        dir.join("report.json").to_str().unwrap(),
    ]);
    std::fs::remove_dir_all(&dir).unwrap();
}
