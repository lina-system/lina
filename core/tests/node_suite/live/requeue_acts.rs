//! Pressure requeue paired with outward-act receipts (lina#1984, lina#165, lina#1041):
//! a run moved to another node under drain repeats no outward act that already took effect,
//! and an unresolved act stays `outcome_unknown` and blocks completion.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Mutex;

use lina_core::artifacts;
use lina_core::goals::{
    self, ActEvidence, ActLookup, Answer, GoalId, NewRun, NewTask, RunId, StartedBy, TaskId,
    TaskKind, TaskNeeds, TodoId, Unknown,
};
use lina_core::store::AgentId;
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::server::{Core, GOAL_DRIVER_ON};
use super::super::{eventually, run_state};
use super::{Harness, ScriptedRunner, StatusCode, TaskOpts, capacity, prepare};

struct Taken {
    run: RunId,
    claim: String,
    brief: String,
}

#[derive(Default)]
struct ReceiverState {
    counts: BTreeMap<String, usize>,
    items: BTreeMap<usize, usize>,
    receipts: BTreeMap<String, ActEvidence>,
    lookups: usize,
}

struct FakeReceiver {
    state: Mutex<ReceiverState>,
    confirm_receipts: bool,
}

impl FakeReceiver {
    fn new(confirm_receipts: bool) -> Self {
        Self {
            state: Mutex::new(ReceiverState::default()),
            confirm_receipts,
        }
    }

    fn accept(&self, item: usize, key: &str, content: &Value) {
        let mut st = self.state.lock().unwrap();
        *st.counts.entry(key.to_owned()).or_default() += 1;
        *st.items.entry(item).or_default() += 1;
        st.receipts.insert(
            key.to_owned(),
            ActEvidence {
                account_ref: goals::account_ref(content),
                destination_ref: goals::destination_ref(content),
                request_ref: Some(key.to_owned()),
                attempt: Some(1),
                evidence_ref: Some(format!("rcpt-{item}")),
                lookup_method: Some("receiver_lookup".to_owned()),
            },
        );
    }

    fn lookup(&self, unknown: &Unknown) -> ActLookup {
        let mut st = self.state.lock().unwrap();
        st.lookups += 1;
        if self.confirm_receipts
            && let Some(ev) = st.receipts.get(&unknown.key)
        {
            return ActLookup::Done(ev.clone());
        }
        ActLookup::Inconclusive {
            lookup_method: Some("receiver_lookup".to_owned()),
            evidence_ref: None,
        }
    }

    fn total_requests(&self) -> usize {
        self.state.lock().unwrap().counts.values().sum()
    }

    fn requests_for(&self, key: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .counts
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    fn item_counts(&self) -> BTreeMap<usize, usize> {
        self.state.lock().unwrap().items.clone()
    }

    fn lookups(&self) -> usize {
        self.state.lock().unwrap().lookups
    }
}

fn engine_capacity(memory: u64) -> Value {
    let mut body = capacity(memory);
    body["tools"] = json!(["lina-engine"]);
    body
}

async fn take_engine(node: &ScriptedRunner, body: Value) -> Taken {
    let taken = node.poll_and_start(body).await;
    let run = &taken["run"];
    assert!(run.is_object(), "expected claimed run, got {taken}");
    Taken {
        run: RunId(run["run"].as_str().unwrap().parse().unwrap()),
        claim: run["claim"].as_str().unwrap().to_owned(),
        brief: run["brief"].as_str().unwrap().to_owned(),
    }
}

async fn drain_poll(node: &ScriptedRunner, run: RunId, claim: &str) -> Value {
    let mut body = engine_capacity(0);
    body["room"] = json!(10);
    body["claims"] = json!([{"run": run.0, "claim": claim}]);
    body["live"]["avail_cpus"] = json!(0);
    body["live"]["pressure"] = json!("drain");
    node.poll_and_start(body).await
}

async fn act(node: &ScriptedRunner, run: RunId, claim: &str, args: Value) -> (StatusCode, Value) {
    let response = node
        .client
        .post(format!("{}/runs/{}/act", node.base, run.0))
        .bearer_auth(&node.token)
        .json(&json!({"claim": claim, "args": args}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

fn item_args(item: usize, node_label: &str, run_label: &str) -> Value {
    json!({
        "call": "begin",
        "kind": "message_send",
        "summary": format!("Deliver item {item}"),
        "content": {
            "account": "acct-batch",
            "destination": "https://receiver.example.com/items",
            "request_ref": format!("item-{item}"),
            "item": item,
            "node": node_label,
            "run": run_label,
        }
    })
}

fn item_args_reordered(item: usize, node_label: &str, run_label: &str) -> Value {
    json!({
        "call": "begin",
        "kind": "message_send",
        "summary": format!("Deliver item {item}"),
        "content": {
            "run": run_label,
            "node": node_label,
            "item": item,
            "request_ref": format!("item-{item}"),
            "destination": "https://receiver.example.com/items",
            "account": "acct-batch",
        }
    })
}

async fn approve(h: &Harness, todo: &Value) {
    let todo = TodoId(todo.as_str().unwrap().parse().unwrap());
    let alpha = AgentId::new("alpha");
    let ended = h
        .store
        .scoped(&alpha, async |tx| {
            goals::todo_answer(tx, todo, Answer::Option("approve")).await
        })
        .await
        .unwrap();
    assert!(matches!(ended, goals::Answered::Ended(_)), "{ended:?}");
}

async fn begin_approved(
    h: &Harness,
    node: &ScriptedRunner,
    run: RunId,
    claim: &str,
    args: &Value,
) -> String {
    let (status, waits) = act(node, run, claim, args.clone()).await;
    assert_eq!(
        (status, waits["answer"].as_str()),
        (StatusCode::OK, Some("wait")),
        "{waits}"
    );
    approve(h, &waits["todo"]).await;
    let (status, begun) = act(node, run, claim, args.clone()).await;
    assert_eq!(
        (status, begun["answer"].as_str()),
        (StatusCode::OK, Some("go")),
        "{begun}"
    );
    begun["key"].as_str().unwrap().to_owned()
}

async fn end_act(
    node: &ScriptedRunner,
    run: RunId,
    claim: &str,
    key: &str,
    ok: Option<bool>,
    result: &str,
) -> Value {
    let mut args = json!({"call": "end", "key": key, "result": result});
    if let Some(flag) = ok {
        args["ok"] = json!(flag);
    }
    let (status, reply) = act(node, run, claim, args).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

async fn upload_file(
    node: &ScriptedRunner,
    run: RunId,
    claim: &str,
    name: &str,
    bytes: &[u8],
) -> StatusCode {
    let digest: String = artifacts::sha256(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    node.client
        .put(format!("{}/runs/{}/artifacts/{name}", node.base, run.0))
        .bearer_auth(&node.token)
        .header("x-lina-claim", claim)
        .header("x-lina-sha256", digest)
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap()
        .status()
}

async fn post_end_bytes(
    node: &ScriptedRunner,
    run: RunId,
    claim: &str,
    route: &str,
    bytes: &[u8],
) -> (StatusCode, Option<String>, Value) {
    let resp = node
        .client
        .post(format!("{}/runs/{}/{route}", node.base, run.0))
        .bearer_auth(&node.token)
        .header("x-lina-claim", claim)
        .header("content-type", "application/json")
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let outcome = resp
        .headers()
        .get("x-lina-end-outcome")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp.json().await.unwrap_or(Value::Null);
    (status, outcome, body)
}

async fn finish_with_end_report(node: &ScriptedRunner, run: RunId, claim: &str, result_md: &str) {
    let payload = json!({
        "claim": claim,
        "checks": false,
        "cause": "exit",
        "exit_code": 0,
        "result": result_md,
        "head": null,
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let (status, outcome, body) = post_end_bytes(node, run, claim, "end-report", &bytes).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(outcome.as_deref(), Some("pending"));
    let (status, outcome, body) = post_end_bytes(node, run, claim, "end", &bytes).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(outcome.as_deref(), Some("recorded"));
}

async fn verify_evicted_and_clear_cooldown(h: &Harness, run: RunId, from: Uuid) {
    h.shared(async |tx| {
        let updated = tx
            .execute(
                "UPDATE goals.runs SET not_before = now()
                 WHERE run_id = $1 AND state = 'queued' AND requeue_reason = 'pressure'
                   AND requeue_count = 1 AND requeue_from = $2
                   AND not_before >= state_at + interval '5 seconds'
                   AND claim IS NULL AND NOT start_accepted",
                &[&run.0, &from],
            )
            .await?;
        assert_eq!(updated, 1);
        Ok(())
    })
    .await;
}

async fn run_lease_live(h: &Harness, run: RunId) -> bool {
    h.shared(async |tx| {
        Ok(tx
            .query_one(
                "SELECT lease_until > clock_timestamp() FROM goals.runs WHERE run_id = $1",
                &[&run.0],
            )
            .await?
            .get(0))
    })
    .await
}

async fn claim_generation(h: &Harness, run: RunId) -> i64 {
    h.shared(async |tx| {
        Ok(tx
            .query_one(
                "SELECT claim_generation FROM goals.runs WHERE run_id = $1",
                &[&run.0],
            )
            .await?
            .get(0))
    })
    .await
}

async fn task_state(h: &Harness, task: TaskId) -> String {
    h.shared(async |tx| {
        Ok(tx
            .query_one(
                "SELECT state FROM goals.tasks WHERE task_id = $1",
                &[&task.0],
            )
            .await?
            .get(0))
    })
    .await
}

type ActRow = (String, String, Option<String>, Option<String>, i32);

async fn act_rows(h: &Harness, task: TaskId) -> Vec<ActRow> {
    h.shared(async |tx| {
        Ok(tx
            .query(
                "SELECT key, state, outcome_source, evidence_ref, attempt
                 FROM goals.acts WHERE task_id = $1 ORDER BY created_at, act_id",
                &[&task.0],
            )
            .await?
            .into_iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
            .collect())
    })
    .await
}

type AttemptRow = (String, i32, i64, String, Option<String>, Option<String>);

async fn attempt_rows(h: &Harness, task: TaskId) -> Vec<AttemptRow> {
    h.shared(async |tx| {
        Ok(tx
            .query(
                "SELECT a.key, h.attempt, h.claim_generation, h.state, h.outcome_source, h.evidence_ref
                 FROM goals.act_attempts h JOIN goals.acts a USING (act_id)
                 WHERE a.task_id = $1 ORDER BY a.created_at, a.act_id, h.attempt",
                &[&task.0],
            )
            .await?
            .into_iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)))
            .collect())
    })
    .await
}

async fn count_sql(h: &Harness, sql: &str, id: Uuid) -> i64 {
    h.shared(async |tx| Ok(tx.query_one(sql, &[&id]).await?.get(0)))
        .await
}

#[tokio::test]
async fn interrupted_item_four_with_failed_final_save_evicts_on_time_and_finishes_all_eight_once() {
    let h = Harness::with_args("requeue_eight", &["--lease", "90"]).await;
    let (first_id, first_token) = h.join("first").await;
    let (_, second_token) = h.join("second").await;
    let first = h.scripted(&first_token);
    let second = h.scripted(&second_token);
    let receiver = FakeReceiver::new(true);

    let (_, task, run) = h
        .queue_one(
            "Deliver eight items",
            TaskOpts {
                done_when: r#"{"nonempty_files":["deliveries.json"]}"#,
                ..Default::default()
            },
        )
        .await;
    let one = take_engine(&first, engine_capacity(32768)).await;
    assert_eq!(one.run, run);
    assert_eq!(claim_generation(&h, run).await, 1);

    let mut keys = Vec::new();
    for item in 1..=3 {
        let args = item_args(item, "first", "r1");
        let key = begin_approved(&h, &first, run, &one.claim, &args).await;
        receiver.accept(item, &key, &args["content"]);
        assert_eq!(
            end_act(
                &first,
                run,
                &one.claim,
                &key,
                Some(true),
                &format!("accepted #{item}")
            )
            .await["recorded"],
            "done"
        );
        keys.push(key);
    }

    // Item four is accepted by the receiver, then interrupted before `act_end` runs.
    let fourth_args = item_args(4, "first", "r1");
    let fourth_key = begin_approved(&h, &first, run, &one.claim, &fourth_args).await;
    receiver.accept(4, &fourth_key, &fourth_args["content"]);
    keys.push(fourth_key.clone());

    // Fail the final save before eviction: no `pending` end report may be recorded to block requeue.
    let blocker = h.core.home.join(".end-report-key");
    fs::create_dir_all(&blocker).unwrap();
    let failed_payload = serde_json::to_vec(&json!({
        "claim": one.claim,
        "checks": false,
        "cause": "exit",
        "exit_code": 0,
        "result": "result: blocked\nstands: Interrupted at item 4.\nnext: Retry.\n",
        "head": null,
    }))
    .unwrap();
    let (status, _, err_body) =
        post_end_bytes(&first, run, &one.claim, "end-report", &failed_payload).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{err_body}");
    assert_eq!(err_body["error"]["code"], "end_store_unavailable");
    assert_eq!(
        count_sql(
            &h,
            "SELECT count(*) FROM goals.end_reports WHERE run_id = $1",
            run.0
        )
        .await,
        0
    );
    assert!(run_lease_live(&h, run).await);

    // Drain evicts the run on the very next poll while its lease is still live.
    let evicted = drain_poll(&first, run, &one.claim).await;
    assert_eq!(evicted["stop"], json!([run.0]));
    assert_eq!(run_state(&h.store, run).await, "queued");
    fs::remove_dir(&blocker).unwrap();

    // Eviction marks only the in-flight item `outcome_unknown` in both current and history tables.
    let before_read = act_rows(&h, task).await;
    assert_eq!(before_read.len(), 4);
    for (idx, key) in keys.iter().take(3).enumerate() {
        assert_eq!(
            before_read[idx],
            (
                key.clone(),
                "done".to_owned(),
                Some("worker_report".to_owned()),
                None,
                1
            )
        );
    }
    assert_eq!(
        before_read[3],
        (
            fourth_key.clone(),
            "outcome_unknown".to_owned(),
            None,
            None,
            1
        )
    );
    let attempts_before = attempt_rows(&h, task).await;
    assert_eq!(attempts_before[3].3, "outcome_unknown");

    // Stale claim from the evicted node cannot report or begin acts.
    assert_eq!(
        act(&first, run, &one.claim, item_args(5, "first", "r1"))
            .await
            .0,
        StatusCode::CONFLICT
    );

    // Read-only reconciliation confirms item four's receipt without opening a person question.
    goals::acts_settle_with(&h.store, async |u| receiver.lookup(u)).await;
    assert_eq!(receiver.lookups(), 1);
    assert_eq!(
        act_rows(&h, task).await[3],
        (
            fourth_key.clone(),
            "done".to_owned(),
            Some("receiver_proof".to_owned()),
            Some("rcpt-4".to_owned()),
            1,
        )
    );
    assert_eq!(
        attempt_rows(&h, task).await[3],
        (
            fourth_key.clone(),
            1,
            1,
            "done".to_owned(),
            Some("receiver_proof".to_owned()),
            Some("rcpt-4".to_owned()),
        )
    );
    assert_eq!(
        count_sql(
            &h,
            "SELECT count(*) FROM goals.todos WHERE task_id = $1 AND starts_with(once_key, 'act:')",
            task.0
        )
        .await,
        0
    );

    // Wait out cooldown gate: neither node claims early, and the former node cannot reclaim.
    assert!(prepare(&second, &engine_capacity(32768)).await.is_null());
    verify_evicted_and_clear_cooldown(&h, run, first_id.0).await;
    assert!(prepare(&first, &engine_capacity(32768)).await.is_null());

    let two = take_engine(&second, engine_capacity(32768)).await;
    assert_eq!(two.run, run);
    assert_ne!(two.claim, one.claim);
    assert_eq!(claim_generation(&h, run).await, 2);
    assert!(
        two.brief.contains("Source: receiver proof.") && two.brief.contains("Evidence: rcpt-4."),
        "{}",
        two.brief
    );

    // Node two replays items 1..=4 (all answered `done` from the record) and delivers 5..=8 once each.
    for item in 1..=4 {
        let args = item_args_reordered(item, "second", "r2");
        let (status, reply) = act(&second, run, &two.claim, args).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["answer"], "done", "item {item}: {reply}");
        assert_eq!(reply["key"], keys[item - 1], "item {item}: {reply}");
    }
    for item in 5..=8 {
        let args = item_args_reordered(item, "second", "r2");
        let key = begin_approved(&h, &second, run, &two.claim, &args).await;
        receiver.accept(item, &key, &args["content"]);
        assert_eq!(
            end_act(
                &second,
                run,
                &two.claim,
                &key,
                Some(true),
                &format!("accepted #{item}")
            )
            .await["recorded"],
            "done"
        );
        keys.push(key);
    }

    let summary = serde_json::to_vec(&json!({"items": [1, 2, 3, 4, 5, 6, 7, 8]})).unwrap();
    assert_eq!(
        upload_file(&second, run, &two.claim, "deliveries.json", &summary).await,
        StatusCode::NO_CONTENT
    );
    finish_with_end_report(
        &second,
        run,
        &two.claim,
        "result: done\nstands: All eight items delivered once.\nnext: Review deliveries.\nartifacts: deliveries.json\n",
    )
    .await;
    h.reaches(run, "proven").await;
    assert_eq!(task_state(&h, task).await, "done");

    let expected_items: BTreeMap<usize, usize> = (1..=8).map(|i| (i, 1)).collect();
    assert_eq!(receiver.item_counts(), expected_items);
    assert_eq!(receiver.total_requests(), 8);
    for key in &keys {
        assert_eq!(receiver.requests_for(key), 1, "{key}");
    }
    let final_attempts = attempt_rows(&h, task).await;
    assert_eq!(final_attempts.len(), 8);
    for (idx, row) in final_attempts.iter().enumerate() {
        let expected_gen = if idx < 4 { 1 } else { 2 };
        let expected_source = if idx == 3 {
            "receiver_proof"
        } else {
            "worker_report"
        };
        assert_eq!(row.1, 1);
        assert_eq!(row.2, expected_gen);
        assert_eq!(row.3, "done");
        assert_eq!(row.4.as_deref(), Some(expected_source));
    }
    assert_eq!(
        count_sql(
            &h,
            "SELECT count(*) FROM goals.end_reports WHERE run_id = $1 AND state = 'recorded'",
            run.0
        )
        .await,
        1
    );
}

#[tokio::test]
async fn evict_after_completed_act_yields_one_target_request() {
    let h = Harness::with_args("requeue_act_done", &["--lease", "90"]).await;
    let (first_id, first_token) = h.join("first").await;
    let (_, second_token) = h.join("second").await;
    let first = h.scripted(&first_token);
    let second = h.scripted(&second_token);
    let receiver = FakeReceiver::new(true);

    let (_, task, run) = h.queue_one("Send once", TaskOpts::default()).await;
    let one = take_engine(&first, engine_capacity(32768)).await;
    let args = item_args(1, "first", "r1");
    let key = begin_approved(&h, &first, run, &one.claim, &args).await;
    receiver.accept(1, &key, &args["content"]);
    assert_eq!(
        end_act(&first, run, &one.claim, &key, Some(true), "sent #1").await["recorded"],
        "done"
    );

    assert_eq!(
        drain_poll(&first, run, &one.claim).await["stop"],
        json!([run.0])
    );
    assert_eq!(run_state(&h.store, run).await, "queued");
    assert_eq!(
        act_rows(&h, task).await,
        [(
            key.clone(),
            "done".to_owned(),
            Some("worker_report".to_owned()),
            None,
            1
        )]
    );
    assert_eq!(
        act(&first, run, &one.claim, args).await.0,
        StatusCode::CONFLICT
    );

    verify_evicted_and_clear_cooldown(&h, run, first_id.0).await;
    let two = take_engine(&second, engine_capacity(32768)).await;
    assert_eq!(two.run, run);
    let (status, retry) = act(
        &second,
        run,
        &two.claim,
        item_args_reordered(1, "second", "r2"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry["answer"], "done", "{retry}");
    assert_eq!(retry["key"], key);
    assert_eq!(retry["result"], "sent #1");

    assert_eq!(receiver.total_requests(), 1);
    assert_eq!(receiver.requests_for(&key), 1);
    assert_eq!(attempt_rows(&h, task).await.len(), 1);
    assert_eq!(
        count_sql(
            &h,
            "SELECT count(*) FROM goals.todos WHERE task_id = $1",
            task.0
        )
        .await,
        1
    );
}

#[tokio::test]
async fn evict_after_lost_receipt_yields_one_target_request() {
    let h = Harness::with_args("requeue_act_lost", &["--lease", "90"]).await;
    let (first_id, first_token) = h.join("first").await;
    let (_, second_token) = h.join("second").await;
    let first = h.scripted(&first_token);
    let second = h.scripted(&second_token);
    let receiver = FakeReceiver::new(true);

    let (_, task, run) = h.queue_one("Send once", TaskOpts::default()).await;
    let one = take_engine(&first, engine_capacity(32768)).await;
    let args = item_args(1, "first", "r1");
    let key = begin_approved(&h, &first, run, &one.claim, &args).await;
    receiver.accept(1, &key, &args["content"]);
    // Receipt was lost before `act_end`; eviction moves the started act to `outcome_unknown`.

    assert_eq!(
        drain_poll(&first, run, &one.claim).await["stop"],
        json!([run.0])
    );
    assert_eq!(run_state(&h.store, run).await, "queued");
    assert_eq!(
        act_rows(&h, task).await,
        [(key.clone(), "outcome_unknown".to_owned(), None, None, 1)]
    );
    // A late end report from the evicted claim is fenced.
    assert_eq!(
        act(
            &first,
            run,
            &one.claim,
            json!({"call": "end", "key": key, "ok": true, "result": "late"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    verify_evicted_and_clear_cooldown(&h, run, first_id.0).await;
    let two = take_engine(&second, engine_capacity(32768)).await;
    let retry_args = item_args_reordered(1, "second", "r2");
    let (status, unknown) = act(&second, run, &two.claim, retry_args.clone()).await;
    assert_eq!(status, StatusCode::OK, "{unknown}");
    assert_eq!(unknown["answer"], "outcome_unknown", "{unknown}");
    assert_eq!(unknown["key"], key);
    assert_eq!(receiver.total_requests(), 1);

    // Once a read confirms the receipt, retrying the same key returns `done` without resending.
    goals::acts_settle_with(&h.store, async |u| receiver.lookup(u)).await;
    assert_eq!(receiver.lookups(), 1);
    let (status, settled) = act(&second, run, &two.claim, retry_args).await;
    assert_eq!(status, StatusCode::OK, "{settled}");
    assert_eq!(settled["answer"], "done", "{settled}");
    assert_eq!(settled["key"], key);
    assert_eq!(settled["result"], "the core read that it took effect");

    assert_eq!(receiver.total_requests(), 1);
    assert_eq!(receiver.requests_for(&key), 1);
    assert_eq!(
        attempt_rows(&h, task).await,
        [(
            key,
            1,
            1,
            "done".to_owned(),
            Some("receiver_proof".to_owned()),
            Some("rcpt-1".to_owned()),
        )]
    );
    assert_eq!(
        count_sql(
            &h,
            "SELECT count(*) FROM goals.todos WHERE task_id = $1 AND starts_with(once_key, 'act:')",
            task.0
        )
        .await,
        0
    );
}

#[tokio::test]
async fn unresolved_required_act_stays_outcome_unknown_and_blocks_success() {
    let h = Harness::with_args("requeue_act_unknown", &["--lease", "90"]).await;
    let (first_id, first_token) = h.join("first").await;
    let (_, second_token) = h.join("second").await;
    let first = h.scripted(&first_token);
    let second = h.scripted(&second_token);
    let receiver = FakeReceiver::new(false);

    let (_, task, run) = h
        .queue_one(
            "Required send",
            TaskOpts {
                done_when: r#"{"nonempty_files":["deliveries.json"]}"#,
                ..Default::default()
            },
        )
        .await;
    let one = take_engine(&first, engine_capacity(32768)).await;
    let args = item_args(1, "first", "r1");
    let key = begin_approved(&h, &first, run, &one.claim, &args).await;
    receiver.accept(1, &key, &args["content"]);

    assert_eq!(
        drain_poll(&first, run, &one.claim).await["stop"],
        json!([run.0])
    );
    assert_eq!(run_state(&h.store, run).await, "queued");
    goals::acts_settle_with(&h.store, async |u| receiver.lookup(u)).await;
    assert_eq!(receiver.lookups(), 1);
    assert_eq!(
        act_rows(&h, task).await,
        [(key.clone(), "outcome_unknown".to_owned(), None, None, 1)]
    );
    assert_eq!(
        count_sql(
            &h,
            "SELECT count(*) FROM goals.todos WHERE task_id = $1 AND state = 'open' AND starts_with(once_key, 'act:')",
            task.0
        )
        .await,
        1
    );

    verify_evicted_and_clear_cooldown(&h, run, first_id.0).await;
    let two = take_engine(&second, engine_capacity(32768)).await;
    assert!(
        two.brief
            .contains("- outcome_unknown: message_send, Deliver item 1."),
        "{}",
        two.brief
    );
    let (status, reply) = act(
        &second,
        run,
        &two.claim,
        item_args_reordered(1, "second", "r2"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["answer"], "outcome_unknown", "{reply}");
    assert_eq!(reply["key"], key);

    // Per the `lina_act` contract, even with the file check satisfied, an unknown act ends blocked.
    assert_eq!(
        upload_file(
            &second,
            run,
            &two.claim,
            "deliveries.json",
            br#"{"items":[]}"#
        )
        .await,
        StatusCode::NO_CONTENT
    );
    finish_with_end_report(
        &second,
        run,
        &two.claim,
        "result: blocked\nstands: Item 1 outcome is unknown.\nnext: Confirm delivery with the person.\n",
    )
    .await;
    let (cause, _, _, _) = h.reaches(run, "unverified").await;
    assert!(cause.contains("the run says it is blocked"), "{cause}");
    assert_eq!(task_state(&h, task).await, "planned");
    assert_eq!(
        act_rows(&h, task).await,
        [(key.clone(), "outcome_unknown".to_owned(), None, None, 1)]
    );
    assert_eq!(attempt_rows(&h, task).await[0].3, "outcome_unknown");
    assert_eq!(receiver.total_requests(), 1);
    assert_eq!(receiver.requests_for(&key), 1);
}

fn planned(title: &str, after: &[i32]) -> NewTask {
    NewTask {
        title: title.into(),
        purpose: title.into(),
        done_when: r#"{"nonempty_files":["deliveries.json"]}"#.into(),
        kind: TaskKind::Other { doer: None },
        brief: title.into(),
        skills: Vec::new(),
        tool: Some("lina-engine".into()),
        after: after.to_vec(),
        needs: TaskNeeds::default(),
        secrets: Vec::new(),
        proof: Vec::new(),
        outward: Vec::new(),
    }
}

/// Kills the core at once and starts another on the same store and home, with the goal driver on.
fn kill_and_restart(h: &mut Harness) {
    let pid = h.core.pid().to_string();
    let killed = std::process::Command::new("kill")
        .args(["-KILL", &pid])
        .status();
    assert!(killed.unwrap().success());
    let home = h.core.home.clone();
    let home = [("LINA_HOME", home.to_str().unwrap())];
    h.core = Core::launch(&h.db, &h.magpie, &home, GOAL_DRIVER_ON);
}

async fn plan(h: &Harness, goal: GoalId, tasks: &[NewTask]) -> Vec<TaskId> {
    h.shared(async |tx| goals::plan_change(tx, goal, tasks, &[]).await)
        .await
}

/// Waits until the task's first run is queued.
async fn queued(h: &Harness, task: TaskId) {
    eventually("the step is not queued", async || {
        h.shared(async |tx| {
            let sql = "SELECT FROM goals.runs WHERE task_id = $1 AND state = 'queued'";
            Ok(tx.query_opt(sql, &[&task.0]).await?.map(drop))
        })
        .await
    })
    .await
}

/// lina#675: the receiver took the write and its answer never came back. The core is killed there and again once the
/// step is done, and neither the step's retry nor the sweep writes a second time or starts the step after it.
#[tokio::test]
async fn a_write_whose_reply_was_lost_is_sent_once_and_the_step_after_it_waits_for_the_persons_word()
 {
    const RUNS: &str = "SELECT count(*) FROM goals.runs WHERE task_id = $1";
    let mut h = Harness::new("steps_lost_reply").await;
    let (_, token) = h.join("worker").await;
    let receiver = FakeReceiver::new(true);
    let goal = h.goal("Send the notes").await;
    let tasks = plan(&h, goal, &[planned("Send", &[]), planned("Report", &[1])]).await;
    let (send, report) = (tasks[0], tasks[1]);

    let run = h.queue_run(send, "Send", Some("lina-engine")).await;
    let node = h.scripted(&token);
    let one = take_engine(&node, engine_capacity(32768)).await;
    assert_eq!(one.run, run);
    let args = item_args(1, "worker", "r1");
    let key = begin_approved(&h, &node, run, &one.claim, &args).await;
    receiver.accept(1, &key, &args["content"]);
    kill_and_restart(&mut h);

    // The worker lives on and ends as blocked. The step is tried again, as the goal's session does it.
    let blocked = "result: blocked\nstands: The send got no answer.\nnext: Look it up.\n";
    finish_with_end_report(&h.scripted(&token), run, &one.claim, blocked).await;
    h.reaches(run, "unverified").await;
    let again = NewRun {
        brief: "Send, and look the item up first.",
        started_by: StartedBy::Agent,
        tool: Some("lina-engine"),
    };
    let retry = h
        .shared(async |tx| {
            let alpha = AgentId::new("alpha");
            let rejected = goals::Verdict::Rejected;
            assert!(goals::run_verdict(tx, run, &alpha, rejected, "No answer came.").await?);
            Ok(goals::run_queue(tx, send, again).await?.unwrap())
        })
        .await;
    let done = "result: done\nstands: Sent.\nnext: Report.\nartifacts: deliveries.json\n";
    let node = h.scripted(&token);
    let two = take_engine(&node, engine_capacity(32768)).await;
    assert_eq!(two.run, retry);
    let (status, reply) = act(
        &node,
        retry,
        &two.claim,
        item_args_reordered(1, "worker", "r2"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["answer"], "outcome_unknown", "{reply}");
    let file = br#"{"items":[1]}"#;
    let uploaded = upload_file(&node, retry, &two.claim, "deliveries.json", file).await;
    assert_eq!(uploaded, StatusCode::NO_CONTENT);
    finish_with_end_report(&node, retry, &two.claim, done).await;
    h.reaches(retry, "proven").await;
    assert_eq!(task_state(&h, send).await, "done");

    // The pass that starts the new independent step has looked at the waiting one too.
    let count = plan(&h, goal, &[planned("Count", &[])]).await[0];
    kill_and_restart(&mut h);
    queued(&h, count).await;
    assert_eq!(count_sql(&h, RUNS, report.0).await, 0);
    let question: Uuid = eventually("the person is not asked", async || {
        h.shared(async |tx| {
            let sql = "SELECT todo_id FROM goals.todos WHERE task_id = $1 AND state = 'open' AND starts_with(once_key, 'act:')";
            Ok(tx.query_opt(sql, &[&send.0]).await?.map(|r| r.get(0)))
        })
        .await
    })
    .await;
    let waits: Value = h
        .shared(async |tx| {
            let sql = "SELECT waits FROM goals.goal_stand WHERE goal_id = $1";
            Ok(tx.query_one(sql, &[&goal.0]).await?.get(0))
        })
        .await;
    let why = "nobody has confirmed whether this step of \"Send\" took effect: Deliver item 1";
    let held = json!({"kind": "held", "task": "Report", "why": why});
    assert!(waits.as_array().unwrap().contains(&held), "{waits}");

    let answered = h
        .store
        .scoped(&AgentId::new("alpha"), async |tx| {
            goals::todo_answer(tx, TodoId(question), Answer::Option(goals::WAS_DONE)).await
        })
        .await
        .unwrap();
    assert!(
        matches!(answered, goals::Answered::Ended(_)),
        "{answered:?}"
    );
    queued(&h, report).await;
    assert_eq!(count_sql(&h, RUNS, report.0).await, 1);
    assert_eq!(
        (receiver.total_requests(), receiver.requests_for(&key)),
        (1, 1)
    );
}
