//! A run's large files go to the large-file store (lina#1588, build issue 1 of docs/design/storage-by-address.md),
//! through the real `lina-core serve` and the real `lina-runner` against a fake store: a file over 8 MiB goes from the
//! work machine to the store, the forge holds its pointer and the read path hands out a signed address; a work machine
//! fetches one and keeps it (lina#1594); the core's refusals; a core with no store keeps the old way; a runner is never
//! handed an address of the brain's bucket; the core's list and delete of a bucket; and the daily removal pass
//! (lina#1592, build issue 3), which removes what nothing names after 7 days and nothing on a day it could not read
//! every repository. The Desk's large files (lina#1591, build issue 2) go the same way, signed for the app's address,
//! and an opt-in test asks a real store for its CORS answer.

#[expect(
    dead_code,
    reason = "this test uses the stand-in, its scratch folder and the runner only"
)]
mod lina_runner;
use lina_mock_magpie as magpie;
#[expect(
    dead_code,
    reason = "these tests start their core with variables and arguments"
)]
mod server;
mod support;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::CONTENT_LENGTH;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use lina_core::large_files::{Address, Bucket, For, LARGEST, LargeFiles, Object, POINTER_LIMIT};
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind};
use lina_runner::{Scratch, git};
use magpie::Magpie;
use serde_json::{Value, json};
use server::{Core, OWNER_ADDRESS, TOKEN, owner_args};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use uuid::Uuid;

const KEY_ID: &str = "synthetic-key-id";
const SECRET: &str = "synthetic-secret";

/// The objects of the fake store by (bucket, key): the bytes and when they were put.
type Objects = BTreeMap<(String, String), (Vec<u8>, DateTime<Utc>)>;

/// A path-style S3 endpoint inside the test binary that answers as S3 does where the core and the runner depend on it.
/// It does not check signatures: the unit test of the botocore vectors does that.
struct Fake {
    base: String,
    objects: Arc<Mutex<Objects>>,
}

impl Fake {
    async fn start() -> Self {
        let objects = Arc::<Mutex<Objects>>::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .fallback(s3)
            .layer(DefaultBodyLimit::disable())
            .with_state(Arc::clone(&objects));
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { base, objects }
    }

    /// The `--large-files` address of the bucket `files`.
    fn address(&self) -> String {
        format!("{}/files", self.base)
    }

    fn keys(&self, bucket: &str) -> Vec<String> {
        let objects = self.objects.lock().unwrap();
        objects
            .keys()
            .filter(|(at, _)| at == bucket)
            .map(|(_, key)| key.clone())
            .collect()
    }

    fn put(&self, bucket: &str, key: &str, bytes: &[u8]) {
        let now = DateTime::<Utc>::from(SystemTime::now());
        let mut objects = self.objects.lock().unwrap();
        objects.insert((bucket.to_owned(), key.to_owned()), (bytes.to_vec(), now));
    }
}

fn base64_sha256(bytes: &[u8]) -> String {
    STANDARD.encode(Sha256::digest(bytes))
}

async fn s3(
    State(objects): State<Arc<Mutex<Objects>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let query: HashMap<String, String> = uri
        .query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let path = uri.path().trim_start_matches('/');
    let (bucket, key) = match path.split_once('/') {
        Some((bucket, key)) => (bucket.to_owned(), Some(key.to_owned())),
        None => (path.to_owned(), None),
    };
    let mut objects = objects.lock().unwrap();
    let Some(key) = key else {
        return match (method, query.get("list-type").map(String::as_str)) {
            (Method::GET, Some("2")) => list(&objects, &bucket, &query).into_response(),
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        };
    };
    let id = (bucket, key);
    match method {
        Method::PUT => {
            if !headers.contains_key(CONTENT_LENGTH) {
                return StatusCode::LENGTH_REQUIRED.into_response();
            }
            let sent = headers
                .get("x-amz-checksum-sha256")
                .and_then(|value| value.to_str().ok());
            let signed = query
                .get("X-Amz-SignedHeaders")
                .is_some_and(|names| names.split(';').any(|name| name == "x-amz-checksum-sha256"));
            if !signed || sent != Some(base64_sha256(&body).as_str()) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let now = DateTime::<Utc>::from(SystemTime::now());
            objects.insert(id, (body.to_vec(), now));
            StatusCode::OK.into_response()
        }
        Method::HEAD => match objects.get(&id) {
            None => StatusCode::NOT_FOUND.into_response(),
            Some((bytes, _)) => {
                let mut answer = HeaderMap::new();
                answer.insert(CONTENT_LENGTH, bytes.len().into());
                let mode = headers
                    .get("x-amz-checksum-mode")
                    .is_some_and(|mode| mode == "ENABLED");
                if mode {
                    let checksum = base64_sha256(bytes).parse().unwrap();
                    answer.insert("x-amz-checksum-sha256", checksum);
                }
                (StatusCode::OK, answer).into_response()
            }
        },
        Method::GET => match objects.get(&id) {
            None => StatusCode::NOT_FOUND.into_response(),
            Some((bytes, _)) => bytes.clone().into_response(),
        },
        Method::DELETE => {
            objects.remove(&id);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

/// ListObjectsV2, two keys to a page; the continuation token names the last key of the page before.
fn list(objects: &Objects, bucket: &str, query: &HashMap<String, String>) -> String {
    let token = query.get("continuation-token");
    let after = token.map(|token| token.strip_prefix("after/").unwrap());
    let found: Vec<_> = objects
        .iter()
        .filter(|((at, key), _)| at == bucket && after.is_none_or(|after| key.as_str() > after))
        .collect();
    let page = &found[..found.len().min(2)];
    let truncated = found.len() > page.len();
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult \
         xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>{bucket}</Name><Prefix></Prefix>\
         <KeyCount>{}</KeyCount><MaxKeys>2</MaxKeys><IsTruncated>{truncated}</IsTruncated>",
        page.len()
    );
    if let Some(token) = token {
        xml.push_str(&format!("<ContinuationToken>{token}</ContinuationToken>"));
    }
    if truncated {
        let ((_, last), _) = page.last().unwrap();
        xml.push_str(&format!(
            "<NextContinuationToken>after/{last}</NextContinuationToken>"
        ));
    }
    for ((_, key), (bytes, put)) in page {
        xml.push_str(&format!(
            "<Contents><Key>{key}</Key><LastModified>{}</LastModified><ETag>&quot;e&quot;</ETag>\
             <Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
            put.format("%Y-%m-%dT%H:%M:%S%.3fZ"),
            bytes.len()
        ));
    }
    xml.push_str("</ListBucketResult>");
    xml
}

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A store with alpha.
async fn store(name: &str) -> (support::Database, Store, Magpie) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store, Magpie::start(Vec::new()))
}

/// An open goal of alpha with no area, with one task of another kind than code and its queued run of the brief.
async fn queued_task(store: &Store, brief: &str) -> (GoalId, TaskId, RunId) {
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
        let goal = work::goal_open(
            transaction,
            &owner,
            conversation,
            "film",
            "do it",
            None,
            None,
        )
        .await?;
        let task = NewTask {
            title: "film".to_owned(),
            purpose: "film".to_owned(),
            done_when: "it is filmed".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: brief.to_owned(),
            skills: Vec::new(),
            tool: None,
            after: Vec::new(),
            needs: Default::default(),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief,
            started_by: StartedBy::Plan,
            tool: None,
        };
        let run = work::run_queue(transaction, task, new).await?.unwrap();
        Ok((goal, task, run))
    })
    .await
}

/// A joined machine's token.
async fn machine(store: &Store, name: &str) -> String {
    let token = format!("synthetic-token-{name}");
    shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        work::machine_invite(transaction, name, &keeper, name, Duration::from_secs(600)).await?;
        work::machine_join(transaction, name, &token).await
    })
    .await
    .unwrap();
    token
}

/// A core with the fake store and its credentials, and these arguments.
fn with_store(database: &support::Database, magpie: &Magpie, fake: &Fake, args: &[&str]) -> Core {
    let address = fake.address();
    let args = [&["--large-files", address.as_str()], args].concat();
    let vars = [
        ("LINA_LARGE_FILES_KEY_ID", KEY_ID),
        ("LINA_LARGE_FILES_SECRET", SECRET),
    ];
    Core::launch(database, magpie, &vars, &args)
}

/// One machine's scripted calls to the core's runner paths.
struct Machine {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl Machine {
    fn of(core: &Core, token: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base: format!("{}/api/lina/runner", lina_runner::base(core)),
            token,
        }
    }

    /// The (run, claim) a poll hands this machine.
    async fn take(&self) -> (String, String) {
        let response = self
            .client
            .post(format!("{}/poll", self.base))
            .bearer_auth(&self.token)
            .json(&json!({
                "room": 1,
                "tools": ["claude"],
                "claims": [],
                "facts": {"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "slots": 1, "steady": true, "fast_link": true},
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let answer: Value = response.json().await.unwrap();
        let given = &answer["run"];
        (
            given["run"].as_str().unwrap().to_owned(),
            given["claim"].as_str().unwrap().to_owned(),
        )
    }

    async fn ask(
        &self,
        run: &str,
        claim: &str,
        name: &str,
        sha256: &str,
        size: u64,
    ) -> reqwest::Response {
        self.client
            .post(format!("{}/runs/{run}/large-artifacts/{name}", self.base))
            .bearer_auth(&self.token)
            .header("x-lina-claim", claim)
            .json(&json!({"sha256": sha256, "size": size}))
            .send()
            .await
            .unwrap()
    }

    /// The PUT of a run's file through the core.
    async fn send(&self, run: &str, claim: &str, name: &str, body: Vec<u8>) -> reqwest::Response {
        self.client
            .put(format!("{}/runs/{run}/artifacts/{name}", self.base))
            .bearer_auth(&self.token)
            .header("x-lina-claim", claim)
            .header("x-lina-sha256", hex(&Sha256::digest(&body)))
            .body(body)
            .send()
            .await
            .unwrap()
    }

    async fn download(&self, sha256: &str) -> reqwest::Response {
        self.client
            .get(format!("{}/large-files/{sha256}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
    }
}

/// The answer is a refusal in the contract's `Error` shape with this status and code.
async fn refused(response: reqwest::Response, status: StatusCode, code: &str) {
    assert_eq!(response.status(), status);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], code, "{body}");
    assert!(body["error"]["message"].is_string(), "{body}");
}

/// What `probe` finds, once it finds something.
async fn eventually<T>(mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(Instant::now() < deadline, "not found in time");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The size of every file under `folder`, at any depth.
fn sizes(folder: &Path) -> Vec<u64> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.unwrap().path())
        .flat_map(|path| {
            if path.is_dir() {
                sizes(&path)
            } else {
                vec![fs::metadata(&path).unwrap().len()]
            }
        })
        .collect()
}

/// A write of the app's from the owner's phone, which the gate lets through.
fn desk_write(core: &Core, method: Method, path: &str) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .request(
            method,
            format!("{}/api/lina{path}", lina_runner::base(core)),
        )
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
}

/// `GET /api/lina<path>` with the app's token; it must be 200.
async fn desk_read(core: &Core, path: &str) -> reqwest::Response {
    let response = reqwest::Client::new()
        .get(format!("{}/api/lina{path}", lina_runner::base(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    response
}

/// The status of the PUT of `body` to the signed upload `answer`, with exactly its headers.
async fn put_signed(answer: &Value, body: &[u8]) -> StatusCode {
    let mut request = reqwest::Client::new()
        .put(answer["url"].as_str().unwrap())
        .body(body.to_vec());
    for (header, value) in answer["headers"].as_object().unwrap() {
        request = request.header(header, value.as_str().unwrap());
    }
    request.send().await.unwrap().status()
}

/// A little over the pointer limit.
const BIG_SIZE: u64 = POINTER_LIMIT + 100;

/// Writes a file a little over 8 MiB and a small one, and a RESULT.md that names both.
const BIG_AND_SMALL: &str = "yes lina | head -c 8388708 > big.mp4; echo notes > notes.md
printf 'result: done\\nstands: It is filmed.\\nnext: Watch the film.\\nartifacts: big.mp4, notes.md\\n\\nSee the files.\\n' > RESULT.md
";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runs_file_over_8_mib_goes_to_the_store_and_the_forge_holds_its_pointer() {
    let (database, store, magpie) = store("large_files_run").await;
    let scratch = Scratch::new("large-files");
    let forge = scratch.0.join("forge");
    fs::create_dir_all(&forge).unwrap();
    git(&forge, &["init", "--quiet", "--bare", "inbox.git"]);
    let forge_url = format!("file://{}/{{repo}}.git", forge.display());
    let (goal, task, run) = queued_task(&store, BIG_AND_SMALL).await;
    let token = machine(&store, "filmer").await;
    let fake = Fake::start().await;
    let core = with_store(&database, &magpie, &fake, &["--forge", &forge_url]);
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    eventually(async || {
        let state: String = shared(&store, async |transaction| {
            Ok(transaction
                .query_one("SELECT state FROM work.runs WHERE run_id = $1", &[&run.0])
                .await?
                .get(0))
        })
        .await;
        (state == "proven").then_some(())
    })
    .await;
    let work = scratch.0.join(format!("machine/tasks/{}/work", task.0));
    let big = fs::read(work.join("big.mp4")).unwrap();
    let small = fs::read(work.join("notes.md")).unwrap();
    assert_eq!(big.len() as u64, BIG_SIZE);
    let big_hex = hex(&Sha256::digest(&big));

    assert_eq!(fake.keys("files"), std::slice::from_ref(&big_hex));
    assert!(!sizes(&core.home.join("artifacts")).contains(&BIG_SIZE));
    let row = async |name: &str| {
        shared(&store, async |transaction| {
            work::artifact(transaction, run, name).await
        })
        .await
        .unwrap()
    };
    let big_row = row("big.mp4").await;
    assert_eq!(
        (big_row.sha256, big_row.bytes, big_row.large),
        (Sha256::digest(&big).to_vec(), BIG_SIZE.cast_signed(), true)
    );
    assert!(!row("notes.md").await.large);

    // The commit pass writes the pointer in the big file's place.
    eventually(async || {
        let big = row("big.mp4").await.commit;
        let small = row("notes.md").await.commit;
        (big.is_some() && small.is_some()).then_some(())
    })
    .await;
    let inbox = forge.join("inbox.git");
    let shown = |name: &str| {
        let output = std::process::Command::new("git")
            .current_dir(&inbox)
            .args(["show", &format!("HEAD:{}/{name}", goal.0)])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    assert_eq!(
        shown("big.mp4"),
        format!("lina-large-file 1\nsha256 {big_hex}\nsize {BIG_SIZE}\n").into_bytes()
    );
    assert_eq!(shown("notes.md"), small);

    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/lina/runs/{}/artifacts/big.mp4",
            lina_runner::base(&core),
            run.0
        ))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/vnd.lina.large-file+json"
    );
    let answer: Value = response.json().await.unwrap();
    let mut fields: Vec<&str> = answer
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(fields, ["expires_at", "sha256", "size", "url"]);
    assert_eq!(
        (answer["sha256"].as_str(), answer["size"].as_u64()),
        (Some(big_hex.as_str()), Some(BIG_SIZE))
    );
    assert!(answer["expires_at"].is_i64());
    let fetched = reqwest::get(answer["url"].as_str().unwrap()).await.unwrap();
    assert_eq!(fetched.status(), StatusCode::OK);
    assert_eq!(fetched.bytes().await.unwrap().to_vec(), big);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_file_is_fetched_once_for_the_machine_and_linked_read_only_into_work_large() {
    let (database, store, magpie) = store("large_files_fetch").await;
    let scratch = Scratch::new("large-files-fetch");
    let film: Vec<u8> = (0..300_000_u32).map(|at| (at % 251) as u8).collect();
    let sha256 = hex(&Sha256::digest(&film));
    let fake = Fake::start().await;
    fake.put("files", &sha256, &film);
    let runner = env!("CARGO_BIN_EXE_lina-runner");
    // Run from a folder under work/, as a tool may be anywhere inside it.
    let brief = |before: &str, target: &str| {
        format!(
            "{before}mkdir -p sub && cd sub
if '{runner}' fetch {target} 2> ../said; then said=fetched; else said=$(cat ../said); fi
printf 'result: done\\nstands: It is fetched.\\nnext: none\\n\\n%s\\n' \"$said\" > ../RESULT.md
"
        )
    };
    let (_, by_hash, _) = queued_task(&store, &brief("", &sha256)).await;
    let token = machine(&store, "fetcher").await;
    let core = with_store(&database, &magpie, &fake, &[]);
    let bin = lina_runner::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = lina_runner::Runner::start(&folder, &core, &token, 1, &bin, &[]);
    // The report in RESULT.md, once the tool wrote all of it.
    let outcome = async |task: TaskId| {
        let result = folder.join(format!("tasks/{}/work/RESULT.md", task.0));
        eventually(async || {
            fs::read_to_string(&result)
                .ok()
                .filter(|result| result.lines().count() >= 5)
        })
        .await
    };
    // The link under the task's work/large/ is the machine's one copy.
    let kept = |task: TaskId, under: &str| {
        let copy = fs::canonicalize(&folder)
            .unwrap()
            .join("files")
            .join(&sha256);
        let link = folder.join(format!("tasks/{}/work/large/{under}", task.0));
        assert_eq!(fs::read_link(link).unwrap(), copy);
        assert_eq!(fs::read(&copy).unwrap(), film);
        assert_eq!(
            fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
            0o444
        );
    };

    let said = outcome(by_hash).await;
    assert!(said.ends_with("\nfetched\n"), "{said}");
    kept(by_hash, &sha256);
    let given = fs::read_to_string(folder.join(format!("tasks/{}/brief.md", by_hash.0))).unwrap();
    assert!(given.contains(" fetch --disk 50 "), "{given}");

    // The store holds nothing now, so the second task can only reuse the copy. It names it by a pointer.
    fake.objects.lock().unwrap().clear();
    let pointer = format!(
        "mkdir clips; printf 'lina-large-file 1\\nsha256 {sha256}\\nsize {}\\n' > clips/film.mp4\n",
        film.len()
    );
    let (_, by_pointer, _) = queued_task(&store, &brief(&pointer, "../clips/film.mp4")).await;
    let said = outcome(by_pointer).await;
    assert!(said.ends_with("\nfetched\n"), "{said}");
    kept(by_pointer, "clips/film.mp4");
}

#[tokio::test]
async fn the_core_refuses_what_is_not_a_large_file_and_records_one_only_once_the_store_holds_it() {
    let (database, store, magpie) = store("large_files_refusals").await;
    queued_task(&store, "sleep 20").await;
    let token = machine(&store, "scripted").await;
    let fake = Fake::start().await;
    let core = with_store(&database, &magpie, &fake, &[]);
    let machine = Machine::of(&core, token);
    let (run, claim) = machine.take().await;
    let bytes: Vec<u8> = (0..=BIG_SIZE).map(|at| (at % 251) as u8).collect();
    let size = bytes.len() as u64;
    let sha256 = hex(&Sha256::digest(&bytes));
    let name = "film.mp4";

    let at_limit = machine
        .ask(&run, &claim, name, &sha256, POINTER_LIMIT)
        .await;
    refused(at_limit, StatusCode::UNPROCESSABLE_ENTITY, "small_file").await;
    let over = machine.ask(&run, &claim, name, &sha256, LARGEST + 1).await;
    refused(over, StatusCode::PAYLOAD_TOO_LARGE, "too_large").await;
    let other = Uuid::new_v4().to_string();
    let stale = machine.ask(&run, &other, name, &sha256, size).await;
    refused(stale, StatusCode::CONFLICT, "stale_claim").await;
    // A caller with no machine token is refused before its body is read, so a body that is not JSON is not why.
    let anyone = machine
        .client
        .post(format!(
            "{}/runs/{run}/large-artifacts/{name}",
            machine.base
        ))
        .body("not json")
        .send()
        .await
        .unwrap();
    refused(anyone, StatusCode::UNAUTHORIZED, "unauthorized").await;

    let upload = async || {
        let response = machine.ask(&run, &claim, name, &sha256, size).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let answer: Value = response.json().await.unwrap();
        assert!(answer["expires_at"].is_i64(), "{answer}");
        answer
    };
    let first = upload().await;
    let mut wrong = bytes.clone();
    wrong[0] ^= 1;
    assert_eq!(put_signed(&first, &wrong).await, StatusCode::BAD_REQUEST);
    assert!(fake.keys("files").is_empty());
    let again = upload().await;
    assert_eq!(put_signed(&again, &bytes).await, StatusCode::OK);
    let recorded = machine.ask(&run, &claim, name, &sha256, size).await;
    assert_eq!(recorded.status(), StatusCode::NO_CONTENT);

    let pointer = format!("lina-large-file 1\nsha256 {sha256}\nsize {size}\n");
    let as_file = machine
        .send(&run, &claim, "fake.mp4", pointer.into_bytes())
        .await;
    refused(as_file, StatusCode::UNPROCESSABLE_ENTITY, "pointer_as_file").await;
    let one_over = vec![b'x'; POINTER_LIMIT as usize + 1];
    let through_core = machine.send(&run, &claim, "big.bin", one_over).await;
    refused(through_core, StatusCode::PAYLOAD_TOO_LARGE, "large_file").await;
}

#[tokio::test]
async fn a_core_with_no_store_takes_a_file_over_8_mib_as_before_and_one_without_its_key_does_not_start()
 {
    let (database, store, magpie) = store("large_files_off").await;
    queued_task(&store, "sleep 20").await;
    let token = machine(&store, "plain").await;
    let scratch = Scratch::new("large-files-off");
    git(&scratch.0, &["init", "--quiet", "--bare", "inbox.git"]);
    let forge_url = format!("file://{}/{{repo}}.git", scratch.0.display());
    let mut args = vec!["--forge".to_owned(), forge_url];
    args.extend(owner_args(&scratch.0));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::launch(&database, &magpie, &[], &args);
    let line = "lina-core: no --large-files: a file of up to 64 MiB goes through the core into git, as before";
    eventually(async || core.stderr().iter().any(|said| said == line).then_some(())).await;
    let machine = Machine::of(&core, token);
    let (run, claim) = machine.take().await;
    let sha256 = hex(&Sha256::digest(b"anything"));

    let ask = machine
        .ask(&run, &claim, "film.mp4", &sha256, BIG_SIZE)
        .await;
    refused(ask, StatusCode::SERVICE_UNAVAILABLE, "large_files_off").await;
    let download = machine.download(&sha256).await;
    refused(download, StatusCode::SERVICE_UNAVAILABLE, "large_files_off").await;
    let big = vec![b'x'; BIG_SIZE as usize];
    let sent = machine.send(&run, &claim, "big.bin", big.clone()).await;
    assert_eq!(sent.status(), StatusCode::NO_CONTENT);

    let ask = desk_write(
        &core,
        Method::POST,
        "/desk/large-file?repo=inbox&path=talk.mp4",
    )
    .json(&json!({"sha256": sha256, "size": BIG_SIZE}))
    .send()
    .await
    .unwrap();
    refused(ask, StatusCode::SERVICE_UNAVAILABLE, "large_files_off").await;
    let saved = desk_write(&core, Method::PUT, "/desk/file?repo=inbox&path=big.bin")
        .body(big)
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);

    let output = server::command(&database, &magpie)
        .args(["--large-files", "http://127.0.0.1:9/files"])
        .env_remove("LINA_LARGE_FILES_KEY_ID")
        .env_remove("LINA_LARGE_FILES_SECRET")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(
        said.lines()
            .any(|line| line == "lina-core: LINA_LARGE_FILES_KEY_ID must be set"),
        "{said}"
    );
}

#[tokio::test]
async fn a_desk_file_over_8_mib_goes_to_the_store_and_the_forge_holds_its_pointer() {
    let (database, _, magpie) = store("large_files_desk").await;
    let scratch = Scratch::new("large-files-desk");
    for repo in ["inbox.git", "brain.git"] {
        git(&scratch.0, &["init", "--quiet", "--bare", repo]);
        git(
            &scratch.0.join(repo),
            &["config", "uploadpack.allowFilter", "true"],
        );
    }
    let forge_url = format!("file://{}/{{repo}}.git", scratch.0.display());
    let fake = Fake::start().await;
    // The same fake under another host name, as the app reaches it.
    let app_base = fake.base.replace("127.0.0.1", "localhost");
    let app_address = format!("{app_base}/files");
    let mut args = vec![
        "--forge".to_owned(),
        forge_url,
        "--large-files-app".to_owned(),
        app_address,
    ];
    args.extend(owner_args(&scratch.0));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = with_store(&database, &magpie, &fake, &args);

    let bytes: Vec<u8> = (0..9 * 1024 * 1024).map(|at| (at % 251) as u8).collect();
    let size = bytes.len() as u64;
    let sha256 = hex(&Sha256::digest(&bytes));
    let path = "media/talk.mp4";
    let ask = async |repo: &str, size: u64| {
        let to = format!("/desk/large-file?repo={repo}&path={path}");
        desk_write(&core, Method::POST, &to)
            .json(&json!({"sha256": sha256, "size": size}))
            .send()
            .await
            .unwrap()
    };
    let at_limit = ask("inbox", POINTER_LIMIT).await;
    refused(at_limit, StatusCode::UNPROCESSABLE_ENTITY, "small_file").await;

    let pointer = format!("lina-large-file 1\nsha256 {sha256}\nsize {size}\n");
    for (repo, bucket) in [("inbox", "files"), ("brain", "files-brain")] {
        // The brain's own bucket does not hold what the inbox's upload put in the other.
        let first = ask(repo, size).await;
        assert_eq!(first.status(), StatusCode::ACCEPTED, "{repo}");
        let upload: Value = first.json().await.unwrap();
        let signed = format!("{app_base}/{bucket}/{sha256}?");
        let url = upload["url"].as_str().unwrap();
        assert!(url.starts_with(&signed), "{url}");
        assert_eq!(
            upload["headers"],
            json!({"content-type": "video/mp4", "x-amz-checksum-sha256": base64_sha256(&bytes)})
        );
        assert!(upload["expires_at"].is_i64(), "{upload}");
        assert_eq!(put_signed(&upload, &bytes).await, StatusCode::OK);
        assert_eq!(fake.keys(bucket), std::slice::from_ref(&sha256));

        let saved = ask(repo, size).await;
        assert_eq!(saved.status(), StatusCode::OK, "{repo}");
        let saved: Value = saved.json().await.unwrap();
        let bare = scratch.0.join(format!("{repo}.git"));
        let head = git(&bare, &["rev-parse", "HEAD"]);
        assert_eq!(saved, json!({"commit": head}));
        // `git` trims what it reads, and the pointer's last newline counts.
        let held = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["show", &format!("HEAD:{path}")])
            .output()
            .unwrap();
        assert_eq!(held.stdout, pointer.as_bytes());

        let read = desk_read(&core, &format!("/desk/file?repo={repo}&path={path}")).await;
        assert_eq!(
            read.headers()["content-type"],
            "application/vnd.lina.large-file+json"
        );
        let answer: Value = read.json().await.unwrap();
        let url = answer["url"].as_str().unwrap();
        assert!(url.starts_with(&signed), "{url}");
        assert!(answer["expires_at"].is_i64(), "{answer}");
        assert_eq!(
            answer,
            json!({"sha256": sha256, "size": size, "url": url, "expires_at": answer["expires_at"]})
        );
        assert_eq!(
            reqwest::get(url).await.unwrap().bytes().await.unwrap(),
            bytes
        );
    }

    // The search matches the large file's name and none of its pointer's lines, and still reads a short file's.
    let note = desk_write(&core, Method::PUT, "/desk/file?repo=inbox&path=note.txt")
        .body("check the sha256\n")
        .send()
        .await
        .unwrap();
    assert_eq!(note.status(), StatusCode::OK);
    let search = async |q: &str| {
        let found = desk_read(&core, &format!("/desk/search?q={q}")).await;
        found.json::<Value>().await.unwrap()["hits"].clone()
    };
    let by_name = |repo: &str| json!({"repo": repo, "path": path, "line": null, "text": null});
    assert_eq!(
        search("talk").await,
        json!([by_name("inbox"), by_name("brain")])
    );
    assert_eq!(search("lina-large-file").await, json!([]));
    assert_eq!(
        search("sha256").await,
        json!([{"repo": "inbox", "path": "note.txt", "line": 1, "text": "check the sha256"}])
    );

    let through_core = desk_write(
        &core,
        Method::PUT,
        &format!("/desk/file?repo=inbox&path={path}"),
    )
    .body(bytes.clone())
    .send()
    .await
    .unwrap();
    refused(through_core, StatusCode::PAYLOAD_TOO_LARGE, "large_file").await;
}

#[tokio::test]
async fn a_brain_pointer_is_refused_on_a_runners_download_path() {
    let (database, store, magpie) = store("large_files_brain").await;
    let token = machine(&store, "reader").await;
    let fake = Fake::start().await;
    let core = with_store(&database, &magpie, &fake, &[]);
    let machine = Machine::of(&core, token);
    let brain = b"a page of the brain";
    let brain_hex = hex(&Sha256::digest(brain));
    fake.put("files-brain", &brain_hex, brain);
    let film = b"a film";
    let film_hex = hex(&Sha256::digest(film));
    fake.put("files", &film_hex, film);

    let fetch = async |sha256: &str| {
        let response = machine.download(sha256).await;
        assert_eq!(response.status(), StatusCode::OK);
        let answer: Value = response.json().await.unwrap();
        let url = answer["url"].as_str().unwrap().to_owned();
        let path = reqwest::Url::parse(&url).unwrap().path().to_owned();
        assert_eq!(path, format!("/files/{sha256}"));
        assert!(!url.contains("files-brain"), "{url}");
        reqwest::get(url).await.unwrap()
    };
    assert_eq!(fetch(&brain_hex).await.status(), StatusCode::NOT_FOUND);
    let fetched = fetch(&film_hex).await;
    assert_eq!(fetched.status(), StatusCode::OK);
    assert_eq!(fetched.bytes().await.unwrap().to_vec(), film);
}

#[tokio::test]
async fn the_core_lists_a_bucket_across_its_pages_and_deletes_an_object() {
    let fake = Fake::start().await;
    let address = Address::parse(&fake.address()).unwrap();
    let large_files = LargeFiles::new(
        address,
        None,
        "us-east-1",
        KEY_ID.to_owned(),
        SECRET.to_owned(),
    );
    for size in 1..=5 {
        let bytes = vec![b'a'; size * 10];
        let sha256 = lina_core::large_files::Sha256(Sha256::digest(&bytes).into());
        let upload = large_files.upload(
            For::Machine,
            Bucket::Files,
            &sha256,
            "application/octet-stream",
        );
        let mut request = reqwest::Client::new().put(upload.url).body(bytes);
        for (header, value) in upload.headers {
            request = request.header(header, value);
        }
        assert_eq!(request.send().await.unwrap().status(), StatusCode::OK);
    }
    let held = || {
        let objects = fake.objects.lock().unwrap();
        objects
            .iter()
            .map(|((_, key), (bytes, put))| Object {
                key: key.clone(),
                size: bytes.len() as u64,
                modified: put.timestamp(),
            })
            .collect::<Vec<_>>()
    };
    let listed = large_files.list(Bucket::Files).await.unwrap();
    assert_eq!(listed.len(), 5);
    assert_eq!(listed, held());

    let gone = listed[2].key.clone();
    large_files.delete(Bucket::Files, &gone).await.unwrap();
    let listed = large_files.list(Bucket::Files).await.unwrap();
    assert_eq!(listed.len(), 4);
    assert!(listed.iter().all(|object| object.key != gone));
    assert_eq!(listed, held());
}

const DAY: i64 = 24 * 3600;

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .cast_signed()
}

impl Fake {
    /// An object of these bytes, under their sha256, put `days` ago; its key.
    fn put_ago(&self, bucket: &str, bytes: &[u8], days: i64) -> String {
        let key = hex(&Sha256::digest(bytes));
        let at = DateTime::from_timestamp(unix_now() - days * DAY, 0).unwrap();
        let mut objects = self.objects.lock().unwrap();
        objects.insert((bucket.to_owned(), key.clone()), (bytes.to_vec(), at));
        key
    }
}

/// A run's large file `bytes` in a row with no commit; then the run is `state`, reached `days` ago.
async fn large_row(store: &Store, run: RunId, bytes: &[u8], state: &str, days: i64) {
    let sha256 = Sha256::digest(bytes).to_vec();
    shared(store, async |transaction| {
        transaction
            .execute(
                "INSERT INTO work.artifacts (run_id, name, sha256, bytes, large) VALUES ($1, 'film.mp4', $2, $3, true)",
                &[&run.0, &sha256, &(bytes.len() as i64)],
            )
            .await?;
        if state != "queued" {
            let sql = format!(
                "UPDATE work.runs SET state = $2, state_at = now() - interval '{days} days' WHERE run_id = $1"
            );
            transaction.execute(&sql, &[&run.0, &state]).await?;
        }
        Ok(())
    })
    .await;
}

/// A file staged for the run, as the PUT stages one.
fn staged(home: &Path, run: RunId) -> std::path::PathBuf {
    let path = lina_core::artifacts::blob(home, run, &Sha256::digest(b"notes"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"notes").unwrap();
    path
}

/// A file at `path`, and its folders up to `top`, last written `days` ago.
fn written_ago(top: &Path, path: &Path, days: i64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"output").unwrap();
    let at = SystemTime::now() - Duration::from_secs((days * DAY).cast_unsigned());
    let mut place = Some(path);
    while let Some(here) = place.filter(|here| here.starts_with(top)) {
        fs::File::open(here).unwrap().set_modified(at).unwrap();
        place = here.parent();
    }
}

/// A bare forge `<name>.git` under `forge`; with `pointer`, a commit that holds it and a later one that removes it.
fn repo(forge: &Path, name: &str, pointer: Option<&[u8]>) {
    git(
        forge,
        &["init", "--quiet", "--bare", &format!("{name}.git")],
    );
    let Some(pointer) = pointer else {
        return;
    };
    let work = forge.join(format!("{name}-work"));
    git(
        forge,
        &[
            "clone",
            "--quiet",
            &format!("{name}.git"),
            &work.display().to_string(),
        ],
    );
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    fs::write(work.join("film.mp4"), pointer).unwrap();
    git(&work, &["add", "film.mp4"]);
    git(
        &work,
        &[&id[..], &["commit", "--quiet", "-m", "film"]].concat(),
    );
    git(&work, &["rm", "--quiet", "film.mp4"]);
    git(
        &work,
        &[&id[..], &["commit", "--quiet", "-m", "gone"]].concat(),
    );
    git(&work, &["push", "--quiet", "origin", "HEAD"]);
}

fn pointer(bytes: &[u8]) -> Vec<u8> {
    format!(
        "lina-large-file 1\nsha256 {}\nsize {}\n",
        hex(&Sha256::digest(bytes)),
        bytes.len()
    )
    .into_bytes()
}

fn client(fake: &Fake) -> LargeFiles {
    let address = Address::parse(&fake.address()).unwrap();
    LargeFiles::new(
        address,
        None,
        "us-east-1",
        KEY_ID.to_owned(),
        SECRET.to_owned(),
    )
}

#[tokio::test]
async fn the_removal_pass_removes_what_nothing_has_named_for_7_days() {
    let (_database, store, _magpie) = store("removal_named").await;
    let scratch = Scratch::new("removal-named");
    let home = scratch.0.join("home");
    let forge = scratch.0.join("forge");
    fs::create_dir_all(&forge).unwrap();
    repo(&forge, "inbox", Some(&pointer(b"committed")));
    let forge =
        lina_core::forge::Git::new(&format!("file://{}/{{repo}}.git", forge.display()), &home);
    let fake = Fake::start().await;

    let committed = fake.put_ago("files", b"committed", 30);
    let (_, _, live) = queued_task(&store, "film").await;
    let live_key = fake.put_ago("files", b"live", 30);
    large_row(&store, live, b"live", "queued", 0).await;
    let (_, _, lately) = queued_task(&store, "film").await;
    let lately_key = fake.put_ago("files", b"lately", 30);
    large_row(&store, lately, b"lately", "cancelled", 1).await;
    let (_, _, long_ago) = queued_task(&store, "film").await;
    fake.put_ago("files", b"long ago", 30);
    large_row(&store, long_ago, b"long ago", "cancelled", 8).await;
    fake.put_ago("files", b"never recorded", 8);
    let fresh = fake.put_ago("files", b"just uploaded", 0);
    // The forge has no brain repository, so nothing of the brain's bucket is removed.
    let brain = fake.put_ago("files-brain", b"a page", 30);
    let staged_live = staged(&home, live);
    let staged_lately = staged(&home, lately);
    let staged_long_ago = staged(&home, long_ago);
    let old_output = home.join("tool-results/old.txt");
    written_ago(&home, &old_output, 31);
    let new_output = home.join("tool-results/new.txt");
    written_ago(&home, &new_output, 29);
    let old_conversation = home.join("scratch/old");
    written_ago(&home, &old_conversation.join("deep/a.txt"), 31);
    let new_conversation = home.join("scratch/new");
    written_ago(&home, &new_conversation.join("a.txt"), 31);
    written_ago(&home, &new_conversation.join("b.txt"), 1);

    let large_files = client(&fake);
    lina_core::removal::pass(&store, &home, Some(&forge), Some(&large_files), unix_now()).await;

    let mut kept = vec![committed, live_key, lately_key, fresh];
    kept.sort();
    assert_eq!(fake.keys("files"), kept);
    assert_eq!(fake.keys("files-brain"), vec![brain]);
    assert!(staged_live.exists() && staged_lately.exists());
    assert!(!staged_long_ago.parent().unwrap().exists());
    assert!(!old_output.exists() && new_output.exists());
    assert!(!old_conversation.exists() && new_conversation.exists());
}

#[tokio::test]
async fn the_removal_pass_removes_nothing_on_a_day_a_repository_cannot_be_read() {
    let (_database, store, _magpie) = store("removal_closed").await;
    let scratch = Scratch::new("removal-closed");
    let home = scratch.0.join("home");
    let forge_dir = scratch.0.join("forge");
    fs::create_dir_all(&forge_dir).unwrap();
    repo(&forge_dir, "inbox", None);
    let forge = lina_core::forge::Git::new(
        &format!("file://{}/{{repo}}.git", forge_dir.display()),
        &home,
    );
    let fake = Fake::start().await;
    let (goal, _, run) = queued_task(&store, "film").await;
    large_row(&store, run, b"long ago", "cancelled", 8).await;
    // The goal's area names a repository the forge does not have.
    shared(&store, async |transaction| {
        transaction
            .execute(
                "UPDATE work.goals SET area = 'film' WHERE goal_id = $1",
                &[&goal.0],
            )
            .await?;
        Ok(())
    })
    .await;
    let old = fake.put_ago("files", b"long ago", 30);
    let path = staged(&home, run);
    let large_files = client(&fake);

    lina_core::removal::pass(&store, &home, Some(&forge), Some(&large_files), unix_now()).await;
    assert_eq!(fake.keys("files"), vec![old]);
    assert!(path.exists());

    // The next day the area's repository is there, and the pass removes them.
    repo(&forge_dir, "film", None);
    lina_core::removal::pass(&store, &home, Some(&forge), Some(&large_files), unix_now()).await;
    assert!(fake.keys("files").is_empty());
    assert!(!path.exists());
}

/// More pointers than a pipe holds: the read writes their ids to git while it reads their bytes back.
#[tokio::test]
async fn the_forge_reads_a_history_of_many_pointers() {
    const MANY: usize = 20_000;
    let scratch = Scratch::new("removal-many");
    let forge_dir = scratch.0.join("forge");
    fs::create_dir_all(&forge_dir).unwrap();
    repo(&forge_dir, "inbox", None);
    let mut stream = Vec::new();
    for at in 1..=MANY {
        let bytes = pointer(at.to_string().as_bytes());
        stream.extend(format!("blob\nmark :{at}\ndata {}\n", bytes.len()).into_bytes());
        stream.extend(bytes);
        stream.push(b'\n');
    }
    stream.extend(b"commit refs/heads/main\ncommitter t <t@example.com> 0 +0000\ndata 5\nfiles\n");
    for at in 1..=MANY {
        stream.extend(format!("M 100644 :{at} {at}.mp4\n").into_bytes());
    }
    let mut import = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(forge_dir.join("inbox.git"))
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut import.stdin.take().unwrap(), &stream).unwrap();
    assert!(import.wait().unwrap().success());
    let home = scratch.0.join("home");
    let forge = lina_core::forge::Git::new(
        &format!("file://{}/{{repo}}.git", forge_dir.display()),
        &home,
    );

    let read = tokio::time::timeout(Duration::from_secs(60), forge.pointers("inbox")).await;
    assert_eq!(read.expect("the read finished").unwrap().len(), MANY);
}

/// Whether a real store lets the app's page upload and download across origins, which no fake can say. Run it with
/// `LINA_TEST_LARGE_FILES=<url>/<bucket> LINA_TEST_APP_ORIGIN=<origin> [LINA_TEST_LARGE_FILES_APP=<url>/<bucket>]
/// LINA_LARGE_FILES_KEY_ID=.. LINA_LARGE_FILES_SECRET=.. cargo test -p lina-core --features real-large-files
/// --test large_files cors`. Without the feature the test is not built: no lane has such a store.
#[cfg(feature = "real-large-files")]
#[tokio::test]
async fn a_real_stores_cors_answer_lets_the_app_upload_and_download() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"));
    let address = |text: String| Address::parse(&text).expect("<url>/<bucket>");
    let large_files = LargeFiles::new(
        address(var("LINA_TEST_LARGE_FILES")),
        std::env::var("LINA_TEST_LARGE_FILES_APP").ok().map(address),
        "us-east-1",
        var("LINA_LARGE_FILES_KEY_ID"),
        var("LINA_LARGE_FILES_SECRET"),
    );
    let origin = var("LINA_TEST_APP_ORIGIN");
    let bytes = b"a CORS probe of lina-core's tests";
    let sha256 = lina_core::large_files::Sha256(Sha256::digest(bytes).into());
    let upload = large_files.upload(For::App, Bucket::Files, &sha256, "text/plain");
    let client = reqwest::Client::new();
    let allowed = |response: &reqwest::Response| {
        let status = response.status();
        assert!(status.is_success(), "{status}");
        let allow = response.headers().get("access-control-allow-origin");
        let allow = allow.and_then(|value| value.to_str().ok());
        assert!(
            allow == Some(origin.as_str()) || allow == Some("*"),
            "Access-Control-Allow-Origin: {allow:?}"
        );
    };

    let preflight = client
        .request(Method::OPTIONS, upload.url.clone())
        .header("origin", &origin)
        .header("access-control-request-method", "PUT")
        .header(
            "access-control-request-headers",
            "content-type,x-amz-checksum-sha256",
        )
        .send()
        .await
        .unwrap();
    allowed(&preflight);
    let listed = |name: &str| {
        let values = preflight.headers().get_all(name).iter();
        values
            .flat_map(|value| value.to_str().unwrap().split(','))
            .map(|item| item.trim().to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    let covers = |name: &str, wanted: &str| {
        let items = listed(name);
        assert!(
            items.iter().any(|item| item == wanted || item == "*"),
            "{name}: {items:?} does not cover {wanted}"
        );
    };
    covers("access-control-allow-methods", "put");
    covers("access-control-allow-headers", "content-type");
    covers("access-control-allow-headers", "x-amz-checksum-sha256");

    let mut put = client
        .put(upload.url)
        .header("origin", &origin)
        .body(bytes.to_vec());
    for (header, value) in upload.headers {
        put = put.header(header, value);
    }
    allowed(&put.send().await.unwrap());

    let download = large_files.download(For::App, Bucket::Files, &sha256);
    let get = client.get(download.url).header("origin", &origin);
    allowed(&get.send().await.unwrap());
}
