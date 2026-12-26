//! The upgrade promise (docs/development/versioning.md) between a core and nodes of other releases (lina#2046): the real
//! `lina-node`, reporting another release's version, joins one release behind but gets no new work, and is refused further
//! away.

use std::path::Path;
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{api, gated, listed, press};
use crate::{
    Harness, JoinedChild, LEASE, ScriptedRunner, TaskOpts, eventually, lina_node, node_command,
    releases,
};

const TOO_OLD: &str = "0.0.1-alpha.1";
const AHEAD: &str = "18446744073709551615.0.0";

fn join(h: &Harness, core: &str, code: &str, home: &Path, build: &str) -> std::process::Command {
    let mut command = node_command(h, &["join", core, code], home, &[]);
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
async fn a_node_of_the_previous_release_joins_and_gets_no_new_run() {
    let (h, _gate) = gated("window_previous", &["--lease", LEASE]).await;
    let previous = releases::previous();
    assert_ne!(previous, lina_core::VERSION);
    let (_, _, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                needs: crate::Needs {
                    memory: Some(128),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await;
    let code = press(&h, "box").await;
    let gate = h.gate().await;
    let mut unserved = gate.idle();
    let _node = JoinedChild(
        join(&h, &gate.base, &code, &h.dir("home"), &previous)
            .args(["--host-memory", "0", "--host-cpus", "0", "--gpu", "none"])
            .spawn()
            .unwrap(),
    );
    let claims = async || {
        h.shared(async |tx| {
            let sql = "SELECT claim_generation FROM goals.runs WHERE run_id = $1";
            Ok(tx.query_one(sql, &[&run.0]).await?.get::<_, i64>(0))
        })
        .await
    };
    // The node's first polls can offer no tool, only `shell`, which takes no run that does not name it, or no room.
    // Only polls that offer `claude` with room count: a node that takes new work gets the run at the first of them.
    for _ in 0..3 {
        tokio::select! {
            answered = unserved.changed() => answered.unwrap(),
            () = eventually("the node did not offer claude with room", async || {
                (claims().await > 0).then_some(())
            }) => break,
        }
    }
    assert_eq!(
        (h.run_state(run).await.as_str(), claims().await),
        ("queued", 0)
    );
    let shown = listed(&h, "box").await.unwrap();
    let reason = shown["refused"].as_str().unwrap();
    assert!(
        reason.contains(&previous) && reason.contains("no new work until it is upgraded"),
        "{reason}"
    );

    let current = h.scripted(&h.join("current").await.1);
    let given = current.poll(1, &[]).await;
    assert_eq!(given["run"]["run"], json!(run.0));
    assert!(
        listed(&h, "current")
            .await
            .unwrap()
            .get("refused")
            .is_none()
    );
}

#[tokio::test]
async fn a_node_of_the_previous_release_finishes_the_run_it_holds() {
    let (h, _gate) = gated("window_holds", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (_, _, held) = h.queue_one("held", TaskOpts::default()).await;
    let given = node.poll(1, &[]).await["run"].clone();
    assert_eq!(given["run"], json!(held.0));
    let (_, _, waiting) = h.queue_one("waiting", TaskOpts::default()).await;

    let previous = releases::previous();
    let claims = json!([{"run": given["run"], "claim": given["claim"]}]);
    for claims in [claims, json!([])] {
        let (status, answer) = poll(&node, Some(&previous), claims).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            (&answer["stop"], &answer["prepare"]),
            (&json!([]), &Value::Null)
        );
    }
    let (id, claim) = (
        given["run"].as_str().unwrap(),
        given["claim"].as_str().unwrap(),
    );
    assert_eq!(node.end(id, claim, "shipped").await, StatusCode::NO_CONTENT);
    let (_, _, result, _) = h.reaches(held, "unverified").await;
    assert_eq!(result.as_deref(), Some("shipped"));
    assert_eq!(h.run_state(waiting).await, "queued");
}

#[tokio::test]
async fn a_node_of_the_previous_release_does_not_end_a_lost_run_to_take_it_over() {
    let (h, _gate) = gated("window_lost", &["--lease", LEASE, "--hold", "0"]).await;
    let silent = h.scripted(&h.join("silent").await.1);
    let other = h.scripted(&h.join("other").await.1);
    let (_, task, lost) = h.queue_one("lost", TaskOpts::default()).await;
    assert_eq!(
        silent.poll(1, &[]).await["run"]["run"],
        json!(lost.0),
        "the run was not given"
    );
    eventually("the lease did not end", async || {
        h.shared(async |tx| {
            let sql = "SELECT lease_until < now() FROM goals.runs WHERE run_id = $1";
            Ok(tx.query_one(sql, &[&lost.0]).await?.get::<_, bool>(0))
        })
        .await
        .then_some(())
    })
    .await;

    let (status, answer) = poll(&other, Some(&releases::previous()), json!([])).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(answer["prepare"].is_null(), "{answer}");
    assert_eq!(h.run_state(lost).await, "running");

    // The run could be taken over all the time: a node of the core's release gets its next attempt at once.
    let taken = other.poll(1, &[]).await;
    assert_eq!(taken["run"]["task"], json!(task.0));
    assert_eq!(h.run_state(lost).await, "cancelled");
}

#[tokio::test]
async fn a_join_outside_the_window_says_what_to_upgrade_and_leaves_the_code_unused() {
    let (h, _gate) = gated("window_join", &["--lease", LEASE]).await;
    let code = press(&h, "box").await;
    for (build, upgrade) in [
        (TOO_OLD, "Upgrade the node"),
        ("0.1.0-alpha.2", "Upgrade the node"),
        (AHEAD, "Upgrade the core"),
    ] {
        // A node the core takes goes on running, so without a bound a missing refusal would hang the test.
        let mut node = tokio::process::Command::from(join(
            &h,
            lina_node::base(&h.core),
            &code,
            &h.dir(build),
            build,
        ));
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
    for build in [None, Some(TOO_OLD), Some("0.1.0-alpha.2.dev.9+abc")] {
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
