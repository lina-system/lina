//! The real core pump drives the real engine (`lina-engine lina`, built from `engine/`) through a turn against a
//! scripted model (lina#100). `engine_wire.rs` proves the core against a stand-in engine and the engine's own tests
//! prove the engine against a recorder; this is where the two meet.
//!
//! The ordinary Rust lane does not build the engine, so these tests are ignored there. The `Engine contract` job
//! builds it and runs them with `--ignored`, with `LINA_ENGINE` set to the binary.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lina_core::wire::frame::{Model, Open, Outcome, Tool, When};
use lina_core::wire::pump::{Handle, Launch, Report, start};
use lina_core::wire::session::Event;
use lina_mock_magpie::{Magpie, Reply};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

/// Odd bytes on purpose: a tab, trailing spaces, non-ASCII and no final newline must reach the model unchanged.
const PROMPT: &str = "Be brief.  \n\tIndented ünï ✓ line   \nNo final newline";

/// A hang fails the test instead of blocking the run. Starting the engine alone can take several seconds.
async fn bounded<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(120), work)
        .await
        .expect("the test hung")
}

fn session(name: &str, magpie: &Magpie) -> (Handle, UnboundedReceiver<Report>, Duration) {
    let engine = std::env::var_os("LINA_ENGINE")
        .expect("LINA_ENGINE names the lina-engine binary built from engine/");
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-contract-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut launch = Launch::new(engine.into(), dir.clone(), dir.join("home"));
    launch.args = vec!["lina".into()];
    let stop_time = launch.stop_time;
    let open = Open {
        system_prompt: PROMPT.to_owned(),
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
            id: "scripted".to_owned(),
            api: "openai-completions".to_owned(),
            base_url: magpie.base_url(),
            api_key: Some("invented-key".to_owned()),
            context_window: 32_000,
            max_output: 4096,
            reasoning: false,
        }],
        model: "scripted".to_owned(),
    };
    let (handle, reports) = start(open, launch).unwrap();
    (handle, reports, stop_time)
}

async fn event(reports: &mut UnboundedReceiver<Report>) -> Event {
    match reports.recv().await.expect("the session reports its end") {
        Report::Event(event) => event,
        Report::End(end) => panic!("the session ended: {}", end.name()),
    }
}

/// The events up to and including the next `Settled`.
async fn until_settled(reports: &mut UnboundedReceiver<Report>) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        let next = event(reports).await;
        let done = matches!(next, Event::Settled(_));
        events.push(next);
        if done {
            return events;
        }
    }
}

/// What the model was sent as the text of this message: a plain string, or a list of text parts.
fn text_of(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        parts => parts
            .as_array()
            .unwrap()
            .iter()
            .map(|part| part["text"].as_str().unwrap())
            .collect(),
    }
}

fn usage() -> Value {
    json!({"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14})
}

#[tokio::test]
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
async fn a_turn_with_a_host_tool_crosses_the_real_engine() {
    bounded(async {
        let magpie = Magpie::start(vec![
            Reply::Asked(
                vec![(
                    "call_1".to_owned(),
                    "search".to_owned(),
                    json!({"query": "build status"}),
                )],
                usage(),
            ),
            Reply::Stream(
                vec!["The build ".to_owned(), "passed.".to_owned()],
                Some(usage()),
            ),
        ]);
        let (handle, mut reports, _) = session("turn", &magpie);

        handle.say("Is the build green?", When::Now);
        let mut events = Vec::new();
        let call = loop {
            match event(&mut reports).await {
                Event::ToolCall(call) => break call,
                other => events.push(other),
            }
        };
        assert_eq!(call.tool, "search");
        assert_eq!(call.arguments["query"], "build status");
        handle.tool_result(call.id.clone(), "The last build passed.", false);
        events.extend(until_settled(&mut reports).await);

        assert!(events.iter().any(|event| matches!(event, Event::Line(_))));
        let pieces: String = events
            .iter()
            .filter_map(|event| match event {
                Event::Piece(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(pieces, "The build passed.");
        assert!(events.iter().any(|event| matches!(event, Event::Usage(_))));
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Completed)));

        let requests = magpie.requests();
        assert_eq!(requests.len(), 2);
        let first = requests[0].body["messages"].as_array().unwrap();
        assert_eq!(first[0]["role"], "system");
        assert_eq!(text_of(&first[0]), PROMPT);
        let second = requests[1].body["messages"].as_array().unwrap();
        let result = second.last().unwrap();
        assert_eq!(result["role"], "tool");
        assert_eq!(text_of(result), "The last build passed.");

        // The engine's binary unpacks its add-on on its first start: into its own home, not the user's.
        let natives =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-contract-turn/home/natives");
        assert!(natives.is_dir(), "{} is missing", natives.display());

        drop(handle);
        loop {
            if let Report::End(end) = reports.recv().await.expect("the session reports its end") {
                assert_eq!(end.name(), "closed");
                break;
            }
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
async fn a_stop_ends_a_turn_that_does_not_end_and_the_next_say_runs() {
    bounded(async {
        // The first answer starts and never finishes: only a stop ends the turn.
        let magpie = Magpie::start(vec![
            Reply::Hold(vec!["working".to_owned()]),
            Reply::Stream(vec!["Done.".to_owned()], Some(usage())),
        ]);
        let (handle, mut reports, stop_time) = session("stop", &magpie);

        handle.say("take your time", When::Now);
        while !matches!(event(&mut reports).await, Event::Piece(_)) {}
        let stopped = Instant::now();
        handle.stop();
        let events = until_settled(&mut reports).await;
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Stopped)));
        assert!(stopped.elapsed() < stop_time);

        handle.say("again", When::Now);
        let events = until_settled(&mut reports).await;
        assert!(events.contains(&Event::Piece("Done.".to_owned())));
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Completed)));
    })
    .await;
}
