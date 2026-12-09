//! The core's side of the engine boundary (docs/core/engine.md, lina#100): the frames of the contract, one turn across
//! a real pipe to a stand-in engine, and every way a session ends.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::wire::frame::{
    CommandEnv, Effort, FromEngine, McpServer, Model, Open, Outcome, Tier, ToEngine, Tool,
    Transport, Verdict, When, decode,
};
use lina_core::wire::pump::{Handle, Launch, Report, start};
use lina_core::wire::session::Event;
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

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
                    images: true,
                }],
                model: "example-large".to_owned(),
                effort: Effort::Medium,
                session: "0f8b2c4e-6a1d-4e2b-9c3f-5d7a8e1b2c4d".to_owned(),
                mcp_servers: vec![
                    McpServer {
                        name: "notes".to_owned(),
                        transport: Transport::Stdio {
                            command: "notes-mcp".to_owned(),
                            args: vec!["--read-only".to_owned()],
                            env: BTreeMap::from([(
                                "NOTES_DIR".to_owned(),
                                "/srv/notes".to_owned(),
                            )]),
                        },
                        timeout_ms: Some(10_000),
                    },
                    McpServer {
                        name: "tracker".to_owned(),
                        transport: Transport::Http {
                            url: "http://127.0.0.1:4100/mcp".to_owned(),
                            headers: BTreeMap::from([(
                                "Authorization".to_owned(),
                                "Bearer invented-key".to_owned(),
                            )]),
                        },
                        timeout_ms: None,
                    },
                ],
                tool_limit: 60,
                env: CommandEnv(BTreeMap::from([(
                    "DEPLOY_TOKEN".to_owned(),
                    "invented-token".to_owned(),
                )])),
                ended_lines: 12,
            },
        },
        "say" => ToEngine::Say {
            text: "Is the build green?".to_owned(),
            images: vec!["data:image/png;base64,aGVsbG8=".to_owned()],
            when: When::Now,
            notes: Some("Today: Thu 2026-01-01.".to_owned()),
        },
        "line" => ToEngine::Line {
            line: "{\"type\":\"message\"}".to_owned(),
        },
        "stop" => ToEngine::Stop,
        "retry" => ToEngine::Retry {
            images: Some(false),
        },
        "hold" => ToEngine::Hold,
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
        "masked" => ToEngine::Masked {
            id: "m1".to_owned(),
            texts: vec!["1:db postgres://reader:***@db.example/app".to_owned()],
        },
        other => panic!("the doc has a core frame {other} the test does not build"),
    }
}

/// A piece of the stand-in's one answer.
fn piece(text: &str) -> Event {
    Event::Piece {
        answer: "1".to_owned(),
        text: text.to_owned(),
    }
}

fn settled(says: u32, outcome: Outcome) -> Event {
    Event::Settled { says, outcome }
}

fn kind_of(frame: &FromEngine) -> &'static str {
    match frame {
        FromEngine::Hello { .. } => "hello",
        FromEngine::Line { .. } => "line",
        FromEngine::Rewrite { .. } => "rewrite",
        FromEngine::ToolCall(_) => "tool_call",
        FromEngine::Ask(_) => "ask",
        FromEngine::Mask { .. } => "mask",
        FromEngine::Piece { .. } => "piece",
        FromEngine::Usage(_) => "usage",
        FromEngine::Read(_) => "read",
        FromEngine::Settled(_) => "settled",
        FromEngine::Held => "held",
        FromEngine::Error { .. } => "error",
    }
}

#[test]
fn the_doc_examples_are_the_frames() {
    let (engine, core) = doc_examples();
    assert_eq!(engine.len(), 12);
    for line in &engine {
        let kind = serde_json::from_str::<Value>(line).unwrap()["type"]
            .as_str()
            .unwrap()
            .to_owned();
        let frame = decode(line.as_bytes()).unwrap_or_else(|broken| panic!("{line}: {broken}"));
        assert_eq!(kind_of(&frame), kind);
        if let FromEngine::Ask(ask) = &frame {
            assert_eq!(ask.tier, Tier::Write);
            assert_eq!(
                ask.targets.as_deref(),
                Some(&["/srv/build/release/notes.md".to_owned()][..])
            );
        }
        if let FromEngine::Settled(settled) = frame {
            assert_eq!(settled.says, 1);
            assert_eq!(
                settled.outcome,
                Outcome::RateLimited {
                    message: "429 slow down".to_owned(),
                    retry_after: Some(Duration::from_secs(120)),
                    model_call: true,
                }
            );
        }
    }
    assert_eq!(core.len(), 9);
    for line in &core {
        let wanted: Value = serde_json::from_str(line).unwrap();
        let built = serde_json::to_value(core_frame(wanted["type"].as_str().unwrap())).unwrap();
        assert_eq!(built, wanted);
    }
}

/// A hang fails the test instead of blocking the run.
async fn bounded<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), work)
        .await
        .expect("the test hung")
}

fn open() -> Open {
    let ToEngine::Open { open, .. } = core_frame("open") else {
        unreachable!()
    };
    open
}

fn folder(name: &str) -> PathBuf {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-wire-{name}"));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// A session with the stand-in, which starts as `mode` says. Its environment and pids are written under `dir`.
fn engine(
    dir: &Path,
    mode: &str,
    adjust: impl FnOnce(&mut Launch),
) -> (Handle, UnboundedReceiver<Report>) {
    let mut launch = Launch::new(
        env!("CARGO_BIN_EXE_engine-stand-in").into(),
        dir.to_path_buf(),
        dir.join("home"),
    );
    launch.args = vec![dir.join("env").into(), dir.join("pids").into(), mode.into()];
    adjust(&mut launch);
    start(open(), Vec::new(), launch).unwrap()
}

async fn report(reports: &mut UnboundedReceiver<Report>) -> Report {
    reports.recv().await.expect("the session reports its end")
}

async fn event(reports: &mut UnboundedReceiver<Report>) -> Event {
    match report(reports).await {
        Report::Event(event) => event,
        Report::End(end) => panic!("the session ended: {}", end.name()),
    }
}

async fn end_of(reports: &mut UnboundedReceiver<Report>) -> lina_core::wire::session::End {
    loop {
        if let Report::End(end) = report(reports).await {
            return end;
        }
    }
}

/// The turn the stand-in plays for any text: the tool call is answered with `answer`. Returns the events after the
/// echoed text.
async fn normal_turn(
    handle: &Handle,
    reports: &mut UnboundedReceiver<Report>,
    answer: &str,
) -> Vec<Event> {
    handle.say("Is the build green?", When::Now, None);
    assert_eq!(
        event(reports).await,
        Event::Line("Is the build green?".to_owned())
    );
    let Event::ToolCall(call) = event(reports).await else {
        panic!("the engine calls a tool")
    };
    assert_eq!((call.id.as_str(), call.tool.as_str()), ("c1", "search"));
    assert_eq!(call.arguments["query"], "build status");
    handle.tool_result("c1", answer, false);
    let mut events = Vec::new();
    loop {
        let next = event(reports).await;
        let settled = matches!(next, Event::Settled { .. });
        events.push(next);
        if settled {
            return events;
        }
    }
}

#[tokio::test]
async fn a_turn_crosses_and_the_session_serves_the_next() {
    bounded(async {
        let (handle, mut reports) = engine(&folder("turn"), "hello", |_| {});
        // The stand-in echoes the frame it was opened with.
        let Event::Line(opened) = event(&mut reports).await else {
            panic!("the engine echoes its open")
        };
        let opened: Value = serde_json::from_str(&opened).unwrap();
        assert_eq!(opened["type"], "open");
        assert_eq!(opened["system_prompt"], "You are the build helper.");
        assert_eq!(opened["tools"][0]["name"], "search");
        assert_eq!(opened["models"][0]["base_url"], "http://127.0.0.1:4000/v1");
        assert_eq!(opened["model"], "example-large");
        for answer in ["passed", "still passes"] {
            let events = normal_turn(&handle, &mut reports, answer).await;
            assert_eq!(events[0], piece("The build is "));
            assert_eq!(events[1], piece(answer));
            assert!(matches!(&events[2], Event::Usage(usage) if usage.input == 12));
            assert_eq!(events[3], settled(1, Outcome::Completed));
        }
        drop(handle);
        assert_eq!(end_of(&mut reports).await.name(), "closed");
    })
    .await;
}

#[tokio::test]
async fn a_stop_settles_the_turn_and_the_session_goes_on() {
    bounded(async {
        let (handle, mut reports) = engine(&folder("stop"), "hello", |_| {});
        event(&mut reports).await;
        handle.say("stoppable", When::Now, None);
        assert_eq!(event(&mut reports).await, piece("working"));
        // A say the stop drops is counted by its settled: the session is idle after it, so it serves the next turn
        // and ends as a closed one, not as one whose turn the engine left.
        handle.say("never run", When::After, None);
        handle.stop();
        assert_eq!(event(&mut reports).await, settled(2, Outcome::Stopped));
        normal_turn(&handle, &mut reports, "passed").await;
        drop(handle);
        assert_eq!(end_of(&mut reports).await.name(), "closed");
    })
    .await;
}

/// No process, or one that was killed and only waits to be reaped: a runner with no init never reaps an orphan.
fn gone(pid: i32) -> bool {
    let killed = fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z'))
    });
    killed || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
}

#[tokio::test]
async fn a_stop_the_engine_ignores_ends_the_session_and_kills_what_it_started() {
    bounded(async {
        let dir = folder("ignore");
        let (handle, mut reports) = engine(&dir, "hello", |launch| {
            launch.stop_time = Duration::from_millis(500);
        });
        event(&mut reports).await;
        handle.say("ignore-stop", When::Now, None);
        assert_eq!(event(&mut reports).await, piece("started"));
        let stopped = Instant::now();
        handle.stop();
        assert_eq!(end_of(&mut reports).await.name(), "unsettled");
        assert!(stopped.elapsed() < Duration::from_secs(5));
        let pids = fs::read_to_string(dir.join("pids")).unwrap();
        let pids: Vec<i32> = pids.lines().map(|pid| pid.parse().unwrap()).collect();
        assert_eq!(pids.len(), 2);
        // An orphan is reaped by init, which may take a moment.
        let by = Instant::now() + Duration::from_secs(5);
        while !pids.iter().all(|&pid| gone(pid)) && Instant::now() < by {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(pids.iter().all(|&pid| gone(pid)), "{pids:?} still run");
    })
    .await;
}

/// A command the real engine runs is a session of its own, outside the engine's process group. An engine the core
/// kills while it lives does not stop it, so the core does (lina#358).
#[tokio::test]
async fn an_engine_killed_while_it_lives_takes_a_command_in_a_session_of_its_own_with_it() {
    bounded(async {
        let dir = folder("apart");
        let (handle, mut reports) = engine(&dir, "hello", |launch| {
            launch.stop_time = Duration::from_millis(500);
        });
        event(&mut reports).await;
        handle.say("ignore-stop-apart", When::Now, None);
        assert_eq!(event(&mut reports).await, piece("started"));
        handle.stop();
        assert_eq!(end_of(&mut reports).await.name(), "unsettled");
        let pids = fs::read_to_string(dir.join("pids")).unwrap();
        let pids: Vec<i32> = pids.lines().map(|pid| pid.parse().unwrap()).collect();
        assert_eq!(pids.len(), 2);
        let by = Instant::now() + Duration::from_secs(5);
        while !pids.iter().all(|&pid| gone(pid)) && Instant::now() < by {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(pids.iter().all(|&pid| gone(pid)), "{pids:?} still run");
    })
    .await;
}

#[tokio::test]
async fn each_way_to_break_the_contract_ends_the_session_with_its_name() {
    // (how the stand-in starts, what it is told, the end it must cause)
    let cases = [
        ("hello", Some("garbage"), "malformed"),
        ("hello", Some("invented"), "unknown_frame"),
        ("hello", Some("vanish"), "exited"),
        ("hello", Some("leave-a-child"), "exited"),
        ("hello", Some("fail"), "engine"),
        ("version2", None, "version"),
        ("silent", None, "no_hello"),
    ];
    for (mode, say, name) in cases {
        bounded(async {
            let (handle, mut reports) = engine(&folder("breaks"), mode, |launch| {
                launch.start_time = Duration::from_millis(300);
            });
            if let Some(text) = say {
                event(&mut reports).await;
                handle.say(text, When::Now, None);
            }
            let end = end_of(&mut reports).await;
            assert_eq!(end.name(), name, "{mode} {say:?}");
        })
        .await;
    }
}

#[tokio::test]
async fn the_engine_sees_only_the_inherited_six_and_its_home() {
    bounded(async {
        let dir = folder("env");
        let allowed: BTreeSet<&str> = [
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "LINA_ENGINE_HOME",
            "PI_NATIVES_DIR",
        ]
        .into();
        assert!(
            std::env::vars().any(|(name, _)| !allowed.contains(name.as_str())),
            "the runner's own environment holds names the engine must not see"
        );
        let (_handle, mut reports) = engine(&dir, "hello", |_| {});
        event(&mut reports).await;
        let seen = fs::read_to_string(dir.join("env")).unwrap();
        let names: BTreeSet<&str> = seen
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        assert!(names.is_subset(&allowed), "{names:?}");
        assert!(seen.contains(&format!("LINA_ENGINE_HOME={}", dir.join("home").display())));
        assert!(seen.contains(&format!(
            "PI_NATIVES_DIR={}",
            dir.join("home/natives").display()
        )));
    })
    .await;
}

#[tokio::test]
async fn a_429_is_a_rate_limit_and_the_session_stays_open() {
    bounded(async {
        let (handle, mut reports) = engine(&folder("limit"), "hello", |_| {});
        event(&mut reports).await;
        handle.say("limited", When::Now, None);
        assert_eq!(
            event(&mut reports).await,
            settled(
                1,
                Outcome::RateLimited {
                    message: "429 slow down".to_owned(),
                    retry_after: Some(Duration::from_secs(120)),
                    model_call: true,
                }
            )
        );
        normal_turn(&handle, &mut reports, "passed").await;
    })
    .await;
}
