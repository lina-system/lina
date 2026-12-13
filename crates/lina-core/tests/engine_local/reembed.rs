use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{
    Core, Database, Magpie, StandIn, TOKEN, WAIT, alpha, answer_frame, client, magpie::Embed,
    owner_client, scalar, support, wait_until,
};
use serde_json::{Value, json};
use tokio_postgres::Client;

fn command(db: &Database, gateway: &Magpie) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lina-core"));
    command
        .arg("reembed")
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .env("LINA_STORE_DSN", db.app_dsn())
        .env("MAGPIE_BASE_URL", gateway.base_url())
        .env("MAGPIE_API_KEY", "synthetic")
        .env("LINA_EMBEDDING_MODEL", "next");
    command
}

fn reembed(db: &Database, gateway: &Magpie) -> Output {
    command(db, gateway).output().unwrap()
}

async fn seed(db: &Database) -> Client {
    for id in ["a", "b"] {
        db.lina_core(&["agent", "set", id, "--model", "test-model"]);
    }
    let client = owner_client(db).await;
    client.batch_execute("INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
        SELECT 'row-' || i, 'agent', CASE WHEN i = 34 THEN 'b' ELSE 'a' END, 'user', 'agent',
               'entry ' || i, 'x', now() FROM generate_series(1, 34) i;
        INSERT INTO memory.embeddings(kind, item_id, agent_id, model, dim, embedding)
        SELECT 'msg', message_id, agent_id, 'previous', 1024, ('[1' || repeat(',0',1023) || ']')::vector
        FROM talk.messages;").await.unwrap();
    client
}

async fn count(client: &Client, model: &str) -> i64 {
    client
        .query_one(
            "SELECT count(*) FROM memory.embeddings WHERE model = $1",
            &[&model],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn interrupted_reembed_keeps_searchable_rows_and_resumes_only_missing_vectors() {
    let db = support::database("resume_vectors");
    let client = seed(&db).await;
    let gateway = Magpie::start(vec![]);
    let calls = AtomicUsize::new(0);
    gateway.embeddings(move |_| {
        (calls.fetch_add(1, Ordering::Relaxed) != 32).then(|| vec![1.0; 1024])
    });
    let failed = reembed(&db, &gateway);
    let error = String::from_utf8(failed.stderr).unwrap();
    assert!(!failed.status.success());
    assert_eq!(count(&client, "previous").await, 34);
    assert_eq!(count(&client, "next").await, 32, "{error}");
    assert!(
        error.contains("2 rows left") && error.contains("gateway"),
        "{error}"
    );
    let resumed = reembed(&db, &gateway);
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(count(&client, "next").await, 34);
    assert_eq!(count(&client, "previous").await, 0);
    assert!(reembed(&db, &gateway).status.success());
    let requests = gateway.embedding_requests();
    assert_eq!(requests.len(), 4);
    let sql = "SELECT texts, failed FROM public.model_calls
        WHERE purpose = 'index' AND model = 'next' AND usage IS NULL ORDER BY call_id";
    let ledger: Vec<(i32, bool)> = client
        .query(sql, &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(ledger, [(32, false), (1, true), (1, false), (1, false)]);
}

fn launch(db: &Database, gateway: &Magpie, engine: &StandIn, model: &str) -> Core {
    Core::launch(
        db,
        gateway,
        &[("LINA_EMBEDDING_MODEL", model)],
        &["--engine", engine.script.to_str().unwrap()],
    )
}

async fn say(core: &Core, text: &str) {
    client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text", "text":text}]}))
        .timeout(WAIT)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
}

async fn search(core: &Core, engine: &StandIn, id: &str, expected: [&str; 2]) {
    engine.next(&[
        json!({"type":"tool_call", "id":id, "call":id, "tool":"search", "arguments":{"query":"orchard"}}),
        json!({"type":"wait", "for":"tool_result"}),
        answer_frame(&format!("answer-{id}"), None, "Found both entries."),
    ]);
    say(core, "Look that up").await;
    let answer = engine.answer(id);
    let result: Value = serde_json::from_str(answer["text"].as_str().unwrap()).unwrap();
    assert!(result.get("vector_leg").is_none(), "{result}");
    let mut refs: Vec<_> = result["hits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["ref"].as_str())
        .filter(|r| r.starts_with("msg:fruit-"))
        .collect();
    refs.sort_unstable();
    assert_eq!(refs, expected, "{id}: {result}");
}

async fn orchard(db: &Database) -> Client {
    alpha(db);
    let owner = owner_client(db).await;
    owner.batch_execute("INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
        SELECT 'fruit-' || i, 'agent', 'alpha', 'user', 'agent', 'owner', 'apple ' || i, 'x', now() FROM generate_series(1,2) i;
        INSERT INTO memory.embeddings(kind, item_id, agent_id, model, dim, embedding)
        SELECT 'msg', message_id, agent_id, 'previous', 1024, ('[1' || repeat(',0',1023) || ']')::vector
        FROM talk.messages;").await.unwrap();
    owner
}

#[tokio::test]
async fn a_refused_model_does_not_stop_indexing_after_a_switch_without_restart() {
    let db = support::database("resume_after_refusal");
    let owner = orchard(&db).await;
    let gateway = Magpie::start(vec![]);
    gateway.embeddings_each(|_| Embed::Unknown);
    let engine = StandIn::new("reembed", "refusal");
    let core = launch(&db, &gateway, &engine, "next");
    let refused = "SELECT EXISTS (SELECT FROM public.model_calls
        WHERE purpose = 'probe' AND model = 'previous' AND failed)";
    assert!(scalar::<bool>(&owner, refused, &[]).await);
    gateway.embeddings(|_| Some(vec![1.0; 1024]));
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(count(&owner, "next").await, 2);
    let last: i64 = scalar(&owner, "SELECT max(call_id) FROM public.model_calls", &[]).await;
    engine.next(&[answer_frame("answer", None, "Saved.")]);
    let text = "Plant a pear tree";
    say(&core, text).await;
    let indexed = "SELECT EXISTS (SELECT FROM talk.messages m JOIN memory.embeddings e
        ON e.kind = 'msg' AND e.item_id = m.message_id
        WHERE m.role = 'user' AND strpos(m.content, $1) > 0 AND e.model = 'next')";
    wait_until(
        "new message missing its vector after the switch",
        async || {
            scalar::<bool>(&owner, indexed, &[&text])
                .await
                .then_some(())
        },
    )
    .await;
    let recorded = "SELECT EXISTS (SELECT FROM public.model_calls WHERE call_id > $1
        AND purpose = 'index' AND model = 'next' AND NOT failed)";
    assert!(scalar::<bool>(&owner, recorded, &[&last]).await);
    let requests = gateway.embedding_requests();
    assert_eq!(requests[0].body["model"], "previous");
    assert!(requests[1..].iter().all(|r| r.body["model"] == "next"));
}

#[tokio::test]
async fn search_stays_on_the_previous_model_until_the_last_indexed_row_switches() {
    let db = support::database("search_transition");
    let owner = orchard(&db).await;
    owner.batch_execute("WITH added AS (
        INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
        SELECT 'fruit-' || i, 'agent', 'alpha', 'user', 'agent', 'owner', 'apple ' || i, 'x', now() FROM generate_series(3,4) i
        RETURNING message_id, agent_id)
        INSERT INTO memory.embeddings(kind, item_id, agent_id, model, dim, embedding)
        SELECT 'msg', message_id, agent_id, 'previous', 1024, ('[0,1' || repeat(',0',1022) || ']')::vector
        FROM added").await.unwrap();
    let previous_hits = ["msg:fruit-1", "msg:fruit-2"];
    let gateway = Magpie::start(vec![]);
    gateway.embeddings(|text| {
        let mut vector = vec![0.0; 1024];
        vector[usize::from(text != "orchard" && !text.starts_with("apple"))] = 1.0;
        Some(vector)
    });
    let before = StandIn::new("reembed", "before");
    let mut original = launch(&db, &gateway, &before, "previous");
    search(&original, &before, "before", previous_hits).await;
    assert!(
        !original
            .stop_reading()
            .iter()
            .any(|s| s.contains("lina-core reembed"))
    );
    owner.batch_execute("INSERT INTO memory.embeddings(kind, item_id, agent_id, model, dim, embedding)
        SELECT e.kind, e.item_id, e.agent_id, 'next', e.dim, e.embedding FROM memory.embeddings e
        JOIN talk.messages m ON m.message_id = e.item_id WHERE e.kind = 'msg' AND m.uid = 'fruit-1'").await.unwrap();
    let engine = StandIn::new("reembed", "transition");
    let mut core = launch(&db, &gateway, &engine, "next");
    search(&core, &engine, "during", previous_hits).await;
    assert_eq!(count(&owner, "next").await, 1);
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let matches = "SELECT count(*) FROM memory.embeddings e JOIN talk.messages m ON m.message_id = e.item_id
        WHERE e.kind = 'msg' AND e.model = 'next' AND m.uid IN ('fruit-1', 'fruit-2', 'fruit-3', 'fruit-4')
          AND (e.embedding <=> ('[1' || repeat(',0',1023) || ']')::vector) < 1";
    assert_eq!(scalar::<i64>(&owner, matches, &[]).await, 4);
    search(&core, &engine, "after", ["msg:fruit-3", "msg:fruit-4"]).await;
    assert_eq!(
        core.stop_reading()
            .iter()
            .filter(|s| s.contains("lina-core reembed"))
            .count(),
        1
    );
    assert_eq!(count(&owner, "previous").await, 0);
    let models: Vec<String> = gateway
        .embedding_requests()
        .iter()
        .filter(|r| r.body["input"] == json!(["orchard"]))
        .map(|r| r.body["model"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(models, ["previous", "previous", "next"]);
    let turns = owner
        .query(
            "SELECT turn_id FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq",
            &[],
        )
        .await
        .unwrap();
    let recorded = owner
        .query(
            "SELECT turn_id, model, texts, failed FROM public.model_calls WHERE purpose = 'search' ORDER BY call_id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(turns.len(), models.len());
    assert_eq!(recorded.len(), models.len());
    for ((turn, call), model) in turns.iter().zip(&recorded).zip(models) {
        assert_eq!(call.get::<_, uuid::Uuid>(0), turn.get::<_, uuid::Uuid>(0));
        assert_eq!(call.get::<_, String>(1), model);
        assert_eq!(call.get::<_, i32>(2), 1);
        assert!(!call.get::<_, bool>(3));
    }
}

#[tokio::test]
async fn interrupt_finishes_the_in_flight_batch_and_rejects_a_second_writer() {
    let db = support::database("interrupt_vectors");
    let owner = seed(&db).await;
    let gateway = Magpie::start(vec![]);
    let (began, started) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let first = std::sync::atomic::AtomicBool::new(true);
    gateway.embeddings(move |_| {
        if first.swap(false, Ordering::Relaxed) {
            began.send(()).unwrap();
            resume.recv_timeout(WAIT).unwrap();
        }
        Some(vec![1.0; 1024])
    });
    let running = command(&db, &gateway)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    started.recv_timeout(WAIT).unwrap();
    let second = reembed(&db, &gateway);
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("another reembed"));
    assert!(
        Command::new("kill")
            .args(["-INT", &running.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    release.send(()).unwrap();
    let stopped = running.wait_with_output().unwrap();
    assert!(!stopped.status.success());
    assert!(String::from_utf8_lossy(&stopped.stderr).contains("resume"));
    assert_eq!(count(&owner, "previous").await, 34);
    assert_eq!(count(&owner, "next").await, 32);
    assert!(reembed(&db, &gateway).status.success());
    let mut inputs = Vec::new();
    for request in gateway.embedding_requests() {
        inputs.extend(
            request.body["input"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned()),
        );
    }
    assert_eq!(inputs.len(), 34);
    inputs.sort();
    inputs.dedup();
    assert_eq!(inputs.len(), 34);
}
