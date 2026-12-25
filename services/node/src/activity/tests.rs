use lina_core::permissions::redact;
use lina_core::wire::frame::{CommandEnv, Effort, FromEngine, VERSION, decode};
use lina_core::wire::session::{Act, Session};
use serde_json::json;

use super::*;

const SECRET_A: &str = "invented-token-7731";

fn secret(item: &str, value: &[u8]) -> Secret {
    Secret {
        item: item.to_owned(),
        value: value.to_vec(),
    }
}

fn reducer() -> Reducer {
    Reducer::new(vec![secret("vault/a", SECRET_A.as_bytes())], 0)
}

fn at(base: Instant, ms: u64) -> Stamp {
    Stamp {
        at: base + Duration::from_millis(ms),
        unix: 1_700_000_000 + i64::try_from(ms / 1000).unwrap(),
    }
}

fn rows(lines: &[Line]) -> Vec<Value> {
    lines
        .iter()
        .map(|l| serde_json::to_value(l).unwrap())
        .collect()
}

fn kinds(lines: &[Line]) -> Vec<String> {
    rows(lines)
        .iter()
        .map(|r| r["kind"].as_str().unwrap().to_owned())
        .collect()
}

fn wire(lines: &[Line]) -> String {
    serde_json::to_string(lines).unwrap()
}

fn engine() -> Session {
    let open = lina_core::wire::frame::Open {
        system_prompt: String::new(),
        subagent_prompt: None,
        tools: vec![],
        models: vec![],
        model: "m".into(),
        effort: Effort::None,
        session: "run".into(),
        mcp_servers: vec![],
        tool_limit: 0,
        round_limit: None,
        result_max: 1_000,
        env: CommandEnv::default(),
        write: None,
        subagents: lina_core::talk::subagent::LIMITS,
        agents: vec![],
        edit: Default::default(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: false,
        async_jobs: false,
        code_kernel: None,
        takes_over: false,
    };
    let (mut session, _) = Session::start(open, vec![]);
    session.frame(FromEngine::Hello {
        version: VERSION,
        build: None,
    });
    session
}

fn events(session: &mut Session, frames: &[Value]) -> Vec<Event> {
    let mut out = Vec::new();
    for frame in frames {
        let frame = decode(frame.to_string().as_bytes()).expect("a frame the engine sends");
        for act in session.frame(frame) {
            if let Act::Emit(event) = act {
                out.push(event);
            }
        }
    }
    out
}

fn part(id: &str, state: &str, model: &str, tokens: u64) -> Value {
    json!({"type": "subagent", "id": id, "agent": "review", "state": state, "model": model, "tokens": tokens})
}

fn moved(id: &str, from: &str, to: &str, reason: &str) -> Value {
    json!({"type": "retry", "id": id, "from": from, "to": to, "reason": reason})
}

fn piece(text: &str) -> Value {
    json!({"type": "piece", "answer": "1", "text": text})
}

fn stored(message: Value) -> Value {
    json!({"type": "line", "line": json!({"type": "message", "id": "m", "message": message}).to_string()})
}

fn call(at: u64, id: &str, name: &str, arguments: Value) -> Value {
    stored(json!({"role": "assistant", "timestamp": at, "content": [
        {"type": "text", "text": "On it."}, {"type": "toolCall", "id": id, "name": name, "arguments": arguments}]}))
}

fn result(id: &str, name: &str, error: bool, text: &str, details: Value) -> Value {
    stored(
        json!({"role": "toolResult", "toolCallId": id, "toolName": name, "isError": error,
        "content": [{"type": "text", "text": text}], "details": details}),
    )
}

#[test]
fn stored_frames_become_typed_rows_in_order() {
    let (mut r, mut s, base) = (reducer(), engine(), Instant::now());
    let usage = json!({"type": "usage", "measured": true, "provided": ["input", "output"], "model": "m1", "input": 10, "output": 5, "cache_read": 0, "cache_write": 0,
        "cost": null, "started_at": 1, "duration_ms": 5, "first_token_ms": null, "failed": false});
    let frames = [
        piece("Running the tests. "),
        call(1, "x-1", "bash", json!({"command": "cargo test"})),
        result(
            "x-1",
            "bash",
            false,
            "running 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored\n",
            json!({"exitCode": 0}),
        ),
        call(
            2,
            "w-1",
            "write",
            json!({"path": "src/lib.rs", "content": "a\nb\nc\n"}),
        ),
        result("w-1", "write", false, "wrote 3 lines", json!({})),
        usage,
        json!({"type": "settled", "says": 1, "outcome": "completed"}),
    ];
    for event in events(&mut s, &frames) {
        r.event(&event, at(base, 10));
    }
    let lines = r.take(at(base, 2_000), 100);
    assert_eq!(
        kinds(&lines),
        [
            "text", "step", "step", "command", "test", "text", "step", "step", "file", "usage"
        ],
    );
    let rows = rows(&lines);
    assert_eq!(
        rows.iter()
            .map(|r| r["seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        (1..=10).collect::<Vec<_>>()
    );
    assert_eq!(rows[3]["data"]["exit_code"], 0);
    assert_eq!(rows[3]["data"]["command"], "cargo test");
    assert_eq!(rows[4]["data"], json!({"passed": 3, "failed": 0}));
    assert_eq!(
        rows[8]["data"],
        json!({"path": "src/lib.rs", "added": 3, "removed": 0})
    );
    assert_eq!(rows[9]["data"], json!({"model": "m1", "tokens": 15}));
    assert_eq!(rows[2]["data"]["failed"], false);
}

#[test]
fn a_tool_request_alone_never_announces_a_live_command() {
    for arguments in [
        json!({"command":"build"}),
        json!({"command":"build","timeout":301}),
        json!({"command":"build","timeout":0}),
    ] {
        let (mut r, mut s, base) = (reducer(), engine(), Instant::now());
        for event in events(&mut s, &[call(1, "b", "bash", arguments)]) {
            r.event(&event, at(base, 10));
        }
        let sent = r.take(at(base, 2_000), 100);
        assert_eq!(kinds(&sent), ["text", "step"]);
        assert_eq!(
            rows(&sent)[1]["data"],
            json!({"id":"b","name":"bash","phase":"start","intent":null,"failed":null})
        );
    }
}

#[test]
fn a_failed_launch_cannot_leave_a_running_command() {
    let base = Instant::now();
    let id = uuid::Uuid::new_v4();
    let given: Given = serde_json::from_value(
        json!({"run":id,"claim":id,"task":id,"brief":"check","supports_command_until":true}),
    )
    .unwrap();
    for (failed, details, expected) in [
        (true, json!({}), None),
        (false, json!({"jobId":"job"}), Some(Value::Null)),
        (false, json!({}), Some(json!(0))),
        (true, json!({"exitCode":7}), Some(json!(7))),
    ] {
        let mut r = Reducer::for_run(&given, base + Duration::from_secs(30));
        let mut s = engine();
        let frames = [
            call(1, "b", "bash", json!({"command":"build"})),
            result(
                "b",
                "bash",
                failed,
                if failed { "rejected" } else { "" },
                details,
            ),
            json!({"type":"command_started","call":"b","until":null}),
        ];
        for event in events(&mut s, &frames) {
            r.event(&event, at(base, 0));
        }
        let sent = rows(&r.take(at(base, 1000), 100));
        let commands: Vec<_> = sent
            .iter()
            .filter(|row| row["kind"] == "command")
            .map(|row| row["data"]["exit_code"].clone())
            .collect();
        assert_eq!(commands, expected.into_iter().collect::<Vec<_>>());
        let steps: Vec<_> = sent.iter().filter(|row| row["kind"] == "step").collect();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0]["data"]["phase"], "end");
        assert_eq!(steps[0]["data"]["failed"], failed);
    }
}

#[test]
fn a_live_declared_command_gets_one_negotiated_deadline_before_its_result() {
    let base = Instant::now();
    let start = at(base, 0).unix;
    let id = uuid::Uuid::new_v4();
    for (support, timeout, until, expected) in [
        (None, 0, Some(9), None),
        (Some(false), 0, Some(9), None),
        (Some(true), 301, Some(9), None),
        (Some(true), 0, Some(9), Some(9)),
        (Some(true), 0, Some(90), Some(30)),
        (Some(true), 0, None, Some(30)),
        (Some(true), 0, Some(1), None),
    ] {
        let mut assignment = json!({"run":id,"claim":id,"task":id,"brief":"check"});
        if let Some(flag) = support {
            assignment["supports_command_until"] = json!(flag);
        }
        let given: Given = serde_json::from_value(assignment).unwrap();
        let mut r = Reducer::for_run(&given, base + Duration::from_secs(30));
        let mut s = engine();
        let request = call(
            1,
            "b",
            "bash",
            json!({"command":"make -s", "timeout":timeout}),
        );
        let live = json!({"type":"command_started","call":"b","until":until.map(|n|start+n)});
        for event in events(&mut s, &[request]) {
            r.event(&event, at(base, 0));
        }
        let mut sent = r.take(at(base, 1000), 100);
        if support == Some(true) {
            assert_eq!(kinds(&sent), ["text"]);
        }
        for event in events(&mut s, &[live.clone(), live.clone()]) {
            r.event(&event, at(base, 2000));
        }
        sent.extend(r.take(at(base, 3000), 100));
        if until == Some(1) {
            assert_eq!(kinds(&sent), ["text"]);
        } else {
            assert_eq!(kinds(&sent), ["text", "step"]);
            let step = &rows(&sent)[1]["data"];
            assert_eq!(
                step.get("command_until"),
                expected.map(|n| json!(start + n)).as_ref()
            );
        }
        assert!(!wire(&sent).contains("make -s"));
        for event in events(
            &mut s,
            &[result("b", "bash", false, "", json!({"exitCode":0})), live],
        ) {
            r.event(&event, at(base, 4000));
        }
        let end = r.take(at(base, 5000), 100);
        assert_eq!(kinds(&end), ["step", "command"]);
        assert_eq!(rows(&end)[0]["data"]["phase"], "end");
        assert!(!wire(&end).contains("command_until"));
    }
}

#[test]
fn deltas_are_batched_into_one_text_row_per_window() {
    let (mut r, base) = (reducer(), Instant::now());
    for (ms, text) in [(0, "hello "), (100, "big "), (200, "world ")] {
        r.event(
            &Event::Piece {
                answer: "1".into(),
                text: text.into(),
            },
            at(base, ms),
        );
    }
    assert_eq!(r.due(), Some(base + Duration::from_secs(1)));
    assert!(r.take(at(base, 999), 100).is_empty());
    let first = rows(&r.take(at(base, 1_000), 100));
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0]["data"],
        json!({"message": message_id("1"), "text": "hello big world "})
    );
    assert_eq!(r.due(), None);
    r.event(
        &Event::Piece {
            answer: "1".into(),
            text: "again ".into(),
        },
        at(base, 1_100),
    );
    assert!(r.take(at(base, 2_000), 100).is_empty());
    let second = rows(&r.take(at(base, 2_100), 100));
    assert_eq!(
        (
            second[0]["seq"].as_i64(),
            second[0]["data"]["text"].as_str()
        ),
        (Some(2), Some("hello big world again "))
    );
}

#[test]
fn every_other_kind_is_due_within_300_ms_and_usage_batches_in_that_window() {
    let (mut r, mut s, base) = (reducer(), engine(), Instant::now());
    assert_eq!(r.due(), None);
    for event in events(&mut s, &[call(1, "x-1", "read", json!({"path": "a"}))]) {
        r.event(&event, at(base, 100));
    }
    assert_eq!(r.due(), Some(base + Duration::from_millis(400)));
    r.take(at(base, 400), 100);
    let usage = |tokens: u64| Usage {
        model: "m1".into(),
        input: tokens,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        cost: None,
        started_at: 1,
        duration_ms: 1,
        first_token_ms: None,
        failed: false,
        measured: true,
        provided: vec![
            lina_core::wire::frame::TokenField::Input,
            lina_core::wire::frame::TokenField::Output,
        ],
        prompt_tokens: None,
        reasoning_effort: None,
        selection: None,
        subagent: false,
        compaction: false,
        cache: None,
        request: None,
        response_model: None,
        failure: None,
        status: None,
    };
    r.event(&Event::Usage(usage(5)), at(base, 1_000));
    r.event(&Event::Usage(usage(7)), at(base, 1_100));
    assert_eq!(r.due(), Some(base + Duration::from_millis(1_300)));
    assert!(r.take(at(base, 1_299), 100).is_empty());
    let rows = rows(&r.take(at(base, 1_300), 100));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["data"], json!({"model": "m1", "tokens": 12}));
}

#[test]
fn credentials_and_payment_values_in_command_lines_and_answers_are_masked_once() {
    let (mut r, mut s, base) = (reducer(), engine(), Instant::now());
    let command = concat!(
        "curl -u admin:synth-pass-91 --password hunter2synth -H \"Authorization: Bearer abc123def456ghi\" ",
        "'https://pay.example/x?card=4111111111111111' && API_TOKEN=tok_synthetic_9988 ./pay ",
        "--iban GB82WEST12345698765432 --account 12345678 --amount 1250 otp 482913 ",
        "account number: 110-123-456789 && cargo test",
    );
    let output = "card 4111 1111 1111 1111 paid 1250 on 2026-12-12\nverification code 482913\ntest result: ok. 2 passed; 0 failed\n";
    let frames = [
        call(1, "x-1", "bash", json!({"command": command})),
        result("x-1", "bash", false, output, json!({"exitCode": 0})),
    ];
    for event in events(&mut s, &frames) {
        r.event(&event, at(base, 0));
    }
    let lines = r.take(at(base, 1_000), 100);
    let sent = wire(&lines);
    for part in [
        "synth-pass-91",
        "hunter2synth",
        "abc123def456ghi",
        "4111111111111111",
        "4111 1111",
        "tok_synthetic_9988",
        "GB82WEST12345698765432",
        "12345678",
        "482913",
        "110-123-456789",
    ] {
        assert!(!sent.contains(part), "{part} leaked in {sent}");
    }
    for kept in ["1250", "2026-12-12", "2 passed"] {
        assert!(sent.contains(kept), "{kept} lost in {sent}");
    }
    let twice = format!("{0}{0}", redact::SECRET);
    assert!(!sent.contains(&twice));
    let masker = Masker::new(vec![secret("a", SECRET_A.as_bytes())]);
    let doubled = format!("{SECRET_A}{SECRET_A} and {SECRET_A}");
    for text in [command, output, doubled.as_str()] {
        let once = masker.mask(text);
        assert_eq!(masker.mask(&once), once, "masking again changed {once}");
        assert!(!once.contains(&twice), "{once}");
    }
    assert_eq!(
        Masker::new(vec![secret("s", b"ab")]).mask("abab"),
        redact::SECRET
    );
}

#[test]
fn digits_at_the_end_of_a_growing_text_wait_for_their_next_group() {
    let (mut r, base) = (reducer(), Instant::now());
    r.event(
        &Event::Piece {
            answer: "1".into(),
            text: "card 4111 1111 ".into(),
        },
        at(base, 0),
    );
    let shown = rows(&r.take(at(base, 1_000), 100));
    let text = shown[0]["data"]["text"].as_str().unwrap();
    assert!(text.starts_with("card") && !text.contains("4111"), "{text}");
}

#[test]
fn a_secret_split_across_deltas_never_leaves() {
    let (mut r, base) = (reducer(), Instant::now());
    let mut sent = String::new();
    let mut now = 0;
    for text in [
        "the token is invented",
        "-token",
        "-77",
        "31 and that is all",
    ] {
        r.event(
            &Event::Piece {
                answer: "1".into(),
                text: text.into(),
            },
            at(base, now),
        );
        now += 1_000;
        sent += &wire(&r.take(at(base, now), 100));
    }
    r.close(Ended::default(), at(base, now + 1_000));
    sent += &wire(&r.take(at(base, now + 1_000), 100));
    for part in ["invented", "7731", "token-77"] {
        assert!(!sent.contains(part), "{part} leaked in {sent}");
    }
    assert!(
        sent.contains(redact::SECRET) && sent.contains("that is all"),
        "{sent}"
    );
    assert_eq!(r.leaked(), Some("vault/a"));
}

#[test]
fn a_secret_started_at_the_end_is_held_back_even_when_the_run_ends() {
    let (mut r, base) = (reducer(), Instant::now());
    r.event(
        &Event::Piece {
            answer: "1".into(),
            text: "last words invented-tok".into(),
        },
        at(base, 0),
    );
    r.close(Ended::default(), at(base, 10));
    let sent = wire(&r.take(at(base, 20), 100));
    assert!(
        !sent.contains("invented") && sent.contains("last words"),
        "{sent}"
    );
}

#[test]
fn command_output_is_masked_before_it_is_cut_into_lines() {
    let secrets = vec![
        secret("vault/pem", b"alpha-secret-91\nbeta-secret-92"),
        secret("vault/a", SECRET_A.as_bytes()),
    ];
    let (mut r, mut s, base) = (Reducer::new(secrets, 0), engine(), Instant::now());
    let command = format!("curl https://user:hunter2synth@host.example/x && echo {SECRET_A}");
    let output = "one\ntwo\nalpha-secret-91\nbeta-secret-92\nfive\nsix\nseven\n";
    let frames = [
        call(1, "x-1", "bash", json!({"command": command})),
        result("x-1", "bash", true, output, json!({"exitCode": 7})),
    ];
    for event in events(&mut s, &frames) {
        r.event(&event, at(base, 0));
    }
    let lines = r.take(at(base, 1_000), 100);
    let sent = wire(&lines);
    for part in [
        "alpha-secret-91",
        "beta-secret-92",
        SECRET_A,
        "hunter2synth",
    ] {
        assert!(!sent.contains(part), "{part} leaked in {sent}");
    }
    let rows = rows(&lines);
    let row = rows.iter().find(|r| r["kind"] == "command").unwrap();
    assert_eq!(row["data"]["exit_code"], 7);
    assert_eq!(row["data"]["tail"].as_array().unwrap().len(), TAIL_LINES);
    assert_eq!(
        rows.iter().find(|r| r["data"]["phase"] == "end").unwrap()["data"]["failed"],
        true
    );
    assert_eq!(r.leaked(), Some("vault/a"));
}

#[test]
fn a_tool_the_module_does_not_know_shows_its_name_and_nothing_else() {
    let (mut r, mut s, base) = (reducer(), engine(), Instant::now());
    let frames = [
        call(
            1,
            "m-1",
            "mystery",
            json!({"note": "payload-in-4242", "api_key": "k-4242"}),
        ),
        result(
            "m-1",
            "mystery",
            false,
            "payload-out-4242",
            json!({"blob": "payload-details-4242"}),
        ),
        json!({"type": "tool_call", "id": "t1", "call": "c1", "tool": "mystery", "arguments": {"x": "payload-frame-4242"}}),
    ];
    for event in events(&mut s, &frames) {
        r.event(&event, at(base, 0));
    }
    let lines = r.take(at(base, 1_000), 100);
    assert_eq!(kinds(&lines), ["text", "step", "step"]);
    let sent = wire(&lines);
    assert!(!sent.contains("4242") && sent.contains("mystery"), "{sent}");
}

#[test]
fn a_secret_of_arbitrary_bytes_is_masked_where_it_shows_and_reported() {
    let value: Vec<u8> = [&[0xff, 0xfe][..], b"db-pass-0042"].concat();
    let mut r = Reducer::new(vec![secret("vault/db", &value)], 0);
    let base = Instant::now();
    let shown = String::from_utf8_lossy(&value).into_owned();
    r.event(
        &Event::Piece {
            answer: "1".into(),
            text: format!("the password is {shown} ok "),
        },
        at(base, 0),
    );
    assert_eq!(r.leaked(), Some("vault/db"));
    let sent = wire(&r.take(at(base, 1_000), 100));
    assert!(
        !sent.contains("db-pass-0042") && sent.contains("the password is"),
        "{sent}"
    );
}

#[test]
fn the_core_gets_a_contiguous_sequence_and_a_full_outbox_waits() {
    let (mut r, mut s, base) = (Reducer::new(vec![], 41), engine(), Instant::now());
    for n in 0..20 {
        let frames = [call(n + 1, &format!("c{n}"), "read", json!({"path": "a"}))];
        for event in events(&mut s, &frames) {
            r.event(&event, at(base, 0));
        }
    }
    let first = r.take(at(base, 0), 3);
    let second = r.take(at(base, 0), 3);
    let seqs: Vec<i64> = first.iter().chain(&second).map(|l| l.seq).collect();
    assert_eq!(seqs, (42..48).collect::<Vec<_>>());

    let mut outbox = Outbox::default();
    let mut r = Reducer::new(vec![], 0);
    for n in 0..(UNACKED + READY + 10) {
        r.event(&Event::Line(json!({"type": "message", "id": "m", "message": {"role": "assistant", "timestamp": n,
            "content": [{"type": "toolCall", "id": format!("c{n}"), "name": "read", "arguments": {}}]}}).to_string()), at(base, 0));
        outbox.fill(&mut r, at(base, 0));
    }
    assert_eq!((outbox.room(), r.full(), outbox.due(&r)), (0, true, None));
    assert_eq!(outbox.batch().len(), BATCH);
    let posted: Vec<i64> = outbox.batch().iter().map(|l| l.seq).collect();
    assert_eq!(
        posted,
        (1..=i64::try_from(BATCH).unwrap()).collect::<Vec<_>>()
    );
    outbox.acked(BATCH);
    outbox.fill(&mut r, at(base, 0));
    assert_eq!(outbox.batch()[0].seq, i64::try_from(BATCH).unwrap() + 1);
}

#[test]
fn closing_sends_what_is_left_and_the_end_row_last() {
    let (mut r, base) = (reducer(), Instant::now());
    r.event(
        &Event::Piece {
            answer: "1".into(),
            text: "almost done".into(),
        },
        at(base, 0),
    );
    r.close(
        Ended {
            pull_request: Some("https://git.example/pr/1".into()),
            branch: Some("work/1".into()),
            files: vec!["a.rs".into()],
            pictures: vec![],
            numbers: vec![Number {
                value: format!("1 {SECRET_A}"),
                source: "sheet".into(),
            }],
        },
        at(base, 100),
    );
    r.event(
        &Event::Piece {
            answer: "1".into(),
            text: "ignored".into(),
        },
        at(base, 110),
    );
    assert!(!r.done());
    let lines = r.take(at(base, 120), 100);
    assert_eq!(kinds(&lines), ["text", "end"]);
    assert!(r.done() && r.due().is_none());
    let sent = wire(&lines);
    assert!(
        sent.contains("almost done") && !sent.contains(SECRET_A) && !sent.contains("ignored"),
        "{sent}"
    );
}

#[tokio::test]
async fn a_post_retries_the_same_masked_rows_until_accepted() {
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use tokio::sync::mpsc;
    use uuid::Uuid;
    let held = Held {
        run: Uuid::new_v4(),
        claim: Uuid::new_v4(),
    };
    let (tx, mut rx) = mpsc::channel::<Value>(3);
    let app = Router::new()
        .route(
            &format!("/api/lina/node/runs/{}/activity", held.run),
            post(
                |State(tx): State<mpsc::Sender<Value>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    assert_eq!(headers["authorization"], "Bearer sample");
                    tx.send(body).await.unwrap();
                    match tx.capacity() {
                        2 => StatusCode::BAD_GATEWAY,
                        1 => StatusCode::NO_CONTENT,
                        _ => StatusCode::CONFLICT,
                    }
                },
            ),
        )
        .with_state(tx);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core = Core::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "sample".into(),
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let given: Given = serde_json::from_value(json!({"run":held.run,"claim":held.claim,"task":Uuid::new_v4(),"brief":"check","activity_after":9,"supports_command_until":true})).unwrap();
    let now = at(Instant::now(), 0);
    let mut r = Reducer::for_run(&given, now.at + Duration::from_secs(90));
    let mut s = engine();
    for event in events(
        &mut s,
        &[
            part("part1", "start", "first", 0),
            moved("part1", "first", "second", "unavailable"),
            part("part1", "end", "second", 123),
            json!({"type":"command_declared", "call":"c"}),
            call(1, "c", "bash", json!({"command":"check", "timeout":60})),
            json!({"type":"command_started", "call":"c", "until":now.unix+60}),
            result(
                "c",
                "bash",
                false,
                "OTP 948215\n3 checks complete",
                json!({}),
            ),
        ],
    ) {
        r.event(&event, now);
    }
    let mut out = Outbox::default();
    out.fill(&mut r, now);
    assert!(out.send(&core, held).await.unwrap_err().away());
    assert_eq!(out.send(&core, held).await.unwrap(), Posted::Taken);
    assert!(out.batch().is_empty());
    r.close(Ended::default(), now);
    out.fill(&mut r, now);
    assert_eq!(out.send(&core, held).await.unwrap(), Posted::Stale);
    assert!(!out.batch().is_empty());
    let payload = rx.recv().await.unwrap();
    assert_eq!(payload, rx.recv().await.unwrap());
    assert_eq!(payload["claim"], held.claim.to_string());
    assert_eq!(payload["lines"][0]["seq"], 10);
    assert_eq!(
        payload["lines"][1]["data"],
        json!({"id":"part1","from":"first","to":"second","reason":"unavailable"})
    );
    assert_eq!(payload["lines"][2]["data"]["tokens"], 123);
    assert_eq!(payload["lines"][4]["data"]["command_until"], now.unix + 60);
    assert!(!payload.to_string().contains("948215"));
    assert!(payload.to_string().contains("3 checks complete"));
    server.abort();
}

#[test]
fn edits_use_the_files_and_counts_from_the_result() {
    let mut r = reducer();
    let now = at(Instant::now(), 0);
    let files = json!({"perFileResults":[{"path":"src/a", "diff":" context\n-old\n+new\n+next"},{"path":"src/b", "diff":"+added"}]});
    for event in events(
        &mut engine(),
        &[
            call(1, "e", "edit", json!({"input":"hidden"})),
            result("e", "edit", false, "ok", files),
        ],
    ) {
        r.event(&event, now);
    }
    let rows = rows(&r.take(now, 100));
    assert_eq!(
        rows[3]["data"],
        json!({"path":"src/a","added":2,"removed":1})
    );
    assert_eq!(
        rows[4]["data"],
        json!({"path":"src/b","added":1,"removed":0})
    );
}

#[test]
fn resume_keeps_usage_and_counts_each_normalized_token_once() {
    let given: Given = serde_json::from_value(json!({
        "run":uuid::Uuid::new_v4(), "claim":uuid::Uuid::new_v4(), "task":uuid::Uuid::new_v4(),
        "brief":"Review", "activity_after":8,"activity_usage":{"a":1200,"b":0}
    }))
    .unwrap();
    let base = Instant::now();
    for (input, cache_read, cache_write) in [(128, 8192, 0), (128, 0, 8192), (8320, 0, 0)] {
        let mut r = Reducer::for_run(&given, base);
        assert_eq!(r.due(), None);
        assert!(r.take(at(base, 300), 100).is_empty());
        for (model, input, output, cache_read, cache_write) in
            [("a", input, 32, cache_read, cache_write), ("c", 0, 0, 0, 0)]
        {
            r.event(
                &Event::Usage(Usage {
                    model: model.into(),
                    input,
                    output,
                    cache_read,
                    cache_write,
                    cost: None,
                    started_at: 1,
                    duration_ms: 1,
                    first_token_ms: None,
                    failed: false,
                    measured: true,
                    provided: vec![
                        lina_core::wire::frame::TokenField::Input,
                        lina_core::wire::frame::TokenField::Output,
                    ],
                    prompt_tokens: None,
                    reasoning_effort: None,
                    selection: None,
                    subagent: false,
                    compaction: false,
                    cache: None,
                    request: None,
                    response_model: None,
                    failure: None,
                    status: None,
                }),
                at(base, 400),
            );
        }
        let got = rows(&r.take(at(base, 700), 100));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["seq"], 9);
        assert_eq!(got[0]["data"], json!({"model":"a", "tokens":9552}));
        assert_eq!(got[1]["data"], json!({"model":"c", "tokens":0}));
    }
}

#[test]
fn masked_words_do_not_join_different_messages_or_show_part_of_a_phrase() {
    let mut r = Reducer::new(vec![secret("phrase", b"sample pass phrase")], 0);
    let base = Instant::now();
    for answer in ["1800000000002", "1800000010019"] {
        r.event(
            &Event::Piece {
                answer: answer.into(),
                text: "checking sample pass phrase".into(),
            },
            at(base, 0),
        );
    }
    let lines = rows(&r.take(at(base, 1000), 100));
    assert_eq!(lines.len(), 2);
    assert_ne!(lines[0]["data"]["message"], lines[1]["data"]["message"]);
    for line in lines {
        assert_eq!(line["data"]["text"], "checking ");
    }
    assert_eq!(r.leaked(), Some("phrase"));
}

#[test]
fn a_batch_fits_the_http_body_limit_even_with_multibyte_text() {
    let mut r = reducer();
    let base = Instant::now();
    for n in 1..=25 {
        r.event(
            &Event::Piece {
                answer: n.to_string(),
                text: "\u{5b57} ".repeat(16000),
            },
            at(base, 0),
        );
    }
    let mut out = Outbox::default();
    out.fill(&mut r, at(base, 1000));
    let mut ids = Vec::new();
    while !out.batch().is_empty() {
        let batch = out.batch();
        assert!(wire(batch).len() <= 1024 * 1024);
        ids.extend(batch.iter().map(|line| line.seq));
        let count = batch.len();
        out.acked(count);
    }
    assert_eq!(ids, (1..=25).collect::<Vec<_>>());
}

#[test]
fn the_prompt_total_includes_cache_and_missing_counts_stay_unknown() {
    let parts = [Some(128), Some(4096), Some(4096)];
    assert_eq!(measured_tokens(Some(8320), parts, Some(32)), Some(8352));
    assert_eq!(measured_tokens(None, parts, Some(32)), Some(8352));
    assert_eq!(
        measured_tokens(Some(8320), [Some(8320), Some(8192), None], Some(32)),
        Some(8352)
    );
    assert_eq!(
        measured_tokens(None, [Some(128), Some(8192), None], Some(32)),
        Some(8352)
    );
    assert_eq!(
        measured_tokens(None, [None, Some(123), None], None),
        Some(123)
    );
    assert_eq!(measured_tokens(Some(0), [None; 3], None), Some(0));
    assert_eq!(measured_tokens(None, [None; 3], Some(0)), Some(0));
    assert_eq!(measured_tokens(None, [None; 3], None), None);
}

#[test]
fn a_reassigned_parts_retry_precedes_its_start_and_survives_the_next_batch() {
    let mut r = reducer();
    let mut s = engine();
    let now = at(Instant::now(), 0);
    let mut feed = |r: &mut Reducer, frames: &[Value]| {
        for event in events(&mut s, frames) {
            r.event(&event, now);
        }
    };
    feed(
        &mut r,
        &[
            part("part1", "start", "first", 0),
            moved("part1", "first", "second", "unavailable"),
            part("part1", "end", "second", 123),
            moved("part2", "first", "third", "check_failed"),
        ],
    );
    let mut sent = rows(&r.take(now, 100));
    assert_eq!(sent[3]["kind"], "retry");
    feed(
        &mut r,
        &[
            part("part2", "start", "third", 0),
            part("part2", "failed", "third", 47),
        ],
    );
    sent.extend(rows(&r.take(now, 100)));
    let expected: Value = serde_json::from_str(include_str!(
        "../../../../core/tests/fixtures/activity/routing.json"
    ))
    .unwrap();
    assert_eq!(Value::Array(sent), expected);
}

#[test]
fn each_version_of_the_progress_file_is_one_text_named_after_it_and_a_secret_in_it_never_leaves() {
    let base = Instant::now();
    let mut r = reducer();
    r.progress("Done: step 1.\nLeft: step 2.\n", at(base, 0));
    r.progress(
        &format!("Done: step 1, step 2 with {SECRET_A}.\n"),
        at(base, 10),
    );
    let sent = r.take(at(base, 400), BATCH);
    let texts: Vec<_> = rows(&sent)
        .into_iter()
        .filter(|row| row["kind"] == "text")
        .map(|row| (row["data"]["message"].clone(), row["data"]["text"].clone()))
        .collect();
    assert_eq!(texts.len(), 2);
    assert!(texts.iter().all(|(message, _)| message == "PROGRESS.md"));
    assert_eq!(texts[0].1, "Done: step 1.\nLeft: step 2.\n");
    assert!(!wire(&sent).contains(SECRET_A));
    assert_eq!(r.leaked(), Some("vault/a"));
}

/// lina#1660: each step of a running part's own progress is another `start` row of that part, on the model it asks now,
/// so the core reads its quiet time apart from its siblings'. A part that ended or never started adds no row.
#[test]
fn a_part_s_own_progress_is_a_start_row_of_that_part_and_nothing_after_its_end() {
    let mut r = reducer();
    let mut s = engine();
    let now = at(Instant::now(), 0);
    let progress =
        |id: &str, tokens: u64| json!({"type": "subagent_progress", "id": id, "tokens": tokens});
    for event in events(
        &mut s,
        &[
            part("A", "start", "first", 0),
            progress("A", 5),
            moved("A", "first", "second", "unavailable"),
            progress("A", 8),
            progress("ghost", 1),
            part("A", "end", "second", 9),
            progress("A", 10),
        ],
    ) {
        r.event(&event, now);
    }
    let said: Vec<_> = rows(&r.take(now, 100))
        .into_iter()
        .filter(|row| row["kind"] == "subagent")
        .map(|row| {
            let d = &row["data"];
            format!(
                "{} {} {} {}",
                d["id"].as_str().unwrap(),
                d["state"].as_str().unwrap(),
                d["model"].as_str().unwrap(),
                d["tokens"]
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            "A start first 0",
            "A start first 5",
            "A start second 8",
            "A end second 9"
        ]
    );
}

#[test]
fn a_signed_in_browser_shows_the_page_it_is_on_and_each_page_it_visited() {
    let (mut r, base) = (reducer(), Instant::now());
    r.page("https://shop.example/orders", at(base, 0));
    let first = rows(&r.take(at(base, 0), 100));
    r.page("https://shop.example/account", at(base, 1_000));
    let second = rows(&r.take(at(base, 1_000), 100));
    r.close(Ended::default(), at(base, 2_000));
    let last = rows(&r.take(at(base, 2_000), 100));

    let said = |rows: &[Value]| -> Vec<Value> {
        rows.iter()
            .map(|row| {
                let data = &row["data"];
                json!([row["kind"], data["phase"], data["intent"], data["address"]])
            })
            .collect()
    };
    let account = "https://shop.example/account";
    assert_eq!(
        said(&first),
        [
            json!(["step", "start", "https://shop.example/orders", null]),
            json!(["source", null, null, "https://shop.example/orders"]),
        ]
    );
    // The open step names the page the browser is on now, so the one before it ends first.
    assert_eq!(
        said(&second),
        [
            json!(["step", "end", null, null]),
            json!(["step", "start", account, null]),
            json!(["source", null, null, account]),
        ]
    );
    assert_eq!(first[0]["data"]["id"], second[0]["data"]["id"]);
    assert_eq!(second[1]["data"]["id"], last[0]["data"]["id"]);
    assert_eq!(last[0]["data"]["phase"], "end");

    // A value of the vault in an address stays out of both rows.
    let mut r = reducer();
    r.page(&format!("https://shop.example/{SECRET_A}"), at(base, 0));
    let lines = r.take(at(base, 0), 100);
    assert_eq!(kinds(&lines), ["step", "source"]);
    assert!(!wire(&lines).contains(SECRET_A), "{}", wire(&lines));
}

#[test]
fn a_secret_in_the_address_of_a_web_read_or_a_failed_one_is_found() {
    let base = Instant::now();
    let held = format!("https://news.example/feed?key={SECRET_A}");
    let read = |facts: Value| {
        let mut frame = json!({"tool": "read", "call": "c1", "source": "https://news.example/old"});
        let given = facts.as_object().unwrap().clone();
        frame.as_object_mut().unwrap().extend(given);
        frame
    };
    for (frame, found) in [
        (
            json!({"type": "read", "kind": "web_page", "text": "News", "final_url": held}),
            true,
        ),
        (
            json!({"type": "read_failed", "code": "not_found", "source": held}),
            true,
        ),
        (
            json!({"type": "read_failed", "code": "not_found", "final_url": held}),
            true,
        ),
        (json!({"type": "read_failed", "code": "not_found"}), false),
    ] {
        let mut r = reducer();
        for event in events(&mut engine(), &[read(frame.clone())]) {
            r.event(&event, at(base, 0));
        }
        assert_eq!(r.leaked(), found.then_some("vault/a"), "{frame}");
    }
}
