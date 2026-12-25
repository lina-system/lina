//! Every operation of the client contract, each served as the files declare, on the real engine: the rows the core
//! serves with a request that succeeds and one that fails, and the operations named as not served yet.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant, SystemTime},
};

use lina_core::{
    goals::{self, EndedBy, NewRun, NewTask, StartedBy, TaskKind},
    nodes,
    outgoing::{self, NewRisk, Purpose},
    permissions,
    scheduler::{RoutineChange, cron},
    store::{AgentId, Store},
    talk,
};
use reqwest::{Method, RequestBuilder};
use serde_json::{Value, json};
use uuid::Uuid;

use super::desk;
use super::magpie_reads::{models, quotas, usage};
use super::server::{self, Core, KEY, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN};
use super::store::{evidence, report, revisions};
use super::{
    Answer, FILES, Magpie, NO_ITEM, WAIT, arr, ask_a, client, contract, eq, etag_of, get, goal,
    mapv, plan, queue_run, seed, send, seq, setup_store, sh, stream_reply, task, todo, url,
};

#[path = "calendar_coverage.rs"]
mod calendar_coverage;
#[path = "channel_coverage.rs"]
mod channel_coverage;
#[path = "mail_recovery.rs"]
mod mail_recovery;

const NOT_YET: &[(&str, &str, u32)] = &[];
const LENS: &str = "synthetic-token-lens";
const PASSKEY_ORIGIN: &str = "https://lina.example.com";
const PUSH_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";

fn operations() -> BTreeSet<(String, String)> {
    let ms = ["get", "put", "post", "delete", "patch", "head", "options"];
    let mut ops = BTreeSet::new();
    seq! { for (file, _) in FILES { for (path, item) in contract(file)["paths"].as_object().unwrap() { for m in item.as_object().unwrap().keys() { if ms.contains(&m.as_str()) { ops.insert((file.into(), format!("{} {path}", m.to_uppercase()))); } } } } ops }
}

fn first_line(path: &Path) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some((line, _)) = fs::read_to_string(path).unwrap().split_once('\n') {
            return line.to_owned();
        }
        seq! { assert!(Instant::now() < deadline, "lina-core serve wrote no line"); thread::sleep(Duration::from_millis(20)); }
    }
}

#[derive(Default)]
struct Call {
    path: String,
    body: Option<Value>,
    bytes: Option<&'static [u8]>,
    on_newest: bool,
    /// The Desk file whose version (its ETag) the write names; `Some("")` makes a new file.
    read: Option<String>,
    open: bool,
    from: Option<&'static str>,
}
fn to(p: impl Into<String>) -> Call {
    Call {
        path: p.into(),
        ..Default::default()
    }
}
fn with(p: impl Into<String>, b: Value) -> Call {
    Call {
        body: Some(b),
        ..to(p)
    }
}
fn bytes(p: impl Into<String>, b: &'static [u8]) -> Call {
    Call {
        bytes: Some(b),
        ..to(p)
    }
}

impl Call {
    fn on_newest(mut self) -> Self {
        seq! { self.on_newest = true; self }
    }
    fn read_first(mut self, file: impl Into<String>) -> Self {
        seq! { self.read = Some(file.into()); self }
    }
    fn making(self) -> Self {
        self.read_first("")
    }
    fn open(mut self) -> Self {
        seq! { self.open = true; self }
    }
    fn other_device(mut self) -> Self {
        self.from = Some(OTHER_ADDRESS);
        self
    }
    fn req(&self, core: &Core, method: &str) -> RequestBuilder {
        let m = Method::from_bytes(method.as_bytes()).unwrap();
        let r = client()
            .request(m, url(core, &self.path))
            .header("x-forwarded-for", self.from.unwrap_or(OWNER_ADDRESS))
            .header("x-lina-client", "web");
        match (&self.body, self.bytes) {
            (Some(b), _) => r.json(b),
            (None, Some(bs)) => r.body(bs),
            (None, None) => r,
        }
    }
}

struct Row {
    file: &'static str,
    operation: &'static str,
    succeeds: Call,
    fails: Vec<Call>,
}

macro_rules! ops {
    ($($file:literal $op:literal => $ok:expr $(, $err:expr)*;)*) => { vec![$(Row { file: $file, operation: $op, succeeds: $ok, fails: vec![$($err),*] }),*] };
}

async fn oauth_provider(home: &Path) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let provider = axum::Router::new().route(
        "/token",
        axum::routing::post(|| async {
            axum::Json(json!({"access_token":"synthetic-mail-access"}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let mail = json!({
        "url": format!("{base}/mcp"), "auth": "oauth",
        "oauth": {"client_id": "mail", "authorization_endpoint": "https://example.org/login", "token_endpoint": format!("{base}/token"), "revocation_endpoint": format!("{base}/revoke")}
    });
    fs::write(
        home.join("mcp.json"),
        json!({"mcpServers":{"mail":mail}}).to_string(),
    )
    .unwrap();
}

fn put_file(path: PathBuf, bytes: &[u8]) {
    seq! { fs::create_dir_all(path.parent().unwrap()).unwrap(); fs::write(path, bytes).unwrap(); }
}

async fn run_row(core: &Core, row: &Row, answers: &mut Vec<Answer>) {
    let method = row.operation.split_once(' ').unwrap().0;
    let calls = row.fails.iter().map(|call| (false, call));
    for (ok, call) in std::iter::once((true, &row.succeeds)).chain(calls) {
        let mut req = call.req(core, method);
        seq! {
            if !call.open { let refused = send(call.req(core, method)).await; assert_eq!(refused.status, 401, "{} {}", row.operation, call.path); answers.push(refused); req = req.header("x-lina-token", TOKEN); }
            if call.on_newest { let r = send(to("/settings").req(core, "GET").header("x-lina-token", TOKEN)).await; req = req.header("if-match", etag_of(&r)); }
            match call.read.as_deref() { Some("") => req = req.header("if-none-match", "*"), Some(file) => { let r = send(to(file).req(core, "GET").header("x-lina-token", TOKEN)).await; req = req.header("if-match", etag_of(&r)); } None => {} }
        }
        let ans = send(req).await;
        seq! {
            ans.conforms(row.file, row.operation);
            let range = if ok { 200..300 } else { 400..500 }; assert!(range.contains(&ans.status), "{} {}: {} {}", row.operation, call.path, ans.status, ans.body);
            if call.from == Some(OTHER_ADDRESS) { super::assert_err(&ans, 403, "not_owner_device"); }
            if row.operation == "POST /oauth/grants/{grant_id}/revoke" && ok { assert_eq!(ans.json()["revoked"], true); }
            if row.operation == "GET /agents/{agent}/notebook/{id}" && !ok { super::assert_err(&ans, 404, "unknown_notebook_entry"); }
            if row.operation == "GET /goals/items" && ok { let ks: BTreeSet<_> = mapv(arr(&ans.json()["items"]), |i| i["kind"].as_str().unwrap().to_owned()).into_iter().collect(); assert_eq!(ks, BTreeSet::from(["goal", "task", "todo"].map(String::from))); }
            answers.push(ans);
        }
    }
}

/// An owner message that holds one picture, the way the row of a sent picture keeps it.
async fn picture_message(store: &Store, conversation: Uuid, uid: &str) {
    let native = json!({"parts": [
        {"type": "text", "text": "A dot."},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGVsbG8="}},
    ]});
    let q = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
        VALUES ($1, 'agent', 'alpha', $2, $2, 'user', 'agent', 'A dot.', 'x', now(), $3::text::jsonb)";
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            tx.execute(q, &[&uid, &conversation.to_string(), &native.to_string()])
                .await?;
            Ok(())
        })
        .await
        .unwrap();
}

fn capture_new(instance: &str) -> Value {
    json!({"instance": instance, "kind": "stream", "observes": "screen", "device": "laptop", "description": "The text of the screen.", "stall_after_seconds": 300, "enabled": true})
}

async fn notebook_entries(store: &Store) -> (Uuid, Uuid) {
    let q = "INSERT INTO memory.notebook (agent_id, idea, expected) VALUES ($1, 'Warm the pan first', 'sear: even') RETURNING id";
    let mut ids = Vec::new();
    for agent in ["alpha", "beta"] {
        let id = store
            .scoped(&AgentId::new(agent), async |tx| {
                Ok(tx.query_one(q, &[&agent]).await?.get::<_, Uuid>(0))
            })
            .await
            .unwrap();
        ids.push(id);
    }
    (ids[0], ids[1])
}

#[tokio::test]
async fn every_operation_of_the_contract_is_served_as_declared_or_named_as_not_yet() {
    let (database, store) = setup_store("contract").await;
    database.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let (packed, _) = goal(&store, "alpha", "Pack the bags").await;
    let (goal, conv) = goal(&store, "alpha", "Plan the trip").await;
    // A code task the person takes over and hands back (lina#600).
    let fix = NewTask {
        kind: TaskKind::Code {
            repo: "/srv/git/site.git".into(),
            base: None,
        },
        ..task("Fix the site", None)
    };
    let planned = plan(&store, goal, &[task("Book the train", None), fix]).await;
    let (book, fix) = (planned[0], planned[1]);
    let open_todo = todo(&store, "alpha", Some(goal), "Which day suits you?").await;
    let reopen = todo(&store, "alpha", None, "Buy stamps").await;
    let lease = todo(&store, "alpha", None, "Send the signed lease").await;
    evidence(&database, lease.0).await;
    let seat = ask_a(&store, None, "Which seat?", &["Window", "Aisle"], "Aisle").await;
    sh! { store, |tx| goals::todo_wait(tx, seat, SystemTime::now() + Duration::from_secs(600)).await };
    let (garden, _) = seed::goal(&store, "alpha", "Water the plants").await;
    let picture = "msg_picture_000001";
    picture_message(&store, conv, picture).await;
    let (note, foreign_note) = notebook_entries(&store).await;
    let new = serde_json::from_value(capture_new("contract-screen")).unwrap();
    let seen =
        sh! { store, |tx| Ok(lina_core::capture::sources::register(tx, &new).await.unwrap().id) };
    let alpha_skill = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let files = [goals::run_skills::SkillFile {
                path: "SKILL.md".into(),
                content:
                    b"---\nname: transfer-check\ndescription: Transfer test.\n---\nRun step.\n"
                        .to_vec(),
                executable: false,
            }];
            Ok(
                goals::agent_skills::create_skill(tx, "transfer-check", &files, None, "seed")
                    .await
                    .unwrap()
                    .skill_id,
            )
        })
        .await
        .unwrap();
    {
        let (mut owner_client, owner_conn) =
            tokio_postgres::connect(&database.owner_dsn(), tokio_postgres::NoTls)
                .await
                .unwrap();
        tokio::spawn(async move {
            let _ = owner_conn.await;
        });
        lina_core::world::responsibilities::assign(
            &mut owner_client,
            &lina_core::world::responsibilities::SetRequest {
                area: "skill-transfer",
                scope: None,
                label: Some("Skill Transfer"),
                keywords: None,
                agent_id: "beta",
                make_default: Some(true),
            },
        )
        .await
        .unwrap();
    }
    let water = plan(&store, garden, &[task("Water them", None)]).await[0];
    let (site, _) = seed::goal(&store, "alpha", "Show the site").await;
    let serves = plan(&store, site, &[task("Serve it", None)]).await[0];
    seq! {
        todo(&store, "alpha", Some(packed), "Which bag?").await;
        report(&store, "alpha", "rep_000000000001", Some(goal.0), false, &[("Trip", "The plan.", "Take the train.")]).await;
        super::store::picture(&store, "rep_000000000001", 1, b"map").await;
        revisions(&database, &[json!({"worker": {"default_runner": "claude"}})]).await;
    }
    let sha256 = lina_core::artifacts::sha256(b"the notes");
    let (notice, pairing, silent, serving) = sh! { store, |tx|
        let alpha = AgentId::new("alpha");
        assert!(goals::todo_close(tx, reopen, Some(""), EndedBy::Person, None).await?);
        let notice = talk::notice_add(tx, &alpha, talk::Notice::Word("The train leaves at nine."), Some(goal.0)).await?;
        seq! { nodes::machine_invite(tx, "box", &alpha, "code", Duration::from_secs(60)).await?; tx.execute("UPDATE public.nodes SET tools = $1 WHERE name = 'box'", &[&json!({"claude": {},"codex":{}})]).await?; }
        let pairing = permissions::pairing_start(tx, "phone", "ABCDEFGHJK", Duration::from_secs(60)).await?;
        let silent = goals::run_queue(tx, water, NewRun { brief: "water", started_by: StartedBy::Plan, tool: None }).await?.unwrap();
        let shed = nodes::machine_invite(tx, "shed", &alpha, "shed-code", Duration::from_secs(60)).await?.unwrap();
        goals::run_claim(tx, shed, &["codex".to_owned()], &[], Duration::ZERO).await?;
        // A running run whose task asked for a preview, claimed by a node of its own, so a preview can be offered.
        tx.execute("UPDATE goals.tasks SET needs = coalesce(needs, '{}') || jsonb_build_object('own', coalesce(needs->'own', '{}') || '{\"preview\": true}') WHERE task_id = $1", &[&serves.0]).await?;
        goals::run_queue(tx, serves, NewRun { brief: "serve", started_by: StartedBy::Plan, tool: None }).await?.unwrap();
        nodes::machine_invite(tx, "lens", &alpha, "lens-code", Duration::from_secs(60)).await?;
        let lens = nodes::machine_join(tx, "lens-code", LENS).await?.unwrap();
        let serving = goals::run_claim(tx, lens, &["claude".to_owned()], &[], Duration::from_secs(600)).await?.unwrap();
        Ok((notice, pairing, silent, serving))
    };
    let run = queue_run(&store, book, None).await;
    sh! { store, |tx|
        tx.execute("INSERT INTO goals.artifacts (run_id, name, sha256, bytes) VALUES ($1, 'notes.md', $2, 9)", &[&run.0, &sha256.as_slice()]).await?;
        Ok(())
    };
    let earlier = plan(&store, garden, &[task("Water them again", None)]).await[0];
    let (pull, judged) = (Uuid::new_v4(), Uuid::new_v4());
    let tip = "0123456789abcdef0123456789abcdef01234567";
    sh! { store, |tx|
        let (branch, link) = (format!("lina/{}", earlier.0), format!("/forge/pulls/{pull}"));
        tx.execute("INSERT INTO goals.pull_requests (pull_request_id, task_id, repo, branch, base, head) VALUES ($1, $2, 'album', $3, 'main', $4)", &[&pull, &earlier.0, &branch, &tip]).await?;
        tx.execute("INSERT INTO goals.forge_issues (task_id, repo, number) VALUES ($1, 'album', 1)", &[&earlier.0]).await?;
        tx.execute("INSERT INTO goals.area_repos (area) VALUES ('yard')", &[]).await?;
        tx.execute("INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, cause, verified_by, head, pull_request) VALUES ($1, $2, 1, 'water', 'plan', 'rejected', 'required check red: merges', 'core', $3, $4)", &[&judged, &earlier.0, &tip, &link]).await?;
        for (name, passed, detail) in [("pushed", true, None), ("changes", true, None), ("merges", false, Some("conflicts with main"))] {
            tx.execute("INSERT INTO goals.pull_request_checks (run_id, name, pull_request_id, head, passed, detail) VALUES ($1, $2, $3, $4, $5, $6)", &[&judged, &name, &pull, &tip, &passed, &detail]).await?;
        }
        Ok(())
    };
    let (c, p) = (Some("0 0 1 1 *"), Some("Write down what changed."));
    let ch = RoutineChange {
        cron: c,
        zone: Some("UTC"),
        prompt: p,
        check_script: None,
        condition: Some("Stock below 10"),
        on: None,
        ..Default::default()
    };
    let (alpha, now) = (AgentId::new("alpha"), SystemTime::now().into());
    let yearly = cron::set(&store, &alpha, "yearly", ch, now)
        .await
        .unwrap()
        .unwrap();
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("contract-{}", process::id()));
    let home = out.join("home");
    let st_v = json!({"name": "backup", "ok": true, "line": "done", "at": 1, "stale_after": 60});
    seq! {
        fs::create_dir_all(&out).unwrap();
        put_file(home.join("agents/alpha/assets/avatar.png"), b"\x89PNG\r\n\x1a\n a picture"); put_file(home.join("person/avatar.png"), b"\x89PNG\r\n\x1a\n a picture");
        put_file(lina_core::artifacts::blob(&home, run, &sha256), b"the notes"); put_file(home.join("status/backup.json"), st_v.to_string().as_bytes());
    }
    database.lina_core(&["agent", "set", "beta", "--mcp-servers", "mail"]);
    oauth_provider(&home).await;
    let work = std::env::temp_dir().join(format!("lina-contract-undo-{}", Uuid::new_v4()));
    let undone = {
        put_file(work.join("notes.txt"), b"the notes");
        let kept = home.join(permissions::keep::FOLDER);
        let place = permissions::keep::Place {
            workdir: &work,
            home: None,
            scratch: None,
            kept: &kept,
        };
        let handle = permissions::keep::command("rm notes.txt", &place)
            .unwrap()
            .unwrap();
        assert!(!handle.roots[0].git);
        fs::remove_file(work.join("notes.txt")).unwrap();
        let after = permissions::keep::prints(&kept, &handle);
        store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let id = permissions::decision::kept(
                    tx,
                    &AgentId::new("alpha"),
                    conv,
                    "rm notes.txt",
                    &[],
                    &handle,
                    &permissions::decision::CallRef {
                        turn: Uuid::new_v4(),
                        call: "kept-call",
                        tool: "bash",
                        server: None,
                        subagent: false,
                        search: false,
                    },
                )
                .await?
                .id();
                permissions::decision::settle(tx, id, &after).await?;
                Ok(id)
            })
            .await
            .unwrap()
    };
    let (forge, large_files) = (desk::forge(&out), desk::empty_store().await);
    let fence = NewTask {
        kind: TaskKind::Code {
            repo: forge.url.replace("{repo}", "yard"),
            base: None,
        },
        ..task("Fix the fence", None)
    };
    let fence = plan(&store, garden, &[fence]).await[0].0;
    // A view the Desk holds before the core starts, made as an agent's call makes one.
    let view = {
        let git = lina_core::forge::Git::new(&forge.url, &out.join("seed-home"));
        let access = lina_core::views::access::DeskAccess {
            store: &store,
            forge: &git,
        };
        let inbox = lina_core::views::Place {
            repo: "inbox",
            goal: None,
        };
        lina_core::views::make(&git, &access, "alpha", &inbox, &desk::queue())
            .await
            .unwrap()
    };
    let lina_core::views::Shown::Records { version: vbase, .. } = &view.sources["items"] else {
        panic!("the seeded view has no items");
    };
    let vid = view.definition["id"].as_str().unwrap();
    let vedit = |request: &str| json!({"id": vid, "source": "items", "base": vbase, "request_id": request, "change": {"add": {"values": {"title": "Contract draft", "state": "waiting"}}}});
    let (stdout, stderr) = (out.join("stdout"), out.join("stderr"));
    let hi = || stream_reply("Hello.");
    let mut rs = vec![hi(), hi(), usage()];
    rs.extend([models(), models(), hi()]);
    let magpie = Magpie::start(rs);
    magpie.quotas(quotas());
    let mut cmd = server::command(&database, &magpie);
    seq! {
        cmd.args(server::owner_args(&out)).args(["--passkey-origin", PASSKEY_ORIGIN]).args(["--forge", &forge.url, "--hold", "0", "--large-files", &large_files]);
        cmd.env("LINA_LARGE_FILES_KEY_ID", "synthetic-key-id").env("LINA_LARGE_FILES_SECRET", "synthetic-secret");
        cmd.env("LINA_HOME", &home).env("LINA_PUSH_VAPID_PRIVATE_KEY", PUSH_KEY);
        cmd.stdout(File::create(&stdout).unwrap()).stderr(File::create(&stderr).unwrap());
    }
    let core = Core::listening(cmd.spawn().unwrap(), &first_line(&stdout));
    // Seed after startup so talk.recover_turns() does not interrupt these synthetic queued rows.
    let (queued_save, queued_cancel) = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let mut ids = Vec::new();
            for n in [1, 2] {
                let tid = Uuid::new_v4();
                let uid = format!("agent:alpha:{}", tid.simple());
                tx.execute("INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES ($1, 'alpha', $2, 'queued', 'picky', 'medium')", &[&tid, &conv]).await?;
                tx.execute("INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native) VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'agent', '[LINA app]\n\nqueued', 'sha', now(), '{\"input\":{\"client\":\"web\",\"parts\":[{\"type\":\"text\",\"text\":\"queued\"}]}}'::jsonb)", &[&uid, &conv.to_string(), &tid]).await?;
                if n == 2 {
                    tx.execute("INSERT INTO talk.queued_edits (edit_id, agent_id, conversation_id, turn_id, message_uid, state) VALUES ('contract-cancel', 'alpha', $1, $2, $3, 'held')", &[&conv, &tid, &uid]).await?;
                }
                ids.push(uid);
            }
            Ok((ids.remove(0), ids.remove(0)))
        })
        .await
        .unwrap();
    let push_key = get(&core, "GET /push/key", "/push/key").await.json();
    // A notice released now, so the new device is given its push. Nothing listens at the endpoint, so the sender
    // reaches no push service.
    let wake: String = sh! { store, |tx| {
        let now = outgoing::now_utc();
        let risk = NewRisk { agent: "alpha", purpose: Purpose::Answer, item_kind: Some("storage"), item_id: Some("push"), title: "The disk is nearly full", body: "", attention: None, once_key: Some("push") };
        outgoing::record_risk(tx, risk, now).await.unwrap();
        outgoing::dispatch_due(tx, now, "UTC").await?;
        lina_core::push::push_subscribe(tx, "http://127.0.0.1:9/synthetic", &[4; 65], &[7; 16], None, None).await?;
        Ok(tx.query_one("SELECT wake_id FROM public.pushes WHERE tag = 'storage:push'", &[]).await?.get(0))
    } };
    // The node lens waits for its run's preview requests for as long as the rows run, which is what offers it.
    let offering = {
        let (next, claim) = (
            url(&core, &format!("/node/runs/{}/preview/next", serving.run.0)),
            serving.claim.0.to_string(),
        );
        tokio::spawn(async move {
            loop {
                let _ = client()
                    .post(&next)
                    .bearer_auth(LENS)
                    .header("x-lina-claim", &claim)
                    .send()
                    .await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    };
    // The lens node answers each probe it is given, so the probe row's call returns a pass within one poll.
    let probing = {
        let (poll, probes) = (url(&core, "/node/poll"), url(&core, "/node/probes"));
        let body = json!({
            "room": 0, "tools": ["claude"], "claims": [{"run": serving.run.0, "claim": serving.claim.0}],
            "facts": {"os": "linux", "arch": "x86_64", "cpus": 4, "memory": 8192, "slots": 1, "steady": true, "fast_link": true},
        });
        tokio::spawn(async move {
            loop {
                if let Ok(answer) = client()
                    .post(&poll)
                    .bearer_auth(LENS)
                    .json(&body)
                    .send()
                    .await
                    && let Ok(answer) = answer.json::<Value>().await
                    && let Some(probe) = answer["probe"]["probe"].as_str()
                {
                    let report = json!({"passed": true, "reason": null, "elapsed_ms": 1});
                    let _ = client()
                        .post(format!("{probes}/{probe}/end"))
                        .bearer_auth(LENS)
                        .json(&report)
                        .send()
                        .await;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    };
    let listed = serving.run.0.to_string();
    let deadline = Instant::now() + WAIT;
    while !send(
        to("/previews")
            .req(&core, "GET")
            .header("x-lina-token", TOKEN),
    )
    .await
    .text()
    .contains(&listed)
    {
        seq! { assert!(Instant::now() < deadline, "the node's preview was never offered"); tokio::time::sleep(Duration::from_millis(50)).await; }
    }
    let ep = "https://fcm.googleapis.com/fcm/send/synthetic";
    let sub = |u: &str| json!({"endpoint": u, "keys": {"p256dh": push_key["publicKey"], "auth": "AAAAAAAAAAAAAAAAAAAAAA"}});
    let runner = json!({"worker": {"runners": {"codex": {"type": "command", "argv": ["codex"]}}}});
    let sha = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    let (g, p, t, ro, s) = (goal.0, packed.0, open_todo.0, reopen.0, silent.0);
    let (r, n, y, z) = (run.0, notice.0, yearly.0, NO_ITEM);
    let (code, plain, pushed) = (fix.0, book.0, "0123456789abcdef0123456789abcdef01234567");
    let (dp, f1, f2, bus) = (desk::PLAN, &forge.first, &forge.second, b"Take the bus.\n");
    // An allowance names the file the owner's screen showed, so the row sends what the read answered.
    let shown = get(
        &core,
        "GET /desk/access",
        &format!("/desk/access?repo=inbox&path={dp}"),
    )
    .await
    .json();
    let (col, hi) = (
        json!({"color": "#112233"}),
        json!({"parts": [{"type": "text", "text": "Hi."}]}),
    );
    let (tue, area) = (json!({"text": "Tuesday"}), json!({"area": "album"}));
    let shell_body = json!({"agent": "alpha", "title": "Run shell check", "done_when": "notes.md exists and is not empty", "script": "true"});
    let shell_bad = json!({"agent": "nobody", "title": "Run shell check", "done_when": "notes.md exists and is not empty", "script": "true"});
    let shell_seeded = send(
        with("/goals/shell-runs", shell_body.clone())
            .req(&core, "POST")
            .header("x-lina-token", TOKEN),
    )
    .await
    .json();
    let shell_goal = shell_seeded["goal_id"].as_str().unwrap();
    let duty = json!({"agent": "alpha", "title": "Nightly run stays green", "target": "main", "criteria": "The last nightly run passed.", "check": {"file": "nightly"}, "cron": "0 9 * * *", "zone": "UTC"});
    let duty_bad = json!({"agent": "alpha", "title": "Nightly run stays green"});
    let duty_seeded = send(
        with("/goals/duties", duty.clone())
            .req(&core, "POST")
            .header("x-lina-token", TOKEN),
    )
    .await
    .json();
    let d = format!("/goals/duties/{}", duty_seeded["id"].as_str().unwrap());
    let no_duty = format!("/goals/duties/{z}");
    let why = json!({"why": "The project closed."});

    let start = || with("/oauth/flows", json!({"agent":"beta", "route":"mail"}));
    let begin = async || {
        let answer = send(start().req(&core, "POST").header("x-lina-token", TOKEN)).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()
    };
    // An ending whose old access can be tried again: the provider answers the first try with 404.
    let earlier = begin().await;
    let query = format!(
        "state={}&code=sample-code",
        earlier["state"].as_str().unwrap()
    );
    let account = json!({"route": "mail", "account": "default"});
    let mut ended = Value::Null;
    for call in [
        with(
            format!(
                "/oauth/flows/{}/complete",
                earlier["flow_id"].as_str().unwrap()
            ),
            json!({"query": query}),
        ),
        with("/mcp/connections/disconnect", account.clone()),
    ] {
        let answer = send(call.req(&core, "POST").header("x-lina-token", TOKEN)).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        ended = answer.json()["ended"][0]["id"].clone();
    }
    let check = format!("/mcp/ended/{}/check", ended.as_str().unwrap());
    let revoke_ended = format!("/mcp/ended/{}/revoke", ended.as_str().unwrap());
    let flow = begin().await;
    let second = begin().await;
    let path = format!("/oauth/flows/{}", flow["flow_id"].as_str().unwrap());
    let query = format!("state={}&code=sample-code", flow["state"].as_str().unwrap());
    let complete = || with(format!("{path}/complete"), json!({"query":query}));
    let cancel = format!(
        "/oauth/flows/{}/cancel",
        second["flow_id"].as_str().unwrap()
    );
    let revoke = format!(
        "/oauth/grants/{}/revoke",
        flow["grant_id"].as_str().unwrap()
    );

    let start_device = "/nodes/box/codex-device-sign-in";
    let started = send(
        to(start_device)
            .req(&core, "POST")
            .header("x-lina-token", TOKEN),
    )
    .await;
    let sign_in = started.json()["ask"].as_str().unwrap().to_owned();
    let prompt = format!("/nodes/box/sign-in/{sign_in}/prompt");
    let approval_card = Uuid::new_v4();
    let approval_revision =
        permissions::content_version("bash", &json!({"command": "chmod 777 contract-path"}));
    let approval_once = format!("question:{conv}:approval:{approval_revision}");
    let approval_json = json!({
        "action": "world_writable",
        "target": "chmod 777 contract-path",
        "revision": approval_revision,
        "code": "world_writable"
    });
    // Seed the closed card, answer, and grant directly so POST /agents/alpha/talk/stop cannot
    // interrupt an unawaited answer follow-up turn and revoke the grant before /approvals/check.
    let contract_answer_id: i64 = store
        .scoped(&alpha, async |tx| {
            let todo_id = goals::TodoId(approval_card);
            tx.execute(
                "INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, once_key, options, state, shown_at)
                 VALUES ($1, 'alpha', 'world/other-writable permissions', 'Confirm', 'agent', $2, '{approve,reject}', 'open', now())",
                &[&todo_id.0, &approval_once],
            )
            .await?;
            goals::todo_approval(tx, todo_id, permissions::floor::Code::listed("world_writable"), &approval_json).await?;
            assert!(
                goals::todo_close(tx, todo_id, Some("approve"), EndedBy::Person, None).await?
            );
            let evidence = json!({
                "card": todo_id.0,
                "version": approval_revision,
                "by": {"kind": "app", "principal": "owner@example.com", "device": "phone"},
                "method": "button",
                "request_turn": Value::Null,
                "forget": false,
            });
            let answer_id: i64 = tx
                .query_one(
                    "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
                     VALUES ('alpha', $1, 'approval_answer', 'card', 'approve', $2)
                     RETURNING decision_id",
                    &[&conv, &tokio_postgres::types::Json(evidence)],
                )
                .await?
                .get(0);
            tx.execute(
                "INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary, answer_id)
                 VALUES ('alpha', $1, $2, 'world/other-writable permissions', $3)",
                &[&conv, &approval_revision, &answer_id],
            )
            .await?;
            Ok(answer_id)
        })
        .await
        .unwrap();
    let approval_check_ok = json!({
        "card_id": approval_card,
        "answer_id": contract_answer_id,
        "action": "world_writable",
        "target": "chmod 777 contract-path",
        "revision": approval_revision,
        "consume": false
    });
    let approval_check_bad = json!({
        "card_id": approval_card,
        "answer_id": contract_answer_id,
        "action": "world_writable",
        "target": "chmod 777 contract-path",
        "revision": "wrong-revision",
        "consume": false
    });
    let roster = store
        .shared(async |tx| nodes::roster::current(tx).await)
        .await
        .unwrap();
    let roster_base = format!("r{}", roster.rev);
    let mut machines = json!(roster.machines);
    machines
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "phone", "roles": ["user_computer"]}));
    let passkey = permissions::passkey::stand_in::StandIn::new(PASSKEY_ORIGIN);
    let (secret, challenge) = ([7u8; 32], "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc");
    sh! { store, |tx|
        tx.execute("INSERT INTO permissions.passkey_challenges (challenge, purpose, device, expires_at) VALUES ($1, 'register', 'owner@example.com/phone', now() + interval '5 minutes')", &[&secret.as_slice()]).await?;
        Ok(())
    };
    let add = json!({"name": "phone", "created": passkey.create(challenge)});
    let lose = format!("/passkeys/{}/remove", passkey.credential());
    let listed = json!({"agent": "beta", "route": "mail"});
    let followed = async |subject: &str| {
        use lina_core::memory::feed::preferences::{Interval, Names, Subject, follow};
        let (agents, request) = (["alpha".to_owned()], Uuid::new_v4());
        let names = Names::from([("alpha".to_owned(), "alpha".to_owned())]);
        sh! { store, |tx| follow(tx, request, Subject::Topic, subject, &agents, Interval::Default, &names).await }
            .unwrap()
            .follow
            .id
    };
    let (edited, removed) = (followed("Tides").await, followed("Comets").await);
    let (paused, resumed) = (followed("Bridges").await, followed("Lighthouses").await);
    let excluded = {
        use lina_core::memory::feed::preferences::{Signal, Target, signal};
        sh! { store, |tx| signal(tx, Uuid::new_v4(), Signal::Exclude, Target::Topic, "Rumours").await }
            .unwrap()
            .feedback
            .id
    };
    let feed = |fields: Value| {
        let mut body = json!({"request_id": Uuid::new_v4()});
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        body
    };
    let rows = ops! {
        "permissions" "POST /mcp/ended/{id}/check" => to(&check), to(&check).other_device();
        "permissions" "POST /mcp/ended/{id}/revoke" => to(&revoke_ended), to(&revoke_ended).other_device();
        "permissions" "POST /oauth/flows" => start(), start().other_device();
        "permissions" "GET /oauth/flows/{flow_id}" => to(&path), to(&path).other_device();
        "permissions" "POST /oauth/flows/{flow_id}/complete" => complete(), complete().other_device();
        "permissions" "POST /oauth/flows/{flow_id}/cancel" => to(&cancel), to(&cancel).other_device();
        "permissions" "POST /oauth/grants/{grant_id}/revoke" => to(&revoke), to(&revoke).other_device();
        "permissions" "GET /mcp/connections/impact" => to("/mcp/connections/impact?route=mail"), to("/mcp/connections/impact?route=mail").other_device();
        "permissions" "POST /mcp/connections/disconnect" => with("/mcp/connections/disconnect", account.clone()), with("/mcp/connections/disconnect", account).other_device();
        "permissions" "POST /mcp/connections/remove" => with("/mcp/connections/remove", listed.clone()), with("/mcp/connections/remove", listed).other_device();
        "world" "GET /agents" => to("/agents");
        "world" "GET /agents/{agent}" => to("/agents/alpha"), to("/agents/nobody");
        "world" "PATCH /agents/{agent}" => with("/agents/alpha", col.clone()), with("/agents/nobody", col);
        "world" "GET /person/assignments" => to("/person/assignments");
        "world" "PATCH /person/assignments" => with("/person/assignments", json!({"timezone": "UTC"})), with("/person/assignments", json!({"lead": null}));
        "world" "GET /settings/world" => to("/settings/world");
        "world" "PUT /settings/world" => with("/settings/world", json!({"enabled": true})).read_first("/settings/world"), with("/settings/world", json!({"enabled": true}));
        "world" "GET /responsibilities" => to("/responsibilities");
        "world" "PUT /responsibilities" => with("/responsibilities", json!({"area": "accounts", "agent": "alpha", "keywords": ["statement"]})), with("/responsibilities", json!({"area": "", "agent": "alpha"}));
        "world" "DELETE /responsibilities" => to("/responsibilities?area=accounts&agent=alpha"), to("/responsibilities?area=accounts&agent=alpha").other_device();
        "platform" "GET /usage/agents" => to("/usage/agents");
        "platform" "GET /usage/cache-breaks" => to("/usage/cache-breaks?date=2032-01-02"), to("/usage/cache-breaks?date=tomorrow");
        "platform" "GET /usage/world" => to("/usage/world"), to("/usage/world?date=tomorrow");
        "platform" "GET /nodes" => to("/nodes");
        "platform" "GET /machines" => to("/machines");
        "platform" "PUT /machines" => with("/machines", json!({"base": roster_base, "reason": "Synthetic", "machines": machines})), with("/machines", json!({"base": roster_base, "reason": " ", "machines": []}));
        "platform" "GET /machines/history" => to("/machines/history?limit=5"), to("/machines/history?limit=0");
        "platform" "GET /machines/history/{rev}" => to("/machines/history/r1"), to("/machines/history/r999");
        "platform" "PUT /machines/reports/{name}" => with("/machines/reports/phone", json!({"ok": true, "line": "Ready"})), with("/machines/reports/nowhere", json!({"ok": true, "line": "Ready"}));
        "platform" "POST /machines/undo" => with("/machines/undo", json!({"base": format!("r{}", roster.rev + 1), "reason": "Synthetic"})), with("/machines/undo", json!({"base": "r999", "reason": "Synthetic"}));
        "capture" "GET /capture/sources" => to("/capture/sources"), to("/capture/sources").other_device();
        "capture" "POST /capture/sources" => with("/capture/sources", capture_new("contract-import")), with("/capture/sources", capture_new("Not a name"));
        "capture" "PATCH /capture/sources/{id}" => with(format!("/capture/sources/{seen}"), json!({"enabled": true})), with(format!("/capture/sources/{z}"), json!({"enabled": true}));
        "capture" "POST /capture/sources/{id}/originals" => with(format!("/capture/sources/{seen}/originals"), json!({"items": [{"native_event_id": "e1", "text": "A window.", "observed_at": "2026-12-14T11:00:00Z"}]})), with(format!("/capture/sources/{seen}/originals"), json!({"items": [{"native_event_id": "e1"}]}));
        "capture" "POST /capture/sources/{id}/coverage" => with(format!("/capture/sources/{seen}/coverage"), json!({"from": "2026-12-14T11:00:00Z", "until": "2026-12-14T11:05:00Z", "switch": "on"})), with(format!("/capture/sources/{seen}/coverage"), json!({"from": "2026-12-14T11:05:00Z", "until": "2026-12-14T11:00:00Z", "switch": "on"}));
        "capture" "GET /capture/sources/{id}/coverage" => to(format!("/capture/sources/{seen}/coverage?from=2026-12-14T11:00:00Z&until=2026-12-14T12:00:00Z")), to(format!("/capture/sources/{seen}/coverage?from=2026-12-14T11:00:00Z"));
        "channels" "GET /channels/coverage" => to("/channels/coverage"), to("/channels/coverage").other_device();
        "channels" "GET /channels/left-out" => to("/channels/left-out?channel=messages"), to("/channels/left-out");
        "channels" "POST /channels/left-out" => with("/channels/left-out", json!({"channel": "messages", "rooms": ["r-unknown"]})), with("/channels/left-out", json!({"channel": "messages", "rooms": []}));
        "channels" "POST /channels/intake" => with("/channels/intake", json!({"status": "ok", "channel": "messages", "machine": "mac-a", "at": "2026-12-14T11:00:00Z", "messages": []})), with("/channels/intake", json!({"status": "ok", "channel": "", "machine": "mac-a", "at": "2026-12-14T11:00:00Z"}));
        "platform" "GET /status/checks" => to("/status/checks");
        "world" "GET /agents/{agent}/avatar" => to("/agents/alpha/avatar"), to("/agents/nobody/avatar");
        "world" "GET /person/avatar" => to("/person/avatar");
        "platform" "GET /push/key" => to("/push/key");
        "platform" "GET /push/messages/{wake}" => to(format!("/push/messages/{wake}")), to("/push/messages/none");
        "talk" "POST /agents/{agent}/talk" => with("/agents/alpha/talk", hi.clone()), with("/agents/nobody/talk", hi.clone());
        "talk" "GET /agents/{agent}/talk" => to("/agents/alpha/talk"), to("/agents/nobody/talk");
        "talk" "POST /goals/items/{item_id}/talk" => with(format!("/goals/items/{g}/talk"), hi.clone()), with(format!("/goals/items/{z}/talk"), hi);
        "talk" "GET /goals/items/{item_id}/talk" => to(format!("/goals/items/{g}/talk")), to(format!("/goals/items/{z}/talk"));
        "talk" "POST /talk/search" => with("/talk/search", json!({"query": "train"})), with("/talk/search", json!({"query": " "}));
        "talk" "POST /agents/{agent}/talk/stop" => to("/agents/alpha/talk/stop");
        "talk" "GET /agents/{agent}/talk/messages/{message}/images/{position}" => to(format!("/agents/alpha/talk/messages/{picture}/images/0")), to(format!("/agents/alpha/talk/messages/{picture}/images/1"));
        "talk" "POST /agents/{agent}/talk/messages/{message}/edit/hold" => with(format!("/agents/alpha/talk/messages/{queued_save}/edit/hold"), json!({"edit_id": "contract-save"})), with(format!("/agents/alpha/talk/messages/{queued_save}/edit/hold"), json!({"edit_id": "contract-conflict"}));
        "talk" "POST /agents/{agent}/talk/messages/{message}/edit/save" => with(format!("/agents/alpha/talk/messages/{queued_save}/edit/save"), json!({"edit_id": "contract-save", "parts": [{"type": "text", "text": "Saved"}]})), with(format!("/agents/alpha/talk/messages/{queued_save}/edit/save"), json!({"edit_id": "wrong", "parts": [{"type": "text", "text": "No"}]}));
        "talk" "POST /agents/{agent}/talk/messages/{message}/edit/cancel" => with(format!("/agents/alpha/talk/messages/{queued_cancel}/edit/cancel"), json!({"edit_id": "contract-cancel"})), with(format!("/agents/alpha/talk/messages/{queued_save}/edit/cancel"), json!({"edit_id": "contract-save"}));
        "talk" "GET /agents/{agent}/talk/sources" => to("/agents/alpha/talk/sources"), to("/agents/nobody/talk/sources");
        "talk" "GET /agents/{agent}/talk/references" => to("/agents/alpha/talk/references?q=notes"), to("/agents/nobody/talk/references");
        "talk" "GET /agents/{agent}/notebook" => to("/agents/alpha/notebook"), to("/agents/nobody/notebook");
        "talk" "GET /agents/{agent}/notebook/{id}" => to(format!("/agents/alpha/notebook/{note}")), to(format!("/agents/alpha/notebook/{foreign_note}"));
        "talk" "POST /talk/files" => with("/talk/files", json!({"sha256": sha, "size": 9_000_000})), with("/talk/files", json!({"sha256": sha, "size": 9}));
        "goals" "POST /goals/search" => with("/goals/search", json!({"query": "milk"})), with("/goals/search", json!({"query": " "}));
        "goals" "POST /goals/skills/transfer" => with("/goals/skills/transfer", json!({"from_agent": "alpha", "to_agent": "beta", "area": "skill-transfer", "skill_ids": [alpha_skill]})), with("/goals/skills/transfer", json!({"from_agent": "alpha", "to_agent": "beta", "area": "skill-transfer", "skill_ids": [alpha_skill]})).other_device();
        "goals" "POST /goals/shell-runs" => with("/goals/shell-runs", shell_body), with("/goals/shell-runs", shell_bad);
        "goals" "GET /goals/shell-runs/{id}" => to(format!("/goals/shell-runs/{shell_goal}")), to(format!("/goals/shell-runs/{z}"));
        "goals" "GET /goals/board" => to("/goals/board");
        "goals" "GET /goals/duties" => to("/goals/duties?agent=alpha");
        "goals" "POST /goals/duties" => with("/goals/duties", duty), with("/goals/duties", duty_bad);
        "goals" "GET /goals/duties/{id}" => to(&d), to(&no_duty);
        "goals" "PATCH /goals/duties/{id}" => with(&d, json!({"target": "the release branch"})), with(&d, json!({"cron": "often"}));
        "goals" "POST /goals/duties/{id}/pause" => with(format!("{d}/pause"), why.clone()), with(format!("{d}/pause"), json!({"why": " "}));
        "goals" "POST /goals/duties/{id}/resume" => to(format!("{d}/resume")), to(format!("{no_duty}/resume"));
        "goals" "POST /goals/duties/{id}/end" => with(format!("{d}/end"), why.clone()), with(format!("{d}/end"), why);
        "goals" "GET /goals/items" => to(format!("/goals/items?conversation={conv}")), to("/goals/items?conversation=not-a-uuid");
        "goals" "GET /goals/items/{id}/sources" => to(format!("/goals/items/{g}/sources")), to(format!("/goals/items/{z}/sources"));
        "goals" "GET /goals/items/{id}" => to(format!("/goals/items/{g}")), to(format!("/goals/items/{z}"));
        "goals" "POST /goals/items" => with("/goals/items", json!({"agent": "alpha", "text": "Buy milk", "due": "2026-12-24"})), with("/goals/items", json!({"agent": "nobody", "text": "Buy milk"}));
        "goals" "POST /goals/items/{id}/budget" => with(format!("/goals/items/{g}/budget"), json!({"kind": "goal", "estimate": 1000000})), with(format!("/goals/items/{g}/budget"), json!({"kind": "goal"}));
        "goals" "POST /goals/items/{id}/answer" => with(format!("/goals/items/{t}/answer"), tue.clone()), with(format!("/goals/items/{z}/answer"), tue);
        "goals" "POST /goals/items/{id}/hold" => with(format!("/goals/items/{}/hold", seat.0), json!({"hold": true})), with(format!("/goals/items/{t}/hold"), json!({"hold": "yes"}));
        "goals" "POST /goals/items/{id}/done" => to(format!("/goals/items/{p}/done")), to(format!("/goals/items/{g}/done"));
        "goals" "POST /goals/items/{id}/seen" => to(format!("/goals/items/{p}/seen")), to(format!("/goals/items/{z}/seen"));
        "goals" "POST /goals/items/{id}/title" => with(format!("/goals/items/{p}/title"), json!({"title": "Bags are packed"})), with(format!("/goals/items/{z}/title"), json!({"title": "A title"}));
        "goals" "POST /goals/items/{id}/undo" => to(format!("/goals/items/{p}/undo")), to(format!("/goals/items/{g}/undo"));
        "goals" "POST /goals/items/check" => with("/goals/items/check", json!({"items": [lease.0]})), with("/goals/items/check", json!({"items": [z]}));
        "goals" "POST /goals/items/{id}/reopen" => to(format!("/goals/items/{ro}/reopen")), to(format!("/goals/items/{z}/reopen"));
        "goals" "POST /goals/items/{id}/take-over" => to(format!("/goals/items/{code}/take-over")), to(format!("/goals/items/{plain}/take-over"));
        "goals" "POST /goals/items/{id}/forge-issue" => with(format!("/goals/items/{fence}/forge-issue"), json!({"milestone": "Yard", "labels": ["wood"]})), to(format!("/goals/items/{plain}/forge-issue"));
        "goals" "POST /goals/items/{id}/hand-back" => with(format!("/goals/items/{code}/hand-back"), json!({"head": pushed})), with(format!("/goals/items/{code}/hand-back"), json!({"head": "main"}));
        "goals" "GET /previews" => to("/previews");
        "goals" "POST /runs/{run}/preview" => to(format!("/runs/{}/preview", serving.run.0)), to(format!("/runs/{z}/preview"));
        "goals" "POST /runs/{run}/cancel" => to(format!("/runs/{s}/cancel")), to(format!("/runs/{r}/cancel"));
        "memory" "GET /feed/contributions" => to("/feed/contributions?limit=10"), to("/feed/contributions?limit=0");
        "memory" "GET /feed/turns/{turn}/coverage" => to(format!("/feed/turns/{z}/coverage")), to("/feed/turns/not-a-uuid/coverage");
        "memory" "GET /feed/settings" => to("/feed/settings"), to("/feed/settings").other_device();
        "memory" "POST /feed/follows" => with("/feed/follows", feed(json!({"kind": "source", "subject": "https://example.com/news", "agents": ["alpha"], "check_minutes": 60}))), with("/feed/follows", feed(json!({"kind": "topic", "subject": "Tides", "agents": ["alpha"]})));
        "memory" "PATCH /feed/follows/{id}" => with(format!("/feed/follows/{edited}"), feed(json!({"revision": 1, "check_minutes": 30}))), with(format!("/feed/follows/{edited}"), feed(json!({"revision": 1, "check_minutes": null})));
        "memory" "DELETE /feed/follows/{id}" => to(format!("/feed/follows/{removed}?request_id={removed}&revision=1")), to(format!("/feed/follows/{removed}?request_id={paused}&revision=2"));
        "memory" "POST /feed/follows/{id}/pause" => with(format!("/feed/follows/{paused}/pause"), feed(json!({"revision": 1}))), with(format!("/feed/follows/{z}/pause"), feed(json!({"revision": 1})));
        "memory" "POST /feed/follows/{id}/resume" => with(format!("/feed/follows/{resumed}/resume"), feed(json!({"revision": 1}))), with(format!("/feed/follows/{z}/resume"), feed(json!({"revision": 1})));
        "memory" "POST /feed/feedback" => with("/feed/feedback", feed(json!({"signal": "hide", "target_kind": "item", "target": "sample-1"}))), with("/feed/feedback", feed(json!({"signal": "hide", "target_kind": "topic", "target": "Tides"})));
        "memory" "POST /feed/feedback/{id}/undo" => with(format!("/feed/feedback/{excluded}/undo"), feed(json!({}))), with("/feed/feedback/999999/undo", feed(json!({})));
        "permissions" "GET /decisions" => to("/decisions?agent=alpha&limit=10"), to("/decisions?limit=0");
        "permissions" "GET /decisions/{id}" => to(format!("/decisions/{undone}")), to("/decisions/99999999");
        "permissions" "POST /decisions/{id}/undo" => to(format!("/decisions/{undone}/undo")), to(format!("/decisions/{undone}/undo"));
        "permissions" "POST /approvals/check" => with("/approvals/check", approval_check_ok), with("/approvals/check", approval_check_bad);
        "talk" "GET /notices" => to("/notices"), to(format!("/notices?before={z}"));
        "talk" "POST /notices/{id}/read" => to(format!("/notices/{n}/read")), to(format!("/notices/{z}/read"));
        "talk" "POST /notices/read" => with("/notices/read", json!({"through": n})), with("/notices/read", json!({"through": z}));
        "goals" "GET /reports" => to(format!("/reports?item={g}"));
        "goals" "GET /reports/{id}" => to("/reports/rep_000000000001"), to("/reports/rep_0000000000ff");
        "goals" "GET /reports/{id}/images/{position}" => to("/reports/rep_000000000001/images/0"), to("/reports/rep_000000000001/images/1");
        "goals" "GET /runs/{run}/artifacts/{name}" => to(format!("/runs/{r}/artifacts/notes.md")), to(format!("/runs/{r}/artifacts/none.md"));
        "platform" "GET /large-files" => to("/large-files");
        "platform" "GET /settings" => to("/settings");
        "platform" "GET /settings/history" => to("/settings/history?limit=5"), to("/settings/history?limit=0");
        "platform" "GET /settings/history/{rev}" => to("/settings/history/r1"), to("/settings/history/r9");
        "platform" "POST /settings/route" => with("/settings/route", json!({"labels": ["docs"], "size": "S"})), with("/settings/route", json!({"labels": "docs"}));
        "platform" "GET /scenarios" => to("/scenarios");
        "platform" "GET /scenarios/{id}" => to("/scenarios/compare-contract-revisions"), to("/scenarios/never-offered");
        "platform" "POST /intake" => with("/intake", json!({"request_key": "contract-intake-1", "agent": "alpha", "source": "owner", "text": "idea: check quarterly notes", "outside": null})), with("/intake", json!({"request_key": "", "agent": "alpha", "source": "owner", "text": ""}));
        "platform" "GET /intake/decisions" => to("/intake/decisions?limit=10"), to("/intake/decisions?limit=0");
        "platform" "GET /outgoing/released" => to("/outgoing/released?limit=10"), to("/outgoing/released?limit=0");
        "platform" "GET /outgoing/badge" => to("/outgoing/badge");
        "platform" "POST /outgoing/seen" => with("/outgoing/seen", json!({"item_kind": "todo", "item_id": t.to_string()})), with("/outgoing/seen", json!({"item_kind": "", "item_id": ""}));
        "platform" "GET /quota" => to("/quota");
        "platform" "GET /usage" => to("/usage?range=30d"), to("/usage?range=year");
        "platform" "GET /models/state" => to("/models/state");
        "platform" "GET /settings/models" => to("/settings/models");
        "platform" "GET /settings/models/uses" => to("/settings/models/uses");
        "platform" "PATCH /settings/models/uses" => with("/settings/models/uses", json!({"goal": null})).on_newest(), with("/settings/models/uses", json!({"goal": null}));
        "platform" "PATCH /settings" => with("/settings", runner.clone()).on_newest(), with("/settings", runner);
        "platform" "POST /settings/rollback" => to("/settings/rollback").on_newest(), to("/settings/rollback");
        "permissions" "GET /pairings" => to("/pairings");
        "permissions" "GET /connections" => to("/connections");
        "permissions" "POST /passkeys/challenge" => with("/passkeys/challenge", json!({"purpose": "register"})), with("/passkeys/challenge", json!({"purpose": "lunch"}));
        "permissions" "POST /passkeys" => with("/passkeys", add.clone()), with("/passkeys", add);
        "permissions" "GET /passkeys" => to("/passkeys"), to("/passkeys").other_device();
        "platform" "PUT /settings/approvals/passkey" => with("/settings/approvals/passkey", json!({"on": false})).on_newest(), with("/settings/approvals/passkey", json!({"on": false}));
        "permissions" "POST /passkeys/{id}/remove" => to(&lose), to(&lose).other_device();
        "permissions" "GET /mcp/connections" => to("/mcp/connections");
        "permissions" "POST /pairings" => with("/pairings", json!({"name": "laptop"})), with("/pairings", json!({"name": " "}));
        "permissions" "POST /pair" => with("/pair", json!({"code": "abcde-fghjk"})).open(), with("/pair", json!({"code": "abcde-fghjk"})).open();
        "permissions" "POST /pairings/{id}/remove" => to(format!("/pairings/{}/remove", pairing.0));
        "platform" "POST /push/subscriptions" => with("/push/subscriptions", sub(ep)), with("/push/subscriptions", sub("https://push.example.com/synthetic"));
        "platform" "POST /push/subscriptions/remove" => with("/push/subscriptions/remove", json!({"endpoint": ep})), with("/push/subscriptions/remove", json!({}));
        "platform" "POST /nodes/invites" => with("/nodes/invites", json!({"name": "laptop"})), with("/nodes/invites", json!({"name": " "})), with("/nodes/invites", json!({"name": "two", "roles": ["user_computer", "gpu_server"]}));
        "platform" "PATCH /nodes/{name}" => with("/nodes/laptop", json!({"keeper": "alpha"})), with("/nodes/nowhere", json!({"name": "desk"}));
        "platform" "POST /nodes/{name}/probe" => to("/nodes/lens/probe"), to("/nodes/nowhere/probe");
        "platform" "POST /nodes/{name}/remove" => with("/nodes/laptop/remove", json!({"renew": true})), with("/nodes/nowhere/remove", json!({}));
        "platform" "POST /nodes/{name}/restart" => with("/nodes/box/restart", json!({"service": "worker"})), with("/nodes/nowhere/restart", json!({"service": "worker"}));
        "platform" "POST /nodes/{name}/sign-in" => with("/nodes/box/sign-in", json!({"tool": "claude"})), with("/nodes/box/sign-in", json!({"tool": "nothing"}));
        "platform" "GET /nodes/{name}/sign-in/{ask}/prompt" => to(&prompt), to(&prompt).other_device();
        "platform" "POST /nodes/{name}/sign-in/{ask}/cancel" => to(format!("/nodes/box/sign-in/{sign_in}/cancel")), to(format!("/nodes/box/sign-in/{sign_in}/cancel")).other_device();
        "platform" "POST /nodes/{name}/codex-device-sign-in" => to(start_device), to(start_device).other_device();
        "goals" "GET /runs/{run}/activity" => to(format!("/runs/{r}/activity")), to(format!("/runs/{z}/activity"));
        "goals" "GET /desk/tree" => to("/desk/tree");
        "goals" "GET /desk/file" => to(format!("/desk/file?repo=inbox&path={dp}&commit={f1}")), to("/desk/file?repo=inbox&path=none.md");
        "goals" "GET /desk/history" => to(format!("/desk/history?repo=inbox&path={dp}")), to("/desk/history?repo=inbox&path=none.md");
        "goals" "GET /desk/diff" => to(format!("/desk/diff?repo=inbox&path={dp}&from={f1}&to={f2}")), to(format!("/desk/diff?repo=inbox&path={dp}&from=head&to={f2}"));
        "goals" "GET /desk/lookup" => to(format!("/desk/lookup?repo=inbox&path={g}/notes.md")), to("/desk/lookup?repo=nowhere&path=notes.md");
        "goals" "POST /desk/accept" => with("/desk/accept", json!({"repo": "inbox", "path": format!("{g}/notes.md")})), with("/desk/accept", json!({}));
        "goals" "GET /desk/search" => to("/desk/search?q=train"), to("/desk/search?q=");
        "goals" "PUT /desk/file" => bytes(format!("/desk/file?repo=inbox&path={dp}"), bus).read_first(format!("/desk/file?repo=inbox&path={dp}")), bytes(format!("/desk/file?repo=inbox&path={dp}"), bus);
        "goals" "POST /desk/large-file" => with("/desk/large-file?repo=inbox&path=talk.mp4", json!({"sha256": sha, "size": 9_000_000})).making(), with("/desk/large-file?repo=inbox&path=talk.mp4", json!({"sha256": sha, "size": 9})).making();
        "goals" "POST /desk/restore" => with("/desk/restore", json!({"repo": "inbox", "path": dp, "commit": f1})).read_first(format!("/desk/file?repo=inbox&path={dp}")), with("/desk/restore", json!({"repo": "inbox", "path": dp, "commit": f1})).making();
        "goals" "POST /forge/pulls/{id}/decision" => with(format!("/forge/pulls/{pull}/decision"), json!({"run":judged,"head":tip,"cancel":true})), with(format!("/forge/pulls/{pull}/decision"), json!({}));
        "goals" "GET /forge/pulls/{id}" => to(format!("/forge/pulls/{pull}")), to(format!("/forge/pulls/{z}"));
        "goals" "GET /forge/repos/{repo}/branches" => to("/forge/repos/inbox/branches"), to("/forge/repos/nowhere/branches");
        "goals" "GET /desk/views" => to("/desk/views");
        "goals" "GET /desk/view" => to(format!("/desk/view?id={vid}")), to("/desk/view?id=view_000000000000");
        "goals" "POST /desk/view/edit" => with("/desk/view/edit", vedit("contract-1")), with("/desk/view/edit", vedit("contract-2"));
        "permissions" "GET /desk/access" => to(format!("/desk/access?repo=inbox&path={dp}")), to("/desk/access?repo=inbox&path=none.md");
        "permissions" "POST /desk/access/allow" => with("/desk/access/allow", json!({"repo": "inbox", "path": dp, "file": shown["file"], "agent": "alpha", "can": "read"})), with("/desk/access/allow", json!({}));
        "permissions" "POST /desk/access/revoke" => with("/desk/access/revoke", json!({"repo": "inbox", "path": dp, "agent": "alpha"})), with("/desk/access/revoke", json!({}));
        "goals" "POST /goals/items/{id}/area" => with(format!("/goals/items/{g}/area"), area.clone()), with(format!("/goals/items/{z}/area"), area);
        "platform" "GET /agents/{agent}/automations" => to("/agents/alpha/automations"), to("/agents/nobody/automations");
        "platform" "POST /agents/{agent}/automations/{id}/pause" => to(format!("/agents/alpha/automations/{y}/pause")), to(format!("/agents/beta/automations/{y}/pause"));
        "platform" "POST /agents/{agent}/automations/{id}/resume" => to(format!("/agents/alpha/automations/{y}/resume")), to(format!("/agents/alpha/automations/{z}/resume"));
        "platform" "POST /agents/{agent}/automations/{id}/run" => to(format!("/agents/alpha/automations/{y}/run")), to(format!("/agents/alpha/automations/{z}/run"));
        "platform" "DELETE /agents/{agent}/automations/{id}" => to(format!("/agents/alpha/automations/{y}")), to(format!("/agents/alpha/automations/{y}"));
    };

    let mut named = mapv(&rows, |r| (r.file.to_owned(), r.operation.to_owned()));
    named.extend(
        NOT_YET
            .iter()
            .map(|(f, o, _)| ((*f).to_owned(), (*o).to_owned())),
    );
    named.extend(mail_recovery::OPERATIONS.map(|(file, op)| (file.to_owned(), op.to_owned())));
    named.extend(mail_recovery::COUNT_OPERATIONS.map(|op| ("platform".to_owned(), op.to_owned())));
    let unique: BTreeSet<_> = named.iter().cloned().collect();
    let mut answers = Vec::new();
    seq! {
        eq! { unique.len() => named.len(); unique => operations(); }
        for row in &rows { run_row(&core, row, &mut answers).await; }
        assert!(magpie.requests().iter().any(|r| r.headers["authorization"] == format!("Bearer {KEY}")));
        offering.abort();
        probing.abort();
        drop(core);
        fs::remove_dir_all(work).unwrap();
    }
    let events: Vec<String> = sh! { store, |tx| Ok(mapv(&tx.query("SELECT row_to_json(e)::text FROM public.events e", &[]).await?, |r| r.get(0))) };
    let logs = [
        fs::read_to_string(&stdout).unwrap(),
        fs::read_to_string(&stderr).unwrap(),
    ];
    seq! {
        assert!(!events.is_empty());
        for text in logs.into_iter().chain(events).chain(answers.iter().map(Answer::text)) { for s in [TOKEN, KEY, PUSH_KEY] { assert!(!text.contains(s), "the token, the model key or the push key is in the core's output, an event or an answer"); } }
    }
}
