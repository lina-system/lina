use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lina_core::wire::frame::{CommandEnv, Effort, Open, Outcome};
use lina_core::wire::pump::Report;
use lina_core::wire::session::{End, Event};
use lina_core::wire::worker::{Journal, Start, Worker};
use rustix::process::{Pid, test_kill_process_group};
use uuid::Uuid;

struct Task(PathBuf);

impl Task {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(Uuid::new_v4().to_string());
        fs::create_dir_all(path.join("work")).unwrap();
        Self(path)
    }

    fn script(&self, body: &str) -> PathBuf {
        let path = self.0.join("lina-agent-runtime");
        let script = format!(
            "#!/bin/sh\nset -eu\ntest \"$1\" = lina\necho '{{\"type\":\"hello\",\"version\":1}}'\n{body}\n"
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn open() -> Open {
    Open {
        system_prompt: "Check the report.".into(),
        tools: vec![],
        models: vec![],
        model: "scripted".into(),
        effort: Effort::None,
        session: Uuid::new_v4().to_string(),
        mcp_servers: Vec::new(),
        tool_limit: 0,
        round_limit: None,
        result_max: lina_core::RESULT_MAX,
        env: CommandEnv::default(),
        write: None,
        subagents: lina_core::talk::subagent::LIMITS,
        agents: Vec::new(),
        edit: Default::default(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: false,
        async_jobs: false,
    }
}

async fn next(worker: &mut Worker) -> Report {
    tokio::time::timeout(Duration::from_secs(15), worker.next())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn a_note_in_flight_keeps_the_worker_open_across_a_turn_boundary() {
    use lina_core::wire::frame::Admission;
    let task = Task::new();
    let id = Uuid::new_v4();
    let program = task.script(&format!(
        r#"
IFS= read -r open
IFS= read -r brief
echo '{{"type":"settled","says":1,"outcome":"completed"}}'
IFS= read -r note
case "$note" in *"{id}"*"appendix"*) ;; *) exit 1 ;; esac
echo '{{"type":"noted","note_id":"{id}","outcome":"queued"}}'
echo '{{"type":"settled","says":1,"outcome":"completed"}}'
cat >/dev/null
"#
    ));
    let mut worker = Worker::start(&program, &task.0, open(), Start::First("read")).unwrap();
    worker.note(id, "appendix".into()).unwrap();
    assert!(
        matches!(next(&mut worker).await, Report::Event(Event::Noted {note_id, outcome: Admission::Queued}) if note_id == id)
    );
    assert!(matches!(
        next(&mut worker).await,
        Report::Event(Event::Settled {
            outcome: Outcome::Completed,
            ..
        })
    ));
    assert!(matches!(next(&mut worker).await, Report::End(End::Closed)));
}

#[tokio::test]
async fn stop_reaps_the_group_and_resume_replays_lines_without_sending_the_brief_again() {
    let task = Task::new();
    let program = task.script(
        r#"
IFS= read -r first
case "$first" in
  *'"type":"open"'*'"round_limit":30,'*)
    IFS= read -r say
    case "$say" in *'"type":"say"'*'Check the draft'*) ;; *) exit 11 ;; esac
    echo sent >> receipts
    sleep 1000 &
    echo '{"type":"line","line":"{\"id\":\"old\"}"}'
    echo '{"type":"rewrite","from":0,"lines":["{\"id\":\"sent\"}"],"size":14}'
    for i in 1 2; do
        echo '{"type":"usage","model":"scripted","measured":true,"provided":["input"],"input":0,"output":0,"cache_read":0,"cache_write":0,"started_at":1000,"duration_ms":3,"failed":false}'
    done
    IFS= read -r stop
    case "$stop" in *'"type":"stop"'*) ;; *) exit 12 ;; esac
    echo '{"type":"settled","says":1,"outcome":"stopped"}'
    ;;
  *'"type":"line"'*'sent'*)
    IFS= read -r open
    case "$open" in *'"type":"open"'*'"round_limit":30,'*) ;; *) exit 13 ;; esac
    IFS= read -r retry
    case "$retry" in *'"type":"retry"'*) ;; *) exit 14 ;; esac
    echo '{"type":"settled","says":1,"outcome":"completed"}'
    ;;
  *) exit 15 ;;
esac
"#,
    );
    let spec = open();
    let mut worker = Worker::start(
        &program,
        &task.0,
        spec.clone(),
        Start::First("Check the draft"),
    )
    .unwrap();
    let group = Pid::from_raw(worker.handle.pid().unwrap() as i32).unwrap();
    assert!(matches!(
        next(&mut worker).await,
        Report::Event(Event::Line(_))
    ));
    assert!(matches!(
        next(&mut worker).await,
        Report::Event(Event::Rewrite { .. })
    ));
    let first = next(&mut worker).await;
    assert!(matches!(first, Report::Event(Event::Usage(_))));
    let recorded = worker.journal.pending().unwrap().request_id;
    worker.journal.recorded(recorded).unwrap();
    assert_eq!(next(&mut worker).await, first);
    let pending = worker.journal.pending().unwrap().clone();
    assert_ne!(pending.request_id, recorded);
    worker.handle.stop();
    assert_eq!(
        next(&mut worker).await,
        Report::Event(Event::Settled {
            says: 1,
            outcome: Outcome::Stopped
        })
    );
    assert_eq!(next(&mut worker).await, Report::End(End::Closed));
    tokio::time::timeout(Duration::from_secs(3), async {
        while test_kill_process_group(group) != Err(rustix::io::Errno::SRCH) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(worker);
    let path = task.0.join(&spec.session).join("session.jsonl");
    let interrupt = || {
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"line\":\"\xe2\x82")
            .unwrap();
    };
    interrupt();
    let mut again = Worker::start(&program, &task.0, spec.clone(), Start::Resume).unwrap();
    assert_eq!(again.journal.pending(), Some(&pending));
    assert_eq!(
        next(&mut again).await,
        Report::Event(Event::Settled {
            says: 1,
            outcome: Outcome::Completed
        })
    );
    assert_eq!(next(&mut again).await, Report::End(End::Closed));
    drop(again);
    let run = spec.session.parse().unwrap();
    assert!(Worker::start(&program, &task.0, spec, Start::Resume).is_err());
    interrupt();
    let mut finished = Journal::recover_usage(&task.0, run).unwrap();
    assert_eq!(finished.pending(), Some(&pending));
    finished.recorded(pending.request_id).unwrap();
    drop(finished);
    assert!(
        Journal::recover_usage(&task.0, run)
            .unwrap()
            .pending()
            .is_none()
    );
    assert_eq!(
        fs::read_to_string(task.0.join("work/receipts")).unwrap(),
        "sent\n"
    );
}

/// A summary request the node has not yet reported is still a summary when a restarted node reads the journal.
#[tokio::test]
async fn a_summary_request_stays_a_summary_in_the_journal_a_restarted_node_reads() {
    let task = Task::new();
    let program = task.script(
        r#"
IFS= read -r open
case "$open" in *'"compaction":true'*) ;; *) exit 11 ;; esac
IFS= read -r say
echo '{"type":"usage","model":"scripted","measured":true,"provided":["input"],"input":900,"output":40,"cache_read":0,"cache_write":0,"started_at":1000,"duration_ms":3,"failed":false,"compaction":true}'
echo '{"type":"usage","model":"scripted","measured":true,"provided":["input"],"input":90,"output":4,"cache_read":0,"cache_write":0,"started_at":1001,"duration_ms":3,"failed":false}'
echo '{"type":"settled","says":1,"outcome":"completed"}'
IFS= read -r closing || exit 0
"#,
    );
    let spec = Open {
        compaction: true,
        ..open()
    };
    let mut worker = Worker::start(&program, &task.0, spec.clone(), Start::First("Check")).unwrap();
    while next(&mut worker).await != Report::End(End::Closed) {}
    drop(worker);
    let mut journal = Journal::recover_usage(&task.0, spec.session.parse().unwrap()).unwrap();
    let mut kinds = Vec::new();
    while let Some(request) = journal.pending().cloned() {
        kinds.push((request.usage.input, request.usage.compaction));
        journal.recorded(request.request_id).unwrap();
    }
    assert_eq!(kinds, [(900, true), (90, false)]);
}

#[test]
fn recovery_rejects_a_corrupt_complete_record_even_before_a_partial_write() {
    let task = Task::new();
    let run = Uuid::new_v4();
    let dir = task.0.join(run.to_string());
    fs::create_dir(&dir).unwrap();
    let path = dir.join("session.jsonl");
    fs::write(
        &path,
        format!("bad record\n{{\"usage\":{}", " ".repeat(8192)),
    )
    .unwrap();
    assert!(Journal::recover_usage(&task.0, run).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"bad record\n");
}

#[tokio::test]
async fn a_secret_in_a_decoded_line_never_reaches_the_journal_or_a_new_engine() {
    let task = Task::new();
    let program = task.script(
        r#"
IFS= read -r open
IFS= read -r say
printf '%s\n' '{"type":"line","line":"{\"value\":\"test\\u002dkey\"}"}'
"#,
    );
    let mut spec = open();
    spec.env.0.insert("TEST_KEY".into(), "test-key".into());
    let mut worker = Worker::start(&program, &task.0, spec.clone(), Start::First("Check")).unwrap();
    assert_eq!(
        worker.next().await.unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    drop(worker);
    assert!(
        fs::read(task.0.join(&spec.session).join("session.jsonl"))
            .unwrap()
            .is_empty()
    );
    assert!(Worker::start(&program, &task.0, spec, Start::Resume).is_err());
}

#[cfg(feature = "engine")]
#[tokio::test]
async fn the_engine_resumes_after_a_failed_request_without_repeating_a_completed_call() {
    use lina_core::wire::frame::{Model, Tool, ToolLoadMode};
    use lina_mock_magpie::{Magpie, Reply};
    use serde_json::json;

    let task = Task::new();
    let program = PathBuf::from(std::env::var_os("LINA_AGENT_RUNTIME").unwrap());
    let model = Magpie::start(vec![
        Reply::Calls(vec![("once".into(), "save_receipt".into(), json!({}))]),
        Reply::Status(503, "Try later".into()),
        Reply::Stream(
            vec!["Receipt saved.".into()],
            Some(json!({"prompt_tokens":0})),
        ),
    ]);
    let mut spec = open();
    spec.models.push(Model {
        id: spec.model.clone(),
        api: "openai-completions".into(),
        base_url: model.base_url(),
        api_key: Some("synthetic-model-key".into()),
        context_window: 32000,
        max_output: 4096,
        reasoning: false,
        images: false,
    });
    spec.tools.push(Tool {
        name: "save_receipt".into(),
        description: "Save a receipt.".into(),
        parameters: json!({"type":"object", "properties":{}}),
        load_mode: ToolLoadMode::Essential,
    });
    let mut calls = 0;
    let note = Uuid::new_v4();
    let mut counts = Vec::new();
    for start in [Start::First("Save a receipt."), Start::Resume] {
        let first = matches!(start, Start::First(_));
        let mut worker = Worker::start(&program, &task.0, spec.clone(), start).unwrap();
        let mut outcome = None;
        loop {
            match next(&mut worker).await {
                Report::Event(Event::ToolCall(call)) => {
                    assert!(first);
                    assert_eq!(call.tool, "save_receipt");
                    calls += 1;
                    fs::File::create_new(task.0.join("work/receipt")).unwrap();
                    worker.note(note, "Check the invoice too.".into()).unwrap();
                    loop {
                        match next(&mut worker).await {
                            Report::Event(Event::Noted { note_id, outcome }) => {
                                assert_eq!(note_id, note);
                                assert_eq!(outcome, lina_core::wire::frame::Admission::Taken);
                                break;
                            }
                            Report::Event(Event::Settled { .. }) | Report::End(_) => {
                                panic!("ended during the call")
                            }
                            Report::Event(_) => {}
                        }
                    }
                    worker
                        .handle
                        .tool_result(call.id, "receipt number seven", false, None);
                }
                Report::Event(Event::Usage(usage)) => {
                    counts.push((usage.failed, usage.prompt_tokens, usage.provided));
                }
                Report::Event(Event::Settled {
                    outcome: result, ..
                }) => outcome = Some(result),
                Report::End(end) => {
                    assert_eq!(end, End::Closed);
                    break;
                }
                _ => {}
            }
        }
        if first {
            assert!(matches!(outcome, Some(Outcome::Failed(_))));
        } else {
            assert_eq!(outcome, Some(Outcome::Completed));
        }
    }
    assert_eq!(calls, 1);
    assert_eq!(counts.len(), 3);
    assert!(counts[1].0);
    assert_eq!(
        counts[2],
        (
            false,
            Some(0),
            vec![lina_core::wire::frame::TokenField::Input]
        )
    );
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    let replay = requests[2].body["messages"].to_string();
    assert_eq!(
        requests[1].body["messages"]
            .to_string()
            .matches("Check the invoice too.")
            .count(),
        1
    );
    assert_eq!(replay.matches("Check the invoice too.").count(), 1);
    assert_eq!(replay.matches("Save a receipt.").count(), 1);
    assert_eq!(replay.matches("receipt number seven").count(), 1);
}

#[tokio::test]
async fn probe_2092_first_start_twice() {
    let task = Task::new();
    let program = task.script("read _; sleep 60");
    let spec = open();
    let dir = task.0.join(&spec.session);
    for contained in [true, false] {
        let _ = fs::remove_dir_all(&dir);
        let go = |spec: Open| {
            if contained {
                Worker::start_contained(
                    &program,
                    vec!["lina".into()],
                    "b".into(),
                    &task.0,
                    spec,
                    Start::First("x"),
                )
            } else {
                Worker::start(&program, &task.0, spec, Start::First("x"))
            }
        };
        drop(go(spec.clone()).unwrap());
        eprintln!(
            "PROBE contained={contained} after first: {:?}",
            fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<Vec<_>>()
        );
        eprintln!(
            "PROBE contained={contained} second: {:?}",
            go(spec.clone()).err()
        );
        if contained {
            fs::remove_file(dir.join("session.jsonl")).unwrap();
            eprintln!(
                "PROBE contained={contained} second without session.jsonl: {:?}",
                go(spec.clone()).err()
            );
        }
    }
}
