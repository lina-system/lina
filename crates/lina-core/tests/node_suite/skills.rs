//! Skill delivery, role gating, skill needs joining, and unreadable-folder tests.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use lina_core::goals::{Needs, RunId, TaskId, TaskKind};
use lina_core::store::Store;
use serde_json::{Value, json};

use super::lina_node::{self, Runner, Scratch, git};
use super::magpie::Magpie;
use super::server::Core;
use super::support::Database;
use super::{
    LEASE, ScriptedRunner, TaskOpts, env, facts, join_machine, queue_one, reaches, run_state,
    shared,
};

const SAVES_PROMPT: &str = "#!/bin/sh
case $PWD in
    */work) exec head -n 1 > ../prompt.txt ;;
    *) exec /bin/sh -e ;;
esac
";

struct SkillCtx {
    _db: Database,
    _magpie: Magpie,
    store: Store,
    scratch: Scratch,
    home: PathBuf,
    core: Core,
    folder: PathBuf,
}

impl SkillCtx {
    async fn new(db_name: &str, role: Option<&str>) -> Self {
        let (db, store, magpie) = env(db_name).await;
        if let Some(r) = role {
            db.lina_core(&["agent", "set", "alpha", "--role", r]);
        }
        let scratch = Scratch::new(db_name);
        let home = scratch.0.join("core");
        let core = Core::launch(
            &db,
            &magpie,
            &[("LINA_HOME", home.to_str().unwrap())],
            &["--lease", LEASE],
        );
        let folder = scratch.0.join("machine");
        Self {
            _db: db,
            _magpie: magpie,
            store,
            scratch,
            home,
            core,
            folder,
        }
    }
    fn skill(&self, path: &str, content: &str) {
        let p = self.home.join("skills").join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }
    fn other() -> TaskKind {
        TaskKind::Other { doer: None }
    }
    async fn queue_needs(&self, kind: TaskKind, skills: &[&str], needs: Needs) -> (TaskId, RunId) {
        let opts = TaskOpts {
            title: "ship",
            purpose: "ship",
            done_when: "it is shipped",
            kind,
            brief: "ship it",
            skills,
            needs,
            ..Default::default()
        };
        let (_, t, r) = queue_one(&self.store, "ship", opts).await;
        (t, r)
    }
    async fn queue(&self, kind: TaskKind, skills: &[&str]) -> (TaskId, RunId) {
        self.queue_needs(kind, skills, Needs::default()).await
    }
    async fn join(&self, name: &str) -> String {
        join_machine(&self.store, name).await.1
    }
    fn start_saves_prompt(&self, token: &str) -> Runner {
        let bin = self.scratch.0.join("bin");
        fs::create_dir_all(&bin).unwrap();
        lina_node::install(&bin, "claude", SAVES_PROMPT);
        Runner::start(&self.folder, &self.core, token, 1, &bin, &[])
    }
    async fn reaches(
        &self,
        run: RunId,
        state: &str,
    ) -> (String, Option<i32>, Option<String>, Option<String>) {
        reaches(&self.store, run, state).await
    }
    fn scripted(&self, token: &str) -> ScriptedRunner {
        ScriptedRunner::of(&self.core, token)
    }
}

fn files_in(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            found.extend(files_in(&entry.path()));
        } else {
            found.push(entry.path());
        }
    }
    found
}

async fn poll_os(m: &ScriptedRunner, os: &str, steady: bool) -> Value {
    let mut f = facts();
    f["os"] = json!(os);
    f["steady"] = json!(steady);
    m.poll_with(1, &[], &f).await["run"].take()
}

#[tokio::test]
async fn a_run_finds_the_skills_its_task_names_in_its_tool_s_folder() {
    let c = SkillCtx::new("skills_named", None).await;
    c.skill("cat/alpha/SKILL.md", "---\nname: alpha\n---\nAlpha.\n");
    c.skill("cat/alpha/notes/x.md", "a note of alpha\n");
    c.skill("beta/SKILL.md", "---\nname: beta\n---\nBeta.\n");
    let origin = lina_node::origin(&c.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.to_str().unwrap().into(),
        base: None,
    };
    let (task, run) = c.queue(kind, &["alpha", "beta"]).await;
    let token = c.join("only").await;
    let runner_home = lina_node::home(&c.folder);
    fs::create_dir_all(&runner_home).unwrap();
    assert_eq!(files_in(&runner_home), Vec::<PathBuf>::new());
    let _runner = c.start_saves_prompt(&token);

    assert_eq!(
        c.reaches(run, "rejected").await.0,
        "exit: no branch head was pushed"
    );
    let tf = c.folder.join("tasks").join(task.0.to_string());
    let work = tf.join("work");
    let rendered = work.join(".claude/skills");
    assert!(rendered.join("lina-alpha/SKILL.md").is_file());
    assert!(rendered.join("lina-beta/SKILL.md").is_file());
    assert_eq!(
        fs::read_to_string(rendered.join("lina-alpha/notes/x.md")).unwrap(),
        "a note of alpha\n"
    );
    let prompt = fs::read_to_string(tf.join("prompt.txt")).unwrap();
    assert!(
        prompt.contains("lina-alpha") && prompt.contains("lina-beta"),
        "{prompt}"
    );
    assert_eq!(git(&work, &["status", "--porcelain"]), "");
    assert_eq!(files_in(&runner_home), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_called_skill_comes_along_and_a_missing_one_stops_the_run() {
    let c = SkillCtx::new("skills_called", None).await;
    c.skill(
        "alpha/SKILL.md",
        "---\nname: alpha\nmetadata:\n  hermes:\n    related_skills: [gamma]\n---\n",
    );
    c.skill("gamma/SKILL.md", "---\nname: gamma\n---\n");
    let (missing_task, missing) = c.queue(SkillCtx::other(), &["nope"]).await;
    let (task, run) = c.queue(SkillCtx::other(), &["alpha"]).await;
    let token = c.join("only").await;
    let _runner = c.start_saves_prompt(&token);

    let cause = c.reaches(missing, "unverified").await.0;
    assert!(cause.contains("nope"), "{cause}");
    c.reaches(run, "unverified").await;
    let tasks = c.folder.join("tasks");
    let rendered = tasks.join(format!("{}/work/.claude/skills", task.0));
    assert!(rendered.join("lina-alpha/SKILL.md").is_file());
    assert!(rendered.join("lina-gamma/SKILL.md").is_file());
    assert!(!tasks.join(missing_task.0.to_string()).exists());
}

#[tokio::test]
async fn every_tool_is_given_the_same_version_of_a_skill() {
    let c = SkillCtx::new("skills_version", None).await;
    c.skill("alpha/SKILL.md", "---\nname: alpha\n---\n");
    c.queue(SkillCtx::other(), &["alpha"]).await;
    c.queue(SkillCtx::other(), &["alpha"]).await;
    let (first, second) = (c.join("first").await, c.join("second").await);
    let client = reqwest::Client::new();
    let poll = async |token: &str, tool: &str| -> Value {
        let url = format!("{}/api/lina/node/poll", lina_node::base(&c.core));
        let body = json!({"room": 1, "tools": [tool], "claims": [], "facts": facts()});
        let mut ans: Value = client
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ans["run"]["tool"], tool, "{ans}");
        ans["run"]["skills"].take()
    };
    let (codex, claude) = (poll(&first, "codex").await, poll(&second, "claude").await);
    assert!(codex["version"].is_string(), "{codex}");
    assert_eq!(codex, claude);
}

#[tokio::test]
async fn an_executable_skill_file_can_be_run_and_a_plain_one_cannot() {
    let c = SkillCtx::new("skills_exec", None).await;
    c.skill("alpha/SKILL.md", "---\nname: alpha\n---\n");
    c.skill("alpha/scripts/helper", "#!/bin/sh\necho ran\n");
    c.skill("alpha/notes.md", "plain\n");
    fs::set_permissions(
        c.home.join("skills/alpha/scripts/helper"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let (task, run) = c.queue(SkillCtx::other(), &["alpha"]).await;
    let token = c.join("only").await;
    let _runner = c.start_saves_prompt(&token);

    c.reaches(run, "unverified").await;
    let rendered = c
        .folder
        .join("tasks")
        .join(task.0.to_string())
        .join("work/.claude/skills/lina-alpha");
    let ran = Command::new(rendered.join("scripts/helper"))
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(ran.stdout, b"ran\n");
    assert_eq!(
        fs::metadata(rendered.join("notes.md"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
}

#[tokio::test]
async fn a_run_is_given_only_the_skills_its_agent_s_role_may_start() {
    let c = SkillCtx::new("skills_role", Some("builder")).await;
    c.skill("ship/SKILL.md", "---\nname: ship\nroles: [builder]\n---\n");
    c.skill("assemble/SKILL.md", "---\nname: assemble\nroles: [builder]\nmetadata:\n  hermes:\n    related_skills: [critique-plan]\n---\n");
    c.skill(
        "critique-plan/SKILL.md",
        "---\nname: critique-plan\ndisable-model-invocation: true\n---\n",
    );
    c.skill(
        "plan-only/SKILL.md",
        "---\nname: plan-only\nroles: [planner]\n---\n",
    );
    let profile = c.home.join("agents/alpha/skills");
    for (dir, body) in [
        (
            "ship",
            "---\nname: ship\ndisable-model-invocation: true\n---\n",
        ),
        (
            "critique-plan",
            "---\nname: critique-plan\nroles: [builder]\n---\n",
        ),
    ] {
        fs::create_dir_all(profile.join(dir)).unwrap();
        fs::write(profile.join(dir).join("SKILL.md"), body).unwrap();
    }
    let (person_task, person) = c.queue(SkillCtx::other(), &["critique-plan"]).await;
    let (called_task, called) = c.queue(SkillCtx::other(), &["assemble"]).await;
    let (other_task, other_role) = c.queue(SkillCtx::other(), &["plan-only"]).await;
    let (open_task, open) = c.queue(SkillCtx::other(), &["ship"]).await;
    let token = c.join("only").await;
    let _runner = c.start_saves_prompt(&token);

    let tasks = c.folder.join("tasks");
    for (run, task, skill) in [
        (person, person_task, "critique-plan"),
        (called, called_task, "critique-plan"),
        (other_role, other_task, "plan-only"),
    ] {
        let cause = c.reaches(run, "unverified").await.0;
        assert!(cause.contains(skill), "{cause}");
        assert!(!tasks.join(task.0.to_string()).exists());
    }
    c.reaches(open, "unverified").await;
    let rendered = tasks.join(format!("{}/work/.claude/skills", open_task.0));
    assert!(rendered.join("lina-ship/SKILL.md").is_file());
    assert!(!rendered.join("lina-critique-plan").exists());
}

#[tokio::test]
async fn a_skill_that_gains_a_need_while_a_run_waits_is_joined_again_before_the_match() {
    let c = SkillCtx::new("skills_needs", None).await;
    let screen = |needs: &str| {
        c.skill(
            "screen/SKILL.md",
            &format!("---\nname: screen\n{needs}---\n"),
        )
    };
    screen("");
    let steady = Needs {
        steady: true,
        ..Needs::default()
    };
    let (task, run) = c.queue_needs(SkillCtx::other(), &["screen"], steady).await;
    let m = c.scripted(&c.join("only").await);
    let needs = async || -> Value {
        shared(&c.store, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT needs FROM goals.tasks WHERE task_id = $1",
                    &[&task.0],
                )
                .await?
                .get(0))
        })
        .await
    };
    let events = async || -> i64 {
        shared(&c.store, async |tx| Ok(tx.query_one("SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'task' AND id = $1", &[&task.0.to_string()]).await?.get(0))).await
    };
    let planned = events().await;

    assert_eq!(poll_os(&m, "linux", false).await, Value::Null);
    let before = needs().await;
    assert!(before["skills"].is_string(), "{before}");
    assert_eq!(before["joined"], json!({"steady": true}));
    assert_eq!(
        events().await,
        planned,
        "a new version alone changes no reading"
    );

    screen("needs:\n  os: macos\n");
    assert_eq!(poll_os(&m, "linux", true).await, Value::Null);
    c.reaches(run, "queued").await;
    let after = needs().await;
    assert_eq!(
        (&after["joined"], &after["own"]),
        (
            &json!({"os": "macos", "steady": true}),
            &json!({"steady": true})
        )
    );
    assert_ne!(after["skills"], before["skills"]);
    assert_eq!(events().await, planned + 1);

    let given = poll_os(&m, "macos", true).await;
    assert_eq!(given["skills"]["version"], after["skills"], "{given}");
    c.reaches(run, "running").await;

    let (_, refused) = c.queue(SkillCtx::other(), &["screen"]).await;
    screen("needs:\n  os: plan9\n");
    poll_os(&m, "macos", true).await;
    let cause = c.reaches(refused, "unverified").await.0;
    assert!(
        cause.starts_with("skills:") && cause.contains("screen"),
        "{cause}"
    );
}

#[tokio::test]
async fn a_run_that_names_skills_waits_while_the_skills_folder_cannot_be_read() {
    let c = SkillCtx::new("skills_unread", None).await;
    c.skill("screen/SKILL.md", "---\nname: screen\n---\n");
    let (_, run) = c.queue(SkillCtx::other(), &["screen"]).await;
    let m = c.scripted(&c.join("only").await);
    c.skill(
        "screen/SKILL.md",
        "---\nname: screen\nneeds:\n  os: macos\n---\n",
    );
    c.skill("screen/notes.md", "notes\n");
    let notes = c.home.join("skills/screen/notes.md");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o000)).unwrap();

    assert_eq!(poll_os(&m, "linux", true).await, Value::Null);
    assert_eq!(run_state(&c.store, run).await, "queued");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(poll_os(&m, "linux", true).await, Value::Null);
    assert_ne!(poll_os(&m, "macos", true).await, Value::Null);
    c.reaches(run, "running").await;
}
