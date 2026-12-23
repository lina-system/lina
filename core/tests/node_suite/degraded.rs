//! A core whose gateway does not serve the pinned embedding model, as on a standby without the local models (lina#1072).

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lina_core::model::{Magpie as Client, Reason, WIDTH};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::time::timeout;
use tokio_postgres::NoTls;

use super::lina_node::{self, Runner, Scratch, git};
use super::magpie::{Embed, Magpie, Reply};
use super::server::{Core, EMBEDDING, KEY, TOKEN};
use super::{ScriptedRunner, TaskOpts, env, eventually, join_machine, protocol, queue_one, shared};

const WAIT: Duration = Duration::from_secs(30);

/// An outage, what the gateway answers during it, and the model its replies name.
type Case = (Reason, fn() -> Embed, Option<&'static str>);

async fn degraded(core: &Core) -> Value {
    let url = format!("{}/api/lina/status/checks", lina_node::base(core));
    let request = reqwest::Client::new()
        .get(url)
        .header("x-lina-token", TOKEN);
    let status: Value = request.send().await.unwrap().json().await.unwrap();
    status["degraded"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_core_without_its_embedding_model_does_all_other_work_and_takes_no_other_models_vectors()
{
    let (db, store, _) = env("degraded_core").await;
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
        .batch_execute("INSERT INTO memory.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('orchard', 7, 'concepts/orchard.md', 'concept', 'orchard', 'Pears ripen in autumn.', 'x')")
        .await
        .unwrap();
    let vectors = async || -> Vec<String> {
        owner
            .query("SELECT model FROM memory.embeddings UNION ALL SELECT model FROM memory.embeddings_2048", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };

    let magpie = Magpie::answering(|_| Reply::Stream(vec!["pears".into()], None));
    let served = Arc::new(AtomicBool::new(false));
    let local = Arc::clone(&served);
    magpie.embeddings_each(move |_| {
        if local.load(Ordering::SeqCst) {
            Embed::Vector(vec![1.0; WIDTH])
        } else {
            Embed::Unknown
        }
    });
    let scratch = Scratch::new("degraded-core");
    let forge = scratch.0.join("forge");
    fs::create_dir_all(&forge).unwrap();
    git(&forge, &["init", "--quiet", "--bare", "inbox.git"]);
    let forge_url = format!("file://{}/{{repo}}.git", forge.display());
    let core = Core::start_with_args(&db, &magpie, &["--forge", &forge_url, "--lease", "90"]);

    let out = degraded(&core).await;
    assert_eq!(out.as_array().unwrap().len(), 1, "{out}");
    let since = out[0]["since"].clone();
    assert!(since.is_number());
    let entry = |reason: &str| json!([{"capability": "embedding", "model": EMBEDDING, "reason": reason, "since": since}]);
    assert_eq!(out, entry("unknown_model"));

    // Worker dispatch and the Forge: a real node takes a run, and its file is committed.
    let film = TaskOpts {
        done_when: r#"{"nonempty_files":["notes.md"]}"#,
        brief: "echo notes > notes.md\nprintf 'result: done\\nstands: It is written.\\nnext: Nothing.\\nartifacts: notes.md\\n' > RESULT.md\n",
        ..TaskOpts::default()
    };
    let (_, _, written) = queue_one(&store, "write", film).await;
    let (_, token) = join_machine(&store, "writer").await;
    let bin = lina_node::stand_in(&scratch.0);
    let runner = Runner::start(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);
    eventually("the file is not committed", async || {
        shared(&store, async |tx| {
            lina_core::goals::artifact(tx, written, "notes.md").await
        })
        .await
        .and_then(|file| file.commit)
    })
    .await;
    drop(runner);

    // The gateway's other models: a worker's chat request goes through the core.
    let asks = TaskOpts {
        tool: Some("lina-engine"),
        ..TaskOpts::default()
    };
    let (_, _, run) = queue_one(&store, "ask", asks).await;
    let (_, token) = join_machine(&store, "asker").await;
    let node = ScriptedRunner::of(&core, token.clone());
    let taken = node
        .poll_and_start(
            json!({"room":1,"tools":["lina-engine"],"claims":[],"facts":super::facts()}),
        )
        .await;
    let claim = taken["run"]["claim"].as_str().unwrap();
    let chat = node
        .client
        .post(format!("{}/runs/{}/model/chat/completions", node.base, run.0))
        .bearer_auth(claim)
        .json(&json!({"model": taken["run"]["engine"]["model"], "stream": true, "messages": [{"role": "user", "content": "count"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(chat.status(), StatusCode::OK);
    assert!(chat.text().await.unwrap().contains("pears"));

    let client = protocol::Core::new(lina_node::base(&core), token).unwrap();
    let held = protocol::Held {
        run: run.0,
        claim: claim.parse().unwrap(),
    };
    let recall = async || {
        client
            .worker_read(held, "lina_recall", &json!({"query": "pears"}))
            .await
            .unwrap()
    };
    let refused = |answer: &Value| {
        let why = answer["vector_leg"].as_str().unwrap_or_default();
        assert!(why.contains("Embedding is degraded"), "{answer}");
        assert_eq!(answer["hits"][0]["ref"], "page:orchard", "{answer}");
    };
    refused(&recall().await);

    // Something else answers in the model's place, at the right width.
    magpie.embedding_model("elsewhere/other-embedding");
    served.store(true, Ordering::SeqCst);
    refused(&recall().await);
    assert_eq!(degraded(&core).await, entry("other_model"));
    assert_eq!(vectors().await, Vec::<String>::new());

    // The model is back, named with a routing prefix of the gateway.
    magpie.embedding_model(&format!("local/{EMBEDDING}"));
    let answer = recall().await;
    assert!(answer.get("vector_leg").is_none(), "{answer}");
    assert_eq!(degraded(&core).await, json!([]));
    eventually("the page has no vector", async || {
        (vectors().await == [EMBEDDING]).then_some(())
    })
    .await;
}

#[tokio::test]
async fn an_embedding_outage_of_any_kind_ends_at_the_first_check_that_finds_the_model_well() {
    let (_db, store, _) = env("degraded_recheck").await;
    let cases: [Case; 4] = [
        (Reason::Unreachable, || Embed::Fail, None),
        (Reason::UnknownModel, || Embed::Unknown, None),
        (Reason::WrongWidth, || Embed::Vector(vec![1.0; 1024]), None),
        (
            Reason::OtherModel,
            || Embed::Vector(vec![1.0; WIDTH]),
            Some("other-embedding"),
        ),
    ];
    for (reason, broken, named) in cases {
        let magpie = Magpie::start(Vec::new());
        let well = Arc::new(AtomicBool::new(false));
        let (asked, mut asks) = mpsc::unbounded_channel();
        let answers = Arc::clone(&well);
        magpie.embeddings_each(move |_| {
            let well = answers.load(Ordering::SeqCst);
            asked.send(()).unwrap();
            if well {
                Embed::Vector(vec![1.0; WIDTH])
            } else {
                broken()
            }
        });
        if let Some(named) = named {
            magpie.embedding_model(named);
        }
        let client = Client::new(&magpie.base_url(), KEY)
            .unwrap()
            .with_embedding_model(EMBEDDING.to_owned());
        let embedding = client.embedding();
        client.probe_embedding(&store).await;
        asks.recv().await.unwrap();
        let out = embedding.degraded();
        assert_eq!(
            out.iter()
                .map(|d| (d.capability, d.model.as_str(), d.reason))
                .collect::<Vec<_>>(),
            [("embedding", EMBEDDING, reason)]
        );

        let (due, refine) = (Arc::new(Semaphore::new(0)), Arc::new(Notify::new()));
        let (checks, wakes, to) = (Arc::clone(&due), Arc::clone(&refine), store.clone());
        let restoring = tokio::spawn(async move {
            let recheck = || {
                let checks = Arc::clone(&checks);
                async move { checks.acquire_owned().await.unwrap().forget() }
            };
            client.restore_embedding(&to, &wakes, recheck).await;
        });
        // The second check is sent only once the first has ended, so its outcome is in.
        for _ in 0..2 {
            due.add_permits(1);
            timeout(WAIT, asks.recv()).await.expect("no check was sent");
        }
        assert_eq!(embedding.degraded(), out);

        magpie.embedding_model(EMBEDDING);
        well.store(true, Ordering::SeqCst);
        due.add_permits(1);
        timeout(WAIT, refine.notified())
            .await
            .unwrap_or_else(|_| panic!("{reason:?} did not end"));
        assert_eq!(embedding.degraded(), []);
        restoring.abort();
    }
}
