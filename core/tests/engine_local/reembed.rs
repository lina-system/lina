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

const PREVIOUS: &str = "memory.embeddings";
const CURRENT: &str = "memory.embeddings_2048";
/// The served index as lina-core reads it.
const SERVED: &str =
    "SELECT coalesce(model_2048, model), CASE WHEN model_2048 IS NULL THEN 1024 ELSE 2048 END
    FROM memory.embedding_model";

/// Gives every message `filter` names a vector of `model` in `table`, along one axis, and serves that index.
fn index(table: &str, model: &str, axis: usize, filter: &str) -> String {
    let (dim, width) = if table == PREVIOUS {
        (", dim", 1024)
    } else {
        ("", 2048)
    };
    let value = dim.replace("dim", "1024");
    let column = if table == PREVIOUS {
        "vector"
    } else {
        "halfvec"
    };
    let served = if table == PREVIOUS {
        "NULL".to_owned()
    } else {
        format!("'{model}'")
    };
    format!(
        "INSERT INTO {table} (kind, item_id, agent_id, model{dim}, embedding)
            SELECT 'msg', message_id, agent_id, '{model}'{value},
                (SELECT array_agg((n = {axis})::int::real ORDER BY n)::{column} FROM generate_series(1, {width}) AS n)
            FROM talk.messages WHERE {filter};
        INSERT INTO memory.embedding_model (model, model_2048) VALUES ('{model}', {served}) ON CONFLICT DO NOTHING;"
    )
}

async fn seed(db: &Database) -> Client {
    for id in ["a", "b"] {
        db.lina_core(&["agent", "set", id, "--model", "test-model"]);
    }
    let client = owner_client(db).await;
    client.batch_execute(&format!("INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
        SELECT 'row-' || i, 'agent', CASE WHEN i = 34 THEN 'b' ELSE 'a' END, 'user', 'agent',
               'entry ' || i, 'x', now() FROM generate_series(1, 34) i;
        {}", index(CURRENT, "previous", 1, "true"))).await.unwrap();
    client
}

async fn count(client: &Client, model: &str) -> i64 {
    client
        .query_one(
            "SELECT count(*) FROM memory.embeddings_2048 WHERE model = $1",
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
        (calls.fetch_add(1, Ordering::Relaxed) != 32).then(|| vec![1.0; 2048])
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

#[tokio::test]
async fn losing_core_lock_during_the_probe_stops_startup_before_any_record_or_listener() {
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::time::timeout;

    let db = support::database("startup_lock");
    let owner = owner_client(&db).await;
    let first = Magpie::start(vec![]);
    let (release, held) = std::sync::mpsc::channel();
    first.embedding_usage(json!({"prompt_tokens": 1, "total_tokens": 1}));
    first.embeddings(move |_| held.recv().ok().map(|()| vec![1.0; 2048]));
    let child = tokio::process::Command::from(crate::server::command(&db, &first))
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("first probe", async || first.embedding_requests().pop()).await;
    let lock = "SELECT pid FROM pg_locks JOIN pg_database ON pg_database.oid = database
        WHERE datname = current_database() AND locktype = 'advisory' AND granted";
    let pid: i32 = owner.query_one(lock, &[]).await.unwrap().get(0);
    assert!(
        owner
            .query_one("SELECT pg_terminate_backend($1)", &[&pid])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    let output = timeout(Duration::from_secs(3), child.wait_with_output())
        .await
        .expect("core stayed alive waiting for the probe after losing its lock")
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("core lock"),
        "{error}"
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("listening"));

    let second = Magpie::start(vec![]);
    let usage = json!({"prompt_tokens": 2, "total_tokens": 2});
    second.embedding_usage(usage.clone());
    second.embeddings(|_| Some(vec![1.0; 2048]));
    let _replacement = Core::start(&db, &second);
    release.send(()).unwrap();
    assert_eq!(second.embedding_requests().len(), 1);
    let probe = "SELECT usage FROM public.model_calls WHERE purpose = 'probe'";
    let row = owner.query_one(probe, &[]).await.unwrap();
    assert_eq!(row.get::<_, Value>(0), usage);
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
        SELECT 'fruit-' || i, 'agent', 'alpha', 'user', 'agent', 'owner', 'apple ' || i, 'x', now() FROM generate_series(1,4) i;").await.unwrap();
    owner
}

const NEAR: &str = "uid IN ('fruit-1', 'fruit-2')";
const FAR: &str = "uid IN ('fruit-3', 'fruit-4')";

#[tokio::test]
async fn a_refused_model_does_not_stop_indexing_after_a_switch_without_restart() {
    let db = support::database("resume_after_refusal");
    let owner = orchard(&db).await;
    owner
        .batch_execute(&index(CURRENT, "previous", 1, "true"))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings_each(|_| Embed::Unknown);
    let engine = StandIn::new("reembed", "refusal");
    let core = launch(&db, &gateway, &engine, "next");
    let refused = "SELECT EXISTS (SELECT FROM public.model_calls
        WHERE purpose = 'probe' AND model = 'previous' AND failed)";
    assert!(scalar::<bool>(&owner, refused, &[]).await);
    gateway.embeddings(|_| Some(vec![1.0; 2048]));
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(count(&owner, "next").await, 4);
    let last: i64 = scalar(&owner, "SELECT max(call_id) FROM public.model_calls", &[]).await;
    engine.next(&[answer_frame("answer", None, "Saved.")]);
    let text = "Plant a pear tree";
    say(&core, text).await;
    let indexed = "SELECT EXISTS (SELECT FROM talk.messages m JOIN memory.embeddings_2048 e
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
    search_stays_until_the_switch("search_transition", CURRENT, "previous").await;
}

/// The model's name is the same before and after, so only the width tells the two indexes apart.
#[tokio::test]
async fn search_stays_on_the_previous_width_of_one_model_until_the_last_indexed_row_switches() {
    search_stays_until_the_switch("search_width_transition", PREVIOUS, "next").await;
}

async fn search_stays_until_the_switch(name: &str, table: &str, model: &str) {
    let db = support::database(name);
    let owner = orchard(&db).await;
    owner
        .batch_execute(&(index(table, model, 1, NEAR) + &index(table, model, 2, FAR)))
        .await
        .unwrap();
    let previous_hits = ["msg:fruit-1", "msg:fruit-2"];
    let gateway = Magpie::start(vec![]);
    gateway.embeddings(|text| {
        let mut vector = vec![0.0; 2048];
        vector[usize::from(text != "orchard" && !text.starts_with("apple"))] = 1.0;
        Some(vector)
    });
    let before = StandIn::new(name, "before");
    let mut original = launch(&db, &gateway, &before, model);
    search(&original, &before, "before", previous_hits).await;
    assert_eq!(
        original
            .stop_reading()
            .iter()
            .any(|s| s.contains("lina-core reembed")),
        table == PREVIOUS
    );
    owner
        .batch_execute(&index(CURRENT, "next", 1, "uid = 'fruit-1'"))
        .await
        .unwrap();
    let engine = StandIn::new(name, "transition");
    let mut core = launch(&db, &gateway, &engine, "next");
    search(&core, &engine, "during", previous_hits).await;
    assert_eq!(count(&owner, "next").await, 1);
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let matches = "SELECT count(*) FROM memory.embeddings_2048 e JOIN talk.messages m ON m.message_id = e.item_id
        WHERE e.kind = 'msg' AND e.model = 'next' AND m.uid IN ('fruit-1', 'fruit-2', 'fruit-3', 'fruit-4')
          AND (e.embedding <=> ('[1' || repeat(',0',2047) || ']')::halfvec) < 1";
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
    let (models, widths): (Vec<String>, Vec<u64>) = gateway
        .embedding_requests()
        .iter()
        .filter(|r| r.body["input"] == json!(["orchard"]))
        .map(|r| {
            let width = r.body["dimensions"].as_u64().unwrap();
            (r.body["model"].as_str().unwrap().to_owned(), width)
        })
        .unzip();
    assert_eq!(models, [model, model, "next"]);
    let width = if table == PREVIOUS { 1024 } else { 2048 };
    assert_eq!(widths, [width, width, 2048]);
    // The current model is told a search is a query; the previous one is asked as it always was.
    let kinds: Vec<Value> = gateway
        .embedding_requests()
        .iter()
        .filter(|r| r.body["input"] == json!(["orchard"]))
        .map(|r| r.body["extra"]["input_type"].clone())
        .collect();
    let asked = |w: u64| {
        if w == 2048 {
            json!("query")
        } else {
            Value::Null
        }
    };
    assert_eq!(kinds, widths.iter().map(|w| asked(*w)).collect::<Vec<_>>());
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
        Some(vec![1.0; 2048])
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

/// The vectors of the messages at each width, and the served index.
async fn indexes(client: &Client) -> (Vec<String>, Vec<String>, String, i32) {
    let of = async |table: &str| {
        let sql = format!(
            "SELECT m.uid FROM {table} AS e JOIN talk.messages AS m ON e.kind = 'msg' AND m.message_id = e.item_id
            WHERE m.uid LIKE 'fruit-%' ORDER BY m.uid"
        );
        let rows = client.query(&sql, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect::<Vec<String>>()
    };
    let served = client.query_one(SERVED, &[]).await.unwrap();
    (
        of(PREVIOUS).await,
        of(CURRENT).await,
        served.get(0),
        served.get(1),
    )
}

fn fruit(numbers: &[u8]) -> Vec<String> {
    numbers.iter().map(|n| format!("fruit-{n}")).collect()
}

#[tokio::test]
async fn answers_of_another_width_leave_the_served_index_and_every_stored_vector_alone() {
    let db = support::database("wrong_width");
    let owner = orchard(&db).await;
    // As the release before the record of the served model left it.
    owner
        .batch_execute(&format!(
            "{} DELETE FROM memory.embedding_model;",
            index(PREVIOUS, "next", 1, "true")
        ))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    let all = fruit(&[1, 2, 3, 4]);
    for answered in [1024, 2047, 4096] {
        // One wrong vector of a batch refuses the batch.
        gateway.embeddings(move |text| {
            Some(vec![1.0; if text == "apple 2" { answered } else { 2048 }])
        });
        let refused = reembed(&db, &gateway);
        let error = String::from_utf8(refused.stderr).unwrap();
        assert!(!refused.status.success());
        assert!(
            error.contains(&format!("{answered} values, not the 2048 asked for")),
            "{error}"
        );
        assert_eq!(
            indexes(&owner).await,
            (all.clone(), vec![], "next".to_owned(), 1024)
        );
    }
    let requests = gateway.embedding_requests();
    assert!(requests.iter().all(|r| r.body["dimensions"] == 2048));
    let failed = "SELECT count(*) FROM public.model_calls WHERE purpose = 'index' AND failed";
    assert_eq!(scalar::<i64>(&owner, failed, &[]).await, 3);
}

#[tokio::test]
async fn sources_changed_removed_or_added_around_the_switch_leave_neither_width_stale() {
    let db = support::database("width_sources");
    let owner = orchard(&db).await;
    owner
        .batch_execute(&index(PREVIOUS, "next", 1, "true"))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    // The gateway holds the batch of all four rows while one changes and one is forgotten.
    let (began, started) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let first = std::sync::atomic::AtomicBool::new(true);
    gateway.embeddings(move |_| {
        if first.swap(false, Ordering::Relaxed) {
            began.send(()).unwrap();
            resume.recv_timeout(WAIT).unwrap();
        }
        Some(vec![1.0; 2048])
    });
    let running = command(&db, &gateway)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    started.recv_timeout(WAIT).unwrap();
    owner
        .batch_execute(
            "UPDATE talk.messages SET content = 'pear' WHERE uid = 'fruit-1';
            UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'fruit-2'",
        )
        .await
        .unwrap();
    release.send(()).unwrap();
    // A source that went while its batch was out stops the command or not; either way a second run ends the work.
    let _ = running.wait_with_output().unwrap();
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        indexes(&owner).await,
        (fruit(&[3, 4]), fruit(&[3, 4]), "next".to_owned(), 2048)
    );

    // After the switch the previous width still loses what its sources lose, and never holds a row it has no vector
    // of: the previous release embeds such a row when it serves the store again.
    owner.batch_execute("DELETE FROM talk.messages WHERE uid = 'fruit-3';
        INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
        VALUES ('fruit-5', 'agent', 'alpha', 'user', 'agent', 'owner', 'apple 5', 'x', now())").await.unwrap();
    let engine = StandIn::new("reembed", "added");
    let core = launch(&db, &gateway, &engine, "next");
    wait_until("the added and changed rows have no vector", async || {
        (indexes(&owner).await.1 == fruit(&[1, 4, 5])).then_some(())
    })
    .await;
    drop(core);
    let (previous, _, model, width) = indexes(&owner).await;
    assert_eq!(
        (previous, model.as_str(), width),
        (fruit(&[4]), "next", 2048)
    );

    // Running it again when nothing is missing keeps the previous width. A change of model ends it.
    assert!(reembed(&db, &gateway).status.success());
    assert_eq!(indexes(&owner).await.0, fruit(&[4]));
    let other = command(&db, &gateway)
        .env("LINA_EMBEDDING_MODEL", "other")
        .output()
        .unwrap();
    assert!(other.status.success());
    assert_eq!(
        indexes(&owner).await,
        (vec![], fruit(&[1, 4, 5]), "other".to_owned(), 2048)
    );
}

/// Adds one message of `text` to alpha, indexed at the previous width as the earlier release left it.
async fn long_row(owner: &Client, uid: &str, text: &str) {
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
            VALUES ($1, 'agent', 'alpha', 'user', 'agent', 'owner', $2, 'x', now())",
            &[&uid, &text],
        )
        .await
        .unwrap();
}

/// Every input of every request, in the order sent, with whether its request was answered.
fn inputs(gateway: &Magpie) -> Vec<(Vec<String>, Value)> {
    gateway
        .embedding_requests()
        .iter()
        .map(|r| {
            let texts = r.body["input"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t.as_str().unwrap().to_owned())
                .collect();
            (texts, r.body["extra"]["input_type"].clone())
        })
        .collect()
}

fn whole(sent: &[(Vec<String>, Value)], answered: impl Fn(&str) -> bool, mark: &str) -> String {
    sent.iter()
        .filter(|(texts, _)| texts.iter().all(|t| answered(t)))
        .flat_map(|(texts, _)| texts.iter().filter(|t| t.contains(mark)).cloned())
        .collect()
}

#[tokio::test]
async fn a_row_longer_than_one_request_is_embedded_whole_in_bounded_requests() {
    let db = support::database("long_rows");
    let owner = orchard(&db).await;
    // A row of about 22,000 characters, and enough rows of 600 to need several requests.
    let long: String = (0..2500).map(|i| format!("긴글{i} 가나")).collect();
    long_row(&owner, "long", &long).await;
    for i in 0..30 {
        long_row(
            &owner,
            &format!("short-{i}"),
            &format!("{i}{}", "짧은 글 ".repeat(120)),
        )
        .await;
    }
    owner
        .batch_execute(&index(PREVIOUS, "next", 1, "true"))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings(|_| Some(vec![1.0; 2048]));
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let embedded: i64 = scalar(&owner, "SELECT count(*) FROM memory.embeddings_2048", &[]).await;
    assert_eq!(embedded, 35);
    let sent = inputs(&gateway);
    for (texts, kind) in &sent {
        let size: usize = texts.iter().map(|t| t.chars().count()).sum();
        assert!(
            size <= 8_000 && texts.iter().all(|t| t.chars().count() <= 4_000),
            "{size}"
        );
        assert_eq!(kind, "document");
    }
    let holding = sent
        .iter()
        .filter(|(texts, _)| texts.iter().any(|t| t.contains("긴글")))
        .count();
    assert!(holding >= long.chars().count().div_ceil(8_000), "{holding}");
    assert_eq!(whole(&sent, |_| true, "긴글"), long);
    let served = indexes(&owner).await;
    assert_eq!((served.2.as_str(), served.3), ("next", 2048));
}

#[tokio::test]
async fn a_piece_too_long_for_the_model_is_split_again_and_one_that_never_fits_switches_nothing() {
    // Simulated: the gateway refuses an input of dense marks above 1,500 characters, as a script of many tokens to a
    // character would be refused under 4,000.
    let dense = |t: &str| t.contains('§') && t.chars().count() > 1_500;
    let db = support::database("dense_rows");
    let owner = orchard(&db).await;
    let text: String = (0..1500).map(|i| format!("§{i}가 ")).collect();
    long_row(&owner, "dense", &text).await;
    owner
        .batch_execute(&index(PREVIOUS, "next", 1, "true"))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings_each(move |t| {
        if dense(t) {
            Embed::TooLong
        } else {
            Embed::Vector(vec![1.0; 2048])
        }
    });
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = inputs(&gateway);
    assert!(sent.iter().any(|(texts, _)| texts.iter().any(|t| dense(t))));
    assert_eq!(whole(&sent, |t| !dense(t), "§"), text);
    assert_eq!(indexes(&owner).await.1, fruit(&[1, 2, 3, 4]));

    // A part the model refuses at any length: the command stops as too long, the row gets no vector of its other
    // parts, and search stays on the previous index with every vector it had.
    let db = support::database("refused_part");
    let owner = orchard(&db).await;
    let text = format!("{} POISON {}", "앞 ".repeat(3000), "뒤 ".repeat(3000));
    long_row(&owner, "refused", &text).await;
    owner
        .batch_execute(&index(PREVIOUS, "next", 1, "true"))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings_each(|t| {
        if t.contains("POISON") {
            Embed::TooLong
        } else {
            Embed::Vector(vec![1.0; 2048])
        }
    });
    let output = reembed(&db, &gateway);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("input too long"),
        "{error}"
    );
    let has = "SELECT count(*) FROM memory.embeddings_2048 AS e JOIN talk.messages AS m ON m.message_id = e.item_id
        WHERE e.kind = 'msg' AND m.uid = 'refused'";
    assert_eq!(scalar::<i64>(&owner, has, &[]).await, 0);
    let (previous, _, model, width) = indexes(&owner).await;
    assert_eq!(
        (previous, model.as_str(), width),
        (fruit(&[1, 2, 3, 4]), "next", 1024)
    );
    let kept: i64 = scalar(&owner, "SELECT count(*) FROM memory.embeddings", &[]).await;
    assert_eq!(kept, 5);
    let stored: String = scalar(
        &owner,
        "SELECT content FROM talk.messages WHERE uid = 'refused'",
        &[],
    )
    .await;
    assert_eq!(stored, text);
    // Once the gateway takes it, the command resumes and switches.
    gateway.embeddings(|_| Some(vec![1.0; 2048]));
    assert!(reembed(&db, &gateway).status.success());
    assert_eq!(scalar::<i64>(&owner, has, &[]).await, 1);
    assert_eq!(indexes(&owner).await.3, 2048);
}

#[tokio::test]
async fn without_a_model_named_a_new_store_embeds_nothing_and_an_upgraded_one_keeps_its_index() {
    let db = support::database("unset_new");
    let owner = orchard(&db).await;
    let gateway = Magpie::start(vec![]);
    gateway.embeddings(|text| {
        let mut vector = vec![0.0; 2048];
        vector[usize::from(text != "orchard" && !text.starts_with("apple"))] = 1.0;
        Some(vector)
    });
    let engine = StandIn::new("unset", "new");
    let mut core = launch(&db, &gateway, &engine, "");
    engine.next(&[answer_frame("answer", None, "Saved.")]);
    say(&core, "Plant a pear tree").await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let lines = core.stop_reading();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("LINA_EMBEDDING_MODEL is not set; embedding is off")),
        "{lines:?}"
    );
    assert!(gateway.embedding_requests().is_empty());
    let rows = "SELECT (SELECT count(*) FROM memory.embeddings) + (SELECT count(*) FROM memory.embeddings_2048)
        + (SELECT count(*) FROM memory.embedding_model)";
    assert_eq!(scalar::<i64>(&owner, rows, &[]).await, 0);
    let unset = command(&db, &gateway)
        .env("LINA_EMBEDDING_MODEL", "")
        .output()
        .unwrap();
    assert!(!unset.status.success());
    assert!(String::from_utf8_lossy(&unset.stderr).contains("LINA_EMBEDDING_MODEL is not set"));
    drop(core);

    let db = support::database("unset_upgraded");
    let owner = orchard(&db).await;
    owner
        .batch_execute(&format!(
            "{} DELETE FROM memory.embedding_model;",
            index(PREVIOUS, "previous", 1, NEAR) + &index(PREVIOUS, "previous", 2, FAR)
        ))
        .await
        .unwrap();
    let engine = StandIn::new("unset", "upgraded");
    let mut core = launch(&db, &gateway, &engine, "");
    search(&core, &engine, "kept", ["msg:fruit-1", "msg:fruit-2"]).await;
    let lines = core.stop_reading();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("search uses the stored vectors of previous at 1024")),
        "{lines:?}"
    );
    let asked: Vec<(Value, Value)> = gateway
        .embedding_requests()
        .iter()
        .map(|r| (r.body["model"].clone(), r.body["dimensions"].clone()))
        .collect();
    assert!(
        !asked.is_empty() && asked.iter().all(|a| *a == (json!("previous"), json!(1024))),
        "{asked:?}"
    );
    assert_eq!(indexes(&owner).await.3, 1024);
}

/// The previous release's model at 1,024 values and another at 2,048, which refuses any other width. After the switch
/// the record the previous release reads still names its model, and its vectors are kept. A row that release indexes,
/// adds or changes while it serves is found again by the next start, which serves its vectors until reembed gives every
/// row 2,048 values of the other model; a change has already taken the row's stale 2,048 values.
#[tokio::test]
async fn the_previous_release_keeps_its_own_model_after_a_switch_to_another_and_an_upgrade_again_resumes()
 {
    let db = support::database("rollback_models");
    let owner = orchard(&db).await;
    owner
        .batch_execute(
            &(index(PREVIOUS, "previous", 1, NEAR) + &index(PREVIOUS, "previous", 2, FAR)),
        )
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings_asked(|body, text| {
        let width = body["dimensions"].as_u64().unwrap();
        if body["model"] == "next" && width != 2048 {
            return Embed::Unknown;
        }
        let mut vector = vec![0.0; usize::try_from(width).unwrap()];
        vector[usize::from(text != "orchard" && !text.starts_with("apple"))] = 1.0;
        Embed::Vector(vector)
    });
    let near = ["msg:fruit-1", "msg:fruit-2"];
    let engine = StandIn::new("rollback_models", "before");
    let core = launch(&db, &gateway, &engine, "next");
    search(&core, &engine, "before", near).await;
    drop(core);
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let all = fruit(&[1, 2, 3, 4]);
    assert_eq!(
        indexes(&owner).await,
        (all.clone(), all, "next".to_owned(), 2048)
    );
    let read_by_the_previous_release: String =
        scalar(&owner, "SELECT model FROM memory.embedding_model", &[]).await;
    assert_eq!(read_by_the_previous_release, "previous");

    // The previous release serves: it embeds a row it changed and one it added, at 1,024 values of its model.
    owner
        .batch_execute(&format!(
            "UPDATE talk.messages SET content = 'apple 2 ripe' WHERE uid = 'fruit-2';
            DELETE FROM talk.messages WHERE uid = 'fruit-4';
            INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
                VALUES ('fruit-5', 'agent', 'alpha', 'user', 'agent', 'owner', 'apple 5', 'x', now());
            {}",
            index(PREVIOUS, "previous", 1, "uid = 'fruit-2'") + &index(PREVIOUS, "previous", 2, "uid = 'fruit-5'")
        ))
        .await
        .unwrap();
    assert_eq!(
        indexes(&owner).await,
        (
            fruit(&[1, 2, 3, 5]),
            fruit(&[1, 3]),
            "next".to_owned(),
            2048
        )
    );

    let engine = StandIn::new("rollback_models", "again");
    let mut core = launch(&db, &gateway, &engine, "next");
    search(&core, &engine, "again", near).await;
    let lines = core.stop_reading();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("the previous release indexed 2 rows at 1,024 dimensions")),
        "{lines:?}"
    );
    assert_eq!(indexes(&owner).await.2, "previous");
    drop(core);
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let kept = fruit(&[1, 2, 3, 5]);
    assert_eq!(
        indexes(&owner).await,
        (kept.clone(), kept, "next".to_owned(), 2048)
    );
    let asked: Vec<(Value, Value)> = gateway
        .embedding_requests()
        .iter()
        .filter(|r| r.body["input"] == json!(["orchard"]))
        .map(|r| (r.body["model"].clone(), r.body["dimensions"].clone()))
        .collect();
    assert_eq!(
        asked,
        [
            (json!("previous"), json!(1024)),
            (json!("previous"), json!(1024))
        ]
    );
    assert!(
        gateway
            .embedding_requests()
            .iter()
            .all(|r| (r.body["model"] == "next") == (r.body["dimensions"] == 2048)),
    );
}

/// One model before and after, and a row its 1,024 index passed over as too long: no vector at either width, only the
/// record. The 2,048 index sends a row in pieces, so the switch leaves it due there; one it refuses too is passed over at
/// 2,048 once, and the record of the 1,024 index stays as the previous release reads it.
#[tokio::test]
async fn a_row_the_previous_index_passed_over_as_too_long_is_embedded_after_the_switch_to_2048() {
    let db = support::database("passed_over_width");
    let owner = orchard(&db).await;
    owner
        .batch_execute(&format!(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
                VALUES ('fruit-5', 'agent', 'alpha', 'user', 'agent', 'owner', 'apple 5 long', 'x', now()),
                       ('fruit-6', 'agent', 'alpha', 'user', 'agent', 'owner', 'apple 6 never', 'x', now());
            {}
            INSERT INTO memory.refine_passed (refiner, subject, reason)
                SELECT 'embed', 'msg:' || message_id || ':next:' || md5(content), 'too long for the model'
                FROM talk.messages WHERE uid IN ('fruit-5', 'fruit-6');",
            index(PREVIOUS, "next", 1, "uid IN ('fruit-1', 'fruit-2', 'fruit-3', 'fruit-4')")
        ))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings_each(|text| {
        if text.contains("never") {
            return Embed::TooLong;
        }
        let mut vector = vec![0.0; 2048];
        vector[usize::from(text != "orchard" && !text.starts_with("apple"))] = 1.0;
        Embed::Vector(vector)
    });
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(indexes(&owner).await.1, fruit(&[1, 2, 3, 4]));
    let engine = StandIn::new("passed_over_width", "after");
    let core = launch(&db, &gateway, &engine, "next");
    engine.next(&[answer_frame("answer-1", None, "Saved.")]);
    say(&core, "Plant a pear tree").await;
    wait_until("the passed-over row embedded at 2,048", async || {
        (indexes(&owner).await.1 == fruit(&[1, 2, 3, 4, 5])).then_some(())
    })
    .await;
    let near = "SELECT ref FROM memory.search(ARRAY['nothing'],
        (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 2048) AS n), 'next', 50)
        WHERE ref LIKE 'msg:fruit-%' ORDER BY ref";
    owner
        .batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    let found: Vec<String> = owner
        .query(near, &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    owner.batch_execute("RESET lina.agent_id").await.unwrap();
    assert_eq!(
        found,
        [
            "msg:fruit-1",
            "msg:fruit-2",
            "msg:fruit-3",
            "msg:fruit-4",
            "msg:fruit-5"
        ]
    );
    let passed = "SELECT count(*) FILTER (WHERE subject LIKE '2048:msg:%:next:%'), count(*) FILTER (WHERE subject LIKE 'msg:%:next:%')
        FROM memory.refine_passed WHERE refiner = 'embed'";
    let counts = async || {
        let row = owner.query_one(passed, &[]).await.unwrap();
        (row.get::<_, i64>(0), row.get::<_, i64>(1))
    };
    wait_until("the row the 2,048 index refuses passed over", async || {
        (counts().await == (1, 2)).then_some(())
    })
    .await;
    let asked = |g: &Magpie| {
        g.embedding_requests()
            .iter()
            .filter(|r| r.body["input"].to_string().contains("never"))
            .count()
    };
    let before = asked(&gateway);
    engine.next(&[answer_frame("answer-2", None, "Saved again.")]);
    say(&core, "Plant a plum tree").await;
    let plum = "SELECT EXISTS (SELECT FROM talk.messages AS m JOIN memory.embeddings_2048 AS e
        ON e.kind = 'msg' AND e.item_id = m.message_id WHERE strpos(m.content, 'plum') > 0)";
    wait_until("the next message embedded", async || {
        scalar::<bool>(&owner, plum, &[]).await.then_some(())
    })
    .await;
    assert_eq!(asked(&gateway), before);
    assert_eq!(counts().await, (1, 2));
    assert_eq!(indexes(&owner).await.0, fruit(&[1, 2, 3, 4]));
}

async fn seed_line_states(owner: &Client) -> [i64; 5] {
    owner
        .batch_execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
                VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')
                ON CONFLICT (slug) DO NOTHING",
        )
        .await
        .unwrap();
    let insert = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
        VALUES ('*', 'person:owner', current_date, 'agent', $1) RETURNING line_id";
    let mut ids = [0i64; 5];
    for (slot, text) in ids.iter_mut().zip([
        "LIVE_CURRENT_LINE",
        "LIVE_CONTESTED_ONE",
        "LIVE_CONTESTED_TWO",
        "SKIP_REPLACED_LINE",
        "SKIP_ENDED_LINE",
    ]) {
        *slot = owner.query_one(insert, &[&text]).await.unwrap().get(0);
    }
    let [current, east, west, replaced, ended] = ids;
    owner
        .batch_execute(&format!(
            "UPDATE memory.lines SET state = 'contested', contested_with = {west} WHERE line_id = {east};
             UPDATE memory.lines SET state = 'contested', contested_with = {east} WHERE line_id = {west};
             UPDATE memory.lines SET state = 'replaced', replaced_by = {current} WHERE line_id = {replaced};
             UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'obsolete' WHERE line_id = {ended};"
        ))
        .await
        .unwrap();
    ids
}

async fn line_vector_ids(owner: &Client, table: &str) -> Vec<i64> {
    owner
        .query(
            &format!("SELECT item_id FROM {table} WHERE kind = 'line' ORDER BY item_id"),
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn embed_refiner_sends_only_current_and_contested_lines() {
    let db = support::database("embed_searchable_lines");
    let owner = orchard(&db).await;
    let [current, east, west, _, _] = seed_line_states(&owner).await;
    let gateway = Magpie::start(vec![]);
    gateway.embeddings(|_| Some(vec![1.0; 2048]));
    let engine = StandIn::new("embed_searchable_lines", "refiner");
    let _core = launch(&db, &gateway, &engine, "next");
    let mut expected = vec![current, east, west];
    expected.sort_unstable();
    wait_until("searchable lines embedded", async || {
        let got = line_vector_ids(&owner, CURRENT).await;
        expected.iter().all(|id| got.contains(id)).then_some(())
    })
    .await;
    let sent: Vec<String> = gateway
        .embedding_requests()
        .into_iter()
        .map(|r| r.body["input"].to_string())
        .collect();
    assert!(
        sent.iter()
            .all(|s| !s.contains("SKIP_REPLACED_LINE") && !s.contains("SKIP_ENDED_LINE")),
        "inactive line sent to embedding model: {sent:?}"
    );
    assert_eq!(line_vector_ids(&owner, CURRENT).await, expected);
}

#[tokio::test]
async fn reembed_coverage_ignores_ended_and_replaced_lines_and_switches_index() {
    let db = support::database("reembed_inactive_lines");
    let owner = orchard(&db).await;
    let [current, east, west, _, _] = seed_line_states(&owner).await;
    owner
        .batch_execute(&format!(
            "{}
            INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
                SELECT 'line', line_id, agent_id, 'previous', 1024,
                    (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n)
                FROM memory.lines;",
            index(PREVIOUS, "previous", 1, "true")
        ))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings(|_| Some(vec![1.0; 2048]));
    let output = reembed(&db, &gateway);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent: Vec<String> = gateway
        .embedding_requests()
        .into_iter()
        .map(|r| r.body["input"].to_string())
        .collect();
    assert!(
        sent.iter()
            .all(|s| !s.contains("SKIP_REPLACED_LINE") && !s.contains("SKIP_ENDED_LINE")),
        "inactive line sent during reembed: {sent:?}"
    );
    let mut expected = vec![current, east, west];
    expected.sort_unstable();
    assert_eq!(line_vector_ids(&owner, CURRENT).await, expected);
    let (_, current_msgs, model, width) = indexes(&owner).await;
    assert_eq!(
        (current_msgs, model.as_str(), width),
        (fruit(&[1, 2, 3, 4]), "next", 2048)
    );
}

#[tokio::test]
async fn reembed_preserves_serving_model_for_unmigrated_group_rows_and_migrates_roster_rows() {
    // 1. Indexed group rows cannot be written via lina_current_person(), so reembed must keep
    //    the serving model and every stored vector intact instead of switching globally.
    let db = support::database("reembed_group_preserve");
    let owner = orchard(&db).await;
    let owner_pid: i64 = owner
        .query_one("SELECT person_id FROM memory.people WHERE owner", &[])
        .await
        .unwrap()
        .get(0);
    let gid: i64 = owner
        .query_one(
            "INSERT INTO memory.groups (name) VALUES ('Shared Group') RETURNING group_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO memory.group_members (group_id, person_id) VALUES ($1, $2)",
            &[&gid, &owner_pid],
        )
        .await
        .unwrap();
    let group_holder = format!("group:{gid}");
    owner
        .batch_execute(&format!(
            "{}
             INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
                 VALUES ('00000000-0000-0000-0000-000000000145', 'alpha', '{group_holder}', 'app', 'x');
             INSERT INTO talk.messages (uid, source, agent_id, holder, scope, role, speaker, grade, content, content_sha256, ts)
                 VALUES ('alpha:group-msg', 'agent', 'alpha', '{group_holder}', 'agent', 'user', 'owner', 'owner', 'GROUP_MSG', 'x', now());
             INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
                 VALUES ('alpha', '{group_holder}', '00000000-0000-0000-0000-000000000145', 0, 1, 1, 'GROUP_SUM');
             INSERT INTO memory.pages (slug, agent_id, holder, type, title, compiled_truth)
                 VALUES ('group-embed-page', '*', '{group_holder}', 'concept', 'GROUP_PAGE', 'GROUP_PAGE');
             INSERT INTO memory.lines (agent_id, holder, page_slug, at, grade, text)
                 VALUES ('*', '{group_holder}', 'group-embed-page', current_date, 'owner', 'GROUP_LINE');
             INSERT INTO memory.embeddings (kind, item_id, agent_id, holder, model, dim, embedding)
                 SELECT 'msg', message_id, agent_id, holder, 'previous', 1024,
                     (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n)
                 FROM talk.messages WHERE holder = '{group_holder}'
                 UNION ALL
                 SELECT 'sum', summary_id, agent_id, holder, 'previous', 1024,
                     (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n)
                 FROM memory.summaries WHERE holder = '{group_holder}'
                 UNION ALL
                 SELECT 'line', line_id, agent_id, holder, 'previous', 1024,
                     (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n)
                 FROM memory.lines WHERE holder = '{group_holder}'
                 UNION ALL
                 SELECT 'page', page_id, agent_id, holder, 'previous', 1024,
                     (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n)
                 FROM memory.pages WHERE holder = '{group_holder}';",
            index(PREVIOUS, "previous", 1, "true")
        ))
        .await
        .unwrap();
    let gateway = Magpie::start(vec![]);
    gateway.embeddings(|_| Some(vec![1.0; 2048]));
    let output = reembed(&db, &gateway);
    assert!(
        !output.status.success(),
        "reembed unexpectedly succeeded with unmigrated group vectors"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("group holder") && stderr.contains("unchanged"),
        "unexpected stderr: {stderr}"
    );
    let (_, _, model, width) = indexes(&owner).await;
    assert_eq!((model.as_str(), width), ("previous", 1024));
    let group_vecs: i64 = owner
        .query_one(
            "SELECT count(*) FROM memory.embeddings WHERE holder = $1 AND model = 'previous'",
            &[&group_holder],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(group_vecs, 4);

    // 2. Indexed roster rows migrate cleanly alongside owner rows under their own holder.
    let db_r = support::database("reembed_roster_holders");
    let owner_r = orchard(&db_r).await;
    let roster_pid: i64 = owner_r
        .query_one(
            "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let roster_holder = format!("roster:{roster_pid}");
    owner_r
        .batch_execute(&format!(
            "{}
             INSERT INTO talk.messages (uid, source, agent_id, holder, scope, role, speaker, grade, content, content_sha256, ts)
                 VALUES ('alpha:roster-msg', 'agent', 'alpha', '{roster_holder}', 'agent', 'user', 'owner', 'owner', 'ROSTER_MSG', 'x', now());
             INSERT INTO memory.embeddings (kind, item_id, agent_id, holder, model, dim, embedding)
                 SELECT 'msg', message_id, agent_id, holder, 'previous', 1024,
                     (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n)
                 FROM talk.messages WHERE holder = '{roster_holder}';",
            index(PREVIOUS, "previous", 1, "true")
        ))
        .await
        .unwrap();
    let gw_r = Magpie::start(vec![]);
    gw_r.embeddings(|_| Some(vec![1.0; 2048]));
    let out_r = reembed(&db_r, &gw_r);
    assert!(
        out_r.status.success(),
        "{}",
        String::from_utf8_lossy(&out_r.stderr)
    );
    let (_, _, model_r, width_r) = indexes(&owner_r).await;
    assert_eq!((model_r.as_str(), width_r), ("next", 2048));
    let by_holder: Vec<(String, i64)> = owner_r
        .query(
            "SELECT holder, count(*) FROM memory.embeddings_2048 WHERE model = 'next' GROUP BY holder ORDER BY holder",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(by_holder, vec![("owner".to_owned(), 4), (roster_holder, 1)]);
}
