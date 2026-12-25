//! A silent node is one incident, busy or idle (lina#1589).

use std::time::{Duration, SystemTime};

use lina_core::goals::{NewTodo, OpenedBy};
use lina_core::nodes;
use lina_core::store::AgentId;
use serde_json::json;
use tokio_postgres::NoTls;

use super::super::{Harness, MachineId, Scratch, TaskOpts, eventually, goals, run_state};
use super::{Core, StatusCode, capacity, gated, owner_args, report, send};

const HOLD: Duration = Duration::from_secs(1800);

/// The key of each alert, oldest first, and whether it is open.
async fn alerts(h: &Harness) -> Vec<(String, bool)> {
    h.shared(async |tx| {
        let sql = "SELECT once_key, resolved_at IS NULL FROM public.outgoing WHERE kind = 'risk'
            ORDER BY created_at, once_key";
        let rows = tx.query(sql, &[]).await?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    })
    .await
}

/// The stored contact of a node in microseconds, and the key of a silence that began at it.
async fn contact(h: &Harness, id: MachineId) -> (i64, String) {
    h.shared(async |tx| {
        let sql = "SELECT (extract(epoch FROM seen_at) * 1000000)::bigint FROM public.nodes WHERE node_id = $1";
        let at: i64 = tx.query_one(sql, &[&id.0]).await?.get(0);
        Ok((at, format!("node_quiet:{}:{at}", id.0)))
    })
    .await
}

async fn count(h: &Harness, sql: &str) -> i64 {
    h.shared(async |tx| Ok(tx.query_one(sql, &[]).await?.get(0)))
        .await
}

fn restart(h: Harness, args: &[&str], gate: &Scratch) -> Harness {
    let mut all: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    all.extend(owner_args(&gate.0));
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    // The old core holds the store until it ends.
    drop(h.core);
    let core = Core::start_with_args(&h.db, &h.magpie, &all);
    Harness { core, ..h }
}

#[tokio::test]
async fn an_idle_and_a_busy_silent_node_are_one_incident_each_and_open_no_question() {
    let h = Harness::new("quiettwo").await;
    let (idle, idle_token) = h.join("idle").await;
    let (busy, busy_token) = h.join("busy").await;
    let (idle_node, busy_node) = (h.scripted(&idle_token), h.scripted(&busy_token));
    let mut held: Vec<(String, String)> = Vec::new();
    for title in ["One", "Two", "Three"] {
        h.queue_one(title, TaskOpts::default()).await;
        let claims: Vec<(&str, &str)> = held.iter().map(|(r, c)| (&**r, &**c)).collect();
        let run = busy_node.poll(1, &claims).await["run"].clone();
        let text = |key: &str| run[key].as_str().unwrap().to_owned();
        held.push((text("run"), text("claim")));
    }
    assert_eq!(send(&idle_node, &report()).await, StatusCode::OK);
    h.shared(async |tx| {
        let question = NewTodo {
            goal: None,
            task: None,
            what: "Which cover?",
            why: "",
            recommend: "",
            material: "",
            once_key: None,
            options: &[],
            due: None,
            judgement: false,
            held: false,
            opened_by: OpenedBy::Agent,
        };
        goals::todo_open(tx, &AgentId::new("alpha"), question).await
    })
    .await
    .unwrap();

    let later = SystemTime::now() + HOLD * 2;
    let look = async || {
        h.shared(async |tx| {
            goals::runs_recover_quiet(tx, later, HOLD).await?;
            nodes::nodes_record_quiet(tx, later, HOLD).await
        })
        .await;
    };
    look().await;
    look().await;
    let mut expected = [contact(&h, idle).await.1, contact(&h, busy).await.1].map(|k| (k, true));
    expected.sort();
    let mut found = alerts(&h).await;
    found.sort();
    assert_eq!(found, expected);
    let lost = "SELECT count(*) FROM goals.decisions WHERE data ->> 'kind' = 'node_quiet'";
    assert_eq!(count(&h, lost).await, 3);
    assert_eq!(count(&h, "SELECT count(*) FROM goals.todos").await, 1);

    // A report with no room is a contact all the same. It ends the silence of its own node alone.
    let silence = contact(&h, idle).await;
    let mut full = report();
    full["live"]["avail_memory_mib"] = json!(0);
    full["live"]["avail_cpus"] = json!(0);
    full["live"]["pressure"] = json!("drain");
    assert_eq!(send(&idle_node, &full).await, StatusCode::OK);
    let back = contact(&h, idle).await;
    assert!(back.0 > silence.0);
    let open: Vec<String> = alerts(&h)
        .await
        .into_iter()
        .filter_map(|(key, open)| open.then_some(key))
        .collect();
    assert_eq!(open, [contact(&h, busy).await.1]);

    look().await;
    look().await;
    let all = alerts(&h).await;
    assert_eq!(all.len(), 3);
    assert_eq!(all[2], (back.1, true));
}

#[tokio::test]
async fn the_core_keeps_the_last_contact_and_its_incident_together_and_tells_it_once() {
    let args = ["--lease", "1", "--hold", "1", "--goal-driver", "on"];
    let (h, gate) = gated("quietrollback", &args).await;
    let (owner, connection) = tokio_postgres::connect(&h.db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    // A sequence is not rolled back, so it counts the alerts that could not be written.
    owner
        .batch_execute(
            "CREATE SEQUENCE public.refused_alerts;
            GRANT USAGE ON SEQUENCE public.refused_alerts TO lina_app;
            CREATE FUNCTION public.refuse_alert() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
                PERFORM nextval('public.refused_alerts');
                RAISE EXCEPTION 'no alert is written in this test';
            END $$;
            CREATE TRIGGER refuse_alert BEFORE INSERT ON public.outgoing FOR EACH ROW
                WHEN (NEW.kind = 'risk') EXECUTE FUNCTION public.refuse_alert();",
        )
        .await
        .unwrap();
    let (id, token) = h.join("box").await;
    let node = h.scripted(&token);
    assert_eq!(send(&node, &report()).await, StatusCode::OK);
    let first = contact(&h, id).await.0;
    // Only the first report of a core is stored, so the last contact is still in memory alone.
    assert_eq!(send(&node, &report()).await, StatusCode::OK);
    assert_eq!(contact(&h, id).await.0, first);

    eventually("the core never tried to write the alert", async || {
        let tried: bool = owner
            .query_one("SELECT is_called FROM public.refused_alerts", &[])
            .await
            .unwrap()
            .get(0);
        tried.then_some(())
    })
    .await;
    assert_eq!(contact(&h, id).await.0, first);
    assert_eq!(count(&h, "SELECT count(*) FROM talk.notices").await, 0);

    owner
        .batch_execute("DROP TRIGGER refuse_alert ON public.outgoing")
        .await
        .unwrap();
    let told = eventually("the silent node was not told", async || {
        Some(alerts(&h).await).filter(|a| !a.is_empty())
    })
    .await;
    let (last, key) = contact(&h, id).await;
    assert!(last > first);
    assert_eq!(told, [(key.clone(), true)]);

    // After a restart the same look that finds a second silent node finds the first one again.
    let h = restart(h, &args, &gate);
    let (_, token) = h.join("other").await;
    assert_eq!(send(&h.scripted(&token), &report()).await, StatusCode::OK);
    let told = eventually("the second silent node was not told", async || {
        Some(alerts(&h).await).filter(|a| a.len() > 1)
    })
    .await;
    assert_eq!(told.len(), 2);
    assert_eq!(told[0], (key, true));
}

#[tokio::test]
async fn a_core_that_restarted_tells_of_a_node_only_once_it_has_missed_it_for_the_whole_silence() {
    let (h, gate) = gated("quietstart", &[]).await;
    let (id, token) = h.join("box").await;
    let node = h.scripted(&token);
    let mut runs = Vec::new();
    let mut held: Vec<(String, String)> = Vec::new();
    for title in ["One", "Two"] {
        runs.push(h.queue_one(title, TaskOpts::default()).await.2);
        let claims: Vec<(&str, &str)> = held.iter().map(|(r, c)| (&**r, &**c)).collect();
        let run = node.poll(1, &claims).await["run"].clone();
        let text = |key: &str| run[key].as_str().unwrap().to_owned();
        held.push((text("run"), text("claim")));
    }
    let lease = async |h: &Harness, run: usize, ends: &str| {
        let sql =
            "UPDATE goals.runs SET lease_until = now() + $2::text::interval WHERE run_id = $1";
        let changed = h
            .shared(async |tx| Ok(tx.execute(sql, &[&runs[run].0, &ends]).await?))
            .await;
        assert_eq!(changed, 1);
    };
    lease(&h, 0, "-2100 seconds").await;
    lease(&h, 1, "1 hour").await;
    // The node was connected for a day. Only its first contact is stored, whenever the last one was.
    h.shared(async |tx| {
        let sql = "UPDATE public.nodes SET seen_at = now() - interval '1 day' WHERE node_id = $1 AND seen_current";
        assert_eq!(tx.execute(sql, &[&id.0]).await?, 1);
        Ok(())
    })
    .await;
    let (_, key) = contact(&h, id).await;

    let args = ["--lease", "1", "--hold", "1800", "--goal-driver", "on"];
    let h = restart(h, &args, &gate);
    // Each look recovers lost runs before it looks for silent nodes, so a second recovery proves one whole look.
    let recovered = async |run: usize| {
        eventually("the lost run was not recovered", async || {
            (run_state(&h.store, runs[run]).await == "cancelled").then_some(())
        })
        .await;
    };
    recovered(0).await;
    lease(&h, 1, "-2100 seconds").await;
    recovered(1).await;
    assert_eq!(alerts(&h).await, []);

    // A node that stays away is told all the same, by the contact that is stored and not by the start of the core.
    let args = ["--lease", "1", "--hold", "1", "--goal-driver", "on"];
    let h = restart(h, &args, &gate);
    let told = eventually("the silent node was not told", async || {
        Some(alerts(&h).await).filter(|a| !a.is_empty())
    })
    .await;
    assert_eq!(told, [(key.clone(), true)]);
    assert_eq!(contact(&h, id).await.1, key);
    // The person reads the time of the newest report that is stored, as on the node's page.
    let shown = "SELECT count(*) FROM public.outgoing o, public.nodes n WHERE o.kind = 'risk'
        AND o.title LIKE '%' || to_char(greatest(n.seen_at, n.contact_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') || ' UTC%'";
    assert_eq!(count(&h, shown).await, 1);
}

/// Loaded into a core, this moves its wall clock on by a day once the file `WOKEN` names exists. Its monotonic clock
/// stays as it is, as after a sleep of the host.
#[cfg(target_os = "linux")]
const SLEPT: &str = r#"
#define _GNU_SOURCE
#include <errno.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
int clock_gettime(clockid_t id, struct timespec *at) {
    int done = syscall(SYS_clock_gettime, id, at), kept = errno;
    const char *woken = getenv("WOKEN");
    if (!done && id == CLOCK_REALTIME && woken && !access(woken, F_OK)) at->tv_sec += 86400;
    errno = kept;
    return done;
}
"#;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_core_whose_host_slept_tells_of_a_node_only_once_it_has_missed_it_for_the_whole_silence()
{
    let silence = Duration::from_secs(15);
    let dir = Scratch::new("quietslept-clock");
    let path = |name: &str| dir.0.join(name).to_str().unwrap().to_owned();
    let (source, clock, woken) = (path("clock.c"), path("clock.so"), path("woken"));
    std::fs::write(&source, SLEPT).unwrap();
    let built = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-o", &clock, &source])
        .status()
        .unwrap();
    assert!(built.success());
    let h = Harness::start("quietslept", |db, magpie| {
        let vars = [("LD_PRELOAD", &*clock), ("WOKEN", &*woken)];
        let args = ["--lease", "1", "--hold", "14", "--goal-driver", "on"];
        Core::launch(db, magpie, &vars, &args)
    })
    .await;
    h.db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let told = async |count: usize| {
        eventually("the silent node was not told", async || {
            Some(alerts(&h).await).filter(|a| a.len() >= count)
        })
        .await
    };

    // The alert of the first node shows that this core has listened for a whole silence before its host sleeps.
    let (gone, token) = h.join("gone").await;
    assert_eq!(send(&h.scripted(&token), &report()).await, StatusCode::OK);
    let first = told(1).await;
    assert_eq!(first, [(contact(&h, gone).await.1, true)]);

    let (id, token) = h.join("box").await;
    assert_eq!(send(&h.scripted(&token), &report()).await, StatusCode::OK);
    let woke = std::time::Instant::now();
    std::fs::write(&woken, "").unwrap();
    let both = told(2).await;
    let missed = woke.elapsed();
    assert_eq!(both, [first[0].clone(), (contact(&h, id).await.1, true)]);
    assert!(missed >= silence, "told {missed:?} after the host woke");
}

#[tokio::test]
async fn a_lost_run_counts_its_quiet_time_from_the_lease_and_not_from_a_stored_first_contact() {
    let (h, gate) = gated("quietlease", &[]).await;
    let (id, token) = h.join("box").await;
    let (goal, _, run) = h.queue_one("Build", TaskOpts::default()).await;
    let given = h.scripted(&token).poll_and_start(capacity(8192)).await;
    assert_eq!(given["run"]["run"], json!(run.0));
    let args = ["--lease", "1", "--hold", "1800", "--goal-driver", "on"];
    h.shared(async |tx| {
        let stored = "UPDATE public.nodes SET seen_at = now() - interval '1 day' WHERE node_id = $1 AND seen_current";
        assert_eq!(tx.execute(stored, &[&id.0]).await?, 1);
        tx.execute("UPDATE goals.runs SET state_at = now() - interval '1 day', lease_until = now() - interval '2100 seconds' WHERE run_id = $1", &[&run.0]).await?;
        Ok(())
    })
    .await;
    let h = restart(h, &args, &gate);
    eventually("the lost run was not recovered", async || {
        (run_state(&h.store, run).await == "cancelled").then_some(())
    })
    .await;
    let quiet: i64 = h
        .shared(async |tx| {
            let sql = "SELECT (data ->> 'quiet_seconds')::bigint FROM goals.decisions
                WHERE goal_id = $1 AND data ->> 'kind' = 'node_quiet'";
            Ok(tx.query_one(sql, &[&goal.0]).await?.get(0))
        })
        .await;
    assert!((2100..2220).contains(&quiet), "{quiet}");
}
