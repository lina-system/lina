//! The nodes screen's join button end to end: the route mints the code, the node joins with it, and the node takes
//! work.

use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

use lina_core::goals::TaskKind;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::lina_node::{self, Scratch};
use super::server::{Core, OWNER_ADDRESS, TOKEN, owner_args};
use super::{Harness, LEASE, TaskOpts, eventually, spawn_node};

/// A core that gates its writes on the owner's device, as the app's button meets it, with `extra` serve arguments.
async fn gated(name: &str, extra: &[&str]) -> (Harness, Scratch) {
    let gate = Scratch::new(&format!("{name}-gate"));
    let mut args: Vec<String> = extra.iter().map(|a| (*a).to_owned()).collect();
    args.extend(owner_args(&gate.0));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let h = Harness::start(name, |d, m| Core::start_with_args(d, m, &args)).await;
    h.db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    (h, gate)
}

async fn api(h: &Harness, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new()
        .request(
            method,
            format!("{}/api/lina{path}", lina_node::base(&h.core)),
        )
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = if status == StatusCode::NO_CONTENT {
        Value::Null
    } else {
        response.json().await.unwrap()
    };
    (status, body)
}

#[tokio::test]
async fn stopping_a_live_run_revokes_its_claim_without_starting_another_attempt() {
    let (h, _gate) = gated("button_stop", &[]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (goal, _, run) = h.queue_one("Check the report", TaskOpts::default()).await;
    let path = format!("/runs/{}/cancel", run.0);
    let stop = async || api(&h, Method::POST, &path, None).await.0;
    assert_eq!(stop().await, StatusCode::CONFLICT);
    let taken = node.poll(1, &[]).await;
    let id = run.0.to_string();
    assert_eq!(taken["run"]["run"], id);
    let claim = taken["run"]["claim"].as_str().unwrap();
    let recover = format!("{path}?retry_silent=true");
    assert_eq!(
        api(&h, Method::POST, &recover, None).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(stop().await, StatusCode::NO_CONTENT);
    let next = node.poll(1, &[(&id, claim)]).await;
    assert_eq!(next["stop"], json!([id]));
    assert!(next["run"].is_null());
    assert_eq!(node.end(&id, claim, "late").await, StatusCode::CONFLICT);
    assert_eq!(stop().await, StatusCode::CONFLICT);
    let (state, cause, ..) = super::run_info(&h.store, run).await;
    assert_eq!(state, "cancelled");
    assert_eq!(cause, "stopped by the person");
    let stand = h
        .shared(async |tx| lina_core::goals::stand(tx, goal).await)
        .await
        .unwrap();
    assert_eq!(stand.reading, lina_core::goals::Reading::Running);
}

#[tokio::test]
async fn a_persons_stop_and_silent_recovery_cannot_both_win() {
    let (h, _gate) = gated("button_stop_race", &["--hold", "0"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    for race in [false, true] {
        let (_, task, run) = h.queue_one("Check the draft", TaskOpts::default()).await;
        assert_eq!(node.poll(1, &[]).await["run"]["run"], json!(run.0));
        h.shared(async |tx| {
            tx.execute(
                "UPDATE goals.runs SET lease_until = now() - interval '1 second' WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
            Ok(())
        })
        .await;
        let path = format!("/runs/{}/cancel", run.0);
        let recover = format!("{path}?retry_silent=true");
        let stop = api(&h, Method::POST, &path, None);
        let retry = api(&h, Method::POST, &recover, None);
        let ((stopped, _), (retried, _)) = if race {
            tokio::join!(stop, retry)
        } else {
            (stop.await, retry.await)
        };
        let count: i64 = h
            .shared(async |tx| {
                Ok(tx
                    .query_one(
                        "SELECT count(*) FROM goals.runs WHERE task_id = $1",
                        &[&task.0],
                    )
                    .await?
                    .get(0))
            })
            .await;
        let (state, cause, ..) = super::run_info(&h.store, run).await;
        assert_eq!(state, "cancelled");
        if race && retried == StatusCode::NO_CONTENT {
            assert_eq!(stopped, StatusCode::CONFLICT);
            assert_eq!(cause, "lost");
            assert_eq!(count, 2);
        } else {
            assert_eq!(stopped, StatusCode::NO_CONTENT);
            assert_eq!(retried, StatusCode::CONFLICT);
            assert_eq!(cause, "stopped by the person");
            assert_eq!(count, 1);
        }
    }
}

/// What the button hands the person: the name goes in, the single-use code comes back.
async fn press(h: &Harness, name: &str) -> String {
    let (status, invite) = api(
        h,
        Method::POST,
        "/nodes/invites",
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{invite}");
    invite["code"].as_str().unwrap().to_owned()
}

async fn listed(h: &Harness, name: &str) -> Option<Value> {
    let (status, read) = api(h, Method::GET, "/nodes", None).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    read["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == name)
        .cloned()
}

/// A node polls every third of the lease the core answers with, and a run queued just after one poll is given at the
/// next, so a node that has joined takes work within that third. The default lease is 90 s: 30 s, under a minute.
#[tokio::test]
async fn a_node_joined_with_the_buttons_code_takes_a_run_queued_after_its_first_poll_within_one_cadence()
 {
    let (h, _gate) = gated("button_cadence", &[]).await;
    let code = press(&h, "box").await;

    let (status, joined) = api(&h, Method::POST, "/node/join", Some(json!({"code": code}))).await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    let listed_box = listed(&h, "box").await.expect("the node is on the screen");
    assert_eq!(
        (&listed_box["joined"], &listed_box["keeper"]),
        (&json!(true), &json!("alpha"))
    );

    let node = h.scripted(joined["token"].as_str().unwrap());
    let first = node.poll(1, &[]).await;
    assert_eq!(first["run"], Value::Null);
    let cadence = first["lease"].as_f64().unwrap() / 3.0;
    assert!(
        cadence < 60.0,
        "a node that polls every {cadence} s takes its first run after more than a minute"
    );

    let (_, _, run) = h.queue_one("first", TaskOpts::default()).await;
    let second = node.poll(1, &[]).await;
    assert_eq!(second["run"]["run"], json!(run.0.to_string()), "{second}");

    let again = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args([
            "node",
            "invite",
            "box",
            "--keeper",
            "alpha",
            "--core",
            "http://core",
        ])
        .env("LINA_STORE_DSN", h.db.app_dsn())
        .output()
        .unwrap();
    assert!(!again.status.success());
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("a node named box has already joined"),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
}

/// The command the app shows is `lina-node join <its own origin> <code>`: run as shown, it joins, the node is listed
/// as joined, and the run that was waiting starts on it.
#[tokio::test]
async fn the_command_the_app_composes_joins_a_node_that_starts_the_waiting_run() {
    const BRIEF: &str = "echo $$ > ../tool.pid; sleep 20\n";
    let (h, _gate) = gated("button_command", &["--lease", LEASE]).await;
    h.queue_one(
        "ship",
        TaskOpts {
            kind: TaskKind::Other { doer: None },
            brief: BRIEF,
            ..Default::default()
        },
    )
    .await;

    let started = Instant::now();
    let origin = lina_node::base(&h.core).to_owned();
    let code = press(&h, "box").await;
    let home = h.dir("home");
    let _node = spawn_node(&h, &["join", &origin, &code], &home, &[]);

    let tasks = home.join(".lina-node/tasks");
    eventually("no tool started after the button", async || {
        fs::read_dir(&tasks)
            .ok()
            .is_some_and(|mut e| e.any(|x| x.unwrap().path().join("tool.pid").exists()))
            .then_some(())
    })
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "no tool started within a minute of the button"
    );
    let shown = listed(&h, "box").await.unwrap();
    assert_eq!(
        (
            &shown["joined"],
            shown["seenAt"].is_null(),
            &shown["running"]
        ),
        (&json!(true), false, &json!(1))
    );
}

#[path = "ledger_proof.rs"]
mod ledger_proof;
