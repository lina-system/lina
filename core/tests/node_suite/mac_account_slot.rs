//! macOS per-run user account slot isolation and one-sweep reclaim integration tests
//! (docs/core/machines.md, docs/core/nodes.md, lina#1039).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lina_core::goals::{self, TaskKind};
use rustix::process::{Pid, test_kill_process};
use uuid::Uuid;

use super::lina_node::{self, Runner, Scratch};
use super::mac_slot::{MacAccountConfig, MacAccountSlot, account_name, sweep_once};
use super::owner::{Ledger, ObjectKind, Owner, node_id_for_folder, prepare_run_temp};
use super::slot::unix_now;
use super::upkeep::{CLEAN_ONLY, HOST_CREDENTIAL};
use super::{Harness, LEASE, TaskOpts, eventually, write_executable};

fn pid_alive(raw: i32) -> bool {
    Pid::from_raw(raw).is_some_and(|p| test_kill_process(p).is_ok())
}

/// Rootless mock macOS account backend implementing `create|exec|kill|delete|list`.
fn fake_mac_helper(dir: &Path, state_dir: &Path, log_file: &Path) -> PathBuf {
    fs::create_dir_all(state_dir).unwrap();
    let bin = dir.join("fake-mac-account-helper");
    let script = format!(
        r#"#!/bin/sh
set -eu
STATE="{state}"
LOG="{log}"
printf '%s\n' "$*" >> "$LOG"
cmd="${{1:-}}"
shift || true
case "$cmd" in
  create)
    account="$1"; home="$2"; run="$3"; goal="$4"; expires="$5"; node="$6"
    mkdir -p "$home"
    chmod 700 "$home"
    printf '%s\t%s\t%s\t%s\t%s\n' "$account" "$run" "$expires" "$node" "$home" > "$STATE/$account.acct"
    : > "$STATE/$account.pids"
    ;;
  exec)
    account="$1"; home="$2"; workdir="$3"
    shift 3
    while [ $# -gt 0 ]; do
      case "$1" in
        -e)
          kv="$2"
          k=${{kv%%=*}}
          v=${{kv#*=}}
          export "$k=$v"
          shift 2
          ;;
        --)
          shift
          break
          ;;
        *)
          break
          ;;
      esac
    done
    export LINA_MAC_SLOT_ACCOUNT="$account"
    export LINA_MAC_SLOT_PID_FILE="$STATE/$account.pids"
    printf '%s\n' "$$" >> "$STATE/$account.pids"
    cd "$workdir"
    exec "$@"
    ;;
  kill)
    account="$1"
    pids=""
    if [ -f "$STATE/$account.pids" ]; then
      pids=$(cat "$STATE/$account.pids" 2>/dev/null || true)
    fi
    if [ -d /proc ]; then
      for envf in /proc/[0-9]*/environ; do
        [ -r "$envf" ] || continue
        if tr '\0' '\n' < "$envf" 2>/dev/null | grep -qx "LINA_MAC_SLOT_ACCOUNT=$account"; then
          p=${{envf#/proc/}}
          p=${{p%/environ}}
          pids="$pids $p"
        fi
      done
    fi
    ps_pids=$(ps eww -A -o pid=,command= 2>/dev/null | awk -v tag="LINA_MAC_SLOT_ACCOUNT=$account" 'index($0, tag) && !/awk/ {{print $1}}' || true)
    pids="$pids $ps_pids"
    for p in $pids; do
      [ -n "$p" ] || continue
      [ "$p" = "$$" ] && continue
      kill -9 -"$p" 2>/dev/null || true
      kill -9 "$p" 2>/dev/null || true
    done
    rm -f "$STATE/$account.pids"
    ;;
  delete)
    account="$1"; home="$2"
    rm -f "$STATE/$account.acct" "$STATE/$account.pids"
    rm -rf "$home"
    ;;
  grant|grant-read|revoke)
    exit 0
    ;;
  list)
    want_node="${{1:-}}"
    for f in "$STATE"/*.acct; do
      [ -f "$f" ] || continue
      node=$(cut -f4 "$f")
      if [ -z "$want_node" ] || [ "$node" = "$want_node" ]; then
        cat "$f"
      fi
    done
    ;;
  *)
    echo "unknown helper subcommand: $cmd" >&2
    exit 1
    ;;
esac
"#,
        state = state_dir.display(),
        log = log_file.display(),
    );
    write_executable(&bin, &script);
    bin
}

/// Shell snippet that writes a file inside `$HOME` and spawns a double-forked `setsid()` detached
/// process sleeping for 60 seconds, recording its PID to `pid_file`.
fn spawn_detached_script(pid_file: &Path) -> String {
    format!(
        r#"echo "home-marker" > "$HOME/marker.txt"
python3 -c '
import os, time
pid = os.fork()
if pid == 0:
    os.setsid()
    pid2 = os.fork()
    if pid2 == 0:
        pf = os.environ.get("LINA_MAC_SLOT_PID_FILE")
        if pf:
            with open(pf, "a") as f:
                f.write(str(os.getpid()) + "\n")
        with open("{pid_file}", "w") as f:
            f.write(str(os.getpid()))
        time.sleep(60)
        os._exit(0)
    os._exit(0)
os.waitpid(pid, 0)
'
while [ ! -s "{pid_file}" ]; do sleep 0.02; done"#,
        pid_file = pid_file.display()
    )
}

#[tokio::test]
async fn mac_account_slot_reclaims_detached_process_and_home_on_exit_and_stop() {
    let h = Harness::with_args("mac_slot_exit", &["--lease", LEASE]).await;
    let scratch = Scratch::new("mac_slot_exit_helper");
    let state_dir = scratch.0.join("helper_state");
    let homes_dir = scratch.0.join("homes");
    let log_file = scratch.0.join("helper.log");
    fs::create_dir_all(&homes_dir).unwrap();
    let helper = fake_mac_helper(&scratch.0, &state_dir, &log_file);
    let helper_str = helper.to_string_lossy().into_owned();
    let homes_str = homes_dir.to_string_lossy().into_owned();

    let (_, token) = h.join("mac-slot-box").await;
    let _runner = h.runner(
        "mac-slot-node",
        &token,
        1,
        &[
            "--mac-account-slots",
            "--mac-account-helper",
            &helper_str,
            "--mac-account-home-root",
            &homes_str,
        ],
    );

    // 1. Normal exit with a double-forked detached process: process is killed and home is removed.
    let pid1_file = scratch.0.join("detached1.pid");
    let brief1 = format!(
        "{}\necho ok > notes.md\nprintf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md",
        spawn_detached_script(&pid1_file)
    );
    let (_, _, run1) = h
        .queue_one(
            "Mac slot normal exit",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["notes.md"]}"#,
                brief: &brief1,
                ..Default::default()
            },
        )
        .await;
    let (cause, exit_code, result, _) = h.reaches(run1, "proven").await;
    assert_eq!(cause, "exit");
    assert_eq!(exit_code, Some(0));
    assert!(result.as_deref().unwrap_or_default().contains("Done."));

    let node_dir = h.dir("mac-slot-node");
    let node_id = node_id_for_folder(&node_dir);
    let acct1 = account_name(&node_id, run1.0);
    let home1 = homes_dir.join(&acct1);

    let pid1: i32 = fs::read_to_string(&pid1_file)
        .expect("detached process 1 recorded its PID")
        .trim()
        .parse()
        .unwrap();

    eventually(
        "detached process killed, account deleted, and home removed after normal exit",
        async || {
            let dead = !pid_alive(pid1);
            let acct_gone = !state_dir.join(format!("{acct1}.acct")).exists();
            let home_gone = !home1.exists();
            let temp_gone = !node_dir.join("runs").join(run1.0.to_string()).exists();
            (dead && acct_gone && home_gone && temp_gone).then_some(())
        },
    )
    .await;

    let helper_log = fs::read_to_string(&log_file).unwrap();
    assert!(
        helper_log
            .lines()
            .any(|l| { l.starts_with(&format!("grant {acct1} ")) && l.ends_with("/work") }),
        "work dir access must be granted to run account:\n{helper_log}"
    );
    assert!(
        helper_log
            .lines()
            .any(|l| { l.starts_with(&format!("grant {acct1} ")) && l.ends_with("/tmp") }),
        "tmp dir access must be granted to run account:\n{helper_log}"
    );
    // Only reading: the answers folder is never granted, or revoked, as one the account may write (lina#573).
    let answers = format!("/runs/{}/answers", run1.0);
    let to_answers: Vec<&str> = helper_log
        .lines()
        .filter(|l| l.ends_with(&answers))
        .collect();
    assert_eq!(to_answers.len(), 1, "{helper_log}");
    assert!(
        to_answers[0].starts_with(&format!("grant-read {acct1} /")),
        "{helper_log}"
    );
    assert!(
        helper_log
            .lines()
            .any(|l| { l.starts_with(&format!("revoke {acct1} ")) && l.ends_with("/work") }),
        "work dir access must be revoked on teardown:\n{helper_log}"
    );

    // 2. Stop interruption with a detached process: stop kills detached process and removes home.
    let pid2_file = scratch.0.join("detached2.pid");
    let brief2 = format!("{}\nsleep 60", spawn_detached_script(&pid2_file));
    let (goal2, _, run2) = h
        .queue_one(
            "Mac slot stop",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: &brief2,
                ..Default::default()
            },
        )
        .await;
    let acct2 = account_name(&node_id, run2.0);
    let home2 = homes_dir.join(&acct2);

    let pid2 = eventually("second detached process started", async || {
        let text = fs::read_to_string(&pid2_file).ok()?;
        let pid = text.trim().parse::<i32>().ok()?;
        (pid_alive(pid) && home2.join("marker.txt").is_file()).then_some(pid)
    })
    .await;

    h.shared(async |tx| goals::goal_stop(tx, goal2, "test mac slot stop").await)
        .await;

    eventually(
        "detached process killed, account deleted, and home removed after stop",
        async || {
            let dead = !pid_alive(pid2);
            let acct_gone = !state_dir.join(format!("{acct2}.acct")).exists();
            let home_gone = !home2.exists();
            let temp_gone = !node_dir.join("runs").join(run2.0.to_string()).exists();
            (dead && acct_gone && home_gone && temp_gone).then_some(())
        },
    )
    .await;
}

/// How a run of the pinned stand-in `script` ends on a node of account slots.
async fn agent_in_an_account_slot(name: &str, script: &str) -> (String, Option<i32>) {
    // The helper's `kill` reads every process of the host, so a busy one gets more time than the short LEASE.
    let h = Harness::with_args(name, &["--lease", "30"]).await;
    let scratch = Scratch::new(&format!("{name}_helper"));
    let homes_dir = scratch.0.join("homes");
    fs::create_dir_all(&homes_dir).unwrap();
    let helper = fake_mac_helper(
        &scratch.0,
        &scratch.0.join("helper_state"),
        &scratch.0.join("helper.log"),
    );
    let (_, token) = h.join("mac-agent-box").await;
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_node::install(&bin, "lina-pinned-stand-in", script);
    let _runner = Runner::start_with_agents(
        &h.dir("mac-agent-node"),
        lina_node::base(&h.core),
        &token,
        &bin,
        &[
            "--mac-account-slots",
            "--mac-account-helper",
            helper.to_str().unwrap(),
            "--mac-account-home-root",
            homes_dir.to_str().unwrap(),
        ],
        &["pinned-stand-in"],
        &[HOST_CREDENTIAL],
    );
    let (_, _, run) = h
        .queue_one(
            "Mac slot agent",
            TaskOpts {
                tool: Some("pinned-stand-in"),
                brief: "true",
                ..Default::default()
            },
        )
        .await;
    let (cause, exit_code, ..) = h.reaches(run, "unverified").await;
    (cause, exit_code)
}

/// lina#2037: the program that launches an account slot hands on its own environment, so it holds no variable of the
/// machine user when the run is an external agent's.
#[tokio::test]
async fn an_agent_in_an_account_slot_sees_no_variable_of_the_machine_user() {
    let (_, exit_code) = agent_in_an_account_slot("mac_slot_agent", CLEAN_ONLY).await;
    assert_eq!(exit_code, Some(0));
}

/// lina#2036: a program that is another version for the run's account does not start there.
#[tokio::test]
async fn an_agent_at_another_version_in_its_account_does_not_start() {
    let script = CLEAN_ONLY.replacen(
        '\n',
        "\ncase \"$1$LINA_MAC_SLOT_ACCOUNT\" in --version?*) echo 'pinned-stand-in 0.9.0'; exit 0;; esac\n",
        1,
    );
    assert_eq!(
        agent_in_an_account_slot("mac_slot_agent_version", &script).await,
        (
            "pinned-stand-in: installed pinned-stand-in 0.9.0, pinned pinned-stand-in 1.0.0"
                .to_owned(),
            None
        )
    );
}

#[tokio::test]
async fn mac_account_slot_reclaims_detached_process_and_home_after_node_sigkill_in_one_sweep() {
    let h = Harness::with_args("mac_slot_kill", &["--lease", LEASE]).await;
    let scratch = Scratch::new("mac_slot_kill_helper");
    let state_dir = scratch.0.join("helper_state");
    let homes_dir = scratch.0.join("homes");
    let log_file = scratch.0.join("helper.log");
    fs::create_dir_all(&homes_dir).unwrap();
    let helper = fake_mac_helper(&scratch.0, &state_dir, &log_file);
    let helper_str = helper.to_string_lossy().into_owned();
    let homes_str = homes_dir.to_string_lossy().into_owned();

    let node_dir = h.dir("mac-kill-node");
    let (_, token) = h.join("mac-kill-box").await;
    let bin = lina_node::stand_in(&scratch.0);
    let mut runner = Runner::start(
        &node_dir,
        &h.core,
        &token,
        1,
        &bin,
        &[
            "--mac-account-slots",
            "--mac-account-helper",
            &helper_str,
            "--mac-account-home-root",
            &homes_str,
        ],
    );

    let pid_file = scratch.0.join("detached_kill.pid");
    let brief = format!("{}\nsleep 60", spawn_detached_script(&pid_file));
    let (_, _, run) = h
        .queue_one(
            "Mac slot SIGKILL reclaim",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief: &brief,
                ..Default::default()
            },
        )
        .await;
    let node_id = node_id_for_folder(&node_dir);
    let acct = account_name(&node_id, run.0);
    let home = homes_dir.join(&acct);

    let detached_pid = eventually("detached process alive before node SIGKILL", async || {
        let text = fs::read_to_string(&pid_file).ok()?;
        let pid = text.trim().parse::<i32>().ok()?;
        (pid_alive(pid) && home.join("marker.txt").is_file()).then_some(pid)
    })
    .await;

    // Force-kill lina-node while the run and its detached process are active.
    runner.kill();

    assert!(
        pid_alive(detached_pid),
        "detached process survives node SIGKILL until sweep"
    );
    assert!(
        home.exists(),
        "account home survives node SIGKILL until sweep"
    );
    let ledger = Ledger::in_folder(&node_dir);
    assert!(
        ledger
            .read_all()
            .unwrap()
            .iter()
            .any(|e| e.kind == ObjectKind::Account && e.id == acct),
        "ledger recorded ObjectKind::Account before node SIGKILL"
    );

    // One sweep kills the detached process, deletes the account, removes the home and temp dir.
    let config = MacAccountConfig {
        helper: Some(helper),
        home_root: Some(homes_dir),
    };
    let report = sweep_once(&node_dir, &config, &HashSet::new(), unix_now());
    assert!(
        report.errors.is_empty(),
        "sweep errors: {:?}",
        report.errors
    );
    assert!(report.removed_accounts.contains(&acct));
    assert!(report.removed_homes.contains(&home));

    eventually("detached process dead after one sweep", async || {
        (!pid_alive(detached_pid)).then_some(())
    })
    .await;
    assert!(!home.exists(), "home directory removed in one sweep");
    assert!(
        !state_dir.join(format!("{acct}.acct")).exists(),
        "account record deleted in one sweep"
    );
    assert!(
        !node_dir.join("runs").join(run.0.to_string()).exists(),
        "per-run temp dir removed in one sweep"
    );
    assert!(
        !ledger
            .read_all()
            .unwrap()
            .iter()
            .any(|e| e.kind == ObjectKind::Account && e.id == acct),
        "ledger compacted after sweep"
    );

    // Second sweep is a clean no-op.
    let second = sweep_once(&node_dir, &config, &HashSet::new(), unix_now());
    assert!(second.errors.is_empty());
    assert!(second.is_empty());
}

#[test]
fn mac_account_slot_sweep_isolates_other_nodes_and_active_runs() {
    let scratch = Scratch::new("mac_slot_isolation");
    let node_a = scratch.0.join("node_a");
    let node_b = scratch.0.join("node_b");
    let homes = scratch.0.join("homes");
    let state_dir = scratch.0.join("helper_state");
    let log_file = scratch.0.join("helper.log");
    fs::create_dir_all(&node_a).unwrap();
    fs::create_dir_all(&node_b).unwrap();
    fs::create_dir_all(&homes).unwrap();

    let helper = fake_mac_helper(&scratch.0, &state_dir, &log_file);
    let config = MacAccountConfig {
        helper: Some(helper),
        home_root: Some(homes),
    };
    let goal = Uuid::new_v4();
    let ended_run = Uuid::new_v4();
    let active_run = Uuid::new_v4();
    let other_node_run = Uuid::new_v4();

    let create_held = |node: &Path, run: Uuid| {
        let owner = Owner::for_run(run, Some(goal), Duration::from_secs(600))
            .unwrap()
            .with_node(node_id_for_folder(node));
        prepare_run_temp(node, &owner).unwrap();
        let slot = MacAccountSlot::create(node, &config, &owner).unwrap();
        let acct = slot.account().to_owned();
        let home = slot.home().to_path_buf();
        // Keep the slot alive on disk without running Drop so we can test sweep isolation.
        std::mem::forget(slot);
        (acct, home)
    };

    let (ended_acct, ended_home) = create_held(&node_a, ended_run);
    let (active_acct, active_home) = create_held(&node_a, active_run);
    let (other_acct, other_home) = create_held(&node_b, other_node_run);

    let active_set = HashSet::from([active_run]);
    let report = sweep_once(&node_a, &config, &active_set, unix_now());
    assert!(
        report.errors.is_empty(),
        "sweep errors: {:?}",
        report.errors
    );
    assert_eq!(report.removed_accounts, vec![ended_acct.clone()]);
    assert!(!ended_home.exists());

    // Node A's active run and Node B's run must remain completely untouched.
    assert!(active_home.exists());
    assert!(state_dir.join(format!("{active_acct}.acct")).exists());
    assert!(other_home.exists());
    assert!(state_dir.join(format!("{other_acct}.acct")).exists());

    // Clean up remaining test fixtures.
    let _ = sweep_once(&node_a, &config, &HashSet::new(), unix_now());
    let _ = sweep_once(&node_b, &config, &HashSet::new(), unix_now());
}

#[tokio::test]
async fn mac_account_slot_configures_scoped_git_safe_directory() {
    let h = Harness::with_args("mac_slot_git_safe", &["--lease", LEASE]).await;
    let scratch = Scratch::new("mac_slot_git_safe_helper");
    let state_dir = scratch.0.join("helper_state");
    let homes_dir = scratch.0.join("homes");
    let log_file = scratch.0.join("helper.log");
    fs::create_dir_all(&homes_dir).unwrap();
    let helper = fake_mac_helper(&scratch.0, &state_dir, &log_file);
    let helper_str = helper.to_string_lossy().into_owned();
    let homes_str = homes_dir.to_string_lossy().into_owned();

    let (_, token) = h.join("mac-slot-git-box").await;
    let _runner = h.runner(
        "mac-slot-git-node",
        &token,
        1,
        &[
            "--mac-account-slots",
            "--mac-account-helper",
            &helper_str,
            "--mac-account-home-root",
            &homes_str,
        ],
    );

    let homes_real = fs::canonicalize(&homes_dir).unwrap();
    let brief = format!(
        r#"set -eu
case "$HOME" in
  "{homes}/"*) ;;
  *) echo "unexpected HOME: $HOME" >&2; exit 1 ;;
esac
work_real="$(pwd -P)"
safe_dirs="$(git config --get-all safe.directory)"
printf '%s\n' "$safe_dirs" | grep -Fxq -- "$work_real"
if printf '%s\n' "$safe_dirs" | grep -Fxq -- "*"; then
  echo "unexpected wildcard safe.directory" >&2
  exit 1
fi
git init -q -b main
echo "hello" > tracked.txt
git status --porcelain
git add tracked.txt
git -c user.name=Slot -c user.email=slot@example.com commit -qm "slot commit"
git log -1 --pretty=%s > git-check.txt
printf 'result: done\nstands: ok\nnext: none\nartifacts: git-check.txt\n\nDone.\n' > RESULT.md"#,
        homes = homes_real.display(),
    );

    let (_, _, run) = h
        .queue_one(
            "Mac slot git safe.directory",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                done_when: r#"{"nonempty_files": ["git-check.txt"]}"#,
                brief: &brief,
                ..Default::default()
            },
        )
        .await;
    let (cause, exit_code, result, _) = h.reaches(run, "proven").await;
    assert_eq!(cause, "exit");
    assert_eq!(exit_code, Some(0));
    assert!(result.as_deref().unwrap_or_default().contains("Done."));
}

#[tokio::test]
async fn a_teardown_longer_than_the_lease_renews_every_run_and_offers_no_room() {
    const RESULT: &str = "echo ok > notes.md; printf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md";
    let h = Harness::with_args("mac_slot_slow", &["--lease", LEASE]).await;
    let scratch = Scratch::new("mac_slot_slow_helper");
    let homes = scratch.0.join("homes");
    fs::create_dir_all(&homes).unwrap();
    let state = scratch.0.join("helper_state");
    let inner = fake_mac_helper(&scratch.0, &state, &scratch.0.join("helper.log"));
    // The sweep after a run kills again when the account is gone. Hold that kill until `open` exists, or the folder is
    // gone because the test failed.
    let (held, open) = (scratch.0.join("held"), scratch.0.join("open"));
    let helper = scratch.0.join("slow-helper");
    write_executable(
        &helper,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = kill ] && [ ! -e '{state}'/\"$2\".acct ]; then\n  : > '{held}'\n  while [ -d '{state}' ] && [ ! -e '{open}' ]; do sleep 0.05; done\nfi\nexec '{inner}' \"$@\"\n",
            state = state.display(),
            held = held.display(),
            open = open.display(),
            inner = inner.display(),
        ),
    );
    let queue = async |title: &str, brief: &str| {
        let opts = TaskOpts {
            kind: TaskKind::Other { doer: None },
            done_when: r#"{"nonempty_files": ["notes.md"]}"#,
            brief,
            ..Default::default()
        };
        h.queue_one(title, opts).await.2
    };
    let (started, proceed) = (scratch.0.join("started"), scratch.0.join("proceed"));
    let long = format!(
        ": > '{started}'; while [ -d '{state}' ] && [ ! -e '{proceed}' ]; do sleep 0.05; done; {RESULT}",
        started = started.display(),
        state = state.display(),
        proceed = proceed.display(),
    );
    let working = queue("Long run", &long).await;
    let (_, token) = h.join("mac-slow-box").await;
    let _runner = h.runner(
        "mac-slow-node",
        &token,
        3,
        &[
            "--mac-account-slots",
            "--mac-account-helper",
            helper.to_str().unwrap(),
            "--mac-account-home-root",
            homes.to_str().unwrap(),
        ],
    );
    eventually("the long run did not start", async || {
        started.is_file().then_some(())
    })
    .await;
    // A run that ends without a result reports only after that sweep. A clean end is delivered before it.
    let ended = queue("Failing run", "exit 3").await;
    eventually("the teardown was not held", async || {
        held.is_file().then_some(())
    })
    .await;

    // A lease that ends two leases from now was renewed after one whole lease of the teardown.
    let renewed = async || {
        let now = SystemTime::now();
        let past = now + 2 * Duration::from_secs(LEASE.parse().unwrap());
        for run in [ended, working] {
            eventually("the lease was not renewed during the teardown", async || {
                h.shared(async |tx| {
                    let sql = "SELECT coalesce(state = 'running' AND lease_until > $2, false) FROM goals.runs WHERE run_id = $1";
                    Ok(tx.query_one(sql, &[&run.0, &past]).await?.get::<_, bool>(0))
                })
                .await
                .then_some(())
            })
            .await;
        }
    };
    renewed().await;
    let waiting = queue("Waiting run", RESULT).await;
    renewed().await;
    assert_eq!(h.run_state(waiting).await, "queued");

    fs::write(&open, "").unwrap();
    let (_, exit_code, ..) = h.reaches(ended, "unverified").await;
    assert_eq!(exit_code, Some(3));
    h.reaches(waiting, "proven").await;
    fs::write(&proceed, "").unwrap();
    h.reaches(working, "proven").await;
}
