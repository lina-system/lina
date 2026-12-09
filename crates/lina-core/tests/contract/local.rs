//! The app's reads of what lives outside the work view (lina#1102): the status checks, the devices, an agent's picture
//! and the push key. The core runs with a `LINA_HOME` of its own, a folder of the test.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use lina_core::store::AgentId;
use lina_core::work::{self, NewRun, StartedBy};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::server::{Core, TOKEN};
use super::{
    Magpie, WAIT, agents, client, get, goal as open_goal, plan, send, store, support, task, url,
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n and the rest of a picture";

/// A new folder for one test's `LINA_HOME`.
fn home(name: &str) -> PathBuf {
    let home =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("local-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    home
}

fn core(database: &support::Database, home: &Path, vars: &[(&str, &str)]) -> Core {
    let magpie = Magpie::start(Vec::new());
    let home = home.to_str().unwrap();
    let vars: Vec<(&str, &str)> = [("LINA_HOME", home)]
        .into_iter()
        .chain(vars.iter().copied())
        .collect();
    Core::start_with(database, &magpie, &vars)
}

fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// The read again with its ETag answers 304 and no body.
async fn again_is_304(core: &Core, file: &str, operation: &str, path: &str, etag: &str) {
    let again = send(
        client()
            .get(url(core, path))
            .header("x-hermes-session-token", TOKEN)
            .header("if-none-match", etag),
    )
    .await;
    again.conforms(file, operation);
    assert_eq!(again.status, 304, "{operation}");
    assert_eq!(again.body, "");
}

#[tokio::test]
async fn a_status_folder_reads_one_row_for_each_entry_with_its_reason_and_never_hangs() {
    let database = support::database("contract_status");
    let home = home("status");
    let folder = home.join("status");
    fs::create_dir_all(folder.join("x.json")).unwrap();
    let now = epoch();
    let check = |at: f64, stale_after: u32| {
        json!({"name": "backup", "ok": false, "line": "last run failed", "at": at, "stale_after": stale_after})
            .to_string()
    };
    fs::write(folder.join("good.json"), check(now - 10.0, 3600)).unwrap();
    fs::write(folder.join("stale.json"), check(now - 7200.0, 60)).unwrap();
    fs::write(folder.join("malformed.json"), "{not json").unwrap();
    let large = format!("{{\"pad\": \"{}\"}}", "x".repeat(70 * 1024));
    fs::write(folder.join("large.json"), large).unwrap();
    // A FIFO that opens only when a writer comes: the read must not open it.
    let made = Command::new("mkfifo")
        .arg(folder.join("fifo.json"))
        .status()
        .unwrap();
    assert!(made.success());
    fs::write(folder.join("note.txt"), "not a status file").unwrap();
    let core = core(&database, &home, &[]);

    let read = timeout(
        WAIT,
        get(&core, "board", "GET /status/checks", "/status/checks"),
    )
    .await
    .expect("the read hung");

    assert_eq!(read.status, 200);
    let rows = read.json()["checks"].as_array().unwrap().clone();
    let by_file = |file: &str| -> &Value {
        rows.iter()
            .find(|row| row["file"] == file)
            .unwrap_or_else(|| panic!("no row for {file}: {rows:?}"))
    };
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert_eq!(by_file("good.json")["state"], "failing");
    assert_eq!(by_file("good.json")["name"], "backup");
    assert_eq!(by_file("stale.json")["state"], "stale");
    for (file, reason) in [
        ("malformed.json", "not JSON"),
        ("large.json", "too large"),
        ("fifo.json", "not a regular file"),
        ("x.json", "not a regular file"),
    ] {
        let row = by_file(file);
        assert_eq!(row["state"], "error", "{file}");
        assert_eq!(row["line"], format!("{file}: {reason}"));
        assert_eq!(row["staleAfter"], Value::Null);
    }
    let times: Vec<f64> = rows.iter().map(|row| row["at"].as_f64().unwrap()).collect();
    assert!(times.windows(2).all(|pair| pair[0] >= pair[1]), "{times:?}");

    let etag = read.headers["etag"].to_str().unwrap();
    again_is_304(&core, "board", "GET /status/checks", "/status/checks", etag).await;
}

#[tokio::test]
async fn a_home_without_a_status_folder_has_no_checks() {
    let database = support::database("contract_status_none");
    let core = core(&database, &home("status_none"), &[]);

    let read = get(&core, "board", "GET /status/checks", "/status/checks").await;

    assert_eq!(read.status, 200);
    assert_eq!(read.json()["checks"], json!([]));
}

#[tokio::test]
async fn the_status_read_and_version_flag_report_one_version() {
    let database = support::database("contract_status_version");
    let core = core(&database, &home("status_version"), &[]);

    let read = get(&core, "board", "GET /status/checks", "/status/checks").await;
    let flag = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .arg("--version")
        .output()
        .unwrap();

    assert!(flag.status.success());
    let printed = String::from_utf8(flag.stdout).unwrap();
    let version = printed.trim().strip_prefix("lina-core ").unwrap();
    assert!(version.starts_with(env!("CARGO_PKG_VERSION").split('-').next().unwrap()), "{printed}");
    assert_eq!(read.json()["core_version"], version);
}

#[tokio::test]
async fn the_devices_are_the_machines_of_the_record_not_removed_with_their_cap_and_runners() {
    let database = support::database("contract_devices");
    agents(&database);
    let store = store(&database).await;
    let alpha = AgentId::new("alpha");
    let lease = Duration::from_secs(60);
    let (box_machine, gone) = store
        .shared(async |transaction| {
            let kept = work::machine_invite(transaction, "box", &alpha, "code-1", lease).await?;
            let gone = work::machine_invite(transaction, "gone", &alpha, "code-2", lease).await?;
            work::machine_invite(transaction, "quiet", &alpha, "code-3", lease).await?;
            work::machine_join(transaction, "code-1", "token-1").await?;
            Ok((kept, gone))
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            work::machine_remove(transaction, gone).await?;
            work::machine_seen(
                transaction,
                box_machine,
                &["codex".to_owned(), "claude".to_owned()],
                &work::Facts {
                    os: work::Os::Linux,
                    arch: "x86_64".to_owned(),
                    cpus: 32,
                    memory: 128_000,
                    gpus: Vec::new(),
                    permissions: work::Permissions::default(),
                    unconfined: Vec::new(),
                    user_setup: Vec::new(),
                    slots: 2,
                    gpu_slots: 1,
                    steady: false,
                    fast_link: false,
                },
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let (goal, _) = open_goal(&store, "alpha", "Ship it").await;
    let [first] = plan(&store, goal, &[task("Write it", None)])
        .await
        .try_into()
        .unwrap();
    store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool: None,
            };
            work::run_queue(transaction, first, new).await?;
            work::run_claim(transaction, box_machine, &["codex".to_owned()], &[], lease).await
        })
        .await
        .unwrap()
        .expect("the machine takes the run");
    let core = core(&database, &home("devices"), &[]);

    let read = get(&core, "board", "GET /devices", "/devices").await;

    assert_eq!(read.status, 200);
    let machines = read.json()["machines"].clone();
    let listed = machines.as_array().unwrap();
    assert_eq!(listed.len(), 2, "{machines}");
    let machine = listed.iter().find(|row| row["name"] == "box").unwrap();
    let quiet = listed.iter().find(|row| row["name"] == "quiet").unwrap();
    assert_eq!(machine["keeper"], "alpha");
    assert_eq!(machine["joined"], true);
    assert_eq!(machine["cap"], 2);
    assert_eq!(machine["running"], 1);
    assert_eq!(machine["os"], "linux");
    assert_eq!(machine["arch"], "x86_64");
    assert_eq!(machine["cpus"], 32);
    assert_eq!(machine["memory"], 128_000);
    assert_eq!(machine["steady"], false);
    assert_eq!(machine["fastLink"], false);
    assert_eq!(quiet["joined"], false);
    assert_eq!(quiet["cap"], 0);
    for field in ["os", "arch", "cpus", "memory", "steady", "fastLink"] {
        assert_eq!(quiet[field], Value::Null, "{field}");
    }
    assert_eq!(
        machine["runners"],
        json!([
            {"name": "claude", "state": "passing", "failure": null, "signIn": null, "signingIn": false},
            {"name": "codex", "state": "passing", "failure": null, "signIn": null, "signingIn": false},
        ])
    );
    assert!(machine["seenAt"].is_u64());

    let etag = read.headers["etag"].to_str().unwrap();
    again_is_304(&core, "board", "GET /devices", "/devices", etag).await;
}

#[tokio::test]
async fn an_agent_s_stored_picture_is_served_as_stored_and_anything_else_is_unknown_avatar() {
    let database = support::database("contract_avatar");
    agents(&database);
    let home = home("avatar");
    let assets = |agent: &str| home.join("profiles").join(agent).join("assets");
    fs::create_dir_all(assets("alpha")).unwrap();
    fs::write(assets("alpha").join("avatar.png"), PNG).unwrap();
    // A link out of the assets folder is no picture.
    fs::create_dir_all(assets("beta")).unwrap();
    fs::write(home.join("elsewhere.png"), PNG).unwrap();
    symlink(
        home.join("elsewhere.png"),
        assets("beta").join("avatar.png"),
    )
    .unwrap();
    // The default profile keeps its picture in the home's own assets folder.
    database.lina_core(&["agent", "set", "default", "--model", "test-model"]);
    fs::create_dir_all(home.join("assets")).unwrap();
    fs::write(home.join("assets").join("avatar.png"), PNG).unwrap();
    let core = core(&database, &home, &[]);

    // The picture is bytes, which the tests' text answer would not hold.
    let read = client()
        .get(url(&core, "/agents/alpha/avatar"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();

    assert_eq!(read.status(), 200);
    assert_eq!(read.headers()["content-type"], "image/png");
    assert_eq!(read.headers()["cache-control"], "private, max-age=3600");
    let etag = read.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(read.bytes().await.unwrap(), PNG);
    let etag = etag.as_str();
    again_is_304(
        &core,
        "board",
        "GET /agents/{agent}/avatar",
        "/agents/alpha/avatar",
        etag,
    )
    .await;
    let default = client()
        .get(url(&core, "/agents/default/avatar"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(default.status(), 200);
    assert_eq!(default.bytes().await.unwrap(), PNG);
    for agent in ["beta", "nobody", "..%2fbeta", "alpha%2f..%2fbeta"] {
        let missing = get(
            &core,
            "board",
            "GET /agents/{agent}/avatar",
            &format!("/agents/{agent}/avatar"),
        )
        .await;
        assert_eq!(missing.status, 404, "{agent}");
        assert_eq!(missing.json()["error"]["code"], "unknown_avatar", "{agent}");
    }
}

#[tokio::test]
async fn the_push_key_view_holds_the_public_key_of_the_key_in_the_environment_and_is_off_without_one()
 {
    let database = support::database("contract_push");
    // The private key 1 has the curve's generator as its public key, whose coordinates are in the standard.
    let mut private = [0u8; 32];
    private[31] = 1;
    let private = URL_SAFE_NO_PAD.encode(private);
    let generator = [
        "04",
        "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
        "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
    ]
    .concat();
    let point: Vec<u8> = (0..generator.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&generator[at..at + 2], 16).unwrap())
        .collect();
    let public = URL_SAFE_NO_PAD.encode(point);
    assert_eq!(public.len(), 87);

    let on = core(
        &database,
        &home("push"),
        &[("LINA_PUSH_VAPID_PRIVATE_KEY", &private)],
    );
    let read = get(&on, "push", "GET /push/key", "/push/key").await;
    assert_eq!(
        read.json(),
        json!({"version": 1, "enabled": true, "publicKey": public})
    );
    assert!(!read.text().contains(&private));
    let etag = read.headers["etag"].to_str().unwrap();
    again_is_304(&on, "push", "GET /push/key", "/push/key", etag).await;

    // One core holds a store at a time, so each key has a store of its own.
    for (n, key) in ["", "not a key", "AQ"].into_iter().enumerate() {
        let database = support::database(&format!("contract_push_off_{n}"));
        let off = core(
            &database,
            &home("push"),
            &[("LINA_PUSH_VAPID_PRIVATE_KEY", key)],
        );
        let read = get(&off, "push", "GET /push/key", "/push/key").await;
        assert_eq!(
            read.json(),
            json!({"version": 1, "enabled": false, "publicKey": null}),
            "{key:?}"
        );
    }
}

#[tokio::test]
async fn the_devices_read_shows_each_gpu_busy_while_a_batch_run_holds_it() {
    let database = support::database("contract_devices_gpus");
    agents(&database);
    let store = store(&database).await;
    let lease = Duration::from_secs(60);
    let machine = store
        .shared(async |transaction| {
            let alpha = AgentId::new("alpha");
            let machine = work::machine_invite(transaction, "box", &alpha, "code-1", lease).await?;
            work::machine_join(transaction, "code-1", "token-1").await?;
            let facts = work::Facts {
                os: work::Os::Linux,
                arch: "x86_64".to_owned(),
                cpus: 32,
                memory: 128_000,
                gpus: [(0, 24_000), (1, 8_000)]
                    .map(|(index, memory)| work::Gpu { index, memory })
                    .to_vec(),
                permissions: work::Permissions::default(),
                unconfined: Vec::new(),
                user_setup: Vec::new(),
                slots: 2,
                gpu_slots: 1,
                steady: true,
                fast_link: true,
            };
            work::machine_seen(transaction, machine, &["codex".to_owned()], &facts).await?;
            Ok(machine)
        })
        .await
        .unwrap();
    let (goal, _) = open_goal(&store, "alpha", "Transcribe it").await;
    let batch = work::NewTask {
        needs: work::TaskNeeds::own(work::Needs {
            gpu_memory: Some(16_000),
            ..Default::default()
        }),
        ..task("Transcribe", None)
    };
    let [first] = plan(&store, goal, &[batch]).await.try_into().unwrap();
    let claimed = store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool: None,
            };
            work::run_queue(transaction, first, new).await?;
            work::run_claim(transaction, machine, &["codex".to_owned()], &[0, 1], lease).await
        })
        .await
        .unwrap()
        .expect("the machine takes the batch run");
    assert_eq!(claimed.gpu, Some(0));
    let core = core(&database, &home("devices-gpus"), &[]);

    let read = get(&core, "board", "GET /devices", "/devices").await;

    assert_eq!(read.status, 200);
    assert_eq!(
        read.json()["machines"][0]["gpus"],
        json!([
            {"index": 0, "memory": 24_000, "busy": true},
            {"index": 1, "memory": 8_000, "busy": false},
        ])
    );
}
