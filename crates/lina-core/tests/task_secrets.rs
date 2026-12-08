//! A task names the vault items its run needs (lina#1671): the plan refuses what it may not name, and the claim hands
//! each value with its row of the record, or the run waits or ends with a cause. The core runs in this process with
//! the test's own stand-in vault, or as the real binary with the script that answers as `op` does; no test touches a
//! real vault or token.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, iter, process};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use lina_core::store::{AgentId, Store};
use lina_core::work::secrets::{self, Field, Secret, Secrets, StandIn, Vault};
use lina_core::work::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use support::Database;
use tokio::net::TcpListener;
use tokio_postgres::types::Json;
use uuid::Uuid;

/// The address of a core started in this process with `vault`, driving goals only with `goals`.
async fn core(
    name: &str,
    database: &Database,
    magpie: &Magpie,
    vault: Option<Arc<Vault>>,
    goals: bool,
) -> String {
    let store = Store::connect(&database.app_dsn(), 8).await.unwrap();
    let model = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&home).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let servers = lina_core::mcp::Servers::start(&home).await;
    let hooks = lina_core::hooks::Hooks::read(&home, false);
    let core = lina_core::serve::Core {
        cors: None,
        engine: env!("CARGO_BIN_EXE_engine-stand-in").into(),
        forge: None,
        goal_driver: goals,
        hold: Duration::from_secs(1800),
        home,
        hooks,
        large_files: None,
        lease: Duration::from_secs(90),
        model,
        owner: lina_core::serve::Owner {
            agents: Vec::new(),
            devices: Vec::new(),
            login: String::new(),
            tailscale: "tailscale".into(),
        },
        owner_store: lina_core::store::OwnerStore::connect(
            database.owner_dsn().parse().unwrap(),
            2,
        )
        .await
        .unwrap(),
        question_limit: Duration::from_secs(600),
        secrets: vault,
        servers,
        spool: None,
        store,
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: "synthetic-app-token".into(),
    };
    tokio::spawn(lina_core::serve::serve(listener, core));
    address
}

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

/// The stand-in vault named `stand-in` with the item `title` and its fields, each a label and a value.
async fn vault(items: &[(&str, &[(&str, &str)])]) -> Arc<Vault> {
    let vault = Vault::StandIn {
        name: "stand-in".to_owned(),
        items: StandIn::default(),
    };
    for (title, fields) in items {
        let fields = fields
            .iter()
            .map(|(label, value)| Field {
                label: (*label).to_owned(),
                value: Secret::from((*value).to_owned()),
                concealed: true,
            })
            .collect();
        vault.add(title, fields).await.unwrap();
    }
    Arc::new(vault)
}

/// alpha's open goal with no tasks.
async fn goal(store: &Store) -> GoalId {
    let agent = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                "Sign in",
                "do it",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap()
}

fn entry(item: &str, field: &str, env: &str, file: bool) -> secrets::Entry {
    secrets::Entry {
        item: item.to_owned(),
        field: field.to_owned(),
        env: env.to_owned(),
        file,
    }
}

// The plan, through the goal session that calls it.

/// The goal session's requests offer `plan`; no other session is asked here.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn plan(task: Value) -> (&'static str, Reply) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let arguments = json!({"add": [task]});
    (
        "goal",
        Reply::Calls(vec![(id, "plan".to_owned(), arguments)]),
    )
}

fn task(tool: Option<&str>, secrets: Value) -> Value {
    let mut task = json!({"title": "Sign in", "purpose": "Sign in to the service.", "done_when": "RESULT.md says signed in", "kind": "other",
                          "brief": "Sign in to the service.", "secrets": secrets});
    if let Some(tool) = tool {
        task["tool"] = json!(tool);
    }
    task
}

/// The results of the session's plan calls, once it has made `requests` requests.
async fn results(magpie: &Magpie, requests: usize) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(40);
    while magpie.requests().len() < requests {
        assert!(
            Instant::now() < deadline,
            "the goal session did not end its turn"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    magpie.requests()[requests - 1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
        .collect()
}

/// The secrets of each task of the goal, in plan order.
async fn stored(store: &Store, goal: GoalId) -> Vec<Value> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT secrets FROM work.tasks WHERE goal_id = $1 ORDER BY n",
                    &[&goal.0],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| row.get::<_, Json<Value>>(0).0)
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn with_secrets_off_a_plan_names_no_item() {
    let (database, store) = store("task_secrets_off").await;
    let goal = goal(&store).await;
    let mail = json!([{"item": "mail", "field": "password", "env": "MAIL_PASSWORD"}]);
    let magpie = Magpie::keyed(
        session,
        vec![
            plan(task(None, mail)),
            ("goal", Reply::Stream(vec!["Secrets are off.".into()], None)),
        ],
    );
    core("task_secrets_off", &database, &magpie, None, true).await;

    let off = "Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN.";
    assert_eq!(results(&magpie, 2).await, [json!({"error": off})]);
    assert_eq!(stored(&store, goal).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_plan_names_only_items_the_vault_holds_and_keeps_them_on_the_task() {
    let (database, store) = store("task_secrets_plan").await;
    let goal = goal(&store).await;
    let vault = vault(&[("mail", &[("password", "a-mail-password")])]).await;
    let nope = json!([{"item": "nope", "field": "password", "env": "MAIL_PASSWORD"}]);
    let mail = json!([
        {"item": "mail", "field": "password", "env": "MAIL_PASSWORD"},
        {"item": "mail", "field": "key", "env": "MAIL_KEY_FILE", "file": true}
    ]);
    let magpie = Magpie::keyed(
        session,
        vec![
            plan(task(None, nope)),
            plan(task(Some("subagent"), mail.clone())),
            plan(task(None, mail)),
            ("goal", Reply::Stream(vec!["Task 1 signs in.".into()], None)),
        ],
    );
    core("task_secrets_plan", &database, &magpie, Some(vault), true).await;

    assert_eq!(
        results(&magpie, 4).await,
        [
            json!({"error": "No item is titled \"nope\" in this install's vault."}),
            json!({"error": "the task 'Sign in' is a subagent or a handed part and takes no secrets"}),
            json!({"tasks": [{"n": 1, "title": "Sign in"}]}),
        ]
    );
    assert_eq!(
        stored(&store, goal).await,
        [json!([
            {"item": "mail", "field": "password", "env": "MAIL_PASSWORD", "file": false},
            {"item": "mail", "field": "key", "env": "MAIL_KEY_FILE", "file": true}
        ])]
    );
}

// The claim, through the runner's poll.

/// A task of alpha's that names `secrets`, in a goal of its own, with its queued run.
async fn queued(store: &Store, secrets: Vec<secrets::Entry>) -> RunId {
    let goal = goal(store).await;
    store
        .shared(async |transaction| {
            let task = NewTask {
                title: "Sign in".to_owned(),
                purpose: "Sign in to the service.".to_owned(),
                done_when: "RESULT.md says signed in".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "Sign in to the service.".to_owned(),
                skills: Vec::new(),
                tool: None,
                after: Vec::new(),
                needs: Default::default(),
                secrets,
            };
            let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
            let new = NewRun {
                brief: "Sign in to the service.",
                started_by: StartedBy::Plan,
                tool: None,
            };
            Ok(work::run_queue(transaction, task, new).await?.unwrap())
        })
        .await
        .unwrap()
}

/// A joined machine's token.
async fn machine(store: &Store) -> String {
    let token = "synthetic-token-box".to_owned();
    store
        .shared(async |transaction| {
            let keeper = AgentId::new("alpha");
            work::machine_invite(transaction, "box", &keeper, "box", Duration::from_secs(600))
                .await?;
            work::machine_join(transaction, "box", &token).await
        })
        .await
        .unwrap();
    token
}

/// The run a poll of the machine with claude hands out, or null.
async fn poll(core: &str, token: &str) -> Value {
    let facts = json!({"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "gpus": [], "permissions": [],
                       "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true});
    let body = json!({"room": 1, "tools": ["claude"], "claims": [], "facts": facts});
    let response = reqwest::Client::new()
        .post(format!("{core}/api/lina/runner/poll"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let mut answer: Value = response.json().await.unwrap();
    answer["run"].take()
}

/// GET /connections of the core without each row's time.
async fn connections(core: &str) -> Value {
    let mut answer: Value = reqwest::Client::new()
        .get(format!("{core}/api/lina/connections"))
        .header("x-hermes-session-token", "synthetic-app-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for connection in answer["connections"].as_array_mut().unwrap() {
        assert!(connection.as_object_mut().unwrap().remove("at").is_some());
    }
    answer["connections"].take()
}

/// The run's state, cause, attempt, and seconds until it may be claimed.
async fn run(store: &Store, run: RunId) -> (String, Option<String>, i32, f64) {
    store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT state, cause, attempt, extract(epoch FROM not_before - now())::float8
                     FROM work.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2), row.get(3)))
        })
        .await
        .unwrap()
}

/// The record of secret uses: action, title, item, field, vault and run of each row, oldest first.
async fn uses(store: &Store) -> Vec<(String, String, String, String, String, Uuid)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT action, title, item, field, vault, run_id FROM work.secret_uses ORDER BY use_id",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4), row.get(5)))
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_claim_hands_each_value_with_its_row_of_the_record() {
    let (database, store) = store("task_secrets_claim").await;
    let fields: &[(&str, &str)] = &[("password", "a-mail-password"), ("key", "-----a-key-----")];
    let vault = vault(&[("mail", fields)]).await;
    let run = queued(
        &store,
        vec![
            entry("mail", "password", "MAIL_PASSWORD", false),
            entry("mail", "key", "MAIL_KEY_FILE", true),
        ],
    )
    .await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("task_secrets_claim", &database, &magpie, Some(vault), false).await;

    let given = poll(&core, &token).await;
    assert_eq!(given["run"], json!(run.0));
    assert_eq!(
        given["secrets"],
        json!([
            {"item": "mail", "env": "MAIL_PASSWORD", "file": false, "value": STANDARD.encode("a-mail-password")},
            {"item": "mail", "env": "MAIL_KEY_FILE", "file": true, "value": STANDARD.encode("-----a-key-----")}
        ])
    );
    let uses = uses(&store).await;
    let item = uses[0].2.clone();
    assert!(!item.is_empty());
    let row = |field: &str| {
        let (action, title, vault) = ("use".to_owned(), "mail".to_owned(), "stand-in".to_owned());
        (action, title, item.clone(), field.to_owned(), vault, run.0)
    };
    assert_eq!(uses, [row("password"), row("key")]);
}

#[tokio::test]
async fn a_claim_that_cannot_read_an_item_ends_the_run_unverified_with_its_cause() {
    let (database, store) = store("task_secrets_unread").await;
    let vault = vault(&[
        ("mail", &[("password", "a-mail-password")]),
        ("pin", &[("code", "1234")]),
    ])
    .await;
    let archived = queued(
        &store,
        vec![entry("mail", "password", "MAIL_PASSWORD", false)],
    )
    .await;
    let short = queued(&store, vec![entry("pin", "code", "PIN", false)]).await;
    vault.archive("mail").await.unwrap();
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core(
        "task_secrets_unread",
        &database,
        &magpie,
        Some(vault),
        false,
    )
    .await;

    assert_eq!(poll(&core, &token).await, Value::Null);
    assert_eq!(poll(&core, &token).await, Value::Null);
    let (state, cause, ..) = run(&store, archived).await;
    assert_eq!(
        (state.as_str(), cause.as_deref()),
        ("unverified", Some("secrets: no item titled \"mail\""))
    );
    let (state, cause, ..) = run(&store, short).await;
    let too_short = "secrets: The value of \"pin\" is too short to be used";
    assert_eq!(
        (state.as_str(), cause.as_deref()),
        ("unverified", Some(too_short))
    );
    assert_eq!(uses(&store).await, []);
}

#[tokio::test]
async fn a_claim_the_backend_does_not_answer_waits_and_goes_out_later_as_the_same_attempt() {
    let (database, store) = store("task_secrets_away").await;
    let vault = vault(&[("mail", &[("password", "a-mail-password")])]).await;
    let run_id = queued(
        &store,
        vec![entry("mail", "password", "MAIL_PASSWORD", false)],
    )
    .await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core(
        "task_secrets_away",
        &database,
        &magpie,
        Some(Arc::clone(&vault)),
        false,
    )
    .await;
    let Vault::StandIn { items, .. } = &*vault else {
        unreachable!("the vault is the stand-in");
    };
    items.away(Some("connection refused"));

    assert_eq!(poll(&core, &token).await, Value::Null);
    let (state, cause, attempt, wait) = run(&store, run_id).await;
    assert_eq!(
        (state.as_str(), cause.as_deref(), attempt),
        ("queued", Some("secrets: connection refused"), 1)
    );
    assert!((240.0..=300.0).contains(&wait), "{wait}");
    assert_eq!(uses(&store).await, []);
    let away = json!([{"name": "mail", "vault": "stand-in", "ok": false,
        "error": "The secrets backend did not answer: connection refused. Nothing was read."}]);
    assert_eq!(connections(&core).await, away);

    items.away(None);
    store
        .shared(async |transaction| {
            let past = "UPDATE work.runs SET not_before = now() WHERE run_id = $1";
            Ok(transaction.execute(past, &[&run_id.0]).await?)
        })
        .await
        .unwrap();
    let given = poll(&core, &token).await;
    assert_eq!(given["run"], json!(run_id.0));
    assert_eq!(
        given["secrets"][0]["value"],
        STANDARD.encode("a-mail-password")
    );
    assert_eq!(run(&store, run_id).await.2, 1);
    assert_eq!(uses(&store).await.len(), 1);
    let works = json!([{"name": "mail", "vault": "stand-in", "ok": true, "error": null}]);
    assert_eq!(connections(&core).await, works);
}

#[tokio::test]
async fn a_claim_reads_the_vault_after_its_commit_and_hands_nothing_once_its_run_is_cancelled() {
    let (database, store) = store("task_secrets_held").await;
    let vault = vault(&[("mail", &[("password", "a-mail-password")])]).await;
    let run_id = queued(
        &store,
        vec![entry("mail", "password", "MAIL_PASSWORD", false)],
    )
    .await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core(
        "task_secrets_held",
        &database,
        &magpie,
        Some(Arc::clone(&vault)),
        false,
    )
    .await;

    let Vault::StandIn { items, .. } = &*vault else {
        unreachable!("the vault is the stand-in");
    };
    let held = items.hold().await;
    let polled = tokio::spawn(async move { poll(&core, &token).await });
    let deadline = Instant::now() + Duration::from_secs(10);
    while run(&store, run_id).await.0 != "running" {
        assert!(
            Instant::now() < deadline,
            "the claim did not commit while its read was held"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let dropped = store.shared(async |transaction| {
        let row = transaction
            .query_one(
                "SELECT task_id, goal_id FROM work.runs JOIN work.tasks USING (task_id) WHERE run_id = $1",
                &[&run_id.0],
            )
            .await?;
        let (task, goal) = (TaskId(row.get(0)), GoalId(row.get(1)));
        work::plan_change(transaction, goal, &[], &[(task, "not needed")]).await
    });
    tokio::time::timeout(Duration::from_secs(5), dropped)
        .await
        .expect("the work change waited for the vault's read")
        .unwrap();
    drop(held);

    assert_eq!(polled.await.unwrap(), Value::Null);
    assert_eq!(run(&store, run_id).await.0, "cancelled");
    assert_eq!(uses(&store).await, []);
}

#[tokio::test]
async fn a_core_started_with_its_vault_and_token_reads_the_claim_from_op() {
    let (database, store) = store("task_secrets_op").await;
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("task-secrets-op-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("items")).unwrap();
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/op"),
        folder.join("op"),
    )
    .unwrap();
    let op_token = "ops_synthetic-service-token";
    fs::write(folder.join("token"), op_token).unwrap();
    let item = json!({"id": "mailid1", "title": "mail", "category": "LOGIN",
                      "fields": [{"label": "password", "type": "CONCEALED", "value": "a-mail-password"}]});
    fs::write(folder.join("items/mailid1"), item.to_string()).unwrap();
    let run = queued(
        &store,
        vec![entry("mail", "password", "MAIL_PASSWORD", false)],
    )
    .await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let real = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(iter::once(folder.clone()).chain(env::split_paths(&real))).unwrap();
    let vars = [
        ("PATH", path.to_str().unwrap()),
        ("LINA_SECRETS_TOKEN", op_token),
    ];
    let core = server::Core::launch(&database, &magpie, &vars, &["--secrets", "Shared"]);
    let base = core.agents.strip_suffix("/api/lina/agents").unwrap();

    let given = poll(base, &token).await;
    assert_eq!(given["run"], json!(run.0));
    assert_eq!(
        given["secrets"],
        json!([{"item": "mail", "env": "MAIL_PASSWORD", "file": false, "value": STANDARD.encode("a-mail-password")}])
    );
    let row = ["use", "mail", "mailid1", "password", "Shared"].map(str::to_owned);
    let [action, title, item, field, vault] = row;
    assert_eq!(
        uses(&store).await,
        [(action, title, item, field, vault, run.0)]
    );
}
