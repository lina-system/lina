use lina_core::goals::{self, GoalId, Proof, ProofKind, RunId, verify};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Core, Harness, ScriptedRunner, Store, TaskOpts, queue_one, run_state, shared};

const COMMAND: &str =
    r#"{"command": {"argv": ["make", "test"], "timeout_secs": 30, "stdout": "ok"}}"#;
const RESULT: &str = "result: done\nstands: The report is ready.\nnext: Review it.\n";
const MATCHING: &str = "proof 1: passed 3, failed 0, by make test\n";

async fn command_run(store: &Store) -> (GoalId, RunId) {
    let (goal, _, run) = queue_one(
        store,
        "Check the report",
        TaskOpts {
            done_when: COMMAND,
            proof: vec![Proof {
                kind: ProofKind::Test,
                what: "The report tests pass".into(),
            }],
            ..TaskOpts::default()
        },
    )
    .await;
    (goal, run)
}

async fn report(node: &ScriptedRunner, run: RunId, proof: &str) -> Value {
    let poll = node.poll(1, &[]).await;
    assert_eq!(poll["run"]["run"], json!(run.0), "{poll}");
    json!({"claim": poll["run"]["claim"], "cause": "exit", "exit_code": 0,
        "result": format!("{RESULT}{proof}"), "head": null, "checks": true})
}

fn conforms(path: &str, response: bool, body: &Value) {
    static SPEC: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let spec = SPEC.get_or_init(|| {
        serde_norway::from_str(include_str!(
            "../../../contracts/openapi/platform-node.yaml"
        ))
        .unwrap()
    });
    let op = &spec["paths"][format!("/runs/{{run}}/{path}")]["post"];
    let message = if response {
        &op["responses"]["200"]
    } else {
        &op["requestBody"]
    };
    let reference = message["content"]["application/json"]["schema"]["$ref"]
        .as_str()
        .unwrap();
    let mut schema = json!({"$ref": reference, "components": spec["components"]});
    fn nullable(value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(nullable),
            Value::Object(fields) => {
                if fields.remove("nullable") == Some(Value::Bool(true)) {
                    let original = std::mem::take(fields);
                    fields.insert("anyOf".into(), json!([original, {"type":"null"}]));
                }
                fields.values_mut().for_each(nullable);
            }
            _ => {}
        }
    }
    nullable(&mut schema);
    jsonschema::draft7::new(&schema)
        .unwrap()
        .validate(body)
        .unwrap();
}

async fn post(
    node: &ScriptedRunner,
    run: RunId,
    path: &str,
    body: &Value,
    expected: StatusCode,
) -> reqwest::Response {
    if expected.is_success() {
        conforms(path, false, body);
    }
    let response = node
        .client
        .post(format!("{}/runs/{}/{path}", node.base, run.0))
        .bearer_auth(&node.token)
        .json(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{path} for {}: {body}", run.0);
    response
}

async fn request(node: &ScriptedRunner, run: RunId, end: &Value, spec: &str) -> Value {
    let check: Value = post(node, run, "end", end, StatusCode::OK)
        .await
        .json()
        .await
        .unwrap();
    conforms("end", true, &check);
    assert_eq!(check["spec"], spec);
    assert_eq!(
        check["fingerprint"],
        base16ct::lower::encode_string(&Sha256::digest(spec.as_bytes()))
    );
    assert_eq!(check.get("head"), Some(&end["head"]));
    check
}

fn reply(check: &Value, observation: Value) -> Value {
    json!({"check_id": check["check_id"], "fingerprint": check["fingerprint"],
        "head": check["head"], "observation": observation})
}

fn passed() -> Value {
    json!({"kind": "command", "exit_code": 0, "stdout_matches": true})
}

#[tokio::test]
async fn offline_checks_keep_the_setup_reason_and_the_command_verdict() {
    let h = Harness::new("offline_checks").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let reason = "sockets denied: lo SIOCSIFFLAGS failed (errno 1)";
    for (code, state) in [(0, "proven"), (23, "rejected")] {
        let (_, run) = command_run(&h.store).await;
        let end = report(&node, run, MATCHING).await;
        let check = request(&node, run, &end, COMMAND).await;
        let observation = json!({
            "kind": "offline_command", "exit_code": code, "stdout_matches": true, "reason": reason
        });
        let answer = reply(&check, observation);
        post(&node, run, "check", &answer, StatusCode::NO_CONTENT).await;
        let (cause, ..) = h.reaches(run, state).await;
        assert!(cause.contains(reason), "{cause}");
        if code != 0 {
            assert!(cause.contains("code 23"), "{cause}");
        }
    }
}

async fn missing(h: &Harness, run: RunId) -> Vec<String> {
    h.shared(async |tx| goals::proof_missing(tx, run).await)
        .await
}

#[tokio::test]
async fn an_incomplete_checkout_is_rejected_once_even_after_a_successful_exit() {
    let (db, store, model) = super::env("incomplete_checkout").await;
    let mut core = Core::start(&db, &model);
    let (_, token) = super::join_machine(&store, "worker").await;
    let node = ScriptedRunner::of(&core, token);
    let reason = "could not verify a clean task folder at the pushed commit";
    let mut tasks = Vec::new();
    for cause in ["exit", "stopped"] {
        let opts = TaskOpts {
            kind: goals::TaskKind::Code {
                repo: "example/repo".into(),
                base: None,
            },
            done_when: COMMAND,
            ..TaskOpts::default()
        };
        let (_, task, run) = queue_one(&store, cause, opts).await;
        let mut end = report(&node, run, MATCHING).await;
        end["cause"] = json!(cause);
        end["head"] = json!("a".repeat(40));
        end["incomplete_checkout"] = json!(true);
        post(&node, run, "end", &end, StatusCode::NO_CONTENT).await;
        let (recorded, exit, _, head) = super::reaches(&store, run, "rejected").await;
        assert_eq!(recorded, reason);
        assert_eq!(exit, Some(0));
        assert_eq!(json!(head), end["head"]);
        post(&node, run, "end", &end, StatusCode::CONFLICT).await;
        let reviewer = super::AgentId::new("alpha");
        assert!(
            !shared(&store, async |tx| {
                goals::run_verdict(tx, run, &reviewer, goals::Verdict::Accepted, "review").await
            })
            .await
        );
        tasks.push(task);
    }
    core.terminate();
    let _driver = Core::start_with_args(&db, &model, super::server::GOAL_DRIVER_ON);
    for task in tasks {
        let rows = super::eventually("no follow-up", async || {
            let rows = shared(&store, async |tx| {
                Ok(tx.query("SELECT state, started_by, brief FROM goals.runs WHERE task_id = $1 ORDER BY attempt", &[&task.0]).await?)
            }).await;
            (rows.len() > 1).then_some(rows)
        }).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].get::<_, &str>("state"), "queued");
        assert_eq!(rows[1].get::<_, &str>("started_by"), "rule");
        assert!(rows[1].get::<_, &str>("brief").contains(reason));
    }
}

#[tokio::test]
async fn only_the_assigned_node_can_supply_the_requested_proof_once() {
    let h = Harness::new("run_check_binding").await;
    let (machine, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let (_, other_token) = h.join("other").await;
    let other = h.scripted(&other_token);
    let (_, run) = command_run(&h.store).await;
    let mut end = report(&node, run, MATCHING).await;
    end["head"] = json!("b".repeat(40));
    let check = request(&node, run, &end, COMMAND).await;
    assert_eq!(request(&node, run, &end, COMMAND).await, check);
    let mut stale = end.clone();
    stale["claim"] = json!(Uuid::new_v4());
    post(&node, run, "end", &stale, StatusCode::CONFLICT).await;
    post(&other, run, "end", &end, StatusCode::CONFLICT).await;

    let answer = reply(&check, passed());
    post(&other, run, "check", &answer, StatusCode::CONFLICT).await;
    post(
        &node,
        RunId(Uuid::new_v4()),
        "check",
        &answer,
        StatusCode::CONFLICT,
    )
    .await;
    for (key, wrong) in [
        ("check_id", json!(Uuid::new_v4())),
        ("fingerprint", json!("0".repeat(64))),
        ("head", json!("a".repeat(40))),
        ("head", Value::Null),
        (
            "observation",
            json!({"kind": "get", "status": 200, "body_matches": true}),
        ),
    ] {
        let mut invalid = answer.clone();
        invalid[key] = wrong;
        post(&node, run, "check", &invalid, StatusCode::CONFLICT).await;
    }
    let row = h.shared(async |tx| {
        let sql = "SELECT node_id, check_id, kind, head, floor(extract(epoch FROM deadline))::bigint AS deadline,
            deadline > now() AS live, observation IS NULL AS pending FROM goals.run_checks WHERE run_id = $1";
        Ok(tx.query_one(sql, &[&run.0]).await?)
    }).await;
    assert_eq!(row.get::<_, Uuid>("node_id"), machine.0);
    assert_eq!(json!(row.get::<_, Uuid>("check_id")), check["check_id"]);
    assert_eq!(row.get::<_, &str>("kind"), "command");
    assert_eq!(check["head"], row.get::<_, &str>("head"));
    assert_eq!(
        row.get::<_, i64>("deadline"),
        check["deadline"].as_i64().unwrap()
    );
    assert!(row.get::<_, bool>("live"));
    assert!(row.get::<_, bool>("pending"));
    assert_eq!(h.run_state(run).await, "checking");
    assert!(!missing(&h, run).await.is_empty());

    post(&node, run, "check", &answer, StatusCode::NO_CONTENT).await;
    h.reaches(run, "proven").await;
    post(&node, run, "check", &answer, StatusCode::NO_CONTENT).await;
    post(&other, run, "check", &answer, StatusCode::CONFLICT).await;
    let mut changed = answer;
    changed["observation"]["exit_code"] = json!(1);
    post(&node, run, "check", &changed, StatusCode::CONFLICT).await;
    let stored: Value = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT observation FROM goals.run_checks WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get(0))
        })
        .await;
    assert_eq!(stored, passed());
    assert!(missing(&h, run).await.is_empty());
    assert_eq!(h.run_state(run).await, "proven");
}

#[tokio::test]
async fn the_observed_command_and_the_report_must_both_pass_and_name_the_same_test() {
    let h = Harness::new("run_check_command").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    for (proof, observation, state) in [
        (
            "proof 1: passed 3, failed 0, by make lint\n",
            passed(),
            "unverified",
        ),
        ("proof 1: passed 3, failed 0\n", passed(), "unverified"),
        ("", passed(), "unverified"),
        (
            MATCHING,
            json!({"kind": "command", "exit_code": 1, "stdout_matches": true}),
            "rejected",
        ),
        (
            MATCHING,
            json!({"kind": "command", "exit_code": 0, "stdout_matches": false}),
            "rejected",
        ),
        (
            MATCHING,
            json!({"kind": "unavailable", "reason": "make was not installed"}),
            "unverified",
        ),
    ] {
        let (goal, run) = command_run(&h.store).await;
        let end = report(&node, run, proof).await;
        let check = request(&node, run, &end, COMMAND).await;
        let answer = reply(&check, observation);
        post(&node, run, "check", &answer, StatusCode::NO_CONTENT).await;
        h.reaches(run, state).await;
        if state == "rejected" {
            h.shared(async |tx| goals::goal_stop(tx, goal, "case complete").await)
                .await;
        }
        assert!(!missing(&h, run).await.is_empty(), "{proof} {answer}");
    }
}

#[tokio::test]
async fn a_node_without_checks_cannot_prove_a_run_with_reported_counts() {
    let h = Harness::new("run_check_legacy").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let (_, run) = command_run(&h.store).await;
    let taken = node.poll(1, &[]).await;
    assert_eq!(taken["run"]["run"], json!(run.0));
    let claim = taken["run"]["claim"].as_str().unwrap();
    assert_eq!(
        node.end(&run.0.to_string(), claim, &format!("{RESULT}{MATCHING}"))
            .await,
        StatusCode::NO_CONTENT
    );
    h.reaches(run, "unverified").await;
    assert!(!missing(&h, run).await.is_empty());
    let pending = h
        .shared(async |tx| {
            tx.query_opt(
                "SELECT check_id FROM goals.run_checks WHERE run_id = $1",
                &[&run.0],
            )
            .await
            .map_err(Into::into)
        })
        .await;
    assert!(pending.is_none());
}

#[tokio::test]
async fn a_pending_check_survives_restart_and_expires_without_accepting_late_proof() {
    let (db, store, model) = super::env("run_check_restart").await;
    let mut core = Core::start(&db, &model);
    let (_, token) = super::join_machine(&store, "worker").await;
    let node = ScriptedRunner::of(&core, &token);
    let (_, run) = command_run(&store).await;
    let end = report(&node, run, MATCHING).await;
    let check = request(&node, run, &end, COMMAND).await;
    core.terminate();
    core = Core::start(&db, &model);
    let node = ScriptedRunner::of(&core, &token);
    verify::one(&store, &core.home, run, None).await.unwrap();
    assert_eq!(run_state(&store, run).await, "checking");
    assert_eq!(request(&node, run, &end, COMMAND).await, check);
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let expire =
        "UPDATE goals.run_checks SET deadline = now() - interval '1 second' WHERE run_id = $1";
    assert_eq!(owner.execute(expire, &[&run.0]).await.unwrap(), 1);
    let late = reply(&check, passed());
    post(&node, run, "check", &late, StatusCode::CONFLICT).await;
    verify::one(&store, &core.home, run, None).await.unwrap();
    assert_eq!(run_state(&store, run).await, "unverified");
    post(&node, run, "check", &late, StatusCode::CONFLICT).await;
    assert!(
        !shared(&store, async |tx| goals::proof_missing(tx, run).await)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn file_and_get_observations_must_meet_every_condition() {
    const FILE: &str = r#"{"file":{"path":"report.json","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","json":{"field":"ready","value":true}}}"#;
    const URL: &str = r#"{"url":{"url":"https://example.org/report","status":200,"body":"ready"}}"#;
    let h = Harness::new("run_check_observations").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let file = |hash: &str, matches: bool| json!({"kind": "file", "sha256": hash.repeat(64), "json_matches": matches});
    let get = |status: u16, matches: bool| json!({"kind": "get", "status": status, "body_matches": matches});
    for (done_when, observation, state) in [
        (FILE, file("a", true), "proven"),
        (FILE, file("b", true), "rejected"),
        (FILE, file("a", false), "rejected"),
        (URL, get(200, true), "proven"),
        (URL, get(404, true), "rejected"),
        (URL, get(200, false), "rejected"),
    ] {
        let (goal, _, run) = h
            .queue_one(
                "Check the report",
                TaskOpts {
                    done_when,
                    ..TaskOpts::default()
                },
            )
            .await;
        let end = report(&node, run, "").await;
        let check = request(&node, run, &end, done_when).await;
        let answer = reply(&check, observation);
        post(&node, run, "check", &answer, StatusCode::NO_CONTENT).await;
        h.reaches(run, state).await;
        if state == "rejected" {
            h.shared(async |tx| goals::goal_stop(tx, goal, "case complete").await)
                .await;
        }
    }
}

#[tokio::test]
async fn the_node_checks_the_file_in_the_workers_folder_without_uploading_it() {
    let h = Harness::new("node_checks_work").await;
    let (_, token) = h.join("worker").await;
    let (_, _, run) = h.queue_one("Check the generated file", TaskOpts {
        done_when: r#"{"file":{"path":"private.json","json":{"field":"ready","value":null}}}"#,
        brief: r#"echo '{"ready":null,"note":"local only"}' > private.json
printf 'result: done\nstands: File written.\nnext: Review it.\n' > RESULT.md
"#,
        ..TaskOpts::default()
    }).await;
    let _runner = h.runner("machine", &token, 1, &[]);
    h.reaches(run, "proven").await;
    assert_eq!(measured(&h, run).await, None);
    let observation: Value = h
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "SELECT observation FROM goals.run_checks WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            Ok(row.get(0))
        })
        .await;
    assert_eq!(observation["json_matches"], true);
    assert!(!observation.to_string().contains("local only"));
}

#[tokio::test]
async fn container_slot_reports_the_inner_command_and_usage_to_the_core() {
    use std::fs;

    let h = Harness::new("slot_usage").await;
    let state = h.dir("runtime");
    let group = state.join("cgroup");
    fs::create_dir_all(&group).unwrap();
    fs::write(
        group.join("memory.stat"),
        "anon 7340032\nfile 99999999\nshmem 1048576\n",
    )
    .unwrap();
    fs::write(group.join("cpu.stat"), "usage_usec 125000\n").unwrap();
    let runtime =
        super::container_slot::fake_container_runtime(&state, &state, &h.dir("runtime.log"));
    let (_, token) = h.join("worker").await;
    let (_, _, run) = h.queue_one("Measure the shell", TaskOpts {
        tool: Some("shell"),
        done_when: r#"{"nonempty_files":["notes.md"]}"#,
        brief: "sh -c 'git version' > notes.md\nprintf 'result: done\\nstands: Ready.\\nnext: Review it.\\nartifacts: notes.md\\n' > RESULT.md",
        ..Default::default()
    }).await;
    let _runner = h.runner(
        "machine",
        &token,
        1,
        &[
            "--container-image",
            "lina-slot:test",
            "--container-runtime",
            runtime.to_str().unwrap(),
        ],
    );
    h.reaches(run, "proven").await;
    let usage = measured(&h, run)
        .await
        .expect("container end report must include resources");
    assert_eq!(usage["class_key"], "git version");
    assert_eq!(usage["peak_anon_mib"], 8);
    assert_eq!(usage["cpu_secs"], 0.125);
    assert!(usage["wall_secs"].as_f64().unwrap() > 0.0);
}

#[tokio::test]
async fn container_slot_runs_command_checks_in_the_pinned_image_without_node_state() {
    use std::fs;

    let h = Harness::new("slot_command_check").await;
    let origin = super::lina_node::origin(&h.scratch.0);
    let state = h.dir("runtime");
    let log = h.dir("runtime.log");
    let image_bin = h.dir("image-bin");
    fs::create_dir_all(&image_bin).unwrap();
    super::write_executable(
        &image_bin.join("cargo"),
        "#!/bin/sh\nset -eu\ntest \"$1\" = test\ntest -f src/lib.rs\ntest -d \"$TMPDIR\"\ntest -d \"$HOME\"\nprintf '%s\\n' \"$TMPDIR\" > check-tmpdir\nprintf '%s\\n' \"$HOME\" > check-home\nprintf 'test result: ok. 2 passed; 0 failed; image-only-toolchain\\n'\n",
    );
    let base_rt = super::container_slot::fake_container_runtime(&state, &state, &log);
    let runtime = h.dir("image-container-rt");
    super::write_executable(
        &runtime,
        &format!(
            "#!/bin/sh\nset -eu\nSTATE=\"{state}\"\nif [ \"${{1:-}}\" = start ]; then\n  name=\"\"\n  for a in \"$@\"; do case \"$a\" in -*) ;; *) name=\"$a\" ;; esac; done\n  PATH=\"{image_bin}:$PATH\"\n  export PATH\n  case \"$name\" in\n    lina-check-*)\n      rc=0\n      \"{base_rt}\" \"$@\" || rc=$?\n      printf '%s\\n' \"$rc\" > \"$STATE/$name.exit\"\n      exit \"$rc\"\n      ;;\n  esac\nelif [ \"${{1:-}}\" = inspect ]; then\n  name=\"\"\n  for a in \"$@\"; do name=\"$a\"; done\n  rc=$(cat \"$STATE/$name.exit\")\n  rm -f \"$STATE/$name.exit\"\n  printf 'exited\\t%s\\t\\n' \"$rc\"\n  exit 0\nfi\nexec \"{base_rt}\" \"$@\"\n",
            state = state.display(),
            image_bin = image_bin.display(),
            base_rt = base_rt.display(),
        ),
    );

    let (machine, token) = h.join("worker").await;
    let (goal, task, run) = h
        .queue_one(
            "Build and test in slot image",
            TaskOpts {
                kind: goals::TaskKind::Code {
                    repo: origin.to_str().unwrap().into(),
                    base: None,
                },
                tool: Some("shell"),
                done_when: r#"{"command":{"argv":["cargo","test"],"timeout_secs":30,"stdout":"image-only-toolchain"}}"#,
                proof: vec![Proof {
                    kind: ProofKind::Test,
                    what: "cargo test passes in the run image".into(),
                }],
                brief: "mkdir -p src\nprintf 'pub fn ok() -> bool { true }\\n' > src/lib.rs\ngit add src/lib.rs\ngit commit -qm add-lib\nprintf 'result: done\\nstands: Tests pass.\\nnext: Review it.\\nproof 1: passed 2, failed 0, by cargo test\\n' > RESULT.md\n",
                ..Default::default()
            },
        )
        .await;
    let _runner = h.runner(
        "machine",
        &token,
        1,
        &[
            "--container-image",
            "lina-slot:test",
            "--container-runtime",
            runtime.to_str().unwrap(),
        ],
    );
    let (run_state, cause, ..) = super::eventually("check terminal state", async || {
        let (state, cause, exit_code, result, head) = super::run_info(&h.store, run).await;
        matches!(state.as_str(), "proven" | "unverified" | "rejected")
            .then_some((state, cause, exit_code, result, head))
    })
    .await;
    let node_dir = h.dir("machine");
    let task_root = h.task_dir("machine", task);
    let obs: Option<Value> = h
        .shared(async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT observation FROM goals.run_checks WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .map(|row| row.get(0)))
        })
        .await;
    assert_eq!(run_state, "unverified", "cause={cause} obs={obs:?}");
    assert_eq!(cause, "exit: the pushed branch needs review");
    assert_eq!(obs, Some(passed()));
    assert!(missing(&h, run).await.is_empty());
    let reviewer = super::AgentId::new("alpha");
    assert!(
        h.shared(async |tx| {
            goals::run_verdict(tx, run, &reviewer, goals::Verdict::Accepted, "review").await
        })
        .await,
        "code task with cargo test check must be accepted after container check passes"
    );
    let run_log = fs::read_to_string(&log).unwrap();
    let check_prefix = format!("create --name lina-check-{}-", run.0);
    let create_line = run_log
        .lines()
        .find(|line| line.starts_with(&check_prefix))
        .unwrap_or_else(|| panic!("expected check container create in log:\n{run_log}"));
    let node_id = super::owner::node_id_for_folder(&node_dir);
    for expected in [
        format!("--label lina.run={}", run.0),
        format!("--label lina.goal={}", goal.0),
        format!("--label lina.node={node_id}"),
        "--network none".to_owned(),
        "--cap-drop ALL".to_owned(),
        "--security-opt no-new-privileges".to_owned(),
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        format!(
            "target={}",
            fs::canonicalize(task_root.join("work")).unwrap().display()
        ),
        "cargo test".to_owned(),
    ] {
        assert!(
            create_line.contains(&expected),
            "missing `{expected}` in `{create_line}`"
        );
    }
    let slot_prefix = format!("create --name lina-slot-{}", run.0);
    let slot_line = run_log
        .lines()
        .find(|line| line.starts_with(&slot_prefix))
        .unwrap_or_else(|| panic!("expected slot container create in log:\n{run_log}"));
    let label_expires = |line: &str| -> i64 {
        line.split("--label lina.expires=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    let slot_expires = label_expires(slot_line);
    let check_expires = label_expires(create_line);
    assert_eq!(check_expires, slot_expires);
    assert!(
        slot_expires >= super::slot::unix_now() + 600 + 180,
        "slot_expires={slot_expires}"
    );
    assert!(
        !create_line.contains("-e PATH="),
        "check container must inherit image PATH: {create_line}"
    );
    for forbidden in [
        "state.json".to_owned(),
        "brief.md".to_owned(),
        "secrets".to_owned(),
        "outbound".to_owned(),
        "fetch.sock".to_owned(),
        "answers".to_owned(),
        format!(
            "source={},",
            fs::canonicalize(&task_root).unwrap().display()
        ),
        format!(
            "target={},",
            fs::canonicalize(&task_root).unwrap().display()
        ),
    ] {
        assert!(
            !create_line.contains(&forbidden),
            "check container must not mount `{forbidden}`: {create_line}"
        );
    }
    let work = task_root.join("work");
    let check_tmpdir = fs::read_to_string(work.join("check-tmpdir")).unwrap();
    let check_home = fs::read_to_string(work.join("check-home")).unwrap();
    let check_tmpdir = std::path::Path::new(check_tmpdir.trim());
    let check_home = std::path::Path::new(check_home.trim());
    assert!(!check_tmpdir.exists(), "private TMPDIR must be removed");
    assert!(!check_home.exists(), "private HOME must be removed");
    assert_eq!(check_tmpdir.parent(), check_home.parent());
    assert!(
        !fs::read_dir(&state)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("lina-check-")),
        "check container must be removed after the check finishes"
    );
    let _ = machine;
}

fn resources() -> Value {
    json!({"class_key": "cargo test", "peak_anon_mib": 1732, "cpu_secs": 4.25, "wall_secs": 2.5})
}

async fn measured(h: &Harness, run: RunId) -> Option<Value> {
    h.shared(async |tx| {
        let sql = "SELECT to_jsonb(u) - 'run_id' - 'finished_at' FROM goals.run_usage u WHERE run_id = $1";
        Ok(tx.query_opt(sql, &[&run.0]).await?.map(|row| row.get(0)))
    }).await
}

#[tokio::test]
async fn run_usage_follows_the_first_end_independently_of_checkout_rejection() {
    let h = Harness::new("run_usage_checkout").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    for (incomplete, measured_run) in [(false, false), (true, false), (false, true), (true, true)] {
        let opts = TaskOpts {
            kind: goals::TaskKind::Code {
                repo: "example/repo".into(),
                base: None,
            },
            done_when: COMMAND,
            ..TaskOpts::default()
        };
        let (_, _, run) = h.queue_one("Build", opts).await;
        let mut end = report(&node, run, MATCHING).await;
        end["head"] = json!("c".repeat(40));
        if incomplete {
            end["incomplete_checkout"] = json!(true);
            end["cause"] = json!("stopped");
        }
        if measured_run {
            end["resources"] = resources();
        }
        if incomplete {
            post(&node, run, "end", &end, StatusCode::NO_CONTENT).await;
            let (reason, exit, _, _) = h.reaches(run, "rejected").await;
            assert_eq!(
                reason,
                "could not verify a clean task folder at the pushed commit"
            );
            assert_eq!(exit, Some(0));
            post(&node, run, "end", &end, StatusCode::CONFLICT).await;
        } else {
            let (first, second) = tokio::join!(
                request(&node, run, &end, COMMAND),
                request(&node, run, &end, COMMAND)
            );
            assert_eq!(first, second);
            end["resources"] = resources();
            end["resources"]["peak_anon_mib"] = json!(9999);
            assert_eq!(request(&node, run, &end, COMMAND).await, first);
        }
        assert_eq!(measured(&h, run).await, measured_run.then(resources));
    }
}

#[tokio::test]
async fn run_usage_and_the_end_are_committed_together() {
    let h = Harness::new("run_usage_retry").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let (_, run) = command_run(&h.store).await;
    let mut end = report(&node, run, MATCHING).await;
    end["resources"] = resources();
    let mut stale = end.clone();
    stale["claim"] = json!(Uuid::new_v4());
    post(&node, run, "end", &stale, StatusCode::CONFLICT).await;
    let mut invalid = end.clone();
    invalid["resources"]["wall_secs"] = json!(0);
    post(&node, run, "end", &invalid, StatusCode::BAD_REQUEST).await;
    let (owner, connection) = tokio_postgres::connect(&h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
        .batch_execute("REVOKE INSERT ON goals.run_usage FROM lina_app")
        .await
        .unwrap();
    post(&node, run, "end", &end, StatusCode::INTERNAL_SERVER_ERROR).await;
    assert_eq!(h.run_state(run).await, "running");
    assert_eq!(measured(&h, run).await, None);
    owner
        .batch_execute("GRANT INSERT ON goals.run_usage TO lina_app")
        .await
        .unwrap();
    request(&node, run, &end, COMMAND).await;
    assert_eq!(measured(&h, run).await, Some(resources()));
}

async fn status_page(body: &'static str) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/status", axum::routing::get(move || async move { body }));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, task)
}

fn file_and_url_spec(url: &str) -> String {
    json!({
        "all": [
            {"file": {"path": "report.json", "json": {"field": "ready", "value": true}}},
            {"url": {"url": url, "status": 200, "body": "ready"}}
        ]
    })
    .to_string()
}

fn file_and_source_proof(url: &str) -> Vec<Proof> {
    vec![
        Proof {
            kind: ProofKind::File,
            what: "report.json".into(),
        },
        Proof {
            kind: ProofKind::Source,
            what: url.into(),
        },
    ]
}

fn reply_at(check: &Value, index: usize, observation: Value) -> Value {
    json!({
        "check_id": check["check_id"],
        "fingerprint": check["fingerprint"],
        "head": check["head"],
        "index": index,
        "observation": observation,
    })
}

#[tokio::test]
async fn a_result_with_file_and_status_page_checks_requires_both_observations_and_all_proofs() {
    let h = Harness::new("run_check_two_checks").await;
    let (_, token) = h.join("worker").await;
    let (addr, server) = status_page("ready").await;
    let live_url = format!("http://page.lina.test:{}/status", addr.port());
    // It keeps its port and drops every connection. A port that nobody holds can go to a server of another test.
    let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    let dead_page = tokio::spawn(async move {
        loop {
            drop(dead_listener.accept().await);
        }
    });
    let dead_url = format!("http://page.lina.test:{}/status", dead_addr.port());
    let _runner = h.runner("machine", &token, 1, &[]);

    for (name, url, file_body, report_proof, expected) in [
        (
            "wrong file and unreachable page",
            dead_url.as_str(),
            r#"{"ready":false}"#,
            format!("proof 1: report.json\nproof 2: read 2026-12-22, at {dead_url}\n"),
            "rejected",
        ),
        (
            "correct file and unreachable page",
            dead_url.as_str(),
            r#"{"ready":true}"#,
            format!("proof 1: report.json\nproof 2: read 2026-12-22, at {dead_url}\n"),
            "unverified",
        ),
        (
            "matching observations with missing source proof",
            live_url.as_str(),
            r#"{"ready":true}"#,
            "proof 1: report.json\n".into(),
            "unverified",
        ),
        (
            "matching observations with all named proofs",
            live_url.as_str(),
            r#"{"ready":true}"#,
            format!("proof 1: report.json\nproof 2: read 2026-12-22, at {live_url}\n"),
            "proven",
        ),
    ] {
        let spec = file_and_url_spec(url);
        let brief = format!(
            "printf '%s' '{file_body}' > report.json\nprintf 'result: done\\nstands: Ready.\\nnext: Review it.\\nartifacts: report.json\\n{report_proof}' > RESULT.md\n"
        );
        let (goal, _, run) = h
            .queue_one(
                name,
                TaskOpts {
                    done_when: &spec,
                    proof: file_and_source_proof(url),
                    brief: &brief,
                    ..TaskOpts::default()
                },
            )
            .await;
        let (cause, ..) = h.reaches(run, expected).await;
        if expected == "proven" {
            assert!(missing(&h, run).await.is_empty(), "{name}: {cause}");
        } else {
            assert!(!missing(&h, run).await.is_empty(), "{name}: {cause}");
        }
        if expected == "rejected" {
            h.shared(async |tx| goals::goal_stop(tx, goal, "case complete").await)
                .await;
        }
    }
    dead_page.abort();
    server.abort();
}

#[tokio::test]
async fn saved_file_observation_survives_restart_rejects_stale_revision_and_deduplicates_replays() {
    let (db, store, model) = super::env("run_check_two_restart").await;
    let mut core = Core::start(&db, &model);
    let (_, token) = super::join_machine(&store, "worker").await;
    let node = ScriptedRunner::of(&core, &token);
    let url = "http://127.0.0.1:9/status";
    let spec_v1 = file_and_url_spec(url);
    let spec_v2 = json!({
        "all": [
            {"file": {"path": "report.json", "json": {"field": "ready", "value": true}}},
            {"url": {"url": url, "status": 200, "body": "v2"}}
        ]
    })
    .to_string();
    let proof_text = format!("proof 1: report.json\nproof 2: read 2026-12-22, at {url}\n");
    let file_ok = json!({"kind": "file", "sha256": "a".repeat(64), "json_matches": true});
    let page_ok = json!({"kind": "get", "status": 200, "body_matches": true});

    // Case 1: changing done_when (spec revision) after restart blocks a late page success.
    let (_, task_spec, run_spec) = queue_one(
        &store,
        "Spec revision check",
        TaskOpts {
            done_when: &spec_v1,
            proof: file_and_source_proof(url),
            ..TaskOpts::default()
        },
    )
    .await;
    let mut end = report(&node, run_spec, &proof_text).await;
    end["head"] = json!("a".repeat(40));
    let check = request(&node, run_spec, &end, &spec_v1).await;
    let file_reply = reply_at(&check, 0, file_ok.clone());
    let page_reply = reply_at(&check, 1, page_ok.clone());
    post(
        &node,
        run_spec,
        "check",
        &file_reply,
        StatusCode::NO_CONTENT,
    )
    .await;
    // Replaying the file observation or sending it in the wrong slot cannot complete the run.
    post(
        &node,
        run_spec,
        "check",
        &file_reply,
        StatusCode::NO_CONTENT,
    )
    .await;
    post(
        &node,
        run_spec,
        "check",
        &reply_at(&check, 1, file_ok.clone()),
        StatusCode::CONFLICT,
    )
    .await;
    post(
        &node,
        run_spec,
        "check",
        &reply(&check, file_ok.clone()),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(run_state(&store, run_spec).await, "checking");

    core.terminate();
    core = Core::start(&db, &model);
    let node = ScriptedRunner::of(&core, &token);
    verify::one(&store, &core.home, run_spec, None)
        .await
        .unwrap();
    assert_eq!(run_state(&store, run_spec).await, "checking");
    assert_eq!(request(&node, run_spec, &end, &spec_v1).await, check);

    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    assert_eq!(
        owner
            .execute(
                "UPDATE goals.tasks SET done_when = $2 WHERE task_id = $1",
                &[&task_spec.0, &spec_v2],
            )
            .await
            .unwrap(),
        1
    );
    post(&node, run_spec, "check", &page_reply, StatusCode::CONFLICT).await;
    post(&node, run_spec, "check", &file_reply, StatusCode::CONFLICT).await;
    verify::one(&store, &core.home, run_spec, None)
        .await
        .unwrap();
    assert_eq!(run_state(&store, run_spec).await, "unverified");

    // Case 2: changing run head (commit revision) after restart also blocks a late page success.
    let (_, _, run_head) = queue_one(
        &store,
        "Head revision check",
        TaskOpts {
            done_when: &spec_v1,
            proof: file_and_source_proof(url),
            ..TaskOpts::default()
        },
    )
    .await;
    let mut end_head = report(&node, run_head, &proof_text).await;
    end_head["head"] = json!("b".repeat(40));
    let check_head = request(&node, run_head, &end_head, &spec_v1).await;
    post(
        &node,
        run_head,
        "check",
        &reply_at(&check_head, 0, file_ok.clone()),
        StatusCode::NO_CONTENT,
    )
    .await;
    core.terminate();
    core = Core::start(&db, &model);
    let node = ScriptedRunner::of(&core, &token);
    assert_eq!(
        owner
            .execute(
                "UPDATE goals.runs SET head = $2 WHERE run_id = $1",
                &[&run_head.0, &"c".repeat(40)],
            )
            .await
            .unwrap(),
        1
    );
    post(
        &node,
        run_head,
        "check",
        &reply_at(&check_head, 1, page_ok.clone()),
        StatusCode::CONFLICT,
    )
    .await;
    verify::one(&store, &core.home, run_head, None)
        .await
        .unwrap();
    assert_eq!(run_state(&store, run_head).await, "unverified");

    // Case 3: on the unchanged revision, both observations prove once and replays stay idempotent.
    let (_, _, run_ok) = queue_one(
        &store,
        "Unchanged revision check",
        TaskOpts {
            done_when: &spec_v1,
            proof: vec![Proof {
                kind: ProofKind::Source,
                what: url.into(),
            }],
            ..TaskOpts::default()
        },
    )
    .await;
    let source_only = format!("proof 1: read 2026-12-22, at {url}\n");
    let mut end_ok = report(&node, run_ok, &source_only).await;
    end_ok["head"] = json!("d".repeat(40));
    let check_ok = request(&node, run_ok, &end_ok, &spec_v1).await;
    let ok_file = reply_at(&check_ok, 0, file_ok.clone());
    let ok_page = reply_at(&check_ok, 1, page_ok);
    post(&node, run_ok, "check", &ok_file, StatusCode::NO_CONTENT).await;
    post(&node, run_ok, "check", &ok_file, StatusCode::NO_CONTENT).await;
    assert_eq!(run_state(&store, run_ok).await, "checking");
    post(&node, run_ok, "check", &ok_page, StatusCode::NO_CONTENT).await;
    super::reaches(&store, run_ok, "proven").await;
    post(&node, run_ok, "check", &ok_page, StatusCode::NO_CONTENT).await;
    post(&node, run_ok, "check", &ok_file, StatusCode::NO_CONTENT).await;
    let mut changed = ok_page;
    changed["observation"]["body_matches"] = json!(false);
    post(&node, run_ok, "check", &changed, StatusCode::CONFLICT).await;

    // Case 4: expiring before the page check keeps the saved file verdict (wrong -> rejected, right -> unverified).
    let file_bad = json!({"kind": "file", "sha256": "a".repeat(64), "json_matches": false});
    for (file_obs, expected) in [(file_bad, "rejected"), (file_ok, "unverified")] {
        let (goal, _, run_exp) = queue_one(
            &store,
            expected,
            TaskOpts {
                done_when: &spec_v1,
                proof: file_and_source_proof(url),
                ..TaskOpts::default()
            },
        )
        .await;
        let end_exp = report(&node, run_exp, &proof_text).await;
        let check_exp = request(&node, run_exp, &end_exp, &spec_v1).await;
        post(
            &node,
            run_exp,
            "check",
            &reply_at(&check_exp, 0, file_obs),
            StatusCode::NO_CONTENT,
        )
        .await;
        let expire =
            "UPDATE goals.run_checks SET deadline = now() - interval '1 second' WHERE run_id = $1";
        assert_eq!(owner.execute(expire, &[&run_exp.0]).await.unwrap(), 1);
        post(
            &node,
            run_exp,
            "check",
            &reply_at(
                &check_exp,
                1,
                json!({"kind": "get", "status": 200, "body_matches": true}),
            ),
            StatusCode::CONFLICT,
        )
        .await;
        verify::one(&store, &core.home, run_exp, None)
            .await
            .unwrap();
        assert_eq!(run_state(&store, run_exp).await, expected);
        if expected == "rejected" {
            shared(&store, async |tx| {
                goals::goal_stop(tx, goal, "case complete").await
            })
            .await;
        }
    }
}
