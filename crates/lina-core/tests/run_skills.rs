#[expect(
    dead_code,
    reason = "this test uses the stand-in, its scratch folder and the runner only"
)]
mod lina_runner;
use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test starts its core with a LINA_HOME only")]
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{
    self, GoalId, Needs, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind, TaskNeeds,
};
use lina_runner::{Scratch, git};
use magpie::Magpie;
use serde_json::{Value, json};
use server::Core;
use uuid::Uuid;

/// Short, so the runner polls about every 0.7 seconds.
const LEASE: &str = "2";

/// The stand-in `claude`: a run, in a task's work/, saves the first line of its input, which holds its prompt, beside
/// it; the runner's proof, in a folder of its own, runs as shell.
const SAVES_PROMPT: &str = "#!/bin/sh
case $PWD in
    */work) exec head -n 1 > ../prompt.txt ;;
    *) exec /bin/sh -e ;;
esac
";

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// A store with alpha, and a magpie nothing asks.
async fn core_and_store(name: &str) -> (support::Database, Store, Magpie) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store, Magpie::start(Vec::new()))
}

/// A core whose LINA home is `home`, so its skills folder is `home/skills`.
fn core(database: &support::Database, magpie: &Magpie, home: &Path) -> Core {
    let vars = [("LINA_HOME", home.to_str().unwrap())];
    Core::launch(database, magpie, &vars, &["--lease", LEASE])
}

/// Writes a file of the skills folder of `home`.
fn skill_file(home: &Path, path: &str, content: &str) {
    let path = home.join("skills").join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// A task of this kind that names these skills, in a goal of its own, with its queued run.
async fn queued_task(store: &Store, kind: TaskKind, skills: &[&str]) -> (TaskId, RunId) {
    queued_needing(store, kind, skills, Needs::default()).await
}

/// [`queued_task`], whose task has needs of its own.
async fn queued_needing(
    store: &Store,
    kind: TaskKind,
    skills: &[&str],
    needs: Needs,
) -> (TaskId, RunId) {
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
        let goal: GoalId = work::goal_open(
            transaction,
            &owner,
            conversation,
            "ship",
            "do it",
            None,
            None,
        )
        .await?;
        let task = NewTask {
            title: "ship".to_owned(),
            purpose: "ship".to_owned(),
            done_when: "it is shipped".to_owned(),
            kind,
            brief: "ship it".to_owned(),
            skills: skills.iter().map(|&skill| skill.to_owned()).collect(),
            tool: None,
            after: Vec::new(),
            needs: TaskNeeds::own(needs),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief: "ship it",
            started_by: StartedBy::Plan,
            tool: None,
        };
        let run = work::run_queue(transaction, task, new).await?.unwrap();
        Ok((task, run))
    })
    .await
}

/// What a scripted machine says it has.
fn facts() -> Value {
    json!({"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "gpus": [], "permissions": [], "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true})
}

/// A joined machine's token.
async fn machine(store: &Store, name: &str) -> String {
    let token = format!("synthetic-token-{name}");
    shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        work::machine_invite(transaction, name, &keeper, name, Duration::from_secs(600)).await?;
        work::machine_join(transaction, name, &token).await
    })
    .await;
    token
}

/// The run's cause, once it is in `state`.
async fn reaches(store: &Store, run: RunId, state: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let row = shared(store, async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT state, cause FROM work.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?)
        })
        .await;
        let now: String = row.get(0);
        if now == state {
            return row.get(1);
        }
        assert!(Instant::now() < deadline, "the run is still {now}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Every file under `folder`, however deep.
fn files(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            found.extend(files(&entry.path()));
        } else {
            found.push(entry.path());
        }
    }
    found
}

#[tokio::test]
async fn a_run_finds_the_skills_its_task_names_in_its_tool_s_folder() {
    let (database, store, magpie) = core_and_store("skills_named").await;
    let scratch = Scratch::new("skills-named");
    let home = scratch.0.join("core");
    skill_file(
        &home,
        "cat/alpha/SKILL.md",
        "---\nname: alpha\n---\nAlpha.\n",
    );
    skill_file(&home, "cat/alpha/notes/x.md", "a note of alpha\n");
    skill_file(&home, "beta/SKILL.md", "---\nname: beta\n---\nBeta.\n");
    let origin = lina_runner::origin(&scratch.0);
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (task, run) = queued_task(&store, code, &["alpha", "beta"]).await;
    let token = machine(&store, "only").await;
    let core = core(&database, &magpie, &home);
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "claude", SAVES_PROMPT);
    let folder = scratch.0.join("machine");
    let runner_home = lina_runner::home(&folder);
    fs::create_dir_all(&runner_home).unwrap();
    assert_eq!(files(&runner_home), Vec::<PathBuf>::new());
    let _runner = lina_runner::Runner::start(&folder, &core, &token, 1, &bin, &[]);

    assert_eq!(reaches(&store, run, "checking").await, "exit");
    let task_folder = folder.join("tasks").join(task.0.to_string());
    let work = task_folder.join("work");
    let rendered = work.join(".claude/skills");
    assert!(rendered.join("lina-alpha/SKILL.md").is_file());
    assert!(rendered.join("lina-beta/SKILL.md").is_file());
    assert_eq!(
        fs::read_to_string(rendered.join("lina-alpha/notes/x.md")).unwrap(),
        "a note of alpha\n"
    );
    let prompt = fs::read_to_string(task_folder.join("prompt.txt")).unwrap();
    assert!(prompt.contains("lina-alpha"), "{prompt}");
    assert!(prompt.contains("lina-beta"), "{prompt}");
    assert_eq!(git(&work, &["status", "--porcelain"]), "");
    assert_eq!(files(&runner_home), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_called_skill_comes_along_and_a_missing_one_stops_the_run() {
    let (database, store, magpie) = core_and_store("skills_called").await;
    let scratch = Scratch::new("skills-called");
    let home = scratch.0.join("core");
    skill_file(
        &home,
        "alpha/SKILL.md",
        "---\nname: alpha\nmetadata:\n  hermes:\n    related_skills: [gamma]\n---\n",
    );
    skill_file(&home, "gamma/SKILL.md", "---\nname: gamma\n---\n");
    let other = || TaskKind::Other { doer: None };
    // Queued first, so the machine's one slot is offered it first.
    let (missing_task, missing) = queued_task(&store, other(), &["nope"]).await;
    let (task, run) = queued_task(&store, other(), &["alpha"]).await;
    let token = machine(&store, "only").await;
    let core = core(&database, &magpie, &home);
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "claude", SAVES_PROMPT);
    let folder = scratch.0.join("machine");
    let _runner = lina_runner::Runner::start(&folder, &core, &token, 1, &bin, &[]);

    let cause = reaches(&store, missing, "unverified").await;
    assert!(cause.contains("nope"), "{cause}");
    // The tool ran and left no RESULT.md, which is why the core cannot verify this one.
    reaches(&store, run, "unverified").await;
    let tasks = folder.join("tasks");
    let rendered = tasks.join(format!("{}/work/.claude/skills", task.0));
    assert!(rendered.join("lina-alpha/SKILL.md").is_file());
    assert!(rendered.join("lina-gamma/SKILL.md").is_file());
    assert!(!tasks.join(missing_task.0.to_string()).exists());
}

#[tokio::test]
async fn every_tool_is_given_the_same_version_of_a_skill() {
    let (database, store, magpie) = core_and_store("skills_version").await;
    let scratch = Scratch::new("skills-version");
    let home = scratch.0.join("core");
    skill_file(&home, "alpha/SKILL.md", "---\nname: alpha\n---\n");
    let other = || TaskKind::Other { doer: None };
    queued_task(&store, other(), &["alpha"]).await;
    queued_task(&store, other(), &["alpha"]).await;
    let first = machine(&store, "first").await;
    let second = machine(&store, "second").await;
    let core = core(&database, &magpie, &home);
    let client = reqwest::Client::new();
    let poll = async |token: &str, tool: &str| -> Value {
        let url = format!("{}/api/lina/runner/poll", lina_runner::base(&core));
        let body = json!({"room": 1, "tools": [tool], "claims": [], "facts": facts()});
        let response = client.post(url).bearer_auth(token).json(&body);
        let mut answer: Value = response.send().await.unwrap().json().await.unwrap();
        assert_eq!(answer["run"]["tool"], tool, "{answer}");
        answer["run"]["skills"].take()
    };

    let codex = poll(&first, "codex").await;
    let claude = poll(&second, "claude").await;
    assert!(codex["version"].is_string(), "{codex}");
    assert_eq!(codex, claude);
}

#[tokio::test]
async fn an_executable_skill_file_can_be_run_and_a_plain_one_cannot() {
    let (database, store, magpie) = core_and_store("skills_exec").await;
    let scratch = Scratch::new("skills-exec");
    let home = scratch.0.join("core");
    skill_file(&home, "alpha/SKILL.md", "---\nname: alpha\n---\n");
    skill_file(&home, "alpha/scripts/helper", "#!/bin/sh\necho ran\n");
    skill_file(&home, "alpha/notes.md", "plain\n");
    let source = home.join("skills/alpha/scripts/helper");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
    let (task, run) = queued_task(&store, TaskKind::Other { doer: None }, &["alpha"]).await;
    let token = machine(&store, "only").await;
    let core = core(&database, &magpie, &home);
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "claude", SAVES_PROMPT);
    let folder = scratch.0.join("machine");
    let _runner = lina_runner::Runner::start(&folder, &core, &token, 1, &bin, &[]);

    reaches(&store, run, "unverified").await;
    let rendered = folder
        .join("tasks")
        .join(task.0.to_string())
        .join("work/.claude/skills/lina-alpha");
    let helper = rendered.join("scripts/helper");
    let ran = Command::new(&helper).output().unwrap();
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(ran.stdout, b"ran\n");
    let plain = fs::metadata(rendered.join("notes.md"))
        .unwrap()
        .permissions();
    assert_eq!(plain.mode() & 0o111, 0);
}

#[tokio::test]
async fn a_run_is_given_only_the_skills_its_agent_s_role_may_start() {
    let (database, store, magpie) = core_and_store("skills_role").await;
    database.lina_core(&["agent", "set", "alpha", "--role", "builder"]);
    let scratch = Scratch::new("skills-role");
    let home = scratch.0.join("core");
    skill_file(
        &home,
        "ship/SKILL.md",
        "---\nname: ship\nroles: [builder]\n---\n",
    );
    skill_file(
        &home,
        "assemble/SKILL.md",
        "---\nname: assemble\nroles: [builder]\nmetadata:\n  hermes:\n    related_skills: [critique-plan]\n---\n",
    );
    skill_file(
        &home,
        "critique-plan/SKILL.md",
        "---\nname: critique-plan\ndisable-model-invocation: true\n---\n",
    );
    skill_file(
        &home,
        "plan-only/SKILL.md",
        "---\nname: plan-only\nroles: [planner]\n---\n",
    );
    let profile = home.join("profiles/alpha/skills");
    fs::create_dir_all(profile.join("ship")).unwrap();
    fs::write(
        profile.join("ship/SKILL.md"),
        "---\nname: ship\ndisable-model-invocation: true\n---\n",
    )
    .unwrap();
    fs::create_dir_all(profile.join("critique-plan")).unwrap();
    fs::write(
        profile.join("critique-plan/SKILL.md"),
        "---\nname: critique-plan\nroles: [builder]\n---\n",
    )
    .unwrap();
    let other = || TaskKind::Other { doer: None };
    let (person_task, person) = queued_task(&store, other(), &["critique-plan"]).await;
    let (called_task, called) = queued_task(&store, other(), &["assemble"]).await;
    let (other_task, other_role) = queued_task(&store, other(), &["plan-only"]).await;
    let (open_task, open) = queued_task(&store, other(), &["ship"]).await;
    let token = machine(&store, "only").await;
    let core = core(&database, &magpie, &home);
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "claude", SAVES_PROMPT);
    let folder = scratch.0.join("machine");
    let _runner = lina_runner::Runner::start(&folder, &core, &token, 1, &bin, &[]);

    let tasks = folder.join("tasks");
    let stopped = async |run: RunId, task: TaskId, skill: &str| {
        let cause = reaches(&store, run, "unverified").await;
        assert!(cause.contains(skill), "{cause}");
        assert!(!tasks.join(task.0.to_string()).exists());
    };
    stopped(person, person_task, "critique-plan").await;
    stopped(called, called_task, "critique-plan").await;
    stopped(other_role, other_task, "plan-only").await;
    reaches(&store, open, "unverified").await;
    let rendered = tasks.join(format!("{}/work/.claude/skills", open_task.0));
    assert!(rendered.join("lina-ship/SKILL.md").is_file());
    assert!(!rendered.join("lina-critique-plan").exists());
}

#[tokio::test]
async fn a_skill_that_gains_a_need_while_a_run_waits_is_joined_again_before_the_match() {
    let (database, store, magpie) = core_and_store("skills_needs").await;
    let scratch = Scratch::new("skills-needs");
    let home = scratch.0.join("core");
    let screen = |needs: &str| {
        let text = format!("---\nname: screen\n{needs}---\n");
        skill_file(&home, "screen/SKILL.md", &text);
    };
    screen("");
    let steady = || Needs {
        steady: true,
        ..Needs::default()
    };
    let other = || TaskKind::Other { doer: None };
    let (task, run) = queued_needing(&store, other(), &["screen"], steady()).await;
    let token = machine(&store, "only").await;
    let core = core(&database, &magpie, &home);
    let client = reqwest::Client::new();
    let poll = async |os: &str, steady: bool| -> Value {
        let url = format!("{}/api/lina/runner/poll", lina_runner::base(&core));
        let mut facts = facts();
        facts["os"] = json!(os);
        facts["steady"] = json!(steady);
        let body = json!({"room": 1, "tools": ["claude"], "claims": [], "facts": facts});
        let response = client.post(url).bearer_auth(&token).json(&body);
        let mut answer: Value = response.send().await.unwrap().json().await.unwrap();
        answer["run"].take()
    };
    let needs = async || -> Value {
        shared(&store, async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT needs FROM work.tasks WHERE task_id = $1",
                    &[&task.0],
                )
                .await?
                .get(0))
        })
        .await
    };
    // The task's work events, which tell connected clients to read its runs' `no_machine` again.
    let events = async || -> i64 {
        shared(&store, async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.events
                     WHERE source = 'work' AND kind = 'task' AND id = $1",
                    &[&task.0.to_string()],
                )
                .await?
                .get(0))
        })
        .await
    };
    let planned = events().await;

    assert_eq!(poll("linux", false).await, Value::Null);
    let before = needs().await;
    assert!(before["skills"].is_string(), "{before}");
    assert_eq!(before["joined"], json!({"steady": true}));
    assert_eq!(
        events().await,
        planned,
        "a new version alone changes no reading"
    );

    screen("needs:\n  os: macos\n");
    // A machine that met every need the run had before the skill gained one.
    assert_eq!(poll("linux", true).await, Value::Null);
    reaches(&store, run, "queued").await;
    let after = needs().await;
    assert_eq!(after["joined"], json!({"os": "macos", "steady": true}));
    assert_eq!(after["own"], json!({"steady": true}));
    assert_ne!(after["skills"], before["skills"]);
    assert_eq!(events().await, planned + 1);

    let given = poll("macos", true).await;
    assert_eq!(given["skills"]["version"], after["skills"], "{given}");
    reaches(&store, run, "running").await;

    let (_, refused) = queued_task(&store, other(), &["screen"]).await;
    screen("needs:\n  os: plan9\n");
    poll("macos", true).await;
    let cause = reaches(&store, refused, "unverified").await;
    assert!(cause.starts_with("skills:"), "{cause}");
    assert!(cause.contains("screen"), "{cause}");
}

#[tokio::test]
async fn a_run_that_names_skills_waits_while_the_skills_folder_cannot_be_read() {
    let (database, store, magpie) = core_and_store("skills_unread").await;
    let scratch = Scratch::new("skills-unread");
    let home = scratch.0.join("core");
    skill_file(&home, "screen/SKILL.md", "---\nname: screen\n---\n");
    let (_, run) = queued_task(&store, TaskKind::Other { doer: None }, &["screen"]).await;
    let token = machine(&store, "only").await;
    let core = core(&database, &magpie, &home);
    let client = reqwest::Client::new();
    let poll = async |os: &str| -> Value {
        let url = format!("{}/api/lina/runner/poll", lina_runner::base(&core));
        let mut facts = facts();
        facts["os"] = json!(os);
        let body = json!({"room": 1, "tools": ["claude"], "claims": [], "facts": facts});
        let response = client.post(url).bearer_auth(&token).json(&body);
        let mut answer: Value = response.send().await.unwrap().json().await.unwrap();
        answer["run"].take()
    };
    // The skill gains a need while a file of it cannot be read, as during an update of the folder.
    skill_file(
        &home,
        "screen/SKILL.md",
        "---\nname: screen\nneeds:\n  os: macos\n---\n",
    );
    skill_file(&home, "screen/notes.md", "notes\n");
    let notes = home.join("skills/screen/notes.md");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o000)).unwrap();

    assert_eq!(poll("linux").await, Value::Null);
    let state: String = shared(&store, async |transaction| {
        let sql = "SELECT state FROM work.runs WHERE run_id = $1";
        Ok(transaction.query_one(sql, &[&run.0]).await?.get(0))
    })
    .await;
    assert_eq!(state, "queued");

    fs::set_permissions(&notes, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(poll("linux").await, Value::Null);
    assert_ne!(poll("macos").await, Value::Null);
    reaches(&store, run, "running").await;
}
