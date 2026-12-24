//! A signed-in run on the real node path (lina#168): the core gives the lease with the claim, `lina-node` starts the
//! browser host and names its address to the engine, the pages reach the activity, and the account's next run starts
//! only after the host has saved. The host is a script here; `services/browser` tests the real one.

use std::fs;
use std::net::TcpListener;

use lina_core::goals::browser_profiles::{self, Need};
use lina_core::goals::{RunId, TaskId};
use lina_core::nodes::MachineId;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Harness, TaskOpts, eventually};

const SITE: &str = "https://shop.example";

/// Ends its turn once the test leaves `done` in the work folder, or the folder is gone with the test.
const ENGINE: &str = r#"#!/bin/sh
case "${1:-}" in
--version) echo 'lina-agent-runtime/test'; exit 0;;
lina) ;;
*) exit 1;;
esac
echo '{"type":"hello","version":1,"build":"test"}'
read -r open || exit 0
read -r said || exit 0
printf '%s\n' "$said" > said.json
printf '%s\n' "$NO_PROXY" > direct
printf '%s\n' "$open" > open.part
mv open.part open.json
until [ -e done ] || [ ! -e open.json ]; do sleep 0.1; done
echo '{"type":"settled","says":1,"outcome":"completed"}'
read -r close || exit 0
"#;

/// Stands in for Node.js, which starts `main.ts`. It saves only when the test lets it.
const HOST: &str = r#"#!/bin/sh
cd "$(dirname "$0")/.." || exit 1
read -r given || exit 1
printf '%s\n' "$given" >> given.jsonl
printf '%s|%s|%s\n' "$*" "${HTTP_PROXY:-none}" "${LINA_CANARY:-none}" >> started
echo 'listening on http://127.0.0.1:9'
echo 'run the-run'
echo 'page https://shop.example/orders'
cat > /dev/null
echo asked >> closing
until [ -e save ] || [ ! -e started ]; do sleep 0.1; done
echo saved >> closing
"#;

async fn needs(h: &Harness, title: &str, need: Need) -> (TaskId, RunId) {
    let opts = TaskOpts {
        tool: Some("lina-engine"),
        ..Default::default()
    };
    let (_, task, run) = h.queue_one(title, opts).await;
    let sql = "UPDATE goals.tasks SET needs = needs || jsonb_build_object('browser', $2::jsonb) WHERE task_id = $1";
    let need = serde_json::to_value(need).unwrap();
    h.shared(async |tx| Ok(tx.execute(sql, &[&task.0, &need]).await?))
        .await;
    (task, run)
}

async fn profile(h: &Harness, node: MachineId) -> Need {
    let need = Need {
        profile: Uuid::new_v4(),
        node: node.0,
        headed: false,
    };
    h.store
        .scoped(&lina_core::store::AgentId::new("alpha"), async |tx| {
            browser_profiles::make(tx, &need, "work", SITE, "shop login").await
        })
        .await
        .unwrap();
    need
}

/// Notes what became of three tries before its turn goes on: the host, the debugging port and the port's file.
const PRYING: &str = r#"try() { out=$("$@" 2>&1) && echo reached || printf '%s\n' "$out" | tail -n 1; }
dial() { try bash -c 'exec 3<>"/dev/tcp/127.0.0.1/$0"' "$1"; }
{ dial HOST; dial DEBUGGER; try cat FOLDER/DevToolsActivePort; } > tried
printf '%s\n' "$open" > open.part"#;

#[tokio::test]
async fn a_worker_reaches_its_browser_host_but_neither_the_debugger_nor_the_profile() {
    let h = Harness::with_args("node_browser_confined", &["--lease", "90"]).await;
    let (host, debugger) = (
        TcpListener::bind("127.0.0.1:0").unwrap(),
        TcpListener::bind("127.0.0.1:0").unwrap(),
    );
    let port = |of: &TcpListener| of.local_addr().unwrap().port().to_string();
    let (id, token) = h.join("holder").await;
    let need = profile(&h, id).await;
    let folder = h
        .dir("holder")
        .join("browser-profiles")
        .join(need.profile.to_string());
    let file = folder.join("DevToolsActivePort");
    let prying = PRYING
        .replace("HOST", &port(&host))
        .replace("DEBUGGER", &port(&debugger))
        .replace("FOLDER", folder.to_str().unwrap());
    h.install(
        "lina-agent-runtime",
        &ENGINE.replace("printf '%s\\n' \"$open\" > open.part", &prying),
    );
    h.install(
        "node",
        &HOST
            .replace("127.0.0.1:9", &format!("127.0.0.1:{}", port(&host)))
            .replace(
                "echo 'run the-run'",
                &format!(
                    "echo {} > '{}'\necho 'run the-run'",
                    port(&debugger),
                    file.display()
                ),
            ),
    );
    let program = h.dir("main.ts");
    fs::write(&program, "").unwrap();
    fs::write(h.dir("save"), "").unwrap();
    let (task, _) = needs(&h, "pry", need).await;
    let mut node = h.runner(
        "holder",
        &token,
        1,
        &["--browser-host", program.to_str().unwrap()],
    );
    assert_eq!(
        node.logged("tools on PATH").await,
        "lina-node: tools on PATH: lina-engine",
        "no other tool is kept from the profiles"
    );
    let work = h.task_dir("holder", task).join("work");
    let tried = eventually("the engine never started", async || {
        work.join("open.json")
            .exists()
            .then(|| fs::read_to_string(work.join("tried")).unwrap())
    })
    .await;
    assert_eq!(
        fs::read_to_string(&file).unwrap().trim(),
        port(&debugger),
        "the file is there"
    );
    let tried: Vec<&str> = tried.lines().collect();
    assert_eq!(tried.len(), 3, "{tried:?}");
    assert_eq!(tried[0], "reached", "the host answers");
    assert!(
        tried[1].ends_with("Permission denied"),
        "the debugging port: {tried:?}"
    );
    assert!(
        tried[2].ends_with("Permission denied"),
        "the profile's folder: {tried:?}"
    );
    fs::write(work.join("done"), "").unwrap();
}

#[tokio::test]
async fn a_signed_in_run_gets_its_browser_and_the_next_one_waits_until_that_browser_is_saved() {
    let h = Harness::with_args("node_browser", &["--lease", "90"]).await;
    h.install("lina-agent-runtime", ENGINE);
    h.install("node", HOST);
    let program = h.dir("main.ts");
    fs::write(&program, "").unwrap();
    let (id, token) = h.join("holder").await;
    let need = profile(&h, id).await;
    let (first, run) = needs(&h, "first", need).await;
    let (second, waits) = needs(&h, "second", need).await;
    let env = [("LINA_CANARY", "of the node")];
    let _node = super::lina_node::Runner::start_with_env(
        &h.dir("holder"),
        super::lina_node::base(&h.core),
        &token,
        2,
        &h.bin,
        &["--browser-host", program.to_str().unwrap()],
        &env,
    );
    let work = |task: TaskId| h.task_dir("holder", task).join("work");
    let open = async |task: TaskId| -> Value {
        let file = work(task).join("open.json");
        let text = eventually("the engine never started", async || {
            fs::read_to_string(&file).ok()
        })
        .await;
        serde_json::from_str(&text).unwrap()
    };

    assert_eq!(
        open(first).await["browser"],
        json!({"url": "http://127.0.0.1:9", "run": "the-run"})
    );
    let direct = fs::read_to_string(work(first).join("direct")).unwrap();
    assert_eq!(direct.trim(), "127.0.0.1:9", "only the host's own address");
    let said = fs::read_to_string(work(first).join("said.json")).unwrap();
    assert!(
        said.contains("Your browser tool drives the browser that keeps this account's sign-in on https://shop.example."),
        "{said}"
    );
    let started = fs::read_to_string(h.dir("started")).unwrap();
    let (args, rest) = started.trim().split_once('|').unwrap();
    assert_eq!(
        args,
        format!("{} --port 0 --leased", program.to_str().unwrap())
    );
    assert!(
        rest.starts_with("http://127.0.0.1:"),
        "behind the gate: {rest}"
    );
    assert!(rest.ends_with("|none"), "nothing else of the node: {rest}");
    let given = || -> Vec<Value> {
        let text = fs::read_to_string(h.dir("given.jsonl")).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };
    let lease = &given()[0]["lease"];
    assert_eq!(
        (&lease["run"], &lease["profile_generation"]),
        (&json!(run.0), &json!(1))
    );
    let folder = h
        .dir("holder")
        .join("browser-profiles")
        .join(need.profile.to_string());
    let named = fs::canonicalize(given()[0]["folder"].as_str().unwrap()).unwrap();
    assert_eq!(named, folder.canonicalize().unwrap());

    let visited = "SELECT array_agg(kind || ' ' || coalesce(data->>'address', data->>'intent') ORDER BY seq)
        FROM goals.run_activity WHERE run_id = $1 AND (kind = 'source' OR data->>'name' = 'browser')";
    let rows: Vec<String> = eventually("the page never reached the activity", async || {
        h.shared(async |tx| Ok(tx.query_one(visited, &[&run.0]).await?.get(0)))
            .await
    })
    .await;
    assert_eq!(
        rows,
        [
            "step https://shop.example/orders",
            "source https://shop.example/orders"
        ]
    );

    // The run is over, and its browser takes its time to save.
    fs::write(work(first).join("done"), "").unwrap();
    eventually("the browser was not asked to end", async || {
        h.dir("closing").exists().then_some(())
    })
    .await;
    // A later run without a profile wakes the node. Once it is under way, the core has passed over the waiting one.
    let opts = TaskOpts {
        tool: Some("lina-engine"),
        ..Default::default()
    };
    let (_, other, _) = h.queue_one("other", opts).await;
    open(other).await;
    assert_eq!(h.run_state(waits).await, "queued");
    assert!(!work(second).join("open.json").exists());

    fs::write(h.dir("save"), "").unwrap();
    open(second).await;
    let next = &given()[1]["lease"];
    assert_eq!(
        (&next["run"], &next["profile_generation"]),
        (&json!(waits.0), &json!(2))
    );
    let ended = fs::read_to_string(h.dir("closing")).unwrap();
    assert!(ended.starts_with("asked\nsaved\n"), "{ended}");
    fs::write(work(second).join("done"), "").unwrap();
}
