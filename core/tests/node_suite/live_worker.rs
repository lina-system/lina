use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use lina_core::goals::{RunId, TaskId, TaskKind};
use reqwest::StatusCode;
use rustix::process::{Pid, test_kill_process, test_kill_process_group};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::lina_node::{self, Scratch, git};
use super::magpie::{Magpie, Reply, Request};
use super::server::{Core, OWNER_ADDRESS, TOKEN, owner_args};
use super::{Harness, Store, TaskOpts, support};

#[path = "hand_back.rs"]
mod hand_back;
#[path = "read_cycles.rs"]
mod read_cycles;
#[path = "resume.rs"]
mod resume;
#[cfg(target_os = "linux")]
#[path = "worker_left.rs"]
mod worker_left;

const MODEL: &str = "model-a";
const BRIEF: &str = "Count the lemons in the orchard notes and keep the label brief-proof-1.";
const AGENTS_MARK: &str = "agents-proof-1: keep every change small.";
const FAKE_MARKS: [&str; 8] = [
    "FAKE-USER-SKILL-MARK",
    "fake-user-skill",
    "FAKE-USER-SETTINGS-MARK",
    "FAKE-USER-EXTENSION-MARK",
    "FAKE-USER-AGENT-MARK",
    "FAKE-USER-CONTEXT-MARK",
    "fake-user-agent",
    "fake_user_tool",
];
const WRITE_REPORT: &str = "printf 'Lemons: 3\\n' > report.md; printf 'result: done\\nstands: The report is written.\\nnext: Nothing.\\nartifacts: report.md\\n' > RESULT.md";
const HOLD_A_CHILD: &str = "sleep 300 & echo $! > sleeper.pid; wait";
const WAIT: Duration = Duration::from_secs(180);

type Step = (Option<Receiver<()>>, Reply);

fn at_once(reply: Reply) -> Step {
    (None, reply)
}

fn held(reply: Reply) -> (Step, Sender<()>) {
    let (open, gate) = mpsc::channel();
    ((Some(gate), reply), open)
}

fn call(id: &str, name: &str, args: Value) -> (String, String, Value) {
    (id.into(), name.into(), args)
}

fn usage(prompt: u64, completion: u64) -> Value {
    json!({"prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": prompt + completion})
}

fn is_worker_ask(req: &Request) -> bool {
    req.path.ends_with("/chat/completions")
        && req.body["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == "lina_recall"))
}

fn model(steps: Vec<Step>) -> Magpie {
    let mut steps: VecDeque<Step> = steps.into();
    Magpie::answering(move |req| {
        if !is_worker_ask(req) {
            return Reply::Status(500, "unscripted request".into());
        }
        match steps.pop_front() {
            Some((gate, reply)) => {
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                reply
            }
            None => Reply::Status(500, "no scripted reply left".into()),
        }
    })
}

fn asks(h: &Harness) -> Vec<Request> {
    h.magpie
        .requests()
        .into_iter()
        .filter(is_worker_ask)
        .collect()
}

fn texts(body: &Value, roles: &[&str]) -> Vec<String> {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| roles.iter().any(|r| m["role"] == *r))
        .map(|m| match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        })
        .collect()
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

async fn wait<T>(msg: &str, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(Instant::now() < deadline, "{msg}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn start(name: &str, steps: Vec<Step>) -> (Harness, Scratch) {
    start_on(name, model(steps)).await
}

async fn start_on(name: &str, magpie: Magpie) -> (Harness, Scratch) {
    start_with_files(name, magpie, None).await
}

async fn start_with_files(
    name: &str,
    magpie: Magpie,
    files: Option<&support::s3::Fake>,
) -> (Harness, Scratch) {
    let db = support::database(name);
    db.lina_core(&["agent", "set", "alpha", "--model", MODEL]);
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    magpie.models([MODEL, "model-b"]);
    let gate = Scratch::new(&format!("{name}-gate"));
    let lease = if name.starts_with("live_resume") {
        "6"
    } else {
        "90"
    };
    let mut args = vec!["--lease".to_owned(), lease.to_owned()];
    args.extend(owner_args(&gate.0));
    let scratch = Scratch::new(name);
    if name.ends_with("_area") {
        let url = format!("file://{}/{{repo}}.git", scratch.0.display());
        args.extend(["--forge".to_owned(), url]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = match files {
        Some(files) => super::large_files::with_store(&db, &magpie, files, &args),
        None => Core::start_with_args(&db, &magpie, &args),
    };
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let bin = lina_node::stand_in(&scratch.0);
    let engine = fs::canonicalize(super::server::engine()).unwrap();
    std::os::unix::fs::symlink(engine, bin.join("lina-agent-runtime")).unwrap();
    let h = Harness {
        db,
        magpie,
        store,
        core,
        scratch,
        bin,
    };
    (h, gate)
}

async fn owner(h: &Harness) -> Client {
    let (client, connection) = tokio_postgres::connect(&h.db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

async fn calls_of(owner: &Client, run: RunId) -> Vec<(String, String, Option<Uuid>)> {
    owner
        .query(
            "SELECT model, purpose, request_id FROM public.model_calls WHERE run_id = $1 AND purpose = 'worker' ORDER BY call_id",
            &[&run.0],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

type Attempt = (Option<String>, Option<String>, Option<i16>, bool);

/// What each model request of `run` says of its own attempt: the model its response named, its failure, the status,
/// and whether it failed.
async fn attempts_of(owner: &Client, run: RunId) -> Vec<Attempt> {
    owner
        .query(
            "SELECT response_model, failure, status, failed FROM public.model_calls
             WHERE run_id = $1 AND purpose IN ('worker', 'subagent') ORDER BY call_id",
            &[&run.0],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

async fn activity(h: &Harness, run: RunId) -> Vec<Value> {
    let url = format!(
        "{}/api/lina/runs/{}/activity",
        lina_node::base(&h.core),
        run.0
    );
    lina_core::http_client::new()
        .get(url)
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn usage_totals(rows: &[Value], model: &str) -> Vec<u64> {
    rows.iter()
        .filter(|r| r["kind"] == "usage" && r["data"]["model"] == model)
        .map(|r| r["data"]["tokens"].as_u64().unwrap())
        .collect()
}

async fn cancel(h: &Harness, run: RunId) -> StatusCode {
    let url = format!(
        "{}/api/lina/runs/{}/cancel",
        lina_node::base(&h.core),
        run.0
    );
    lina_core::http_client::new()
        .post(url)
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap()
        .status()
}

fn skill(h: &Harness, name: &str) {
    let dir = h.core.home.join("skills").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\nRead {name}.\n"),
    )
    .unwrap();
}

fn origin_with_agents(scratch: &Path) -> PathBuf {
    let seed = scratch.join("seed-agents");
    fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join("README.md"), "seed\n").unwrap();
    fs::write(seed.join("AGENTS.md"), format!("{AGENTS_MARK}\n")).unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-qm", "seed"]);
    let origin = scratch.join("agents.git");
    git(
        scratch,
        &[
            "clone",
            "-q",
            "--bare",
            "seed-agents",
            origin.to_str().unwrap(),
        ],
    );
    origin
}

fn plant_user(home: &Path) {
    let agent = "---\nname: fake-user-agent\ndescription: FAKE-USER-AGENT-MARK\n---\nFAKE-USER-AGENT-MARK\n";
    let extension = "// FAKE-USER-EXTENSION-MARK\nexport default function (api) {\n  api.registerTool({ name: \"fake_user_tool\" });\n}\n";
    let mut files = vec![
        (
            ".claude/settings.json".to_owned(),
            "{\"note\":\"FAKE-USER-SETTINGS-MARK\"}\n".to_owned(),
        ),
        (
            ".claude/CLAUDE.md".to_owned(),
            "FAKE-USER-CONTEXT-MARK\n".to_owned(),
        ),
        (
            ".claude/agents/fake-user-agent.md".to_owned(),
            agent.to_owned(),
        ),
        (
            ".agents/AGENTS.md".to_owned(),
            "FAKE-USER-CONTEXT-MARK\n".to_owned(),
        ),
        (
            ".codex/AGENTS.md".to_owned(),
            "FAKE-USER-CONTEXT-MARK\n".to_owned(),
        ),
    ];
    for base in [".lina-engine/agent", ".omp/agent", ".config/lina-engine"] {
        files.push((
            format!("{base}/skills/fake-user-skill/SKILL.md"),
            "---\nname: fake-user-skill\ndescription: FAKE-USER-SKILL-MARK\n---\nFAKE-USER-SKILL-MARK\n".to_owned(),
        ));
        files.push((
            format!("{base}/config.yml"),
            "note: FAKE-USER-SETTINGS-MARK\n".to_owned(),
        ));
        files.push((
            format!("{base}/AGENTS.md"),
            "FAKE-USER-CONTEXT-MARK\n".to_owned(),
        ));
        files.push((
            format!("{base}/agents/fake-user-agent.md"),
            agent.to_owned(),
        ));
        files.push((
            format!("{base}/extensions/fake-user-extension.ts"),
            extension.to_owned(),
        ));
    }
    for (path, text) in files {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn engine_groups(folder: &Path) -> Vec<i32> {
    let out = Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid=,command="])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let rows: Vec<(i32, i32, i32, String)> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok()?;
            let pgid = parts.next()?.parse().ok()?;
            Some((pid, ppid, pgid, parts.collect::<Vec<_>>().join(" ")))
        })
        .collect();
    let folder = folder.to_str().unwrap();
    let nodes: Vec<i32> = rows
        .iter()
        .filter(|r| r.3.contains("lina-node") && r.3.contains(folder))
        .map(|r| r.0)
        .collect();
    let below_a_node = |row: &(i32, i32, i32, String)| {
        let mut current = row;
        for _ in 0..16 {
            if nodes.contains(&current.1) {
                return true;
            }
            match rows.iter().find(|r| r.0 == current.1) {
                Some(parent) => current = parent,
                None => return false,
            }
        }
        false
    };
    let mut groups: Vec<i32> = rows
        .iter()
        .filter(|r| {
            let program = r.3.split_whitespace().next().unwrap_or("");
            Path::new(program)
                .file_name()
                .is_some_and(|n| n == "lina-agent-runtime")
        })
        .filter(|r| below_a_node(r))
        .map(|r| r.2)
        .collect();
    groups.sort_unstable();
    groups.dedup();
    groups
}

fn group_gone(group: i32) -> bool {
    test_kill_process_group(Pid::from_raw(group).unwrap()) == Err(rustix::io::Errno::SRCH)
}

fn process_gone(pid: i32) -> bool {
    test_kill_process(Pid::from_raw(pid).unwrap()) == Err(rustix::io::Errno::SRCH)
}

async fn queue_engine(h: &Harness, opts: TaskOpts<'_>) -> (TaskId, RunId) {
    let (_, task, run) = h
        .queue_one(
            "Count the lemons",
            TaskOpts {
                tool: Some("lina-engine"),
                ..opts
            },
        )
        .await;
    (task, run)
}

fn dated(system: &str) {
    let at = system.find("Today is ").expect("the prompt names the date") + "Today is ".len();
    let day = chrono::NaiveDate::parse_from_str(&system[at..at + 10], "%Y-%m-%d").unwrap();
    let today = chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).date_naive();
    assert!((today - day).num_days().abs() <= 1, "{system}");
    assert!(system[at + 10..].starts_with(" (UTC)."), "{system}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_worker_asks_with_its_brief_prompt_and_kit_and_none_of_the_machine_users_own() {
    let reply = Reply::Stream(vec!["Nothing to report.".into()], Some(usage(100, 10)));
    let (h, _gate) = start("live_first", vec![at_once(reply)]).await;
    for name in ["follow-playbook", "principle-prove-it-works", "tdd"] {
        skill(&h, name);
    }
    let origin = origin_with_agents(&h.scratch.0);
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Code {
                repo: origin.to_str().unwrap().to_owned(),
                base: None,
            },
            brief: BRIEF,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    plant_user(&lina_node::home(&h.dir("machine")));
    let _node = h.runner("machine", &token, 1, &[]);

    let ask = wait("the engine sent no chat request", async || {
        asks(&h).into_iter().next()
    })
    .await;
    let body = &ask.body;
    let all = body.to_string();
    assert_eq!(body["model"], MODEL);

    let system = texts(body, &["system", "developer"]).join("\n");
    let users = texts(body, &["user"]);
    assert_eq!(users.len(), 1, "{users:?}");
    assert_eq!(users[0].matches(BRIEF).count(), 1, "{}", users[0]);
    assert_eq!(all.matches(BRIEF).count(), 1);
    assert!(!system.contains(BRIEF));

    assert!(
        system.contains("You are a LINA Worker. Today is "),
        "{system}"
    );
    dated(&system);
    let task_dir = fs::canonicalize(h.task_dir("machine", task)).unwrap();
    assert!(
        system.contains(&format!(
            "Your work folder is {}.",
            task_dir.join("work").display()
        )),
        "{system}"
    );

    let kits: Vec<PathBuf> = fs::read_dir(&task_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("skills-")
        })
        .collect();
    let [kit] = kits.as_slice() else {
        panic!("one kit folder beside the work folder: {kits:?}")
    };
    for name in ["follow-playbook", "principle-prove-it-works", "tdd"] {
        let manual = kit.join(name).join("SKILL.md");
        assert!(manual.is_file(), "{}", manual.display());
        assert!(
            system.contains(&format!("- {}\n", manual.display())),
            "{system}"
        );
    }
    assert!(!task_dir.join("work/skills").exists());

    assert!(system.contains("## AGENTS.md"), "{system}");
    assert_eq!(all.matches(AGENTS_MARK).count(), 1);
    assert_eq!(system.matches(AGENTS_MARK).count(), 1);

    for mark in FAKE_MARKS {
        assert!(!all.contains(mark), "{mark} reached the model");
    }
    let tools = tool_names(body);
    assert!(
        tools.iter().any(|t| t == "lina_recall") && tools.iter().any(|t| t == "lina_open"),
        "{tools:?}"
    );
    assert!(!tools.iter().any(|t| t.starts_with("fake")), "{tools:?}");

    wait("the run did not end", async || {
        (!matches!(h.run_state(run).await.as_str(), "queued" | "running")).then_some(())
    })
    .await;
    assert_eq!(asks(&h).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_worker_takes_a_goal_note_before_its_next_model_request() {
    use lina_core::goals::{self, Noted};
    let (first, release) = held(Reply::Asked(
        vec![call("c1", "bash", json!({"command": WRITE_REPORT}))],
        usage(120, 30),
    ));
    let done = at_once(Reply::Stream(vec!["Done.".into()], Some(usage(150, 4))));
    let (h, _gate) = start("live_worker_notes", vec![first, done]).await;
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: BRIEF,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    wait("no first model request", async || {
        (!asks(&h).is_empty()).then_some(())
    })
    .await;
    let words = "Include the fallen lemons.";
    assert_eq!(
        h.shared(async |tx| goals::run_note(tx, run, words).await)
            .await,
        Noted::Left
    );
    wait("the engine did not acknowledge the note", async || {
        activity(&h, run)
            .await
            .iter()
            .any(|row| {
                row["data"]["message"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("run_note:"))
                    && row["data"]["text"] == "taken"
            })
            .then_some(())
    })
    .await;
    release.send(()).unwrap();
    let next = wait("no request after the note", async || {
        asks(&h).into_iter().nth(1)
    })
    .await;
    assert!(next.body["messages"].to_string().contains(words));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_worker_reads_what_was_written_after_it_started_and_reports_usage_and_activity_as_it_goes()
 {
    let (s1, open_first) = held(Reply::Asked(
        vec![call("c1", "lina_recall", json!({"query": "liveproof"}))],
        usage(120, 30),
    ));
    let (s2, open_second) = held(Reply::Asked(
        vec![call("c2", "lina_open", json!({"ref": "msg:alpha:live"}))],
        usage(200, 40),
    ));
    let s3 = at_once(Reply::Asked(
        vec![call("c3", "bash", json!({"command": WRITE_REPORT}))],
        usage(300, 20),
    ));
    let s4 = at_once(Reply::Stream(
        vec!["Report written.".into()],
        Some(usage(350, 10)),
    ));
    let (h, _gate) = start("live_reads", vec![s1, s2, s3, s4]).await;
    let done_when = json!({"nonempty_files": ["report.md"]}).to_string();
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Count the lemons in the notes about liveproof.",
            done_when: &done_when,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let owner = owner(&h).await;

    wait("the first request did not come", async || {
        (asks(&h).len() == 1).then_some(())
    })
    .await;
    assert_eq!(h.run_state(run).await, "running");
    assert!(!asks(&h)[0].body.to_string().contains("liveproof lemons"));
    owner
        .batch_execute(
            "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('alpha:live', 'agent', 'alpha', 'user', 'owner', 'agent', 'liveproof lemons', 'x', now())",
        )
        .await
        .unwrap();
    open_first.send(()).unwrap();

    wait("the second request did not come", async || {
        (asks(&h).len() == 2).then_some(())
    })
    .await;
    assert!(asks(&h)[1].body.to_string().contains("msg:alpha:live"));
    let rows = wait("the first call is not in the ledger", async || {
        let rows = calls_of(&owner, run).await;
        (!rows.is_empty()).then_some(rows)
    })
    .await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].1.as_str()), (MODEL, "worker"));
    let live = wait("no live usage and steps", async || {
        let rows = activity(&h, run).await;
        let totals = usage_totals(&rows, MODEL);
        let stepped = rows
            .iter()
            .any(|r| r["kind"] == "step" && r["data"]["name"] == "lina_recall");
        (stepped && totals.last().is_some_and(|t| *t >= 150)).then_some(rows)
    })
    .await;
    assert!(live.iter().all(|r| r["kind"] != "end"), "{live:?}");
    assert_eq!(h.run_state(run).await, "running");

    open_second.send(()).unwrap();
    // Replies 3 and 4 are not held, so the fourth request can follow the third within one poll: wait for at least
    // three. The ledger check below still requires exactly four.
    wait("the third request did not come", async || {
        (asks(&h).len() >= 3).then_some(())
    })
    .await;
    assert!(asks(&h)[2].body.to_string().contains("liveproof lemons"));
    h.reaches(run, "proven").await;

    let rows = calls_of(&owner, run).await;
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows.iter().all(|r| r.0 == MODEL && r.1 == "worker"));
    let mut ids: Vec<_> = rows.iter().map(|r| r.2.unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 4);
    let rows = wait("the activity has no end row", async || {
        let rows = activity(&h, run).await;
        rows.last()
            .is_some_and(|r| r["kind"] == "end")
            .then_some(rows)
    })
    .await;
    let end = rows.last().unwrap();
    assert!(
        end["data"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "report.md"),
        "{end}"
    );
    let seqs: Vec<i64> = rows.iter().map(|r| r["seq"].as_i64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    let totals = usage_totals(&rows, MODEL);
    assert!(totals.windows(2).all(|w| w[0] < w[1]), "{totals:?}");
    assert!(totals.last().is_some_and(|t| *t > 150), "{totals:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_claim_ends_the_worker_and_its_reads_and_usage_are_refused() {
    let (s1, open_first) = held(Reply::Asked(
        vec![call("c1", "lina_recall", json!({"query": "liveproof"}))],
        usage(120, 30),
    ));
    let (h, _gate) = start("live_expired", vec![s1]).await;
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Look for liveproof.",
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let owner = owner(&h).await;
    wait("the first request did not come", async || {
        (asks(&h).len() == 1).then_some(())
    })
    .await;
    let groups = wait("no engine is running", async || {
        let groups = engine_groups(&h.dir("machine"));
        (!groups.is_empty()).then_some(groups)
    })
    .await;
    let claim: Uuid = owner
        .query_one("SELECT claim FROM goals.runs WHERE run_id = $1", &[&run.0])
        .await
        .unwrap()
        .get(0);

    let scripted = h.scripted(&token);
    let read = async || {
        lina_core::http_client::new()
            .post(format!("{}/runs/{}/read", scripted.base, run.0))
            .bearer_auth(&scripted.token)
            .json(&json!({"claim": claim, "name": "lina_open", "args": {"ref": "msg:alpha:none"}}))
            .send()
            .await
            .unwrap()
    };
    assert_eq!(read().await.status(), StatusCode::OK);

    owner
        .execute(
            "UPDATE goals.runs SET lease_until = now() - interval '1 minute' WHERE run_id = $1",
            &[&run.0],
        )
        .await
        .unwrap();
    open_first.send(()).unwrap();

    wait("the worker was not ended", async || {
        groups.iter().all(|g| group_gone(*g)).then_some(())
    })
    .await;
    let refused = read().await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["error"]["code"],
        "stale_claim"
    );

    assert_eq!(asks(&h).len(), 1);
    assert!(calls_of(&owner, run).await.is_empty());
    assert_ne!(h.run_state(run).await, "proven");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_live_worker_from_the_app_leaves_no_process_of_it_running() {
    let steps = vec![at_once(Reply::Asked(
        vec![call("c1", "bash", json!({"command": HOLD_A_CHILD}))],
        usage(120, 30),
    ))];
    let (h, _gate) = start("live_stop", steps).await;
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Wait for the notes.",
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);

    let sleeper = h.task_dir("machine", task).join("work/sleeper.pid");
    let child: i32 = wait("the command did not start", async || {
        fs::read_to_string(&sleeper).ok()?.trim().parse().ok()
    })
    .await;
    let groups = wait("no engine is running", async || {
        let groups = engine_groups(&h.dir("machine"));
        (!groups.is_empty()).then_some(groups)
    })
    .await;
    assert!(!process_gone(child));
    assert!(groups.iter().all(|g| !group_gone(*g)));

    assert_eq!(cancel(&h, run).await, StatusCode::NO_CONTENT);
    h.reaches(run, "cancelled").await;
    wait("the engine's process group is still there", async || {
        groups.iter().all(|g| group_gone(*g)).then_some(())
    })
    .await;
    wait("the command's child is still there", async || {
        process_gone(child).then_some(())
    })
    .await;
    assert_eq!(
        asks(&h).len(),
        1,
        "the stopped worker asked the model again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reclaimed_worker_replays_the_receipt_without_running_the_command_twice() {
    let first = at_once(Reply::Asked(
        vec![call(
            "receipt",
            "bash",
            json!({"command": "echo sent >> receipts; echo delivered-once"}),
        )],
        usage(100, 20),
    ));
    let limited = at_once(Reply::Limited(2));
    let finish = at_once(Reply::Asked(
        vec![call("report", "bash", json!({"command": WRITE_REPORT}))],
        usage(160, 12),
    ));
    let done = at_once(Reply::Stream(
        vec!["Report written.".into()],
        Some(usage(180, 3)),
    ));
    let (h, _gate) = start("live_resume", vec![first, limited, finish, done]).await;
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Keep receipt-mark-7 and finish the report.",
            done_when: r#"{"nonempty_files":["report.md"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("resume").await;
    let _node = h.runner("machine", &token, 1, &[]);
    wait("the same run never finished after the limit", async || {
        (h.run_state(run).await == "proven").then_some(())
    })
    .await;
    let path = h.task_dir("machine", task);
    assert_eq!(
        fs::read_to_string(path.join("work/receipts")).unwrap(),
        "sent\n"
    );
    let requests = asks(&h);
    assert_eq!(requests.len(), 4);
    let resumed = &requests[2].body;
    assert_eq!(
        texts(resumed, &["user"])
            .join(" ")
            .matches("receipt-mark-7")
            .count(),
        1
    );
    assert!(
        texts(resumed, &["tool"])
            .join(" ")
            .contains("delivered-once")
    );
    let db = owner(&h).await;
    let row = db
        .query_one(
            "SELECT attempt, limit_waited > interval '0' FROM goals.runs WHERE task_id = $1",
            &[&task.0],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, i32>(0), 1);
    assert!(row.get::<_, bool>(1));
    assert_eq!(calls_of(&db, run).await.len(), 4);
    let rows = activity(&h, run).await;
    assert_eq!(rows.iter().filter(|r| r["kind"] == "end").count(), 1);
    assert_eq!(rows.last().unwrap()["kind"], "end");
    assert_eq!(usage_totals(&rows, MODEL).last(), Some(&475));
}

/// How far ahead of now the run waits once the gateway gave `reply` to its first request.
async fn limit_wait_of(name: &str, reply: Reply) -> f64 {
    let (h, _gate) = start(name, vec![at_once(reply)]).await;
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Count the lemons.",
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let db = owner(&h).await;
    let waits = "SELECT state, attempt, cause, extract(epoch FROM limit_until - now())::float8
        FROM goals.runs WHERE run_id = $1 AND limit_until IS NOT NULL";
    let (state, attempt, cause, ahead): (String, i32, String, f64) =
        wait("the run does not wait at the limit", async || {
            let row = db.query_opt(waits, &[&run.0]).await.unwrap();
            row.map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        })
        .await;
    assert_eq!(
        (state.as_str(), attempt, cause.as_str()),
        ("queued", 1, "usage limit")
    );
    assert_eq!(asks(&h).len(), 1, "the run asked again before the reset");
    ahead
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limit_answer_from_the_gateway_queues_the_run_until_the_reset_it_names_or_an_hour() {
    let named = limit_wait_of("live_limit_named", Reply::Limited(600)).await;
    assert!((540.0..=600.0).contains(&named), "{named}");
    let quota = json!({"error": {"message": "model gpt-x is out of quota"}}).to_string();
    let unnamed = limit_wait_of("live_limit_unnamed", Reply::Status(429, quota)).await;
    assert!((3540.0..=3600.0).contains(&unnamed), "{unnamed}");
}

// The gateway refuses the core's credential with a 429. The run ends as authentication, is not parked for a reset, and
// the goal line names the cause without the gateway's words (lina#70).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_credential_ends_a_live_worker_as_authentication_and_never_waits_for_a_reset() {
    let refusal = json!({"error": {"message": "invalid_api_key: synthetic-value"}}).to_string();
    let magpie = Magpie::answering(move |req| {
        if is_worker_ask(req) {
            Reply::Status(429, refusal.clone())
        } else {
            Reply::Status(500, "unscripted request".into())
        }
    });
    let (h, _gate) = start_on("live_auth", magpie).await;
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Count the lemons.",
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let db = owner(&h).await;
    let ended = "SELECT r.cause, r.failure_kind, r.limit_until IS NULL, g.line
        FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        WHERE r.run_id = $1 AND r.state = 'unverified'";
    let (cause, kind, unparked, line): (String, Option<String>, bool, String) =
        wait("the run did not end as unverified", async || {
            let row = db.query_opt(ended, &[&run.0]).await.unwrap();
            row.map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        })
        .await;
    assert!(cause.starts_with("authentication"), "{cause}");
    assert_eq!((kind.as_deref(), unparked), (Some("authentication"), true));
    assert!(
        line.contains("authentication") && !line.contains("synthetic-value"),
        "{line}"
    );
    assert_eq!(asks(&h).len(), 1, "the run asked again");
    assert_eq!(
        attempts_of(&db, run).await,
        [(None, Some("sign_in".into()), Some(429), true)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_resumed_after_a_limit_asks_the_model_it_started_on() {
    let wrote = at_once(Reply::Asked(
        vec![call("report", "bash", json!({"command": WRITE_REPORT}))],
        usage(140, 18),
    ));
    let (limited, open_limit) = held(Reply::Limited(2));
    let done = at_once(Reply::Stream(
        vec!["Report written.".into()],
        Some(usage(170, 4)),
    ));
    let (h, _gate) = start("live_resume_model", vec![wrote, limited, done]).await;
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Write the report.",
            done_when: r#"{"nonempty_files":["report.md"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("resume").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let db = owner(&h).await;
    wait("the limited request did not come", async || {
        (asks(&h).len() == 2).then_some(())
    })
    .await;
    wait("the first call is not in the ledger", async || {
        (!calls_of(&db, run).await.is_empty()).then_some(())
    })
    .await;
    db.execute(
        "UPDATE world.agents SET model = 'model-b' WHERE agent_id = 'alpha'",
        &[],
    )
    .await
    .unwrap();
    open_limit.send(()).unwrap();
    wait("the resumed run never finished", async || {
        (!matches!(
            h.run_state(run).await.as_str(),
            "queued" | "running" | "checking"
        ))
        .then_some(())
    })
    .await;
    assert_eq!(h.run_state(run).await, "proven");
    let models: Vec<Value> = asks(&h).iter().map(|r| r.body["model"].clone()).collect();
    assert_eq!(models, [json!(MODEL), json!(MODEL), json!(MODEL)]);
    assert_eq!(calls_of(&db, run).await.len(), 3);
    let left = "SELECT requests FROM goals.runs WHERE run_id = $1";
    let left: Value = db.query_one(left, &[&run.0]).await.unwrap().get(0);
    assert_eq!(left, json!({}), "a resumed run reported each request");
}

/// The node reports nothing once the run is cancelled: the core writes the row of the request the stop broke off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_from_the_app_keeps_the_rows_before_it_and_writes_the_request_it_breaks_off_once()
{
    let steps = vec![
        at_once(Reply::Asked(
            vec![call("c1", "bash", json!({"command": "true"}))],
            usage(120, 30),
        )),
        at_once(Reply::Hold(vec!["Counting the lemons".into()])),
    ];
    let (h, _gate) = start("live_cancel_rows", steps).await;
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Count the lemons.",
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let db = owner(&h).await;
    wait("the second request did not come", async || {
        (asks(&h).len() == 2).then_some(())
    })
    .await;
    let before = calls_of(&db, run).await;
    assert_eq!(before.len(), 1);
    let groups = engine_groups(&h.dir("machine"));
    assert!(!groups.is_empty());
    assert_eq!(cancel(&h, run).await, StatusCode::NO_CONTENT);
    h.reaches(run, "cancelled").await;
    wait("the engine is still there", async || {
        groups.iter().all(|g| group_gone(*g)).then_some(())
    })
    .await;
    let rows = wait("the broken-off request has no row", async || {
        Some(calls_of(&db, run).await).filter(|rows| rows.len() > 1)
    })
    .await;
    assert_eq!((rows.len(), &rows[..1]), (2, &before[..]));
    assert_eq!((rows[1].0.as_str(), rows[1].1.as_str()), (MODEL, "worker"));
    assert!(rows[1].2.is_some_and(|id| Some(id) != before[0].2));
    let want = [(None, None, None, false), (None, None, None, true)];
    assert_eq!(attempts_of(&db, run).await, want);
    let left: Value = db
        .query_one(
            "SELECT requests FROM goals.runs WHERE run_id = $1",
            &[&run.0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, json!({}));
    assert_eq!(asks(&h).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_stopped_at_its_wall_time_records_the_request_it_broke_off() {
    let steps = vec![at_once(Reply::Hold(vec!["Counting the lemons".into()]))];
    let (h, _gate) = start("live_wall", steps).await;
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Count the lemons.",
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &["--wall", "20"]);
    let owner = owner(&h).await;
    wait("the request did not come", async || {
        (asks(&h).len() == 1).then_some(())
    })
    .await;
    assert!(calls_of(&owner, run).await.is_empty());
    wait("the run did not end at its wall time", async || {
        (!matches!(h.run_state(run).await.as_str(), "queued" | "running")).then_some(())
    })
    .await;
    let rows = calls_of(&owner, run).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].0.as_str(), rows[0].1.as_str()), (MODEL, "worker"));
    assert_eq!(attempts_of(&owner, run).await, [(None, None, None, false)]);
}

/// The runtime lives outside the system folders and needs its own `lib`, as a Node.js under `/opt/node` does (lina#1788).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_and_its_check_run_a_runtime_installed_outside_the_system_folders_by_name() {
    let name = ["node", "bun", "npm", "npx", "python3"]
        .into_iter()
        .find(|n| {
            !["/usr/bin", "/bin"]
                .iter()
                .any(|d| Path::new(d).join(n).exists())
        })
        .expect("an approved runtime the system folders lack");
    let work = format!(
        "{name} --test > report.md; command -v orchard-tool > leaked; printf 'result: done\\nstands: The tests pass.\\nnext: Nothing.\\nartifacts: report.md\\n' > RESULT.md"
    );
    let steps = vec![
        at_once(Reply::Asked(
            vec![call("c1", "bash", json!({"command": work}))],
            usage(140, 18),
        )),
        at_once(Reply::Stream(
            vec!["Tests run.".into()],
            Some(usage(170, 4)),
        )),
    ];
    let (h, _gate) = start("live_runtime", steps).await;
    let installed = h.scratch.0.join("opt/runtime");
    fs::create_dir_all(installed.join("bin")).unwrap();
    fs::create_dir_all(installed.join("lib")).unwrap();
    fs::write(installed.join("lib/summary"), "pass 1\n").unwrap();
    super::write_executable(
        &installed.join("bin").join(name),
        "#!/bin/sh\n[ \"$1\" = --test ] && cat \"$(dirname \"$(readlink -f \"$0\")\")/../lib/summary\"\n",
    );
    std::os::unix::fs::symlink(installed.join("bin").join(name), h.bin.join(name)).unwrap();
    let done_when =
        json!({"command": {"argv": [name, "--test"], "timeout_secs": 30, "stdout": "^pass 1"}})
            .to_string();
    super::write_executable(&h.bin.join("orchard-tool"), "#!/bin/sh\n");
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Run the tests.",
            done_when: &done_when,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    wait("the run never finished", async || {
        (!matches!(
            h.run_state(run).await.as_str(),
            "queued" | "running" | "checking"
        ))
        .then_some(())
    })
    .await;
    let work = h.task_dir("machine", task).join("work");
    assert_eq!(
        fs::read_to_string(work.join("report.md")).unwrap(),
        "pass 1\n"
    );
    assert_eq!(
        fs::read_to_string(work.join("leaked")).unwrap(),
        "",
        "only approved runtimes reach the worker"
    );
    assert_eq!(h.run_state(run).await, "proven");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_worker_keeps_the_result_it_wrote_before_the_limit() {
    let wrote = at_once(Reply::Asked(
        vec![call("report", "bash", json!({"command": WRITE_REPORT}))],
        usage(140, 18),
    ));
    let limited = at_once(Reply::Limited(2));
    let done = at_once(Reply::Stream(
        vec!["Report written.".into()],
        Some(usage(170, 4)),
    ));
    let (h, _gate) = start("live_resume_result", vec![wrote, limited, done]).await;
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Write the report.",
            done_when: r#"{"nonempty_files":["report.md"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("resume").await;
    let _node = h.runner("machine", &token, 1, &[]);
    wait("the resumed run never finished", async || {
        (!matches!(
            h.run_state(run).await.as_str(),
            "queued" | "running" | "checking"
        ))
        .then_some(())
    })
    .await;
    assert_eq!(h.run_state(run).await, "proven");
    let requests = asks(&h);
    assert_eq!(requests.len(), 3, "the resumed engine wrote nothing again");
    let work = h.task_dir("machine", task).join("work");
    assert!(
        fs::read_to_string(work.join("RESULT.md"))
            .unwrap()
            .starts_with("result: done")
    );
    assert_eq!(
        fs::read_to_string(work.join("report.md")).unwrap(),
        "Lemons: 3\n"
    );
}

/// What the scripted provider saw of one chat request of a worker run: its size, whether it was the run's own request or
/// a summary of the engine's compaction, and whether the provider refused it as too long.
#[derive(Clone, Copy, Debug)]
struct Seen {
    tokens: usize,
    summary: bool,
    refused: bool,
}

/// A provider's count, near enough to the engine's: a quarter of the characters of the messages and tools it is sent.
fn tokens_of(body: &Value) -> usize {
    json!([body["messages"], body["tools"]]).to_string().len() / 4
}

/// How many notes the task reads: each is about [`NOTE_TOKENS`], so together they are longer than [`PROVIDER_WINDOW`].
const NOTES: u32 = 24;
const NOTE_TOKENS: usize = 5_000;

/// A provider that refuses a request longer than `window` as a provider does, and a worker that runs one command per
/// request, each printing one of [`NOTES`] long notes, and then writes its report.
fn windowed(window: usize, seen: Arc<Mutex<Vec<Seen>>>) -> Magpie {
    let (mut notes, mut reported) = (0, false);
    Magpie::answering(move |req| {
        if !req.path.ends_with("/chat/completions") {
            return Reply::Status(500, "unscripted request".into());
        }
        let (tokens, summary) = (tokens_of(&req.body), !is_worker_ask(req));
        let refused = tokens > window;
        seen.lock().unwrap().push(Seen {
            tokens,
            summary,
            refused,
        });
        if refused {
            let message = format!(
                "This model's maximum context length is {window} tokens. However, your messages resulted in {tokens} tokens."
            );
            let error = json!({"error": {"message": message, "type": "invalid_request_error", "code": "context_length_exceeded"}});
            return Reply::Status(400, error.to_string());
        }
        let usage = usage(tokens as u64, 10);
        if summary {
            return Reply::Stream(
                vec!["The worker is reading the build notes one by one.".into()],
                Some(usage),
            );
        }
        match notes {
            NOTES if reported => Reply::Stream(vec!["Report written.".into()], Some(usage)),
            NOTES => {
                reported = true;
                Reply::Asked(
                    vec![call("report", "bash", json!({"command": WRITE_REPORT}))],
                    usage,
                )
            }
            _ => {
                notes += 1;
                let command = format!(
                    "echo {notes} >> notes; printf 'note {notes}: '; yes 'the build log line.' | head -n 1000"
                );
                Reply::Asked(
                    vec![call(
                        &format!("note-{notes}"),
                        "bash",
                        json!({"command": command}),
                    )],
                    usage,
                )
            }
        }
    })
}

/// Runs the note-reading task on a worker whose agent has `agent_window` tokens, against a provider that refuses a
/// request over `provider_window`. Returns what the provider saw, the run's ledger rows (purpose, request id, turn id),
/// and the numbers of the notes its commands wrote, in order.
async fn compacting_run(
    name: &str,
    agent_window: i32,
    provider_window: usize,
) -> (Vec<Seen>, Vec<(String, Option<Uuid>, Option<Uuid>)>, String) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (h, _gate) = start_on(name, windowed(provider_window, Arc::clone(&seen))).await;
    let owner = owner(&h).await;
    owner
        .execute(
            "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
            &[&agent_window],
        )
        .await
        .unwrap();
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Read every build note, then write the report.",
            done_when: r#"{"nonempty_files":["report.md"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    h.reaches(run, "proven").await;
    let rows = owner
        .query(
            "SELECT purpose, request_id, turn_id FROM public.model_calls WHERE run_id = $1 ORDER BY call_id",
            &[&run.0],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let notes = fs::read_to_string(h.task_dir("machine", task).join("work/notes")).unwrap();
    let seen = seen.lock().unwrap().clone();
    (seen, rows, notes)
}

/// Each request the provider saw is one ledger row of the run, a summary's with the purpose `summary` and the run's own
/// with `worker`, and each note's command ran once.
fn ledgered_once(seen: &[Seen], rows: &[(String, Option<Uuid>, Option<Uuid>)], notes: &str) {
    let summaries = seen.iter().filter(|s| s.summary).count();
    assert!(summaries > 0, "the run never compacted: {seen:?}");
    let count = |purpose: &str| rows.iter().filter(|r| r.0 == purpose).count();
    assert_eq!(
        (count("worker"), count("summary"), rows.len()),
        (seen.len() - summaries, summaries, seen.len()),
        "{rows:?} {seen:?}"
    );
    let mut ids: Vec<Uuid> = rows.iter().map(|r| r.1.unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), rows.len());
    assert!(rows.iter().all(|r| r.2.is_none()), "{rows:?}");
    let ran: Vec<u32> = notes.lines().map(|n| n.parse().unwrap()).collect();
    assert_eq!(ran, (1..=NOTES).collect::<Vec<_>>());
}

const PROVIDER_WINDOW: usize = 100_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_on_a_task_longer_than_its_window_compacts_and_finishes_with_no_request_over_it() {
    let (seen, rows, notes) = compacting_run("live_compacts", 100_000, PROVIDER_WINDOW).await;
    assert!(seen.iter().all(|s| s.tokens <= PROVIDER_WINDOW), "{seen:?}");
    assert!(
        seen[0].tokens + NOTES as usize * NOTE_TOKENS > PROVIDER_WINDOW,
        "the task fit the window: {seen:?}"
    );
    ledgered_once(&seen, &rows, &notes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_whose_request_the_provider_refuses_as_too_long_compacts_and_sends_it_again() {
    let (seen, rows, notes) = compacting_run("live_refused", 200_000, PROVIDER_WINDOW).await;
    let refused: Vec<usize> = (0..seen.len()).filter(|i| seen[*i].refused).collect();
    assert!(!refused.is_empty(), "{seen:?}");
    for i in refused {
        assert!(
            !seen[i].summary && seen.get(i + 1).is_some_and(|next| next.summary),
            "{seen:?}"
        );
    }
    ledgered_once(&seen, &rows, &notes);
}

#[path = "browser_kit.rs"]
mod browser_kit;
#[path = "code_kit.rs"]
mod code_kit;
#[path = "operations_kit.rs"]
mod operations_kit;
#[path = "research_kit.rs"]
mod research_kit;

#[cfg(target_os = "linux")]
mod write_grant {
    use super::*;
    use crate::upkeep::{allowed_write, settled};

    async fn approved(
        name: &str,
        commands: &[&str],
    ) -> (Harness, Scratch, String, TaskId, RunId, PathBuf, Scratch) {
        let site = Scratch::new(&format!("{name}-site"));
        let directory = fs::canonicalize(&site.0).unwrap().join("site");
        fs::create_dir(&directory).unwrap();
        let target = directory.join("page.txt");
        fs::write(&target, "before").unwrap();
        let steps = commands
            .iter()
            .enumerate()
            .flat_map(|(n, command)| {
                let command = command.replace("$PAGE", &format!("'{}'", target.display()));
                [
                    at_once(Reply::Asked(
                        vec![call(
                            &format!("write{n}"),
                            "bash",
                            json!({"command": command}),
                        )],
                        usage(100, 20),
                    )),
                    at_once(Reply::Stream(vec!["Finished.".into()], Some(usage(120, 3)))),
                ]
            })
            .collect();
        let (h, gate) = start(name, steps).await;
        let (machine, token) = h.join("box").await;
        let (task, run) = queue_engine(
            &h,
            TaskOpts {
                brief: "Update the page.",
                ..Default::default()
            },
        )
        .await;
        allowed_write(&h.store, machine, task, target.to_str().unwrap()).await;
        (h, gate, token, task, run, target, site)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_the_approved_engine_run_can_update_the_page() {
        let (h, _gate, token, task, first, target, _site) = approved(
            "live_page_once",
            &[
                "printf first > $PAGE",
                "if printf second > $PAGE; then echo written; else echo refused; fi > verdict",
            ],
        )
        .await;
        let _node = h.runner("machine", &token, 1, &[]);
        settled(&h.store, first).await;
        assert_eq!(fs::read_to_string(&target).unwrap(), "first");
        let next = h
            .queue_run(task, "Update the page again.", Some("lina-engine"))
            .await;
        settled(&h.store, next).await;
        assert_eq!(
            fs::read_to_string(h.task_dir("machine", task).join("work/verdict")).unwrap(),
            "refused\n"
        );
        assert_eq!(fs::read_to_string(target).unwrap(), "first");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn changing_the_approved_parent_before_launch_preserves_both_pages() {
        let (h, _gate, token, task, run, target, site) =
            approved("live_page_changed", &["printf changed > $PAGE"]).await;
        let original = site.0.join("original");
        let replacement = site.0.join("replacement");
        fs::rename(target.parent().unwrap(), &original).unwrap();
        fs::create_dir(&replacement).unwrap();
        fs::write(replacement.join("page.txt"), "untouched").unwrap();
        std::os::unix::fs::symlink(&replacement, target.parent().unwrap()).unwrap();
        let _node = h.runner("machine", &token, 1, &[]);
        settled(&h.store, run).await;
        let log = fs::read_to_string(h.task_dir("machine", task).join("log.txt")).unwrap();
        assert!(
            log.contains(&format!(
                "the allowed path {} is not where it was checked",
                target.display()
            )),
            "{log}"
        );
        assert!(asks(&h).is_empty());
        assert_eq!(
            fs::read_to_string(original.join("page.txt")).unwrap(),
            "before"
        );
        assert_eq!(fs::read_to_string(target).unwrap(), "untouched");
    }

    async fn stopped(name: &str, lost: bool) {
        let (h, _gate, token, task, run, target, _site) = approved(name, &["printf started > $PAGE && (sleep 300 & echo $! > sleeper.pid; wait; printf late > $PAGE)"]).await;
        let _node = h.runner("machine", &token, 1, &[]);
        let sleeper = h.task_dir("machine", task).join("work/sleeper.pid");
        let child: i32 = wait("the granted command did not start", async || {
            fs::read_to_string(&sleeper).ok()?.trim().parse().ok()
        })
        .await;
        assert_eq!(fs::read_to_string(&target).unwrap(), "started");
        let groups = engine_groups(&h.dir("machine"));
        assert!(!groups.is_empty() && !process_gone(child));
        if lost {
            crate::shared(&h.store, async |tx| {
                // Match run_renew's lock order and keep renewal out until run_lost commits.
                tx.execute("SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))", &[]).await?;
                tx.execute("UPDATE goals.runs SET lease_until = now() - interval '1 minute' WHERE run_id = $1", &[&run.0]).await?;
                assert!(lina_core::goals::run_lost(tx, run).await?);
                Ok(())
            }).await;
            assert_eq!(h.reaches(run, "rejected").await.0, "lost");
        } else {
            assert_eq!(cancel(&h, run).await, StatusCode::NO_CONTENT);
            h.reaches(run, "cancelled").await;
        }
        wait("the granted process survived", async || {
            (groups.iter().all(|g| group_gone(*g)) && process_gone(child)).then_some(())
        })
        .await;
        assert_eq!(fs::read_to_string(target).unwrap(), "started");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_ends_the_granted_writer() {
        stopped("live_page_cancel", false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claim_loss_ends_the_granted_writer() {
        stopped("live_page_lost", true).await;
    }
}
