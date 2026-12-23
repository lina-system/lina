//! Delivery-time recheck invariants for mutable published URL results (lina#1688).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{Router, extract::State, routing::get};
use lina_core::goals::{
    self, Begun, Claim, CloseOutcome, DeliveryReadResult, DeliveryStatus, DeliveryTarget, End,
    GoalId, NewTask, Outcome, RecheckEvaluated, RunId, Standing, TaskId, TaskNeeds, check,
};
use lina_core::nodes::{self, MachineId};
use lina_core::store::{AgentId, Store};
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::{db_init, new_task, open_goal, plan, queue, shared, store};

struct PageState {
    body: RwLock<String>,
    status: RwLock<u16>,
    reads: AtomicUsize,
    publishes: AtomicUsize,
}

async fn start_page(initial_body: &str) -> (String, Arc<PageState>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(PageState {
        body: RwLock::new(initial_body.to_owned()),
        status: RwLock::new(200),
        reads: AtomicUsize::new(0),
        publishes: AtomicUsize::new(0),
    });
    let app = Router::new()
        .route(
            "/total",
            get(|State(st): State<Arc<PageState>>| async move {
                st.reads.fetch_add(1, Ordering::SeqCst);
                let code = *st.status.read().await;
                let body = st.body.read().await.clone();
                (axum::http::StatusCode::from_u16(code).unwrap(), body)
            }),
        )
        .with_state(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/total"), state, handle)
}

async fn read_controlled(target: &DeliveryTarget) -> DeliveryReadResult {
    let observed_at = goals::recheck::unix_now();
    let client = lina_core::http_client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    let reading = match client
        .get(&target.url)
        .header("cache-control", "no-cache")
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            match resp.text().await {
                Ok(body) => goals::recheck::summarize_get(target, status, &body),
                Err(_) => check::Reading::Unavailable {
                    reason: "the response body could not be read".into(),
                },
            }
        }
        Err(_) => check::Reading::Unavailable {
            reason: "the GET address could not be reached".into(),
        },
    };
    DeliveryReadResult {
        reading,
        observed_at,
    }
}

async fn unavailable_read(_target: &DeliveryTarget) -> DeliveryReadResult {
    DeliveryReadResult {
        reading: check::Reading::Unavailable {
            reason: "the GET address could not be reached".into(),
        },
        observed_at: goals::recheck::unix_now(),
    }
}

async fn join_worker(s: &Store) -> MachineId {
    let agent = AgentId::new("alpha");
    shared(s, async |tx| {
        Ok(nodes::machine_invite(
            tx,
            "box",
            &agent,
            "box",
            std::time::Duration::from_secs(600),
        )
        .await?
        .unwrap())
    })
    .await
}

async fn claim_run(s: &Store, node: MachineId, run: RunId) -> Claim {
    let claim = Claim(Uuid::new_v4());
    shared(s, async |tx| {
        let count = tx
            .execute(
                "UPDATE goals.runs SET state = 'running', node_id = $2, claim = $3,
                    claim_generation = claim_generation + 1, start_accepted = false,
                    lease_until = now() + interval '5 minutes', state_at = now()
                 WHERE run_id = $1 AND state = 'queued'",
                &[&run.0, &node.0, &claim.0],
            )
            .await?;
        assert_eq!(count, 1);
        Ok(claim)
    })
    .await
}

async fn prove_file_task(s: &Store, node: MachineId, task: TaskId) -> RunId {
    let run = queue(s, task, Some("lina-engine")).await.unwrap();
    let claim = claim_run(s, node, run).await;
    shared(s, async |tx| {
        goals::artifact_add(tx, run, Some(claim), "summary.csv", &[1; 32], 12, false).await?;
        assert!(
            goals::run_end(
                tx,
                run,
                claim,
                End {
                    cause: "exit",
                    exit_code: Some(0),
                    result: Some(
                        "result: done\nstands: Saved.\nnext: Done.\nartifacts: summary.csv\n"
                    ),
                    head: None,
                },
            )
            .await?
        );
        tx.execute(
            "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1 AND review_deadline IS NOT NULL",
            &[&run.0],
        )
        .await?;
        goals::run_check(tx, run, goals::Check::Proven).await?;
        Ok(())
    })
    .await;
    run
}

async fn prove_page_task(
    s: &Store,
    node: MachineId,
    task: TaskId,
    url: &str,
    done_when: &str,
    page: &PageState,
) -> (RunId, String, i64) {
    let run = queue(s, task, Some("lina-engine")).await.unwrap();
    let claim = claim_run(s, node, run).await;
    // Publish once and record its receipt in goals.acts.
    let content = json!({"destination": url, "total": 42});
    let new_act = goals::NewAct {
        kind: "publish",
        summary: "Publish total page",
        content: &content,
    };
    let (act_key, begun) = shared(s, async |tx| {
        goals::act_begin(tx, run, claim, new_act, async |_, _| {
            Ok(Standing::Go { floor: false })
        })
        .await
    })
    .await
    .unwrap();
    eq!(begun, Begun::Go);
    page.publishes.fetch_add(1, Ordering::SeqCst);
    let reported = shared(s, async |tx| {
        goals::act_end(
            tx,
            run,
            claim,
            &act_key,
            Outcome::Done,
            "published total=42",
        )
        .await
    })
    .await;
    eq!(reported, goals::Reported::Recorded);

    // Record the passing task-time URL check observation in goals.run_checks.
    let fp = check::fingerprint(done_when);
    let observed_at: i64 = shared(s, async |tx| {
        assert!(
            goals::run_end(
                tx,
                run,
                claim,
                End {
                    cause: "exit",
                    exit_code: Some(0),
                    result: Some("result: done\nstands: Published.\nnext: Hand off.\n"),
                    head: None,
                },
            )
            .await?
        );
        let obs = json!({"kind": "get", "status": 200, "body_matches": true});
        let at: i64 = tx
            .query_one(
                "INSERT INTO goals.run_checks
                    (run_id, node_id, end_claim, kind, fingerprint, head, deadline, observation, observed_at)
                 VALUES ($1, $2, $3, 'url', $4, NULL, now() + interval '1 minute', $5, clock_timestamp() - interval '10 seconds')
                 RETURNING floor(extract(epoch FROM observed_at))::bigint",
                &[&run.0, &node.0, &claim.0, &fp, &obs],
            )
            .await?
            .get(0);
        tx.execute(
            "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1 AND review_deadline IS NOT NULL",
            &[&run.0],
        )
        .await?;
        goals::run_check(tx, run, goals::Check::Proven).await?;
        Ok(at)
    })
    .await;
    (run, act_key, observed_at)
}

async fn goal_state(s: &Store, goal: GoalId) -> String {
    q1!(
        s,
        "SELECT state FROM goals.goals WHERE goal_id = $1",
        goal.0
    )
}

async fn task_state(s: &Store, task: TaskId) -> String {
    q1!(
        s,
        "SELECT state FROM goals.tasks WHERE task_id = $1",
        task.0
    )
}

async fn run_state(s: &Store, run: RunId) -> String {
    q1!(s, "SELECT state FROM goals.runs WHERE run_id = $1", run.0)
}

async fn outgoing_goal_end_count(s: &Store, goal: GoalId) -> i64 {
    let key = format!("goal_end:{}", goal.0);
    q1!(
        s,
        "SELECT count(*) FROM public.outgoing WHERE once_key = $1",
        key
    )
}

async fn act_counts(s: &Store, task: TaskId) -> (i64, i64, String) {
    shared(s, async |tx| {
        let row = tx
            .query_one(
                "SELECT (SELECT count(*) FROM goals.acts WHERE task_id = $1),
                        (SELECT count(*) FROM goals.act_attempts h JOIN goals.acts a USING (act_id) WHERE a.task_id = $1),
                        (SELECT state FROM goals.acts WHERE task_id = $1 LIMIT 1)",
                &[&task.0],
            )
            .await?;
        Ok((row.get(0), row.get(1), row.get(2)))
    })
    .await
}

async fn task_item_json(s: &Store, task: TaskId) -> Value {
    let item = shared(s, async |tx| {
        goals::item(tx, task.0, std::time::Duration::ZERO).await
    })
    .await
    .unwrap();
    serde_json::to_value(item).unwrap()
}

#[tokio::test]
async fn replaced_total_blocks_closure_without_invalidating_verified_file() {
    let (url, page, server) = start_page("total=42").await;
    let db = db_init("recheck_mismatch", &["alpha"]);
    let s = store(&db, 4).await;
    let node = join_worker(&s).await;
    let goal = open_goal(&s, "alpha", "Publish total", None).await;
    let done_when = json!({"url": {"url": url, "status": 200, "body": "total=42"}}).to_string();

    let file_task = NewTask {
        done_when: r#"{"nonempty_files":["summary.csv"]}"#.into(),
        ..new_task("Export summary", &[])
    };
    let page_task = NewTask {
        done_when: done_when.clone(),
        needs: TaskNeeds {
            at_delivery: true,
            ..Default::default()
        },
        ..new_task("Publish total page", &[])
    };
    let ids = plan(&s, goal, &[file_task, page_task]).await;
    let file_run = prove_file_task(&s, node, ids[0]).await;
    let (page_run, _act_key, check_at) =
        prove_page_task(&s, node, ids[1], &url, &done_when, &page).await;

    // Direct goal_done must never bypass the live delivery recheck for an at_delivery URL task.
    let bypassed = shared(&s, async |tx| {
        goals::goal_done(tx, goal, Some("Done"), &[], &[]).await
    })
    .await;
    ok!(!bypassed);
    eq!(goal_state(&s, goal).await, "open");

    // Mutate the total at the same address without any user correction.
    *page.body.write().await = "total=99".into();
    let outcome = goals::goal_close_with(
        &s,
        goal,
        Some("Published total 42"),
        &[],
        &[],
        read_controlled,
    )
    .await
    .unwrap();
    let CloseOutcome::Blocked { summary, tasks } = outcome else {
        panic!("expected blocked close after page drift");
    };
    ok!(summary.contains("mismatch"), "{summary}");
    ok!(summary.contains("do not republish"), "{summary}");
    eq!(tasks.len(), 1);
    eq!(tasks[0].check.status, DeliveryStatus::Mismatch);
    eq!(
        tasks[0].check.last_observation,
        Some(check::Reading::Get {
            status: 200,
            body_matches: false,
        })
    );
    ok!(tasks[0].check.last_observed_at.unwrap() >= check_at);

    // Goal remains open, no success is sent, original run_checks and separate verified file stay valid.
    eq!(goal_state(&s, goal).await, "open");
    eq!(outgoing_goal_end_count(&s, goal).await, 0);
    eq!(goals::ends(&s, false).await.len(), 0);
    eq!(task_state(&s, ids[0]).await, "done");
    eq!(run_state(&s, file_run).await, "proven");
    let file_artifacts: i64 = q1!(
        &s,
        "SELECT count(*) FROM goals.artifacts WHERE run_id = $1 AND name = 'summary.csv' AND bytes = 12",
        file_run.0
    );
    eq!(file_artifacts, 1);
    eq!(task_state(&s, ids[1]).await, "done");
    eq!(run_state(&s, page_run).await, "proven");

    let original_obs: Value = q1!(
        &s,
        "SELECT observation FROM goals.run_checks WHERE run_id = $1",
        page_run.0
    );
    eq!(
        original_obs,
        json!({"kind": "get", "status": 200, "body_matches": true})
    );
    let shown = task_item_json(&s, ids[1]).await;
    eq!(shown["task"]["delivery_check"]["status"], "mismatch");
    eq!(
        shown["task"]["delivery_check"]["last_observation"],
        json!({"kind": "get", "status": 200, "body_matches": false})
    );
    eq!(page.publishes.load(Ordering::SeqCst), 1);
    eq!(act_counts(&s, ids[1]).await, (1, 1, "done".into()));

    // A repeated identical mismatch updates timestamps without resetting wake_tries.
    shared(&s, async |tx| {
        tx.execute(
            "UPDATE goals.goals SET wake_tries = 2 WHERE goal_id = $1",
            &[&goal.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let repeat = goals::recheck_with(&s, goal, async |t| {
        let mut res = read_controlled(t).await;
        res.observed_at = tasks[0].check.last_observed_at.unwrap() + 10;
        res
    })
    .await
    .unwrap();
    ok!(matches!(repeat, RecheckEvaluated::Blocked { .. }));
    let tries: i64 = q1!(
        &s,
        "SELECT wake_tries::bigint FROM goals.goals WHERE goal_id = $1",
        goal.0
    );
    eq!(tries, 2);
    let refreshed_needs: Value = q1!(
        &s,
        "SELECT needs FROM goals.tasks WHERE task_id = $1",
        ids[1].0
    );
    let refreshed: TaskNeeds = serde_json::from_value(refreshed_needs).unwrap();
    eq!(
        refreshed.delivery_check.unwrap().last_observed_at,
        Some(tasks[0].check.last_observed_at.unwrap() + 10)
    );
    server.abort();
}

#[tokio::test]
async fn unavailable_read_preserves_last_observation_and_restored_recheck_delivers_once_across_restart()
 {
    let (url, page, server) = start_page("total=42").await;
    let db = db_init("recheck_unavail_restart", &["alpha"]);
    let s = store(&db, 4).await;
    let node = join_worker(&s).await;
    let goal = open_goal(&s, "alpha", "Publish total", None).await;
    let done_when = json!({"url": {"url": url, "status": 200, "body": "total=42"}}).to_string();

    let file_task = NewTask {
        done_when: r#"{"nonempty_files":["summary.csv"]}"#.into(),
        ..new_task("Export summary", &[])
    };
    let page_task = NewTask {
        done_when: done_when.clone(),
        needs: TaskNeeds {
            at_delivery: true,
            ..Default::default()
        },
        ..new_task("Publish total page", &[])
    };
    let ids = plan(&s, goal, &[file_task, page_task]).await;
    let file_run = prove_file_task(&s, node, ids[0]).await;
    let (page_run, _act_key, task_check_at) =
        prove_page_task(&s, node, ids[1], &url, &done_when, &page).await;

    // 1. First make the delivery read unavailable immediately: preserves task-time observation & time.
    let outcome = goals::goal_close_with(
        &s,
        goal,
        Some("Published total 42"),
        &[],
        &[],
        unavailable_read,
    )
    .await
    .unwrap();
    let CloseOutcome::Blocked { summary, tasks } = outcome else {
        panic!("expected blocked close on unavailable read");
    };
    ok!(summary.contains("unconfirmed"), "{summary}");
    eq!(tasks[0].check.status, DeliveryStatus::Unconfirmed);
    eq!(
        tasks[0].check.last_observation,
        Some(check::Reading::Get {
            status: 200,
            body_matches: true,
        })
    );
    eq!(tasks[0].check.last_observed_at, Some(task_check_at));
    eq!(goal_state(&s, goal).await, "open");
    eq!(outgoing_goal_end_count(&s, goal).await, 0);

    // 2. Simulate restart: preserved unconfirmed status, observation, timestamp, and act receipt survive.
    drop(s);
    let s = store(&db, 4).await;
    eq!(goal_state(&s, goal).await, "open");
    let shown = task_item_json(&s, ids[1]).await;
    eq!(shown["task"]["delivery_check"]["status"], "unconfirmed");
    eq!(
        shown["task"]["delivery_check"]["last_observation"],
        json!({"kind": "get", "status": 200, "body_matches": true})
    );
    eq!(
        shown["task"]["delivery_check"]["last_observed_at"],
        json!(task_check_at)
    );
    eq!(act_counts(&s, ids[1]).await, (1, 1, "done".into()));
    eq!(page.publishes.load(Ordering::SeqCst), 1);

    // Check the rendered summary line preserves unconfirmed status, observation, and UTC timestamp.
    let stored_needs: Value = q1!(
        &s,
        "SELECT needs FROM goals.tasks WHERE task_id = $1",
        ids[1].0
    );
    let stored_check: TaskNeeds = serde_json::from_value(stored_needs).unwrap();
    let line = goals::recheck::format_line(stored_check.delivery_check.as_ref().unwrap());
    ok!(line.contains("unconfirmed"), "{line}");
    ok!(line.contains("HTTP 200 (body matched)"), "{line}");

    // 3. Record a mismatch, then another unavailable read: the mismatch observation & time are preserved.
    *page.body.write().await = "total=77".into();
    let mismatch = goals::recheck_with(&s, goal, read_controlled)
        .await
        .unwrap();
    let RecheckEvaluated::Blocked { tasks: mtasks, .. } = mismatch else {
        panic!("expected mismatch");
    };
    let mismatch_at = mtasks[0].check.last_observed_at.unwrap();
    let unavail_after = goals::recheck_with(&s, goal, unavailable_read)
        .await
        .unwrap();
    let RecheckEvaluated::Blocked { tasks: utasks, .. } = unavail_after else {
        panic!("expected unconfirmed");
    };
    eq!(utasks[0].check.status, DeliveryStatus::Unconfirmed);
    eq!(
        utasks[0].check.last_observation,
        Some(check::Reading::Get {
            status: 200,
            body_matches: false,
        })
    );
    eq!(utasks[0].check.last_observed_at, Some(mismatch_at));

    // 4. Restore the expected value, restart again, recheck and deliver once without republishing.
    *page.body.write().await = "total=42".into();
    drop(s);
    let s = store(&db, 4).await;
    let closed = goals::goal_close_with(
        &s,
        goal,
        Some("Published total 42"),
        &[],
        &[],
        read_controlled,
    )
    .await
    .unwrap();
    ok!(matches!(closed, CloseOutcome::Closed));
    eq!(goal_state(&s, goal).await, "done");
    eq!(outgoing_goal_end_count(&s, goal).await, 1);
    eq!(run_state(&s, file_run).await, "proven");
    eq!(run_state(&s, page_run).await, "proven");
    eq!(page.publishes.load(Ordering::SeqCst), 1);
    eq!(act_counts(&s, ids[1]).await, (1, 1, "done".into()));
    let shown = task_item_json(&s, ids[1]).await;
    eq!(shown["task"]["delivery_check"]["status"], "confirmed");

    // 5. Deliver completion notice once, including across restart and repeated close attempts.
    let first_delivery = goals::ends(&s, false).await;
    eq!(first_delivery.len(), 1);
    drop(s);
    let s = store(&db, 4).await;
    eq!(goals::ends(&s, false).await.len(), 0);
    let repeat_close = goals::goal_close_with(
        &s,
        goal,
        Some("Published total 42"),
        &[],
        &[],
        read_controlled,
    )
    .await
    .unwrap();
    ok!(matches!(repeat_close, CloseOutcome::NotOpen));
    eq!(outgoing_goal_end_count(&s, goal).await, 1);
    eq!(page.publishes.load(Ordering::SeqCst), 1);
    eq!(act_counts(&s, ids[1]).await, (1, 1, "done".into()));
    server.abort();
}

#[tokio::test]
async fn snapshot_url_and_replacement_keep_original_scope() {
    let (url, page, server) = start_page("total=42").await;
    let db = db_init("recheck_scope", &["alpha"]);
    let s = store(&db, 4).await;
    let node = join_worker(&s).await;

    // A URL task without at_delivery is a historical snapshot and closes even after the page changes.
    let snapshot_goal = open_goal(&s, "alpha", "Snapshot check", None).await;
    let done_when = json!({"url": {"url": url, "status": 200, "body": "total=42"}}).to_string();
    let snap_task = NewTask {
        done_when: done_when.clone(),
        ..new_task("Check historical page", &[])
    };
    let snap_ids = plan(&s, snapshot_goal, &[snap_task]).await;
    prove_page_task(&s, node, snap_ids[0], &url, &done_when, &page).await;
    *page.body.write().await = "total=99".into();
    let reads_before = page.reads.load(Ordering::SeqCst);
    let closed = shared(&s, async |tx| {
        goals::goal_done(tx, snapshot_goal, Some("Snapshot recorded"), &[], &[]).await
    })
    .await;
    ok!(closed);
    eq!(goal_state(&s, snapshot_goal).await, "done");
    eq!(page.reads.load(Ordering::SeqCst), reads_before);

    // Replacing an at_delivery task with a snapshot task transfers the contract cleanly.
    let replaced_goal = open_goal(&s, "alpha", "Replaced mutable page", None).await;
    let old_task = NewTask {
        done_when: done_when.clone(),
        needs: TaskNeeds {
            at_delivery: true,
            ..Default::default()
        },
        ..new_task("Mutable total", &[])
    };
    let old_ids = plan(&s, replaced_goal, &[old_task]).await;
    prove_page_task(&s, node, old_ids[0], &url, &done_when, &page).await;
    let replacement_task = NewTask {
        done_when: r#"{"nonempty_files":["summary.csv"]}"#.into(),
        needs: TaskNeeds {
            replaces: Some(1),
            ..Default::default()
        },
        ..new_task("Archived snapshot", &[])
    };
    let new_ids = plan(&s, replaced_goal, &[replacement_task]).await;
    prove_file_task(&s, node, new_ids[0]).await;
    let closed = shared(&s, async |tx| {
        goals::goal_done(tx, replaced_goal, Some("Snapshot delivered"), &[], &[]).await
    })
    .await;
    ok!(closed);
    eq!(goal_state(&s, replaced_goal).await, "done");

    // Unauthorized read (HTTP 401) is caught as mismatch, never accepted as passing.
    let auth_goal = open_goal(&s, "alpha", "Auth checked page", None).await;
    let auth_task = NewTask {
        done_when: done_when.clone(),
        needs: TaskNeeds {
            at_delivery: true,
            ..Default::default()
        },
        ..new_task("Protected page", &[])
    };
    let auth_ids = plan(&s, auth_goal, &[auth_task]).await;
    prove_page_task(&s, node, auth_ids[0], &url, &done_when, &page).await;
    *page.status.write().await = 401;
    let auth_outcome =
        goals::goal_close_with(&s, auth_goal, Some("Done"), &[], &[], read_controlled)
            .await
            .unwrap();
    let CloseOutcome::Blocked { tasks, .. } = auth_outcome else {
        panic!("expected 401 mismatch to block closure");
    };
    eq!(tasks[0].check.status, DeliveryStatus::Mismatch);
    eq!(
        tasks[0].check.last_observation,
        Some(check::Reading::Get {
            status: 401,
            body_matches: false,
        })
    );
    eq!(goal_state(&s, auth_goal).await, "open");
    eq!(outgoing_goal_end_count(&s, auth_goal).await, 0);
    server.abort();
}
