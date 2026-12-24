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
use super::{Harness, LEASE, MachineId, TaskOpts, eventually, nodes, spawn_joined, spawn_node};

/// A core that gates its writes on the owner's device, as the app's button meets it, with `extra` serve arguments.
pub(super) async fn gated(name: &str, extra: &[&str]) -> (Harness, Scratch) {
    let gate = Scratch::new(&format!("{name}-gate"));
    let mut args: Vec<String> = extra.iter().map(|a| (*a).to_owned()).collect();
    args.extend(owner_args(&gate.0));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let h = Harness::start(name, |d, m| Core::start_with_args(d, m, &args)).await;
    h.db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    (h, gate)
}

pub(super) async fn api(
    h: &Harness,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = lina_core::http_client::new()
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
            // A runner's free memory is small; declare what the tool needs (#1040 placement).
            needs: super::Needs {
                memory: Some(128),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;

    let started = Instant::now();
    let origin = lina_node::base(&h.core).to_owned();
    let code = press(&h, "box").await;
    let home = h.dir("home");
    let _node = spawn_node(
        &h,
        &["join", &origin, &code],
        &home,
        // No GPU: a small Apple runner's GPU would hold every CPU it reports.
        &["--host-memory", "0", "--host-cpus", "0", "--gpu", "none"],
    );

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

async fn old_token_is_rejected(h: &Harness, token: &str) {
    let node = h.scripted(token);
    let response = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(token)
        .json(&json!({"room": 1, "tools": [], "claims": [], "facts": super::facts()}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn machine_events(h: &Harness, id: MachineId) -> i64 {
    let sql = "SELECT count(*) FROM public.events
        WHERE source = 'goals' AND kind = 'machine' AND id = $1";
    h.shared(async |tx| Ok(tx.query_one(sql, &[&id.0.to_string()]).await?.get(0)))
        .await
}

#[tokio::test]
async fn remove_and_renew_recover_each_active_run_once_and_publish_the_node_change() {
    for renew in [false, true] {
        let (h, _gate) = gated(
            if renew {
                "button_renew"
            } else {
                "button_remove"
            },
            &[],
        )
        .await;
        let (id, token) = h.join("box").await;
        let node = h.scripted(&token);
        let mut active = Vec::new();
        for title in ["first", "second"] {
            let (_, task, run) = h.queue_one(title, TaskOpts::default()).await;
            let poll = node.poll(1, &[]).await;
            assert_eq!(poll["run"]["run"], json!(run.0));
            active.push((task, run));
        }
        let before = listed(&h, "box").await.unwrap();
        assert_eq!(before["running"], 2);
        assert!(before["seenAt"].is_number());
        let count = machine_events(&h, id).await;
        let (status, change) = api(
            &h,
            Method::POST,
            "/nodes/box/remove",
            Some(json!({"renew":renew})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(machine_events(&h, id).await, count + 1);
        assert_eq!(change["recovered_runs"], 2);
        old_token_is_rejected(&h, &token).await;
        for (task, run) in active {
            let (state, cause, ..) = super::run_info(&h.store, run).await;
            assert_eq!((state.as_str(), cause.as_str()), ("cancelled", "lost"));
            let sql = "SELECT state, claim IS NULL AND lease_until IS NULL FROM goals.runs
                WHERE task_id = $1 ORDER BY attempt";
            let attempts = h
                .shared(async |tx| Ok(tx.query(sql, &[&task.0]).await?))
                .await;
            assert_eq!(attempts.len(), 2);
            assert!(attempts[0].get::<_, bool>(1));
            assert_eq!(attempts[1].get::<_, String>(0), "queued");
        }
        if renew {
            assert_eq!(change["action"], "renewed");
            let invite = &change["invite"];
            assert_eq!(invite["name"], "box");
            assert_eq!(invite["expires_in"], 600);
            let pending = listed(&h, "box").await.unwrap();
            assert_eq!(pending["joined"], false);
            assert_eq!(pending["seenAt"], before["seenAt"]);
            assert_eq!(pending["running"], 0);
            let join = async || {
                api(
                    &h,
                    Method::POST,
                    "/node/join",
                    Some(json!({"code": invite["code"]})),
                )
                .await
            };
            let (status, joined) = join().await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(joined["node"], json!(id.0));
            assert_eq!(join().await.0, StatusCode::UNAUTHORIZED);
            let restored = listed(&h, "box").await.unwrap();
            assert_eq!(restored["joined"], true);
            assert_eq!(restored["seenAt"], before["seenAt"]);
            old_token_is_rejected(&h, &token).await;
        } else {
            assert_eq!(change["action"], "removed");
            assert!(change["invite"].is_null());
            assert!(listed(&h, "box").await.is_none());
        }
    }
}

#[tokio::test]
async fn node_commands_revoke_the_token_and_the_daemon_rejoins_the_same_node() {
    let (h, _gate) = gated("node_commands", &[]).await;
    let (id, token) = h.join("box").await;
    let command = |action| -> Value {
        serde_json::from_str(&h.db.lina_core(&["node", action, "box"])).unwrap()
    };
    let renewed = command("renew");
    old_token_is_rejected(&h, &token).await;
    assert_eq!(listed(&h, "box").await.unwrap()["joined"], false);
    let code = renewed["invite"]["code"].as_str().unwrap();
    let home = h.dir("renew-home");
    let child = spawn_node(&h, &["join", lina_node::base(&h.core), code], &home, &[]);
    eventually("renewed node did not poll", async || {
        let node = listed(&h, "box").await?;
        (node["joined"] == true && node["seenAt"].is_number()).then_some(())
    })
    .await;
    drop(child);
    let state: Value =
        serde_json::from_slice(&fs::read(home.join(".lina-node/state.json")).unwrap()).unwrap();
    let fresh = state["token"].as_str().unwrap();
    assert_eq!(
        h.shared(async |tx| super::nodes::machine_by_token(tx, fresh).await)
            .await,
        Some(id)
    );
    assert_eq!(command("remove")["action"], "removed");
    old_token_is_rejected(&h, fresh).await;
    assert!(listed(&h, "box").await.is_none());
}

#[tokio::test]
async fn inviting_an_expired_name_by_command_replaces_the_code_on_the_same_node() {
    let (h, _gate) = gated("invite_expired_cli", &[]).await;
    let base = lina_node::base(&h.core);
    let invite = || {
        let line =
            h.db.lina_core(&["node", "invite", "box", "--keeper", "alpha", "--core", base]);
        line.trim()
            .strip_prefix(&format!("lina-node join {base} "))
            .unwrap()
            .to_owned()
    };
    let old = invite();
    let id = h
        .shared(async |tx| {
            let sql = "UPDATE public.nodes SET join_until = now() - interval '1 second'
            WHERE name = 'box' AND removed_at IS NULL AND token_sha256 IS NULL RETURNING node_id";
            Ok(tx.query_one(sql, &[]).await?.get::<_, uuid::Uuid>(0))
        })
        .await;
    let fresh = invite();
    assert_ne!(old, fresh);
    let join =
        async |code: &str| api(&h, Method::POST, "/node/join", Some(json!({"code":code}))).await;
    assert_eq!(join(&old).await.0, StatusCode::UNAUTHORIZED);
    let (status, joined) = join(&fresh).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(joined["node"], json!(id));
}

#[tokio::test]
async fn reinviting_a_removed_name_by_command_or_button_joins_a_new_node() {
    for (label, cli) in [("reinvite_cli", true), ("reinvite_button", false)] {
        let (h, _gate) = gated(label, &[]).await;
        let (old, token) = h.join("box").await;
        let (status, _) = api(&h, Method::POST, "/nodes/box/remove", Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        let home = h.dir("replacement");
        let child = if cli {
            spawn_joined(&h, "box", &home, &[])
        } else {
            let code = press(&h, "box").await;
            spawn_node(&h, &["join", lina_node::base(&h.core), &code], &home, &[])
        };
        eventually("the replacement never polled", async || {
            let node = listed(&h, "box").await?;
            (node["joined"] == true && node["seenAt"].is_number()).then_some(())
        })
        .await;
        drop(child);
        old_token_is_rejected(&h, &token).await;
        let state: Value =
            serde_json::from_slice(&fs::read(home.join(".lina-node/state.json")).unwrap()).unwrap();
        let fresh = state["token"].as_str().unwrap();
        h.scripted(fresh).poll(1, &[]).await;
        let new = h
            .shared(async |tx| nodes::machine_by_token(tx, fresh).await)
            .await
            .unwrap();
        assert_ne!(old, new);
        let names = h
            .shared(async |tx| nodes::names(tx, &[old.0, new.0]).await)
            .await;
        assert_eq!(names[&old.0], "box");
        assert_eq!(names[&new.0], "box");
        let (status, body) = api(
            &h,
            Method::POST,
            "/nodes/invites",
            Some(json!({"name":"box"})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "node_exists");
    }
}

#[tokio::test]
async fn editing_a_node_keeps_its_token_and_running_claim_and_publishes_each_change() {
    let (h, _gate) = gated("node_edit", &[]).await;
    h.db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let (id, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (_, _, past) = h.queue_one("Finish the report", TaskOpts::default()).await;
    let first = node.poll(1, &[]).await;
    let first_claim = first["run"]["claim"].as_str().unwrap();
    assert_eq!(
        node.end(&past.0.to_string(), first_claim, "done").await,
        StatusCode::NO_CONTENT
    );
    let (_, _, run) = h.queue_one("Check the claim", TaskOpts::default()).await;
    let given = node.poll(1, &[]).await;
    let run_id = run.0.to_string();
    assert_eq!(given["run"]["run"], run_id);
    let claim = given["run"]["claim"].as_str().unwrap();
    let count = machine_events(&h, id).await;
    let line =
        h.db.lina_core(&["node", "set", "box", "--name", "desk", "--keeper", "beta"]);
    let changed: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        changed,
        json!({"name":"desk", "keeper":"beta", "os_only":false})
    );
    assert_eq!(machine_events(&h, id).await, count + 1);
    assert!(listed(&h, "box").await.is_none());
    let desk = listed(&h, "desk").await.unwrap();
    assert_eq!(desk["keeper"], "beta");
    assert_eq!(desk["osOnly"], json!(false));
    let (status, updated) = api(
        &h,
        Method::PATCH,
        "/nodes/desk",
        Some(json!({"name":" shelf ", "keeper":"alpha"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(
        updated,
        json!({"name":"shelf", "keeper":"alpha", "os_only":false})
    );
    assert_eq!(machine_events(&h, id).await, count + 2);
    let os_only_line =
        h.db.lina_core(&["node", "set", "shelf", "--os-only", "true"]);
    let os_only_changed: Value = serde_json::from_str(&os_only_line).unwrap();
    assert_eq!(
        os_only_changed,
        json!({"name":"shelf", "keeper":"alpha", "os_only":true})
    );
    assert_eq!(listed(&h, "shelf").await.unwrap()["osOnly"], json!(true));
    let names = h.shared(async |tx| nodes::names(tx, &[id.0]).await).await;
    assert_eq!(names[&id.0], "shelf");
    assert_eq!(
        h.shared(async |tx| nodes::machine_by_token(tx, &token).await)
            .await,
        Some(id)
    );
    let poll = node.poll(0, &[(&run_id, claim)]).await;
    assert_eq!(poll["stop"], json!([]));
    // Heartbeats without os_only must not clobber the server-side os_only setting.
    assert_eq!(listed(&h, "shelf").await.unwrap()["osOnly"], json!(true));
    let (state, _, machine, ..) = super::run_lease(&h.store, run).await;
    assert_eq!(state, "running");
    assert_eq!(machine, Some(id.0));
    assert_eq!(super::run_lease(&h.store, past).await.2, Some(id.0));
}

#[path = "ledger_proof.rs"]
mod ledger_proof;

#[path = "probe.rs"]
pub(super) mod probe;

#[path = "version_window.rs"]
mod version_window;
