//! The lease a run holds on a browser profile (lina#168): one run at a time, on the node that holds the profile, and
//! free again only on that node's word for the current generation.

use std::time::Duration;

use lina_core::goals::browser_profiles::{self, Closing, Lease, Need};
use lina_core::goals::{self, Claimed, GoalId, NewTask, RunId, TaskNeeds};
use lina_core::nodes::{self, MachineId, Os};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use crate::support::Database;
use crate::{db_init, facts, new_task, open_goal, plan, queue, store};

const HOUR: Duration = Duration::from_secs(3600);
const SITE: &str = "https://shop.example";
const BUSY: &str = "Waiting for its browser profile to be free.";
const GONE: &str = "The machine that kept its browser profile was removed. Plan the task again with a new profile.";
const SCREEN: &str = "Waiting for the screen of its machine to be free.";

struct Rec {
    _db: Database,
    s: Store,
    goal: GoalId,
    node: MachineId,
}

impl Rec {
    async fn new(name: &str) -> Self {
        let db = db_init(name, &["alpha"]);
        let s = store(&db, 2).await;
        let goal = open_goal(&s, "alpha", "order the parts", None).await;
        let node = join(&s, "holder", true).await;
        Self {
            _db: db,
            s,
            goal,
            node,
        }
    }

    async fn profile(&self, item: &str) -> Need {
        sc! { &self.s, "alpha", |tx| {
            let need = Need {
                profile: uuid::Uuid::new_v4(),
                node: browser_profiles::place(tx).await?.expect("a node with a browser host"),
                headed: false,
            };
            browser_profiles::make(tx, &need, item, SITE, item).await?;
            Ok(need)
        } }
    }

    async fn run(&self, title: &str, need: Need) -> RunId {
        let task = NewTask {
            needs: TaskNeeds {
                browser: Some(need),
                ..Default::default()
            },
            ..new_task(title, &[])
        };
        let task = plan(&self.s, self.goal, &[task]).await[0];
        queue(&self.s, task, None).await.expect("the task's run")
    }

    async fn claim(&self, node: MachineId) -> Option<Claimed> {
        sh! { &self.s, |tx| goals::run_claim(tx, node, &["codex".to_owned()], &[], HOUR).await }
    }

    async fn lease(&self, claimed: &Claimed) -> Lease {
        sh! { &self.s, |tx| browser_profiles::lease(tx, claimed.run, claimed.claim_generation).await }
            .expect("the claim holds the profile")
    }

    async fn end(&self, run: RunId) {
        assert!(sh! { &self.s, |tx| goals::run_cancel(tx, run).await });
    }

    async fn closed(&self, node: MachineId, profile: uuid::Uuid, generation: i64) -> bool {
        let closing = Closing {
            profile,
            profile_generation: generation,
        };
        sh! { &self.s, |tx| browser_profiles::confirm(tx, node, closing).await }
    }

    async fn state(&self, need: Need) -> String {
        let sql = format!(
            "SELECT {} FROM goals.browser_profiles p WHERE p.profile_id = $1",
            browser_profiles::state_sql("p")
        );
        q1!(&self.s, &sql, need.profile)
    }

    /// The run as its task's card shows it.
    async fn shown(&self, run: RunId) -> Value {
        let task: uuid::Uuid = q1!(
            &self.s,
            "SELECT task_id FROM goals.runs WHERE run_id = $1",
            run.0
        );
        let item = sc! { &self.s, "alpha", |tx| goals::item(tx, task, HOUR).await }.expect("task");
        let item = serde_json::to_value(item).unwrap();
        let runs = item["task"]["runs"].as_array().expect("the task's runs");
        runs.iter()
            .find(|r| r["run"] == run.0.to_string())
            .unwrap_or_else(|| panic!("no run {run:?} in {item:#}"))
            .clone()
    }
}

async fn join(s: &Store, name: &str, browser: bool) -> MachineId {
    let mut f = facts(Os::Linux, vec![], 1, 8, 16_000);
    f.slots = 4;
    f.browser = browser;
    sh! { s, |tx| {
        let m = nodes::machine_invite(tx, name, &AgentId::new("alpha"), name, HOUR).await?.unwrap();
        nodes::machine_join(tx, name, &format!("{name}-token")).await?.unwrap();
        nodes::machine_seen(tx, m, &["codex".to_owned()], &f).await?;
        Ok(m)
    } }
}

#[tokio::test]
async fn a_held_profile_keeps_the_next_run_waiting_until_its_own_generation_is_confirmed_closed() {
    let r = Rec::new("browser_profile_lease").await;
    let (work, home) = (r.profile("work").await, r.profile("home").await);
    let (first, second) = (r.run("first", work).await, r.run("second", work).await);

    let held = r.claim(r.node).await.expect("the first run");
    assert_eq!(held.run, first);
    let lease = r.lease(&held).await;
    assert_eq!(
        (
            lease.profile,
            lease.profile_generation,
            lease.claim_generation
        ),
        (work.profile, 1, held.claim_generation)
    );
    assert_eq!(lease.sites, [SITE]);
    assert_eq!(r.state(work).await, "held");
    assert!(r.claim(r.node).await.is_none(), "one run holds a profile");
    let shown = r.shown(second).await;
    assert_eq!(
        (&shown["state"], &shown["line"]),
        (&"queued".into(), &BUSY.into())
    );
    assert_eq!(
        shown["no_node"], false,
        "a wait is not a missing machine: {shown}"
    );
    // The browser cannot be closed under a run that still holds it.
    assert!(!r.closed(r.node, work.profile, 1).await);

    r.end(first).await;
    assert_eq!(r.state(work).await, "flushing");
    let asked = sh! { &r.s, |tx| browser_profiles::flushing(tx, r.node).await };
    assert_eq!(
        asked,
        [Closing {
            profile: work.profile,
            profile_generation: 1
        }]
    );
    // The save is late. Another account's run goes on, and only this account's waits.
    let other = r.run("other account", home).await;
    assert_eq!(r.claim(r.node).await.expect("another account").run, other);
    assert!(r.claim(r.node).await.is_none());

    assert!(r.closed(r.node, work.profile, 1).await);
    let next = r.claim(r.node).await.expect("the profile is free");
    assert_eq!(next.run, second);
    assert_eq!(r.lease(&next).await.profile_generation, 2);

    // A late word of the first generation never frees the second.
    r.end(second).await;
    assert!(!r.closed(r.node, work.profile, 1).await);
    assert_eq!(r.state(work).await, "flushing");
    let stranger = join(&r.s, "stranger", true).await;
    assert!(!r.closed(stranger, work.profile, 2).await);
    assert!(r.closed(r.node, work.profile, 2).await);
    assert_eq!(r.state(work).await, "available");
}

#[tokio::test]
async fn a_run_goes_only_to_the_node_that_holds_its_profile() {
    let r = Rec::new("browser_profile_placement").await;
    let other = join(&r.s, "other", true).await;
    let need = r.profile("work").await;
    let (holder, stranger) = if need.node == r.node.0 {
        (r.node, other)
    } else {
        (other, r.node)
    };
    let run = r.run("read the orders", need).await;
    // A goal pinned to another node does not keep the run from the one that has the profile.
    ex!(&r.s, "UPDATE goals.runs SET pin = $1", stranger.0);
    assert!(r.claim(stranger).await.is_none());
    assert_eq!(r.claim(holder).await.expect("the holder").run, run);
}

/// Makes the roster exactly these machines.
async fn roster(s: &Store, machines: Value) {
    sh! { s, |tx| {
        let now = nodes::roster::current(tx).await?;
        let edit = nodes::roster::Edit::Replace(&machines);
        let written = nodes::roster::edit(tx, now.rev, edit, &json!({"kind": "test"}), "Synthetic").await?;
        assert!(matches!(written, nodes::roster::Written::Written(_)), "{written:?}");
        Ok(())
    } }
}

#[tokio::test]
async fn a_new_profile_goes_to_a_machine_that_takes_runs_and_is_no_users_computer() {
    let r = Rec::new("browser_profile_roster").await;
    let own = join(&r.s, "own", true).await;
    let place = async || sh! { &r.s, |tx| browser_profiles::place(tx).await };
    let set = async |holder: &[&str], own: &[&str]| {
        roster(
            &r.s,
            json!([
                {"name": "holder", "roles": holder, "lifecycle": "joined"},
                {"name": "own", "roles": own, "lifecycle": "joined"}
            ]),
        )
        .await;
    };
    // The name decides between equals, so "holder" would win each of these but for its role.
    let build = ["linux_build_server"];
    for roles in [
        &["user_computer"][..],
        &["main_core"],
        &["main_core", "user_computer"],
    ] {
        set(roles, &build).await;
        ex!(
            &r.s,
            "UPDATE public.nodes SET facts = facts || '{\"beside_server\": true}' WHERE node_id = $1",
            r.node.0
        );
        assert_eq!(place().await, Some(own.0), "{roles:?}");
    }
    set(&["user_computer"], &["main_core"]).await;
    assert_eq!(place().await, None, "no machine can keep a profile");
    set(&build, &build).await;
    // A node kept for tasks that name its OS would refuse most runs of the profile.
    for (kept, back) in [
        ("os_only = true", "os_only = false"),
        (
            "facts = facts || '{\"os_only\": true}'",
            "facts = facts - 'os_only'",
        ),
    ] {
        for (change, first) in [(kept, own), (back, r.node)] {
            let sql = format!("UPDATE public.nodes SET {change} WHERE node_id = $1");
            ex!(&r.s, &sql, r.node.0);
            assert_eq!(place().await, Some(first.0), "{change}");
        }
    }
    // A node one release behind gets no new run until it is upgraded, so it comes after one that does.
    ex!(
        &r.s,
        "UPDATE public.nodes SET facts = facts || '{\"no_new_work\": true}' WHERE node_id = $1",
        r.node.0
    );
    assert_eq!(place().await, Some(own.0));
    ex!(
        &r.s,
        "UPDATE public.nodes SET removed_at = now() WHERE node_id = $1",
        own.0
    );
    assert_eq!(place().await, Some(r.node.0), "better than none");
}

#[tokio::test]
async fn one_run_at_a_time_on_a_node_has_a_window_or_does_computer_work() {
    let r = Rec::new("browser_profile_screen").await;
    let headed = |n: Need| Need { headed: true, ..n };
    let (a, b, c) = (
        r.profile("a").await,
        r.profile("b").await,
        r.profile("c").await,
    );
    let window = r.run("a window", headed(a)).await;
    assert_eq!(
        r.claim(r.node).await.expect("the screen is free").run,
        window
    );
    let waits = r.run("another window", headed(b)).await;
    assert!(r.claim(r.node).await.is_none());
    assert_eq!(r.shown(waits).await["line"], SCREEN);
    let headless = r.run("no window", c).await;
    assert_eq!(
        r.claim(r.node).await.expect("needs no screen").run,
        headless
    );

    // The window is there until its browser is gone, not only until its run is over.
    r.end(window).await;
    assert!(r.claim(r.node).await.is_none());
    assert_eq!(r.shown(waits).await["line"], SCREEN);
    assert!(r.closed(r.node, a.profile, 1).await);
    assert_eq!(
        r.claim(r.node).await.expect("the screen is free").run,
        waits
    );

    // Computer work and a window share the one lock.
    ex!(
        &r.s,
        "UPDATE goals.tasks t SET needs = jsonb_set(needs - 'browser', '{joined,permissions}', '[\"accessibility\"]')
            FROM goals.runs r WHERE r.task_id = t.task_id AND r.run_id = $1",
        waits.0
    );
    ex!(
        &r.s,
        "UPDATE goals.browser_profiles SET run_id = NULL, claim_generation = NULL, expires_at = NULL WHERE run_id = $1",
        waits.0
    );
    r.run("a window beside computer work", headed(a)).await;
    assert!(r.claim(r.node).await.is_none());
    r.end(waits).await;
    assert!(r.claim(r.node).await.is_some());
}

#[tokio::test]
async fn a_run_whose_profile_went_with_its_node_says_so_and_a_new_profile_takes_its_place() {
    let r = Rec::new("browser_profile_node_gone").await;
    let work = r.profile("work").await;
    let run = r.run("read the orders", work).await;
    let next = r.run("read them again", work).await;
    r.claim(r.node).await.expect("the first run");
    // The node goes while its run holds the profile, so nobody will ever confirm the close.
    r.end(run).await;
    assert_eq!(r.shown(next).await["line"], BUSY);
    ex!(
        &r.s,
        "UPDATE public.nodes SET removed_at = now() WHERE node_id = $1",
        r.node.0
    );
    assert_eq!(r.shown(next).await["line"], GONE);

    let other = join(&r.s, "other", true).await;
    assert!(r.claim(other).await.is_none());
    let found = sc! { &r.s, "alpha", |tx| browser_profiles::find(tx, SITE, "work").await };
    assert_eq!(found, None);
    assert_eq!(r.shown(next).await["line"], GONE, "also once it is retired");
    // The first run still waits and is passed over.
    let replaced = r.run("read them there", r.profile("work").await).await;
    assert_eq!(r.claim(other).await.expect("the new profile").run, replaced);
}

#[tokio::test]
async fn an_account_has_one_profile_and_only_its_person_sees_it() {
    let r = Rec::new("browser_profile_accounts").await;
    let (work, home) = (r.profile("work").await, r.profile("home").await);
    assert_ne!(work.profile, home.profile);
    let twice =
        r.s.scoped(&AgentId::new("alpha"), async |tx| {
            browser_profiles::make(
                tx,
                &Need {
                    profile: uuid::Uuid::new_v4(),
                    ..work
                },
                "again",
                SITE,
                "work",
            )
            .await
        })
        .await;
    assert!(twice.is_err(), "one account has one profile");
    let plain =
        r.s.scoped(&AgentId::new("alpha"), async |tx| {
            let need = Need {
                profile: uuid::Uuid::new_v4(),
                ..work
            };
            browser_profiles::make(tx, &need, "plain", "http://shop.example", "plain").await
        })
        .await;
    assert!(plain.is_err(), "a site is reached over https only");
    let of = async |holder: &str| {
        r.s.scoped(&AgentId::new("alpha"), async |tx| {
            tx.query_one("SELECT set_config('lina.holder', $1, true)", &[&holder])
                .await?;
            browser_profiles::find(tx, SITE, "work").await
        })
        .await
        .unwrap()
    };
    assert_eq!(of("owner").await, Some(work));
    assert_eq!(of("roster:1").await, None);

    // The folder went with its node, so the account can have a new profile on another.
    ex!(
        &r.s,
        "UPDATE public.nodes SET removed_at = now() WHERE node_id = $1",
        work.node
    );
    assert_eq!(of("owner").await, None);
    let next = join(&r.s, "next", true).await;
    assert_eq!(r.profile("work").await.node, next.0);
}
