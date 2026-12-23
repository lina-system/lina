//! The upgrade promise (docs/development/versioning.md) between a core and nodes of other releases (lina#2046): the real
//! `lina-node`, reporting another release's version, joins and works one release behind and is refused further away.

use std::path::Path;
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{api, gated, listed, press};
use crate::{
    Harness, JoinedChild, LEASE, ScriptedRunner, TaskOpts, lina_node, node_command, reaches,
};

const TOO_OLD: &str = "0.0.1-alpha.1";
const AHEAD: &str = "0.99.0";

/// The release before the one this core is built on.
pub(crate) fn previous_release() -> String {
    let version = lina_core::VERSION;
    if let Some(rest) = version.strip_prefix("0.1.0-alpha.") {
        let alpha: u32 = rest.split(['.', '+']).next().unwrap().parse().unwrap();
        return match alpha {
            0 | 1 => "0.0.1-alpha.1.1".to_owned(),
            n => format!("0.1.0-alpha.{}", n - 1),
        };
    }
    let mut numbers = version.split(['.', '-', '+']).skip(1);
    let mut next = || numbers.next().unwrap().parse::<u32>().unwrap();
    match (next(), next()) {
        (1, 0) => "0.1.0-alpha.9".to_owned(),
        (minor, 0) => format!("0.{}.0", minor - 1),
        (minor, patch) => format!("0.{minor}.{}", patch - 1),
    }
}

fn join(h: &Harness, code: &str, home: &Path, build: &str) -> std::process::Command {
    let mut command = node_command(h, &["join", lina_node::base(&h.core), code], home);
    command.env("LINA_NODE_BUILD", build);
    command
}

async fn poll(node: &ScriptedRunner, build: Option<&str>, claims: Value) -> (StatusCode, Value) {
    let mut body =
        json!({"room": 1, "tools": ["claude"], "claims": claims, "facts": crate::facts()});
    if let Some(build) = build {
        body["build"] = json!(build);
    }
    let answer = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    (answer.status(), answer.json().await.unwrap())
}

#[tokio::test]
async fn a_node_of_the_previous_release_joins_and_finishes_a_new_run() {
    let (h, _gate) = gated("window_previous", &["--lease", LEASE]).await;
    let previous = previous_release();
    assert_ne!(previous, lina_core::VERSION);
    let (_, _, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                brief: "exit 7\n",
                needs: crate::Needs {
                    memory: Some(128),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await;
    let code = press(&h, "box").await;
    let _node = JoinedChild(
        join(&h, &code, &h.dir("home"), &previous)
            .args(["--host-memory", "0", "--host-cpus", "0", "--gpu", "none"])
            .spawn()
            .unwrap(),
    );
    let (_, exit, ..) = reaches(&h.store, run, "unverified").await;
    assert_eq!(exit, Some(7));
    let started: Value = h
        .shared(async |tx| {
            let sql = "SELECT started_runtime FROM goals.runs WHERE run_id = $1";
            Ok(tx.query_one(sql, &[&run.0]).await?.get(0))
        })
        .await;
    assert_eq!(started["node"], json!(previous));
    assert!(listed(&h, "box").await.unwrap().get("refused").is_none());
}

#[tokio::test]
async fn a_join_outside_the_window_says_what_to_upgrade_and_leaves_the_code_unused() {
    let (h, _gate) = gated("window_join", &["--lease", LEASE]).await;
    let code = press(&h, "box").await;
    for (build, upgrade) in [(TOO_OLD, "Upgrade the node"), (AHEAD, "Upgrade the core")] {
        // A node the core takes goes on running, so without a bound a missing refusal would hang the test.
        let mut node = tokio::process::Command::from(join(&h, &code, &h.dir(build), build));
        let out = timeout(Duration::from_secs(30), node.kill_on_drop(true).output())
            .await
            .unwrap_or_else(|_| panic!("the core did not refuse a node of {build}"))
            .unwrap();
        assert!(!out.status.success());
        let said = String::from_utf8(out.stderr).unwrap();
        eprintln!("{said}");
        assert!(said.contains(upgrade) && said.contains(build), "{said}");
        let shown = listed(&h, "box").await.unwrap();
        assert_eq!(shown["joined"], json!(false));
        let reason = shown["refused"].as_str().unwrap();
        assert!(said.contains(reason), "{said} {reason}");
    }
    let guess = json!({"code": "not-a-code", "build": TOO_OLD});
    let (status, answer) = api(&h, Method::POST, "/node/join", Some(guess)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{answer}");

    // The releases before this check join with the code alone.
    let (status, joined) = api(&h, Method::POST, "/node/join", Some(json!({"code": code}))).await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    assert!(listed(&h, "box").await.unwrap().get("refused").is_none());
}

#[tokio::test]
async fn a_joined_node_outside_the_window_gets_no_new_work_and_the_reason_on_both_sides() {
    let (h, _gate) = gated("window_poll", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (_, _, held) = h.queue_one("held", TaskOpts::default()).await;
    let given = node.poll(1, &[]).await["run"].clone();
    assert_eq!(given["run"], json!(held.0));
    let (_, _, waiting) = h.queue_one("waiting", TaskOpts::default()).await;

    // An upgrade of the core can leave a node behind while it works: that run goes on.
    let claims = json!([{"run": given["run"], "claim": given["claim"]}]);
    let (status, answer) = poll(&node, Some(TOO_OLD), claims).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        (&answer["stop"], &answer["prepare"]),
        (&json!([]), &Value::Null)
    );
    assert!(listed(&h, "box").await.unwrap()["refused"].is_string());
    let (id, claim) = (
        given["run"].as_str().unwrap(),
        given["claim"].as_str().unwrap(),
    );
    assert_eq!(node.end(id, claim, "shipped").await, StatusCode::NO_CONTENT);

    // A node too old to report its version reads only the status.
    for build in [None, Some(TOO_OLD)] {
        let (status, answer) = poll(&node, build, json!([])).await;
        assert_eq!(status, StatusCode::UPGRADE_REQUIRED, "{answer}");
        assert_eq!(answer["error"]["code"], "node_version");
        let reason = &answer["error"]["message"];
        assert!(reason.as_str().unwrap().contains("Upgrade the node"));
        assert_eq!(&listed(&h, "box").await.unwrap()["refused"], reason);
    }

    let mut ahead = lina_node::Runner::start_with_env(
        &h.dir("ahead"),
        lina_node::base(&h.core),
        &token,
        1,
        &h.bin,
        &[],
        &[("LINA_NODE_BUILD", AHEAD)],
    );
    timeout(Duration::from_secs(30), ahead.logged("Upgrade the core"))
        .await
        .unwrap();
    ahead.kill();
    let shown = listed(&h, "box").await.unwrap();
    assert!(
        shown["refused"].as_str().unwrap().contains(AHEAD),
        "{shown}"
    );
    assert_eq!(h.run_state(waiting).await, "queued");

    let taken = node.poll(1, &[]).await;
    assert_eq!(taken["run"]["run"], json!(waiting.0));
    assert!(listed(&h, "box").await.unwrap().get("refused").is_none());
}
