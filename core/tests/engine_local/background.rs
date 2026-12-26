//! Detached background jobs, delivery boundaries, idle coalescing, cancellation, replacement, and restarts (lina#1999).

use std::time::SystemTime;

use lina_core::store::{AgentId, Store};
use lina_core::talk::background::{self, Background};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use super::admission::{goal_and_chat, owner_message, queued};
use super::magpie::Magpie;
use super::server::{Core, TOKEN};
use super::support;
use super::{
    StandIn, alpha, answer_frame, api, client, meet, one_session, owner_client, scalar, wait_until,
};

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
    // The core fails every running job once when it starts. An answered request shows that it has.
    let listed = client()
        .get(&core.agents)
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert!(listed.status().is_success(), "{}", listed.status());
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
    // Neither the conversation nor its background part may run programs in a code kernel (lina#2002).
    let opens = stand_in.of("open");
    assert!(opens.len() > 1, "{opens:?}");
    assert!(
        opens.iter().all(|o| o.get("code_kernel").is_none()),
        "{opens:?}"
    );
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
    let (db, magpie, core, store) = start_server("coalesce", &stand_in).await;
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

    // Stop the core while both results are queued so it cannot wake on the first before the second lands.
    drop(core);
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
    let _restarted = stand_in.core(&db, &magpie, &[]);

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

/// A prompt stored before the mask knew a form of key still holds such a key (lina#3083).
#[tokio::test]
async fn a_key_in_an_old_stored_prompt_is_masked_for_the_turn_and_its_detached_job() {
    let stand_in = StandIn::new("engine-bg", "old-prompt");
    let (db, _magpie, core, _store) = start_server("old_prompt", &stand_in).await;
    let owner = owner_client(&db).await;
    stand_in.next(&[answer_frame("a1", Some(1), "Hello.")]);
    let _ = send_talk(&core, "Hello.").await;

    // Joined here so that no line of this file has the form of a key.
    let key = ["ASIA", "Q7RK2ZP9LW4XV8BN"].concat();
    owner
        .execute(
            "UPDATE talk.conversations SET system_prompt = $1 || system_prompt WHERE kind = 'app'",
            &[&format!("An old note: {key}.\n\n")],
        )
        .await
        .unwrap();
    stand_in.next(&[
        detach_until_stopped("d1", "Look it up"),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a2", Some(1), "Started."),
    ]);
    let _ = send_talk(&core, "Look it up.").await;

    let prompts = wait_until("the turn and its detached job opened", async || {
        let prompts: Vec<String> = stand_in
            .of("open")
            .iter()
            .filter_map(|open| open["system_prompt"].as_str())
            .filter(|prompt| prompt.contains("An old note:"))
            .map(str::to_owned)
            .collect();
        (prompts.len() == 2).then_some(prompts)
    })
    .await;
    let detached = |prompt: &String| prompt.contains("You are detached and read-only:");
    assert_eq!(prompts.iter().filter(|prompt| detached(prompt)).count(), 1);
    for prompt in &prompts {
        let path = if detached(prompt) {
            "detached job"
        } else {
            "turn"
        };
        assert!(!prompt.contains(&key), "the {path} sends the key");
        assert!(prompt.contains("An old note: «redacted:ASIA…»."), "{path}");
    }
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

/// Makes the insert of a job labelled "Held" wait for as long as the test has advisory lock 1999.
pub(super) async fn hold_jobs(owner: &Client) {
    owner
        .batch_execute(
            "CREATE FUNCTION public.hold_job() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_advisory_xact_lock(1999); RETURN NEW; END $$;
             CREATE TRIGGER hold_job BEFORE INSERT ON talk.background_jobs
             FOR EACH ROW WHEN (NEW.label = 'Held') EXECUTE FUNCTION public.hold_job();",
        )
        .await
        .unwrap();
}

/// Stops the running turn while the insert of its job waits, so the stop's cancel cannot see the row. `one` stops the
/// message instead of the agent. Gives the turn's conversation, its id and its message.
pub(super) async fn stop_during_the_insert(
    core: &Core,
    owner: &Client,
    one: bool,
) -> (Uuid, Uuid, String) {
    wait_until("the insert of the job waits", async || {
        scalar::<bool>(
            owner,
            "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND objid = 1999 AND NOT granted
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
            &[],
        )
        .await
        .then_some(())
    })
    .await;
    let row = owner
        .query_one(
            "SELECT t.conversation_id, t.turn_id, m.uid FROM talk.turns t
             JOIN talk.messages m ON m.turn_id = t.turn_id AND m.speaker = 'owner' WHERE t.state = 'running'",
            &[],
        )
        .await
        .unwrap();
    let uid: String = row.get(2);
    let query = if one {
        format!("?message_id={uid}")
    } else {
        String::new()
    };
    let resp = client()
        .post(format!("{}/agents/alpha/talk/stop{query}", api(core)))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    (row.get(0), row.get(1), uid)
}

/// A detach request whose subagent works until it is stopped, or until the core is gone, so a failed test leaves no
/// process behind.
pub(super) fn detach_until_stopped(id: &str, label: &str) -> Value {
    let task = format!("await:{}", json!([{"type": "wait", "for": "stop"}]));
    json!({"type": "detach_task", "id": id, "call": id, "label": label, "task": task, "context": ""})
}

/// The engine's reports that end the turn wait behind the insert, so they are ready together with the stop.
async fn a_stop_during_the_insert_wins(name: &str, before: &[Value], after: &[Value]) {
    let stand_in = StandIn::new("engine-bg", name);
    let (db, _magpie, core, _store) = start_server(&name.replace('-', "_"), &stand_in).await;
    let owner = owner_client(&db).await;
    hold_jobs(&owner).await;
    // Without the fix the winner is random, so one round proves little. With it every round must pass.
    for round in 0..6 {
        owner
            .batch_execute("SELECT pg_advisory_lock(1999)")
            .await
            .unwrap();
        let mut frames = before.to_vec();
        frames.push(detach_until_stopped(&format!("d{round}"), "Held"));
        frames.extend_from_slice(after);
        stand_in.next(&frames);
        let ((_, turn, _), _) = tokio::time::timeout(super::WAIT, async {
            tokio::join!(
                async {
                    let stopped = stop_during_the_insert(&core, &owner, round % 2 == 1).await;
                    owner
                        .batch_execute("SELECT pg_advisory_unlock(1999)")
                        .await
                        .unwrap();
                    stopped
                },
                send_talk(&core, "Start a check.")
            )
        })
        .await
        .expect("the stopped turn ends");
        let row = owner
            .query_one(
                "SELECT j.state, t.state FROM talk.background_jobs j
                 JOIN talk.turns t ON t.turn_id = j.origin_turn_id WHERE t.turn_id = $1",
                &[&turn],
            )
            .await
            .unwrap();
        assert_eq!(
            (row.get(0), row.get(1)),
            ("cancelled", "interrupted"),
            "job and turn of round {round}"
        );
    }
    let opened = stand_in.of("open");
    assert!(
        !opened.iter().any(|open| open["system_prompt"]
            .as_str()
            .is_some_and(|prompt| prompt.contains("You are detached and read-only:"))),
        "a job of a stopped turn opened its engine"
    );
}

#[tokio::test]
async fn a_stop_while_a_job_is_stored_wins_over_a_repeated_call() {
    let call =
        json!({"type": "unasked", "call": "u", "tool": "no_such_tool", "arguments": {"x": 1}});
    // The fifth identical call ends the turn as failed.
    a_stop_during_the_insert_wins(
        "stop-repeated",
        &vec![call.clone(); 4],
        &[
            call,
            json!({"type": "wait", "for": "stop"}),
            json!({"type": "settled", "says": 1, "outcome": "stopped"}),
        ],
    )
    .await;
}

/// The real engine waits for the answer to its request before it settles. The core must not depend on that.
#[tokio::test]
async fn a_stop_while_a_job_is_stored_wins_over_a_completed_turn() {
    a_stop_during_the_insert_wins(
        "stop-completed",
        &[],
        &[answer_frame("a_done", Some(1), "Started.")],
    )
    .await;
}

#[tokio::test]
async fn a_stopping_turn_leaves_no_detached_job_behind() {
    let stand_in = StandIn::new("engine-bg", "stop-late");
    let (db, _magpie, core, store) = start_server("stop_late", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    hold_jobs(&owner).await;
    owner
        .batch_execute("SELECT pg_advisory_lock(1999)")
        .await
        .unwrap();
    // The second request waits behind the first, so the core reads it once the turn is stopping.
    stand_in.next(&[
        detach_until_stopped("d_held", "Held"),
        detach_until_stopped("d_late", "Late check"),
        json!({"type": "wait", "for": "detach_accepted"}),
        json!({"type": "wait", "for": "stop"}),
        json!({"type": "wait", "for": "detach_accepted"}),
        json!({"type": "settled", "says": 1, "outcome": "stopped"}),
    ]);
    let (unseen, stream) = tokio::time::timeout(super::WAIT, async {
        tokio::join!(
            async {
                let (conversation, turn, uid) = stop_during_the_insert(&core, &owner, false).await;
                // A row written after the stop's cancel, which no request of the engine will find.
                let unseen = background::start_job(
                    &store,
                    &agent,
                    conversation,
                    turn,
                    Some(&uid),
                    "call_unseen",
                    "Unseen check",
                )
                .await
                .unwrap();
                // The turn starts its time limit for the engine only after this.
                owner
                    .batch_execute("SELECT pg_advisory_unlock(1999)")
                    .await
                    .unwrap();
                unseen
            },
            send_talk(&core, "Start a check.")
        )
    })
    .await
    .expect("the stopped turn ends");
    assert!(stream.contains("event: run.cancelled"), "{stream}");
    let answers = stand_in.of("detach_accepted");
    assert_eq!(answers.len(), 2);
    assert!(answers.iter().all(|a| a["job_id"].is_null()), "{answers:?}");
    assert_eq!(stand_in.of("stop").len(), 1, "the engine is told to stop");
    let live: i64 = scalar(
        &owner,
        "SELECT count(*) FROM talk.background_jobs WHERE state IN ('running', 'observed', 'queued')",
        &[],
    )
    .await;
    assert_eq!(live, 0, "no detached job outlives the stop");
    let job = background::job(&store, &agent, unseen).await.unwrap();
    assert_eq!(job.unwrap().state, "cancelled");
}

#[tokio::test]
async fn a_job_cancelled_before_it_is_registered_never_opens_its_engine() {
    let stand_in = StandIn::new("engine-bg", "cancel-early");
    let (db, _magpie, core, store) = start_server("cancel_early", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    // The stop's cancel reaches the row of the first job before the core knows the job as live.
    owner
        .batch_execute(
            "CREATE FUNCTION public.cancel_early() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN NEW.state := 'cancelled'; NEW.cancelled_at := clock_timestamp(); RETURN NEW; END $$;
             CREATE TRIGGER cancel_early BEFORE INSERT ON talk.background_jobs
             FOR EACH ROW WHEN (NEW.label = 'Cancelled check') EXECUTE FUNCTION public.cancel_early();",
        )
        .await
        .unwrap();
    let detach = |id: &str, label: &str| {
        let line = json!({"type": "message", "id": id,
            "message": {"role": "assistant", "content": [{"type": "text", "text": label}]}});
        let task = json!([
            {"type": "line", "line": line.to_string()},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]);
        json!({"type": "detach_task", "id": id, "call": id, "label": label,
            "task": format!("await:{task}"), "context": ""})
    };
    stand_in.next(&[
        detach("d_cancelled", "Cancelled check"),
        json!({"type": "wait", "for": "detach_accepted"}),
        detach("d_kept", "Kept check"),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a_early", Some(1), "Started."),
    ]);
    let _ = send_talk(&core, "Start two checks.").await;
    let jobs: Vec<Uuid> = stand_in
        .of("detach_accepted")
        .iter()
        .map(|f| Uuid::parse_str(f["job_id"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(jobs.len(), 2);
    wait_until("the kept job has its result", async || {
        let kept = background::job(&store, &agent, jobs[1]).await.unwrap();
        kept.unwrap().observed_at.map(|_| ())
    })
    .await;
    let told: Vec<String> = stand_in.of("say").iter().map(ToString::to_string).collect();
    assert!(told.iter().any(|s| s.contains("Kept check")), "{told:?}");
    assert!(
        !told.iter().any(|s| s.contains("Cancelled check")),
        "a cancelled job ran: {told:?}"
    );
    let early = background::job(&store, &agent, jobs[0]).await.unwrap();
    assert_eq!(early.unwrap().state, "cancelled");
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
    let wake_turn_id = wait_until("wake turn carries j1", async || {
        background::job(&store, &agent, j1)
            .await
            .unwrap()?
            .delivery_turn_id
    })
    .await;

    wait_until("the wake turn's engine has its opening", async || {
        stand_in
            .of("say")
            .iter()
            .any(|say| say.to_string().contains("Finding one."))
            .then_some(())
    })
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
    // The turn's end marks each group of results in its own transaction, the second job's first.
    let r1 = wait_until("first job delivered to the wake turn", async || {
        let rec = background::job(&store, &agent, j1).await.unwrap()?;
        (rec.state == "delivered").then_some(rec)
    })
    .await;
    assert_eq!(
        (r1.state.as_str(), r1.delivery_turn_id),
        ("delivered", Some(wake_turn_id))
    );
    let pushed = stand_in.of("background_result");
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0]["items"].as_array().unwrap().len(), 1);
    assert_eq!(pushed[0]["items"][0]["id"], j2.to_string());
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.turns", &[]).await,
        2
    );
}

#[tokio::test]
async fn a_message_to_a_goal_and_a_background_result_of_it_both_go_through() {
    for (name, message_first) in [("result_second", true), ("result_first", false)] {
        let db = support::database(name);
        let owner = owner_client(&db).await;
        let agent = AgentId::new("alpha");
        let (goal, conversation, turn, _) = goal_and_chat(&db, &owner).await;
        let (store, pid) = one_session(&db).await;
        let job = background::start_job(&store, &agent, conversation, turn, None, "c1", "Check")
            .await
            .unwrap();

        let text = format!("Please update goal:{goal} with the new draft");
        let message = owner_message(&db, text.clone()).await;
        let result = (pid, async move {
            let found = Ok("Finding.".into());
            background::observe_and_queue(&store, &Background::default(), &agent, job, found)
                .await
                .map_err(|error| format!("{error:?}"))
        });
        let (message, result) = if message_first {
            meet(&owner, message, result).await
        } else {
            let (result, message) = meet(&owner, result, message).await;
            (message, result)
        };

        assert_eq!(message, Ok(()), "{name}");
        assert_eq!(result, Ok(true), "{name}");
        assert_eq!(queued(&owner, conversation, &text).await, 1, "{name}");
        let state: String = scalar(&owner, "SELECT state FROM talk.background_jobs", &[]).await;
        assert_eq!(state, "queued", "{name}");
    }
}

/// The loop waits in its write of a request's usage while the rest queue behind it, and the stop is given before it goes on.
/// That write does not look for a stop, so the loop must take the stop before what is queued.
#[tokio::test]
async fn nothing_queued_behind_a_stop_starts_work() {
    let stand_in = StandIn::new("engine-bg", "crossing_stop");
    let (db, _magpie, core, _store) = start_server("crossing_stop", &stand_in).await;
    let owner = owner_client(&db).await;
    let locker = owner_client(&db).await;
    locker
        .batch_execute("BEGIN; LOCK TABLE public.model_calls, talk.background_jobs IN SHARE ROW EXCLUSIVE MODE")
        .await
        .unwrap();

    let mut frames = vec![
        json!({"type": "usage", "model": "test-model", "input": 10, "output": 2, "cache_read": 0,
        "cache_write": 0, "started_at": 1_767_225_600_000_u64, "duration_ms": 1, "failed": false}),
    ];
    for n in 0..6 {
        frames.extend([
            json!({"type": "ask", "id": format!("a{n}"), "call": format!("call_a{n}"), "tool": "read", "arguments": {"file_path": format!("{n}.txt")}, "tier": "read"}),
            json!({"type": "tool_call", "id": format!("calc{n}"), "call": format!("call_c{n}"), "tool": "calculate", "arguments": {"operation": "sum", "inputs": [
                {"value": n.to_string(), "unit": "USD", "period": "2024", "link": "message:current"},
                {"value": "3", "unit": "USD", "period": "2024", "link": "message:current"}
            ]}}),
            json!({"type": "detach_task", "id": format!("d{n}"), "call": format!("call_d{n}"), "label": "Job", "task": "await:[]", "context": ""}),
        ]);
    }
    frames.push(json!({"type": "wait", "for": "stop"}));
    stand_in.next(&frames);

    let waiting = async |table: &str| {
        wait_until("a write to the table waits", async || {
            let sql = "SELECT count(*) FROM pg_locks WHERE relation = $1::text::regclass AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
            (scalar::<i64>(&owner, sql, &[&table]).await > 0).then_some(())
        })
        .await;
    };
    let stop = async {
        waiting("public.model_calls").await;
        let request = client()
            .post(format!("{}/agents/alpha/talk/stop", api(&core)))
            .header("x-lina-token", TOKEN)
            .send();
        // The endpoint signals the turn before it cancels the turn's jobs, which waits for the table.
        let release = async {
            waiting("talk.background_jobs").await;
            assert!(stand_in.of("stop").is_empty());
            locker.batch_execute("COMMIT").await.unwrap();
        };
        let (resp, ()) = tokio::join!(request, release);
        assert!(resp.unwrap().status().is_success());
    };
    tokio::join!(send_talk(&core, "Go. 0 1 2 3 4 5"), stop);

    let jobs: i64 = scalar(&owner, "SELECT count(*) FROM talk.background_jobs", &[]).await;
    assert_eq!(jobs, 0, "a job started after the stop");
    for n in 0..6 {
        let ask = stand_in.answer(&format!("a{n}"));
        assert_eq!(ask["reason"], "The turn was stopped.", "{ask}");
        let call = stand_in.answer(&format!("calc{n}"));
        assert_eq!(call["text"], "The turn was stopped.", "{call}");
    }
}

/// An app conversation of `agent` with one completed turn, and that turn.
async fn idle_conversation(owner: &tokio_postgres::Client, agent: &AgentId) -> (Uuid, Uuid) {
    let (conv, turn) = (Uuid::new_v4(), Uuid::new_v4());
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, $2, 'app', 'sys')",
            &[&conv, &agent.as_str()],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, 'complete', 'test-model', 'medium')",
            &[&turn, &agent.as_str(), &conv],
        )
        .await
        .unwrap();
    (conv, turn)
}

async fn found(store: &Store, agent: &AgentId, (conv, turn): (Uuid, Uuid), call: &str) -> Uuid {
    let job = background::start_job(store, agent, conv, turn, None, call, "Research")
        .await
        .unwrap();
    let bg = Background::default();
    assert!(
        background::observe_and_queue(store, &bg, agent, job, Ok("Finding one.".into()))
            .await
            .unwrap()
    );
    job
}

/// How often the session the next turn reads holds the finding.
async fn in_session(owner: &tokio_postgres::Client, agent: &AgentId) -> i64 {
    scalar(
        owner,
        "SELECT count(*) FROM talk.session_lines WHERE agent_id = $1 AND line LIKE '%Finding one.%'",
        &[&agent.as_str()],
    )
    .await
}

async fn turns(owner: &tokio_postgres::Client, agent: &AgentId, state: &str) -> i64 {
    scalar(
        owner,
        "SELECT count(*) FROM talk.turns WHERE agent_id = $1 AND state = $2",
        &[&agent.as_str(), &state],
    )
    .await
}

fn opening_line() -> serde_json::Value {
    let line = json!({
        "type": "message",
        "id": "u_wake",
        "message": {"role": "user", "content": [{"type": "text", "text": "opener"}]}
    });
    json!({"type": "line", "line": line.to_string()})
}

/// What forgetting a message of the conversation does to its session.
async fn forget_session(owner: &tokio_postgres::Client) {
    for sql in [
        "UPDATE talk.conversations SET stale = true WHERE agent_id = 'alpha'",
        "DELETE FROM talk.session_lines WHERE agent_id = 'alpha'",
    ] {
        owner.execute(sql, &[]).await.unwrap();
    }
}

#[tokio::test]
async fn a_finding_whose_wake_fails_is_delivered_once_by_the_next_message() {
    finding_of_a_failed_wake("wake_fails", false).await;
}

#[tokio::test]
async fn a_finding_that_opened_a_wake_is_not_given_again_when_its_session_is_rebuilt() {
    finding_of_a_failed_wake("wake_rebuilt", true).await;
}

async fn finding_of_a_failed_wake(name: &str, rebuilt: bool) {
    let stand_in = StandIn::new("engine-bg", name);
    let (db, _magpie, core, store) = start_server(name, &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    let idle = idle_conversation(&owner, &agent).await;
    stand_in.next(&[
        opening_line(),
        json!({"type": "settled", "says": 1, "outcome": "failed",
            "error": {"message": "no key for the model", "model_call": false}}),
    ]);
    let job = found(&store, &agent, idle, "c1").await;
    wait_until("the wake fails", async || {
        (turns(&owner, &agent, "failed").await == 1).then_some(())
    })
    .await;
    let rec = background::job(&store, &agent, job).await.unwrap().unwrap();
    assert_eq!(rec.state, "queued", "a failed reply delivered nothing");
    assert_eq!(in_session(&owner, &agent).await, 1);
    if rebuilt {
        forget_session(&owner).await;
    }

    // The refused request ends after the core has sent what it had for the engine.
    stand_in.next(&[
        json!({"type": "detach_task", "id": "d1", "call": "c2", "label": "x", "task": "", "context": ""}),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a1", Some(1), "Here is the finding."),
    ]);
    let stream = send_talk(&core, "What did you find?").await;
    assert!(stream.contains("event: run.completed"), "{stream}");
    let rec = wait_until("the finding is delivered", async || {
        let rec = background::job(&store, &agent, job).await.unwrap()?;
        (rec.state == "delivered").then_some(rec)
    })
    .await;
    let last: Uuid = scalar(
        &owner,
        "SELECT turn_id FROM talk.turns ORDER BY seq DESC LIMIT 1",
        &[],
    )
    .await;
    assert_eq!(rec.delivery_turn_id, Some(last));
    assert_eq!(
        stand_in.of("background_result").len(),
        0,
        "the finding in the session is not given again"
    );
    assert_eq!(in_session(&owner, &agent).await, 1);
    assert_eq!(turns(&owner, &agent, "failed").await, 1);
}

#[tokio::test]
async fn a_message_that_needs_a_retry_still_delivers_a_failed_wakes_finding() {
    let stand_in = StandIn::new("engine-bg", "wake-fails-retry");
    let (db, _magpie, core, store) = start_server("wake_fails_retry", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    let idle = idle_conversation(&owner, &agent).await;
    stand_in.next(&[
        opening_line(),
        json!({"type": "settled", "says": 1, "outcome": "failed",
            "error": {"message": "no key for the model", "model_call": false}}),
    ]);
    let job = found(&store, &agent, idle, "c1").await;
    wait_until("the wake fails", async || {
        (turns(&owner, &agent, "failed").await == 1).then_some(())
    })
    .await;

    let script = json!([
        [{"type": "settled", "says": 1, "outcome": "failed",
            "error": {"message": "busy", "status": 503, "retry_after_ms": 10, "model_call": true}}],
        [answer_frame("a1", Some(1), "Here is the finding."),
            {"type": "settled", "says": 1, "outcome": "completed"}],
    ]);
    let stream = send_talk(&core, &format!("script:{script}")).await;
    assert!(stream.contains("event: run.completed"), "{stream}");
    assert_eq!(stand_in.of("retry").len(), 1);
    wait_until("the finding is delivered", async || {
        let rec = background::job(&store, &agent, job).await.unwrap()?;
        (rec.state == "delivered").then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_wake_whose_engine_cannot_start_is_not_queued_again() {
    use std::os::unix::fs::PermissionsExt;
    let stand_in = StandIn::new("engine-bg", "wake-loop");
    let (db, _magpie, core, store) = start_server("wake_loop", &stand_in).await;
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let owner = owner_client(&db).await;
    let (agent, other) = (AgentId::new("alpha"), AgentId::new("beta"));
    let idle = idle_conversation(&owner, &agent).await;
    let other_idle = idle_conversation(&owner, &other).await;
    let mode = |mode| {
        std::fs::set_permissions(&stand_in.script, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o644);
    let job = found(&store, &agent, idle, "c1").await;
    wait_until("the wake fails", async || {
        (turns(&owner, &agent, "failed").await >= 1).then_some(())
    })
    .await;
    // Each pass looks at alpha before beta, so a wake of beta shows that alpha was passed over.
    for round in 1..=2 {
        found(&store, &other, other_idle, &format!("o{round}")).await;
        wait_until("the other agent's wake fails", async || {
            (turns(&owner, &other, "failed").await >= round).then_some(())
        })
        .await;
        assert_eq!(turns(&owner, &agent, "failed").await, 1, "round {round}");
    }

    assert_eq!(
        in_session(&owner, &agent).await,
        1,
        "the next turn reads it"
    );
    mode(0o755);
    stand_in.next(&[answer_frame("a1", Some(1), "Here is the finding.")]);
    let stream = send_talk(&core, "What did you find?").await;
    assert!(stream.contains("event: run.completed"), "{stream}");
    wait_until("the finding is delivered", async || {
        let rec = background::job(&store, &agent, job).await.unwrap()?;
        (rec.state == "delivered").then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_finding_given_to_a_stopped_turn_waits_for_the_next_message() {
    finding_of_a_stopped_turn("stopped_turn", Rebuild::Never).await;
}

#[tokio::test]
async fn a_finding_is_given_again_when_the_session_that_held_it_is_rebuilt() {
    finding_of_a_stopped_turn("stopped_rebuilt", Rebuild::BeforeTheTurn).await;
}

#[tokio::test]
async fn a_finding_taken_over_is_given_again_when_the_session_is_rebuilt_during_the_turn() {
    finding_of_a_stopped_turn("stopped_reopened", Rebuild::DuringTheTurn).await;
}

/// When the session that holds the finding is rebuilt, seen from the turn after the stopped one.
#[derive(PartialEq)]
enum Rebuild {
    Never,
    BeforeTheTurn,
    DuringTheTurn,
}

async fn finding_of_a_stopped_turn(name: &str, rebuild: Rebuild) {
    let stand_in = StandIn::new("engine-bg", name);
    let (db, _magpie, core, store) = start_server(name, &stand_in).await;
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let owner = owner_client(&db).await;
    let (agent, other) = (AgentId::new("alpha"), AgentId::new("beta"));
    let other_idle = idle_conversation(&owner, &other).await;
    let go = stand_in.home.join("go");
    let say = |frames: serde_json::Value| {
        let (url, text) = (
            format!("{}/agents/alpha/talk", api(&core)),
            format!("await:{frames}"),
        );
        tokio::spawn(async move {
            let sent = client()
                .post(url)
                .header("x-lina-token", TOKEN)
                .json(&json!({"parts": [{"type": "text", "text": text}], "after_this": true}))
                .send()
                .await
                .unwrap();
            sent.text().await.unwrap()
        })
    };
    // A turn looks for findings only after it has said its message. The refused request shows that it has looked, so the
    // first engine is not given the finding.
    let first = say(json!([
        {"type": "detach_task", "id": "d0", "call": "c0", "label": "x", "task": "", "context": ""},
        {"type": "wait", "for": "detach_accepted"},
        {"type": "wait", "file": go.to_str().unwrap()},
        answer_frame("a1", Some(1), "First."),
    ]));
    wait_until("the first turn has looked for findings", async || {
        (!stand_in.of("detach_accepted").is_empty()).then_some(())
    })
    .await;
    // The finding comes while the first turn runs and belongs to no message, so stopping the second keeps it.
    let row = owner
        .query_one(
            "SELECT conversation_id, turn_id FROM talk.turns WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let job = found(&store, &agent, (row.get(0), row.get(1)), "c1").await;
    // The refused request shows that the core has read the receipt before it.
    let given =
        json!({"type": "custom_message", "id": "f1", "customType": "background", "display": false,
        "content": "Finding one."})
        .to_string();
    let second = say(json!([
        opening_line(),
        {"type": "wait", "for": "background_result"},
        {"type": "line", "line": given},
        {"type": "detach_task", "id": "d1", "call": "c2", "label": "x", "task": "", "context": ""},
        {"type": "wait", "for": "detach_accepted"},
        {"type": "wait", "for": "stop"},
        {"type": "settled", "says": 1, "outcome": "stopped"},
    ]));
    wait_until("the second message is queued", async || {
        (turns(&owner, &agent, "queued").await == 1).then_some(())
    })
    .await;
    std::fs::write(&go, "go").unwrap();
    wait_until("the second turn has the finding", async || {
        (stand_in.of("detach_accepted").len() == 2).then_some(())
    })
    .await;
    let uid: String = scalar(
        &owner,
        "SELECT uid FROM talk.messages WHERE agent_id = 'alpha' AND speaker = 'owner' ORDER BY message_id DESC LIMIT 1",
        &[],
    )
    .await;
    let stopped = client()
        .post(format!("{}/agents/alpha/talk/stop", api(&core)))
        .query(&[("message_id", &uid)])
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 204);
    for told in [first, second] {
        tokio::time::timeout(super::WAIT, told)
            .await
            .expect("the stream ends")
            .unwrap();
    }
    assert_eq!(turns(&owner, &agent, "interrupted").await, 1);

    // Each pass looks at alpha before beta, so a wake of beta shows that alpha was passed over.
    for round in 1..=2 {
        stand_in.next(&[answer_frame("b1", Some(1), "Noted.")]);
        found(&store, &other, other_idle, &format!("o{round}")).await;
        wait_until("the other agent's wake completes", async || {
            (turns(&owner, &other, "complete").await > round).then_some(())
        })
        .await;
        let total: i64 = scalar(
            &owner,
            "SELECT count(*) FROM talk.turns WHERE agent_id = 'alpha'",
            &[],
        )
        .await;
        assert_eq!(total, 2, "a stop is not followed by a wake, round {round}");
    }

    let kept: i64 = scalar(
        &owner,
        "SELECT count(*) FROM talk.session_lines WHERE agent_id = 'alpha' AND line = $1",
        &[&given],
    )
    .await;
    assert_eq!(kept, 1, "the next turn reads the finding");
    let answer = answer_frame("a3", Some(1), "Here is the finding.");
    let reopen = stand_in.home.join("reopen");
    // The refused request ends after the core has sent what it had for the engine.
    let refused = json!({"type": "detach_task", "id": "d2", "call": "c3", "label": "x", "task": "", "context": ""});
    let accepted = json!({"type": "wait", "for": "detach_accepted"});
    let third = match rebuild {
        Rebuild::Never => say(json!([refused, accepted, answer])),
        Rebuild::BeforeTheTurn => {
            forget_session(&owner).await;
            say(json!([{"type": "wait", "for": "background_result"}, answer]))
        }
        Rebuild::DuringTheTurn => {
            let third = say(json!([
                opening_line(),
                refused,
                accepted,
                {"type": "wait", "file": reopen.to_str().unwrap()},
                {"type": "held"},
                {"type": "wait", "for": "stop"},
            ]));
            wait_until("the third turn runs", async || {
                (stand_in.of("detach_accepted").len() == 3).then_some(())
            })
            .await;
            assert_eq!(stand_in.of("background_result").len(), 1, "taken over");
            // What forgetting a message does while the turn runs. The next engine takes these frames.
            owner
                .execute(
                    "UPDATE talk.conversations SET stale = true WHERE agent_id = 'alpha'",
                    &[],
                )
                .await
                .unwrap();
            stand_in.next(&[json!({"type": "wait", "for": "background_result"}), answer]);
            std::fs::write(&reopen, "go").unwrap();
            third
        }
    };
    tokio::time::timeout(super::WAIT, third)
        .await
        .expect("the next message is answered")
        .unwrap();
    wait_until("the finding is delivered", async || {
        let rec = background::job(&store, &agent, job).await.unwrap()?;
        (rec.state == "delivered").then_some(())
    })
    .await;
    assert_eq!(
        stand_in.of("background_result").len(),
        1 + usize::from(rebuild != Rebuild::Never)
    );
}

#[tokio::test]
async fn a_finding_whose_wake_is_cut_off_by_a_restart_wakes_once_more() {
    let stand_in = StandIn::new("engine-bg", "wake-restart");
    let (db, magpie, core, store) = start_server("wake_restart", &stand_in).await;
    let owner = owner_client(&db).await;
    let agent = AgentId::new("alpha");
    let idle = idle_conversation(&owner, &agent).await;
    // The refused request shows that the core has read the opening line before it. No stop comes, so the engine waits
    // until the core is gone.
    stand_in.next(&[
        opening_line(),
        json!({"type": "detach_task", "id": "d1", "call": "c1", "label": "x", "task": "x", "context": ""}),
        json!({"type": "wait", "for": "detach_accepted"}),
        json!({"type": "wait", "for": "stop"}),
    ]);
    let job = found(&store, &agent, idle, "c1").await;
    wait_until("the wake reads its opening line", async || {
        (!stand_in.of("detach_accepted").is_empty()).then_some(())
    })
    .await;
    stand_in.every(&[
        opening_line(),
        answer_frame("a1", Some(1), "Finding ready."),
    ]);
    drop(core);
    let _restarted = stand_in.core(&db, &magpie, &[]);
    let rec = wait_until("the second wake completes", async || {
        let rec = background::job(&store, &agent, job).await.unwrap()?;
        (turns(&owner, &agent, "complete").await == 2 && rec.state == "delivered").then_some(rec)
    })
    .await;
    assert!(rec.delivered_at.unwrap() >= rec.queued_at.unwrap());
    let total: i64 = scalar(&owner, "SELECT count(*) FROM talk.turns", &[]).await;
    assert_eq!(total, 3, "the conversation's first turn and two wakes");
}

#[tokio::test]
async fn leftover_turn_background_job_survives_startup_recovery() {
    use chrono::{DateTime, TimeDelta, Utc};
    use lina_core::scheduler::{RoutineChange, cron, tick};

    let stand_in = StandIn::new("engine-bg", "startup-order");
    let db = support::database("engine_bg_startup_order");
    alpha(&db);
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 20).await.unwrap();
    let owner = owner_client(&db).await;
    let alpha_id = AgentId::new("alpha");
    let beta_id = AgentId::new("beta");

    // Seed an old running job for alpha (alphabetically before beta, so background::recover hits it first).
    let (alpha_conv, alpha_turn) = idle_conversation(&owner, &alpha_id).await;
    let old_running = background::start_job(
        &store, &alpha_id, alpha_conv, alpha_turn, None, "old_call", "Old job",
    )
    .await
    .unwrap();

    // Seed a leftover queued routine turn for beta.
    let now = DateTime::<Utc>::from(SystemTime::now());
    let past = now - TimeDelta::days(800);
    let routine = RoutineChange {
        cron: Some("0 0 1 1 *"),
        zone: Some("UTC"),
        prompt: Some("Run check"),
        check_script: None,
        condition: None,
        on: None,
        ..Default::default()
    };
    cron::set(&store, &beta_id, "check", routine, past)
        .await
        .unwrap()
        .unwrap();
    let batch = tick::tick(&store, now).await;
    drop(batch);
    let leftover: i64 = scalar(
        &owner,
        "SELECT count(*) FROM talk.turns t WHERE t.agent_id = 'beta' AND talk.pending_routine(t)",
        &[],
    )
    .await;
    assert_eq!(leftover, 1, "beta has one queued leftover routine turn");

    let release_file = stand_in.home.join("release-leftover");
    let _ = std::fs::remove_file(&release_file);
    let subagent_line = json!({
        "type": "message",
        "id": "sub_leftover",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "Leftover finding."}]}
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
            "id": "d_leftover",
            "call": "call_leftover",
            "label": "Leftover check",
            "task": detached_task,
            "context": ""
        }),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a_leftover", Some(1), "Started leftover check."),
    ]);
    stand_in.every(&[
        opening_line(),
        answer_frame("a_wake", Some(1), "Delivered leftover finding."),
    ]);

    // Hold alpha's running job row so background::recover pauses, and hold a delivered_mid_run
    // delivery row for alpha so intake::recover_pending_deliveries pauses after scheduler::pending
    // queues beta's turn without blocking beta's own turn.
    let hold_decision = Uuid::new_v4();
    let hold_delivery = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, content, content_sha256)
             VALUES ('a2a_note:alpha:hold-msg', 'agent', 'alpha', $1::text, $2, 'user', 'held', 'held')",
            &[&alpha_conv.to_string(), &alpha_turn],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO public.intake_decisions (decision_id, request_key, agent, source, speaker_kind, route, decided_by, timeline_line)
             VALUES ($1, 'hold-2741', 'alpha', 'agent', 'agent', 'aside', 'test', 'held')",
            &[&hold_decision],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO public.agent_deliveries (
                 delivery_id, decision_id, target_agent, sender_agent, message_id,
                 agent_chat_conversation, agent_chat_message_uid, target_conversation,
                 thread_root_decision_id, round_trip_count, decision, decided_by, state,
                 target_timeline_line, delivered_at
             ) VALUES (
                 $1, $2, 'alpha', 'beta', 'hold-msg',
                 $3, 'a2a_note:alpha:hold-msg', $3,
                 $2, 1, 'aside', 'test', 'delivered_mid_run',
                 'held', now()
             )",
            &[&hold_delivery, &hold_decision, &alpha_conv],
        )
        .await
        .unwrap();
    let lock_bg = owner_client(&db).await;
    lock_bg.batch_execute("BEGIN").await.unwrap();
    lock_bg
        .query_one(
            "SELECT 1 FROM talk.background_jobs WHERE job_id = $1 FOR UPDATE",
            &[&old_running],
        )
        .await
        .unwrap();
    let lock_intake = owner_client(&db).await;
    lock_intake.batch_execute("BEGIN").await.unwrap();
    lock_intake
        .query_one(
            "SELECT 1 FROM public.agent_deliveries WHERE delivery_id = $1 FOR UPDATE",
            &[&hold_delivery],
        )
        .await
        .unwrap();

    let magpie = Magpie::start(Vec::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core = lina_core::serve::Core {
        app: None,
        cors: None,
        engine: stand_in.script.clone(),
        engine_limit: lina_core::serve::DEFAULT_ENGINE_LIMIT,
        forge: None,
        forge_sync: None,
        goal_driver: false,
        hold: std::time::Duration::from_secs(1800),
        home: stand_in.home.clone(),
        large_files: lina_core::large_files::LargeFiles::built_in(
            stand_in.home.join("large-files"),
        ),
        lease: std::time::Duration::from_secs(90),
        model: lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap(),
        owner: lina_core::serve::Owner::local(),
        owner_store: lina_core::store::OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
            .await
            .unwrap(),
        preview_life: std::time::Duration::from_secs(1800),
        public_url: None,
        screen_summaries: None,
        secrets: None,
        spool: None,
        stall: lina_core::goals::STALL,
        store: store.clone(),
        ticket_life: std::time::Duration::from_secs(30),
        tool_limit: std::time::Duration::from_secs(60),
        token: TOKEN.into(),
    };
    let serve_task = tokio::spawn(lina_core::serve::serve(listener, core));

    // On unchanged code, beta starts before intake blocks and inserts its job while recover hasn't run.
    // On fixed code, background::recover runs first and waits on lock_bg.
    wait_until(
        "beta started a job or background::recover waited on lock",
        async || {
            let beta_jobs: i64 = scalar(
                &owner,
                "SELECT count(*) FROM talk.background_jobs WHERE agent_id = 'beta'",
                &[],
            )
            .await;
            let recover_waiting: bool = scalar(
                &owner,
                "SELECT EXISTS (
                    SELECT FROM pg_stat_activity
                    WHERE datname = current_database()
                      AND wait_event_type = 'Lock'
                      AND query LIKE '%interrupted by restart%'
                )",
                &[],
            )
            .await;
            (beta_jobs > 0 || recover_waiting).then_some(())
        },
    )
    .await;

    lock_intake.batch_execute("COMMIT").await.unwrap();
    lock_bg.batch_execute("COMMIT").await.unwrap();

    let beta_job = wait_until("beta's job row exists", async || {
        owner
            .query_opt(
                "SELECT job_id FROM talk.background_jobs WHERE agent_id = 'beta' LIMIT 1",
                &[],
            )
            .await
            .unwrap()
            .map(|r| r.get::<_, Uuid>(0))
    })
    .await;
    // Wait until alpha's old running job is recovered before letting beta's detached task finish,
    // so on unchanged code background::recover deterministically fails beta's job while it runs.
    let old_rec = wait_until("alpha's old running job is recovered", async || {
        let rec = background::job(&store, &alpha_id, old_running)
            .await
            .unwrap()?;
        (rec.state != "running").then_some(rec)
    })
    .await;
    std::fs::write(&release_file, "go").unwrap();

    let beta_rec = wait_until("beta's job reaches a final state", async || {
        let rec = background::job(&store, &beta_id, beta_job).await.unwrap()?;
        matches!(
            rec.state.as_str(),
            "delivered" | "failed" | "cancelled" | "stale"
        )
        .then_some(rec)
    })
    .await;

    serve_task.abort();
    assert_eq!(old_rec.state, "failed", "{old_rec:?}");
    assert_eq!(
        old_rec.error_text.as_deref(),
        Some("interrupted by restart"),
        "{old_rec:?}"
    );
    assert_eq!(beta_rec.state, "delivered", "{beta_rec:?}");
    assert_eq!(beta_rec.error_text, None, "{beta_rec:?}");
    assert!(
        beta_rec
            .result_text
            .as_deref()
            .is_some_and(|s| s.contains("Leftover finding.")),
        "{beta_rec:?}"
    );
}
