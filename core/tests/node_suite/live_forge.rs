// lina#111
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lina_core::artifacts;
use lina_core::store::Store;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio_postgres::NoTls;
use uuid::Uuid;

use super::lina_node::{Runner, Scratch, git, tip};
use super::magpie::{Magpie, Reply, Request};
use super::server::{self, Core, GOAL_DRIVER_ON, TOKEN};
use super::support::{self, Database};
use super::{join_machine, shared};

const AREA: &str = "album";
const MODEL_A: &str = "model-a";
const MODEL_B: &str = "model-b";
const ENGINE_TOOL: &str = "lina-engine";
const ONE_LINE: &str = "Add a hello file to the album repository.";

const PROOF: &str = "hello was added\n";
const MEMO: &str = "result: done\\nstands: hello.txt is added.\\nnext: Read the pull request.\\nartifacts: proof.txt\\nproof 1: proof.txt\\n\\nSee the branch.\\n";

fn session(req: &Request) -> &'static str {
    let tools = req.body["tools"].as_array();
    let has = |name: &str| tools.is_some_and(|t| t.iter().any(|x| x["function"]["name"] == name));
    if req.body["messages"]
        .to_string()
        .contains("You are a LINA Worker")
    {
        "worker"
    } else if has("plan") {
        "goal"
    } else if has("goal_open") {
        "app"
    } else {
        "other"
    }
}

fn call(id: &str, name: &str, args: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), name.to_owned(), args)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn messages(req: &Request) -> &[Value] {
    req.body["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn said(message: &Value) -> String {
    let content = &message["content"];
    content
        .as_str()
        .map_or_else(|| content.to_string(), str::to_owned)
}

fn calls_made(req: &Request) -> Vec<String> {
    messages(req)
        .iter()
        .filter_map(|m| m["tool_calls"].as_array())
        .flatten()
        .filter_map(|c| c["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn ends_on_tool_result(req: &Request) -> bool {
    messages(req).last().is_some_and(|m| m["role"] == "tool")
}

fn plan(repo: &str) -> Value {
    json!({"add": [{
        "title": "Add hello",
        "purpose": "A hello file in the album repository",
        "done_when": "the pull request adds hello.txt and the run uploads proof.txt",
        "proof": [{"kind": "file", "what": "proof.txt, a file that records the change"}],
        "kind": "code",
        "repo": repo,
        "base": "main",
        "brief": "Add hello.txt that says hello and write proof.txt. Commit both files, then end with RESULT.md that names proof.txt as an artifact and as proof 1.",
    }]})
}

fn gateway(repo: String) -> impl FnMut(&Request) -> Reply + Send + 'static {
    let mut planned = false;
    move |req| match session(req) {
        "app" => {
            if calls_made(req).is_empty() {
                let open = json!({
                    "title": "Say hello",
                    "purpose": "The album repository greets the reader",
                    "direction": "Add hello.txt to the album repository through a pull request.",
                    "expected": "hello.txt merged with greeting text.",
                    "area": AREA,
                    "how": "work-on",
                    "what": "code",
                });
                call("open", "goal_open", open)
            } else {
                text("The goal is open.")
            }
        }
        "goal" if !planned => {
            planned = true;
            call("plan", "plan", plan(&repo))
        }
        "goal" => goal_reply(req),
        "worker" => {
            if ends_on_tool_result(req) {
                return text("The file is committed and RESULT.md is written.");
            }
            let work = format!(
                "printf 'hello\\n' > hello.txt && printf 'hello was added\\n' > proof.txt && \
                 git add hello.txt proof.txt && \
                 git -c user.name=Worker -c user.email=worker commit -q -m 'Add hello' && \
                 printf '{MEMO}' > RESULT.md"
            );
            call("work", "bash", json!({"command": work}))
        }
        _ => text("Nothing to add."),
    }
}

fn goal_reply(req: &Request) -> Reply {
    let made = calls_made(req);
    let count = |name: &str| made.iter().filter(|c| c.as_str() == name).count();
    let history = messages(req);
    if let Some(last) = history.last().filter(|m| m["role"] == "tool") {
        return match made.last().map(String::as_str) {
            Some("verify") if said(last).contains("verified") => {
                let done = json!({
                    "state": "done",
                    "line": "The hello file is ready to merge.",
                    "worked": ["The pull request was accepted."],
                    "failed": [],
                });
                call("end", "goal_set", done)
            }
            Some("goal_set") => text("The goal is done."),
            _ => text("Waiting for the run."),
        };
    }
    if count("verify") >= 6 {
        return text("Nothing more to do.");
    }
    let tries = count("verify");
    let args = json!({
        "task": 1,
        "verdict": "accept",
        "note": format!("The pull request adds hello.txt and proof.txt is uploaded (try {tries})."),
    });
    call(&format!("verify-{tries}"), "verify", args)
}

struct Live {
    _node: Runner,
    core: Core,
    magpie: Magpie,
    store: Store,
    _scratch: Scratch,
    db: Database,
    forge_dir: PathBuf,
    machine: Uuid,
}

impl Live {
    async fn start(name: &str) -> Self {
        let db = support::database(name);
        db.lina_core(&["agent", "set", "alpha", "--model", MODEL_A]);
        let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
        let scratch = Scratch::new(name);

        let forge_dir = scratch.0.join("forge");
        fs::create_dir_all(&forge_dir).unwrap();
        let bare = [
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            "album.git",
        ];
        git(&forge_dir, &bare);
        let origin = forge_dir.join("album.git").display().to_string();
        git(&scratch.0, &["clone", "--quiet", &origin, "clone"]);
        let clone = scratch.0.join("clone");
        git(&clone, &["checkout", "--quiet", "-B", "main"]);
        fs::write(clone.join("README.md"), "album\n").unwrap();
        git(&clone, &["add", "README.md"]);
        git(&clone, &["commit", "--quiet", "-m", "Start"]);
        git(&clone, &["push", "--quiet", "origin", "main"]);
        let repo = format!("file://{}/album.git", forge_dir.display());
        let forge = format!("file://{}/{{repo}}.git", forge_dir.display());

        let home = scratch.0.join("core");
        let skill = home.join("skills/follow-playbook/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(
            &skill,
            "---\nname: follow-playbook\n---\nFollow the playbook.\n",
        )
        .unwrap();
        let magpie = Magpie::answering(gateway(repo));
        magpie.models([MODEL_A, MODEL_B]);
        let mut args = GOAL_DRIVER_ON.to_vec();
        args.extend(["--forge", forge.as_str(), "--lease", "6"]);
        let vars = [("LINA_HOME", home.to_str().unwrap())];
        let core = Core::launch(&db, &magpie, &vars, &args);
        let sql = "INSERT INTO goals.area_repos (area) VALUES ($1)";
        shared(&store, async |tx| Ok(tx.execute(sql, &[&AREA]).await?)).await;

        let (machine, token) = join_machine(&store, "box").await;
        let bin = scratch.0.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let engine = fs::canonicalize(server::engine()).unwrap();
        symlink(engine, bin.join(ENGINE_TOOL)).unwrap();
        let node = Runner::start(&scratch.0.join("node"), &core, &token, 1, &bin, &[]);
        Self {
            _node: node,
            core,
            magpie,
            store,
            _scratch: scratch,
            db,
            forge_dir,
            machine: machine.0,
        }
    }

    fn api(&self) -> &str {
        self.core.agents.strip_suffix("/agents").unwrap()
    }

    fn bare(&self) -> PathBuf {
        self.forge_dir.join("album.git")
    }

    fn web() -> reqwest::Client {
        lina_core::http_client::builder()
            .no_proxy()
            .default_headers(support::client_headers("web"))
            .build()
            .unwrap()
    }

    async fn proven(&self, tool: &str) -> bool {
        let sql = "SELECT tools ? $2, NOT (failing ? $2) FROM public.nodes WHERE node_id = $1";
        shared(&self.store, async |tx| {
            let row = tx.query_one(sql, &[&self.machine, &tool]).await?;
            Ok(row.get::<_, bool>(0) && row.get::<_, bool>(1))
        })
        .await
    }

    async fn say(&self, words: &str) {
        let response = Self::web()
            .post(format!("{}/alpha/talk", self.core.agents))
            .header("x-lina-token", TOKEN)
            .json(&json!({"parts": [{"type": "text", "text": words}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.text().await.unwrap();
        assert!(body.contains("event: run.completed"), "{body}");
    }

    async fn fetch(&self, path: &str) -> reqwest::Response {
        let response = Self::web()
            .get(format!("{}{path}", self.api()))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        response
    }

    async fn get(&self, path: &str) -> Value {
        self.fetch(path).await.json().await.unwrap()
    }

    fn chat_requests(&self) -> Vec<Request> {
        let asked = self.magpie.requests();
        asked
            .into_iter()
            .filter(|r| r.path.ends_with("/chat/completions"))
            .collect()
    }

    async fn worker_calls(&self, run: Uuid) -> i64 {
        let (client, connection) = tokio_postgres::connect(&self.db.owner_dsn(), NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let sql =
            "SELECT count(*) FROM public.model_calls WHERE run_id = $1 AND purpose = 'worker'";
        client.query_one(sql, &[&run]).await.unwrap().get(0)
    }
}

async fn until<T>(what: &str, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(240);
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

struct RunRow {
    run: Uuid,
    task: Uuid,
    state: String,
    cause: String,
    exit_code: Option<i32>,
    tool: Option<String>,
    result: Option<String>,
    head: Option<String>,
    pull_request: Option<String>,
    node: Option<Uuid>,
}

async fn runs(store: &Store) -> Vec<RunRow> {
    let sql =
        "SELECT run_id, task_id, state, cause, exit_code, tool, result, head, pull_request, node_id
        FROM goals.runs ORDER BY state_at";
    shared(store, async |tx| {
        let rows = tx.query(sql, &[]).await?;
        Ok(rows
            .iter()
            .map(|r| RunRow {
                run: r.get(0),
                task: r.get(1),
                state: r.get(2),
                cause: r.get(3),
                exit_code: r.get(4),
                tool: r.get(5),
                result: r.get(6),
                head: r.get(7),
                pull_request: r.get(8),
                node: r.get(9),
            })
            .collect())
    })
    .await
}

async fn state_of(store: &Store, table: &str) -> String {
    let sql = format!("SELECT state FROM goals.{table}");
    shared(store, async |tx| Ok(tx.query_one(&sql, &[]).await?.get(0))).await
}

#[tokio::test]
async fn a_node_proves_the_engine_on_its_path_without_asking_a_model() {
    let live = Live::start("live_forge_proof").await;
    until("the node never proved lina-engine", async || {
        live.proven(ENGINE_TOOL).await.then_some(())
    })
    .await;
    assert!(
        live.chat_requests().is_empty(),
        "{:?}",
        live.chat_requests()
    );
    assert!(runs(&live.store).await.is_empty());
}

#[tokio::test]
async fn one_line_goal_runs_on_the_real_engine_and_ends_as_a_merged_pull_request() {
    let live = Live::start("live_forge_goal").await;
    until("the node never proved lina-engine", async || {
        live.proven(ENGINE_TOOL).await.then_some(())
    })
    .await;
    let before = tip(&live.bare(), "main").unwrap();

    live.say(ONE_LINE).await;
    let run = until("the run was never accepted", async || {
        let all = runs(&live.store).await;
        all.into_iter().find(|r| r.state == "accepted")
    })
    .await;
    assert_eq!(runs(&live.store).await.len(), 1, "one task runs once");

    assert_eq!(run.tool.as_deref(), Some(ENGINE_TOOL));
    assert_eq!(run.node, Some(live.machine));
    assert_eq!(run.exit_code, Some(0));
    assert!(run.cause.contains("proof.txt"), "{}", run.cause);
    let result = run.result.as_deref().unwrap();
    assert!(result.contains("hello.txt is added."), "{result}");
    assert!(result.contains("artifacts: proof.txt"), "{result}");
    let head = run.head.clone().unwrap();
    assert!(
        head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()),
        "{head}"
    );
    assert_ne!(head, before);

    let sql =
        "SELECT sha256, bytes, large FROM goals.artifacts WHERE run_id = $1 AND name = 'proof.txt'";
    let (sha256, size, large): (Vec<u8>, i64, bool) = shared(&live.store, async |tx| {
        let row = tx.query_one(sql, &[&run.run]).await?;
        Ok((row.get(0), row.get(1), row.get(2)))
    })
    .await;
    assert_eq!(
        sha256.as_slice(),
        artifacts::sha256(PROOF.as_bytes()).as_slice()
    );
    assert_eq!((size, large), (i64::try_from(PROOF.len()).unwrap(), false));
    let served = live
        .fetch(&format!("/runs/{}/artifacts/proof.txt", run.run))
        .await
        .bytes()
        .await
        .unwrap();
    assert_eq!(&served[..], PROOF.as_bytes());

    let rows = live.get(&format!("/runs/{}/activity", run.run)).await;
    let end = rows.as_array().unwrap().last().unwrap();
    assert_eq!(
        (&end["kind"], &end["data"]["files"]),
        (&json!("end"), &json!(["proof.txt"]))
    );
    assert_eq!(
        end["data"]["numbers"],
        json!([]),
        "a proof's place in the list is no number"
    );

    let link = run.pull_request.clone().unwrap();
    let pull = live.get(&link).await;
    let branch = pull["branch"].as_str().unwrap().to_owned();
    assert!(
        branch.starts_with("lina/") && branch.contains(&run.task.to_string()),
        "{branch}"
    );
    assert_eq!(
        (&pull["repo"], &pull["base"], &pull["head"]),
        (&json!(AREA), &json!("main"), &json!(head))
    );
    assert_eq!(pull["runs"][0], json!({"run": run.run, "head": head}));
    let checks = pull["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 3, "{pull}");
    assert!(checks.iter().all(|c| c["passed"] == true), "{pull}");
    assert_eq!(pull["reviews"][0]["verdict"], "approved");
    assert_eq!(
        pull["reviews"][0]["by"],
        json!({"kind": "agent", "name": "alpha"})
    );

    assert_eq!(tip(&live.bare(), &branch).as_deref(), Some(head.as_str()));
    assert_eq!(
        git(&live.bare(), &["show", &format!("{head}:hello.txt")]),
        "hello"
    );
    assert_eq!(
        git(&live.bare(), &["show", &format!("{head}:proof.txt")]),
        "hello was added"
    );
    // The core merges the approved head itself; nothing in this test writes to the Forge.
    let merged = until("the core never merged the pull request", async || {
        let pull = live.get(&link).await;
        pull["merges"][0]["merged"].as_str().map(str::to_owned)
    })
    .await;
    assert_eq!(tip(&live.bare(), "main").as_deref(), Some(merged.as_str()));
    let parents = git(&live.bare(), &["rev-list", "--parents", "-n", "1", &merged]);
    assert_eq!(parents, format!("{merged} {before} {head}"));
    assert_eq!(git(&live.bare(), &["show", "main:hello.txt"]), "hello");
    let held = live.get("/forge/repos/album/branches").await;
    let tips: Vec<(&str, &str)> = held["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["name"].as_str().unwrap(), b["head"].as_str().unwrap()))
        .collect();
    assert!(tips.contains(&("main", merged.as_str())), "{held}");

    until("the goal never ended", async || {
        (state_of(&live.store, "goals").await == "done").then_some(())
    })
    .await;
    assert_eq!(state_of(&live.store, "tasks").await, "done");

    let worker: Vec<Request> = live
        .chat_requests()
        .into_iter()
        .filter(|r| session(r) == "worker")
        .collect();
    assert!(
        worker.len() >= 2,
        "the tool call and the final answer: {}",
        worker.len()
    );
    assert!(
        worker.iter().all(|r| r.body["model"] == MODEL_A),
        "the worker asked a model but {MODEL_A}"
    );
    assert!(
        live.worker_calls(run.run).await >= 1,
        "no worker model call is recorded for the run"
    );
}
