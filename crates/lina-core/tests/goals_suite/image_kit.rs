//! The image kit's paid steps through the spend gate, against a local stand-in rental service and the real store.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use lina_core::goals::GoalId;
use lina_core::goals::kit::image::{Adapter, Config, GPU_RENT, IMAGE_JUDGE};
use lina_core::goals::spend::{self, Charge, Outcome, PaidTool, Proposal};
use lina_core::store::Store;
use serde_json::{Value, json};

use crate::helpers::{db_init, open_goal, shared, start_gated, store, tmp_dir};
use crate::magpie::Magpie;
use crate::server::Core;
use crate::spend::{answer, call, propose};

const UNIT: i64 = 1_000_000;
const SAMPLE: &str = include_str!("../../../../library/kits/image/config.sample.yaml");
/// What the stand-in service reports for a released lease and for one judge call.
const RENTAL_COST: i64 = 15_000;
const JUDGE_COST: i64 = 10_000;

/// Answers to the command names of the sample config: `rent`, `release`, `status` for the rental service, `run`
/// for the generation command and `score` for the judge. Each lease is a file holding its state, and every call is
/// a line of `calls.log`. A file named `stall`, `fail` or `garbled` in its folder changes how it answers. A stalled
/// generation starts a child of its own, and each release logs in `watched.log` whether that child still runs.
const SERVICE: &str = r#"#!/bin/sh
dir=$(dirname "$0")
echo "$*" >> "$dir/calls.log"
case "$1" in
rent)
  cat > "$dir/rent-input.json"
  lease="lease-$(($(ls "$dir" | grep -c '^lease-') + 1))"
  echo active > "$dir/$lease"
  if [ -f "$dir/garbled" ]; then echo ok; else printf '{"lease":"%s"}\n' "$lease"; fi ;;
release)
  watched=none
  if [ -f "$dir/child.pid" ]; then
    pid=$(cat "$dir/child.pid")
    if kill -0 "$pid" 2>/dev/null; then
      # A zombie no longer runs, and where nothing reaps orphans it stays.
      if [ -r "/proc/$pid/stat" ]; then state=$(cut -d' ' -f3 "/proc/$pid/stat"); else state=$(ps -o stat= -p "$pid"); fi
      case "$state" in Z*) watched=gone ;; *) watched=alive ;; esac
    else watched=gone; fi
  fi
  echo "$2 $watched" >> "$dir/watched.log"
  if [ -f "$dir/$2" ]; then echo released > "$dir/$2"; fi ;;
status)
  state=$(cat "$dir/$2" 2>/dev/null || echo unknown)
  if [ "$state" = released ]; then printf '{"state":"released","cost_micros":%s}\n' "$(cat "$dir/cost")"
  else printf '{"state":"%s"}\n' "$state"; fi ;;
run)
  echo "$LEASE_ID" > generated.png
  if [ -f "$dir/stall" ]; then sleep 30 & echo $! > "$dir/child.pid"; wait; fi
  if [ -f "$dir/fail" ]; then exit 3; fi ;;
score)
  cat > /dev/null
  printf '{"cost_micros":%s}\n' "$(cat "$dir/judge-cost")" ;;
*) exit 1 ;;
esac
"#;

struct Service {
    dir: PathBuf,
    kit: PathBuf,
}

impl Service {
    fn start(name: &str) -> Self {
        let root = tmp_dir(name);
        let (dir, kit) = (root.join("service"), root.join("kit"));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&kit).unwrap();
        let script = dir.join("service");
        fs::write(&script, SERVICE).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("cost"), RENTAL_COST.to_string()).unwrap();
        fs::write(dir.join("judge-cost"), JUDGE_COST.to_string()).unwrap();
        Self { dir, kit }
    }

    /// The sample config with each command's program swapped for the stand-in, its arguments kept.
    fn adapter(&self) -> Adapter {
        let mut config: Value = serde_json::from_str(SAMPLE).unwrap();
        let program = json!(self.dir.join("service"));
        for path in [
            "/rental/rent",
            "/rental/release",
            "/rental/status",
            "/generate",
            "/judge",
        ] {
            config.pointer_mut(path).unwrap()[0] = program.clone();
        }
        let config: Config = serde_json::from_value(config).unwrap();
        Adapter::new(config, self.kit.clone())
    }

    fn set(&self, switch: &str, on: bool) {
        let path = self.dir.join(switch);
        if on {
            fs::write(path, "").unwrap();
        } else {
            let _ = fs::remove_file(path);
        }
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Every lease the service holds, with its state.
    fn leases(&self) -> BTreeMap<String, String> {
        fs::read_dir(&self.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("lease-"))
            .map(|name| {
                let state = fs::read_to_string(self.dir.join(&name)).unwrap();
                (name, state.trim().to_owned())
            })
            .collect()
    }

    /// What each release saw of the stalled generation's child, by lease.
    fn watched(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("watched.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn lease(&self, name: &str) -> String {
        self.leases().get(name).cloned().unwrap_or_default()
    }
}

async fn execute(s: &Store, c: &spend::Call<'_>, kit: &Adapter) -> Outcome {
    spend::execute(s, c, Duration::from_secs(5), kit)
        .await
        .unwrap()
}

#[tokio::test]
async fn image_steps_inside_a_budget_settle_and_release_and_past_it_call_no_service() {
    let db = db_init("image_spend", &["alpha", "beta"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "image_spend");
    let s = store(&db, 4).await;
    let service = Service::start("image_spend_service");
    let kit = service.adapter();

    let g = open_goal(&s, "alpha", "Pictures", None).await;
    let budget = propose(
        &s,
        g,
        Proposal::Goal {
            budget: UNIT / 10,
            estimate: UNIT / 20,
        },
    )
    .await;
    answer(&core, budget, "approve").await;
    let rent = call(g, GPU_RENT, 2);
    assert_eq!(
        execute(&s, &rent, &kit).await,
        Outcome::Settled(RENTAL_COST)
    );
    assert_eq!(
        service.calls(),
        ["rent", "run", "release lease-1", "status lease-1"]
    );
    assert_eq!(service.lease("lease-1"), "released");
    assert_eq!(
        fs::read_to_string(service.kit.join("generated.png")).unwrap(),
        "lease-1\n"
    );
    let asked: Value =
        serde_json::from_str(&fs::read_to_string(service.dir.join("rent-input.json")).unwrap())
            .unwrap();
    assert_eq!(asked, json!({"gpu": {"memory_gb": 24}, "call": rent.id}));
    let judge = call(g, IMAGE_JUDGE, 1);
    assert_eq!(
        execute(&s, &judge, &kit).await,
        Outcome::Settled(JUDGE_COST)
    );
    assert_eq!(
        service.calls().last().unwrap(),
        &format!("score {}", judge.id)
    );

    // 0.1 approved, 0.025 used: four minutes at 0.02 do not fit, and the card asks first.
    let made = service.calls().len();
    let Outcome::Waiting(_) = execute(&s, &call(g, GPU_RENT, 4), &kit).await else {
        panic!("a rental past the goal's budget must wait for the person")
    };
    let Outcome::Waiting(_) = execute(&s, &call(g, IMAGE_JUDGE, 1), &kit).await else {
        panic!("a judge call behind an open card must wait")
    };
    assert_eq!(service.calls().len(), made);

    let other = open_goal(&s, "beta", "More pictures", None).await;
    let standing = propose(
        &s,
        other,
        Proposal::Standing {
            service: "rental".into(),
            monthly: UNIT / 20,
        },
    )
    .await;
    answer(&core, standing, "approve").await;
    assert_eq!(
        execute(&s, &call(other, GPU_RENT, 1), &kit).await,
        Outcome::Settled(RENTAL_COST)
    );
    assert_eq!(service.lease("lease-2"), "released");
    let made = service.calls().len();
    let Outcome::Waiting(_) = execute(&s, &call(other, GPU_RENT, 2), &kit).await else {
        panic!("a rental past the standing allowance must wait for the person")
    };
    assert_eq!(service.calls().len(), made);
    assert_eq!(service.leases().len(), 2);
}

/// A goal with an approved budget of 1.
async fn funded(s: &Store, core: &Core, title: &str) -> GoalId {
    let g = open_goal(s, "alpha", title, None).await;
    let budget = propose(
        s,
        g,
        Proposal::Goal {
            budget: UNIT,
            estimate: UNIT / 10,
        },
    )
    .await;
    answer(core, budget, "approve").await;
    g
}

#[tokio::test]
async fn a_failed_stalled_or_lost_rental_is_released_once_through_stop() {
    let db = db_init("image_stop", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "image_stop");
    let s = store(&db, 4).await;
    let service = Service::start("image_stop_service");
    let kit = service.adapter();
    // The generation fails: the rental is still released and its cost settled.
    service.set("fail", true);
    let failed = funded(&s, &core, "Failed").await;
    assert_eq!(
        execute(&s, &call(failed, GPU_RENT, 1), &kit).await,
        Outcome::Settled(RENTAL_COST)
    );
    assert_eq!(service.lease("lease-1"), "released");
    service.set("fail", false);

    // The generation outlives the call's time: the spend gate stops the adapter, which releases the rental.
    service.set("stall", true);
    let stalled = funded(&s, &core, "Stalled").await;
    let c = call(stalled, GPU_RENT, 1);
    let outcome = spend::execute(&s, &c, Duration::from_millis(1500), &kit)
        .await
        .unwrap();
    assert!(matches!(outcome, Outcome::Paused(_)), "{outcome:?}");
    assert_eq!(service.lease("lease-2"), "released");
    assert_eq!(service.watched().last().unwrap(), "lease-2 gone");

    // The caller is lost mid-generation and the core restarts: recovery releases the rental, and stopping again
    // calls the service no more.
    let lost = funded(&s, &core, "Lost").await;
    let c = call(lost, GPU_RENT, 1);
    {
        let running = execute(&s, &c, &kit);
        tokio::pin!(running);
        tokio::select! {
            result = &mut running => panic!("unexpected result {result:?}"),
            () = async {
                while fs::read_to_string(service.kit.join("generated.png")).unwrap_or_default() != "lease-3\n" {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            } => {}
        }
    }
    assert_eq!(service.lease("lease-3"), "active");
    shared(&s, async |tx| {
        tx.execute(
            "UPDATE goals.paid_calls SET started_at = clock_timestamp() - interval '5 seconds',
                deadline = clock_timestamp() WHERE call_id=$1",
            &[&c.id],
        )
        .await?;
        Ok(())
    })
    .await;
    drop(s);
    let s = store(&db, 2).await;
    let restarted = service.adapter();
    assert!(matches!(
        &spend::recover(&s, "rental", &restarted).await.unwrap()[..],
        [Outcome::Paused(_)]
    ));
    assert_eq!(service.lease("lease-3"), "released");
    assert_eq!(service.watched().last().unwrap(), "lease-3 gone");
    assert!(
        spend::recover(&s, "rental", &restarted)
            .await
            .unwrap()
            .is_empty()
    );
    for _ in 0..2 {
        assert!(matches!(
            restarted.stop(c.id).await,
            Some(Charge::Cost(RENTAL_COST))
        ));
    }
    let releases = |lease: &str| {
        service
            .calls()
            .iter()
            .filter(|l| *l == &format!("release {lease}"))
            .count()
    };
    assert_eq!(["lease-1", "lease-2", "lease-3"].map(releases), [1, 1, 1]);
    service.set("stall", false);

    // The service rents and names no lease: nothing can confirm a release, so the goal pauses and the rental is
    // left for the person rather than counted as released.
    service.set("garbled", true);
    let unnamed = funded(&s, &core, "Unnamed").await;
    let outcome = spend::execute(
        &s,
        &call(unnamed, GPU_RENT, 1),
        Duration::from_secs(1),
        &kit,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Outcome::Paused(_)), "{outcome:?}");
    assert_eq!(service.lease("lease-4"), "active");
}
