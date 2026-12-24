//! A node's probe end to end (lina#1032): the owner asks, the named node takes the pinned check on its poll, and its
//! report dates or clears the node's proof without touching its runs, its token or the goals.

use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::{api, gated, listed};
use crate::{
    Harness, JoinedChild, LEASE, ScriptedRunner, TaskOpts, eventually, joined_command, nodes,
    run_lease,
};

/// The start of the line a node logs when its result checks cannot get their private network (lina#2153).
const NO_NETWORK: &str = "lina-node: result checks cannot get their private network: ";

/// Whether this host gives a result check its private network, asked of the system and not of the node. CI requires it:
/// its profile covers the node's path, not `unshare`.
pub(crate) fn private_network() -> bool {
    if !cfg!(target_os = "linux") || std::env::var("LINA_REQUIRE_NETNS").as_deref() == Ok("1") {
        return true;
    }
    let unshare = Command::new("unshare")
        .args(["--user", "--map-root-user", "--net", "true"])
        .output()
        .unwrap();
    unshare.status.success() && lina_core::wire::landlock::net_available()
}

/// Starts the node with its log in `log`.
fn spawn_logged(mut node: Command, log: &Path) -> JoinedChild {
    JoinedChild(node.stderr(File::create(log).unwrap()).spawn().unwrap())
}

/// Runs the owner's probe command. Returns whether it succeeded and the outcome it printed.
pub(crate) fn probe(h: &Harness, name: &str) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["node", "probe", name])
        .env("LINA_STORE_OWNER_DSN", h.db.owner_dsn())
        .env("LINA_STORE_DSN", h.db.app_dsn())
        .output()
        .unwrap();
    let outcome = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{e}: {}", String::from_utf8_lossy(&out.stderr));
    });
    (out.status.success(), outcome)
}

/// Goals, to-dos and runs: a probe must add none of them.
async fn cards(h: &Harness) -> (i64, i64, i64) {
    let sql = "SELECT (SELECT count(*) FROM goals.goals), (SELECT count(*) FROM goals.todos),
        (SELECT count(*) FROM goals.runs)";
    h.shared(async |tx| {
        let row = tx.query_one(sql, &[]).await?;
        Ok((row.get(0), row.get(1), row.get(2)))
    })
    .await
}

async fn report(node: &ScriptedRunner, probe: &str, body: Value) -> (StatusCode, Value) {
    let response = node
        .client
        .post(format!("{}/probes/{probe}/end", node.base))
        .bearer_auth(&node.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = if status == StatusCode::NO_CONTENT {
        Value::Null
    } else {
        response.json().await.unwrap()
    };
    (status, body)
}

/// Polls as the node, holding `claim` on `run` when given, until the core gives it a probe.
async fn given_probe(node: &ScriptedRunner, held: Option<(&str, &str)>) -> Value {
    let claims: Vec<(&str, &str)> = held.into_iter().collect();
    eventually("the node was given no probe", async || {
        let answer = node.poll(0, &claims).await;
        assert_eq!(answer["stop"], json!([]), "{answer}");
        answer["probe"].is_object().then(|| answer["probe"].clone())
    })
    .await
}

#[tokio::test]
async fn a_probe_runs_on_the_named_node_dates_its_proof_and_leaves_no_files_or_cards() {
    let (h, _gate) = gated("probe_pass", &["--lease", LEASE]).await;
    let home = h.dir("probe-home");
    let log = h.dir("probe-node.log");
    let _node = spawn_logged(joined_command(&h, "box", &home, &[]), &log);
    let expect_shell = !cfg!(target_os = "linux") || lina_core::wire::landlock::available();
    eventually("the node never offered its tool", async || {
        let node = listed(&h, "box").await?;
        let tools = node["tools"].as_array()?;
        let has = |name: &str| {
            tools
                .iter()
                .any(|t| t["name"] == name && t["state"] == "passing")
        };
        (has("claude") && (!expect_shell || has("shell"))).then_some(())
    })
    .await;
    assert!(listed(&h, "box").await.unwrap()["provenAt"].is_null());
    let before = cards(&h).await;

    // This node checks on the host, so one without the private network cannot be proven (lina#2153).
    let allowed = private_network();
    let (succeeded, outcome) = probe(&h, "box");
    let logged = fs::read_to_string(&log).unwrap();
    assert_eq!(logged.contains(NO_NETWORK), !allowed, "{logged}");
    assert!(outcome["elapsed_ms"].is_u64(), "{outcome}");
    let proven = listed(&h, "box").await.unwrap()["provenAt"].clone();
    let state = if allowed { "passed" } else { "failed" };
    assert_eq!(outcome["result"], state, "{outcome}");
    assert_eq!(succeeded, allowed, "{outcome}");
    if allowed {
        assert!(proven.is_i64(), "{proven}");
        assert_eq!(proven, outcome["proven_at"]);
    } else {
        assert_eq!(outcome["reason"], "check_network", "{outcome}");
        assert!(proven.is_null(), "{proven}");
    }

    assert!(!home.join(".lina-node/probes").exists());
    assert_eq!(cards(&h).await, before);
    let probes: Vec<(String, Vec<String>)> = h
        .shared(async |tx| {
            let sql = "SELECT state, tools FROM public.node_probes ORDER BY asked_at";
            Ok(tx
                .query(sql, &[])
                .await?
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect())
        })
        .await;
    let expected = if expect_shell {
        vec!["claude".to_owned(), "shell".to_owned()]
    } else {
        vec!["claude".to_owned()]
    };
    assert_eq!(probes, vec![(state.to_owned(), expected)]);
}

/// Refuses `unshare` to the command and its children, so the outcome does not depend on this host's policy.
#[cfg(target_os = "linux")]
fn refuse_unshare(node: &mut Command) {
    use std::io;
    use std::os::unix::process::CommandExt as _;

    let step = |code, jf, k| libc::sock_filter { code, jt: 0, jf, k };
    // Load the system call number, compare it, then refuse or allow.
    let filter = [
        step(0x20, 0, 0),
        step(0x15, 1, libc::SYS_unshare as u32),
        step(0x06, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
        step(0x06, 0, libc::SECCOMP_RET_ALLOW),
    ];
    let install = move || {
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_ptr().cast_mut(),
        };
        // SAFETY: integer arguments, and a program whose filter outlives both calls.
        let refused = unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0
                || libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &raw const program,
                ) < 0
        };
        if refused {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    // SAFETY: two system calls on stack data and no allocation between fork and exec.
    unsafe { node.pre_exec(install) };
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn a_node_refused_a_namespace_reports_it_unless_its_checks_run_in_containers() {
    let (h, _gate) = gated("probe_refused", &["--lease", LEASE]).await;
    let state = h.dir("runtime");
    let runtime =
        crate::container_slot::fake_container_runtime(&state, &state, &h.dir("runtime.log"));
    let container = [
        "--container-image",
        "lina-slot:test",
        "--container-runtime",
        runtime.to_str().unwrap(),
    ];
    for (name, extra, result) in [
        ("host", &[][..], "failed"),
        ("container", &container[..], "passed"),
    ] {
        let log = h.dir(&format!("{name}.log"));
        let mut node = joined_command(&h, name, &h.dir(name), extra);
        refuse_unshare(&mut node);
        let _node = spawn_logged(node, &log);
        eventually("the node never offered its tool", async || {
            let node = listed(&h, name).await?;
            let mut tools = node["tools"].as_array()?.iter();
            tools
                .any(|t| t["name"] == "claude" && t["state"] == "passing")
                .then_some(())
        })
        .await;

        let (_, outcome) = probe(&h, name);
        assert_eq!(outcome["result"], result, "{name}: {outcome}");
        let logged = fs::read_to_string(&log).unwrap();
        let refused = result == "failed";
        if refused {
            assert_eq!(outcome["reason"], "check_network", "{outcome}");
        }
        assert_eq!(logged.contains(NO_NETWORK), refused, "{name}: {logged}");
    }
}

#[tokio::test]
async fn a_failed_probe_returns_its_reason_clears_the_proof_and_leaves_runs_and_token_alone() {
    let (h, _gate) = gated("probe_fail", &[]).await;
    let (id, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (_, _, run) = h.queue_one("Check the report", TaskOpts::default()).await;
    let taken = node.poll(1, &[]).await;
    let run_id = run.0.to_string();
    assert_eq!(taken["run"]["run"], run_id);
    let claim = taken["run"]["claim"].as_str().unwrap().to_owned();
    let held = Some((run_id.as_str(), claim.as_str()));

    let mut last = String::new();
    for (passed, reason) in [(true, Value::Null), (false, json!("version:claude"))] {
        let reported = async || {
            let probe = given_probe(&node, held).await;
            assert_eq!(probe["tools"], json!(["claude"]));
            let probe_id = probe["probe"].as_str().unwrap().to_owned();
            let body = json!({"passed": passed, "reason": reason, "elapsed_ms": 7});
            assert_eq!(
                report(&node, &probe_id, body).await.0,
                StatusCode::NO_CONTENT
            );
            probe_id
        };
        let ((status, outcome), probe) =
            tokio::join!(api(&h, Method::POST, "/nodes/box/probe", None), reported());
        assert_eq!(status, StatusCode::OK, "{outcome}");
        let proven = listed(&h, "box").await.unwrap()["provenAt"].clone();
        if passed {
            assert_eq!(outcome["result"], "passed", "{outcome}");
            assert!(proven.is_i64(), "{proven}");
        } else {
            assert_eq!(
                outcome,
                json!({"result": "failed", "reason": "version:claude", "elapsed_ms": 7})
            );
            assert!(proven.is_null(), "{proven}");
        }
        last = probe;
    }

    let again = json!({"passed": false, "reason": "timeout", "elapsed_ms": 1});
    let (status, refused) = report(&node, &last, again).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused["error"]["code"], "stale_probe");
    let mixed = json!({"passed": true, "reason": "timeout", "elapsed_ms": 1});
    let (status, refused) = report(&node, &last, mixed).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["error"]["code"], "invalid_probe");

    assert_eq!(
        h.shared(async |tx| nodes::machine_by_token(tx, &token).await)
            .await,
        Some(id)
    );
    let poll = node.poll(0, &[(&run_id, &claim)]).await;
    assert_eq!(poll["stop"], json!([]));
    assert!(poll.get("probe").is_none(), "{poll}");
    let (state, _, machine, ..) = run_lease(&h.store, run).await;
    assert_eq!(state, "running");
    assert_eq!(machine, Some(id.0));
}

#[tokio::test]
async fn a_probe_the_node_never_reports_times_out_and_a_late_report_proves_nothing() {
    let (h, _gate) = gated("probe_timeout", &["--lease", LEASE]).await;
    let (id, token) = h.join("box").await;
    let node = h.scripted(&token);

    let reported = async || {
        let probe = given_probe(&node, None).await;
        let probe_id = probe["probe"].as_str().unwrap().to_owned();
        let body = json!({"passed": true, "reason": null, "elapsed_ms": 3});
        assert_eq!(
            report(&node, &probe_id, body).await.0,
            StatusCode::NO_CONTENT
        );
    };
    let ((status, outcome), ()) =
        tokio::join!(api(&h, Method::POST, "/nodes/box/probe", None), reported());
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["result"], "passed", "{outcome}");
    assert!(listed(&h, "box").await.unwrap()["provenAt"].is_i64());

    let (outcome, probe) = tokio::join!(
        api(&h, Method::POST, "/nodes/box/probe", None),
        given_probe(&node, None)
    );
    assert_eq!(outcome, (StatusCode::OK, json!({"result": "timed_out"})));
    let late = json!({"passed": true, "reason": null, "elapsed_ms": 3});
    let (status, refused) = report(&node, probe["probe"].as_str().unwrap(), late).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused["error"]["code"], "stale_probe");
    assert!(listed(&h, "box").await.unwrap()["provenAt"].is_null());
    assert_eq!(
        h.shared(async |tx| nodes::machine_by_token(tx, &token).await)
            .await,
        Some(id)
    );
}

#[tokio::test]
async fn a_probe_no_one_waits_for_clears_the_proof_once_its_deadline_passes() {
    let (h, _gate) = gated("probe_abandoned", &[]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let reported = async || {
        let probe = given_probe(&node, None).await;
        let probe_id = probe["probe"].as_str().unwrap().to_owned();
        let body = json!({"passed": true, "reason": null, "elapsed_ms": 3});
        assert_eq!(
            report(&node, &probe_id, body).await.0,
            StatusCode::NO_CONTENT
        );
    };
    let ((status, outcome), ()) =
        tokio::join!(api(&h, Method::POST, "/nodes/box/probe", None), reported());
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["result"], "passed", "{outcome}");

    // Asked as a command or a route would, then the waiter is gone (a killed command, a restarted core).
    let wait = Duration::from_secs(2);
    h.shared(async |tx| Ok(nodes::probe_ask(tx, "box", wait).await?.unwrap()))
        .await;
    assert!(listed(&h, "box").await.unwrap()["provenAt"].is_i64());
    tokio::time::sleep(wait + Duration::from_millis(500)).await;
    assert!(listed(&h, "box").await.unwrap()["provenAt"].is_null());

    let poll = node.poll(0, &[]).await;
    assert!(poll.get("probe").is_none(), "{poll}");
    let (state, proven): (String, Option<SystemTime>) = h
        .shared(async |tx| {
            let sql = "SELECT p.state, n.proven_at FROM public.node_probes p JOIN public.nodes n USING (node_id)
                ORDER BY p.asked_at DESC LIMIT 1";
            let row = tx.query_one(sql, &[]).await?;
            Ok((row.get(0), row.get(1)))
        })
        .await;
    assert_eq!(state, "timed_out");
    assert_eq!(proven, None);
    assert!(listed(&h, "box").await.unwrap()["provenAt"].is_null());
}
