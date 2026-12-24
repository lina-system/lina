use std::fs;
use std::time::Duration;

use lina_core::goals::{self, Needs, TaskKind, node_tools};
use lina_core::nodes::{Grant, MachineId, Os};
use serde_json::{Value, json};

use super::{Harness, LEASE, TaskOpts, eventually, facts};

const ENGINE: &str = "lina-engine";
/// The engine tool's program, which the node looks up on its `PATH`.
const ENGINE_BINARY: &str = "lina-agent-runtime";

const STAND_IN_ENGINE: &str = r#"#!/bin/sh
here=$(dirname "$0")
case "$1" in
--version) echo "$LINA_AGENT_RUNTIME_HOME|$HOME|$PATH|$#" > "$here/versioned"; echo 'lina-agent-runtime/test'; exit 0;;
lina) ;;
*) echo "unknown command: $1" >&2; exit 1;;
esac
echo "$LINA_AGENT_RUNTIME_HOME|$HOME|$PATH|$#" > "$here/launched"
printf '{"type":"hello","version":%s}\n' "$(cat "$here/hello")"
cat > /dev/null
[ ! -e "$here/exit-badly" ]
"#;

async fn reported(h: &Harness, machine: MachineId) -> (Value, Value) {
    h.shared(async |tx| {
        let r = tx
            .query_one(
                "SELECT tools::text, failing::text FROM public.nodes WHERE node_id = $1",
                &[&machine.0],
            )
            .await?;
        Ok((
            serde_json::from_str(&r.get::<_, String>(0)).unwrap(),
            serde_json::from_str(&r.get::<_, String>(1)).unwrap(),
        ))
    })
    .await
}

async fn engine_node(
    name: &str,
    hello: &str,
    extra: &[&str],
) -> (Harness, MachineId, super::lina_node::Runner) {
    let h = Harness::with_args(&format!("routing_{name}"), &["--lease", LEASE]).await;
    let (id, token) = h.join(name).await;
    h.install(ENGINE_BINARY, STAND_IN_ENGINE);
    fs::write(h.bin.join("hello"), hello).unwrap();
    for file in extra {
        fs::write(h.bin.join(file), "").unwrap();
    }
    let runner = h.runner("machine", &token, 1, &[]);
    (h, id, runner)
}

#[tokio::test]
async fn a_node_proves_the_engine_by_its_hello_with_no_model_call_and_offers_it() {
    let (h, id, _runner) = engine_node("proves", "1", &[]).await;
    eventually("the engine was not offered", async || {
        reported(&h, id).await.0.get(ENGINE).map(|_| ())
    })
    .await;
    assert!(reported(&h, id).await.1.get(ENGINE).is_none());
    let launched = fs::read_to_string(h.bin.join("launched")).unwrap();
    let parts: Vec<&str> = launched.trim().split('|').collect();
    assert_eq!(parts.len(), 4, "{launched}");
    assert!(parts[0].ends_with("proof-lina-engine/home"), "{launched}");
    assert_eq!(parts[0], parts[1], "a private home, not the machine user's");
    assert_eq!(parts[2], "/usr/bin:/bin");
    assert_eq!(parts[3], "1", "only the `lina` argument");
    let versioned = fs::read_to_string(h.bin.join("versioned")).unwrap();
    let asked: Vec<&str> = versioned.trim().split('|').collect();
    assert_eq!(asked.len(), 4, "{versioned}");
    assert!(asked[0].ends_with("proof-lina-engine/home"), "{versioned}");
    assert_eq!(asked[0], asked[1], "--version runs in the private home too");
    assert_eq!(asked[2], "/usr/bin:/bin");
    assert_eq!(asked[3], "1", "only the --version argument");
}

#[tokio::test]
async fn restarting_during_an_engine_proof_gives_the_new_engine_a_private_home() {
    let h = Harness::with_args("routing_restart", &["--lease", LEASE]).await;
    let (id, token) = h.join("restart").await;
    h.install(
        ENGINE_BINARY,
        r#"#!/bin/sh
here=$(dirname "$0")
if test "$1" = --version; then
    if test -e "$HOME/in-progress"; then echo "reused interrupted proof home" >&2; exit 1; fi
    echo lina-engine/test
elif test ! -e "$here/started"; then
    touch "$HOME/in-progress" && touch "$here/started"
    cat >/dev/null
else
    printf '{"type":"hello","version":1}\n'
    cat >/dev/null
fi
"#,
    );
    let first = h.runner("machine", &token, 1, &[]);
    eventually("first handshake did not start", async || {
        h.bin.join("started").exists().then_some(())
    })
    .await;
    drop(first);
    let _second = h.runner("machine", &token, 1, &[]);
    eventually("no engine proof after restart", async || {
        let (tools, failing) = reported(&h, id).await;
        assert!(failing.get(ENGINE).is_none(), "{failing}");
        tools.get(ENGINE).map(|_| ())
    })
    .await;
}

#[tokio::test]
async fn an_engine_that_speaks_another_protocol_version_fails_its_proof() {
    let (h, id, _runner) = engine_node("version", "2", &[]).await;
    let failing = eventually("the engine did not fail", async || {
        let (tools, failing) = reported(&h, id).await;
        (failing.get(ENGINE).is_some() && tools.get(ENGINE).is_none()).then_some(failing)
    })
    .await;
    assert!(
        failing.to_string().contains("protocol version"),
        "{failing}"
    );
}

#[tokio::test]
async fn an_engine_that_ends_with_an_error_after_hello_fails_its_proof() {
    let (h, id, _runner) = engine_node("exit", "1", &["exit-badly"]).await;
    eventually("the engine did not fail", async || {
        let (tools, failing) = reported(&h, id).await;
        (failing.get(ENGINE).is_some() && tools.get(ENGINE).is_none()).then_some(())
    })
    .await;
}

#[test]
fn new_work_takes_the_engine_unless_it_names_a_tool_that_is_not_an_outside_coding_app() {
    for outside in ["claude", "codex", "cursor", "antigravity"] {
        assert!(node_tools::outside(outside), "{outside}");
        assert_eq!(node_tools::for_new_work(Some(outside)), ENGINE);
    }
    assert_eq!(node_tools::for_new_work(None), ENGINE);
    assert_eq!(node_tools::for_new_work(Some(ENGINE)), ENGINE);
    assert_eq!(node_tools::for_new_work(Some("transcribe")), "transcribe");
    assert!(!node_tools::outside(ENGINE));
    assert!(!node_tools::outside("transcribe"));
}

#[test]
fn the_engine_is_the_default_of_any_node_that_offers_it_in_any_order() {
    let tools = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        node_tools::default_of(&tools(&["claude", ENGINE])),
        Some(ENGINE)
    );
    assert_eq!(
        node_tools::default_of(&tools(&[ENGINE, "codex"])),
        Some(ENGINE)
    );
    assert_eq!(
        node_tools::default_of(&tools(&["codex", "claude"])),
        Some("codex")
    );
    assert_eq!(node_tools::default_of(&tools(&[])), None);
}

async fn seen(h: &Harness, name: &str, facts: &Value) -> MachineId {
    let (id, token) = h.join(name).await;
    let node = h.scripted(&token);
    let polled = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token)
        .json(&json!({"build":lina_core::VERSION, "room":1, "tools":["claude", ENGINE], "claims":[], "facts":facts}))
        .send()
        .await
        .unwrap();
    assert!(polled.status().is_success());
    id
}

async fn claimed(h: &Harness, id: MachineId, offered: &[&str]) -> Option<goals::Claimed> {
    let tools: Vec<String> = offered.iter().map(|t| (*t).to_owned()).collect();
    h.shared(async |tx| goals::run_claim(tx, id, &tools, &[], Duration::from_secs(90)).await)
        .await
}

async fn claimed_tool(h: &Harness, id: MachineId, offered: &[&str]) -> Option<String> {
    claimed(h, id, offered)
        .await
        .map(|c| c.tool.unwrap_or_default())
}

fn macos_with_computer_use() -> Value {
    let mut f = facts();
    f["os"] = json!("macos");
    f["permissions"] = json!(["screen_recording", "accessibility"]);
    f
}

async fn new_work_runs_only_on_the_engine(
    name: &str,
    kind: TaskKind,
    brief: &str,
    needs: Needs,
    fit: &Value,
) {
    let h = Harness::with_args(&format!("routing_{name}"), &["--lease", LEASE]).await;
    let without = seen(&h, "without", fit).await;
    let with = seen(&h, "with", fit).await;
    let tool = node_tools::for_new_work(None);
    let (_, _, run) = h
        .queue_one(
            name,
            TaskOpts {
                kind,
                brief,
                needs,
                tool: Some(tool.as_str()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(claimed_tool(&h, without, &["claude", "codex"]).await, None);
    assert_eq!(h.run_state(run).await, "queued");
    let taken = claimed(&h, with, &["claude", ENGINE])
        .await
        .expect("the node with the engine takes the run");
    assert_eq!(taken.tool.as_deref(), Some(ENGINE));
    assert_eq!(taken.run, run);
    assert!(taken.brief.contains(brief), "{}", taken.brief);
    assert_eq!(h.run_state(run).await, "running");
}

#[tokio::test]
async fn code_work_runs_only_on_the_engine() {
    let kind = TaskKind::Code {
        repo: "example/project".into(),
        base: None,
    };
    let brief = "Fix the empty-cart crash and commit a regression test.";
    new_work_runs_only_on_the_engine("code", kind, brief, Needs::NONE, &facts()).await;
}

#[tokio::test]
async fn research_and_report_work_runs_only_on_the_engine() {
    let kind = TaskKind::Other { doer: None };
    let brief = "Research five vendors from public sources and write report.md with each source and the day read.";
    new_work_runs_only_on_the_engine("research", kind, brief, Needs::NONE, &facts()).await;
}

#[tokio::test]
async fn browser_and_computer_work_runs_only_on_the_engine_of_a_node_that_holds_the_grants() {
    let needs = Needs {
        os: Some(Os::Macos),
        permissions: vec![Grant::ScreenRecording, Grant::Accessibility],
        ..Needs::NONE
    };
    let brief =
        "Open the settings page in the browser, change the display name, and attach a screenshot.";
    let kind = TaskKind::Other { doer: None };
    let fit = macos_with_computer_use();
    new_work_runs_only_on_the_engine("computer", kind, brief, needs.clone(), &fit).await;

    let h = Harness::with_args("routing_computer_grants", &["--lease", LEASE]).await;
    let linux = seen(&h, "linux", &facts()).await;
    let tool = node_tools::for_new_work(None);
    let opts = TaskOpts {
        needs,
        brief,
        tool: Some(tool.as_str()),
        ..Default::default()
    };
    let (_, _, run) = h.queue_one("computer", opts).await;
    assert_eq!(claimed_tool(&h, linux, &[ENGINE]).await, None);
    assert_eq!(h.run_state(run).await, "queued");
}

#[tokio::test]
async fn work_queued_on_an_outside_tool_stays_on_it_and_a_node_without_the_engine_still_serves_old_work()
 {
    let h = Harness::with_args("routing_old", &["--lease", LEASE]).await;
    let both = seen(&h, "both", &facts()).await;
    let old = seen(&h, "old", &facts()).await;
    let (_, _, named) = h
        .queue_one(
            "Named",
            TaskOpts {
                tool: Some("codex"),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        claimed_tool(&h, both, &["claude", "codex", ENGINE])
            .await
            .as_deref(),
        Some("codex")
    );
    assert_eq!(h.run_state(named).await, "running");
    let (_, _, unnamed) = h.queue_one("Unnamed", TaskOpts::default()).await;
    assert_eq!(
        claimed_tool(&h, old, &["claude"]).await.as_deref(),
        Some("claude")
    );
    assert_eq!(h.run_state(unnamed).await, "running");
}

#[tokio::test]
async fn a_poll_blocked_on_the_node_gets_a_full_lease_after_unlock() {
    let h = Harness::with_args("routing_claim_clock", &["--lease", LEASE]).await;
    let (machine, token) = h.join("busy").await;
    let node = h.scripted(&token);
    let (_, _, run) = h.queue_one("Delayed poll", TaskOpts::default()).await;
    let seconds: f64 = LEASE.parse().unwrap();
    let (poll, before_unlock) = h
        .shared(async move |tx| {
            tx.query_one(
                "SELECT FROM public.nodes WHERE node_id = $1 FOR UPDATE",
                &[&machine.0],
            )
            .await?;
            let poll = tokio::spawn(async move { node.poll(1, &[]).await });
            let waiting = "SELECT clock_timestamp() FROM pg_locks WHERE NOT granted
                AND pg_backend_pid() = ANY(pg_blocking_pids(pid))
                AND clock_timestamp() - waitstart > make_interval(secs => $1) LIMIT 1";
            let before_unlock = eventually("poll blocked for a lease", async || {
                tx.query_opt(waiting, &[&seconds])
                    .await
                    .unwrap()
                    .map(|row| row.get::<_, std::time::SystemTime>(0))
            })
            .await;
            Ok((poll, before_unlock))
        })
        .await;
    let body = poll.await.unwrap();
    assert_eq!(body["prepare"]["run"], json!(run.0));
    assert_eq!(body["run"]["run"], json!(run.0));
    h.shared(async |tx| {
        let row = tx
            .query_one(
                "SELECT state_at, lease_until FROM goals.runs WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
        let claimed: std::time::SystemTime = row.get(0);
        let expires: std::time::SystemTime = row.get(1);
        assert!(claimed >= before_unlock);
        assert_eq!(expires, claimed + Duration::from_secs_f64(seconds));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_claim_that_expires_after_prepare_cannot_start() {
    let h = Harness::with_args("routing_late_start", &["--lease", LEASE]).await;
    let (_, token) = h.join("late").await;
    let node = h.scripted(&token);
    let (_, _, run) = h.queue_one("Late start", TaskOpts::default()).await;
    let post = async |body: Value| {
        let response = node
            .client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        response.json::<Value>().await.unwrap()
    };
    let pending = post(
        json!({"build":lina_core::VERSION,"room":1,"tools":["claude"],
        "claims":[],"facts":facts()}),
    )
    .await;
    let p = &pending["prepare"];
    assert_eq!(p["run"], json!(run.0));
    h.shared(async |tx| {
        let expired =
            "SELECT FROM goals.runs WHERE run_id = $1 AND lease_until <= clock_timestamp()";
        eventually("prepared lease expires", async || {
            tx.query_opt(expired, &[&run.0]).await.unwrap()
        })
        .await;
        Ok(())
    })
    .await;
    let start = json!({"start":{"run":p["run"],"claim":p["claim"],
        "observed":{"node":lina_core::VERSION,"setup":p["setup"],"kit":p["kit"]}}});
    assert_eq!(post(start).await["run"], Value::Null);
}

#[tokio::test]
async fn shell_dispatch_preserves_heredoc_headings_and_strips_only_appended_suffix() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    const SCRIPT: &str = concat!(
        "cat <<'EOF' > RESULT.md\n",
        "Report\n\n",
        "Skills: research\n\n",
        "The person's answers:\n",
        "- Mode? -> fast\n\n",
        "The last run was rejected: none\n",
        "EOF\n",
        "printf 'tail-command-ran\\n' >> RESULT.md\n"
    );

    let run_sh = |script: &str, dir: &std::path::Path| -> String {
        fs::create_dir_all(dir).unwrap();
        let mut child = Command::new("/bin/sh")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "sh failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        fs::read_to_string(dir.join("RESULT.md")).unwrap()
    };

    let h = Harness::with_args("routing_shell_heredoc", &["--lease", LEASE]).await;
    let (_, token) = h.join("shell-box").await;
    let node = h.scripted(&token);

    let (_, _, clean_run) = h
        .queue_one(
            "Clean heredoc shell",
            TaskOpts {
                brief: SCRIPT,
                tool: Some(node_tools::SHELL),
                ..Default::default()
            },
        )
        .await;
    let clean_body = node
        .poll_and_start(json!({"room":1,"tools":[node_tools::SHELL],"claims":[],"facts":facts()}))
        .await;
    assert_eq!(clean_body["prepare"]["run"], json!(clean_run.0));
    assert_eq!(clean_body["run"]["run"], clean_run.0.to_string());
    let clean_brief = clean_body["run"]["brief"].as_str().unwrap();
    assert_eq!(clean_brief, SCRIPT);
    let clean_out = run_sh(clean_brief, &h.dir("sh-clean"));
    assert!(clean_out.contains("Skills: research"), "{clean_out}");
    assert!(clean_out.contains("The person's answers:"), "{clean_out}");
    assert!(
        clean_out.contains("The last run was rejected: none"),
        "{clean_out}"
    );
    assert!(clean_out.contains("tail-command-ran"), "{clean_out}");

    let (_, _, legacy_run) = h
        .queue_one(
            "Legacy suffixed heredoc shell",
            TaskOpts {
                brief: SCRIPT,
                tool: Some(node_tools::SHELL),
                ..Default::default()
            },
        )
        .await;
    let legacy_brief = format!(
        "{SCRIPT}\n\nThe person's answers:\n- Mode? -> fast\n\nThe last run was rejected: exit: failed"
    );
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET brief = $2 WHERE run_id = $1",
            &[&legacy_run.0, &legacy_brief],
        )
        .await?;
        Ok(())
    })
    .await;
    let legacy_body = node
        .poll_and_start(json!({"room":1,"tools":[node_tools::SHELL],"claims":[],"facts":facts()}))
        .await;
    assert_eq!(legacy_body["prepare"]["run"], json!(legacy_run.0));
    assert_eq!(legacy_body["run"]["run"], legacy_run.0.to_string());
    let dispatched = legacy_body["run"]["brief"].as_str().unwrap();
    assert_eq!(dispatched, SCRIPT);
    let legacy_out = run_sh(dispatched, &h.dir("sh-legacy"));
    assert!(legacy_out.contains("Skills: research"), "{legacy_out}");
    assert!(legacy_out.contains("tail-command-ran"), "{legacy_out}");
}
