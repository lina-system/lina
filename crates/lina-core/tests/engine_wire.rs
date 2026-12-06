//! The core's side of the engine boundary (docs/core/engine.md, lina#100): the frames of the contract, one turn across
//! a real pipe to a stand-in engine, and every way a session ends.

use std::fs;

use std::time::Duration;

use lina_core::wire::frame::{
    FromEngine, Model, Open, Outcome, ToEngine, Tool, Verdict, When, decode,
};
use serde_json::{Value, json};

/// The lines of the two `json` blocks of the contract: the engine's, then the core's.
fn doc_examples() -> (Vec<String>, Vec<String>) {
    let doc = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/core/engine.md"
    ))
    .unwrap();
    let mut blocks = doc
        .split("```json\n")
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap().lines().map(str::to_owned));
    let engine = blocks.next().unwrap().collect();
    let core = blocks.next().unwrap().collect();
    assert!(blocks.next().is_none(), "the doc has two json blocks");
    (engine, core)
}

/// What the doc's core lines say, built as the core builds them.
fn core_frame(kind: &str) -> ToEngine {
    match kind {
        "open" => ToEngine::Open {
            version: 1,
            open: Open {
                system_prompt: "You are the build helper.".to_owned(),
                tools: vec![Tool {
                    name: "search".to_owned(),
                    description: "Searches the notes.".to_owned(),
                    parameters: json!({
                        "type": "object",
                        "properties": {"query": {"type": "string"}},
                        "required": ["query"],
                    }),
                }],
                models: vec![Model {
                    id: "example-large".to_owned(),
                    api: "openai-completions".to_owned(),
                    base_url: "http://127.0.0.1:4000/v1".to_owned(),
                    api_key: Some("invented-key".to_owned()),
                    context_window: 200_000,
                    max_output: 8192,
                    reasoning: true,
                }],
                model: "example-large".to_owned(),
            },
        },
        "say" => ToEngine::Say {
            text: "Is the build green?".to_owned(),
            when: When::Now,
        },
        "stop" => ToEngine::Stop,
        "tool_result" => ToEngine::ToolResult {
            id: "c1".to_owned(),
            text: "The last build passed.".to_owned(),
            is_error: false,
        },
        "verdict" => ToEngine::Verdict {
            id: "a1".to_owned(),
            verdict: Verdict::Block {
                reason: "The folder holds the release.".to_owned(),
            },
        },
        other => panic!("the doc has a core frame {other} the test does not build"),
    }
}

fn kind_of(frame: &FromEngine) -> &'static str {
    match frame {
        FromEngine::Hello { .. } => "hello",
        FromEngine::Line { .. } => "line",
        FromEngine::ToolCall(_) => "tool_call",
        FromEngine::Ask(_) => "ask",
        FromEngine::Piece { .. } => "piece",
        FromEngine::Usage(_) => "usage",
        FromEngine::Read(_) => "read",
        FromEngine::Settled(_) => "settled",
        FromEngine::Error { .. } => "error",
    }
}

#[test]
fn the_doc_examples_are_the_frames() {
    let (engine, core) = doc_examples();
    assert_eq!(engine.len(), 9);
    for line in &engine {
        let kind = serde_json::from_str::<Value>(line).unwrap()["type"]
            .as_str()
            .unwrap()
            .to_owned();
        let frame = decode(line.as_bytes()).unwrap_or_else(|broken| panic!("{line}: {broken}"));
        assert_eq!(kind_of(&frame), kind);
        if let FromEngine::Settled(outcome) = frame {
            assert_eq!(
                outcome,
                Outcome::RateLimited {
                    message: "429 slow down".to_owned(),
                    retry_after: Some(Duration::from_secs(120)),
                }
            );
        }
    }
    assert_eq!(core.len(), 5);
    for line in &core {
        let wanted: Value = serde_json::from_str(line).unwrap();
        let built = serde_json::to_value(core_frame(wanted["type"].as_str().unwrap())).unwrap();
        assert_eq!(built, wanted);
    }
}

