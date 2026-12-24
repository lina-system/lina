//! Reclaim lifecycle tests (docs/core/machines.md, docs/core/preview.md, lina#1036).

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lina_core::goals::{self, Needs, TaskKind};
use reqwest::StatusCode;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde_json::{Value, json};
use uuid::Uuid;

use super::lina_node::{self, Runner, Scratch};
use super::owner::{
    CLAIM_GEN_LABEL, ContainerOp, EXPIRES_LABEL, Ledger, NODE_LABEL, ObjectKind, ObjectSpec, Owner,
    RUN_LABEL, Runtime, USED_RUNTIMES_FILE, node_id_for_folder, prepare_run_temp,
};
use super::reclaim::{
    CleanupReport, OsProcessTable, ProcSignal, ProcessHandle, ProcessIdentity, ProcessTable,
    ResourcePhase,
};
use super::slot::{OciRuntimes, container_name_for_gen, sweep_once_with_assignments, unix_now};
use super::{Harness, LEASE, TaskOpts, eventually, write_executable};

/// Stand-in OCI runtime tracking containers, volumes, networks, and images with owner labels,
/// supporting busy-volume refusal (`$STATE/<vol>.busy`), transient runtime-restart failure
/// (`$STATE/down`), and image label filtering while keeping unlabelled base images intact.
fn fake_reclaim_runtime(dir: &Path, state_dir: &Path) -> PathBuf {
    fs::create_dir_all(state_dir).unwrap();
    let bin = dir.join("fake-reclaim-rt");
    let script = format!(
        r#"#!/bin/sh
set -eu
STATE="{state}"
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ -f "$STATE/down" ]; then
  echo "failed to connect to the docker API at unix:///run/docker.sock: connect: no such file or directory" >&2
  exit 1
fi
if [ "${{2:-}}" = "inspect" ]; then
  case "${{1:-}}" in
    container|volume|network)
      for name in "$@"; do :; done
      if [ ! -f "$STATE/$name.$1" ]; then
        echo "Error: No such $1: $name" >&2
        exit 1
      fi
      cat "$STATE/$name.$1"
      exit 0
      ;;
  esac
fi
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  shift 2
  if [ "${{1:-}}" = "--format" ]; then
    fmt="$2"
    case "$fmt" in
      *.Config.Labels*)
        shift 2
        matched=0
        for target in "$@"; do
          for f in "$STATE"/*.image; do
            [ -f "$f" ] || continue
            row=$(awk -F '\t' -v t="$target" '$1==t || $2==t {{ tags = ($1 == "<none>:<none>" ? "" : $1 ","); printf "%s\t%s\t%s\t%s\t%s\t%s\n", $2, $3, $4, $5, $6, tags }}' "$f")
            if [ -n "$row" ]; then
              printf '%s\n' "$row"
              matched=1
            fi
          done
        done
        if [ "$matched" = "0" ]; then
          echo "Error: No such image: $*" >&2
          exit 1
        fi
        exit 0
        ;;
    esac
  fi
  printf 'sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
  exit 0
fi
parse_labels() {{
  name=""; run_id=""; expires="0"; node_id=""; claim_gen="0"
  while [ $# -gt 0 ]; do
    case "$1" in
      --name) name="$2"; shift 2 ;;
      --label)
        case "$2" in
          {run_lbl}=*) run_id="${{2#{run_lbl}=}}" ;;
          {exp_lbl}=*) expires="${{2#{exp_lbl}=}}" ;;
          {node_lbl}=*) node_id="${{2#{node_lbl}=}}" ;;
          {gen_lbl}=*) claim_gen="${{2#{gen_lbl}=}}" ;;
        esac
        shift 2 ;;
      -t) name="$2"; shift 2 ;;
      --) shift; break ;;
      -*) shift ;;
      *) last="$1"; shift ;;
    esac
  done
  if [ -z "$name" ] && [ -n "${{last:-}}" ]; then name="$last"; fi
}}
filter_rows() {{
  ext="$1"; shift
  want_node=""
  while [ $# -gt 0 ]; do
    case "$1" in
      --filter)
        case "$2" in
          label={node_lbl}=*) want_node="${{2#label={node_lbl}=}}" ;;
        esac
        shift 2 ;;
      *) shift ;;
    esac
  done
  for f in "$STATE"/*."$ext"; do
    [ -f "$f" ] || continue
    if [ -n "$want_node" ]; then
      col=$(awk -F '\t' -v ext="$ext" '{{print (ext=="image"?$5:$4)}}' "$f")
      [ "$col" = "$want_node" ] || continue
    fi
    cat "$f"
  done
}}
cmd="${{1:-}}"
shift || true
case "$cmd" in
  create)
    name=""; run_id=""; expires="0"; node_id=""; claim_gen="0"; workdir=""
    env_file="$STATE/.env.$$"
    : > "$env_file"
    while [ $# -gt 0 ]; do
      case "$1" in
        --name) name="$2"; shift 2 ;;
        --workdir) workdir="$2"; shift 2 ;;
        --label)
          case "$2" in
            {run_lbl}=*) run_id="${{2#{run_lbl}=}}" ;;
            {exp_lbl}=*) expires="${{2#{exp_lbl}=}}" ;;
            {node_lbl}=*) node_id="${{2#{node_lbl}=}}" ;;
            {gen_lbl}=*) claim_gen="${{2#{gen_lbl}=}}" ;;
          esac
          shift 2 ;;
        -e)
          case "$2" in
            *=*) printf '%s\n' "$2" >> "$env_file" ;;
            *) eval "val=\${{$2:-}}"; printf '%s=%s\n' "$2" "$val" >> "$env_file" ;;
          esac
          shift 2 ;;
        --mount|--memory|--cpus|--cpu-shares|--cgroup-parent|--user|--group-add|--gpus|--device|--pull|--network) shift 2 ;;
        --pull=*|--init|--interactive|-i) shift ;;
        --) shift; break ;;
        -*) shift ;;
        *) shift; break ;;
      esac
    done
    printf '%s\t%s\t%s\t%s\t%s\n' "$name" "$run_id" "$expires" "$node_id" "$claim_gen" > "$STATE/$name.container"
    printf '%s\n' "$workdir" > "$STATE/$name.workdir"
    mv "$env_file" "$STATE/$name.env"
    : > "$STATE/$name.cmd"
    for c in "$@"; do
      printf '%s\n' "$c" >> "$STATE/$name.cmd"
    done
    ;;
  start)
    name=""
    for a in "$@"; do
      case "$a" in -*) ;; *) name="$a" ;; esac
    done
    [ -f "$STATE/$name.container" ] || exit 1
    workdir=$(cat "$STATE/$name.workdir")
    printf '%s\n' "$$" > "$STATE/$name.pid"
    [ -n "$workdir" ] && cd "$workdir"
    while IFS= read -r kv; do
      [ -n "$kv" ] || continue
      export "${{kv%%=*}}=${{kv#*=}}"
    done < "$STATE/$name.env"
    set --
    while IFS= read -r arg; do
      if [ "$arg" = /sys/fs/cgroup ]; then arg="$STATE/cgroup"; fi
      set -- "$@" "$arg"
    done < "$STATE/$name.cmd"
    exec "$@"
    ;;
  exec)
    [ "${{1:-}}" = "-i" ] && shift
    name="$1"; shift
    [ -f "$STATE/$name.container" ] || exit 1
    exec "$@"
    ;;
  build)
    last=""
    parse_labels "$@"
    safe=$(printf '%s' "$name" | tr '/:' '__')
    printf '%s\tsha256:%s\t%s\t%s\t%s\t%s\n' "$name" "$safe" "$run_id" "$expires" "$node_id" "$claim_gen" > "$STATE/$safe.image"
    ;;
  ps)
    filter_rows container "$@"
    ;;
  rm)
    [ "${{1:-}}" = "-f" ] && shift
    name="$1"
    if [ ! -f "$STATE/$name.container" ]; then
      echo "Error: No such container: $name" >&2
      exit 1
    fi
    if [ -f "$STATE/$name.pid" ]; then
      pid=$(cat "$STATE/$name.pid" || true)
      if [ -n "$pid" ]; then
        kill -TERM "$pid" 2>/dev/null || true
        kill -KILL "$pid" 2>/dev/null || true
      fi
      rm -f "$STATE/$name.pid"
    fi
    rm -f "$STATE/$name.container" "$STATE/$name.workdir" "$STATE/$name.env" "$STATE/$name.cmd"
    ;;
  volume)
    sub="${{1:-}}"; shift || true
    case "$sub" in
      create)
        last=""
        parse_labels "$@"
        printf '%s\t%s\t%s\t%s\t%s\n' "$name" "$run_id" "$expires" "$node_id" "$claim_gen" > "$STATE/$name.volume"
        ;;
      ls) filter_rows volume "$@" ;;
      rm)
        [ "${{1:-}}" = "-f" ] && shift
        name="$1"
        if [ -f "$STATE/$name.busy" ]; then
          echo "Error response from daemon: volume $name is in use" >&2
          exit 1
        fi
        if [ ! -f "$STATE/$name.volume" ]; then
          echo "Error: No such volume: $name" >&2
          exit 1
        fi
        rm -f "$STATE/$name.volume"
        ;;
    esac
    ;;
  network)
    sub="${{1:-}}"; shift || true
    case "$sub" in
      create)
        last=""
        parse_labels "$@"
        printf '%s\t%s\t%s\t%s\t%s\n' "$name" "$run_id" "$expires" "$node_id" "$claim_gen" > "$STATE/$name.network"
        ;;
      ls) filter_rows network "$@" ;;
      rm)
        name="$1"
        if [ ! -f "$STATE/$name.network" ]; then
          echo "Error: No such network: $name" >&2
          exit 1
        fi
        rm -f "$STATE/$name.network"
        ;;
    esac
    ;;
  image)
    sub="${{1:-}}"; shift || true
    case "$sub" in
      ls)
        quiet=0
        want_node=""
        while [ $# -gt 0 ]; do
          case "$1" in
            --format)
              case "$2" in
                *.Label*) echo "template parsing error: .Label unsupported on image ls" >&2; exit 1 ;;
              esac
              shift 2 ;;
            -q|--quiet) quiet=1; shift ;;
            --no-trunc) shift ;;
            --filter)
              case "$2" in
                label={node_lbl}=*) want_node="${{2#label={node_lbl}=}}" ;;
              esac
              shift 2 ;;
            *) shift ;;
          esac
        done
        for f in "$STATE"/*.image; do
          [ -f "$f" ] || continue
          if [ -n "$want_node" ]; then
            col=$(awk -F '\t' '{{print $5}}' "$f")
            [ "$col" = "$want_node" ] || continue
          fi
          if [ "$quiet" = "1" ]; then
            awk -F '\t' '{{print $2}}' "$f"
          else
            cat "$f"
          fi
        done
        ;;
      rm)
        name="$1"
        safe=$(printf '%s' "$name" | tr '/:' '__')
        if [ -f "$STATE/$safe.busy" ]; then
          echo "Error: image $name is in use" >&2
          exit 1
        fi
        if [ -f "$STATE/$safe.image" ]; then
          rm -f "$STATE/$safe.image"
          exit 0
        fi
        for f in "$STATE"/*.image; do
          [ -f "$f" ] || continue
          id=$(awk -F '\t' '{{print $2}}' "$f")
          if [ "$id" = "$name" ]; then
            rm -f "$f"
            exit 0
          fi
        done
        echo "Error: No such image: $name" >&2
        exit 1
        ;;
    esac
    ;;
esac
"#,
        state = state_dir.display(),
        run_lbl = RUN_LABEL,
        exp_lbl = EXPIRES_LABEL,
        node_lbl = NODE_LABEL,
        gen_lbl = CLAIM_GEN_LABEL,
    );
    write_executable(&bin, &script);
    bin
}

fn snapshot_tree(root: &Path, ignore_prefix: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.starts_with(ignore_prefix) {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            out.insert(rel);
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    out
}

struct FakeHandle {
    observed: io::Result<Option<ProcessIdentity>>,
    signals: Arc<Mutex<Vec<(i32, ProcSignal)>>>,
    pid: i32,
}

impl ProcessHandle for FakeHandle {
    fn identity(&self) -> io::Result<Option<ProcessIdentity>> {
        match &self.observed {
            Ok(id) => Ok(id.clone()),
            Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
        }
    }

    fn signal(&self, signal: ProcSignal) -> io::Result<()> {
        self.signals.lock().unwrap().push((self.pid, signal));
        Ok(())
    }
}

struct FakeTable {
    boot_id: String,
    entries: Mutex<std::collections::HashMap<i32, io::Result<Option<ProcessIdentity>>>>,
    alive_groups: Mutex<std::collections::HashSet<i32>>,
    signals: Arc<Mutex<Vec<(i32, ProcSignal)>>>,
}

impl ProcessTable for FakeTable {
    fn current_boot_id(&self) -> Option<String> {
        Some(self.boot_id.clone())
    }

    fn open(&self, pid: i32) -> io::Result<Option<Box<dyn ProcessHandle>>> {
        let guard = self.entries.lock().unwrap();
        let Some(entry) = guard.get(&pid) else {
            return Ok(None);
        };
        let observed = match entry {
            Ok(id) => Ok(id.clone()),
            Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
        };
        Ok(Some(Box::new(FakeHandle {
            observed,
            signals: Arc::clone(&self.signals),
            pid,
        })))
    }

    fn group_members_present(&self, pgid: i32) -> io::Result<Option<bool>> {
        Ok(Some(self.alive_groups.lock().unwrap().contains(&pgid)))
    }
}

#[test]
fn host_snapshot_differs_only_in_declared_caches_and_preserves_live_run() {
    let scratch = Scratch::new("reclaim_snapshot");
    let host_root = scratch.0.join("host");
    let node_dir = host_root.join("node");
    let rt_state = host_root.join("rt_state");
    let declared_cache = host_root.join("cache");
    let ctx = scratch.0.join("ctx");
    for d in [&node_dir, &rt_state, &declared_cache, &ctx] {
        fs::create_dir_all(d).unwrap();
    }
    let rt_bin = fake_reclaim_runtime(&scratch.0, &rt_state);
    let runtime = Runtime::new(&rt_bin);
    let node_id = node_id_for_folder(&node_dir);
    let now = unix_now();
    let goal = Uuid::new_v4();

    // Unlabelled base image must never be touched by sweep.
    fs::write(
        rt_state.join("lina-base_pinned.image"),
        "lina-base:pinned\tsha256:base\t\t0\t\t0\n",
    )
    .unwrap();

    // Live run created before snapshot must remain completely untouched.
    let live_run = Uuid::new_v4();
    let live_owner = Owner::new(live_run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);
    let live_temp = prepare_run_temp(&node_dir, &live_owner).unwrap();
    fs::write(live_temp.tmp.join("live.txt"), "still running").unwrap();
    let ledger = Ledger::in_folder(&node_dir);
    runtime
        .create_object(
            &ledger,
            &live_owner,
            &ObjectSpec::Container {
                name: container_name_for_gen(live_run, 1),
                op: ContainerOp::Create,
                args: vec!["lina-slot:test".into(), "true".into()],
            },
        )
        .unwrap();
    runtime
        .create_object(
            &ledger,
            &live_owner,
            &ObjectSpec::Image {
                tag: format!("lina-img-{live_run}:1"),
                context: ctx.clone(),
                args: vec![],
            },
        )
        .unwrap();

    let before = snapshot_tree(&host_root, &declared_cache);

    // Simulate N ended runs (normal, failed, killed -9, daemon crash, runtime restart).
    let mut total_reclaimed = 0u64;
    for (idx, fail_first) in [false, false, false, false, true].into_iter().enumerate() {
        let run = Uuid::new_v4();
        let owner = Owner::new(run, Some(goal), now + 3600)
            .unwrap()
            .with_node(node_id.clone())
            .with_claim_generation(1);
        let temp = prepare_run_temp(&node_dir, &owner).unwrap();
        fs::write(temp.tmp.join(format!("artifact-{idx}.bin")), vec![7u8; 256]).unwrap();
        runtime
            .create_object(
                &ledger,
                &owner,
                &ObjectSpec::Container {
                    name: container_name_for_gen(run, 1),
                    op: ContainerOp::Create,
                    args: vec!["lina-slot:test".into(), "true".into()],
                },
            )
            .unwrap();
        runtime
            .create_object(
                &ledger,
                &owner,
                &ObjectSpec::Volume {
                    name: format!("lina-vol-{run}"),
                    args: vec![],
                },
            )
            .unwrap();
        runtime
            .create_object(
                &ledger,
                &owner,
                &ObjectSpec::Network {
                    name: format!("lina-net-{run}"),
                    args: vec![],
                },
            )
            .unwrap();
        runtime
            .create_object(
                &ledger,
                &owner,
                &ObjectSpec::Image {
                    tag: format!("lina-img-{run}:1"),
                    context: ctx.clone(),
                    args: vec![],
                },
            )
            .unwrap();
        // Declared cache write must survive every sweep.
        fs::write(declared_cache.join(format!("crate-{idx}.cache")), "cached").unwrap();

        if idx == 0 {
            // Unrecorded dangling run-labelled image must be discovered via image ls -q + inspect.
            fs::write(
                rt_state.join("dangling.image"),
                format!(
                    "<none>:<none>\tsha256:dangling0001\t{run}\t{}\t{node_id}\t1\n",
                    now + 3600
                ),
            )
            .unwrap();
        }

        if fail_first {
            // Simulate container runtime restart outage on the first sweep.
            fs::write(rt_state.join("down"), "").unwrap();
            let during_outage = sweep_once_with_assignments(
                &node_dir,
                &OciRuntimes::only(&runtime),
                &|r, g| r == live_run && g == 1,
                &OsProcessTable,
                now,
            );
            assert!(
                !during_outage.remaining_ids.is_empty(),
                "outage must leave entries retryable"
            );
            total_reclaimed += during_outage.reclaimed_bytes;
            fs::remove_file(rt_state.join("down")).unwrap();
        }
    }

    let report = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|r, g| r == live_run && g == 1,
        &OsProcessTable,
        now,
    );
    total_reclaimed += report.reclaimed_bytes;
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.removed_containers.len(), 5);
    assert_eq!(report.removed_volumes.len(), 5);
    assert_eq!(report.removed_networks.len(), 5);
    assert_eq!(report.removed_images.len(), 6);
    assert!(
        total_reclaimed >= 5 * 256,
        "expected >= {} reclaimed bytes across outage+recovery sweeps, got {total_reclaimed}",
        5 * 256
    );

    let after = snapshot_tree(&host_root, &declared_cache);
    assert_eq!(
        before, after,
        "host snapshot outside declared caches must match identically"
    );
    assert!(declared_cache.join("crate-0.cache").is_file());
    assert!(rt_state.join("lina-base_pinned.image").is_file());
    assert!(live_temp.tmp.join("live.txt").is_file());
}

#[test]
fn reassign_same_run_sweeps_previous_generation_twice_with_zero_bytes_on_second() {
    let scratch = Scratch::new("reclaim_reassign");
    let node_dir = scratch.0.join("node");
    let rt_state = scratch.0.join("rt_state");
    let warm_shared = scratch.0.join("warm/gen/shared_layer");
    let ctx = scratch.0.join("ctx");
    for d in [&node_dir, &rt_state, &warm_shared, &ctx] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(warm_shared.join("layer.tar"), vec![1u8; 512]).unwrap();
    let rt_bin = fake_reclaim_runtime(&scratch.0, &rt_state);
    let runtime = Runtime::new(&rt_bin);
    let node_id = node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let goal = Uuid::new_v4();

    let gen1 = Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);
    let gen2 = Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id)
        .with_claim_generation(2);

    // Record gen1 container, sized volume, image, and native process.
    let c1 = container_name_for_gen(run, 1);
    let c2 = container_name_for_gen(run, 2);
    runtime
        .create_object(
            &ledger,
            &gen1,
            &ObjectSpec::Container {
                name: c1.clone(),
                op: ContainerOp::Create,
                args: vec!["lina-slot:test".into(), "true".into()],
            },
        )
        .unwrap();
    ledger
        .record_with_size(
            ObjectKind::Volume,
            format!("lina-vol-{run}-g1"),
            &gen1,
            4096,
        )
        .unwrap();
    fs::write(
        rt_state.join(format!("lina-vol-{run}-g1.volume")),
        format!(
            "lina-vol-{run}-g1\t{run}\t{}\t{}\t1\n",
            gen1.expires,
            gen1.node.as_deref().unwrap()
        ),
    )
    .unwrap();
    ledger
        .record_process(
            "pid:1001",
            &gen1,
            ProcessIdentity {
                boot_id: "boot-1".into(),
                pid: 1001,
                start_ticks: 111,
                executable: "/bin/old-worker".into(),
            },
        )
        .unwrap();

    // Record gen2 container, files under runs/<run>/, and native process.
    let gen2_temp = prepare_run_temp(&node_dir, &gen2).unwrap();
    fs::write(gen2_temp.tmp.join("active.txt"), "gen2 alive").unwrap();
    runtime
        .create_object(
            &ledger,
            &gen2,
            &ObjectSpec::Container {
                name: c2.clone(),
                op: ContainerOp::Create,
                args: vec!["lina-slot:test".into(), "true".into()],
            },
        )
        .unwrap();
    ledger
        .record_process(
            "pid:2002",
            &gen2,
            ProcessIdentity {
                boot_id: "boot-1".into(),
                pid: 2002,
                start_ticks: 222,
                executable: "/bin/new-worker".into(),
            },
        )
        .unwrap();

    // Add a stale TempDir ledger entry for gen1 pointing at the path gen2 now owns.
    ledger
        .record(
            ObjectKind::TempDir,
            gen2_temp.root.to_string_lossy().into_owned(),
            &gen1,
        )
        .unwrap();

    let table = FakeTable {
        boot_id: "boot-1".into(),
        entries: Mutex::new(
            [
                (
                    1001,
                    // PID 1001 reused by an unrelated process: must get zero signals!
                    Ok(Some(ProcessIdentity {
                        boot_id: "boot-1".into(),
                        pid: 1001,
                        start_ticks: 999,
                        executable: "/bin/unrelated".into(),
                    })),
                ),
                (
                    2002,
                    Ok(Some(ProcessIdentity {
                        boot_id: "boot-1".into(),
                        pid: 2002,
                        start_ticks: 222,
                        executable: "/bin/new-worker".into(),
                    })),
                ),
            ]
            .into_iter()
            .collect(),
        ),
        alive_groups: Mutex::new(std::collections::HashSet::new()),
        signals: Arc::new(Mutex::new(Vec::new())),
    };

    let first = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|r, g| r == run && g == 2,
        &table,
        now,
    );
    assert!(first.errors.is_empty(), "errors: {:?}", first.errors);
    assert_eq!(first.removed_containers, vec![c1]);
    assert_eq!(first.removed_volumes, vec![format!("lina-vol-{run}-g1")]);
    assert_eq!(first.reclaimed_bytes, 4096);
    assert!(
        table.signals.lock().unwrap().is_empty(),
        "zero signals to reused or live PIDs"
    );
    assert!(rt_state.join(format!("{c2}.container")).is_file());
    assert!(gen2_temp.tmp.join("active.txt").is_file());
    assert!(warm_shared.join("layer.tar").is_file());

    // Second sweep of the previous assignment frees zero bytes.
    let second = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|r, g| r == run && g == 2,
        &table,
        now,
    );
    assert!(second.errors.is_empty(), "errors: {:?}", second.errors);
    assert_eq!(second.total_removed(), 0);
    assert_eq!(second.reclaimed_bytes, 0);
    assert!(rt_state.join(format!("{c2}.container")).is_file());
    assert!(gen2_temp.tmp.join("active.txt").is_file());
    assert!(warm_shared.join("layer.tar").is_file());
}

#[test]
fn unresolved_process_retains_retryable_entry_while_unrelated_leftovers_are_reclaimed() {
    let scratch = Scratch::new("reclaim_unresolved_pid");
    let node_dir = scratch.0.join("node");
    let rt_state = scratch.0.join("rt_state");
    fs::create_dir_all(&node_dir).unwrap();
    fs::create_dir_all(&rt_state).unwrap();
    let rt_bin = fake_reclaim_runtime(&scratch.0, &rt_state);
    let runtime = Runtime::new(&rt_bin);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let goal = Uuid::new_v4();
    let owner = Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id_for_folder(&node_dir))
        .with_claim_generation(1);

    let temp = prepare_run_temp(&node_dir, &owner).unwrap();
    fs::write(temp.tmp.join("leftover.txt"), vec![9u8; 128]).unwrap();
    runtime
        .create_object(
            &ledger,
            &owner,
            &ObjectSpec::Container {
                name: container_name_for_gen(run, 1),
                op: ContainerOp::Create,
                args: vec!["lina-slot:test".into(), "true".into()],
            },
        )
        .unwrap();
    ledger
        .record_process(
            "pid:3003",
            &owner,
            ProcessIdentity {
                boot_id: "boot-1".into(),
                pid: 3003,
                start_ticks: 333,
                executable: "/bin/worker".into(),
            },
        )
        .unwrap();
    // Simulate a worker that exec'd `/bin/sh` -> `/bin/sleep` (same boot/pid/start_ticks).
    ledger
        .record_process(
            "pid:3004",
            &owner,
            ProcessIdentity {
                boot_id: "boot-1".into(),
                pid: 3004,
                start_ticks: 444,
                executable: "/bin/sh".into(),
            },
        )
        .unwrap();

    let table = FakeTable {
        boot_id: "boot-1".into(),
        entries: Mutex::new(
            [
                (
                    3003,
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "unreadable",
                    )),
                ),
                (
                    3004,
                    Ok(Some(ProcessIdentity {
                        boot_id: "boot-1".into(),
                        pid: 3004,
                        start_ticks: 444,
                        executable: "/bin/sleep".into(),
                    })),
                ),
            ]
            .into_iter()
            .collect(),
        ),
        alive_groups: Mutex::new(std::collections::HashSet::new()),
        signals: Arc::new(Mutex::new(Vec::new())),
    };

    let report = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|_, _| false,
        &table,
        now,
    );
    assert!(table.signals.lock().unwrap().is_empty());
    assert_eq!(report.removed_containers.len(), 1);
    assert!(!temp.root.exists());
    assert_eq!(
        report.remaining_ids,
        vec!["pid:3003".to_owned(), "pid:3004".to_owned()]
    );
    assert!(report.reports.iter().any(|r| {
        r.phase == ResourcePhase::Reclaiming
            && r.cleanup_error
                .as_deref()
                .is_some_and(|e| e.contains("unreadable") && e.contains("executable changed"))
    }));
    let kept = ledger.read_all().unwrap();
    assert_eq!(kept.len(), 2);
    assert!(
        kept.iter()
            .any(|e| e.id == "pid:3003" && e.phase == ResourcePhase::Reclaiming)
    );
    assert!(
        kept.iter()
            .any(|e| e.id == "pid:3004" && e.phase == ResourcePhase::Reclaiming)
    );
}

#[tokio::test]
async fn cancel_during_extraction_and_startup_busy_volume_holds_capacity_until_removed() {
    let h = Harness::with_args("reclaim_cancel_busy", &["--lease", LEASE]).await;
    let scratch = Scratch::new("reclaim_cancel_busy_rt");
    let rt_state = scratch.0.join("rt_state");
    let rt_bin = fake_reclaim_runtime(&scratch.0, &rt_state);
    let rt_str = rt_bin.to_string_lossy().into_owned();
    let runtime = Runtime::new(&rt_bin);
    let node_dir = h.dir("cancel-node");
    let (_, token) = h.join("cancel-box").await;
    let bin = lina_node::stand_in(&scratch.0);

    // Run 1: cancel during extraction (before tool executes / while preparing).
    let (goal1, _, run1) = h
        .queue_one(
            "Cancel during extraction",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "sleep 60",
                ..Default::default()
            },
        )
        .await;
    let mut runner1 = Runner::start(
        &node_dir,
        &h.core,
        &token,
        1,
        &bin,
        &[
            "--container-image",
            "lina-slot:test",
            "--container-runtime",
            &rt_str,
        ],
    );
    eventually("extraction ledger entry recorded", async || {
        Ledger::in_folder(&node_dir)
            .read_all()
            .ok()
            .filter(|entries| entries.iter().any(|e| e.owner.run == run1.0))
    })
    .await;
    let owner1 = Ledger::in_folder(&node_dir)
        .read_all()
        .unwrap()
        .into_iter()
        .find(|e| e.owner.run == run1.0)
        .unwrap()
        .owner;
    // Attach a busy volume simulating a mid-extraction mount that refuses immediate removal.
    let busy_vol1 = format!("busy-extract-{}", run1.0);
    Ledger::in_folder(&node_dir)
        .record_with_size(ObjectKind::Volume, &busy_vol1, &owner1, 2048)
        .unwrap();
    fs::write(
        rt_state.join(format!("{busy_vol1}.volume")),
        format!(
            "{busy_vol1}\t{}\t{}\t{}\t{}\n",
            owner1.run,
            owner1.expires,
            owner1.node.as_deref().unwrap_or_default(),
            owner1.claim_generation
        ),
    )
    .unwrap();
    fs::write(rt_state.join(format!("{busy_vol1}.busy")), "").unwrap();
    h.shared(async |tx| goals::goal_stop(tx, goal1, "cancel extraction").await)
        .await;
    runner1.kill();

    let sweep1 = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|_, _| false,
        &OsProcessTable,
        unix_now(),
    );
    assert!(sweep1.remaining_ids.contains(&busy_vol1));
    assert!(
        Ledger::in_folder(&node_dir)
            .read_all()
            .unwrap()
            .iter()
            .any(|e| e.id == busy_vol1 && e.phase == ResourcePhase::Reclaiming)
    );
    fs::remove_file(rt_state.join(format!("{busy_vol1}.busy"))).unwrap();
    let sweep1_done = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|_, _| false,
        &OsProcessTable,
        unix_now(),
    );
    assert!(sweep1_done.errors.is_empty(), "{:?}", sweep1_done.errors);
    assert!(sweep1_done.removed_volumes.contains(&busy_vol1));
    assert_eq!(sweep1_done.reclaimed_bytes, 2048);

    // Run 2: cancel during startup (container created, volume busy), verify capacity held until freed.
    let (goal2, _, run2) = h
        .queue_one(
            "Cancel during startup",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "sleep 60",
                ..Default::default()
            },
        )
        .await;
    let mut runner2 = Runner::start(
        &node_dir,
        &h.core,
        &token,
        1,
        &bin,
        &[
            "--container-image",
            "lina-slot:test",
            "--container-runtime",
            &rt_str,
        ],
    );
    let c2 = container_name_for_gen(run2.0, 1);
    eventually("startup container created", async || {
        rt_state
            .join(format!("{c2}.container"))
            .exists()
            .then_some(())
    })
    .await;
    let owner2 = Ledger::in_folder(&node_dir)
        .read_all()
        .unwrap()
        .into_iter()
        .find(|e| e.owner.run == run2.0)
        .unwrap()
        .owner;
    let busy_vol2 = format!("busy-start-{}", run2.0);
    Ledger::in_folder(&node_dir)
        .record_with_size(ObjectKind::Volume, &busy_vol2, &owner2, 1024)
        .unwrap();
    fs::write(
        rt_state.join(format!("{busy_vol2}.volume")),
        format!(
            "{busy_vol2}\t{}\t{}\t{}\t{}\n",
            owner2.run,
            owner2.expires,
            owner2.node.as_deref().unwrap_or_default(),
            owner2.claim_generation
        ),
    )
    .unwrap();
    fs::write(rt_state.join(format!("{busy_vol2}.busy")), "").unwrap();

    h.shared(async |tx| goals::goal_stop(tx, goal2, "cancel startup").await)
        .await;
    // Wait until sweep tried and kept busy_vol2 in reclaiming phase; runner2 still holds its slot.
    eventually("busy volume marked reclaiming", async || {
        Ledger::in_folder(&node_dir)
            .read_all()
            .ok()
            .filter(|entries| {
                entries
                    .iter()
                    .any(|e| e.id == busy_vol2 && e.phase == ResourcePhase::Reclaiming)
            })
    })
    .await;
    // Queue a third run while busy_vol2 is still held; the single-slot node must not claim it yet.
    let (_, _, run3) = h
        .queue_one(
            "Wait for busy volume",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "echo after-release > notes.md\nprintf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md",
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                ..Default::default()
            },
        )
        .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        h.run_state(run3).await,
        "queued",
        "busy volume must hold local capacity until confirmed removed"
    );

    // Release the busy volume; the next poll sweep frees it and admits run3.
    fs::remove_file(rt_state.join(format!("{busy_vol2}.busy"))).unwrap();
    eventually("run3 admitted after busy volume released", async || {
        (h.run_state(run3).await != "queued").then_some(())
    })
    .await;
    runner2.kill();
    let _ = fs::remove_dir_all(&rt_state);
}

#[tokio::test]
async fn preview_requests_through_claim_expiry_return_404_and_never_restart_listener() {
    let h = Harness::with_args("reclaim_preview_expiry", &["--lease", "60"]).await;
    let client = lina_core::http_client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = lina_node::base(&h.core).to_owned();
    let scratch = Scratch::new("reclaim_preview_expiry_srv");
    let starts_file = scratch.0.join("listener.starts");
    // Killing the node leaves the run's processes, so the shell ends its own server. It also stops
    // waiting when `scratch` is gone: the task folder may go before the shell sees `../stop`.
    let brief = format!(
        "echo start >> '{starts}'\n\
         mkdir -p \"site$LINA_PREVIEW_BASE\"\n\
         echo '<p>live</p>' > \"site${{LINA_PREVIEW_BASE}}index.html\"\n\
         python3 -m http.server \"$LINA_PREVIEW_PORT\" --bind 127.0.0.1 --directory site >/dev/null 2>&1 &\n\
         while [ -e '{starts}' ] && [ ! -e ../stop ]; do sleep 0.1; done\n\
         kill $!\n",
        starts = starts_file.display(),
    );
    let (_, task, run) = h
        .queue_one(
            "preview expiry",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: &brief,
                needs: Needs {
                    preview: true,
                    ..Needs::NONE
                },
                ..Default::default()
            },
        )
        .await;
    let (_, token) = h.join("preview-expiry-box").await;
    let mut runner = h.runner("preview-expiry-node", &token, 1, &[]);

    eventually("preview offered", async || {
        let resp = client
            .get(format!("{base}/api/lina/previews"))
            .header("x-lina-token", super::server::TOKEN)
            .send()
            .await
            .unwrap();
        let body: Value = resp.json().await.unwrap();
        body["previews"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["run"] == json!(run.0))
            .then_some(())
    })
    .await;

    let open = client
        .post(format!("{base}/api/lina/runs/{}/preview", run.0))
        .header("x-lina-token", super::server::TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(open.status(), StatusCode::OK);
    let cookie = open.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .split_once(';')
        .unwrap()
        .0
        .to_owned();
    let address = open.json::<Value>().await.unwrap()["address"]
        .as_str()
        .unwrap()
        .to_owned();

    // Set lease_until far ahead so a concurrent background poll (which sets now + 60s)
    // cannot mask a preview request extending the lease past lease_before.
    let lease_before: i64 = h
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "UPDATE goals.runs SET lease_until = now() + interval '10 minutes' WHERE run_id = $1 RETURNING (extract(epoch FROM lease_until) * 1000)::bigint",
                    &[&run.0],
                )
                .await?;
            Ok(row.get(0))
        })
        .await;
    for _ in 0..3 {
        let live_resp = client
            .get(format!("{base}{address}"))
            .header(COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(live_resp.status(), StatusCode::OK);
    }
    let lease_after: i64 = h
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "SELECT (extract(epoch FROM lease_until) * 1000)::bigint FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            Ok(row.get(0))
        })
        .await;
    assert!(
        lease_after <= lease_before,
        "preview traffic must never renew a claim lease ({lease_after} > {lease_before})"
    );
    runner.kill();

    let claim: Uuid = h
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "UPDATE goals.runs SET lease_until = now() - interval '5 seconds' WHERE run_id = $1 RETURNING claim",
                    &[&run.0],
                )
                .await?;
            Ok(row.get(0))
        })
        .await;

    let expired_resp = client
        .get(format!("{base}{address}"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(expired_resp.status(), StatusCode::NOT_FOUND);

    let next_resp = client
        .post(format!("{base}/api/lina/node/runs/{}/preview/next", run.0))
        .bearer_auth(&token)
        .header("x-lina-claim", claim.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(next_resp.status(), StatusCode::CONFLICT);

    let list_resp = client
        .get(format!("{base}/api/lina/previews"))
        .header("x-lina-token", super::server::TOKEN)
        .send()
        .await
        .unwrap();
    let list_body: Value = list_resp.json().await.unwrap();
    assert!(
        list_body["previews"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["run"] != json!(run.0))
    );

    let starts = fs::read_to_string(&starts_file).unwrap();
    assert_eq!(
        starts.lines().count(),
        1,
        "no listener may restart: {starts}"
    );
    fs::write(h.task_dir("preview-expiry-node", task).join("stop"), "").unwrap();
}

#[tokio::test]
async fn cleanup_report_over_authenticated_poll_cannot_submit_run_result() {
    let h = Harness::with_args("reclaim_poll_report", &["--lease", LEASE]).await;
    let (_, token) = h.join("reclaim-box").await;
    let (_, _, run) = h
        .queue_one(
            "Report cleanup only",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "echo running",
                ..Default::default()
            },
        )
        .await;
    let client = lina_core::http_client::new();
    let base = lina_node::base(&h.core).to_owned();
    let facts = crate::facts();

    let first = client
        .post(format!("{base}/api/lina/node/poll"))
        .bearer_auth(&token)
        .json(&json!({
            "build": lina_core::VERSION,
            "facts": facts,
            "room": 1,
            "tools": ["claude"],
            "claims": [],
            "exited": [],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let body: Value = first.json().await.unwrap();
    let claim_gen = body["prepare"]["claim_generation"].as_i64().unwrap();
    assert_eq!(claim_gen, 1);

    let valid_report = CleanupReport {
        run_id: run.0,
        claim_generation: claim_gen,
        phase: ResourcePhase::Reclaimed,
        remaining_ids: Vec::new(),
        reclaimed_bytes: 512,
        last_checked_at: unix_now(),
        cleanup_error: None,
    };
    let ok = client
        .post(format!("{base}/api/lina/node/poll"))
        .bearer_auth(&token)
        .json(&json!({
            "build": lina_core::VERSION,
            "facts": facts,
            "room": 0,
            "tools": ["claude"],
            "claims": [],
            "reclaims": [valid_report],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(h.run_state(run).await, "running");

    // Smuggling result/exit_code/cause inside reclaims must be rejected without mutating the run.
    let smuggled = client
        .post(format!("{base}/api/lina/node/poll"))
        .bearer_auth(&token)
        .json(&json!({
            "build": lina_core::VERSION,
            "facts": facts,
            "room": 0,
            "tools": ["claude"],
            "claims": [],
            "reclaims": [{
                "run_id": run.0,
                "claim_generation": claim_gen,
                "phase": "reclaimed",
                "remaining_ids": [],
                "reclaimed_bytes": 0,
                "last_checked_at": unix_now(),
                "result": "done",
                "exit_code": 0,
                "cause": "exit",
            }],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(smuggled.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let (state, cause, exit_code, result, _) = super::run_info(&h.store, run).await;
    assert_eq!(state, "running");
    assert_eq!(cause, "");
    assert_eq!(exit_code, None);
    assert_eq!(result, None);

    let negative_gen = client
        .post(format!("{base}/api/lina/node/poll"))
        .bearer_auth(&token)
        .json(&json!({
            "build": lina_core::VERSION,
            "facts": facts,
            "room": 0,
            "tools": ["claude"],
            "claims": [],
            "reclaims": [{
                "run_id": run.0,
                "claim_generation": -1,
                "phase": "reclaimed",
                "remaining_ids": [],
                "reclaimed_bytes": 0,
                "last_checked_at": unix_now(),
            }],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(negative_gen.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn ledger_ipc_rejects_non_oci_kinds_and_sweep_refuses_temp_dir_outside_runs() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let scratch = Scratch::new("reclaim_ipc_boundary");
    let node_dir = scratch.0.join("node");
    let outside_dir = scratch.0.join("outside-server-data");
    let runs_dir = node_dir.join("runs");
    fs::create_dir_all(&runs_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("keep.txt"), "important").unwrap();

    let run = Uuid::new_v4();
    let owner = Owner::new(run, Some(Uuid::new_v4()), unix_now() + 3600)
        .unwrap()
        .with_node(node_id_for_folder(&node_dir))
        .with_claim_generation(1);
    let server = super::owner::LedgerServer::start(node_dir.clone(), owner.clone())
        .await
        .unwrap();

    // The node later runs the recorded runtime itself, so a run must not choose a path either.
    let planted = outside_dir.join("docker");
    let planted = planted.to_str().unwrap();
    for (kind, runtime) in [
        ("temp_dir", "docker"),
        ("account", "docker"),
        ("process", "docker"),
        ("container", planted),
    ] {
        let mut stream = tokio::net::TcpStream::connect(server.endpoint())
            .await
            .unwrap();
        let req = json!({
            "token": server.token(),
            "kind": kind,
            "runtime": runtime,
            "id": outside_dir.to_string_lossy(),
        });
        stream
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await.unwrap();
        let resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            resp["ok"], false,
            "IPC must reject {kind} in {runtime}: {resp}"
        );
    }
    drop(server);

    let ledger = Ledger::in_folder(&node_dir);
    assert!(
        ledger.read_all().unwrap().is_empty(),
        "rejected IPC kinds must never write to ledger.jsonl"
    );

    // Even if ledger.jsonl already contains an outside path or a symlink escaping runs/,
    // sweep must refuse to delete or measure the target.
    let link_path = runs_dir.join(Uuid::new_v4().to_string());
    std::os::unix::fs::symlink(&outside_dir, &link_path).unwrap();
    ledger
        .record(
            ObjectKind::TempDir,
            outside_dir.to_string_lossy().into_owned(),
            &owner,
        )
        .unwrap();
    ledger
        .record(
            ObjectKind::TempDir,
            link_path.to_string_lossy().into_owned(),
            &owner,
        )
        .unwrap();

    let report = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::default(),
        &|_, _| false,
        &OsProcessTable,
        unix_now(),
    );
    assert!(outside_dir.join("keep.txt").is_file());
    assert_eq!(report.reclaimed_bytes, 0);
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("refusing temp dir outside node runs/")),
        "expected outside-path refusal error, got {:?}",
        report.errors
    );
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("refusing non-directory or symlink temp dir")),
        "expected symlink refusal error, got {:?}",
        report.errors
    );
}

#[test]
fn failed_or_rebuilt_image_tag_never_deletes_foreign_image_and_host_sweep_discovers_dangling() {
    let scratch = Scratch::new("reclaim_image_ownership");
    let node_dir = scratch.0.join("node");
    let rt_state = scratch.0.join("rt_state");
    fs::create_dir_all(&node_dir).unwrap();
    fs::create_dir_all(&rt_state).unwrap();
    let rt_bin = fake_reclaim_runtime(&scratch.0, &rt_state);
    let runtime = Runtime::new(&rt_bin);
    let node_id = node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let goal = Uuid::new_v4();
    let gen1 = Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);

    // Pre-existing unlabelled image sharing a tag recorded before a failed gen-1 build.
    fs::write(
        rt_state.join("shared_tag.image"),
        "shared:tag\tsha256:preexisting001\t\t0\t\t0\n",
    )
    .unwrap();
    ledger
        .record_with_size(ObjectKind::Image, "shared:tag", &gen1, 8192)
        .unwrap();

    // Active gen-2 rebuilt image sharing a tag recorded by stale gen-1.
    fs::write(
        rt_state.join("rebuilt_1.image"),
        format!(
            "rebuilt:1\tsha256:rebuiltgen2\t{run}\t{}\t{node_id}\t2\n",
            now + 3600
        ),
    )
    .unwrap();
    ledger
        .record_with_size(ObjectKind::Image, "rebuilt:1", &gen1, 4096)
        .unwrap();

    let first = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|r, g| r == run && g == 2,
        &OsProcessTable,
        now,
    );
    assert!(first.errors.is_empty(), "errors: {:?}", first.errors);
    assert!(
        first.removed_images.is_empty(),
        "removed: {:?}",
        first.removed_images
    );
    assert_eq!(first.reclaimed_bytes, 0);
    assert!(rt_state.join("shared_tag.image").is_file());
    assert!(rt_state.join("rebuilt_1.image").is_file());
    // Unlabelled shared:tag was compacted safely; stale gen-1 rebuilt:1 waits untouched while gen-2 is active.
    let remaining = ledger.read_all().unwrap();
    assert!(
        remaining
            .iter()
            .all(|e| e.id == "rebuilt:1" && e.owner.claim_generation == 1),
        "unexpected ledger entries: {remaining:?}"
    );

    // A sweep of the runtime a slot uses finds and deletes an unrecorded dangling image left behind
    // after a tag rebuild.
    fs::write(
        rt_state.join("host_dangling.image"),
        format!(
            "<none>:<none>\tsha256:hostdangle01\t{run}\t{}\t{node_id}\t1\n",
            now + 3600
        ),
    )
    .unwrap();
    let host_discovery = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|r, g| r == run && g == 2,
        &OsProcessTable,
        now,
    );
    assert!(
        host_discovery.errors.is_empty(),
        "errors: {:?}",
        host_discovery.errors
    );
    assert_eq!(host_discovery.removed_images, vec!["sha256:hostdangle01"]);
    assert!(!rt_state.join("host_dangling.image").exists());
    assert!(rt_state.join("shared_tag.image").is_file());
    assert!(rt_state.join("rebuilt_1.image").is_file());
}

#[test]
fn stale_gen1_oci_entries_never_delete_active_gen2_same_names() {
    let scratch = Scratch::new("reclaim_gen2_same_names");
    let node_dir = scratch.0.join("node");
    let rt_state = scratch.0.join("rt_state");
    fs::create_dir_all(&node_dir).unwrap();
    fs::create_dir_all(&rt_state).unwrap();
    let rt_bin = fake_reclaim_runtime(&scratch.0, &rt_state);
    let runtime = Runtime::new(&rt_bin);
    let node_id = node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let goal = Uuid::new_v4();
    let gen1 = Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);
    let gen2 = Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id)
        .with_claim_generation(2);

    // Stale gen-1 ledger entries sharing custom names that active gen 2 now owns.
    ledger
        .record_with_size(ObjectKind::Container, "custom-c", &gen1, 1024)
        .unwrap();
    ledger
        .record_with_size(ObjectKind::Volume, "custom-v", &gen1, 2048)
        .unwrap();
    ledger
        .record_with_size(ObjectKind::Network, "custom-n", &gen1, 512)
        .unwrap();
    runtime
        .create_object(
            &ledger,
            &gen2,
            &ObjectSpec::Container {
                name: "custom-c".into(),
                op: ContainerOp::Create,
                args: vec!["lina-slot:test".into(), "true".into()],
            },
        )
        .unwrap();
    runtime
        .create_object(
            &ledger,
            &gen2,
            &ObjectSpec::Volume {
                name: "custom-v".into(),
                args: vec![],
            },
        )
        .unwrap();
    runtime
        .create_object(
            &ledger,
            &gen2,
            &ObjectSpec::Network {
                name: "custom-n".into(),
                args: vec![],
            },
        )
        .unwrap();

    let report = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::only(&runtime),
        &|r, g| r == run && g == 2,
        &OsProcessTable,
        now,
    );
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.total_removed(), 0);
    assert_eq!(report.reclaimed_bytes, 0);
    assert!(rt_state.join("custom-c.container").is_file());
    assert!(rt_state.join("custom-v.volume").is_file());
    assert!(rt_state.join("custom-n.network").is_file());
}

#[test]
fn configured_warm_root_is_reclaimed_only_when_bound_and_surviving_descendants_hold_process_entry()
{
    let scratch = Scratch::new("reclaim_warm_root_and_pgid");
    let node_dir = scratch.0.join("node");
    let warm_root = scratch.0.join("custom-warm");
    let foreign_warm = scratch.0.join("foreign-warm");
    let run = Uuid::new_v4();
    let goal = Uuid::new_v4();
    let now = unix_now();
    let node_id = node_id_for_folder(&node_dir);
    let warm_run_dir = warm_root.join("runs").join(run.to_string());
    let foreign_run_dir = foreign_warm.join("runs").join(run.to_string());
    for d in [&node_dir, &warm_run_dir, &foreign_run_dir] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(warm_root.join("node"), node_id.as_bytes()).unwrap();
    fs::write(warm_run_dir.join("layer.tmp"), vec![3u8; 256]).unwrap();
    fs::write(foreign_warm.join("node"), "different-node-id").unwrap();
    fs::write(foreign_run_dir.join("keep.tmp"), vec![4u8; 128]).unwrap();

    let canon_warm = fs::canonicalize(&warm_root).unwrap();
    fs::write(
        node_dir.join("warm-root.json"),
        serde_json::to_vec(&canon_warm).unwrap(),
    )
    .unwrap();

    let owner = Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id)
        .with_claim_generation(1);
    let ledger = Ledger::in_folder(&node_dir);
    ledger
        .record(
            ObjectKind::TempDir,
            warm_run_dir.to_string_lossy().into_owned(),
            &owner,
        )
        .unwrap();
    ledger
        .record(
            ObjectKind::TempDir,
            foreign_run_dir.to_string_lossy().into_owned(),
            &owner,
        )
        .unwrap();
    ledger
        .record_process(
            "pid:4004",
            &owner,
            ProcessIdentity {
                boot_id: "boot-1".into(),
                pid: 4004,
                start_ticks: 444,
                executable: "/bin/worker".into(),
            },
        )
        .unwrap();

    let table = FakeTable {
        boot_id: "boot-1".into(),
        entries: Mutex::new(std::collections::HashMap::new()),
        alive_groups: Mutex::new([4004].into_iter().collect()),
        signals: Arc::new(Mutex::new(Vec::new())),
    };

    let first = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::default(),
        &|_, _| false,
        &table,
        now,
    );
    assert!(
        !warm_run_dir.exists(),
        "bound warm-root run dir must be reclaimed"
    );
    assert_eq!(first.reclaimed_bytes, 256);
    assert!(
        foreign_run_dir.join("keep.tmp").is_file(),
        "foreign warm-root run dir must never be deleted"
    );
    assert!(
        first
            .errors
            .iter()
            .any(|e| e.contains("refusing temp dir outside node runs/")),
        "expected refusal error for foreign warm root, got {:?}",
        first.errors
    );
    assert!(first.remaining_ids.contains(&"pid:4004".to_owned()));
    assert!(first.reports.iter().any(|r| {
        r.phase == ResourcePhase::Reclaiming
            && r.cleanup_error
                .as_deref()
                .is_some_and(|e| e.contains("surviving descendants"))
    }));
    assert!(table.signals.lock().unwrap().is_empty());

    // Switch warm-root.json to the unbound foreign root and confirm refusal still holds.
    let canon_foreign = fs::canonicalize(&foreign_warm).unwrap();
    fs::write(
        node_dir.join("warm-root.json"),
        serde_json::to_vec(&canon_foreign).unwrap(),
    )
    .unwrap();
    table.alive_groups.lock().unwrap().remove(&4004);
    let second = sweep_once_with_assignments(
        &node_dir,
        &OciRuntimes::default(),
        &|_, _| false,
        &table,
        now,
    );
    assert!(
        foreign_run_dir.join("keep.tmp").is_file(),
        "unbound warm-root.json target must still be refused"
    );
    assert!(
        !second.remaining_ids.contains(&"pid:4004".to_owned()),
        "process entry must compact once group descendants are gone: {:?}",
        second.remaining_ids
    );
    assert!(
        ledger
            .read_all()
            .unwrap()
            .iter()
            .all(|e| e.id != "pid:4004"),
        "compacted process entry must leave ledger"
    );
    assert!(table.signals.lock().unwrap().is_empty());
}

/// Installs a stand-in runtime as `bin/<name>` and returns the folder with its objects.
fn install_runtime(scratch: &Path, bin: &Path, name: &str) -> PathBuf {
    let state = scratch.join(format!("{name}_state"));
    fs::rename(fake_reclaim_runtime(scratch, &state), bin.join(name)).unwrap();
    state
}

#[tokio::test]
async fn restarted_node_sweeps_docker_and_podman_objects_each_in_its_own_runtime() {
    let h = Harness::with_args("reclaim_two_runtimes", &["--lease", LEASE]).await;
    let (_, token) = h.join("two-runtimes").await;
    let scratch = Scratch::new("reclaim_two_runtimes");
    let bin = lina_node::stand_in(&scratch.0);
    let docker = install_runtime(&scratch.0, &bin, "docker");
    // "docker" can be a link to a program of another name in a folder outside the node's PATH.
    let linked = scratch.0.join("container-cli");
    fs::rename(bin.join("docker"), &linked).unwrap();
    std::os::unix::fs::symlink(&linked, bin.join("docker")).unwrap();
    let podman = install_runtime(&scratch.0, &bin, "podman");
    let node_dir = scratch.0.join("node");
    let (ready, hold) = (scratch.0.join("ready"), scratch.0.join("hold"));
    // The run blocks on this pipe until the test drops its end.
    let made = std::process::Command::new("mkfifo").arg(&hold).status();
    assert!(made.unwrap().success());
    let _held = fs::File::options()
        .read(true)
        .write(true)
        .open(&hold)
        .unwrap();
    let brief = format!(
        r#"docker create --name on-docker alpine:3.20 true
podman create --name on-podman alpine:3.20 true
touch "{ready}"
read -r _ < "{hold}"
"#,
        ready = ready.display(),
        hold = hold.display(),
    );
    let (goal, _, _) = h
        .queue_one(
            "Objects in two runtimes",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: &brief,
                ..Default::default()
            },
        )
        .await;
    let mut runner = Runner::start(&node_dir, &h.core, &token, 1, &bin, &[]);
    eventually("both objects created", async || {
        ready.is_file().then_some(())
    })
    .await;
    assert!(docker.join("on-docker.container").is_file());
    assert!(podman.join("on-podman.container").is_file());
    // Kill first: a live node would see the stop and sweep before it dies.
    runner.kill();
    h.shared(async |tx| goals::goal_stop(tx, goal, "stop").await)
        .await;

    // The node comes back while Podman does not answer.
    fs::write(podman.join("down"), "").unwrap();
    let _runner = Runner::start(&node_dir, &h.core, &token, 1, &bin, &[]);
    let recorded = |name: &str| {
        let entries = Ledger::in_folder(&node_dir).read_all().unwrap();
        entries.iter().any(|e| e.id == name)
    };
    eventually("Docker object settled", async || {
        (!recorded("on-docker")).then_some(())
    })
    .await;
    assert!(!docker.join("on-docker.container").exists());
    assert!(
        recorded("on-podman"),
        "an entry Podman could not confirm must stay in the ledger"
    );

    fs::remove_file(podman.join("down")).unwrap();
    eventually("Podman object settled", async || {
        (!recorded("on-podman")).then_some(())
    })
    .await;
    assert!(
        !podman.join("on-podman.container").exists(),
        "the ledger forgot a container that Podman still has"
    );
}

#[test]
fn sweep_keeps_entries_whose_runtime_cannot_be_asked_or_told() {
    let scratch = Scratch::new("reclaim_unknown_runtime");
    let docker_state = install_runtime(&scratch.0, &scratch.0, "docker");
    let podman_state = install_runtime(&scratch.0, &scratch.0, "podman");
    let node_dir = scratch.0.join("node");
    fs::create_dir_all(&node_dir).unwrap();
    let podman = Runtime::new(scratch.0.join("podman"));
    let runtimes = OciRuntimes {
        in_use: vec![Runtime::new(scratch.0.join("docker")), podman.clone()],
        ..Default::default()
    };
    let node_id = node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let owner = Owner::new(run, Some(Uuid::new_v4()), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);
    let sweep =
        || sweep_once_with_assignments(&node_dir, &runtimes, &|_, _| false, &OsProcessTable, now);
    let left = || {
        let entries = ledger.read_all().unwrap();
        entries.into_iter().map(|e| e.id).collect::<Vec<_>>()
    };

    // An old entry names no runtime. Podman has the run's object, and Docker someone else's
    // under the same name.
    ledger
        .record(ObjectKind::Container, "shared", &owner)
        .unwrap();
    fs::write(
        podman_state.join("shared.container"),
        format!("shared\t{run}\t{}\t{node_id}\t1\n", owner.expires),
    )
    .unwrap();
    fs::write(docker_state.join("shared.container"), "shared\t\t\t\t\n").unwrap();
    // Another entry's runtime is no longer installed.
    let removed = scratch.0.join("removed-podman");
    ledger
        .record_in_runtime(ObjectKind::Volume, "elsewhere", &owner, &removed)
        .unwrap();
    // The runtime of a third is stopped.
    ledger
        .record_in_runtime(ObjectKind::Volume, "stopped", &owner, &podman.binary)
        .unwrap();

    fs::write(podman_state.join("down"), "").unwrap();
    let blind = sweep();
    assert_eq!(left(), ["shared", "elsewhere", "stopped"]);
    assert_eq!(blind.total_removed(), 0, "{blind:?}");
    // Each failed listing names its runtime too, and Docker's listings all succeed.
    let listing_errors = &blind.listing_errors;
    assert_eq!(listing_errors.len(), 8, "{listing_errors:?}");
    for runtime in [&podman.binary, &removed] {
        let named = format!("s: {}: ", runtime.display());
        let count = listing_errors.iter().filter(|e| e.contains(&named)).count();
        assert_eq!(count, 4, "{named}: {listing_errors:?}");
    }
    assert_eq!(blind.errors.len(), 3 + 8, "{:?}", blind.errors);
    for (name, runtime) in [
        ("shared", &podman.binary),
        ("elsewhere", &removed),
        ("stopped", &podman.binary),
    ] {
        let named = format!(" {name}: {}: ", runtime.display());
        assert!(
            blind.errors.iter().any(|e| e.contains(&named)),
            "{named}: {:?}",
            blind.errors
        );
    }

    fs::remove_file(podman_state.join("down")).unwrap();
    let report = sweep();
    assert_eq!(left(), ["elsewhere"]);
    assert_eq!(report.removed_containers, ["shared"]);
    assert_eq!(report.remaining_ids, ["elsewhere"]);
    assert!(!podman_state.join("shared.container").exists());
    assert!(docker_state.join("shared.container").is_file());

    // Installed again, it can answer.
    fs::hard_link(&podman.binary, &removed).unwrap();
    assert!(sweep().errors.is_empty());
    assert!(left().is_empty());
}

/// A run of an earlier node made the same name in both runtimes, and the node now uses only Podman (lina#2344).
#[test]
fn an_old_entry_held_by_two_runtimes_is_removed_from_both() {
    let scratch = Scratch::new("reclaim_two_copies");
    let docker_state = install_runtime(&scratch.0, &scratch.0, "docker");
    let podman_state = install_runtime(&scratch.0, &scratch.0, "podman");
    let node_dir = scratch.0.join("node");
    fs::create_dir_all(&node_dir).unwrap();
    let runtimes = OciRuntimes {
        in_use: vec![Runtime::new(scratch.0.join("podman"))],
        other: vec![Runtime::new(scratch.0.join("docker"))],
        ..Default::default()
    };
    let node_id = node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let owner = Owner::new(run, Some(Uuid::new_v4()), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);
    ledger.record(ObjectKind::Volume, "twin", &owner).unwrap();
    for state in [&docker_state, &podman_state] {
        fs::write(
            state.join("twin.volume"),
            format!("twin\t{run}\t{}\t{node_id}\t1\n", owner.expires),
        )
        .unwrap();
    }

    let report =
        sweep_once_with_assignments(&node_dir, &runtimes, &|_, _| false, &OsProcessTable, now);
    assert_eq!(report.removed_volumes, ["twin", "twin"], "{report:?}");
    assert!(!docker_state.join("twin.volume").exists());
    assert!(!podman_state.join("twin.volume").exists());
    assert!(ledger.read_all().unwrap().is_empty());
}

/// Docker is installed but not running, and Podman holds the object (lina#2344).
#[test]
fn an_old_entry_one_runtime_holds_does_not_wait_for_a_stopped_one() {
    let scratch = Scratch::new("reclaim_stopped_runtime");
    let docker_state = install_runtime(&scratch.0, &scratch.0, "docker");
    let podman_state = install_runtime(&scratch.0, &scratch.0, "podman");
    fs::write(docker_state.join("down"), "").unwrap();
    let node_dir = scratch.0.join("node");
    fs::create_dir_all(&node_dir).unwrap();
    // A host-mode node may have used every installed runtime.
    let runtimes = OciRuntimes {
        in_use: ["docker", "podman"]
            .map(|name| Runtime::new(scratch.0.join(name)))
            .into(),
        records_decide: true,
        ..Default::default()
    };
    let node_id = node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let owner = Owner::new(run, Some(Uuid::new_v4()), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);
    for name in ["held", "gone"] {
        ledger.record(ObjectKind::Volume, name, &owner).unwrap();
    }
    // Only Podman's own listing knows the second one.
    for name in ["held", "unrecorded"] {
        fs::write(
            podman_state.join(format!("{name}.volume")),
            format!("{name}\t{run}\t{}\t{node_id}\t1\n", owner.expires),
        )
        .unwrap();
    }

    let report =
        sweep_once_with_assignments(&node_dir, &runtimes, &|_, _| false, &OsProcessTable, now);
    assert_eq!(report.removed_volumes, ["held", "unrecorded"], "{report:?}");
    assert!(!podman_state.join("held.volume").exists());
    assert!(!podman_state.join("unrecorded.volume").exists());
    assert_eq!(report.listing_errors.len(), 4, "{report:?}");
    let left: Vec<String> = ledger
        .read_all()
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(
        left,
        ["gone"],
        "Docker may still hold what Podman does not have"
    );
}

/// Even a listing makes Podman create its storage in the home of the node's user, so a node whose runs
/// used no container runtime leaves the installed ones alone.
#[tokio::test]
async fn a_node_without_slots_runs_no_container_runtime_its_records_do_not_mean() {
    for installed in [&["podman"][..], &["docker", "podman"]] {
        let name = format!("reclaim_unused_runtime_{}", installed.len());
        let h = Harness::with_args(&name, &["--lease", LEASE]).await;
        let (id, token) = h.join("no-containers").await;
        let scratch = Scratch::new(&name);
        let bin = lina_node::stand_in(&scratch.0);
        for runtime in installed {
            lina_node::install(
                &bin,
                runtime,
                "#!/bin/sh\nmkdir -p \"$HOME/.local/share/containers/storage\"\necho \"$0 $*\" >> \"$HOME/asked\"\n",
            );
        }
        let node_dir = scratch.0.join("node");
        let home = lina_node::home(&node_dir);
        // The node sweeps before its first poll.
        let runner = Runner::start(&node_dir, &h.core, &token, 1, &bin, &[]);
        h.polls(id, 1).await;
        let asked = fs::read_to_string(home.join("asked")).unwrap_or_default();
        assert_eq!(asked, "", "with {installed:?} installed");
        assert!(!home.join(".local").exists());
        drop(runner);

        // An old entry names no runtime, so now each one may hold its object.
        let owner = Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), unix_now() + 3600).unwrap();
        let ledger = Ledger::in_folder(&node_dir);
        ledger.record(ObjectKind::Volume, "old", &owner).unwrap();
        let _runner = Runner::start(&node_dir, &h.core, &token, 1, &bin, &[]);
        h.polls(id, 1).await;
        let asked = fs::read_to_string(home.join("asked")).unwrap();
        for runtime in installed {
            let path = bin.join(runtime);
            assert!(asked.contains(&*path.to_string_lossy()), "{asked}");
        }
    }
}

/// Without slots only the node's records lead to a runtime, so they may not forget one too early.
#[test]
fn a_host_sweep_reaches_every_leftover_its_records_can_still_mean() {
    let scratch = Scratch::new("reclaim_host_ledger");
    let state = install_runtime(&scratch.0, &scratch.0, "podman");
    let podman = Runtime::new(scratch.0.join("podman"));
    let node_dir = scratch.0.join("node");
    fs::create_dir_all(&node_dir).unwrap();
    let runtimes = OciRuntimes {
        in_use: vec![podman.clone()],
        records_decide: true,
        ..Default::default()
    };
    let node_id = node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let now = unix_now();
    let run = Uuid::new_v4();
    let owner = Owner::new(run, Some(Uuid::new_v4()), now + 3600)
        .unwrap()
        .with_node(node_id.clone())
        .with_claim_generation(1);
    let sweep =
        || sweep_once_with_assignments(&node_dir, &runtimes, &|_, _| false, &OsProcessTable, now);
    let image = |file: &str, tag: &str, id: &str| {
        let row = format!("{tag}\t{id}\t{run}\t{}\t{node_id}\t1\n", owner.expires);
        fs::write(state.join(file), row).unwrap();
    };

    let used = node_dir.join(USED_RUNTIMES_FILE);

    // A run built an image twice under one tag. The first one has no name left, and is in use.
    for named in [true, false] {
        if named {
            ledger
                .record_in_runtime(ObjectKind::Image, "demo:1", &owner, &podman.binary)
                .unwrap();
        } else {
            ledger.record(ObjectKind::Image, "demo:1", &owner).unwrap();
        }
        image("demo_1.image", "demo:1", "sha256:second");
        image("first.image", "<none>:<none>", "sha256:first");
        fs::write(state.join("sha256_first.busy"), "").unwrap();
        let report = sweep();
        assert!(!state.join("demo_1.image").exists(), "{report:?}");
        assert_eq!(report.remaining_ids, ["sha256:first"], "{report:?}");
        assert!(ledger.read_all().unwrap().is_empty(), "named: {named}");

        fs::remove_file(state.join("sha256_first.busy")).unwrap();
        let report = sweep();
        assert!(report.errors.is_empty(), "{report:?}");
        assert!(!state.join("first.image").exists(), "named: {named}");
        fs::remove_file(&used).unwrap();
    }

    // The node swept while the creation still ran, so the entry went before its object was there.
    // The other installed runtime, which no run used, would answer with an error.
    let docker_state = install_runtime(&scratch.0, &scratch.0, "docker");
    fs::write(docker_state.join("down"), "").unwrap();
    let both = OciRuntimes {
        in_use: vec![Runtime::new(scratch.0.join("docker")), podman.clone()],
        records_decide: true,
        ..Default::default()
    };
    let sweep_both =
        || sweep_once_with_assignments(&node_dir, &both, &|_, _| false, &OsProcessTable, now);
    for older_node in [false, true] {
        ledger
            .record_in_runtime(ObjectKind::Volume, "late", &owner, &podman.binary)
            .unwrap();
        if older_node {
            // It wrote the entry and kept no names.
            fs::remove_file(&used).unwrap();
        }
        assert!(sweep_both().errors.is_empty());
        assert!(ledger.read_all().unwrap().is_empty());
        let row = format!("late\t{run}\t{}\t{node_id}\t1\n", owner.expires);
        fs::write(state.join("late.volume"), row).unwrap();
        let report = sweep_both();
        assert_eq!(report.removed_volumes, ["late"], "{older_node} {report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
    }

    // A crash cut the line end of the last name off.
    fs::write(&used, "podman").unwrap();
    ledger.remember_runtime(Path::new("docker")).unwrap();
    assert_eq!(ledger.used_runtimes().unwrap(), ["podman", "docker"]);

    // The entry of a live run leads to its runtime too, whose listing finds what no entry names.
    let live = Uuid::new_v4();
    let live_owner = Owner::new(live, Some(Uuid::new_v4()), now + 3600)
        .unwrap()
        .with_node(node_id.clone());
    ledger
        .record_in_runtime(ObjectKind::Volume, "live", &live_owner, &podman.binary)
        .unwrap();
    fs::remove_file(&used).unwrap();
    image("lost.image", "<none>:<none>", "sha256:lost");
    let report = sweep_once_with_assignments(
        &node_dir,
        &runtimes,
        &|run, _| run == live,
        &OsProcessTable,
        now,
    );
    assert_eq!(report.removed_images, ["sha256:lost"], "{report:?}");
    assert_eq!(ledger.read_all().unwrap().len(), 1);

    // A ledger that cannot be read may have named any runtime.
    fs::write(ledger.path(), "not an entry\n").unwrap();
    image("lost.image", "<none>:<none>", "sha256:lost");
    let report = sweep();
    assert_eq!(report.removed_images, ["sha256:lost"], "{report:?}");
}

/// A running program its own user may not inspect, as the engine makes itself: the kernel marks a program whose file
/// cannot be read not dumpable. It leads a process group of its own.
#[cfg(target_os = "linux")]
fn uninspectable(scratch: &Scratch) -> crate::JoinedChild {
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;

    let program = scratch.0.join("sleep");
    // Written by another process, so no program this one starts meanwhile holds the file open for writing.
    let made = Command::new("install")
        .args(["-m", "0111", "/bin/sleep"])
        .arg(&program)
        .status()
        .unwrap();
    assert!(made.success());
    let child = crate::JoinedChild(
        Command::new(&program)
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let hidden = fs::read_link(format!("/proc/{}/exe", child.0.id())).unwrap_err();
    assert_eq!(hidden.kind(), io::ErrorKind::PermissionDenied);
    child
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_the_node_may_not_inspect_is_still_recorded() {
    let mut child = uninspectable(&Scratch::new("reclaim_capture_hidden"));
    let recorded = super::reclaim::capture_process_identity(child.0.id() as i32);
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let recorded = recorded.unwrap();
    assert_eq!(recorded.pid, child.0.id() as i32);
    assert_eq!(recorded.executable, "");
}

#[cfg(target_os = "linux")]
#[test]
fn a_restarted_node_ends_a_leftover_process_it_may_not_inspect_and_no_other_instance() {
    use std::os::unix::process::ExitStatusExt as _;

    let scratch = Scratch::new("reclaim_sweep_hidden");
    let node_dir = scratch.0.join("node");
    fs::create_dir_all(&node_dir).unwrap();
    let ledger = Ledger::in_folder(&node_dir);
    // The link was read before the process closed itself, or it was closed already.
    for executable in ["/opt/engine", ""] {
        let mut child = uninspectable(&scratch);
        let pid = child.0.id() as i32;
        let stat = fs::read(format!("/proc/{pid}/stat")).unwrap();
        let identity = ProcessIdentity {
            boot_id: OsProcessTable.current_boot_id().unwrap(),
            pid,
            start_ticks: super::reclaim::parse_linux_stat_start_ticks(&stat).unwrap(),
            executable: executable.into(),
        };
        let earlier = ProcessIdentity {
            start_ticks: identity.start_ticks - 1,
            ..identity.clone()
        };
        let now = unix_now();
        let owner = Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), now + 3600)
            .unwrap()
            .with_node(node_id_for_folder(&node_dir))
            .with_claim_generation(1);
        let sweep = || {
            let table = &OsProcessTable;
            sweep_once_with_assignments(
                &node_dir,
                &OciRuntimes::default(),
                &|_, _| false,
                table,
                now,
            )
        };

        // An earlier process that had the same number.
        ledger
            .record_process("pid:earlier", &owner, earlier)
            .unwrap();
        let other = sweep();
        let spared = child.0.try_wait().unwrap().is_none();
        ledger
            .record_process(format!("pid:{pid}"), &owner, identity)
            .unwrap();
        let first = sweep();
        if !first.errors.is_empty() {
            child.0.kill().unwrap();
        }
        let ended = child.0.wait().unwrap();
        assert_eq!(first.errors, [""; 0], "recorded as {executable:?}");
        assert_eq!(first.remaining_ids, [format!("pid:{pid}")]);
        assert_eq!(ended.signal(), Some(9));
        assert!(spared && other.remaining_ids.is_empty(), "{other:?}");

        let second = sweep();
        assert!(second.remaining_ids.is_empty(), "{second:?}");
        assert!(ledger.read_all().unwrap().is_empty());
    }
}
