//! The core's side of the engine boundary (docs/core/engine.md, lina#100).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::wire::frame::{
    Agent, Browser, CommandEnv, Effort, FromEngine, McpServer, Model, Open, Outcome, Subagents,
    Tier, ToEngine, Tool, ToolLoadMode, Transport, Verdict, When, decode,
};
use lina_core::wire::pump::{Handle, Launch, Report, start};
use lina_core::wire::session::Event;
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

fn doc_examples() -> (Vec<String>, Vec<String>) {
    let doc = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../docs/core/engine.md"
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

fn core_frame(kind: &str) -> ToEngine {
    match kind {
        "open" => ToEngine::Open {
            version: 1,
            open: Box::new(Open {
                system_prompt: "You are the build helper.".into(),
                subagent_prompt: None,
                tools: vec![Tool {
                    name: "search".into(),
                    description: "Searches the notes.".into(),
                    parameters: json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
                    load_mode: ToolLoadMode::Essential,
                }],
                models: vec![Model {
                    id: "example-large".into(),
                    api: "openai-completions".into(),
                    base_url: "http://127.0.0.1:4000/v1".into(),
                    api_key: Some("invented-key".into()),
                    context_window: 200_000,
                    max_output: 8192,
                    reasoning: true,
                    images: true,
                }],
                model: "example-large".into(),
                effort: Effort::Medium,
                session: "0f8b2c4e-6a1d-4e2b-9c3f-5d7a8e1b2c4d".into(),
                mcp_servers: vec![
                    McpServer {
                        name: "notes".into(),
                        transport: Transport::Stdio {
                            command: "notes-mcp".into(),
                            args: vec!["--read-only".into()],
                            env: BTreeMap::from([("NOTES_DIR".into(), "/srv/notes".into())]),
                        },
                        timeout_ms: Some(10_000),
                        load_mode: ToolLoadMode::Discoverable,
                        tool_modes: BTreeMap::from([("find".into(), ToolLoadMode::Essential)]),
                    },
                    McpServer {
                        name: "tracker".into(),
                        transport: Transport::Http {
                            url: "http://127.0.0.1:4100/mcp".into(),
                            headers: BTreeMap::from([(
                                "Authorization".into(),
                                "Bearer invented-key".into(),
                            )]),
                        },
                        timeout_ms: None,
                        load_mode: ToolLoadMode::Discoverable,
                        tool_modes: BTreeMap::new(),
                    },
                ],
                tool_limit: 60,
                result_max: 32_000,
                env: CommandEnv(BTreeMap::from([(
                    "DEPLOY_TOKEN".into(),
                    "invented-token".into(),
                )])),
                write: None,
                round_limit: None,
                subagents: Subagents {
                    models: BTreeMap::new(),
                    depth: 1,
                    at_once: 4,
                    answers: 30,
                    turn_requests: 120,
                    turn_requests_used: None,
                },
                agents: vec![Agent {
                    name: "checker".into(),
                    description: "Checks one claim against the notes.".into(),
                    prompt: "You check one claim.".into(),
                    route: None,
                }],
                edit: Default::default(),
                compaction: false,
                worker_activity: false,
                worker_commands: false, browser: None, request_ids: false, async_jobs: false, code_kernel: None, takes_over: false,
            }),
        },
        "note" => ToEngine::Note {
            note_id: "16d38cdc-50be-4cd8-b6bf-32768ca0e9a9".parse().unwrap(),
            text: "Include the release build.".into(),
        },
        "say" => ToEngine::Say {
            text: "Is the build green?".into(),
            images: vec!["data:image/png;base64,aGVsbG8=".into()],
            when: When::Now,
            notes: Some("Today: Thu 2026-01-01.".into()),
            may_end_empty: false,
            ack: None,
        },
        "line" => ToEngine::Line {
            line: "{\"type\":\"message\"}".into(),
        },
        "stop" => ToEngine::Stop,
        "retry" => ToEngine::Retry {
            images: Some(false),
            may_end_empty: false,
        },
        "hold" => ToEngine::Hold {
            hard: false,
            keep_subagents: false,
        },
        "tool_result" => ToEngine::ToolResult {
            id: "c1".into(),
            text: "The last build passed.".into(),
            is_error: false,
            note: Some("Note: this is the third identical `search` call in this turn. A fourth will not run, and a fifth ends the turn.".into()),
            gate: false,
        },
        "verdict" => ToEngine::Verdict {
            id: "a1".into(),
            verdict: Verdict::Allow,
            note: Some("Note: this is the third identical `read` call in this turn. A fourth will not run, and a fifth ends the turn.".into()),
            gate: false,
        },
        "masked" => ToEngine::Masked {
            id: "m1".into(),
            texts: vec!["1:db postgres://reader:***@db.example/app".into()],
        },
        other => panic!("the doc has a core frame {other} the test does not build"),
    }
}

fn piece(text: &str) -> Event {
    Event::Piece {
        answer: "1".into(),
        text: text.into(),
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
        FromEngine::Unasked(_) => "unasked",
        FromEngine::Mask { .. } => "mask",
        FromEngine::Piece { .. } => "piece",
        FromEngine::ReportCard(_) => "report_card",
        FromEngine::Usage(_) => "usage",
        FromEngine::Read(_) => "read",
        FromEngine::ReadFailed(_) => "read_failed",
        FromEngine::Settled(_) => "settled",
        FromEngine::Held => "held",
        FromEngine::Noted { .. } => "noted",
        FromEngine::Steered { .. } => "steered",
        FromEngine::Subagent(_) => "subagent",
        FromEngine::SubagentProgress(_) => "subagent_progress",
        FromEngine::Retry(_) => "retry",
        FromEngine::McpListed(_) => "mcp_listed",
        FromEngine::CommandDeclared { .. } => "command_declared",
        FromEngine::CommandStarted { .. } => "command_started",
        FromEngine::DetachTask(_) => "detach_task",
        FromEngine::BackgroundDelivered(_) => "background_delivered",
        FromEngine::Error { .. } => "error",
    }
}

#[test]
fn the_doc_examples_are_the_frames() {
    let (engine, core) = doc_examples();
    assert_eq!(engine.len(), 24);
    for line in &engine {
        let kind = serde_json::from_str::<Value>(line).unwrap()["type"]
            .as_str()
            .unwrap()
            .to_owned();
        let frame = decode(line.as_bytes()).unwrap_or_else(|e| panic!("{line}: {e}"));
        assert_eq!(kind_of(&frame), kind);
        if let FromEngine::Ask(ask) = &frame {
            assert_eq!(ask.tier, Tier::Write);
            assert_eq!(
                ask.targets.as_deref(),
                Some(&["/srv/build/release/notes.md".to_owned()][..])
            );
        }
        if let FromEngine::CommandDeclared { call } = &frame {
            assert_eq!(call, "build_1");
        }
        if let FromEngine::CommandStarted { call, until } = &frame {
            assert_eq!(call, "build_1");
            assert_eq!(*until, Some(1767225660));
        }
        if let FromEngine::Settled(s) = frame {
            assert_eq!(s.says, 1);
            assert_eq!(
                s.outcome,
                Outcome::RateLimited {
                    message: "429 slow down".into(),
                    retry_after: Some(Duration::from_secs(120)),
                    model_call: true
                }
            );
        }
    }
    assert_eq!(core.len(), 10);
    for line in &core {
        let wanted: Value = serde_json::from_str(line).unwrap();
        let built = serde_json::to_value(core_frame(wanted["type"].as_str().unwrap())).unwrap();
        assert_eq!(built, wanted);
    }
}

async fn bounded<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), work)
        .await
        .expect("the test hung")
}

fn open() -> Open {
    let ToEngine::Open { open, .. } = core_frame("open") else {
        unreachable!()
    };
    *open
}

fn folder(name: &str) -> PathBuf {
    let f = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-wire-{name}"));
    let _ = fs::remove_dir_all(&f);
    fs::create_dir_all(&f).unwrap();
    f
}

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
        Report::Event(e) => e,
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

async fn normal_turn(
    handle: &Handle,
    reports: &mut UnboundedReceiver<Report>,
    answer: &str,
) -> Vec<Event> {
    handle.say("Is the build green?", When::Now, None);
    assert_eq!(
        event(reports).await,
        Event::Line("Is the build green?".into())
    );
    let Event::ToolCall(call) = event(reports).await else {
        panic!("the engine calls a tool")
    };
    assert_eq!((call.id.as_str(), call.tool.as_str()), ("c1", "search"));
    assert_eq!(call.arguments["query"], "build status");
    handle.tool_result("c1", answer, false, None);
    let mut events = Vec::new();
    loop {
        let next = event(reports).await;
        let is_settled = matches!(next, Event::Settled { .. });
        events.push(next);
        if is_settled {
            return events;
        }
    }
}

#[test]
fn open_browser_serializes_when_set_and_omits_when_none() {
    let without = serde_json::to_value(ToEngine::Open {
        version: 1,
        open: Box::new(open()),
    })
    .unwrap();
    assert!(without.get("browser").is_none());

    let mut spec = open();
    spec.browser = Some(Browser {
        url: "https://host.example:9000".into(),
        run: "a-b_c/d.e".into(),
    });
    let with = serde_json::to_value(ToEngine::Open {
        version: 1,
        open: Box::new(spec),
    })
    .unwrap();
    assert_eq!(
        with["browser"],
        json!({"url": "https://host.example:9000", "run": "a-b_c/d.e"})
    );
}

#[tokio::test]
async fn a_turn_crosses_and_the_session_serves_the_next() {
    bounded(async {
        let (handle, mut reports) = engine(&folder("turn"), "hello", |_| {});
        let Event::Line(opened) = event(&mut reports).await else {
            panic!("the engine echoes its open")
        };
        let opened: Value = serde_json::from_str(&opened).unwrap();
        assert_eq!(opened["type"], "open");
        assert_eq!(opened["system_prompt"], "You are the build helper.");
        assert_eq!(opened["tools"][0]["name"], "search");
        assert_eq!(opened["tools"][0]["load_mode"], "essential");
        assert_eq!(opened["mcp_servers"][0]["tool_modes"]["find"], "essential");
        assert_eq!(opened["mcp_servers"][1]["load_mode"], "discoverable");
        assert!(opened["mcp_servers"][1].get("tool_modes").is_none());
        assert_eq!(opened["models"][0]["base_url"], "http://127.0.0.1:4000/v1");
        assert_eq!(opened["model"], "example-large");
        for answer in ["passed", "still passes"] {
            let events = normal_turn(&handle, &mut reports, answer).await;
            assert_eq!(events[0], piece("The build is "));
            assert_eq!(events[1], piece(answer));
            assert!(matches!(&events[2], Event::Usage(u) if u.input == 12));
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
        handle.say("never run", When::After, None);
        handle.stop();
        assert_eq!(event(&mut reports).await, settled(2, Outcome::Stopped));
        normal_turn(&handle, &mut reports, "passed").await;
        drop(handle);
        assert_eq!(end_of(&mut reports).await.name(), "closed");
    })
    .await;
}

fn gone(pid: i32) -> bool {
    let killed = fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        s.rsplit(')')
            .next()
            .is_some_and(|r| r.trim_start().starts_with('Z'))
    });
    killed || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
}

async fn assert_killed_pids(dir_name: &str, say_text: &str, check_elapsed: bool) {
    let dir = folder(dir_name);
    let (handle, mut reports) = engine(&dir, "hello", |l| l.stop_time = Duration::from_millis(500));
    event(&mut reports).await;
    handle.say(say_text, When::Now, None);
    assert_eq!(event(&mut reports).await, piece("started"));
    let stopped = Instant::now();
    handle.stop();
    assert_eq!(end_of(&mut reports).await.name(), "unsettled");
    if check_elapsed {
        assert!(stopped.elapsed() < Duration::from_secs(5));
    }
    let pids: Vec<i32> = fs::read_to_string(dir.join("pids"))
        .unwrap()
        .lines()
        .map(|p| p.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    let by = Instant::now() + Duration::from_secs(5);
    while !pids.iter().all(|&p| gone(p)) && Instant::now() < by {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(pids.iter().all(|&p| gone(p)), "{pids:?} still run");
}

#[tokio::test]
async fn a_stop_the_engine_ignores_ends_the_session_and_kills_what_it_started() {
    bounded(assert_killed_pids("ignore", "ignore-stop", true)).await;
}

#[tokio::test]
async fn an_engine_killed_while_it_lives_takes_a_command_in_a_session_of_its_own_with_it() {
    bounded(assert_killed_pids("apart", "ignore-stop-apart", false)).await;
}

#[tokio::test]
async fn each_way_to_break_the_contract_ends_the_session_with_its_name() {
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
            let (handle, mut reports) = engine(&folder("breaks"), mode, |l| {
                l.start_time = Duration::from_millis(300)
            });
            if let Some(text) = say {
                event(&mut reports).await;
                handle.say(text, When::Now, None);
            }
            assert_eq!(end_of(&mut reports).await.name(), name, "{mode} {say:?}");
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
            "LINA_AGENT_RUNTIME_HOME",
            "LINA_AGENT_RUNTIME_NATIVES_DIR",
            "LINA_ENGINE_HOME",
            "LINA_ENGINE_NATIVES_DIR",
        ]
        .into();
        assert!(
            std::env::vars().any(|(n, _)| !allowed.contains(n.as_str())),
            "runner env holds extra names"
        );
        let (_handle, mut reports) = engine(&dir, "hello", |_| {});
        event(&mut reports).await;
        let seen = fs::read_to_string(dir.join("env")).unwrap();
        let names: BTreeSet<&str> = seen
            .lines()
            .filter_map(|l| l.split_once('=').map(|(n, _)| n))
            .collect();
        assert!(names.is_subset(&allowed), "{names:?}");
        for name in ["LINA_AGENT_RUNTIME", "LINA_ENGINE"] {
            assert!(seen.contains(&format!("{name}_HOME={}", dir.join("home").display())));
            assert!(seen.contains(&format!(
                "{name}_NATIVES_DIR={}",
                dir.join("home/natives").display()
            )));
        }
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
                    message: "429 slow down".into(),
                    retry_after: Some(Duration::from_secs(120)),
                    model_call: true
                }
            )
        );
        normal_turn(&handle, &mut reports, "passed").await;
    })
    .await;
}

#[test]
fn parallel_stand_ins_on_one_record_lose_no_frame() {
    let dir = folder("parallel_record");
    let record = dir.join("record");
    let sent_path = dir.join("record.sent");
    let writers = 4usize;
    let says_per_writer = 500usize;
    let pad = "x".repeat(200);
    let mut children = Vec::with_capacity(writers);
    for w in 0..writers {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_engine-stand-in"))
            .arg(dir.join(format!("env-{w}")))
            .arg(dir.join(format!("pids-{w}")))
            .arg("hello")
            .arg(&record)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            use std::io::Read as _;
            let mut sink = Vec::new();
            let mut out = stdout;
            let _ = out.read_to_end(&mut sink);
        });
        let pad = pad.clone();
        let feeder = std::thread::spawn(move || {
            use std::io::Write as _;
            writeln!(stdin, "{}", json!({"type": "open", "writer": w})).unwrap();
            for seq in 0..says_per_writer {
                let frame = json!({
                    "type": "say",
                    "text": "send:[]",
                    "writer": w,
                    "seq": seq,
                    "pad": pad,
                });
                writeln!(stdin, "{frame}").unwrap();
            }
            stdin.flush().unwrap();
            drop(stdin);
            let status = child.wait().unwrap();
            assert!(status.success(), "stand-in {w} exited {status}");
            reader.join().unwrap();
        });
        children.push(feeder);
    }
    for feeder in children {
        feeder.join().unwrap();
    }
    let raw = fs::read_to_string(&sent_path).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let parsed: Value = serde_json::from_str(line).unwrap_or_else(|err| {
            panic!(
                "corrupt line {idx} in {}: {err}: {line}",
                sent_path.display()
            )
        });
        assert!(
            parsed.is_object(),
            "line {idx} was not a JSON object: {line}"
        );
    }
    assert_eq!(
        lines.len(),
        writers * (1 + says_per_writer),
        "expected every open and say frame to be recorded on its own line"
    );
}
