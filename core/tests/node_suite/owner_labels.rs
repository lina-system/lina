//! Owner labels and write-ahead local ledger tests (docs/core/machines.md, lina#1035).

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use lina_core::goals::TaskKind;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::lina_node::{self, Runner, Scratch};
use super::owner::{
    ContainerOp, EXPIRES_LABEL, GOAL_LABEL, Ledger, ObjectKind, ObjectSpec, Owner, OwnerError,
    RUN_LABEL, RunTemp, Runtime,
};
use super::{Harness, JoinedChild, LEASE, TaskOpts, eventually, write_executable};

/// Stand-in container runtime that supports `--label` and records every create invocation.
fn fake_runtime(dir: &Path, log_file: &Path, created_dir: &Path) -> Runtime {
    fs::create_dir_all(created_dir).unwrap();
    let bin = dir.join("fake-runtime");
    let script = format!(
        r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: fake-runtime [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  if [ "${{3:-}}" = "--format" ]; then
    case "${{4:-}}" in
      *.Config.Labels*) exit 1 ;;
    esac
  fi
  printf 'sha256:test-image\n'
  exit 0
fi
if [ "${{1:-}}" = "ps" ] || ([ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "network" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "ls" ]); then
  exit 0
fi
printf '%s\n' "$*" >> "{log}"
count=$(wc -l < "{log}" | tr -d ' ')
touch "{created}/obj-$count"
"#,
        log = log_file.display(),
        created = created_dir.display(),
    );
    write_executable(&bin, &script);
    Runtime::new(bin)
}

/// Stand-in container runtime that does not support `--label`.
fn unlabellable_runtime(dir: &Path, log_file: &Path) -> Runtime {
    let bin = dir.join("no-label-runtime");
    let script = format!(
        r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: no-label-runtime [OPTIONS]"
    echo "  --name string   Assign a name"
    exit 0
  fi
done
printf '%s\n' "$*" >> "{log}"
"#,
        log = log_file.display(),
    );
    write_executable(&bin, &script);
    Runtime::new(bin)
}

#[test]
fn every_oci_object_carries_owner_labels_and_ledger_entry() {
    let scratch = Scratch::new("owner_oci_labels");
    let node_folder = scratch.0.join("node");
    let log_file = scratch.0.join("runtime.log");
    let created_dir = scratch.0.join("created");
    let context_dir = scratch.0.join("ctx");
    fs::create_dir_all(&context_dir).unwrap();

    let runtime = fake_runtime(&scratch.0, &log_file, &created_dir);
    let ledger = Ledger::in_folder(&node_folder);
    let run = Uuid::new_v4();
    let goal = Uuid::new_v4();
    let owner = Owner::for_run(run, Some(goal), Duration::from_secs(3600)).unwrap();

    let specs = [
        ObjectSpec::Container {
            name: format!("lina-c-{run}"),
            op: ContainerOp::Create,
            args: vec!["alpine:3.20".to_owned(), "true".to_owned()],
        },
        ObjectSpec::Container {
            name: format!("lina-r-{run}"),
            op: ContainerOp::Run,
            args: vec!["--rm".to_owned(), "alpine:3.20".to_owned()],
        },
        ObjectSpec::Volume {
            name: format!("lina-v-{run}"),
            args: Vec::new(),
        },
        ObjectSpec::Network {
            name: format!("lina-n-{run}"),
            args: Vec::new(),
        },
        ObjectSpec::Image {
            tag: format!("lina-img-{run}:latest"),
            context: context_dir,
            args: Vec::new(),
        },
    ];

    for spec in &specs {
        runtime.create_object(&ledger, &owner, spec).unwrap();
    }

    let entries = ledger.read_all().unwrap();
    assert_eq!(entries.len(), 5);
    assert_eq!(
        entries.iter().map(|e| e.kind).collect::<Vec<_>>(),
        vec![
            ObjectKind::Container,
            ObjectKind::Container,
            ObjectKind::Volume,
            ObjectKind::Network,
            ObjectKind::Image,
        ]
    );
    for entry in &entries {
        assert_eq!(entry.owner, owner);
        assert!(entry.recorded_at > 0);
    }

    let log = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 5);
    let expected_run = format!("--label {RUN_LABEL}={run}");
    let expected_goal = format!("--label {GOAL_LABEL}={goal}");
    let expected_expires = format!("--label {EXPIRES_LABEL}={}", owner.expires);
    for line in lines {
        assert!(line.contains(&expected_run), "missing run label in: {line}");
        assert!(
            line.contains(&expected_goal),
            "missing goal label in: {line}"
        );
        assert!(
            line.contains(&expected_expires),
            "missing expires label in: {line}"
        );
    }
}

/// lina#2085: the run's TMPDIR is private to the node user, whatever the umask that made it. omo refuses a
/// group-writable one.
#[test]
fn a_runs_temporary_folder_is_private_even_when_it_was_left_group_writable() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("owner_private_tmp");
    let node = scratch.0.join("node");
    let owner = Owner::for_run(
        Uuid::new_v4(),
        Some(Uuid::new_v4()),
        Duration::from_secs(600),
    )
    .unwrap();
    let left = node
        .join(super::owner::RUNS_DIR)
        .join(owner.run.to_string())
        .join(super::owner::TEMP_SUBDIR);
    fs::create_dir_all(&left).unwrap();
    fs::set_permissions(&left, fs::Permissions::from_mode(0o775)).unwrap();

    let temp = super::owner::prepare_run_temp(&node, &owner).unwrap();

    let mode = fs::metadata(&temp.tmp).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "run temp folder mode {mode:o}");
}

#[tokio::test]
async fn live_node_run_creates_per_run_temp_dir_with_owner_file_and_ledger() {
    let h = Harness::with_args("owner_temp_dir", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let scratch = Scratch::new("owner_temp_dir");
    let bin = lina_node::stand_in(&scratch.0);
    let node_folder = scratch.0.join("node");
    let seen_tmp = scratch.0.join("seen-tmp.txt");
    let _runner = Runner::start(&node_folder, &h.core, &token, 1, &bin, &[]);

    let brief = format!(
        r#"printf '%s\n' "$TMPDIR" > "{seen}"
test -f "$TMPDIR/../owner.json"
printf 'ok\n' > "$TMPDIR/scratch.txt"
until [ -e "{release}" ]; do sleep 0.05; done
printf 'checked\n' > notes.md
printf 'result: done\nstands: checked temp folder.\nnext: none.\nartifacts: notes.md\n\nChecked.\n' > RESULT.md
"#,
        seen = seen_tmp.display(),
        release = scratch.0.join("release-temp-dir").display(),
    );
    let (goal, _, run) = h
        .queue_one(
            "Check per-run temp dir",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: &brief,
                ..Default::default()
            },
        )
        .await;

    eventually("per-run temp dir created while running", async || {
        seen_tmp.is_file().then_some(())
    })
    .await;

    let run_root = fs::canonicalize(&node_folder)
        .unwrap()
        .join("runs")
        .join(run.0.to_string());
    let expected_tmp = run_root.join("tmp");
    assert_eq!(
        PathBuf::from(fs::read_to_string(&seen_tmp).unwrap().trim()),
        expected_tmp
    );
    assert!(expected_tmp.join("scratch.txt").is_file());

    let recorded_owner = RunTemp::read_owner(&run_root).unwrap();
    assert_eq!(recorded_owner.run, run.0);
    assert_eq!(recorded_owner.goal, goal.0);
    assert!(recorded_owner.expires > 0);

    let entries = Ledger::in_folder(&node_folder).read_all().unwrap();
    let entry = entries
        .iter()
        .find(|e| e.kind == ObjectKind::TempDir && e.owner.run == run.0)
        .expect("temp dir ledger entry missing");
    assert_eq!(entry.owner, recorded_owner);
    assert_eq!(PathBuf::from(&entry.id), run_root);

    fs::write(scratch.0.join("release-temp-dir"), "").unwrap();
    let (cause, exit_code, _, _) = h.reaches(run, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    eventually("per-run temp dir reclaimed after run ends", async || {
        (!run_root.exists()).then_some(())
    })
    .await;
}

#[tokio::test]
async fn kill_between_ledger_sync_and_object_creation_leaves_ledger_and_no_orphan() {
    // Part 1: real SIGKILL of lina-node right after ledger sync and before per-run folder creation.
    let h = Harness::with_args("owner_kill_ledger", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let scratch = Scratch::new("owner_kill_ledger");
    let bin = lina_node::stand_in(&scratch.0);
    let node_folder = scratch.0.join("node");
    let mut runner = Runner::start_with_env(
        &node_folder,
        lina_node::base(&h.core),
        &token,
        1,
        &bin,
        &[],
        &[("LINA_NODE_KILL_AFTER", "ledger_temp_dir")],
    );

    let (goal, _, run) = h
        .queue_one(
            "Kill before temp dir",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "echo should-not-run",
                ..Default::default()
            },
        )
        .await;

    let status = tokio::task::spawn_blocking(move || runner.wait())
        .await
        .unwrap();
    assert_eq!(
        status.signal(),
        Some(libc::SIGKILL),
        "expected SIGKILL at ledger seam, got {status:?}"
    );

    let run_root = fs::canonicalize(&node_folder)
        .unwrap()
        .join("runs")
        .join(run.0.to_string());
    assert!(
        !run_root.exists(),
        "per-run temp folder must not exist when killed before creation"
    );
    let entries = Ledger::in_folder(&node_folder).read_all().unwrap();
    let entry = entries
        .iter()
        .find(|e| e.kind == ObjectKind::TempDir && e.owner.run == run.0)
        .expect("ledger entry must survive SIGKILL");
    assert_eq!(entry.owner.goal, goal.0);
    assert!(entry.owner.expires > 0);
    assert_eq!(PathBuf::from(&entry.id), run_root);

    // Part 2: real SIGKILL right after owner.json is synced and before tmp/ exists.
    let node_folder_2 = scratch.0.join("node2");
    let (_, token2) = h.join("box2").await;
    let mut runner2 = Runner::start_with_env(
        &node_folder_2,
        lina_node::base(&h.core),
        &token2,
        1,
        &bin,
        &[],
        &[("LINA_NODE_KILL_AFTER", "owner_file")],
    );
    let (goal2, _, run2) = h
        .queue_one(
            "Kill after owner file",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "echo should-not-run",
                ..Default::default()
            },
        )
        .await;
    let status2 = tokio::task::spawn_blocking(move || runner2.wait())
        .await
        .unwrap();
    assert_eq!(status2.signal(), Some(libc::SIGKILL));

    let run_root_2 = node_folder_2.join("runs").join(run2.0.to_string());
    let owner2 = RunTemp::read_owner(&run_root_2).expect("owner.json must exist before tmp/");
    assert_eq!((owner2.run, owner2.goal), (run2.0, goal2.0));
    assert!(
        !run_root_2.join("tmp").exists(),
        "tmp/ must not exist when killed before creating it"
    );

    // Part 3: between-step kill hook for every OCI object kind leaves durable ledger + zero objects.
    let oci_folder = scratch.0.join("oci-node");
    let log_file = scratch.0.join("oci-killed.log");
    let created_dir = scratch.0.join("oci-killed-created");
    let context_dir = scratch.0.join("oci-ctx");
    fs::create_dir_all(&context_dir).unwrap();
    let runtime = fake_runtime(&scratch.0, &log_file, &created_dir);
    let ledger = Ledger::in_folder(&oci_folder);
    let owner = Owner::for_run(
        Uuid::new_v4(),
        Some(Uuid::new_v4()),
        Duration::from_secs(600),
    )
    .unwrap();

    let specs = [
        ObjectSpec::Container {
            name: "killed-c".to_owned(),
            op: ContainerOp::Create,
            args: vec!["alpine:3.20".to_owned()],
        },
        ObjectSpec::Volume {
            name: "killed-v".to_owned(),
            args: Vec::new(),
        },
        ObjectSpec::Network {
            name: "killed-n".to_owned(),
            args: Vec::new(),
        },
        ObjectSpec::Image {
            tag: "killed-i:latest".to_owned(),
            context: context_dir,
            args: Vec::new(),
        },
    ];
    for spec in &specs {
        let ledger_check = ledger.clone();
        let err = runtime
            .create_object_with_hook(&ledger, &owner, spec, |entry| {
                let on_disk = ledger_check.read_all().unwrap();
                assert!(
                    on_disk.contains(entry),
                    "ledger entry must already be on disk before creation"
                );
                Err(OwnerError::Unlabelled {
                    reason: "simulated kill between ledger sync and create".to_owned(),
                })
            })
            .unwrap_err();
        assert!(err.to_string().contains("simulated kill"));
    }

    assert_eq!(ledger.read_all().unwrap().len(), 4);
    assert!(
        !log_file.exists(),
        "runtime must not be invoked when killed before object creation"
    );
    assert_eq!(fs::read_dir(&created_dir).unwrap().count(), 0);
}

#[tokio::test]
async fn unlabellable_object_is_not_created_and_run_fails_with_reason() {
    let scratch = Scratch::new("owner_unlabellable");
    let node_folder = scratch.0.join("node");
    let log_file = scratch.0.join("no-label.log");
    let context_dir = scratch.0.join("ctx");
    fs::create_dir_all(&context_dir).unwrap();

    let ledger = Ledger::in_folder(&node_folder);
    let owner = Owner::for_run(
        Uuid::new_v4(),
        Some(Uuid::new_v4()),
        Duration::from_secs(600),
    )
    .unwrap();
    let bad_runtime = unlabellable_runtime(&scratch.0, &log_file);

    // 1. Runtime that cannot attach --label refuses creation for all 4 OCI kinds.
    let oci_specs = [
        ObjectSpec::Container {
            name: "refused-c".to_owned(),
            op: ContainerOp::Create,
            args: vec!["alpine:3.20".to_owned()],
        },
        ObjectSpec::Volume {
            name: "refused-v".to_owned(),
            args: Vec::new(),
        },
        ObjectSpec::Network {
            name: "refused-n".to_owned(),
            args: Vec::new(),
        },
        ObjectSpec::Image {
            tag: "refused-i:latest".to_owned(),
            context: context_dir,
            args: Vec::new(),
        },
    ];
    for spec in &oci_specs {
        let err = bad_runtime
            .create_object(&ledger, &owner, spec)
            .unwrap_err();
        assert!(
            matches!(err, OwnerError::Unlabelled { .. }),
            "expected Unlabelled error, got {err:?}"
        );
        assert!(err.to_string().contains("--label"), "{err}");
    }

    // 2. Explicit unlabellable object spec and reserved label overrides are refused before ledger/create.
    let unlabellable_err = bad_runtime
        .create_object(
            &ledger,
            &owner,
            &ObjectSpec::Unlabellable {
                kind: "anonymous_volume".to_owned(),
                reason: "runtime cannot attach owner labels".to_owned(),
            },
        )
        .unwrap_err();
    assert!(matches!(unlabellable_err, OwnerError::Unlabelled { .. }));
    assert!(unlabellable_err.to_string().contains("anonymous_volume"));

    let override_err = bad_runtime
        .create_object(
            &ledger,
            &owner,
            &ObjectSpec::Container {
                name: "override-c".to_owned(),
                op: ContainerOp::Create,
                args: vec!["--label".to_owned(), format!("{RUN_LABEL}=fake")],
            },
        )
        .unwrap_err();
    assert!(matches!(override_err, OwnerError::Unlabelled { .. }));
    assert!(override_err.to_string().contains(RUN_LABEL));

    assert!(ledger.read_all().unwrap().is_empty());
    assert!(
        !log_file.exists(),
        "refused objects must never invoke runtime"
    );

    // 3. Real lina-node run without a goal id cannot attach lina.goal: no per-run folder is created,
    // and the node reports failure with the reason.
    struct MockCore {
        handed: Mutex<bool>,
        run: Uuid,
        claim: Uuid,
        task: Uuid,
        ended: Mutex<Option<oneshot::Sender<Value>>>,
    }
    let run_id = Uuid::new_v4();
    let (end_tx, end_rx) = oneshot::channel();
    let state = Arc::new(MockCore {
        handed: Mutex::new(false),
        run: run_id,
        claim: Uuid::new_v4(),
        task: Uuid::new_v4(),
        ended: Mutex::new(Some(end_tx)),
    });
    let router = Router::new()
        .route(
            "/api/lina/node/poll",
            post(|State(s): State<Arc<MockCore>>| async move {
                let mut handed = s.handed.lock().unwrap();
                let run = if !*handed {
                    *handed = true;
                    json!({
                        "run": s.run,
                        "claim": s.claim,
                        "task": s.task,
                        "tool": "claude",
                        "brief": "echo must-not-run",
                        "repo": null,
                        "base": null,
                        "skills": null,
                        "secrets": [],
                        "after": [],
                        "gpu": null,
                        "branch": null,
                        "branch_pushed": false,
                        "branch_at": null,
                    })
                } else {
                    Value::Null
                };
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "run": run,
                        "stop": [],
                        "notes": [],
                        "lease": 2.0,
                    })),
                )
            }),
        )
        .route(
            "/api/lina/node/runs/{run}/end",
            post(
                |State(s): State<Arc<MockCore>>, axum::Json(body): axum::Json<Value>| async move {
                    if let Some(tx) = s.ended.lock().unwrap().take() {
                        let _ = tx.send(body);
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let bin = lina_node::stand_in(&scratch.0);
    let live_folder = scratch.0.join("live-node");
    let _runner = Runner::start_at(&live_folder, &mock_base, "tok", 1, &bin, &[]);

    let report = tokio::time::timeout(Duration::from_secs(30), end_rx)
        .await
        .expect("timed out waiting for lina-node failure report")
        .unwrap();
    assert_eq!(report["cause"], json!("exit"));
    let line = report["line"].as_str().unwrap_or_default();
    assert!(
        line.contains("goal id"),
        "expected failure reason to name missing goal id, got: {report}"
    );
    assert!(
        !live_folder.join("runs").join(run_id.to_string()).exists(),
        "unlabellable run must not create a per-run temp folder"
    );
    assert!(
        Ledger::in_folder(&live_folder)
            .read_all()
            .unwrap()
            .is_empty(),
        "unlabellable run must not write a ledger entry"
    );
}

#[tokio::test]
async fn live_node_run_enforces_oci_owner_labels_and_ledger_via_shims() {
    let h = Harness::with_args("owner_live_oci", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let scratch = Scratch::new("owner_live_oci");
    let bin = lina_node::stand_in(&scratch.0);
    let node_folder = scratch.0.join("node");
    let log_file = scratch.0.join("live-docker.log");
    let created_dir = scratch.0.join("live-docker-created");
    fs::create_dir_all(&created_dir).unwrap();
    let docker_script = format!(
        r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: docker [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  if [ "${{3:-}}" = "--format" ]; then
    case "${{4:-}}" in
      *.Config.Labels*) exit 1 ;;
    esac
  fi
  printf 'sha256:test-image\n'
  exit 0
fi
if [ "${{1:-}}" = "ps" ] || ([ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "network" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "ls" ]); then
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "inspect" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  if [ -f "$TMPDIR/fake-vol-labels/$last" ]; then
    cat "$TMPDIR/fake-vol-labels/$last"
  fi
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "create" ]; then
  run_label=""
  prev=""
  last=""
  for a in "$@"; do
    if [ "$prev" = "--label" ]; then
      case "$a" in
        lina.run=*) run_label="${{a#lina.run=}}" ;;
      esac
    fi
    prev="$a"
    last="$a"
  done
  mkdir -p "$TMPDIR/fake-vol-labels"
  printf '%s\n' "$run_label" > "$TMPDIR/fake-vol-labels/$last"
fi
if [ "${{1:-}}" = "rm" ] || ([ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "rm" ]) || ([ "${{1:-}}" = "network" ] && [ "${{2:-}}" = "rm" ]) || ([ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "rm" ]); then
  exit 0
fi
printf '%s\n' "$*" >> "{log}"
count=$(wc -l < "{log}" | tr -d ' ')
touch "{created}/obj-$count"
"#,
        log = log_file.display(),
        created = created_dir.display(),
    );
    write_executable(&bin.join("docker"), &docker_script);

    let _runner = Runner::start(&node_folder, &h.core, &token, 1, &bin, &[]);
    let release_oci = scratch.0.join("release-live-oci");
    let ready_oci = scratch.0.join("ready-live-oci");
    let brief = format!(
        r#"docker create --name live-c alpine:3.20 true
docker volume create live-v
docker network create live-n
docker build -t live-img:1 .
touch "{ready}"
until [ -e "{release}" ]; do sleep 0.05; done
printf 'checked\n' > notes.md
printf 'result: done\nstands: created labelled OCI objects.\nnext: none.\nartifacts: notes.md\n\nDone.\n' > RESULT.md
"#,
        ready = ready_oci.display(),
        release = release_oci.display(),
    );
    let (goal, _, run) = h
        .queue_one(
            "Live OCI owner labels",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: &brief,
                ..Default::default()
            },
        )
        .await;

    eventually("OCI commands finished while run is active", async || {
        ready_oci.is_file().then_some(())
    })
    .await;

    let run_root = node_folder.join("runs").join(run.0.to_string());
    let owner = RunTemp::read_owner(&run_root).unwrap();
    assert_eq!((owner.run, owner.goal), (run.0, goal.0));

    let log = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 4, "expected 4 docker invocations, got:\n{log}");
    let expected_run = format!("--label {RUN_LABEL}={}", run.0);
    let expected_goal = format!("--label {GOAL_LABEL}={}", goal.0);
    let expected_expires = format!("--label {EXPIRES_LABEL}={}", owner.expires);
    for line in lines {
        assert!(line.contains(&expected_run), "missing run label in: {line}");
        assert!(
            line.contains(&expected_goal),
            "missing goal label in: {line}"
        );
        assert!(
            line.contains(&expected_expires),
            "missing expires label in: {line}"
        );
    }

    let entries = Ledger::in_folder(&node_folder).read_all().unwrap();
    for (kind, id) in [
        (ObjectKind::Container, "live-c"),
        (ObjectKind::Volume, "live-v"),
        (ObjectKind::Network, "live-n"),
        (ObjectKind::Image, "live-img:1"),
    ] {
        let found = entries
            .iter()
            .find(|e| e.kind == kind && e.id == id && e.owner == owner);
        assert!(
            found.is_some(),
            "missing ledger entry for {kind} {id} in {entries:?}"
        );
    }
    fs::write(&release_oci, "").unwrap();
    let (cause, exit_code, _, _) = h.reaches(run, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
}

#[tokio::test]
async fn live_node_run_rejects_unlabellable_oci_runtime_without_creating_object() {
    let h = Harness::with_args("owner_live_bad_oci", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let scratch = Scratch::new("owner_live_bad_oci");
    let bin = lina_node::stand_in(&scratch.0);
    let node_folder = scratch.0.join("node");
    let log_file = scratch.0.join("bad-docker.log");
    let docker_script = format!(
        r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: docker [OPTIONS]"
    echo "  --name string   Assign a name"
    exit 0
  fi
done
if [ "${{1:-}}" = "ps" ] || ([ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "network" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "ls" ]); then
  exit 0
fi
printf '%s\n' "$*" >> "{log}"
"#,
        log = log_file.display(),
    );
    write_executable(&bin.join("docker"), &docker_script);

    let _runner = Runner::start(&node_folder, &h.core, &token, 1, &bin, &[]);
    let (_, task, run) = h
        .queue_one(
            "Reject unlabellable OCI runtime",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "docker create --name refused-live alpine:3.20 true",
                ..Default::default()
            },
        )
        .await;

    let (_, exit_code, _, _) = h.reaches(run, "unverified").await;
    assert_eq!(exit_code, Some(1));
    assert!(
        !log_file.exists(),
        "unlabellable runtime must never be invoked to create an object"
    );

    let log_text = fs::read_to_string(
        node_folder
            .join("tasks")
            .join(task.0.to_string())
            .join("log.txt"),
    )
    .unwrap();
    assert!(
        log_text.contains("--label"),
        "expected refusal reason in task log, got:\n{log_text}"
    );
    let entries = Ledger::in_folder(&node_folder).read_all().unwrap();
    assert!(
        entries.iter().all(|e| e.kind == ObjectKind::TempDir),
        "refused OCI object must not write a container ledger entry: {entries:?}"
    );
}

#[tokio::test]
async fn relative_node_folder_resolves_absolute_temp_dir_for_child() {
    let h = Harness::with_args("owner_rel_folder", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let scratch = Scratch::new("owner_rel_folder");
    let bin = lina_node::stand_in(&scratch.0);
    let rel_dir = scratch.0.join("rel-node");
    let home_dir = scratch.0.join("rel-home");
    fs::create_dir_all(&rel_dir).unwrap();
    fs::create_dir_all(&home_dir).unwrap();
    fs::write(
        rel_dir.join("state.json"),
        json!({"core": lina_node::base(&h.core), "token": token, "room": 1}).to_string(),
    )
    .unwrap();
    let path_env =
        std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let _node = JoinedChild(
        std::process::Command::new(crate::support::sibling_bin("lina-node"))
            .current_dir(&scratch.0)
            .args(["run", "rel-node"])
            .env("PATH", path_env)
            .env("HOME", &home_dir)
            .spawn()
            .unwrap(),
    );

    let seen_tmp = scratch.0.join("rel-seen-tmp.txt");
    let release_rel = scratch.0.join("release-rel");
    let brief = format!(
        r#"case "$TMPDIR" in /*) ;; *) echo "relative TMPDIR: $TMPDIR" >&2; exit 1 ;; esac
test -f "$TMPDIR/../owner.json"
printf 'ok\n' > "$TMPDIR/rel-check.txt"
printf '%s\n' "$TMPDIR" > "{seen}.tmp"
mv "{seen}.tmp" "{seen}"
until [ -e "{release}" ]; do sleep 0.05; done
printf 'checked\n' > notes.md
printf 'result: done\nstands: relative node folder resolved.\nnext: none.\nartifacts: notes.md\n\nDone.\n' > RESULT.md
"#,
        seen = seen_tmp.display(),
        release = release_rel.display(),
    );
    let (goal, _, run) = h
        .queue_one(
            "Relative node folder temp dir",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: &brief,
                ..Default::default()
            },
        )
        .await;

    eventually("relative temp dir created while running", async || {
        seen_tmp.is_file().then_some(())
    })
    .await;

    let canonical_node = fs::canonicalize(&rel_dir).unwrap();
    let expected_root = canonical_node.join("runs").join(run.0.to_string());
    let expected_tmp = expected_root.join("tmp");
    let observed_tmp = PathBuf::from(fs::read_to_string(&seen_tmp).unwrap().trim());
    assert!(observed_tmp.is_absolute());
    assert_eq!(observed_tmp, expected_tmp);
    assert!(expected_tmp.join("rel-check.txt").is_file());

    let owner = RunTemp::read_owner(&expected_root).unwrap();
    assert_eq!((owner.run, owner.goal), (run.0, goal.0));
    let entries = Ledger::in_folder(&canonical_node).read_all().unwrap();
    let entry = entries
        .iter()
        .find(|e| e.kind == ObjectKind::TempDir && e.owner.run == run.0)
        .expect("missing temp dir ledger entry");
    assert_eq!(PathBuf::from(&entry.id), expected_root);

    fs::write(&release_rel, "").unwrap();
    let (cause, exit_code, _, _) = h.reaches(run, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    eventually("relative temp dir reclaimed after run ends", async || {
        (!expected_root.exists()).then_some(())
    })
    .await;
}

#[tokio::test]
async fn unconfined_run_records_oci_ledger_via_node_ipc_when_ledger_path_is_confined() {
    const NO_SANDBOX: &str = "#!/bin/sh
[ \"$1\" = --version ] && { echo 1; exit 0; }
echo \"args: $*\"
case \" $* \" in *' --sandbox enabled '*) echo 'Error: Sandbox mode is enabled but not available on this system.' >&2; exit 1;; esac
brief=$2
nl='
'
script=${brief#*\"$nl$nl\"}
exec /bin/sh -ec \"${script%%Rules of this run:*}\"
";

    let h = Harness::with_args("owner_unconfined_oci", &["--lease", LEASE]).await;
    let (_, token) = h.join("held-oci").await;
    let scratch = Scratch::new("owner_unconfined_oci");
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    write_executable(&bin.join("cursor-agent"), NO_SANDBOX);
    let docker_script = r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: docker [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${1:-}" = "image" ] && [ "${2:-}" = "inspect" ]; then
  if [ "${3:-}" = "--format" ]; then
    case "${4:-}" in
      *.Config.Labels*) exit 1 ;;
    esac
  fi
  printf 'sha256:test-image\n'
  exit 0
fi
if [ "${1:-}" = "ps" ] || ([ "${1:-}" = "volume" ] && [ "${2:-}" = "ls" ]) || ([ "${1:-}" = "network" ] && [ "${2:-}" = "ls" ]) || ([ "${1:-}" = "image" ] && [ "${2:-}" = "ls" ]); then
  exit 0
fi
if [ "${1:-}" = "volume" ] && [ "${2:-}" = "inspect" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  if [ -f "$TMPDIR/fake-vol-labels/$last" ]; then
    cat "$TMPDIR/fake-vol-labels/$last"
  fi
  exit 0
fi
if [ "${1:-}" = "volume" ] && [ "${2:-}" = "create" ]; then
  run_label=""
  prev=""
  last=""
  for a in "$@"; do
    if [ "$prev" = "--label" ]; then
      case "$a" in
        lina.run=*) run_label="${a#lina.run=}" ;;
      esac
    fi
    prev="$a"
    last="$a"
  done
  mkdir -p "$TMPDIR/fake-vol-labels"
  printf '%s\n' "$run_label" > "$TMPDIR/fake-vol-labels/$last"
fi
if [ "${1:-}" = "rm" ] || ([ "${1:-}" = "volume" ] && [ "${2:-}" = "rm" ]) || ([ "${1:-}" = "network" ] && [ "${2:-}" = "rm" ]) || ([ "${1:-}" = "image" ] && [ "${2:-}" = "rm" ]); then
  exit 0
fi
printf '%s\n' "$*" >> "$TMPDIR/held-docker.log"
"#;
    write_executable(&bin.join("docker"), docker_script);

    let node_folder = scratch.0.join("node");
    let _runner = Runner::start_unconfined(&node_folder, &h.core, &token, &bin);

    let ledger_path = node_folder.join("ledger.jsonl");
    let brief = format!(
        r#"if printf 'forged\n' >> "{ledger}" 2>/dev/null; then
  echo 'direct-ledger-write-allowed' >&2
  exit 1
fi
docker create --name held-c alpine:3.20 true
docker volume create --driver local
printf 'ready\n' > ready.flag
until [ -e release.flag ]; do sleep 0.05; done
printf 'checked\n' > notes.md
printf 'result: done\nstands: recorded OCI objects through node IPC.\nnext: none.\nartifacts: notes.md\n\nDone.\n' > RESULT.md
"#,
        ledger = ledger_path.display(),
    );
    let (goal, task, run) = h
        .queue_one(
            "Unconfined OCI ledger IPC",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: &brief,
                tool: Some("cursor"),
                ..Default::default()
            },
        )
        .await;

    let work_dir = node_folder.join(format!("tasks/{}/work", task.0));
    eventually("unconfined OCI calls recorded while running", async || {
        work_dir.join("ready.flag").is_file().then_some(())
    })
    .await;

    let run_root = fs::canonicalize(&node_folder)
        .unwrap()
        .join("runs")
        .join(run.0.to_string());
    let owner = RunTemp::read_owner(&run_root).unwrap();
    assert_eq!((owner.run, owner.goal), (run.0, goal.0));

    let log = fs::read_to_string(run_root.join("tmp").join("held-docker.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "expected 2 docker invocations, got:\n{log}");
    let expected_run = format!("--label {RUN_LABEL}={}", run.0);
    let expected_goal = format!("--label {GOAL_LABEL}={}", goal.0);
    let expected_expires = format!("--label {EXPIRES_LABEL}={}", owner.expires);
    for line in &lines {
        assert!(line.contains(&expected_run), "missing run label in: {line}");
        assert!(
            line.contains(&expected_goal),
            "missing goal label in: {line}"
        );
        assert!(
            line.contains(&expected_expires),
            "missing expires label in: {line}"
        );
    }
    let vol_name = lines[1]
        .split_whitespace()
        .last()
        .expect("missing volume name");
    assert_ne!(vol_name, "local");
    assert!(
        vol_name.starts_with(&format!("lina-vol-{}-", run.0)),
        "expected generated volume name, got {vol_name} in: {}",
        lines[1]
    );

    let raw_ledger = fs::read_to_string(&ledger_path).unwrap();
    assert!(!raw_ledger.contains("forged"));
    let entries = Ledger::in_folder(&node_folder).read_all().unwrap();
    for (kind, id) in [
        (ObjectKind::Container, "held-c"),
        (ObjectKind::Volume, vol_name),
    ] {
        let found = entries
            .iter()
            .find(|e| e.kind == kind && e.id == id && e.owner == owner);
        assert!(
            found.is_some(),
            "missing ledger entry for {kind} {id} in {entries:?}"
        );
    }
    fs::write(work_dir.join("release.flag"), "").unwrap();
    let (cause, exit_code, _, _) = h.reaches(run, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
}

#[tokio::test]
async fn live_node_run_refuses_unowned_named_volume_and_allows_owned_volume() {
    let h = Harness::with_args("owner_named_vol", &["--lease", LEASE]).await;
    let (_, token) = h.join("named-vol").await;
    let scratch = Scratch::new("owner_named_vol");
    let bin = lina_node::stand_in(&scratch.0);
    let node_folder = scratch.0.join("node");
    let log_file = scratch.0.join("named-vol-docker.log");
    let docker_script = format!(
        r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: docker [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  if [ "${{3:-}}" = "--format" ]; then
    case "${{4:-}}" in
      *.Config.Labels*) exit 1 ;;
    esac
  fi
  printf 'sha256:test-image\n'
  exit 0
fi
if [ "${{1:-}}" = "ps" ] || ([ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "network" ] && [ "${{2:-}}" = "ls" ]) || ([ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "ls" ]); then
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "inspect" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  if [ -f "$TMPDIR/fake-vol-labels/$last" ]; then
    cat "$TMPDIR/fake-vol-labels/$last"
  fi
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "create" ]; then
  run_label=""
  prev=""
  last=""
  for a in "$@"; do
    if [ "$prev" = "--label" ]; then
      case "$a" in
        lina.run=*) run_label="${{a#lina.run=}}" ;;
      esac
    fi
    prev="$a"
    last="$a"
  done
  mkdir -p "$TMPDIR/fake-vol-labels"
  printf '%s\n' "$run_label" > "$TMPDIR/fake-vol-labels/$last"
fi
if [ "${{1:-}}" = "rm" ] || ([ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "rm" ]) || ([ "${{1:-}}" = "network" ] && [ "${{2:-}}" = "rm" ]) || ([ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "rm" ]); then
  exit 0
fi
printf '%s\n' "$*" >> "{log}"
"#,
        log = log_file.display(),
    );
    write_executable(&bin.join("docker"), &docker_script);

    let _runner = Runner::start(&node_folder, &h.core, &token, 1, &bin, &[]);
    let ready_vol = scratch.0.join("ready-named-vol");
    let release_vol = scratch.0.join("release-named-vol");
    let brief = format!(
        r#"if docker run --name refused-vol-c -v scratch:/data alpine:3.20 true; then
  echo 'unowned-named-volume-allowed' >&2
  exit 1
fi
docker volume create scratch
docker run --name allowed-vol-c -v scratch:/data alpine:3.20 true
touch "{ready}"
until [ -e "{release}" ]; do sleep 0.05; done
printf 'checked\n' > notes.md
printf 'result: done\nstands: enforced named volume ownership.\nnext: none.\nartifacts: notes.md\n\nDone.\n' > RESULT.md
"#,
        ready = ready_vol.display(),
        release = release_vol.display(),
    );
    let (goal, _, run) = h
        .queue_one(
            "Named volume ownership enforcement",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: &brief,
                ..Default::default()
            },
        )
        .await;

    eventually("named volume checks finished while running", async || {
        ready_vol.is_file().then_some(())
    })
    .await;

    let run_root = fs::canonicalize(&node_folder)
        .unwrap()
        .join("runs")
        .join(run.0.to_string());
    let owner = RunTemp::read_owner(&run_root).unwrap();
    assert_eq!((owner.run, owner.goal), (run.0, goal.0));

    let log = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "only volume create and post-create run should reach docker, got:\n{log}"
    );
    assert!(
        !log.contains("refused-vol-c"),
        "refused container must not invoke docker:\n{log}"
    );
    let expected_run = format!("--label {RUN_LABEL}={}", run.0);
    for line in &lines {
        assert!(line.contains(&expected_run), "missing run label in: {line}");
    }

    let entries = Ledger::in_folder(&node_folder).read_all().unwrap();
    assert!(
        entries.iter().all(|e| e.id != "refused-vol-c"),
        "refused container must not appear in ledger: {entries:?}"
    );
    for (kind, id) in [
        (ObjectKind::Volume, "scratch"),
        (ObjectKind::Container, "allowed-vol-c"),
    ] {
        let found = entries
            .iter()
            .find(|e| e.kind == kind && e.id == id && e.owner == owner);
        assert!(
            found.is_some(),
            "missing ledger entry for {kind} {id} in {entries:?}"
        );
    }
    fs::write(&release_vol, "").unwrap();
    let (cause, exit_code, _, _) = h.reaches(run, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
}
