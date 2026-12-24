use std::fs::{self, File};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use lina_core::goals::{self, Claimed, End};
use lina_core::nodes::{self, Ask, MachineId};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};

use crate::magpie::Magpie;
use crate::server::{self, Core, OTHER_ADDRESS, OWNER_ADDRESS, owner_args};
use crate::support::Database;
use crate::{api_get, api_req, db_init, new_task, open_goal, plan, queue, store, tmp_dir};

const WAIT: Duration = Duration::from_secs(10);
const ADDRESS: &str = "https://sign.in/?code=1";

struct Served {
    _db: Database,
    core: Core,
    _m: Magpie,
    dir: PathBuf,
    s: Store,
    m: MachineId,
}
impl Served {
    async fn start(name: &str) -> Self {
        let db = db_init(name, &["alpha"]);
        let s = store(&db, 1).await;
        let m = sh! { &s, |tx| {
            let m = nodes::machine_invite(tx, "box", &AgentId::new("alpha"), "code-1", Duration::from_secs(60)).await?.unwrap();
            tx.execute("UPDATE public.nodes SET tools = '{\"codex\": {}, \"claude\": {}}' WHERE node_id = $1", &[&m.0]).await?;
            Ok(m)
        } };
        let (dir, magpie) = (
            tmp_dir(&format!("devices-{name}")),
            Magpie::start(Vec::new()),
        );
        let stdout = dir.join("stdout");
        let child = server::command(&db, &magpie)
            .args(owner_args(&dir))
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(dir.join("stderr")).unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + WAIT;
        let line = loop {
            if let Some((l, _)) = fs::read_to_string(&stdout).unwrap().split_once('\n') {
                break l.to_owned();
            }
            ok! { Instant::now() < deadline, "lina-core serve wrote no line" };
            thread::sleep(Duration::from_millis(20));
        };
        Self {
            _db: db,
            core: Core::listening(child, &line),
            _m: magpie,
            dir,
            s,
            m,
        }
    }
    async fn post(&self, p: &str, from: Option<&str>, b: &Value) -> (u16, String) {
        let r = api_req(Method::POST, &self.core, p, Some(server::TOKEN), from)
            .json(b)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }
    async fn err(
        &self,
        p: &str,
        from: Option<&str>,
        b: &Value,
        st_want: u16,
        code: &str,
    ) -> String {
        let (st, ans) = self.post(p, from, b).await;
        eq! { (st, err_code(&ans)), (st_want, json!(code)), "{ans}" };
        ans
    }
    async fn tools(&self) -> (Value, String) {
        let r = api_get(&self.core, "/nodes").await;
        eq! { r.status(), 200 };
        let body = r.text().await.unwrap();
        let read: Value = serde_json::from_str(&body).unwrap();
        let m = read["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "box")
            .unwrap_or_else(|| panic!("no box: {read}"));
        (m["tools"].clone(), body)
    }
    async fn running(&self) -> Claimed {
        let g = open_goal(&self.s, "alpha", "Ship it", None).await;
        let t = plan(&self.s, g, &[new_task("Write it", &[])]).await[0];
        queue(&self.s, t, None).await;
        sh! { &self.s, |tx| goals::run_claim(tx, self.m, &["codex".into()], &[], Duration::from_secs(60)).await }.expect("takes run")
    }
    async fn asks(&self) -> Vec<(String, String, String)> {
        sh! { &self.s, |tx| Ok(tx.query("SELECT action, target, state FROM public.node_asks ORDER BY asked_at, ask_id", &[]).await?.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect()) }
    }
    async fn events(&self) -> Vec<String> {
        sh! { &self.s, |tx| Ok(tx.query("SELECT id FROM public.events WHERE source = 'goals' AND kind = 'machine' ORDER BY seq", &[]).await?.iter().map(|r| r.get(0)).collect()) }
    }
}

fn err_code(body: &str) -> Value {
    serde_json::from_str::<Value>(body).unwrap()["error"]["code"].clone()
}
fn r_row(name: &str, sign_in: Option<&str>, signing_in: bool) -> Value {
    json!({"name": name, "state": "passing", "failure": null, "signIn": sign_in, "signingIn": signing_in})
}

#[tokio::test]
async fn a_restart_is_refused_while_a_run_is_active_and_asking_again_is_the_same_ask() {
    let s = Served::start("devices_restart").await;
    let (run, events, restart) = (
        s.running().await,
        s.events().await,
        json!({"service": "worker"}),
    );
    s.err(
        "/nodes/box/restart",
        Some(OWNER_ADDRESS),
        &restart,
        409,
        "run_active",
    )
    .await;
    eq! { (s.asks().await, s.events().await), (vec![], events) };
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: None,
        head: None,
    };
    sh! { &s.s, |tx| goals::run_end(tx, run.run, run.claim, end).await };
    let started = json!({"ok": true, "device": "box", "action": "restart", "state": "started"});
    for _ in 0..2 {
        let (st, body) = s
            .post("/nodes/box/restart", Some(OWNER_ADDRESS), &restart)
            .await;
        eq! { (st, serde_json::from_str::<Value>(&body).unwrap()), (200, started.clone()), "{body}" };
    }
    eq! { s.asks().await, [("restart".into(), "worker".into(), "started".into())] };
}

#[tokio::test]
async fn a_sign_in_answers_at_once_and_its_end_shows_in_the_tool_with_no_address_anywhere() {
    let s = Served::start("devices_sign_in").await;
    let evs = |n: usize| vec![s.m.0.to_string(); n];
    eq! { s.events().await, evs(1) };
    let (mut answers, codex) = (Vec::new(), json!({"tool": "codex"}));
    let (st, body) = s
        .post("/nodes/box/sign-in", Some(OWNER_ADDRESS), &codex)
        .await;
    eq! { (st, serde_json::from_str::<Value>(&body).unwrap()), (202, json!({"ok": true, "device": "box", "action": "sign-in", "state": "started"})), "{body}" };
    answers.push(body);
    eq! { s.events().await, evs(2) };
    let (read, body) = s.tools().await;
    let mut pending = r_row("codex", None, true);
    let ask: uuid::Uuid = sh! { &s.s, |tx| Ok(tx.query_one("SELECT ask_id FROM public.node_asks", &[]).await?.get(0)) };
    pending["signInRequest"] = json!(ask);
    eq! { read, json!([r_row("claude", None, false), pending]) };
    answers.push(body);
    answers.push(
        s.err(
            "/nodes/box/sign-in",
            Some(OWNER_ADDRESS),
            &codex,
            409,
            "sign_in_running",
        )
        .await,
    );
    eq! { s.events().await, evs(2) };
    let end = async |st: &str| sh! { &s.s, |tx| nodes::machine_ask_end(tx, "box", Ask::SignIn { tool: "codex" }, st).await };
    ok! { !end(ADDRESS).await, "an address is not one word" };
    eq! { s.events().await, evs(2) };
    ok! { end("signed_in").await };
    eq! { s.events().await, evs(3) };
    let (read, body) = s.tools().await;
    eq! { read, json!([r_row("claude", None, false), r_row("codex", Some("unverified"), false)]) };
    answers.push(body);
    let rows: Vec<String> = sh! { &s.s, |tx| Ok(tx.query("SELECT row_to_json(e)::text FROM public.events e", &[]).await?.iter().map(|r| r.get(0)).collect()) };
    drop(s.core);
    let output = ["stdout", "stderr"].map(|f| fs::read_to_string(s.dir.join(f)).unwrap());
    for text in answers.into_iter().chain(output).chain(rows) {
        ok! { !text.contains("sign.in") && !text.contains("code=1"), "{text}" };
    }
}

/// An agent's command reaches the core as this test does: over loopback, as the core's own user, with a valid token.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_local_program_of_the_core_s_own_user_cannot_name_an_owner_device() {
    let db = crate::db_init("devices_local_caller", &["alpha"]);
    let m = crate::magpie::Magpie::start(Vec::new());
    let mut args = owner_args(&crate::tmp_dir("devices_local_caller"));
    let body = json!({"name": "tablet"});
    let mut answers = Vec::new();
    let own: u32 = args.last().unwrap().parse().unwrap();
    // The believed proxy runs as this test's user, then as another one.
    for proxy in [own, own + 1] {
        *args.last_mut().unwrap() = proxy.to_string();
        let flags: Vec<&str> = args.iter().map(String::as_str).collect();
        let core = Core::start_with_args(&db, &m, &flags);
        let sent = Some(OWNER_ADDRESS);
        let (status, answer) =
            crate::api_json(&core, reqwest::Method::POST, "/pairings", sent, Some(&body)).await;
        answers.push((status, answer["error"]["code"].clone()));
    }
    assert_eq!(
        answers,
        [(200, Value::Null), (403, json!("not_owner_device"))]
    );
}

#[tokio::test]
async fn a_restart_and_a_sign_in_from_a_device_that_is_not_the_owner_s_are_refused() {
    let s = Served::start("devices_not_owner").await;
    let events = s.events().await;
    for (p, body) in [
        ("/nodes/box/restart", json!({"service": "worker"})),
        ("/nodes/box/sign-in", json!({"tool": "codex"})),
    ] {
        for from in [Some(OTHER_ADDRESS), None] {
            s.err(p, from, &body, 403, "not_owner_device").await;
        }
    }
    eq! { (s.asks().await, s.events().await), (vec![], events) };
}

#[tokio::test]
async fn a_sign_in_that_still_sends_the_field_runner_is_told_to_send_tool_and_starts_nothing() {
    let s = Served::start("devices_old_field").await;
    let events = s.events().await;
    let told = s
        .err(
            "/nodes/box/sign-in",
            Some(OWNER_ADDRESS),
            &json!({"runner": "codex"}),
            400,
            "renamed_field",
        )
        .await;
    let message = serde_json::from_str::<Value>(&told).unwrap()["error"]["message"].to_string();
    ok! { message.contains("runner") && message.contains("tool"), "{message}" };
    s.err(
        "/nodes/box/sign-in",
        Some(OWNER_ADDRESS),
        &json!({}),
        400,
        "invalid_tool",
    )
    .await;
    s.err(
        "/nodes/box/sign-in",
        Some(OWNER_ADDRESS),
        &json!({"tool": "nothing"}),
        400,
        "unknown_tool",
    )
    .await;
    eq! { (s.asks().await, s.events().await), (vec![], events) };
}

#[test]
fn serve_refuses_an_owner_login_without_devices_or_devices_without_a_login() {
    let login = "owner@example.com";
    for owner in [["--owner-login", login], ["--owner-devices", "phone"]] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args([
                "serve",
                "--listen",
                "127.0.0.1:0",
                "--engine",
                "lina-engine",
            ])
            .args(owner)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{owner:?} alone started: {said}");
        assert!(
            said.contains("--owner-login and --owner-devices go together"),
            "{said}"
        );
        assert!(!said.contains(login) && !said.contains("phone"), "{said}");
    }
}

#[test]
fn serve_no_longer_takes_owner_agents() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args([
            "serve",
            "--listen",
            "127.0.0.1:0",
            "--engine",
            "lina-engine",
        ])
        .args(["--owner-agents", "builder"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{said}");
    assert!(!said.contains("owner-agents"), "{said}");
}

#[tokio::test]
async fn node_reports_only_the_outcome_of_the_requested_login() {
    use std::os::unix::fs::PermissionsExt;
    for (case, tool, args, exit, check, outcome) in [
        ("confirmed", "codex", "login", Some(0), 0, "verified"),
        ("none", "codex", "login", Some(0), 0, "unverified"),
        ("error", "codex", "login", Some(0), 1, "check_failed"),
        ("absent", "claude", "auth login", Some(0), 1, "signed_out"),
        (
            "interrupt",
            "claude",
            "auth login",
            Some(130),
            0,
            "cancelled",
        ),
        ("failure", "codex", "login", Some(1), 0, "failed"),
        ("missing", "codex", "login", None, 0, "failed"),
    ] {
        let s = Served::start(&format!("devices_login_{case}")).await;
        sh! { &s.s, |tx| nodes::machine_join(tx, "code-1", "synthetic-node").await }.unwrap();
        let (status, _) = s
            .post(
                "/nodes/box/sign-in",
                Some(OWNER_ADDRESS),
                &json!({"tool":tool}),
            )
            .await;
        eq! { status, 202 };
        let folder = s.dir.join("node");
        fs::create_dir_all(&folder).unwrap();
        let base = s.core.agents.strip_suffix("/api/lina/agents").unwrap();
        fs::write(
            folder.join("state.json"),
            json!({"core":base,"token":"synthetic-node","room":1}).to_string(),
        )
        .unwrap();
        let version_marker = uuid::Uuid::new_v4().to_string();
        if let Some(exit) = exit {
            let binary = folder.join(tool);
            fs::write(
                &binary,
                format!(
                    r#"#!/bin/sh
if [ "{case}" = failure ] && [ "$*" = "--version" ]; then
    echo '{version_marker}'
    exit 2
fi
if [ "$*" = "login status" ] || [ "$*" = "auth status" ]; then
    echo status >> "$HOME/calls"
    echo '{ADDRESS}' >&2
    exit {check}
fi
[ "$*" = "{args}" ] || exit 2
echo login >> "$HOME/calls"
echo '{ADDRESS}' >&2
if [ "{case}" = none ]; then
    printf '#!%s/missing-interpreter\n' "$HOME" > "$0.next" || exit 1
    /bin/chmod 700 "$0.next" || exit 1
    exec /bin/mv "$0.next" "$0"
fi
exit {exit}
"#
                ),
            )
            .unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut node = tokio::process::Command::new(crate::support::sibling_bin("lina-node"))
            .arg("run")
            .arg(&folder)
            .env_clear()
            .env("HOME", &folder)
            .env("PATH", &folder)
            .kill_on_drop(true)
            .stderr(File::create(folder.join("errors")).unwrap())
            .spawn()
            .unwrap();
        let until = Instant::now() + WAIT;
        let row = loop {
            let asks = s.asks().await;
            assert_eq!(asks.len(), 1, "{case}: {asks:?}");
            let (_, target, state) = &asks[0];
            assert_eq!(target, tool);
            let (tools, _) = s.tools().await;
            let row = tools.as_array().unwrap().iter().find(|r| r["name"] == tool);
            if state != "started"
                && let Some(row) = row
                && (case != "failure"
                    || (row["failure"]["kind"] == "version"
                        && row["failure"]["tail"] == version_marker))
            {
                break row.clone();
            }
            assert!(Instant::now() < until, "{case}: {tool} {state} {tools}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let _ = node.kill().await;
        let errors = fs::read_to_string(folder.join("errors")).unwrap();
        ok! { !errors.contains(ADDRESS) };
        eq! { s.asks().await[0].2.as_str(), outcome, "{errors}" };
        assert_eq!(folder.join(tool).is_file(), exit.is_some());
        assert_eq!(row["missing"] == true, exit.is_none());
        if outcome == "verified" {
            assert_eq!(row["signIn"], "signed_in");
            assert_eq!(row["signInChecked"], true);
        } else {
            assert_eq!(row["signIn"], outcome);
            assert!(row.get("signInChecked").is_none());
        }
        if exit.is_none() {
            ok! { !folder.join("calls").exists() };
            assert_eq!(row["state"], "failing");
        } else {
            let calls = if exit == Some(0) && case != "none" {
                "login\nstatus\n"
            } else {
                "login\n"
            };
            eq! { fs::read_to_string(folder.join("calls")).unwrap(), calls };
        }
    }
}

#[tokio::test]
async fn only_the_dispatched_node_can_finish_an_open_sign_in_once() {
    let s = Served::start("devices_login_owner").await;
    sh! { &s.s, |tx| {
        nodes::machine_join(tx, "code-1", "first-node").await?.unwrap();
        nodes::machine_invite(tx, "other", &AgentId::new("alpha"), "code-2", Duration::from_secs(60)).await?.unwrap();
        nodes::machine_join(tx, "code-2", "second-node").await?.unwrap();
        Ok(())
    } };
    let request = async || {
        s.post(
            "/nodes/box/sign-in",
            Some(OWNER_ADDRESS),
            &json!({"tool":"codex"}),
        )
        .await
        .0
    };
    let poll = async |token: &str| {
        api_req(Method::POST, &s.core, "/node/poll", None, None)
        .bearer_auth(token).json(&json!({"build":lina_core::VERSION,"room":0,"tools":["codex"],"claims":[],"accepts_sign_in":true,
        "facts":{"os":"linux","arch":"x86_64","cpus":1,"memory":1,"slots":1,"steady":true,"fast_link":true}}))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap()
    };
    eq! { request().await, 202 };
    ok! { poll("second-node").await.get("sign_in").is_none() };
    let given = poll("first-node").await;
    let ask = given["sign_in"]["ask"].as_str().unwrap();
    ok! { poll("first-node").await.get("sign_in").is_none() };
    let end = async |token: &str, ask: &str, state: &str| {
        api_req(
            Method::POST,
            &s.core,
            &format!("/node/sign-ins/{ask}/end"),
            None,
            None,
        )
        .bearer_auth(token)
        .json(&json!({"outcome":state}))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
    };
    eq! { end("second-node", ask, "signed_in").await, 409 };
    eq! { end("first-node", ask, ADDRESS).await, 400 };
    eq! { end("first-node", ask, "cancelled").await, 204 };
    eq! { request().await, 202 };
    eq! { end("first-node", ask, "signed_in").await, 409 };
    let (tools, _) = s.tools().await;
    let next = poll("first-node").await;
    let mut pending = r_row("codex", Some("cancelled"), true);
    pending["signInRequest"] = next["sign_in"]["ask"].clone();
    eq! { tools, json!([pending]) };
    ok! { next["sign_in"]["ask"].as_str().is_some_and(|id| id != ask) };
    sh! { &s.s, |tx| {
        tx.execute("UPDATE public.node_asks SET dispatched_at = now() - interval '11 minutes' WHERE ended_at IS NULL", &[]).await?;
        Ok(())
    } };
    let late = next["sign_in"]["ask"].as_str().unwrap();
    eq! { end("first-node", late, "codex_verified").await, 409 };
    ok! { poll("first-node").await.get("sign_in").is_none() };
    eq! { end("first-node", late, "codex_verified").await, 409 };
    let (tools, _) = s.tools().await;
    eq! { tools, json!([r_row("codex", Some("expired"), false)]) };
}

#[tokio::test]
async fn runner_evidence_and_owner_cancellation_are_bound_to_one_request() {
    let s = Served::start("devices_runner_evidence").await;
    sh! { &s.s, |tx| nodes::machine_join(tx, "code-1", "fixture-node").await }.unwrap();
    let start = async || {
        s.post(
            "/nodes/box/sign-in",
            Some(OWNER_ADDRESS),
            &json!({"tool":"codex"}),
        )
        .await
        .0
    };
    let poll = async || {
        api_req(Method::POST, &s.core, "/node/poll", None, None)
        .bearer_auth("fixture-node").json(&json!({"build":lina_core::VERSION,"room":0,"tools":["codex"],"claims":[],"accepts_sign_in":true,
        "facts":{"os":"linux","arch":"x86_64","cpus":1,"memory":1,"slots":1,"steady":true,"fast_link":true}}))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap()
    };
    let report = async |id: &str, outcome: &str| {
        api_req(
            Method::POST,
            &s.core,
            &format!("/node/sign-ins/{id}/end"),
            None,
            None,
        )
        .bearer_auth("fixture-node")
        .json(&json!({"outcome":outcome}))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
    };
    let cancel = async |id: &str| {
        s.post(
            &format!("/nodes/box/sign-in/{id}/cancel"),
            Some(OWNER_ADDRESS),
            &json!({}),
        )
        .await
        .0
    };
    assert_eq!(start().await, 202);
    let old = poll().await;
    let id = old["sign_in"]["ask"].as_str().unwrap();
    assert_eq!(report(id, "signed_in").await, 204);
    assert_eq!(s.tools().await.0[0]["signIn"], "unverified");
    assert_eq!(start().await, 202);
    let pending = poll().await;
    let open = pending["sign_in"]["ask"].as_str().unwrap();
    assert_eq!(s.tools().await.0[0]["signInRequest"], open);
    assert_eq!(
        s.post(
            &format!("/nodes/box/sign-in/{open}/cancel"),
            Some(OTHER_ADDRESS),
            &json!({})
        )
        .await
        .0,
        403
    );
    assert_eq!(cancel(open).await, 204);
    assert_eq!(s.tools().await.0[0]["signIn"], "cancelled");
    assert_eq!(start().await, 202);
    let retry = poll().await;
    let current = retry["sign_in"]["ask"].as_str().unwrap();
    assert_ne!(current, open);
    assert_eq!(retry["active_sign_ins"], json!([current]));
    assert_eq!(cancel(open).await, 409);
    assert_eq!(report(open, "codex_verified").await, 409);
    assert_eq!(report(current, "claude_verified").await, 409);
    assert_eq!(s.tools().await.0[0]["signInRequest"], current);
    assert_eq!(report(current, "codex_verified").await, 204);
    let row = &s.tools().await.0[0];
    assert_eq!(row["signIn"], "signed_in");
    assert_eq!(row["signInChecked"], true);
    assert_eq!(cancel(current).await, 409);
    assert_eq!(start().await, 202);
    let race = poll().await;
    let contender = race["sign_in"]["ask"].as_str().unwrap();
    let results = tokio::join!(cancel(contender), report(contender, "codex_verified"));
    let expected = match results {
        (204, 409) => "cancelled",
        (409, 204) => "signed_in",
        _ => panic!("unexpected {results:?}"),
    };
    assert_eq!(s.tools().await.0[0]["signIn"], expected);
}

#[tokio::test]
async fn runner_expiry_does_not_wait_for_another_node_poll() {
    let s = Served::start("devices_runner_expiry").await;
    let start = async || {
        s.post(
            "/nodes/box/sign-in",
            Some(OWNER_ADDRESS),
            &json!({"tool":"codex"}),
        )
        .await
        .0
    };
    assert_eq!(start().await, 202);
    let age = async || sh! { &s.s, |tx| { tx.execute("UPDATE public.node_asks SET asked_at=now()-interval '11 minutes' WHERE ended_at IS NULL", &[]).await?; Ok(()) } };
    age().await;
    assert_eq!(start().await, 202);
    assert_eq!(s.asks().await[0].2, "expired");
    age().await;
    let row = &s.tools().await.0[1];
    assert_eq!(row["signIn"], "expired");
    assert_eq!(row["signingIn"], false);
    assert_eq!(start().await, 202);
    age().await;
    let until = Instant::now() + WAIT;
    while s.asks().await.iter().any(|r| r.2 == "started") {
        assert!(Instant::now() < until, "core left an expired sign-in open");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn missing_runner_keeps_its_failed_request_until_the_owner_retries() {
    use std::os::unix::fs::PermissionsExt;
    let s = Served::start("devices_runner_missing").await;
    sh! { &s.s, |tx| nodes::machine_join(tx, "code-1", "synthetic-node").await }.unwrap();
    let start = async || {
        s.post(
            "/nodes/box/sign-in",
            Some(OWNER_ADDRESS),
            &json!({"tool":"codex"}),
        )
        .await
        .0
    };
    let folder = s.dir.join("node");
    fs::create_dir_all(&folder).unwrap();
    let base = s.core.agents.strip_suffix("/api/lina/agents").unwrap();
    fs::write(
        folder.join("state.json"),
        json!({"core":base,"token":"synthetic-node","room":1}).to_string(),
    )
    .unwrap();
    let launch = || {
        tokio::process::Command::new(crate::support::sibling_bin("lina-node"))
            .arg("run")
            .arg(&folder)
            .env_clear()
            .env("HOME", &folder)
            .env("PATH", &folder)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let finish = async || {
        let mut node = launch();
        let until = Instant::now() + WAIT;
        while s.asks().await.last().unwrap().2 == "started"
            || !s
                .tools()
                .await
                .0
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "codex")
        {
            assert!(Instant::now() < until);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        node.kill().await.unwrap();
    };
    assert_eq!(start().await, 202);
    finish().await;
    assert_eq!(s.asks().await[0].2, "failed");
    let (missing, _) = s.tools().await;
    assert_eq!(
        missing,
        json!([{"name":"codex","state":"failing","failure":null,"missing":true,"signIn":"failed","signingIn":false}])
    );
    assert_eq!(s.tools().await.0, missing);
    assert_eq!(start().await, 400);
    let advertised: Vec<String> = sh! { &s.s, |tx| Ok(tx.query_one("SELECT ARRAY(SELECT jsonb_object_keys(tools)) FROM public.nodes WHERE name='box'",&[]).await?.get(0)) };
    assert!(advertised.is_empty());
    let binary = folder.join("codex");
    fs::write(
        &binary,
        r#"#!/bin/sh
case "$*" in
--version) echo 1 ;;
update|login|'login status') exit 0 ;;
exec\ *)
    read -r title
    read -r action format value redirect file
    [ "$action" = printf ] && [ "$file" = proof.txt ] || exit 1
    printf '%s\n' "$value" > proof.txt ;;
*) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let mut restored = launch();
    let until = Instant::now() + WAIT;
    while s.tools().await.0[0]["state"] != "passing" {
        assert!(Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    restored.kill().await.unwrap();
    assert_eq!(
        s.tools().await.0,
        json!([r_row("codex", Some("failed"), false)])
    );
    assert_eq!(start().await, 202);
    let (pending, _) = s.tools().await;
    assert_eq!(pending[0]["signingIn"], true);
    assert!(pending[0]["signInRequest"].is_string());
    finish().await;
    let (completed, _) = s.tools().await;
    assert_eq!(completed[0]["signingIn"], false);
    assert_eq!(completed[0]["signIn"], "signed_in");
    assert_eq!(completed[0]["signInChecked"], true);
    let goal = open_goal(&s.s, "alpha", "Verify runner availability", None).await;
    let task = plan(&s.s, goal, &[new_task("Use the requested runner", &[])]).await[0];
    let queued = queue(&s.s, task, Some("codex")).await.unwrap();
    let claim = async |tools: &[String]| sh! { &s.s, |tx| goals::run_claim(tx, s.m, tools, &[], Duration::from_secs(60)).await };
    assert!(claim(&advertised).await.is_none());
    assert_eq!(claim(&["codex".into()]).await.unwrap().run, queued);
}
