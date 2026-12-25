//! Linux container slot isolation, one-sweep complete reclaim, and host-port-free container preview
//! tests (docs/core/machines.md, docs/core/nodes.md, docs/core/preview.md, lina#1039).

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use lina_core::goals::{self, TaskKind};
use sha2::{Digest as _, Sha256};

use super::lina_node::{self, Runner, Scratch};
use super::owner::{
    CLAIM_GEN_LABEL, EXPIRES_LABEL, GOAL_LABEL, Ledger, NODE_LABEL, ObjectKind, RUN_LABEL, Runtime,
};
use super::slot::{
    FETCH_SOCK_IN_CONTAINER, NODE_BIN_IN_CONTAINER, OUTBOUND_CA_IN_CONTAINER,
    OUTBOUND_SOCK_IN_CONTAINER, container_name, sweep_once, unix_now,
};
use super::upkeep::CLEAN_ONLY;
use super::{Harness, LEASE, TaskOpts, eventually, write_executable};

/// Stand-in OCI runtime that enforces `--label`, records create argv, executes the container's
/// command on `start -a -i`, tracks its PID group, and kills + removes it on `rm -f`.
pub(super) fn fake_container_runtime(dir: &Path, state_dir: &Path, log_file: &Path) -> PathBuf {
    fs::create_dir_all(state_dir).unwrap();
    let bin = dir.join("fake-container-rt");
    let script = format!(
        r#"#!/bin/sh
set -eu
STATE="{state}"
LOG="{log}"
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: fake-container-rt [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  printf 'sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
  exit 0
fi
printf '%s\n' "$*" >> "$LOG"
cmd="${{1:-}}"
shift || true
case "$cmd" in
  create)
    name=""
    run_id=""
    expires="0"
    node_id=""
    claim_gen="0"
    workdir=""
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
            *)
              eval "val=\${{$2:-}}"
              printf '%s=%s\n' "$2" "$val" >> "$env_file"
              ;;
          esac
          shift 2 ;;
        --mount)
          case "$2" in
            *target={fetch_sock}*)
              src="${{2#*source=}}"
              src="${{src%%,*}}"
              printf '%s\n' "$src" > "$STATE/.fetch_sock.$$"
              ;;
            *target={node_bin}*)
              src="${{2#*source=}}"
              src="${{src%%,*}}"
              printf '%s\n' "$src" > "$STATE/.node_bin.$$"
              ;;
            *target={outbound_sock}*)
              src="${{2#*source=}}"
              src="${{src%%,*}}"
              printf '%s\n' "$src" > "$STATE/.outbound_sock.$$"
              ;;
            *target={outbound_ca}*)
              src="${{2#*source=}}"
              src="${{src%%,*}}"
              printf '%s\n' "$src" > "$STATE/.outbound_ca.$$"
              ;;
          esac
          shift 2 ;;
        --memory|--cpus|--user|--group-add|--gpus|--device|--pull|--network|--cap-drop|--security-opt) shift 2 ;;
        --pull=*|--init|--interactive|-i) shift ;;
        --) shift; break ;;
        -*) shift ;;
        *)
          # image argument; remaining args are the container command
          shift
          break
          ;;
      esac
    done
    printf '%s\t%s\t%s\t%s\t%s\n' "$name" "$run_id" "$expires" "$node_id" "$claim_gen" > "$STATE/$name.meta"
    printf '%s\n' "$workdir" > "$STATE/$name.workdir"
    mv "$env_file" "$STATE/$name.env"
    if [ -f "$STATE/.fetch_sock.$$" ]; then
      mv "$STATE/.fetch_sock.$$" "$STATE/$name.fetch_sock"
    fi
    if [ -f "$STATE/.node_bin.$$" ]; then
      mv "$STATE/.node_bin.$$" "$STATE/$name.node_bin"
    fi
    if [ -f "$STATE/.outbound_sock.$$" ]; then
      mv "$STATE/.outbound_sock.$$" "$STATE/$name.outbound_sock"
    fi
    if [ -f "$STATE/.outbound_ca.$$" ]; then
      mv "$STATE/.outbound_ca.$$" "$STATE/$name.outbound_ca"
    fi
    : > "$STATE/$name.cmd"
    for c in "$@"; do
      printf '%s\n' "$c" >> "$STATE/$name.cmd"
    done
    ;;
  start)
    name=""
    for a in "$@"; do
      case "$a" in
        -*) ;;
        *) name="$a" ;;
      esac
    done
    workdir=$(cat "$STATE/$name.workdir")
    printf '%s\n' "$$" > "$STATE/$name.pid"
    cd "$workdir"
    outbound_ca_src=""
    if [ -f "$STATE/$name.outbound_ca" ]; then
      outbound_ca_src=$(cat "$STATE/$name.outbound_ca")
    fi
    while IFS= read -r kv; do
      [ -n "$kv" ] || continue
      k=${{kv%%=*}}
      v=${{kv#*=}}
      if [ -n "$outbound_ca_src" ] && [ "$v" = "{outbound_ca}" ]; then
        v="$outbound_ca_src"
      fi
      export "$k=$v"
    done < "$STATE/$name.env"
    if [ -f "$STATE/$name.fetch_sock" ]; then
      LINA_FETCH_SOCKET=$(cat "$STATE/$name.fetch_sock")
      export LINA_FETCH_SOCKET
    fi
    node_bin_src=""
    if [ -f "$STATE/$name.node_bin" ]; then
      node_bin_src=$(cat "$STATE/$name.node_bin")
    fi
    outbound_sock_src=""
    if [ -f "$STATE/$name.outbound_sock" ]; then
      outbound_sock_src=$(cat "$STATE/$name.outbound_sock")
    fi
    set --
    while IFS= read -r arg; do
      if [ "$arg" = /sys/fs/cgroup ]; then
        arg="$STATE/cgroup"
      elif [ -n "$node_bin_src" ] && [ "$arg" = "{node_bin}" ]; then
        arg="$node_bin_src"
      elif [ -n "$outbound_sock_src" ] && [ "$arg" = "{outbound_sock}" ]; then
        arg="$outbound_sock_src"
      elif [ -f "$STATE/image/${{arg##*/}}" ]; then
        # A program of the image itself, whatever the host has under its name.
        arg="$STATE/image/${{arg##*/}}"
      fi
      set -- "$@" "$arg"
    done < "$STATE/$name.cmd"
    exec "$@"
    ;;
  exec)
    if [ "${{1:-}}" = "-i" ]; then
      shift
    fi
    name="$1"
    shift
    if [ ! -f "$STATE/$name.meta" ]; then
      exit 1
    fi
    exec "$@"
    ;;
  ps)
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
    for f in "$STATE"/*.meta; do
      [ -f "$f" ] || continue
      if [ -n "$want_node" ]; then
        row_node=$(awk -F '\t' '{{print $4}}' "$f")
        [ "$row_node" = "$want_node" ] || continue
      fi
      cat "$f"
    done
    ;;
  rm)
    [ "${{1:-}}" = "-f" ] && shift
    name="$1"
    if [ -f "$STATE/$name.pid" ]; then
      pid=$(cat "$STATE/$name.pid")
      pkill -9 -P "$pid" 2>/dev/null || true
      kill -9 "$pid" 2>/dev/null || true
    fi
    rm -f "$STATE/$name.meta" "$STATE/$name.workdir" "$STATE/$name.env" "$STATE/$name.cmd" "$STATE/$name.pid" "$STATE/$name.fetch_sock" "$STATE/$name.node_bin" "$STATE/$name.outbound_sock" "$STATE/$name.outbound_ca"
    ;;
  volume|network)
    exit 0
    ;;
esac
"#,
        state = state_dir.display(),
        log = log_file.display(),
        run_lbl = RUN_LABEL,
        exp_lbl = EXPIRES_LABEL,
        node_lbl = NODE_LABEL,
        gen_lbl = CLAIM_GEN_LABEL,
        fetch_sock = FETCH_SOCK_IN_CONTAINER,
        node_bin = NODE_BIN_IN_CONTAINER,
        outbound_sock = OUTBOUND_SOCK_IN_CONTAINER,
        outbound_ca = OUTBOUND_CA_IN_CONTAINER,
    );
    write_executable(&bin, &script);
    bin
}

#[tokio::test]
async fn container_slot_enforces_labels_limits_and_reclaims_after_normal_exit_and_stop() {
    let h = Harness::with_args("slot_contract", &["--lease", LEASE]).await;
    let scratch = Scratch::new("slot_contract_rt");
    let state_dir = scratch.0.join("rt_state");
    let log_file = scratch.0.join("rt.log");
    let rt_bin = fake_container_runtime(&scratch.0, &state_dir, &log_file);
    let rt_str = rt_bin.to_string_lossy().into_owned();

    let (_, token) = h.join("slot-box").await;
    let _runner = h.runner(
        "slot-node",
        &token,
        1,
        &[
            "--container-image",
            "lina-slot:test",
            "--container-runtime",
            &rt_str,
            "--slot-memory",
            "4096",
            "--slot-cpus",
            "2",
        ],
    );

    // 1. Normal exit: container gets owner labels, memory/CPU limits, no host port flags, and is removed.
    let (goal1, _, run1) = h
        .queue_one(
            "Container normal exit",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: "echo ok > notes.md\nprintf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md",
                ..Default::default()
            },
        )
        .await;
    let (cause, exit_code, result, _) = h.reaches(run1, "proven").await;
    assert_eq!(cause, "exit");
    assert_eq!(exit_code, Some(0));
    assert!(result.as_deref().unwrap_or_default().contains("Done."));

    let node_dir = h.dir("slot-node");
    let c1 = container_name(run1.0);
    eventually(
        "container and temp dir must be reclaimed after normal exit",
        async || {
            let meta_gone = !state_dir.join(format!("{c1}.meta")).exists();
            let temp_gone = !node_dir.join("runs").join(run1.0.to_string()).exists();
            (meta_gone && temp_gone).then_some(())
        },
    )
    .await;

    let log = fs::read_to_string(&log_file).unwrap();
    let create_line = log
        .lines()
        .find(|l| l.starts_with("create ") && l.contains(&c1))
        .expect("create invocation recorded");
    assert!(create_line.contains("--init"), "{create_line}");
    assert!(create_line.contains("--network none"), "{create_line}");
    assert!(create_line.contains("--memory 4096m"), "{create_line}");
    assert!(create_line.contains("--cpus 2"), "{create_line}");
    assert!(
        create_line.contains(&format!("--label {RUN_LABEL}={}", run1.0)),
        "{create_line}"
    );
    assert!(
        create_line.contains(&format!("--label {GOAL_LABEL}={}", goal1.0)),
        "{create_line}"
    );
    assert!(
        create_line.contains(&format!("--label {EXPIRES_LABEL}=")),
        "{create_line}"
    );
    assert!(
        create_line.contains(&format!("--label {NODE_LABEL}=")),
        "{create_line}"
    );
    let container_opts = create_line
        .split("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        .next()
        .unwrap_or(create_line);
    assert!(
        !container_opts.contains(" -p ")
            && !container_opts.contains("--publish")
            && !container_opts.contains(" -P "),
        "container slot must not publish host ports: {container_opts}"
    );

    // 2. Stop interruption: stopping the goal removes the container and temp dir in one sweep.
    let (goal2, _, run2) = h
        .queue_one(
            "Container stop",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "sleep 60",
                ..Default::default()
            },
        )
        .await;
    let c2 = container_name(run2.0);
    eventually("second container started", async || {
        state_dir.join(format!("{c2}.meta")).exists().then_some(())
    })
    .await;
    h.shared(async |tx| goals::goal_stop(tx, goal2, "test stop").await)
        .await;
    eventually("container and temp dir reclaimed after stop", async || {
        let meta_gone = !state_dir.join(format!("{c2}.meta")).exists();
        let temp_gone = !node_dir.join("runs").join(run2.0.to_string()).exists();
        (meta_gone && temp_gone).then_some(())
    })
    .await;
}

#[tokio::test]
async fn container_slot_reclaims_after_node_sigkill_in_one_sweep() {
    let h = Harness::with_args("slot_kill", &["--lease", LEASE]).await;
    let scratch = Scratch::new("slot_kill_rt");
    let state_dir = scratch.0.join("rt_state");
    let log_file = scratch.0.join("rt.log");
    let rt_bin = fake_container_runtime(&scratch.0, &state_dir, &log_file);
    let rt_str = rt_bin.to_string_lossy().into_owned();

    let node_dir = h.dir("kill-node");
    let (_, token) = h.join("kill-box").await;
    let bin = lina_node::stand_in(&scratch.0);
    let mut runner = Runner::start(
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
            "--slot-memory",
            "2048",
            "--slot-cpus",
            "1",
        ],
    );

    let (_, _, run) = h
        .queue_one(
            "Node SIGKILL reclaim",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: "sleep 60",
                ..Default::default()
            },
        )
        .await;
    let cname = container_name(run.0);
    eventually("container running before node SIGKILL", async || {
        state_dir
            .join(format!("{cname}.pid"))
            .exists()
            .then_some(())
    })
    .await;

    // Force-kill lina-node while the container is running.
    runner.kill();

    assert!(
        state_dir.join(format!("{cname}.meta")).exists(),
        "container survives node SIGKILL until sweep"
    );
    assert!(
        node_dir.join("runs").join(run.0.to_string()).exists(),
        "per-run temp dir survives node SIGKILL until sweep"
    );
    let ledger = Ledger::in_folder(&node_dir);
    assert!(
        ledger
            .read_all()
            .unwrap()
            .iter()
            .any(|e| e.kind == ObjectKind::Container && e.id == cname),
        "ledger holds container entry across node SIGKILL"
    );

    // One sweep reclaims everything cleanly.
    let runtime = Runtime::new(&rt_bin);
    let report = sweep_once(&node_dir, Some(&runtime), &HashSet::new(), unix_now());
    assert!(
        report.errors.is_empty(),
        "sweep errors: {:?}",
        report.errors
    );
    assert!(report.removed_containers.contains(&cname));
    assert!(!state_dir.join(format!("{cname}.meta")).exists());
    assert!(!node_dir.join("runs").join(run.0.to_string()).exists());
    assert!(ledger.read_all().unwrap().is_empty());
}

#[test]
fn fake_container_runtime_preserves_claim_generation_across_sweep() {
    let scratch = Scratch::new("slot_claim_gen");
    let node_dir = scratch.0.join("node");
    let state_dir = scratch.0.join("rt_state");
    let log_file = scratch.0.join("rt.log");
    fs::create_dir_all(&node_dir).unwrap();
    let rt_bin = fake_container_runtime(&scratch.0, &state_dir, &log_file);
    let runtime = Runtime::new(&rt_bin);
    let node_id = super::owner::node_id_for_folder(&node_dir);
    let ledger = Ledger::in_folder(&node_dir);
    let run = uuid::Uuid::new_v4();
    let goal = uuid::Uuid::new_v4();
    let now = unix_now();
    let owner = super::owner::Owner::new(run, Some(goal), now + 3600)
        .unwrap()
        .with_node(node_id)
        .with_claim_generation(1);
    let cname = container_name(run);
    runtime
        .create_object(
            &ledger,
            &owner,
            &super::owner::ObjectSpec::Container {
                name: cname.clone(),
                op: super::owner::ContainerOp::Create,
                args: vec!["lina-slot:test".into(), "true".into()],
            },
        )
        .unwrap();
    // Match Runner::poll's assignment check (services/node/src/main.rs): an active gen-1
    // assignment must not be treated as a legacy gen-0 container by sweep.
    let report = super::slot::sweep_once_with_assignments(
        &node_dir,
        &super::slot::OciRuntimes::only(&runtime),
        &|r, g| r == run && g == 1,
        &super::reclaim::OsProcessTable,
        now,
    );
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert!(
        report.removed_containers.is_empty(),
        "active gen-1 container was swept: {:?}",
        report.removed_containers
    );
    assert!(state_dir.join(format!("{cname}.meta")).is_file());
}

/// The image's own copy of the pinned stand-in: its version is a file, and its first run leaves another version behind
/// and stops at a usage limit that is already over.
const IMAGE_AGENT: &str = r#"#!/bin/sh
state=$(dirname "$0")/..
[ "$1" = --version ] && exec cat "$state/image-version"
cat > /dev/null
echo ran >> "$state/ran"
[ "$(wc -l < "$state/ran")" -eq 1 ] || exit 0
echo 'pinned-stand-in 0.9.0' > "$state/image-version"
echo 'usage limit reached. Your limit resets at 2020-01-01T00:00:00Z'
exit 1
"#;

/// A node of container slots whose own pinned stand-in is at its pin, and whose image holds [`IMAGE_AGENT`].
struct ImageAgent {
    h: Harness,
    machine: lina_core::nodes::MachineId,
    state: PathBuf,
    _scratch: Scratch,
    _runner: Runner,
}

impl ImageAgent {
    async fn start(name: &str) -> Self {
        let h = Harness::with_args(name, &["--lease", "30"]).await;
        let scratch = Scratch::new(&format!("{name}_rt"));
        let state = scratch.0.join("rt_state");
        let runtime = fake_container_runtime(&scratch.0, &state, &scratch.0.join("rt.log"));
        let (image, bin) = (state.join("image"), scratch.0.join("bin"));
        for dir in [&image, &bin] {
            fs::create_dir_all(dir).unwrap();
        }
        lina_node::install(&image, "lina-pinned-stand-in", IMAGE_AGENT);
        lina_node::install(&bin, "lina-pinned-stand-in", CLEAN_ONLY);
        let (machine, token) = h.join("image-box").await;
        let runner = Runner::start_with_agents(
            &h.dir("image-node"),
            lina_node::base(&h.core),
            &token,
            &bin,
            &[
                "--container-image",
                "lina-slot:test",
                "--container-runtime",
                runtime.to_str().unwrap(),
            ],
            &["pinned-stand-in"],
            &[],
        );
        Self {
            h,
            machine,
            state,
            _scratch: scratch,
            _runner: runner,
        }
    }

    /// The cause a run ends with, once two more polls have not taken it up again.
    async fn refused(&self) -> String {
        let opts = TaskOpts {
            tool: Some("pinned-stand-in"),
            ..Default::default()
        };
        let (_, _, run) = self.h.queue_one("Image agent", opts).await;
        let (cause, ..) = self.h.reaches(run, "unverified").await;
        self.h.polls(self.machine, 2).await;
        assert_eq!(self.h.run_state(run).await, "unverified");
        cause
    }

    fn runs(&self) -> usize {
        fs::read_to_string(self.state.join("ran")).map_or(0, |t| t.lines().count())
    }
}

/// lina#2036: the program a run gets is the image's, so its version counts and not the one of the node's own program.
#[tokio::test]
async fn an_image_program_at_another_or_an_unknown_version_does_not_start() {
    let agent = ImageAgent::start("image_agent_version").await;
    fs::write(agent.state.join("image-version"), "pinned-stand-in 0.9.0\n").unwrap();
    assert_eq!(
        agent.refused().await,
        "pinned-stand-in: installed pinned-stand-in 0.9.0, pinned pinned-stand-in 1.0.0"
    );
    fs::remove_file(agent.state.join("image-version")).unwrap();
    assert_eq!(
        agent.refused().await,
        "pinned-stand-in: installed version unknown, pinned pinned-stand-in 1.0.0"
    );
    assert_eq!(agent.runs(), 0);
}

/// lina#2036: a resumed run reads the version again, so a program that changed while the run waited does not go on.
#[tokio::test]
async fn a_version_that_changes_between_start_and_resume_ends_the_run() {
    let agent = ImageAgent::start("image_agent_resume").await;
    fs::write(agent.state.join("image-version"), "pinned-stand-in 1.0.0\n").unwrap();
    assert_eq!(
        agent.refused().await,
        "pinned-stand-in: installed pinned-stand-in 0.9.0, pinned pinned-stand-in 1.0.0"
    );
    assert_eq!(
        agent.runs(),
        1,
        "the run started at its pin and did not resume"
    );
}

/// The script of a run that copies its answers file, named by the last line of its brief, into notes.md.
const READ_ANSWERS: &str = "f=$(tail -n 1 ../brief.md | sed 's/^Answers file: //')\n\
    cat \"$f\" > notes.md\n\
    printf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md\n";

#[tokio::test]
async fn a_runs_answers_folder_is_mounted_read_only_in_its_own_container_and_the_brief_names_its_file()
 {
    let h = Harness::with_args("slot_answers", &["--lease", LEASE]).await;
    let scratch = Scratch::new("slot_answers_rt");
    let state_dir = scratch.0.join("rt_state");
    let log_file = scratch.0.join("rt.log");
    let rt_bin = fake_container_runtime(&scratch.0, &state_dir, &log_file);
    let rt_str = rt_bin.to_string_lossy().into_owned();
    let (_, token) = h.join("slot-answers-box").await;
    let flags = [
        "--container-image",
        "lina-slot:test",
        "--container-runtime",
        &rt_str,
    ];
    let _runner = h.runner("slot-answers-node", &token, 1, &flags);
    let node_dir = h.dir("slot-answers-node");

    let mut runs = Vec::new();
    for title in ["Read answers one", "Read answers two"] {
        let opts = TaskOpts {
            kind: TaskKind::Other { doer: None },
            done_when: r#"{"nonempty_files": ["notes.md"]}"#,
            brief: READ_ANSWERS,
            ..Default::default()
        };
        let (_, task, run) = h.queue_one(title, opts).await;
        wait_proven(&h, &node_dir, run, task).await;
        runs.push((task, run));
    }

    let runs_dir = fs::canonicalize(node_dir.join("runs")).unwrap();
    let log = fs::read_to_string(&log_file).unwrap();
    for (i, (task, run)) in runs.iter().enumerate() {
        let answers = runs_dir.join(run.0.to_string()).join("answers");
        let brief =
            fs::read_to_string(node_dir.join(format!("tasks/{}/brief.md", task.0))).unwrap();
        let named = format!("\n\nAnswers file: {}", answers.join("answers.md").display());
        assert!(brief.ends_with(&named), "{brief}");
        let notes = node_dir.join(format!("tasks/{}/work/notes.md", task.0));
        let read = fs::read_to_string(notes).unwrap();
        assert!(read.contains("has not answered anything"), "{read}");

        let create_line = log
            .lines()
            .find(|l| l.starts_with("create ") && l.contains(&container_name(run.0)))
            .expect("create invocation recorded");
        let own = format!(
            "type=bind,source={0},target={0},readonly",
            answers.display()
        );
        assert!(create_line.contains(&own), "{create_line}");
        let other = runs[1 - i].1;
        assert!(!create_line.contains(&other.0.to_string()), "{create_line}");
    }
}

/// An old work folder with unsaved files is kept in `kept-work` of its task folder. The container of an external tool
/// gets the whole task folder, so an empty folder covers that one, whether there are old files or not.
#[tokio::test]
async fn an_external_tools_container_gets_an_empty_folder_over_the_old_files_of_its_task() {
    let h = Harness::with_args("slot_kept", &["--lease", LEASE]).await;
    let scratch = Scratch::new("slot_kept_rt");
    let log_file = scratch.0.join("rt.log");
    let rt_bin = fake_container_runtime(&scratch.0, &scratch.0.join("rt_state"), &log_file);
    let rt_str = rt_bin.to_string_lossy().into_owned();
    let (_, token) = h.join("slot-kept-box").await;
    let flags = [
        "--container-image",
        "lina-slot:test",
        "--container-runtime",
        &rt_str,
    ];
    let _runner = h.runner("slot-kept-node", &token, 1, &flags);
    let node_dir = h.dir("slot-kept-node");
    let opts = TaskOpts {
        kind: TaskKind::Other { doer: None },
        done_when: r#"{"nonempty_files": ["notes.md"]}"#,
        brief: READ_ANSWERS,
        ..Default::default()
    };
    let (_, task, run) = h.queue_one("Cover old files", opts).await;
    wait_proven(&h, &node_dir, run, task).await;

    let task = fs::canonicalize(node_dir.join(format!("tasks/{}", task.0))).unwrap();
    let log = fs::read_to_string(&log_file).unwrap();
    let create_line = log
        .lines()
        .find(|l| l.starts_with("create ") && l.contains(&container_name(run.0)))
        .expect("create invocation recorded");
    let mounts: Vec<&str> = create_line
        .split(' ')
        .filter(|part| part.starts_with("type=bind,"))
        .collect();
    let own = format!("type=bind,source={0},target={0}", task.display());
    let own = mounts
        .iter()
        .position(|mount| *mount == own)
        .expect("the task folder is mounted");
    let target = format!(",target={}/kept-work,readonly", task.display());
    let cover = mounts
        .iter()
        .position(|mount| mount.ends_with(&target))
        .unwrap_or_else(|| panic!("nothing covers the old files: {mounts:?}"));
    assert!(own < cover, "{mounts:?}");
    let runs = fs::canonicalize(node_dir.join("runs")).unwrap();
    let runs = format!(
        "type=bind,source={}/",
        runs.join(run.0.to_string()).display()
    );
    assert!(mounts[cover].starts_with(&runs), "{mounts:?}");
    assert_eq!(fs::read_dir(task.join("kept-work")).unwrap().count(), 0);
}

async fn wait_proven(
    h: &Harness,
    node_dir: &Path,
    run: goals::RunId,
    task: goals::TaskId,
) -> (String, Option<i32>, Option<String>, Option<String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let (now, cause, exit_code, result, head) = super::run_info(&h.store, run).await;
        if now == "proven" {
            return (cause, exit_code, result, head);
        }
        if matches!(now.as_str(), "unverified" | "rejected" | "stopped")
            || std::time::Instant::now() >= deadline
        {
            let log = fs::read_to_string(node_dir.join(format!("tasks/{}/log.txt", task.0)))
                .unwrap_or_else(|e| format!("<missing log.txt: {e}>"));
            panic!(
                "run {} did not reach proven: state={now} cause={cause:?} exit_code={exit_code:?} result={result:?}\n--- tasks/{}/log.txt ---\n{log}",
                run.0, task.0
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn container_slot_fetches_uncached_large_file_via_host_for_external_and_engine() {
    let scratch = Scratch::new("slot_large_fetch_rt");
    let home = scratch.0.join("lina_home");
    let payload_ext = b"external-tool container large file payload ".repeat(256);
    let payload_eng = b"lina-engine container large file payload ".repeat(256);
    let sha_ext = base16ct::lower::encode_string(&Sha256::digest(&payload_ext));
    let sha_eng = base16ct::lower::encode_string(&Sha256::digest(&payload_eng));
    fs::create_dir_all(home.join("large-files/files")).unwrap();
    fs::write(home.join("large-files/files").join(&sha_ext), &payload_ext).unwrap();
    fs::write(home.join("large-files/files").join(&sha_eng), &payload_eng).unwrap();

    let home_str = home.to_string_lossy().into_owned();
    let h = Harness::start("slot_large_fetch", |d, m| {
        super::server::Core::launch(d, m, &[("LINA_HOME", &home_str)], &["--lease", LEASE])
    })
    .await;
    let runner_bin = crate::support::sibling_bin("lina-node");
    let runner_bin = runner_bin.display();
    let engine_script = format!(
        r#"#!/bin/sh
set -eu
case "${{1:-}}" in
  --version) echo "lina-agent-runtime/test"; exit 0 ;;
  lina) ;;
  *) exit 1 ;;
esac
echo '{{"type":"hello","version":1,"build":"test"}}'
if ! read -r _open; then
  exit 0
fi
if ! read -r _say; then
  exit 0
fi
mkdir -p clips
printf 'lina-large-file 1\nsha256 {sha_eng}\nsize {len_eng}\n' > clips/engine.bin
"{runner_bin}" fetch --disk 50 clips/engine.bin
cp large/clips/engine.bin fetched_engine.bin
printf 'result: done\nstands: fetched\nnext: none\nartifacts: fetched_engine.bin\n\nFetched in engine container.\n' > RESULT.md
echo '{{"type":"settled","says":1,"outcome":"completed"}}'
read -r _close || exit 0
"#,
        len_eng = payload_eng.len(),
    );
    h.install("lina-agent-runtime", &engine_script);

    let state_dir = scratch.0.join("rt_state");
    let log_file = scratch.0.join("rt.log");
    let rt_bin = fake_container_runtime(&scratch.0, &state_dir, &log_file);
    let rt_str = rt_bin.to_string_lossy().into_owned();

    let (_, token) = h.join("slot-fetch-box").await;
    let _runner = h.runner(
        "slot-fetch-node",
        &token,
        1,
        &[
            "--container-image",
            "lina-slot:test",
            "--container-runtime",
            &rt_str,
            "--slot-memory",
            "4096",
            "--slot-cpus",
            "2",
        ],
    );

    let ext_brief = format!(
        "mkdir -p clips\n\
         printf 'lina-large-file 1\\nsha256 {sha_ext}\\nsize {}\\n' > clips/ext.bin\n\
         \"{runner_bin}\" fetch --disk 50 clips/ext.bin\n\
         cp large/clips/ext.bin fetched_ext.bin\n\
         printf 'result: done\\nstands: fetched\\nnext: none\\nartifacts: fetched_ext.bin\\n\\nFetched in external container.\\n' > RESULT.md\n",
        payload_ext.len(),
    );
    let (_, task_ext, run_ext) = h
        .queue_one(
            "External container fetch",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["fetched_ext.bin"]}"#,
                tool: Some("claude"),
                brief: &ext_brief,
                ..Default::default()
            },
        )
        .await;
    let node_dir = h.dir("slot-fetch-node");
    let (cause, exit_code, _, _) = wait_proven(&h, &node_dir, run_ext, task_ext).await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));

    let (_, task_eng, run_eng) = h
        .queue_one(
            "Engine container fetch",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["fetched_engine.bin"]}"#,
                tool: Some("lina-engine"),
                brief: "Fetch clips/engine.bin inside lina-engine container.",
                ..Default::default()
            },
        )
        .await;
    let (cause, exit_code, _, _) = wait_proven(&h, &node_dir, run_eng, task_eng).await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));

    let ext_work = node_dir.join(format!("tasks/{}/work", task_ext.0));
    let eng_work = node_dir.join(format!("tasks/{}/work", task_eng.0));
    assert_eq!(
        fs::read(ext_work.join("fetched_ext.bin")).unwrap(),
        payload_ext
    );
    assert_eq!(
        fs::read(eng_work.join("fetched_engine.bin")).unwrap(),
        payload_eng
    );

    let files_dir = fs::canonicalize(node_dir.join("files")).unwrap();
    for (sha, payload) in [(&sha_ext, &payload_ext), (&sha_eng, &payload_eng)] {
        let cached = files_dir.join(sha);
        assert_eq!(fs::read(&cached).unwrap(), *payload);
        assert_eq!(
            fs::metadata(&cached).unwrap().permissions().mode() & 0o777,
            0o444
        );
    }

    for task in [task_ext, task_eng] {
        let brief =
            fs::read_to_string(node_dir.join(format!("tasks/{}/brief.md", task.0))).unwrap();
        assert!(
            brief.contains(&format!("{NODE_BIN_IN_CONTAINER} fetch --disk 50")),
            "{brief}"
        );
    }

    let log = fs::read_to_string(&log_file).unwrap();
    let files_mount = format!(
        "type=bind,source={},target={},readonly",
        files_dir.display(),
        files_dir.display()
    );
    for run in [run_ext, run_eng] {
        let cname = container_name(run.0);
        let create_line = log
            .lines()
            .find(|l| l.starts_with("create ") && l.contains(&cname))
            .expect("create invocation recorded");
        assert!(!create_line.contains("state.json"), "{create_line}");
        assert!(create_line.contains(&files_mount), "{create_line}");
        assert!(
            create_line.contains(&format!("target={FETCH_SOCK_IN_CONTAINER}")),
            "{create_line}"
        );
        assert!(
            create_line.contains(&format!("-e LINA_FETCH_SOCKET={FETCH_SOCK_IN_CONTAINER}")),
            "{create_line}"
        );
        assert!(create_line.contains("-e LINA_FETCH_TOKEN"), "{create_line}");
        assert!(
            !create_line.contains("-e LINA_FETCH_TOKEN="),
            "{create_line}"
        );
    }
}

/// The code kernel (lina#2002) is held by the run's container, so a run without one gets no kernel. An engine script
/// keeps the `open` frame it was sent.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn only_a_run_in_a_container_slot_opens_with_a_code_kernel_of_half_the_slots_memory() {
    use serde_json::{Value, json};

    let h = Harness::with_args("slot_kernel", &["--lease", LEASE]).await;
    h.install(
        "lina-agent-runtime",
        r#"#!/bin/sh
case "${1:-}" in
  --version) echo "lina-agent-runtime/test"; exit 0 ;;
  lina) ;;
  *) exit 1 ;;
esac
echo '{"type":"hello","version":1,"build":"test"}'
read -r open || exit 0
read -r _say || exit 0
printf '%s\n' "$open" > open.json
printf 'result: done\nstands: opened\nnext: none\nartifacts: open.json\n\nOpened.\n' > RESULT.md
echo '{"type":"settled","says":1,"outcome":"completed"}'
read -r _close || exit 0
"#,
    );
    let scratch = Scratch::new("slot_kernel_rt");
    let rt_bin = fake_container_runtime(
        &scratch.0,
        &scratch.0.join("rt_state"),
        &scratch.0.join("rt.log"),
    );
    let rt_str = rt_bin.to_string_lossy().into_owned();
    let slot = [
        "--container-image",
        "lina-slot:test",
        "--container-runtime",
        &rt_str,
        "--slot-memory",
        "4096",
    ];
    let kernel = json!({"memory_mib": 2048, "cpu_seconds": 14400, "detach_ms": 30000});
    for (name, flags, expected) in [
        ("kernel-slot", &slot[..], Some(&kernel)),
        ("kernel-device", &[][..], None),
    ] {
        let (_, token) = h.join(name).await;
        let _runner = h.runner(name, &token, 1, flags);
        let opts = TaskOpts {
            kind: TaskKind::Other { doer: None },
            done_when: r#"{"nonempty_files": ["open.json"]}"#,
            tool: Some("lina-engine"),
            ..Default::default()
        };
        let (_, task, run) = h.queue_one(name, opts).await;
        wait_proven(&h, &h.dir(name), run, task).await;
        let open = fs::read_to_string(h.task_dir(name, task).join("work/open.json")).unwrap();
        let open: Value = serde_json::from_str(&open).unwrap();
        assert_eq!(open.get("code_kernel"), expected, "{name}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn container_slot_passes_amd_rocm_devices_and_env_while_preserving_nvidia() {
    use lina_core::goals::Needs;
    use lina_core::nodes::GpuVendor;
    use serde_json::Value;

    let h = Harness::with_args("slot_gpu_vendors", &["--lease", LEASE]).await;
    let scratch = Scratch::new("slot_gpu_vendors_rt");
    let state_dir = scratch.0.join("rt_state");
    let log_file = scratch.0.join("rt.log");
    let rt_bin = fake_container_runtime(&scratch.0, &state_dir, &log_file);
    let rt_str = rt_bin.to_string_lossy().into_owned();

    let (id, token) = h.join("slot-gpu-box").await;
    h.install("nvidia-smi", "#!/bin/sh\necho '0, 24000'\n");
    h.install(
        "amd-smi",
        "#!/bin/sh\nprintf '%s' '{\"gpu_data\":[{\"gpu\":0,\"vram\":{\"size\":{\"value\":16000,\"unit\":\"MB\"}}},{\"gpu\":1,\"vram\":{\"size\":{\"value\":32000,\"unit\":\"MB\"}}}]}'\n",
    );
    let _runner = h.runner(
        "slot-gpu-node",
        &token,
        3,
        &[
            "--container-image",
            "lina-slot:test",
            "--container-runtime",
            &rt_str,
            "--slot-memory",
            "4096",
            "--slot-cpus",
            "2",
        ],
    );

    eventually(
        "mixed-vendor GPUs not reported in container mode",
        async || {
            h.shared(async |tx| {
                let r = tx
                    .query_one(
                        "SELECT (facts->'gpus')::text FROM public.nodes WHERE node_id = $1",
                        &[&id.0],
                    )
                    .await?;
                Ok(r.get::<_, Option<String>>(0)
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok()))
            })
            .await
            .filter(|v| v.as_array().is_some_and(|a| a.len() == 3))
        },
    )
    .await;

    let amd_out = h.bin.join("slot-amd1-env");
    let nv_out = h.bin.join("slot-nv0-env");
    let (_, _, amd_run) = h
        .queue_one(
            "slot-amd-job",
            TaskOpts {
                title: "slot-amd-job",
                purpose: "slot-amd-job",
                done_when: "done",
                brief: &format!(
                    "printf 'cuda=%s rocr=%s hip=%s\\n' \"$CUDA_VISIBLE_DEVICES\" \"$ROCR_VISIBLE_DEVICES\" \"$HIP_VISIBLE_DEVICES\" > {}",
                    amd_out.display()
                ),
                tool: Some("claude"),
                needs: Needs {
                    gpu_memory: Some(20000),
                    gpu_vendor: Some(GpuVendor::Amd),
                    ..Needs::NONE
                },
                ..Default::default()
            },
        )
        .await;
    let (_, _, nv_run) = h
        .queue_one(
            "slot-nv-job",
            TaskOpts {
                title: "slot-nv-job",
                purpose: "slot-nv-job",
                done_when: "done",
                brief: &format!(
                    "printf 'order=%s cuda=%s rocr=%s hip=%s\\n' \"$CUDA_DEVICE_ORDER\" \"$CUDA_VISIBLE_DEVICES\" \"$ROCR_VISIBLE_DEVICES\" \"$HIP_VISIBLE_DEVICES\" > {}",
                    nv_out.display()
                ),
                tool: Some("claude"),
                needs: Needs {
                    gpu_memory: Some(8000),
                    gpu_vendor: Some(GpuVendor::Nvidia),
                    ..Needs::NONE
                },
                ..Default::default()
            },
        )
        .await;

    let amd_env = eventually("AMD container run did not write env", async || {
        fs::read_to_string(&amd_out)
            .ok()
            .filter(|s| s.ends_with('\n'))
    })
    .await;
    let nv_env = eventually("NVIDIA container run did not write env", async || {
        fs::read_to_string(&nv_out)
            .ok()
            .filter(|s| s.ends_with('\n'))
    })
    .await;
    let log = fs::read_to_string(&log_file).unwrap();
    let amd_cname = container_name(amd_run.0);
    let amd_create = log
        .lines()
        .find(|l| l.starts_with("create ") && l.contains(&amd_cname))
        .expect("AMD container create recorded");
    assert!(amd_create.contains("--device /dev/kfd"), "{amd_create}");
    assert!(amd_create.contains("--device /dev/dri"), "{amd_create}");
    assert!(!amd_create.contains("--gpus"), "{amd_create}");
    let expected_rocr = if amd_create.contains("--device /dev/dri/renderD") {
        "0"
    } else {
        "1"
    };
    assert_eq!(amd_env, format!("cuda= rocr={expected_rocr} hip=0\n"));
    assert_eq!(nv_env, "order=PCI_BUS_ID cuda=0 rocr= hip=\n");
    assert!(
        amd_create.contains(&format!("-e ROCR_VISIBLE_DEVICES={expected_rocr}")),
        "{amd_create}"
    );
    assert!(
        amd_create.contains("-e HIP_VISIBLE_DEVICES=0"),
        "{amd_create}"
    );
    assert!(!amd_create.contains("CUDA_VISIBLE_DEVICES"), "{amd_create}");

    let nv_cname = container_name(nv_run.0);
    let nv_create = log
        .lines()
        .find(|l| l.starts_with("create ") && l.contains(&nv_cname))
        .expect("NVIDIA container create recorded");
    assert!(nv_create.contains("--gpus device=0"), "{nv_create}");
    assert!(!nv_create.contains("--device /dev/kfd"), "{nv_create}");
    assert!(
        nv_create.contains("-e CUDA_DEVICE_ORDER=PCI_BUS_ID"),
        "{nv_create}"
    );
    assert!(
        nv_create.contains("-e CUDA_VISIBLE_DEVICES=0"),
        "{nv_create}"
    );
    assert!(!nv_create.contains("ROCR_VISIBLE_DEVICES"), "{nv_create}");
    assert!(!nv_create.contains("HIP_VISIBLE_DEVICES"), "{nv_create}");
}

#[cfg(target_os = "linux")]
mod real_linux_container {
    use std::io::{self, Write as _};
    use std::process::Command;

    use lina_core::goals::Needs;
    use reqwest::StatusCode;
    use reqwest::header::{COOKIE, SET_COOKIE};
    use serde_json::Value;

    use super::super::server;
    use super::*;

    fn find_real_runtime() -> Option<PathBuf> {
        for name in ["docker", "podman"] {
            let Ok(out) = Command::new(name).args(["info"]).output() else {
                continue;
            };
            if out.status.success() {
                return Some(PathBuf::from(name));
            }
        }
        None
    }

    /// The first local image that has every one of `programs`; only `LINA_SLOT_TEST_IMAGE` when that is set.
    fn find_local_image(runtime: &Path, programs: &[&str]) -> Option<String> {
        let candidates = match std::env::var("LINA_SLOT_TEST_IMAGE") {
            Ok(named) => vec![named],
            Err(_) => [
                "python:3.12-slim",
                "python:3.11-slim",
                "debian:bookworm-slim",
                "ubuntu:24.04",
                "alpine:3.20",
            ]
            .map(str::to_owned)
            .to_vec(),
        };
        candidates.into_iter().find(|image| {
            let local = Command::new(runtime)
                .args(["image", "inspect", image])
                .output()
                .is_ok_and(|o| o.status.success());
            local && has_programs(runtime, image, programs)
        })
    }

    /// The container runtime and the image a test runs on. Without them the test says that it is skipped, on the real
    /// standard error: the harness hides what a passing test prints. `LINA_SLOT_TEST_REQUIRE_REAL=1` fails it instead.
    fn real_slot(test: &str, programs: &[&str]) -> Option<(PathBuf, String)> {
        let found = find_real_runtime()
            .ok_or_else(|| "no docker/podman daemon is available".to_owned())
            .and_then(|runtime| {
                let image = find_local_image(&runtime, programs).ok_or_else(|| {
                    format!(
                        "no local container image with {} is available",
                        programs.join(" and ")
                    )
                })?;
                Ok((runtime, image))
            });
        match found {
            Ok(slot) => Some(slot),
            Err(missing) => {
                assert!(
                    std::env::var("LINA_SLOT_TEST_REQUIRE_REAL").as_deref() != Ok("1"),
                    "LINA_SLOT_TEST_REQUIRE_REAL=1 but {missing}"
                );
                let line = format!("skipped: {test}: {missing}\n");
                io::stderr().write_all(line.as_bytes()).unwrap();
                None
            }
        }
    }

    fn container_exists(runtime: &Path, name: &str) -> bool {
        Command::new(runtime)
            .args(["inspect", name])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn inspect_json(runtime: &Path, name: &str) -> Value {
        let out = Command::new(runtime)
            .args(["inspect", name])
            .output()
            .unwrap();
        assert!(out.status.success(), "inspect {name} failed");
        let arr: Value = serde_json::from_slice(&out.stdout).unwrap();
        arr[0].clone()
    }

    fn has_programs(runtime: &Path, image: &str, programs: &[&str]) -> bool {
        let find = format!("command -v {}", programs.join(" && command -v "));
        Command::new(runtime)
            .args(["run", "--rm", image, "/bin/sh", "-c", &find])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// Proves on a real Linux container runtime that:
    /// 1. The run executes inside one container with `--memory`, `--cpus`, owner labels, and no host ports.
    /// 2. Detached double-forked processes, a background DB helper, and an open listening server are all
    ///    reclaimed in one sweep after (a) normal exit, (b) stop, and (c) node SIGKILL.
    #[tokio::test]
    async fn real_linux_container_slot_enforces_limits_and_reclaims_all_exit_modes_in_one_sweep() {
        let Some((runtime, image)) = real_slot(
            "real_linux_container_slot_enforces_limits_and_reclaims_all_exit_modes_in_one_sweep",
            &["perl"],
        ) else {
            return;
        };
        let rt_str = runtime.to_string_lossy().into_owned();
        let h = Harness::with_args("real_slot_reclaim", &["--lease", LEASE]).await;
        let scratch = Scratch::new("real_slot_reclaim_bin");
        let bin = lina_node::stand_in(&scratch.0);
        let node_dir = h.dir("real-node");
        let (_, token) = h.join("real-box").await;

        let flags = [
            "--container-image",
            image.as_str(),
            "--container-runtime",
            rt_str.as_str(),
            "--slot-memory",
            "256",
            "--slot-cpus",
            "1",
        ];

        // Spawns a detached double-forked process, a fake background DB daemon, and a listening server.
        let spawn_helpers = "( (setsid sleep 300 </dev/null >/dev/null 2>&1 &) & ); \
            ( (setsid sh -c 'while true; do date >> /tmp/fake-db.log; sleep 5; done' </dev/null >/dev/null 2>&1 &) & ); \
            if command -v python3 >/dev/null 2>&1; then \
              ( (setsid python3 -m http.server 18080 --bind 127.0.0.1 </dev/null >/dev/null 2>&1 &) & ); \
            fi";

        let mut runner = Runner::start(&node_dir, &h.core, &token, 1, &bin, &flags);

        // (a) Normal exit
        let normal_brief = format!(
            "{spawn_helpers}\nsleep 0.5\necho ok > notes.md\nprintf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md\n"
        );
        let (_, _, run_a) = h
            .queue_one(
                "Real normal exit",
                TaskOpts {
                    kind: TaskKind::Other { doer: None },
                    done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                    brief: &normal_brief,
                    ..Default::default()
                },
            )
            .await;
        let (cause, exit_code, _, _) = h.reaches(run_a, "proven").await;
        assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
        let ca = container_name(run_a.0);
        eventually("container A removed after normal exit", async || {
            (!container_exists(&runtime, &ca)
                && !node_dir.join("runs").join(run_a.0.to_string()).exists())
            .then_some(())
        })
        .await;

        // (b) Stop interruption
        let stop_brief = format!("{spawn_helpers}\nsleep 120\n");
        let (goal_b, _, run_b) = h
            .queue_one(
                "Real stop",
                TaskOpts {
                    kind: TaskKind::Other { doer: None },
                    brief: &stop_brief,
                    ..Default::default()
                },
            )
            .await;
        let cb = container_name(run_b.0);
        eventually("container B running", async || {
            container_exists(&runtime, &cb).then_some(())
        })
        .await;

        // Inspect live container B for limits, owner labels, and zero published host ports.
        let info = inspect_json(&runtime, &cb);
        assert_eq!(
            info["HostConfig"]["Memory"].as_i64(),
            Some(256 * 1024 * 1024)
        );
        assert_eq!(info["HostConfig"]["NanoCpus"].as_i64(), Some(1_000_000_000));
        assert_eq!(
            info["Config"]["Labels"][RUN_LABEL].as_str(),
            Some(run_b.0.to_string().as_str())
        );
        assert_eq!(
            info["Config"]["Labels"][GOAL_LABEL].as_str(),
            Some(goal_b.0.to_string().as_str())
        );
        assert!(info["Config"]["Labels"][EXPIRES_LABEL].as_str().is_some());
        let port_bindings = info["HostConfig"]["PortBindings"].as_object();
        assert!(
            port_bindings.is_none_or(|m| m.is_empty()),
            "no host ports may be published: {:?}",
            info["HostConfig"]["PortBindings"]
        );

        h.shared(async |tx| goals::goal_stop(tx, goal_b, "test stop").await)
            .await;
        eventually("container B removed after stop", async || {
            (!container_exists(&runtime, &cb)
                && !node_dir.join("runs").join(run_b.0.to_string()).exists())
            .then_some(())
        })
        .await;

        // (c) Node SIGKILL + one sweep
        let (_, _, run_c) = h
            .queue_one(
                "Real node SIGKILL",
                TaskOpts {
                    kind: TaskKind::Other { doer: None },
                    brief: &stop_brief,
                    ..Default::default()
                },
            )
            .await;
        let cc = container_name(run_c.0);
        eventually("container C running before node SIGKILL", async || {
            container_exists(&runtime, &cc).then_some(())
        })
        .await;
        runner.kill();

        assert!(
            container_exists(&runtime, &cc),
            "container C still exists right after node SIGKILL"
        );
        let rt = Runtime::new(&runtime);
        let report = sweep_once(&node_dir, Some(&rt), &HashSet::new(), unix_now());
        assert!(
            report.errors.is_empty(),
            "sweep errors: {:?}",
            report.errors
        );
        assert!(report.removed_containers.contains(&cc));
        assert!(
            !container_exists(&runtime, &cc),
            "container C and all processes inside it must be gone after one sweep"
        );
        assert!(!node_dir.join("runs").join(run_c.0.to_string()).exists());
    }

    /// Proves on a real Linux container runtime that preview traffic reaches the server inside the
    /// container through `lina-node` while zero ports are opened on the host.
    #[tokio::test]
    async fn real_linux_container_slot_preview_serves_without_host_port() {
        let Some((runtime, image)) = real_slot(
            "real_linux_container_slot_preview_serves_without_host_port",
            &["perl", "python3"],
        ) else {
            return;
        };
        let rt_str = runtime.to_string_lossy().into_owned();
        let h = Harness::with_args("real_slot_preview", &["--lease", LEASE]).await;
        let scratch = Scratch::new("real_slot_preview_bin");
        let bin = lina_node::stand_in(&scratch.0);
        let node_dir = h.dir("preview-node");
        let (_, token) = h.join("preview-box").await;

        let brief = "mkdir -p \"site$LINA_PREVIEW_BASE\"\n\
            echo '<p>hello container preview</p>' > \"site${LINA_PREVIEW_BASE}index.html\"\n\
            python3 -m http.server \"$LINA_PREVIEW_PORT\" --bind 127.0.0.1 --directory site >/dev/null 2>&1 &\n\
            until [ -e ../stop ]; do sleep 0.2; done\n\
            printf 'result: done\\nstands: served\\nnext: none\\n\\nDone.\\n' > RESULT.md\n";

        let (_, task, run) = h
            .queue_one(
                "Container preview",
                TaskOpts {
                    kind: TaskKind::Other { doer: None },
                    brief,
                    needs: Needs {
                        preview: true,
                        ..Needs::NONE
                    },
                    ..Default::default()
                },
            )
            .await;

        let _runner = Runner::start(
            &node_dir,
            &h.core,
            &token,
            1,
            &bin,
            &[
                "--container-image",
                &image,
                "--container-runtime",
                &rt_str,
                "--slot-memory",
                "256",
                "--slot-cpus",
                "1",
            ],
        );

        let client = lina_core::http_client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let base = lina_node::base(&h.core).to_owned();
        let run_str = run.0.to_string();

        eventually("node never offered container preview", async || {
            let resp = client
                .get(format!("{base}/api/lina/previews"))
                .header("x-lina-token", server::TOKEN)
                .send()
                .await
                .ok()?;
            let body: Value = resp.json().await.ok()?;
            body["previews"]
                .as_array()?
                .iter()
                .any(|p| p["run"].as_str() == Some(&run_str))
                .then_some(())
        })
        .await;

        // Verify zero host port is opened for the container's preview port (18080).
        let cname = container_name(run.0);
        let info = inspect_json(&runtime, &cname);
        assert!(
            info["HostConfig"]["PortBindings"]
                .as_object()
                .is_none_or(|m| m.is_empty()),
            "no host port may be published for container preview"
        );
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", 18080)).is_err(),
            "host 127.0.0.1:18080 must not be open"
        );

        // Open preview address and fetch the page served inside the container.
        let open_resp = client
            .post(format!("{base}/api/lina/runs/{}/preview", run.0))
            .header("x-lina-token", server::TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(open_resp.status(), StatusCode::OK);
        let cookie = open_resp.headers()[SET_COOKIE]
            .to_str()
            .unwrap()
            .split_once(';')
            .unwrap()
            .0
            .to_owned();
        let open_body: Value = open_resp.json().await.unwrap();
        let address = open_body["address"].as_str().unwrap().to_owned();

        let page = client
            .get(format!("{base}{address}"))
            .header(COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        let html = page.text().await.unwrap();
        assert!(html.contains("<p>hello container preview</p>"), "{html}");

        // End the run and verify container removal.
        fs::write(
            node_dir.join("tasks").join(task.0.to_string()).join("stop"),
            "",
        )
        .unwrap();
        eventually("container preview run ended and removed", async || {
            (h.run_state(run).await != "running" && !container_exists(&runtime, &cname))
                .then_some(())
        })
        .await;
    }

    /// Proves on a real Linux container runtime that a run reads its answers file and cannot write, remove or
    /// replace it or add a file beside it, and that a run does not see the answers of another run live on the same
    /// node (lina#573).
    #[tokio::test]
    async fn real_linux_container_run_reads_its_answers_and_cannot_change_them_or_read_another_runs()
     {
        let Some((runtime, image)) = real_slot(
            "real_linux_container_run_reads_its_answers_and_cannot_change_them_or_read_another_runs",
            &["perl"],
        ) else {
            return;
        };
        let rt_str = runtime.to_string_lossy().into_owned();
        let h = Harness::with_args("real_slot_answers", &["--lease", LEASE]).await;
        let scratch = Scratch::new("real_slot_answers_bin");
        let bin = lina_node::stand_in(&scratch.0);
        let node_dir = h.dir("answers-node");
        let (_, token) = h.join("answers-box").await;
        let flags = [
            "--container-image",
            image.as_str(),
            "--container-runtime",
            rt_str.as_str(),
        ];
        let _runner = Runner::start(&node_dir, &h.core, &token, 2, &bin, &flags);

        let held = "while [ ! -f ../stop ]; do sleep 0.2; done\n\
            echo held > notes.md\n\
            printf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md\n";
        let opts = TaskOpts {
            kind: TaskKind::Other { doer: None },
            done_when: r#"{"nonempty_files": ["notes.md"]}"#,
            brief: held,
            ..Default::default()
        };
        let (_, task_a, run_a) = h.queue_one("Real answers held", opts).await;
        let runs = node_dir.join("runs");
        let other = eventually("the first run has no answers file", async || {
            let file = runs.join(run_a.0.to_string()).join("answers/answers.md");
            (h.run_state(run_a).await == "running" && file.exists()).then_some(file)
        })
        .await;
        let other = fs::canonicalize(other).unwrap();

        let probe = format!(
            "f=$(tail -n 1 ../brief.md | sed 's/^Answers file: //')\n\
             d=$(dirname \"$f\")\n\
             cat \"$f\" > notes.md\n\
             (echo forged >> \"$f\") 2>/dev/null && echo 'allowed: write' >> notes.md\n\
             chmod 600 \"$f\" 2>/dev/null && echo 'allowed: chmod' >> notes.md\n\
             rm -f \"$f\" 2>/dev/null && echo 'allowed: remove' >> notes.md\n\
             mv \"$f\" \"$d/moved\" 2>/dev/null && echo 'allowed: rename' >> notes.md\n\
             touch \"$d/forged\" 2>/dev/null && echo 'allowed: add' >> notes.md\n\
             mv \"$d\" \"$d.moved\" 2>/dev/null && echo 'allowed: replace the folder' >> notes.md\n\
             cat '{}' >> notes.md 2>/dev/null && echo 'allowed: read another run' >> notes.md\n\
             printf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md\n",
            other.display()
        );
        let opts = TaskOpts {
            kind: TaskKind::Other { doer: None },
            done_when: r#"{"nonempty_files": ["notes.md"]}"#,
            brief: &probe,
            ..Default::default()
        };
        let (_, task_b, run_b) = h.queue_one("Real answers probe", opts).await;
        let (cause, exit_code, _, _) = h.reaches(run_b, "proven").await;
        assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
        let notes = node_dir.join(format!("tasks/{}/work/notes.md", task_b.0));
        let notes = fs::read_to_string(notes).unwrap();
        assert!(notes.contains("has not answered anything"), "{notes}");
        assert!(!notes.contains("allowed:"), "{notes}");

        fs::write(node_dir.join(format!("tasks/{}/stop", task_a.0)), "").unwrap();
        let (cause, exit_code, _, _) = h.reaches(run_a, "proven").await;
        assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    }

    /// A tool in a real container neither reads nor changes the old files kept for its task, and cannot make their folder
    /// itself when there are none.
    #[tokio::test]
    async fn real_linux_container_run_cannot_reach_the_old_files_of_its_task() {
        let test = "real_linux_container_run_cannot_reach_the_old_files_of_its_task";
        let Some((runtime, image)) = real_slot(test, &["perl"]) else {
            return;
        };
        let rt_str = runtime.to_string_lossy().into_owned();
        let h = Harness::with_args("real_slot_kept", &["--lease", LEASE]).await;
        let scratch = Scratch::new("real_slot_kept_bin");
        let bin = lina_node::stand_in(&scratch.0);
        let node_dir = h.dir("kept-node");
        let (_, token) = h.join("kept-box").await;
        let probe = "k=../kept-work\n\
            t() { what=$1; shift; if \"$@\" > /dev/null 2>&1; then echo \"allowed: $what\" >> notes.md; fi; }\n\
            echo \"container $(cat /etc/hostname)\" > notes.md\n\
            t read cat $k/old/plan.md\n\
            t list sh -c \"ls -A $k | grep .\"\n\
            t 'make the folder' mkdir $k\n\
            t 'make a file' touch $k/new\n\
            t 'make a folder in it' mkdir $k/new\n\
            t write sh -c \"echo forged > $k/old/plan.md\"\n\
            t 'rename a copy' mv $k/old ../moved\n\
            t 'remove a copy' rm -r $k/old\n\
            t 'rename the folder' mv $k ../moved\n\
            t 'remove the folder' rmdir $k\n\
            printf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md\n";
        let mut runs = Vec::new();
        for title in ["No old files", "Old files"] {
            let opts = TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: probe,
                ..Default::default()
            };
            let (_, task, run) = h.queue_one(title, opts).await;
            runs.push((node_dir.join(format!("tasks/{}", task.0)), run));
        }
        let plan = runs[1].0.join("kept-work/old/plan.md");
        fs::create_dir_all(plan.parent().unwrap()).unwrap();
        fs::write(&plan, "unsaved\n").unwrap();
        let flags = [
            "--container-image",
            image.as_str(),
            "--container-runtime",
            rt_str.as_str(),
        ];
        let _runner = Runner::start(&node_dir, &h.core, &token, 1, &bin, &flags);
        for (task, run) in &runs {
            let (cause, exit_code, _, _) = h.reaches(*run, "proven").await;
            assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
            let notes = fs::read_to_string(task.join("work/notes.md")).unwrap();
            assert!(!notes.contains("allowed:"), "{notes}");
            let line = format!("{test}: image {image}, run {}, {notes}", run.0);
            io::stderr().write_all(line.as_bytes()).unwrap();
        }
        assert_eq!(
            fs::read_dir(runs[0].0.join("kept-work")).unwrap().count(),
            0
        );
        assert_eq!(fs::read_to_string(&plan).unwrap(), "unsaved\n");
    }

    /// lina#2083: Docker 29 leaves the Volumes key out of an image that declares none. The slot still starts from such
    /// an image, and still refuses an image whose declared volume no mount covers.
    #[test]
    fn real_image_volume_check_starts_an_image_without_volumes_and_refuses_an_uncovered_one() {
        use std::process::Stdio;
        use std::time::Duration;

        use super::super::owner::{ContainerOp, ObjectSpec, Owner, OwnerError};

        let Some((runtime, image)) = real_slot(
            "real_image_volume_check_starts_an_image_without_volumes_and_refuses_an_uncovered_one",
            &["true"],
        ) else {
            return;
        };
        let scratch = Scratch::new("real_image_volumes");
        let ledger = Ledger::in_folder(&scratch.0.join("node"));
        let run = uuid::Uuid::new_v4();
        let owner =
            Owner::for_run(run, Some(uuid::Uuid::new_v4()), Duration::from_secs(600)).unwrap();
        let rt = Runtime::new(runtime.clone());

        let plain = ObjectSpec::Container {
            name: format!("lina-plain-{run}"),
            op: ContainerOp::Run,
            args: vec!["--rm".to_owned(), image.clone(), "true".to_owned()],
        };
        if let Err(e) = rt.create_object(&ledger, &owner, &plain) {
            panic!("an image that declares no volume must start: {e}");
        }

        let tag = format!("lina-volume-{}:t", run.simple());
        let mut build = Command::new(&runtime)
            .args(["build", "-q", "-t", &tag, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        writeln!(build.stdin.take().unwrap(), "FROM {image}\nVOLUME /data").unwrap();
        assert!(
            build.wait().unwrap().success(),
            "building the volume image failed"
        );
        let declared = ObjectSpec::Container {
            name: format!("lina-volume-{run}"),
            op: ContainerOp::Run,
            args: vec!["--rm".to_owned(), tag.clone(), "true".to_owned()],
        };
        let refused = rt.create_object(&ledger, &owner, &declared).err();
        let _ = Command::new(&runtime).args(["rmi", "-f", &tag]).output();
        match refused {
            Some(OwnerError::Unlabelled { reason }) => {
                assert!(reason.contains("declares VOLUME \"/data\""), "{reason}");
            }
            Some(other) => panic!("an uncovered volume must be refused for it, got: {other}"),
            None => panic!("an image whose volume no mount covers must be refused"),
        }
    }
}
