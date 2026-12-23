//! Detached background jobs, delivery boundaries, idle coalescing, cancellation, replacement, and restarts (lina#1999).

use std::time::SystemTime;

use lina_core::store::{AgentId, Store};
use lina_core::talk::background::{self, Background};
use serde_json::json;
use uuid::Uuid;

use super::magpie::Magpie;
use super::server::{Core, TOKEN};
use super::support;
use super::{StandIn, alpha, answer_frame, api, client, owner_client, scalar, wait_until};

async fn talk_history(core: &Core) -> String {
    let resp = client()
        .get(format!("{}/agents/alpha/talk", api(core)))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    resp.text().await.unwrap()
}

async fn send_talk(core: &Core, text: &str) -> String {
    let resp = client()
        .post(format!("{}/agents/alpha/talk", api(core)))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": text}], "after_this": true}))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    resp.text().await.unwrap()
}

async fn start_server(name: &str, stand_in: &StandIn) -> (support::Database, Magpie, Core, Store) {
    let db = support::database(&format!("engine_bg_{name}"));
    alpha(&db);
    let magpie = Magpie::start(Vec::new());
    let core = stand_in.core(&db, &magpie, &[]);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    (db, magpie, core, store)
}

#[tokio::test]
async fn delayed_result_delivers_once_after_new_message_without_goal_or_task_log() {
    let stand_in = StandIn::new("engine-bg", "delayed");
    let (db, _magpie, core, store) = start_server("delayed", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");

    // Turn 1 opens with async_jobs enabled, starts a real detached subagent process blocked on a
    // release file, and completes immediately while the subagent keeps running.
    let release_file = stand_in.home.join("release-detached");
    let _ = std::fs::remove_file(&release_file);
    let subagent_line = json!({
        "type": "message",
        "id": "sub1",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "PG 18 adds eager freezing and skip scans."}]}
    })
    .to_string();
    let detached_task = format!(
        "await:{}",
        json!([
            {"type": "wait", "file": release_file.to_str().unwrap()},
            {"type": "line", "line": subagent_line},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ])
    );
    stand_in.next(&[
        json!({
            "type": "detach_task",
            "id": "d1",
            "call": "call_detach",
            "label": "Compare databases",
            "task": detached_task,
            "context": ""
        }),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a1", Some(1), "Started that comparison in the background."),
    ]);
    let _ = send_talk(&core, "Compare PG 17 and PG 18 vacuum changes.").await;
    wait_until("turn 1 completes", async || {
        let count: i64 = scalar(
            &owner,
            "SELECT count(*) FROM talk.turns WHERE state = 'complete'",
            &[],
        )
        .await;
        (count == 1).then_some(())
    })
    .await;

    let open = stand_in.of("open").into_iter().next().unwrap();
    assert_eq!(open["async_jobs"], true);
    let accepted = stand_in.of("detach_accepted").into_iter().next().unwrap();
    let job_id = Uuid::parse_str(accepted["job_id"].as_str().unwrap()).unwrap();
    assert_eq!(
        background::job(&store, &agent, job_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "running"
    );

    // No goal or worker created for a detached subagent.
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM goals.goals", &[]).await,
        0
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM goals.runs", &[]).await,
        0
    );

    // Conversation keeps accepting input: Turn 2 starts and waits for background_result.
    let conv: Uuid = scalar(
        &owner,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
        &[],
    )
    .await;
    stand_in.next(&[
        json!({"type": "wait", "for": "background_result"}),
        answer_frame(
            "a2",
            Some(2),
            "Here is the comparison alongside your second question.",
        ),
    ]);
    let url = format!("{}/agents/alpha/talk", api(&core));
    let turn2 = tokio::spawn(async move {
        let resp = client()
            .post(url)
            .header("x-lina-token", TOKEN)
            .json(&json!({"parts": [{"type": "text", "text": "Quick second question while that runs"}], "after_this": true}))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success(), "{}", resp.status());
        resp.text().await.unwrap()
    });
    wait_until("turn 2 starts", async || {
        (scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.turns WHERE state = 'running'",
            &[],
        )
        .await
            == 1)
            .then_some(())
    })
    .await;
    let turn2_id: Uuid = scalar(
        &owner,
        "SELECT turn_id FROM talk.turns WHERE state = 'running' ORDER BY seq DESC LIMIT 1",
        &[],
    )
    .await;

    // Seed an in-flight parent tool call; finishing the detached job must not mark it `unknown`.
    let turn1_id: Uuid = scalar(
        &owner,
        "SELECT turn_id FROM talk.turns ORDER BY seq LIMIT 1",
        &[],
    )
    .await;
    owner
        .execute(
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name)
             VALUES ($1, 'parent-inflight', 'alpha', $2, 'staged', 'search')",
            &[&conv, &turn1_id],
        )
        .await
        .unwrap();

    // Release the detached subagent while Turn 2 is running; core observes, queues, pushes, and records delivered_at.
    std::fs::write(&release_file, "go").unwrap();
    let rec = wait_until("detached result delivered to running turn 2", async || {
        let rec = background::job(&store, &agent, job_id).await.unwrap()?;
        (rec.state == "delivered").then_some(rec)
    })
    .await;
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'parent-inflight'",
            &[],
        )
        .await,
        "staged"
    );
    let stream = tokio::time::timeout(super::WAIT, turn2)
        .await
        .expect("turn 2 stream finished")
        .unwrap();
    assert!(stream.contains("event: run.completed"), "{stream}");
    let pushed = stand_in.of("background_result").into_iter().next().unwrap();
    assert_eq!(pushed["items"][0]["id"], job_id.to_string());
    assert_eq!(rec.delivery_turn_id, Some(turn2_id));
    assert!(rec.observed_at.is_some() && rec.queued_at.is_some() && rec.delivered_at.is_some());
    assert!(rec.observed_at.unwrap() <= rec.queued_at.unwrap());
    assert!(rec.queued_at.unwrap() <= rec.delivered_at.unwrap());
    // Delivered once: pending query is now empty.
    assert!(
        background::pending_for_conversation(&store, &agent, conv)
            .await
            .unwrap()
            .is_empty()
    );
    // Internal task log is never exposed in user-facing history.
    let shown = talk_history(&core).await;
    assert!(!shown.contains(&job_id.to_string()));
    assert!(!shown.contains("Compare databases (completed):"));
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM goals.goals", &[]).await,
        0
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM goals.runs", &[]).await,
        0
    );
}

#[tokio::test]
async fn multiple_results_while_idle_trigger_one_wake_and_record_all_times() {
    let stand_in = StandIn::new("engine-bg", "coalesce");
    let (db, _magpie, core, store) = start_server("coalesce", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    let user_line = json!({
        "type": "message",
        "id": "u1",
        "message": {"role": "user", "content": [{"type": "text", "text": "opener"}]}
    })
    .to_string();
    stand_in.every(&[
        json!({"type": "line", "line": user_line}),
        answer_frame("a1", Some(1), "Summary ready."),
    ]);

    let _ = send_talk(&core, "Hello").await;
    wait_until("turn 1 completes", async || {
        (scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.turns WHERE state = 'complete'",
            &[],
        )
        .await
            == 1)
            .then_some(())
    })
    .await;
    let conv: Uuid = scalar(
        &owner,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
        &[],
    )
    .await;
    let turn1: Uuid = scalar(
        &owner,
        "SELECT turn_id FROM talk.turns ORDER BY seq LIMIT 1",
        &[],
    )
    .await;

    let j1 = background::start_job(&store, &agent, conv, turn1, None, "c1", "First check")
        .await
        .unwrap();
    let j2 = background::start_job(&store, &agent, conv, turn1, None, "c2", "Second check")
        .await
        .unwrap();
    let bg = Background::default();
    assert!(
        background::observe_and_queue(&store, &bg, &agent, j1, Ok("Finding one.".into()))
            .await
            .unwrap()
    );
    assert!(
        background::observe_and_queue(&store, &bg, &agent, j2, Ok("Finding two.".into()))
            .await
            .unwrap()
    );

    let (r1, r2) = wait_until("both jobs delivered", async || {
        let r1 = background::job(&store, &agent, j1).await.unwrap()?;
        let r2 = background::job(&store, &agent, j2).await.unwrap()?;
        (r1.state == "delivered" && r2.state == "delivered").then_some((r1, r2))
    })
    .await;
    // Exactly one wake turn created for both idle results.
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.turns", &[]).await,
        2
    );
    assert_eq!(r1.delivery_turn_id, r2.delivery_turn_id);
    for r in [&r1, &r2] {
        assert!(r.observed_at.unwrap() <= r.queued_at.unwrap());
        assert!(r.queued_at.unwrap() <= r.delivered_at.unwrap());
    }
}

#[tokio::test]
async fn cancellation_replacement_and_restart_enforce_eligibility_and_deliver_once() {
    let stand_in = StandIn::new("engine-bg", "lifecycle");
    let db = support::database("engine_bg_lifecycle");
    alpha(&db);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    let bg = Background::default();

    let conv = Uuid::new_v4();
    let turn1 = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')",
            &[&conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
            &[&turn1, &conv],
        )
        .await
        .unwrap();

    // 1. Cancellation: late result is discarded and never queued.
    let cancelled = background::start_job(&store, &agent, conv, turn1, None, "cc", "Cancelled job")
        .await
        .unwrap();
    assert!(
        background::cancel(&store, &bg, &agent, cancelled)
            .await
            .unwrap()
    );
    assert!(
        !background::observe_and_queue(&store, &bg, &agent, cancelled, Ok("late".into()))
            .await
            .unwrap()
    );
    let rec = background::job(&store, &agent, cancelled)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec.state, "cancelled");
    assert!(rec.cancelled_at.is_some());
    assert!(rec.queued_at.is_none() && rec.delivered_at.is_none());

    // 2. Replacement: session_epoch bump marks old-epoch jobs stale and blocks late results.
    let stale_running =
        background::start_job(&store, &agent, conv, turn1, None, "cs", "Old session job")
            .await
            .unwrap();
    let stale_queued =
        background::start_job(&store, &agent, conv, turn1, None, "cq", "Old queued job")
            .await
            .unwrap();
    assert!(
        background::observe_and_queue(&store, &bg, &agent, stale_queued, Ok("stale".into()))
            .await
            .unwrap()
    );
    let new_epoch = background::replace_session(&store, &bg, &agent, conv)
        .await
        .unwrap();
    assert_eq!(new_epoch, 1);
    assert!(
        !background::observe_and_queue(&store, &bg, &agent, stale_running, Ok("late".into()))
            .await
            .unwrap()
    );
    for id in [stale_running, stale_queued] {
        let rec = background::job(&store, &agent, id).await.unwrap().unwrap();
        assert_eq!(rec.state, "stale");
        assert_eq!(rec.result_text, None);
    }
    assert!(
        background::pending_for_conversation(&store, &agent, conv)
            .await
            .unwrap()
            .is_empty()
    );

    // 3. Restart recovery on replacement session (epoch 1):
    // - running job fails cleanly as interrupted by restart
    // - observed job promotes to queued and wakes once
    // - already delivered job stays delivered and never re-delivers
    let lost_running = background::start_job(&store, &agent, conv, turn1, None, "cr", "Lost")
        .await
        .unwrap();
    let survived_obs = background::start_job(&store, &agent, conv, turn1, None, "co", "Survived")
        .await
        .unwrap();
    let t_obs = SystemTime::now();
    owner
        .execute(
            "UPDATE talk.background_jobs SET state = 'observed', observed_at = $2, result_text = 'kept finding'
             WHERE job_id = $1",
            &[&survived_obs, &t_obs],
        )
        .await
        .unwrap();
    let already_done = background::start_job(&store, &agent, conv, turn1, None, "cd", "Done")
        .await
        .unwrap();
    assert!(
        background::observe_and_queue(&store, &bg, &agent, already_done, Ok("done".into()))
            .await
            .unwrap()
    );
    let ms = u64::try_from(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    assert_eq!(
        background::mark_delivered(&store, &agent, conv, turn1, &[already_done], ms)
            .await
            .unwrap(),
        1
    );

    let ready = background::recover(&store).await.unwrap();
    assert_eq!(ready, vec![(agent.clone(), conv)]);
    assert_eq!(
        background::job(&store, &agent, lost_running)
            .await
            .unwrap()
            .unwrap()
            .state,
        "failed"
    );
    let survived = background::job(&store, &agent, survived_obs)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(survived.state, "queued");
    assert!(survived.queued_at.is_some());
    assert_eq!(
        background::job(&store, &agent, already_done)
            .await
            .unwrap()
            .unwrap()
            .state,
        "delivered"
    );

    let pending = background::pending_for_conversation(&store, &agent, conv)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, survived_obs);
    // Restarted core picks up survived_obs and wakes the original session once, leaving already_done untouched.
    let magpie = Magpie::start(Vec::new());
    let user_line = json!({
        "type": "message",
        "id": "u_restart",
        "message": {"role": "user", "content": [{"type": "text", "text": "opener"}]}
    })
    .to_string();
    stand_in.every(&[
        json!({"type": "line", "line": user_line}),
        answer_frame("a_restart", Some(1), "Recovered finding ready."),
    ]);
    let _restarted = stand_in.core(&db, &magpie, &[]);
    let after = wait_until("restarted core delivers survived job once", async || {
        let rec = background::job(&store, &agent, survived_obs)
            .await
            .unwrap()?;
        (rec.state == "delivered").then_some(rec)
    })
    .await;
    assert!(after.observed_at.unwrap() <= after.queued_at.unwrap());
    assert!(after.queued_at.unwrap() <= after.delivered_at.unwrap());
    assert_eq!(
        background::job(&store, &agent, already_done)
            .await
            .unwrap()
            .unwrap()
            .delivery_turn_id,
        Some(turn1)
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.turns", &[]).await,
        2
    );
}

#[tokio::test]
async fn hosted_stop_cancels_running_detached_job_without_waking() {
    let stand_in = StandIn::new("engine-bg", "stop");
    let (db, _magpie, core, store) = start_server("stop", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    let release_file = stand_in.home.join("release-stop");
    let _ = std::fs::remove_file(&release_file);
    let subagent_line = json!({
        "type": "message",
        "id": "sub_stop",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "Late stopped finding."}]}
    })
    .to_string();
    let detached_task = format!(
        "await:{}",
        json!([
            {"type": "wait", "file": release_file.to_str().unwrap()},
            {"type": "line", "line": subagent_line},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ])
    );
    stand_in.next(&[
        json!({
            "type": "detach_task",
            "id": "d_stop",
            "call": "call_stop",
            "label": "Long check",
            "task": detached_task,
            "context": ""
        }),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a_stop", Some(1), "Started."),
    ]);
    let _ = send_talk(&core, "Start a background check.").await;
    wait_until("turn 1 completes", async || {
        (scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.turns WHERE state = 'complete'",
            &[],
        )
        .await
            == 1)
            .then_some(())
    })
    .await;
    let accepted = stand_in.of("detach_accepted").into_iter().next().unwrap();
    let job_id = Uuid::parse_str(accepted["job_id"].as_str().unwrap()).unwrap();
    wait_until("detached subagent opened", async || {
        stand_in
            .of("open")
            .into_iter()
            .any(|f| {
                f["system_prompt"]
                    .as_str()
                    .is_some_and(|s| s.contains("You are detached and read-only:"))
            })
            .then_some(())
    })
    .await;

    let resp = client()
        .post(format!("{}/agents/alpha/talk/stop", api(&core)))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);

    let rec = background::job(&store, &agent, job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec.state, "cancelled");
    assert!(rec.cancelled_at.is_some());
    assert!(rec.queued_at.is_none() && rec.delivered_at.is_none());

    // Releasing the file after hosted stop must never queue or create a wake turn.
    std::fs::write(&release_file, "go").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let after = background::job(&store, &agent, job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.state, "cancelled");
    assert!(after.queued_at.is_none() && after.delivered_at.is_none());
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.turns", &[]).await,
        1
    );
}

#[tokio::test]
async fn wake_turn_delivers_newly_queued_result_at_next_tool_boundary() {
    let stand_in = StandIn::new("engine-bg", "wake-fresh");
    let (db, _magpie, core, store) = start_server("wake_fresh", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    let release_file = stand_in.home.join("release-wake-fresh");
    let _ = std::fs::remove_file(&release_file);
    let subagent_line = json!({
        "type": "message",
        "id": "sub_wake_j2",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "Finding two."}]}
    })
    .to_string();
    let detached_task = format!(
        "await:{}",
        json!([
            {"type": "wait", "file": release_file.to_str().unwrap()},
            {"type": "line", "line": subagent_line},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ])
    );
    stand_in.next(&[
        json!({
            "type": "detach_task",
            "id": "d_wake",
            "call": "call_wake",
            "label": "Second job",
            "task": detached_task,
            "context": ""
        }),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a1", Some(1), "Started second job."),
    ]);
    let _ = send_talk(&core, "Hello").await;
    wait_until("turn 1 completes", async || {
        (scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.turns WHERE state = 'complete'",
            &[],
        )
        .await
            == 1)
            .then_some(())
    })
    .await;
    let accepted = stand_in.of("detach_accepted").into_iter().next().unwrap();
    let j2 = Uuid::parse_str(accepted["job_id"].as_str().unwrap()).unwrap();
    let conv: Uuid = scalar(
        &owner,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
        &[],
    )
    .await;
    let turn1: Uuid = scalar(
        &owner,
        "SELECT turn_id FROM talk.turns ORDER BY seq LIMIT 1",
        &[],
    )
    .await;

    let user_line = json!({
        "type": "message",
        "id": "u_wake",
        "message": {"role": "user", "content": [{"type": "text", "text": "opener"}]}
    })
    .to_string();
    stand_in.next(&[
        json!({"type": "line", "line": user_line}),
        json!({"type": "wait", "for": "background_result"}),
        answer_frame("a2", Some(2), "Both findings delivered."),
    ]);

    let bg = Background::default();
    let j1 = background::start_job(&store, &agent, conv, turn1, None, "cw1", "First wake job")
        .await
        .unwrap();
    assert!(
        background::observe_and_queue(&store, &bg, &agent, j1, Ok("Finding one.".into()))
            .await
            .unwrap()
    );
    let wake_turn_id = wait_until(
        "wake turn starts and marks opener j1 delivered",
        async || {
            let rec = background::job(&store, &agent, j1).await.unwrap()?;
            (rec.state == "delivered")
                .then_some(rec.delivery_turn_id)
                .flatten()
        },
    )
    .await;

    // Release the real detached subagent while the wake turn is running; it uses core's real
    // `services.background` notifier and must reach the active wake turn without duplicating j1.
    std::fs::write(&release_file, "go").unwrap();
    let r2 = wait_until("second job delivered to active wake turn", async || {
        let rec = background::job(&store, &agent, j2).await.unwrap()?;
        (rec.state == "delivered").then_some(rec)
    })
    .await;
    assert_eq!(r2.delivery_turn_id, Some(wake_turn_id));
    let pushed = stand_in.of("background_result");
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0]["items"].as_array().unwrap().len(), 1);
    assert_eq!(pushed[0]["items"][0]["id"], j2.to_string());
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.turns", &[]).await,
        2
    );
}

/// The loop waits in its first `detach_task` while the rest queue behind it, and the stop is given before it goes on.
#[tokio::test]
async fn nothing_queued_behind_a_stop_starts_work() {
    let stand_in = StandIn::new("engine-bg", "crossing_stop");
    let (db, _magpie, core, _store) = start_server("crossing_stop", &stand_in).await;
    let owner = owner_client(&db).await;
    let locker = owner_client(&db).await;
    // An answered request: the core has finished its startup writes to the jobs table.
    let listed = client()
        .get(&core.agents)
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert!(listed.status().is_success(), "{}", listed.status());
    locker
        .batch_execute("BEGIN; LOCK TABLE talk.background_jobs IN SHARE ROW EXCLUSIVE MODE")
        .await
        .unwrap();

    let mut frames = Vec::new();
    for n in 0..6 {
        frames.extend([
            json!({"type": "detach_task", "id": format!("d{n}"), "call": format!("call_d{n}"), "label": "Job", "task": "await:[]", "context": ""}),
            json!({"type": "ask", "id": format!("a{n}"), "call": format!("call_a{n}"), "tool": "read", "arguments": {"file_path": format!("{n}.txt")}, "tier": "read"}),
            json!({"type": "tool_call", "id": format!("calc{n}"), "call": format!("call_c{n}"), "tool": "calculate", "arguments": {"operation": "sum", "inputs": [
                {"value": n.to_string(), "unit": "USD", "period": "2024", "link": "message:current"},
                {"value": "3", "unit": "USD", "period": "2024", "link": "message:current"}
            ]}}),
        ]);
    }
    frames.push(json!({"type": "wait", "for": "stop"}));
    stand_in.next(&frames);

    let waiting = async |count: i64| {
        wait_until("a write to the jobs table waits", async || {
            let sql = "SELECT count(*) FROM pg_locks WHERE relation = 'talk.background_jobs'::regclass AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
            (scalar::<i64>(&owner, sql, &[]).await >= count).then_some(())
        })
        .await;
    };
    let stop = async {
        waiting(1).await;
        let request = client()
            .post(format!("{}/agents/alpha/talk/stop", api(&core)))
            .header("x-lina-token", TOKEN)
            .send();
        // The endpoint signals the turn before it cancels the turn's jobs, which waits for the table.
        let release = async {
            waiting(2).await;
            assert!(stand_in.of("stop").is_empty());
            locker.batch_execute("COMMIT").await.unwrap();
        };
        let (resp, ()) = tokio::join!(request, release);
        assert!(resp.unwrap().status().is_success());
    };
    tokio::join!(send_talk(&core, "Go. 0 1 2 3 4 5"), stop);

    // The first job was being started when the stop came; nothing behind it starts.
    let jobs: i64 = scalar(&owner, "SELECT count(*) FROM talk.background_jobs", &[]).await;
    assert_eq!(jobs, 1, "a job started after the stop");
    for n in 0..6 {
        let ask = stand_in.answer(&format!("a{n}"));
        assert_eq!(ask["reason"], "The turn was stopped.", "{ask}");
        let call = stand_in.answer(&format!("calc{n}"));
        assert_eq!(call["text"], "The turn was stopped.", "{call}");
    }
}
