use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::{Harness, TaskOpts};

const LEASE: &str = "90";

async fn take(node: &super::ScriptedRunner, claims: Value) -> Value {
    node.poll_and_start(
        json!({"room":1,"tools":["lina-engine"],"claims":claims,"facts":super::facts()}),
    )
    .await
}

const ENDED: &str = "result: done\nstands: It is shipped.\nnext: Nothing.\n";

struct Held {
    h: Harness,
    node: super::ScriptedRunner,
    token: String,
    run: String,
    claim: String,
    owner: Client,
}

async fn held(name: &str) -> Held {
    let h = Harness::with_args(name, &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    h.queue_one("ship", TaskOpts::default()).await;
    let taken = take(&node, json!([])).await;
    let run = taken["run"]["run"].as_str().unwrap().to_owned();
    let claim = taken["run"]["claim"].as_str().unwrap().to_owned();
    let (owner, connection) = tokio_postgres::connect(&h.db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    Held {
        h,
        node,
        token,
        run,
        claim,
        owner,
    }
}

fn call(claim: &str, request: Uuid) -> Value {
    json!({
        "claim": claim, "request_id": request, "model": "scripted",
        "input": 120, "output": 30, "cache_read": 400, "cache_write": 50, "prompt_tokens": 570,
        "started_at": 1_700_000_000_000_u64, "duration_ms": 2500, "first_token_ms": 300,
        "failed": false, "measured": true, "provided":["input", "output", "cache_read", "cache_write"],
    })
}

fn with(mut body: Value, patch: Value) -> Value {
    for (key, value) in patch.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

async fn post_as(h: &Held, token: Option<&str>, run: &str, body: &Value) -> (StatusCode, Value) {
    let mut request = h
        .node
        .client
        .post(format!("{}/runs/{run}/usage", h.node.base))
        .json(body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = if status == StatusCode::NO_CONTENT {
        Value::Null
    } else {
        response.json().await.unwrap()
    };
    (status, body)
}

async fn post(h: &Held, body: &Value) -> (StatusCode, Value) {
    post_as(h, Some(&h.token), &h.run, body).await
}

fn code(answer: &(StatusCode, Value)) -> (StatusCode, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or(""))
}

struct Stored {
    request: Uuid,
    agent: Option<String>,
    purpose: String,
    unmeasured: bool,
}

async fn stored(h: &Held, run: &str) -> Vec<Stored> {
    let run: Uuid = run.parse().unwrap();
    h.owner
        .query(
            "SELECT request_id, agent_id, purpose, usage IS NULL FROM public.model_calls WHERE run_id = $1 ORDER BY call_id",
            &[&run],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| Stored {
            request: r.get(0),
            agent: r.get(1),
            purpose: r.get(2),
            unmeasured: r.get(3),
        })
        .collect()
}

#[tokio::test]
async fn runtime652_live_engine_reports_usage_and_activity_before_finishing() {
    let h = held("live_engine_upgrade").await;
    let run = Uuid::parse_str(&h.run).unwrap();
    let report = call(&h.claim, Uuid::new_v4());
    let activity = async || {
        h.node.client.post(format!("{}/runs/{}/activity",h.node.base,h.run)).bearer_auth(&h.token)
        .json(&json!({"claim":h.claim,"lines":[{"seq":1,"at":1800000000,"kind":"text","data":{"message":"a","text":"Reading"}}]})).send().await.unwrap().status()
    };
    h.owner.execute("UPDATE goals.runs SET start_accepted=false,started_runtime=NULL,started_scope=NULL WHERE run_id=$1",&[&run]).await.unwrap();
    assert_eq!(
        (post(&h, &report).await.0, activity().await),
        (StatusCode::CONFLICT, StatusCode::CONFLICT)
    );
    h.owner
        .execute(
            "UPDATE goals.runs SET runtime_offer=NULL WHERE run_id=$1",
            &[&run],
        )
        .await
        .unwrap();
    assert_eq!(
        (post(&h, &report).await.0, activity().await),
        (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT)
    );
    let stale = call(&Uuid::new_v4().to_string(), Uuid::new_v4());
    assert_eq!(post(&h, &stale).await.0, StatusCode::CONFLICT);
    assert_eq!(stored(&h, &h.run).await.len(), 1);
    assert_eq!(
        h.node.end(&h.run, &h.claim, ENDED).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(post(&h, &report).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn each_distinct_request_counts_once_under_the_goals_agent_and_a_repeat_adds_nothing() {
    let h = held("usage_distinct").await;
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let initial = call(&h.claim, first);
    let (a, b) = tokio::join!(post(&h, &initial), post(&h, &initial));
    assert_eq!((a.0, b.0), (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT));
    assert_eq!(
        post(&h, &call(&h.claim, second)).await.0,
        StatusCode::NO_CONTENT
    );
    let rows = stored(&h, &h.run).await;
    assert_eq!(
        rows.iter().map(|r| r.request).collect::<Vec<_>>(),
        [first, second]
    );
    assert!(
        rows.iter()
            .all(|r| r.agent.as_deref() == Some("alpha") && r.purpose == "worker")
    );

    assert_eq!(
        post(&h, &call(&h.claim, first)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored(&h, &h.run).await.len(), 2);

    let other = with(
        call(&h.claim, first),
        json!({"input": 121, "prompt_tokens": 571}),
    );
    let answer = post(&h, &other).await;
    assert_eq!(code(&answer), (StatusCode::CONFLICT, "usage_conflict"));
    assert_eq!(stored(&h, &h.run).await.len(), 2);
}

#[tokio::test]
async fn worker_searches_count_once_each_in_the_receipt_and_final_report() {
    use lina_core::{goals, model, serve, store::AgentId};

    let h = Harness::start("worker_search_usage", |db, magpie| {
        magpie.embeddings(|_| Some(vec![1.0; model::WIDTH]));
        magpie.embedding_usage(json!({"total_tokens": 9, "cost": 0.125}));
        super::server::Core::start(db, magpie)
    })
    .await;
    let (_, token) = h.join("box").await;
    let (goal, _, run) = h.queue_one("Count fruit", TaskOpts::default()).await;
    let node = h.scripted(&token);
    let taken = take(&node, json!([])).await;
    let claim = taken["run"]["claim"].as_str().unwrap();
    let client = super::protocol::Core::new(super::lina_node::base(&h.core), token).unwrap();
    let held = super::protocol::Held {
        run: run.0,
        claim: claim.parse().unwrap(),
    };
    for query in ["pears", "apples"] {
        let answer = client
            .worker_read(held, "lina_recall", &json!({"query": query}))
            .await
            .unwrap();
        assert!(answer["hits"].is_array() && answer.get("vector_leg").is_none());
    }
    let request =
        serde_json::from_value(with(call(claim, Uuid::new_v4()), json!({"cost": 0.5}))).unwrap();
    client.usage(held, &request).await.unwrap();
    client.usage(held, &request).await.unwrap();
    let agent = AgentId::new("alpha");
    let (searches, models) = h
        .store
        .scoped(&agent, async |tx| {
            let row = tx
                .query_one(
                    "SELECT count(*) FROM public.model_calls
                     WHERE run_id = $1 AND purpose = 'search' AND turn_id IS NULL
                       AND request_id IS NULL AND texts = 1 AND NOT failed",
                    &[&run.0],
                )
                .await?;
            Ok((row.get::<_, i64>(0), model::run_models(tx, &[run.0]).await?))
        })
        .await
        .unwrap();
    assert_eq!(searches, 2);
    assert_eq!(models[&run.0], "scripted");
    let receipt = serve::goal_receipt(&h.store, goal).await.unwrap().unwrap();
    assert_eq!(receipt["tokens"], 618);
    assert_eq!(receipt["cost"], 0.75);

    assert!(
        h.shared(async |tx| goals::goal_stop(tx, goal, "runs").await)
            .await
    );
    let (owner, connection) = tokio_postgres::connect(&h.db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner.execute(r#"WITH last_turn AS (
        INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, usage)
        SELECT gen_random_uuid(), agent, conversation_id, 'complete', 'test-model', 'medium',
               '{"total_tokens":11,"cost":0.125}' FROM goals.goals WHERE goal_id = $1 RETURNING turn_id)
        UPDATE goals.goals SET limit_reason = 'runs', final_turn = last_turn.turn_id
        FROM last_turn WHERE goal_id = $1"#, &[&goal.0]).await.unwrap();
    let turns = goals::ends(&h.store, false).await;
    assert_eq!(turns.len(), 1);
    assert!(
        turns[0]
            .content
            .contains("Tokens: 629. Cost in USD: 0.875.")
    );
}

#[tokio::test]
async fn subagent_choice_is_part_of_the_request_but_not_the_usage_counts() {
    let h = held("usage_choice").await;
    let id = Uuid::new_v4();
    let body = with(
        call(&h.claim, id),
        json!({"subagent": true, "reasoning_effort": "none", "selection": "subagent.S"}),
    );
    for _ in 0..2 {
        assert_eq!(post(&h, &body).await.0, StatusCode::NO_CONTENT);
    }
    for patch in [
        json!({"reasoning_effort": "high"}),
        json!({"selection": "inherit:omitted"}),
    ] {
        let changed = with(body.clone(), patch);
        assert_eq!(
            code(&post(&h, &changed).await),
            (StatusCode::CONFLICT, "usage_conflict")
        );
    }
    let row = h.owner.query_one(
        "SELECT reasoning_effort, selection, usage FROM public.model_calls WHERE run_id = $1 AND request_id = $2",
        &[&h.run.parse::<Uuid>().unwrap(), &id],
    ).await.unwrap();
    assert_eq!(row.get::<_, &str>(0), "none");
    assert_eq!(row.get::<_, &str>(1), "subagent.S");
    let usage: Value = row.get(2);
    assert!(usage.get("reasoning_effort").is_none() && usage.get("selection").is_none());
}

#[tokio::test]
async fn one_request_id_in_two_runs_is_two_calls() {
    let h = Harness::with_args("usage_two_runs", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    h.queue_one("one", TaskOpts::default()).await;
    h.queue_one("two", TaskOpts::default()).await;
    let first = take(&node, json!([])).await;
    let (run_a, claim_a) = (
        first["run"]["run"].as_str().unwrap().to_owned(),
        first["run"]["claim"].as_str().unwrap().to_owned(),
    );
    let second = take(&node, json!([{"run":run_a, "claim":claim_a}])).await;
    let (run_b, claim_b) = (
        second["run"]["run"].as_str().unwrap().to_owned(),
        second["run"]["claim"].as_str().unwrap().to_owned(),
    );
    assert_ne!(run_a, run_b);
    let (owner, connection) = tokio_postgres::connect(&h.db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let held = Held {
        h,
        node,
        token,
        run: run_a.clone(),
        claim: claim_a.clone(),
        owner,
    };
    let request = Uuid::new_v4();
    assert_eq!(
        post_as(&held, Some(&held.token), &run_a, &call(&claim_a, request))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        post_as(&held, Some(&held.token), &run_b, &call(&claim_b, request))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored(&held, &run_a).await.len(), 1);
    assert_eq!(stored(&held, &run_b).await.len(), 1);
}

#[tokio::test]
async fn a_call_of_a_run_the_node_does_not_hold_is_refused_and_stores_nothing() {
    let h = held("usage_refused").await;
    let request = Uuid::new_v4();
    let stale = (StatusCode::CONFLICT, "stale_claim");

    let wrong_claim = call(&Uuid::new_v4().to_string(), request);
    assert_eq!(code(&post(&h, &wrong_claim).await), stale);

    let unknown_run = Uuid::new_v4().to_string();
    let answer = post_as(&h, Some(&h.token), &unknown_run, &call(&h.claim, request)).await;
    assert_eq!(code(&answer), stale);

    let (_, other_token) = h.h.join("other").await;
    let answer = post_as(&h, Some(&other_token), &h.run, &call(&h.claim, request)).await;
    assert_eq!(code(&answer), stale);

    let answer = post_as(&h, None, &h.run, &call(&h.claim, request)).await;
    assert_eq!(code(&answer), (StatusCode::UNAUTHORIZED, "unauthorized"));
    let answer = post_as(&h, Some("not-a-token"), &h.run, &call(&h.claim, request)).await;
    assert_eq!(answer.0, StatusCode::UNAUTHORIZED);

    assert!(stored(&h, &h.run).await.is_empty());
    assert_eq!(
        post(&h, &call(&h.claim, request)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored(&h, &h.run).await.len(), 1);
}

#[tokio::test]
async fn a_run_that_has_ended_takes_no_more_calls() {
    let h = held("usage_ended").await;
    let request = Uuid::new_v4();
    assert_eq!(
        post(&h, &call(&h.claim, request)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.node.end(&h.run, &h.claim, ENDED).await,
        StatusCode::NO_CONTENT
    );
    let answer = post(&h, &call(&h.claim, Uuid::new_v4())).await;
    assert_eq!(code(&answer), (StatusCode::CONFLICT, "stale_claim"));
    let again = post(&h, &call(&h.claim, request)).await;
    assert_eq!(code(&again), (StatusCode::CONFLICT, "stale_claim"));
    assert_eq!(stored(&h, &h.run).await.len(), 1);
}

#[tokio::test]
async fn a_claim_whose_lease_ran_out_takes_no_calls() {
    let h = held("usage_lapsed").await;
    let run: Uuid = h.run.parse().unwrap();
    h.owner
        .execute(
            "UPDATE goals.runs SET lease_until = now() - interval '1 minute' WHERE run_id = $1",
            &[&run],
        )
        .await
        .unwrap();
    let answer = post(&h, &call(&h.claim, Uuid::new_v4())).await;
    assert_eq!(code(&answer), (StatusCode::CONFLICT, "stale_claim"));
    assert!(stored(&h, &h.run).await.is_empty());
}

#[tokio::test]
async fn numbers_are_stored_only_for_a_measured_call_and_the_flags_pick_the_purpose() {
    let h = held("usage_purpose").await;
    let ids: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
    let calls = [
        with(
            call(&h.claim, ids[0]),
            json!({"measured": false, "provided":[], "prompt_tokens":null, "input":0,"output":0,"cache_read":0,"cache_write":0}),
        ),
        with(
            call(&h.claim, ids[1]),
            json!({"input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "prompt_tokens":0}),
        ),
        with(
            call(&h.claim, ids[2]),
            json!({"compaction": true, "cost": 0.0}),
        ),
        with(
            call(&h.claim, ids[3]),
            json!({"subagent": true, "failed": true, "first_token_ms": null, "cost": 0.25}),
        ),
    ];
    for body in &calls {
        assert_eq!(post(&h, body).await.0, StatusCode::NO_CONTENT);
    }
    let rows = stored(&h, &h.run).await;
    let changed = with(calls[0].clone(), json!({"subagent":true}));
    assert_eq!(
        code(&post(&h, &changed).await),
        (StatusCode::CONFLICT, "usage_conflict")
    );
    assert_eq!(stored(&h, &h.run).await.len(), 4);
    let shape: Vec<(Uuid, &str, bool)> = rows
        .iter()
        .map(|r| (r.request, r.purpose.as_str(), r.unmeasured))
        .collect();
    assert_eq!(
        shape,
        [
            (ids[0], "worker", true),
            (ids[1], "worker", false),
            (ids[2], "summary", false),
            (ids[3], "subagent", false),
        ]
    );
}

#[tokio::test]
async fn a_body_outside_the_protocol_stores_nothing() {
    let h = held("usage_bad_body").await;
    let request = Uuid::new_v4();
    let good = call(&h.claim, request);
    let mut missing = good.clone();
    missing.as_object_mut().unwrap().remove("measured");
    let both = with(good.clone(), json!({"subagent": true, "compaction": true}));
    assert_eq!(
        code(&post(&h, &both).await),
        (StatusCode::CONFLICT, "usage_conflict")
    );
    let bodies = [
        missing,
        with(good.clone(), json!({"agent": "beta"})),
        with(good.clone(), json!({"measured":false})),
        with(good.clone(), json!({"provided":[]})),
        with(good.clone(), json!({"provided":["input", "input"]})),
        with(good.clone(), json!({"provided":["output"]})),
        with(good.clone(), json!({"note": "free text"})),
        with(good.clone(), json!({"cost": -0.01})),
        with(good.clone(), json!({"model": "two words"})),
        with(good.clone(), json!({"input": -1})),
        with(good.clone(), json!({"duration_ms": 1_u64 << 40})),
    ];
    for body in &bodies {
        let answer = post(&h, body).await;
        assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    assert!(stored(&h, &h.run).await.is_empty());
}

/// An engine's `usage` frame as the node journals and sends it, so what the frame says of its attempt crosses the node
/// unchanged on its way to the row.
fn frame(fields: Value) -> lina_core::wire::worker::Request {
    let mut line = json!({"type": "usage", "model": "scripted", "input": 0, "output": 0, "cache_read": 0,
        "cache_write": 0, "started_at": 1_700_000_000_000_u64, "duration_ms": 40, "failed": false});
    for (key, value) in fields.as_object().unwrap() {
        line[key] = value.clone();
    }
    let Ok(lina_core::wire::frame::FromEngine::Usage(usage)) =
        lina_core::wire::frame::decode(line.to_string().as_bytes())
    else {
        panic!("a usage frame: {line}");
    };
    lina_core::wire::worker::Request {
        request_id: Uuid::new_v4(),
        usage,
    }
}

type Attempt = (String, Option<String>, Option<String>, Option<i16>, bool);

async fn attempts(h: &Held) -> Vec<Attempt> {
    let run: Uuid = h.run.parse().unwrap();
    h.owner
        .query(
            "SELECT model, response_model, failure, status, failed FROM public.model_calls
             WHERE run_id = $1 ORDER BY call_id",
            &[&run],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect()
}

#[tokio::test]
async fn each_attempt_keeps_the_model_its_response_named_and_how_it_failed() {
    let h = held("usage_attempts").await;
    let client =
        super::protocol::Core::new(super::lina_node::base(&h.h.core), h.token.clone()).unwrap();
    let held = super::protocol::Held {
        run: h.run.parse().unwrap(),
        claim: h.claim.parse().unwrap(),
    };
    let tries = [
        frame(json!({"failed": true, "failure": "transient", "status": 529})),
        frame(json!({"failed": true, "failure": "transient"})),
        frame(json!({"model": "spare", "response_model": "spare-2026-12"})),
        frame(json!({})),
        frame(json!({"failed": true})),
        frame(json!({"failed": true, "failure": "sign_in", "status": 401})),
    ];
    for request in &tries {
        client.usage(held, request).await.unwrap();
    }
    let s = |t: &str| Some(t.to_owned());
    let want: Vec<Attempt> = vec![
        ("scripted".into(), None, s("transient"), Some(529), true),
        ("scripted".into(), None, s("transient"), None, true),
        ("spare".into(), s("spare-2026-12"), None, None, false),
        ("scripted".into(), None, None, None, false),
        ("scripted".into(), None, None, None, true),
        ("scripted".into(), None, s("sign_in"), Some(401), true),
    ];
    assert_eq!(attempts(&h).await, want);

    client.usage(held, &tries[0]).await.unwrap();
    let mut other = lina_core::wire::worker::Request {
        request_id: tries[0].request_id,
        usage: tries[0].usage.clone(),
    };
    other.usage.failure = Some(lina_core::wire::frame::FailureKind::Unknown);
    assert!(client.usage(held, &other).await.is_err());
    other.usage = tries[2].usage.clone();
    other.request_id = tries[2].request_id;
    other.usage.response_model = None;
    assert!(client.usage(held, &other).await.is_err());
    assert_eq!(attempts(&h).await, want);
}

#[tokio::test]
async fn an_attempt_that_contradicts_itself_stores_nothing() {
    let h = held("usage_attempt_shape").await;
    for patch in [
        json!({"failure": "transient"}),
        json!({"failed": true, "status": 529}),
        json!({"failed": true, "failure": "transient", "status": 42}),
        json!({"failed": true, "failure": "cheaper"}),
        json!({"response_model": ""}),
        json!({"response_model": "a model"}),
    ] {
        let body = with(call(&h.claim, Uuid::new_v4()), patch.clone());
        let answer = post(&h, &body).await;
        assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{patch}");
    }
    assert!(stored(&h, &h.run).await.is_empty());
}
