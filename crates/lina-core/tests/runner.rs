//! The runner protocol (lina#1152, check W3 of the build 3 design on lina#1306) through the real `lina-core serve`
//! with scripted clients: of two machines racing for one run one wins, a poll renews the holder's lease, a lapsed lease
//! loses the run and queues its task's next attempt for the other machine, and an end report under a claim that does
//! not hold the run changes no row and no event.

#[expect(dead_code, reason = "the core asks magpie nothing here")]
mod magpie;
#[expect(dead_code, reason = "this test starts its core with arguments only")]
mod server;
mod support;

use std::time::{Duration, Instant, SystemTime};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, GoalId, MachineId, NewRun, NewTask, StartedBy, TaskId, TaskKind};
use magpie::Magpie;
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::Core;
use uuid::Uuid;

/// Short, so the holder's lease runs out well before the tick after the next.
const LEASE: &str = "2";

/// Every table the work record has, and the events.
const TABLES: [&str; 12] = [
    "work.machines",
    "work.goals",
    "work.tasks",
    "work.parts",
    "work.runs",
    "work.artifacts",
    "work.waits",
    "work.corrections",
    "work.retros",
    "work.schedules",
    "work.fires",
    "memory.events",
];

/// A scripted runner: one machine's token against the core's runner paths.
struct Runner {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl Runner {
    /// The poll's answer, with each held claim as (run, claim).
    async fn poll(&self, room: u32, claims: &[(&str, &str)]) -> Value {
        let claims: Vec<Value> = claims
            .iter()
            .map(|(run, claim)| json!({"run": run, "claim": claim}))
            .collect();
        let response = self
            .client
            .post(format!("{}/poll", self.base))
            .bearer_auth(&self.token)
            .json(&json!({"room": room, "tools": ["claude"], "claims": claims}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    async fn end(&self, run: &str, claim: &str, memo: &str) -> StatusCode {
        let report =
            json!({"claim": claim, "cause": "exit", "exit_code": 0, "memo": memo, "head": null});
        let response = self
            .client
            .post(format!("{}/runs/{run}/end", self.base))
            .bearer_auth(&self.token)
            .json(&report)
            .send()
            .await
            .unwrap();
        let status = response.status();
        if status == StatusCode::CONFLICT {
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["error"]["code"], "stale_claim");
        }
        status
    }
}

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// An open goal of alpha in a new conversation of kind goal, with one task of kind other and its queued run.
async fn queued_task(store: &Store) -> TaskId {
    let owner = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&owner, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    shared(store, async |transaction| {
        let goal: GoalId =
            work::goal_open(transaction, &owner, conversation, "ship", "do it", None).await?;
        let task = NewTask {
            title: "ship".to_owned(),
            done_when: "it is shipped".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "ship it".to_owned(),
            skills: Vec::new(),
            tool: None,
            reviewer: None,
            after: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief: "ship it",
            started_by: StartedBy::Plan,
            tool: None,
        };
        work::run_queue(transaction, task, new).await?;
        Ok(task)
    })
    .await
}

/// A joined machine and its token.
async fn machine(store: &Store, name: &str) -> (MachineId, String) {
    let token = format!("synthetic-token-{name}");
    let machine = shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        work::machine_invite(transaction, name, &keeper, name, Duration::from_secs(600)).await?;
        work::machine_join(transaction, name, &token).await
    })
    .await
    .unwrap();
    (machine, token)
}

/// A digest of every row of the work record and of the events.
async fn snapshot(store: &Store) -> Vec<String> {
    shared(store, async |transaction| {
        let mut prints = Vec::new();
        for table in TABLES {
            let sql = format!(
                "SELECT md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), '')) FROM {table} t"
            );
            prints.push(transaction.query_one(&sql, &[]).await?.get(0));
        }
        Ok(prints)
    })
    .await
}

/// The run as (state, cause, machine, lease_until, memo).
async fn run(
    store: &Store,
    run: Uuid,
) -> (
    String,
    String,
    Option<Uuid>,
    Option<SystemTime>,
    Option<String>,
) {
    shared(store, async |transaction| {
        let row = transaction
            .query_one(
                "SELECT state, cause, machine_id, lease_until, memo FROM work.runs WHERE run_id = $1",
                &[&run],
            )
            .await?;
        Ok((row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
    })
    .await
}

/// The queued run of attempt 2 of the task, if there is one.
async fn second_attempt(store: &Store, task: TaskId) -> Option<Uuid> {
    shared(store, async |transaction| {
        Ok(transaction
            .query_opt(
                "SELECT run_id FROM work.runs WHERE task_id = $1 AND attempt = 2 AND state = 'queued'",
                &[&task.0],
            )
            .await?
            .map(|row| row.get(0)))
    })
    .await
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[tokio::test]
async fn one_of_two_racing_machines_holds_the_run_and_a_lost_holder_changes_nothing() {
    let database = support::database("runner_claim");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let task = queued_task(&store).await;
    let (first_machine, first_token) = machine(&store, "first").await;
    let (second_machine, second_token) = machine(&store, "second").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_args(&database, &magpie, &[], &["--lease", LEASE]);
    let base = format!("{}/runner", core.agents.strip_suffix("/agents").unwrap());
    let client = reqwest::Client::new();
    let runner = |token: &str| Runner {
        client: client.clone(),
        base: base.clone(),
        token: token.to_owned(),
    };
    let (first, second) = (runner(&first_token), runner(&second_token));

    let cursor = store.last_event().await.unwrap();
    let (a, b) = tokio::join!(first.poll(1, &[]), second.poll(1, &[]));
    assert_eq!(a["lease"].as_f64(), Some(2.0));
    assert_ne!(a["run"].is_null(), b["run"].is_null(), "{a} {b}");
    let (holder, holder_machine, won, loser, lost) = if a["run"].is_null() {
        (&second, second_machine, &b, &first, &a)
    } else {
        (&first, first_machine, &a, &second, &b)
    };
    assert_eq!(
        (lost["run"].clone(), lost["stop"].clone()),
        (Value::Null, json!([]))
    );
    let given = &won["run"];
    assert_eq!(text(&given["task"]), task.0.to_string());
    assert_eq!(given["tool"], "claude");
    assert_eq!(given["brief"], "ship it");
    assert_eq!(
        (given["repo"].clone(), given["base"].clone()),
        (Value::Null, Value::Null)
    );
    let (first_run, first_claim) = (text(&given["run"]), text(&given["claim"]));
    let first_id: Uuid = first_run.parse().unwrap();
    let (state, _, on, lease_until, _) = run(&store, first_id).await;
    assert_eq!((state.as_str(), on), ("running", Some(holder_machine.0)));
    let events = store.events_after(cursor).await.unwrap();
    let events: Vec<_> = events
        .iter()
        .map(|event| {
            (
                event.source.as_str(),
                event.kind.as_str(),
                event.id.as_str(),
            )
        })
        .collect();
    assert_eq!(events, [("work", "run", first_run)]);

    // A claim that never held the run ends nothing.
    let before = snapshot(&store).await;
    let never_held = Uuid::new_v4().to_string();
    assert_eq!(
        loser.end(first_run, &never_held, "not mine").await,
        StatusCode::CONFLICT
    );
    assert_eq!(snapshot(&store).await, before);

    // The holder's heartbeat renews its lease.
    let beat = holder.poll(0, &[(first_run, first_claim)]).await;
    assert_eq!(
        (beat["run"].clone(), beat["stop"].clone()),
        (Value::Null, json!([]))
    );
    let (_, _, _, renewed, _) = run(&store, first_id).await;
    assert!(renewed > lease_until, "{renewed:?} after {lease_until:?}");

    // The holder goes silent; a tick finds its lease run out.
    let deadline = Instant::now() + Duration::from_secs(30);
    let next = loop {
        let (state, cause, _, _, _) = run(&store, first_id).await;
        if let ("rejected", "lost", Some(next)) = (
            state.as_str(),
            cause.as_str(),
            second_attempt(&store, task).await,
        ) {
            break next;
        }
        assert!(Instant::now() < deadline, "the run is still {state}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };

    let taken = loser.poll(1, &[]).await;
    let given = &taken["run"];
    assert_eq!(text(&given["run"]), next.to_string());
    assert_eq!(text(&given["task"]), task.0.to_string());
    let (next_run, next_claim) = (text(&given["run"]), text(&given["claim"]));

    // The lost holder's late report and poll change nothing, well before the next tick.
    let before = snapshot(&store).await;
    assert_eq!(
        holder.end(first_run, first_claim, "late").await,
        StatusCode::CONFLICT
    );
    assert_eq!(snapshot(&store).await, before);
    let late = holder.poll(0, &[(first_run, first_claim)]).await;
    assert_eq!(late["stop"], json!([first_run]));

    assert_eq!(
        loser.end(next_run, next_claim, "shipped").await,
        StatusCode::NO_CONTENT
    );
    let (state, cause, _, _, memo) = run(&store, next).await;
    assert_eq!(
        (state.as_str(), cause.as_str(), memo.as_deref()),
        ("checking", "exit", Some("shipped"))
    );
}
