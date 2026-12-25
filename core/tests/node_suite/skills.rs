//! Skill delivery, role gating, skill needs joining, and unreadable-folder tests.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use lina_core::goals::{GoalId, Needs, RunId, TaskId, TaskKind};
use lina_core::store::Store;
use serde_json::{Value, json};

use super::lina_node::{self, Runner, Scratch, git};
use super::magpie::Magpie;
use super::server::Core;
use super::support::Database;
use super::{
    ScriptedRunner, TaskOpts, env, facts, join_machine, person_names, queue_one, reaches,
    run_state, shared,
};

// Bundled-skills `poll_and_start` prepares and hashes `toolbox/skills` across two `/poll` calls;
// a 2-second lease expires under macOS CI load, causing `accept` to return `None` or `409 stale_claim`.
const SKILL_LEASE: &str = "30";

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
            &["--lease", SKILL_LEASE],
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

fn install_bundled_skills(home: &Path) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills/.");
    let dst = home.join("skills");
    fs::create_dir_all(&dst).unwrap();
    let out = Command::new("cp")
        .arg("-R")
        .arg(&src)
        .arg(&dst)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cp -R {} {} failed ({}):\nstdout: {}\nstderr: {}",
        src.display(),
        dst.display(),
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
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
    let poll = async |token: &str, tool: &str| -> Value {
        let mut ans = ScriptedRunner::of(&c.core, token)
            .poll_and_start(json!({"room":1,"tools":[tool],"claims":[],"facts":facts()}))
            .await;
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

async fn poll_worker(holder: &ScriptedRunner) -> Value {
    holder
        .poll_and_start(json!({"room":1,"tools":["lina-engine"],"claims":[],"facts":facts()}))
        .await
}

#[tokio::test]
async fn upload_checks_use_the_revision_that_started_each_worker() {
    use lina_core::{artifacts, goals};

    for (entry, checker, files) in [
        (
            "research-report",
            "sourcechk",
            &["report.md", "sources.json"][..],
        ),
        (
            "operations-change",
            "operations-health",
            &["change.md", "health-before.json", "health-after.json"][..],
        ),
    ] {
        let c = SkillCtx::new(&format!("pin_{}", checker.replace('-', "_")), None).await;
        for name in [
            entry,
            checker,
            "factchk",
            "blast-radius",
            "principle-make-operations-idempotent",
            "principle-prove-it-works",
        ] {
            c.skill(
                &format!("{name}/SKILL.md"),
                &format!("---\nname: {name}\n---\nCheck.\n"),
            );
        }
        let node = c.scripted(&c.join("worker").await);
        let marker = c.home.join("executed");
        let script = format!("{checker}/scripts/check.mjs");
        let fixture = |label: &str, pass: bool| {
            let code = u8::from(!pass);
            let outcome = if pass { "passed" } else { "failed" };
            format!(
                r#"import {{appendFileSync}} from 'node:fs';
                appendFileSync({}, '{label}');
                const code = {code}, out = {{result:'{outcome}'}};
                export function main() {{return {{code, out}}}}
                if (process.argv[1].endsWith('check.mjs')) {{
                    console.log(JSON.stringify(out)); process.exitCode = code;
                }}"#,
                json!(marker)
            )
        };
        let checking = async || {
            let condition = json!({"nonempty_files":files}).to_string();
            let opts = TaskOpts {
                tool: Some("lina-engine"),
                skills: &[entry],
                done_when: &condition,
                ..Default::default()
            };
            let (_, _, run) = queue_one(&c.store, entry, opts).await;
            let given = &poll_worker(&node).await["run"];
            assert_eq!(given["run"], json!(run.0));
            let claim = goals::Claim(serde_json::from_value(given["claim"].clone()).unwrap());
            let upload = async |name: &str, content| {
                assert!(
                    artifacts::keep(&c.store, &c.home, run, claim, name, content)
                        .await
                        .unwrap()
                );
            };
            for name in files {
                upload(name, b"{}".to_vec()).await;
            }
            upload(&script, fixture("upload", true).into_bytes()).await;
            let result = format!(
                "result: done\nstands: Ready.\nnext: Read.\nartifacts: {}",
                files.join(", ")
            );
            let end = goals::End {
                cause: "exit",
                exit_code: Some(0),
                result: Some(&result),
                head: None,
            };
            let ended = shared(&c.store, async |tx| {
                goals::run_end(tx, run, claim, end).await
            })
            .await;
            assert!(ended);
            assert_eq!(run_state(&c.store, run).await, "checking");
            let version = given["worker"]["kit"]["version"].as_str().unwrap();
            (run, version.to_owned())
        };
        let verify = async |(run, revision): (RunId, String), expected: &str, markers: &str| {
            goals::verify::one_at(
                &c.store,
                &c.home,
                run,
                None,
                std::time::SystemTime::now() + goals::REVIEW_WINDOW,
            )
            .await
            .unwrap();
            let (state, cause, ..) = super::run_info(&c.store, run).await;
            assert_eq!(state, expected, "{entry}: {cause}");
            assert_eq!(fs::read_to_string(&marker).unwrap(), markers);
            let pinned: String = shared(&c.store, async |tx| {
                let sql = "SELECT started_runtime->>'kit' FROM goals.runs WHERE run_id=$1";
                Ok(tx.query_one(sql, &[&run.0]).await?.get(0))
            })
            .await;
            assert_eq!(pinned, revision);
            if expected == "unverified" {
                assert!(
                    cause.contains(&revision) && cause.contains(checker),
                    "{cause}"
                );
            }
        };
        for (pass, old, fresh) in [(true, "proven", "rejected"), (false, "rejected", "proven")] {
            fs::write(&marker, "").unwrap();
            c.skill(&script, &fixture("A", pass));
            let first = checking().await;
            c.skill(&script, &fixture("B", !pass));
            verify(first, old, "A").await;
            verify(checking().await, fresh, "AB").await;
        }
        fs::remove_file(c.home.join("skills").join(&script)).unwrap();
        let missing = checking().await;
        c.skill(&script, &fixture("B", true));
        verify(missing, "unverified", "AB").await;
    }
}

#[tokio::test]
async fn owner_kit_settings_pin_revision_across_changes_revoke_immediately_and_stay_isolated() {
    use lina_core::settings::{self, SettingsEdit, SettingsWrite};
    use lina_core::{artifacts, goals, nodes};

    let write_settings = async |store: &Store, patch: &Value| -> i32 {
        let by = json!({"kind": "app", "principal": "owner@example.com", "device": "desk"});
        let res = shared(store, async |tx| {
            let cur = settings::settings_revision(tx, None).await?.unwrap();
            settings::settings_write(tx, &cur.etag(), SettingsEdit::Patch(patch), &by, false).await
        })
        .await;
        match res {
            SettingsWrite::Written { revision, .. } => revision.rev,
            _ => panic!("expected settings write to succeed"),
        }
    };
    let research_uploads = || -> Vec<(&'static str, Vec<u8>)> {
        let sources = json!({
            "sources": [{"id": "s1", "title": "Harbor Town Water Report", "url": "https://reports.example/water",
                "published_on": null, "period_start": null, "period_end": null,
                "read_at": "2026-12-10T09:30:00+09:00", "capture": "page.html"}],
            "claims": [{"id": "c1", "evidence": [{"source": "s1", "quote": "Rainfall in 2024 was 1,240 mm", "value": "1,240"}]}]
        });
        vec![
            (
                "report.md",
                b"Rainfall in 2024 was 1,240 mm (Harbor Town Water Report, date unknown, read 2026-12-10).\n\n\
                  | Harbor Town Water Report | unknown | unknown | 2026-12-10 |\n"
                    .to_vec(),
            ),
            ("sources.json", sources.to_string().into_bytes()),
            ("page.html", b"<p>Rainfall in 2024 was 1,240 mm</p>".to_vec()),
        ]
    };
    let operations_uploads = || -> Vec<(&'static str, Vec<u8>)> {
        let before = json!({"taken_at": "2026-12-15T10:00:00+09:00", "checks": [
            {"service": "harbor-web", "check": "http", "healthy": true, "detail": "HTTP 200"}
        ]});
        let after = json!({"taken_at": "2026-12-15T10:05:00+09:00", "rolled_back": false, "checks": [
            {"service": "harbor-web", "check": "http", "healthy": true, "detail": "HTTP 200"}
        ]});
        vec![
            ("change.md", b"Restarted harbor-web.\n".to_vec()),
            ("health-before.json", before.to_string().into_bytes()),
            ("health-after.json", after.to_string().into_bytes()),
        ]
    };
    let start_kit_run = async |c: &SkillCtx, node: &ScriptedRunner, entry: &str, files: &[&str]| {
        let condition = json!({"nonempty_files": files}).to_string();
        let opts = TaskOpts {
            tool: Some("lina-engine"),
            skills: &[entry],
            done_when: &condition,
            ..Default::default()
        };
        let (_, _, run) = queue_one(&c.store, entry, opts).await;
        let given = poll_worker(node).await["run"].take();
        assert_eq!(given["run"], json!(run.0));
        (run, given)
    };
    let finish_and_verify = async |c: &SkillCtx,
                                   run: RunId,
                                   given: &Value,
                                   uploads: Vec<(&str, Vec<u8>)>,
                                   want_rev: i32,
                                   checker: &str| {
        let claim = goals::Claim(serde_json::from_value(given["claim"].clone()).unwrap());
        let names: Vec<&str> = uploads.iter().map(|(n, _)| *n).collect();
        for (name, bytes) in uploads {
            assert!(
                artifacts::keep(&c.store, &c.home, run, claim, name, bytes)
                    .await
                    .unwrap()
            );
        }
        let result = format!(
            "result: done\nstands: Done.\nnext: Read.\nartifacts: {}",
            names.join(", ")
        );
        let end = goals::End {
            cause: "exit",
            exit_code: Some(0),
            result: Some(&result),
            head: None,
        };
        assert!(
            shared(&c.store, async |tx| {
                goals::run_end(tx, run, claim, end).await
            })
            .await
        );
        goals::verify::one_at(
            &c.store,
            &c.home,
            run,
            None,
            std::time::SystemTime::now() + goals::REVIEW_WINDOW,
        )
        .await
        .unwrap();
        let (state, cause, ..) = super::run_info(&c.store, run).await;
        assert_eq!(state, "proven", "{entry}: {cause}", entry = checker);
        let want = format!("{checker} passed (settings r{want_rev}):");
        assert!(cause.contains(&want), "missing {want:?} in {cause:?}");
    };
    let scope_rev = async |c: &SkillCtx, run: RunId| -> Option<i64> {
        shared(&c.store, async |tx| {
            let row = tx
                .query_one(
                    "SELECT started_scope->'kit_settings_rev' FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            let val: Option<Value> = row.get(0);
            Ok(val.and_then(|v| v.as_i64()))
        })
        .await
    };

    // Owner A starts with r0 (sample config), then moves to r1 and changes to r2 mid-run.
    let owner_a = SkillCtx::new("kit_settings_owner_a", None).await;
    install_bundled_skills(&owner_a.home);
    let node_a = owner_a.scripted(&owner_a.join("box-a").await);

    let (r0_res, g0_res) = start_kit_run(
        &owner_a,
        &node_a,
        "research-report",
        &["report.md", "sources.json"],
    )
    .await;
    let p0_res = g0_res["worker"]["system_prompt"].as_str().unwrap();
    assert!(
        !p0_res.contains("The owner's preferred sources, to search first:"),
        "{p0_res}"
    );
    assert_eq!(scope_rev(&owner_a, r0_res).await, Some(0));
    finish_and_verify(
        &owner_a,
        r0_res,
        &g0_res,
        research_uploads(),
        0,
        "sourcechk/scripts/check.mjs",
    )
    .await;

    let (r0_ops, g0_ops) = start_kit_run(
        &owner_a,
        &node_a,
        "operations-change",
        &["change.md", "health-before.json", "health-after.json"],
    )
    .await;
    let p0_ops = g0_ops["worker"]["system_prompt"].as_str().unwrap();
    assert!(p0_ops.contains("recover_within_seconds: 300"), "{p0_ops}");
    assert_eq!(scope_rev(&owner_a, r0_ops).await, Some(0));
    finish_and_verify(
        &owner_a,
        r0_ops,
        &g0_ops,
        operations_uploads(),
        0,
        "operations-health/scripts/check.mjs",
    )
    .await;

    let v1_source = "Harbor Town Hydrological Digest";
    let v2_source = "Brookfield Basin Archive";
    let v1_machine = "harbor-ops-synth";
    let v2_machine = "ridge-ops-synth";
    let v1_service = "harbor-web-synth";
    let v2_service = "ridge-api-synth";
    let rev1 = write_settings(
        &owner_a.store,
        &json!({"kits": {
            "research": {"sources": {"preferred": [v1_source]}},
            "operations": {
                "machines": [v1_machine],
                "services": [{"name": v1_service, "machine": v1_machine, "check": "http"}],
                "thresholds": {"recover_within_seconds": 90}
            }
        }}),
    )
    .await;
    assert_eq!(rev1, 1);

    // Start research run 1 and operations run 1 under r1, then change to r2 before either finishes.
    let (r1_res, g1_res) = start_kit_run(
        &owner_a,
        &node_a,
        "research-report",
        &["report.md", "sources.json"],
    )
    .await;
    let (r1_ops, g1_ops) = start_kit_run(
        &owner_a,
        &node_a,
        "operations-change",
        &["change.md", "health-before.json", "health-after.json"],
    )
    .await;
    let p1_res = g1_res["worker"]["system_prompt"].as_str().unwrap();
    let p1_ops = g1_ops["worker"]["system_prompt"].as_str().unwrap();
    assert!(p1_res.contains(v1_source) && !p1_res.contains(v2_source));
    assert!(
        p1_ops.contains(v1_machine)
            && p1_ops.contains(v1_service)
            && p1_ops.contains("recover_within_seconds: 90")
            && !p1_ops.contains(v2_machine)
    );
    assert_eq!(scope_rev(&owner_a, r1_res).await, Some(1));
    assert_eq!(scope_rev(&owner_a, r1_ops).await, Some(1));

    let rev2 = write_settings(
        &owner_a.store,
        &json!({"kits": {
            "research": {"sources": {"preferred": [v2_source]}},
            "operations": {
                "machines": [v2_machine],
                "services": [{"name": v2_service, "machine": v2_machine, "check": "http"}],
                "thresholds": {"recover_within_seconds": 45}
            }
        }}),
    )
    .await;
    assert_eq!(rev2, 2);

    // Re-delivering Start for r1_res after r2 is saved must keep r1 in the package.
    let redeliver_start = shared(&owner_a.store, async |tx| {
        let row = tx
            .query_one(
                "SELECT started_runtime, claim FROM goals.runs WHERE run_id = $1",
                &[&r1_res.0],
            )
            .await?;
        let runtime: Value = row.get(0);
        let claim: uuid::Uuid = row.get(1);
        Ok((runtime, claim))
    })
    .await;
    let redelivered = node_a
        .client
        .post(format!("{}/poll", node_a.base))
        .bearer_auth(&node_a.token)
        .json(&json!({
            "start": {
                "run": r1_res.0,
                "claim": redeliver_start.1,
                "observed": redeliver_start.0
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let redelivered_prompt = redelivered["run"]["worker"]["system_prompt"]
        .as_str()
        .unwrap_or_else(|| panic!("expected redelivered run package: {redelivered}"));
    assert!(redelivered_prompt.contains(v1_source) && !redelivered_prompt.contains(v2_source));

    // Simulate the mid-Start window where `give` pinned `kit_settings_rev: 1` before `poll`
    // finalized `write`/`hosts`, then save r2: a concurrent Start must keep r1, preserve
    // `runtime_offer.write`, and merge `write`/`hosts` without overwriting `kit_settings_rev`.
    let (task_id, node_id, goal_id): (uuid::Uuid, uuid::Uuid, uuid::Uuid) =
        shared(&owner_a.store, async |tx| {
            let row = tx
                .query_one(
                    "SELECT r.task_id, r.node_id, t.goal_id
                     FROM goals.runs r JOIN goals.tasks t USING (task_id)
                     WHERE r.run_id = $1",
                    &[&r1_res.0],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2)))
        })
        .await;
    let agent = lina_core::store::AgentId::new("alpha");
    owner_a
        .store
        .scoped(&agent, async |tx| {
            let new = goals::NewTodo {
                goal: Some(goals::GoalId(goal_id)),
                task: Some(TaskId(task_id)),
                what: "Write output",
                why: "test write grant",
                recommend: "",
                material: "",
                once_key: None,
                options: &["approve".to_owned(), "reject".to_owned()],
                due: None,
                judgement: true,
                held: false,
                opened_by: goals::OpenedBy::Agent,
            };
            let todo = goals::todo_open(tx, &agent, new).await?.unwrap();
            let write = lina_core::permissions::write_grant::Write {
                node: node_id,
                target: "/srv/out".to_owned(),
            };
            lina_core::permissions::write_grant::ask(tx, &agent, todo.0, task_id, &write).await?;
            lina_core::permissions::write_grant::card_ended(tx, todo.0, true).await?;
            lina_core::permissions::write_grant::take(tx, task_id, r1_res.0, node_id).await?;
            Ok(())
        })
        .await
        .unwrap();
    let (owner_conn, owner_bg) =
        tokio_postgres::connect(&owner_a._db.owner_dsn(), tokio_postgres::NoTls)
            .await
            .unwrap();
    tokio::spawn(owner_bg);
    owner_conn
        .execute(
            "UPDATE goals.runs
             SET started_scope = jsonb_build_object('kit_settings_rev', 1),
                 runtime_offer = runtime_offer || jsonb_build_object('write', '/srv/out')
             WHERE run_id = $1",
            &[&r1_res.0],
        )
        .await
        .unwrap();
    let mid_start = node_a
        .client
        .post(format!("{}/poll", node_a.base))
        .bearer_auth(&node_a.token)
        .json(&json!({
            "start": {
                "run": r1_res.0,
                "claim": redeliver_start.1,
                "observed": redeliver_start.0
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let mid_prompt = mid_start["run"]["worker"]["system_prompt"]
        .as_str()
        .unwrap_or_else(|| panic!("expected mid-Start run package: {mid_start}"));
    assert!(mid_prompt.contains(v1_source) && !mid_prompt.contains(v2_source));
    assert_eq!(mid_start["run"]["write"], json!("/srv/out"));
    let merged_scope: Value = shared(&owner_a.store, async |tx| {
        Ok(tx
            .query_one(
                "SELECT started_scope FROM goals.runs WHERE run_id = $1",
                &[&r1_res.0],
            )
            .await?
            .get(0))
    })
    .await;
    assert_eq!(
        merged_scope,
        json!({"write": "/srv/out", "hosts": [], "kit_settings_rev": 1})
    );

    finish_and_verify(
        &owner_a,
        r1_res,
        &g1_res,
        research_uploads(),
        1,
        "sourcechk/scripts/check.mjs",
    )
    .await;
    finish_and_verify(
        &owner_a,
        r1_ops,
        &g1_ops,
        operations_uploads(),
        1,
        "operations-health/scripts/check.mjs",
    )
    .await;

    // Next runs see r2.
    let (r2_res, g2_res) = start_kit_run(
        &owner_a,
        &node_a,
        "research-report",
        &["report.md", "sources.json"],
    )
    .await;
    let (r2_ops, g2_ops) = start_kit_run(
        &owner_a,
        &node_a,
        "operations-change",
        &["change.md", "health-before.json", "health-after.json"],
    )
    .await;
    let p2_res = g2_res["worker"]["system_prompt"].as_str().unwrap();
    let p2_ops = g2_ops["worker"]["system_prompt"].as_str().unwrap();
    assert!(p2_res.contains(v2_source) && !p2_res.contains(v1_source));
    assert!(
        p2_ops.contains(v2_machine)
            && p2_ops.contains(v2_service)
            && p2_ops.contains("recover_within_seconds: 45")
            && !p2_ops.contains(v1_machine)
    );
    assert_eq!(scope_rev(&owner_a, r2_res).await, Some(2));
    assert_eq!(scope_rev(&owner_a, r2_ops).await, Some(2));

    // Revoked run claim and revoked node token take effect immediately even while pinned.
    let read_req = |run: RunId, claim: &Value| {
        node_a
            .client
            .post(format!("{}/runs/{}/read", node_a.base, run.0))
            .bearer_auth(&node_a.token)
            .json(&json!({"claim": claim, "name": "lina_open", "args": {"ref": "span:999999"}}))
    };
    assert_eq!(
        read_req(r2_res, &g2_res["claim"])
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    assert!(
        shared(&owner_a.store, async |tx| {
            goals::run_cancel(tx, r2_res).await
        })
        .await
    );
    assert_eq!(
        read_req(r2_res, &g2_res["claim"])
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::CONFLICT
    );
    assert!(
        shared(&owner_a.store, async |tx| {
            Ok(nodes::machine_remove(tx, "box-a", false).await?.is_some())
        })
        .await
    );
    assert_eq!(
        read_req(r2_ops, &g2_ops["claim"])
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    // Another user's installation receives only the sample configs and none of owner A's saved values.
    let owner_b = SkillCtx::new("kit_settings_owner_b", None).await;
    install_bundled_skills(&owner_b.home);
    let node_b = owner_b.scripted(&owner_b.join("box-b").await);
    let saved_marks = [
        v1_source, v2_source, v1_machine, v2_machine, v1_service, v2_service,
    ];
    let (_, b_res) = start_kit_run(
        &owner_b,
        &node_b,
        "research-report",
        &["report.md", "sources.json"],
    )
    .await;
    let (_, b_ops) = start_kit_run(
        &owner_b,
        &node_b,
        "operations-change",
        &["change.md", "health-before.json", "health-after.json"],
    )
    .await;
    let b_res_prompt = b_res["worker"]["system_prompt"].as_str().unwrap();
    let b_ops_prompt = b_ops["worker"]["system_prompt"].as_str().unwrap();
    assert!(
        !b_res_prompt.contains("The owner's preferred sources, to search first:"),
        "{b_res_prompt}"
    );
    assert!(
        b_ops_prompt.contains("recover_within_seconds: 300"),
        "{b_ops_prompt}"
    );
    for mark in saved_marks {
        assert!(!b_res_prompt.contains(mark), "{mark}");
        assert!(!b_ops_prompt.contains(mark), "{mark}");
    }

    // Neither the repository's toolbox tree nor either installation's skills folder holds saved values.
    let toolbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox");
    for root in [
        toolbox.join("kits"),
        toolbox.join("skills"),
        owner_a.home.join("skills"),
        owner_b.home.join("skills"),
    ] {
        for path in files_in(&root) {
            let bytes = fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            for mark in saved_marks {
                assert!(
                    !text.contains(mark),
                    "saved setting {mark:?} leaked into {}",
                    path.display()
                );
            }
        }
    }
}

#[tokio::test]
async fn worker_opens_only_retained_passages_with_their_text_and_grade() {
    let c = SkillCtx::new("worker_spans", None).await;
    let (owner, connection) = tokio_postgres::connect(&c._db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner.batch_execute("SET lina.agent_id = 'alpha';
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'app', 'Sample');
        INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
            VALUES ('00000000-0000-0000-0000-0000000000d1', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'complete', 'test', 'medium');
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('first', 'agent', 'alpha', 'user', 'owner', 'agent', 'Count: apples.', 'x', now()),
            ('second', 'agent', 'alpha', 'user', 'owner', 'agent', 'Count: plums.', 'y', now());
        INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
            SELECT 'alpha', '00000000-0000-0000-0000-0000000000d1', message_id, 'file', uid,
                encode(sha256(convert_to(content, 'UTF8')), 'hex'), octet_length(content), content
            FROM talk.messages WHERE uid IN ('first', 'second')").await.unwrap();
    let spans = owner
        .query(
            "SELECT memory.add_span(source_id, 7, length(body) - 1)
             FROM memory.sources WHERE origin IN ('first', 'second') ORDER BY origin",
            &[],
        )
        .await
        .unwrap();
    let (_, run) = c.queue(SkillCtx::other(), &[]).await;
    let holder = c.scripted(&c.join("holder").await);
    let given = &poll_worker(&holder).await["run"];
    assert_eq!(given["run"], json!(run.0));
    let open = async |id: i64| {
        holder.client
            .post(format!("{}/runs/{}/read", holder.base, run.0))
            .bearer_auth(&holder.token)
            .json(&json!({"claim":given["claim"],"name":"lina_open","args":{"ref":format!("span:{id}")}}))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap()
    };
    let first = spans[0].get(0);
    let opened = open(first).await;
    assert_eq!(opened["text"], "apples");
    assert_eq!(opened["grade"], "external");
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'first'",
            &[],
        )
        .await
        .unwrap();
    let denied = open(first).await;
    assert_eq!(denied["error"], format!("span:{first} is not readable."));
    assert!(!denied.to_string().contains("apples"));
    let retained = open(spans[1].get(0)).await;
    assert_eq!(retained["text"], "plums");
    assert_eq!(retained["grade"], "external");
}

#[tokio::test]
async fn worker_package_and_reads_belong_to_the_current_node_and_goal() {
    let c = SkillCtx::new("worker_reads", None).await;
    c._db
        .lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let (owner, connection) = tokio_postgres::connect(&c._db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner.batch_execute("INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('alpha:fruit', 'agent', 'alpha', 'user', 'owner', 'agent', 'orchardproof pears', 'x', now()),
        ('beta:fruit', 'agent', 'beta', 'user', 'owner', 'agent', 'orchardproof peaches', 'y', now()),
        ('alpha:source', 'agent', 'alpha', 'user', 'outside', 'agent', 'orchardproof apples', 'z', now()),
        ('beta:source', 'agent', 'beta', 'user', 'outside', 'agent', 'orchardproof plums', 'w', now())").await.unwrap();
    for name in [
        "follow-playbook",
        "tdd",
        "principle-prove-it-works",
        "extra-library-skill",
        "arena",
        "recall",
    ] {
        c.skill(
            &format!("{name}/SKILL.md"),
            &format!("---\nname: {name}\n---\nRead this.\n"),
        );
    }
    let (goal, _, run) = queue_one(
        &c.store,
        "orchardproof",
        TaskOpts {
            kind: TaskKind::Code {
                repo: "sample.git".into(),
                base: Some("stable".into()),
            },
            purpose: "Count fruit",
            done_when: "Counts match",
            brief: "Keep labels",
            ..Default::default()
        },
    )
    .await;
    let holder = ScriptedRunner::of(&c.core, c.join("holder").await);
    let peer = ScriptedRunner::of(&c.core, c.join("peer").await);
    let response = poll_worker(&holder).await;
    let given = &response["run"];
    assert_eq!(given["run"], json!(run.0));
    let worker = &given["worker"];
    let brief = worker["brief"].as_str().expect("worker brief");
    let mut rest = brief;
    for part in [
        "code",
        "Count fruit",
        "Counts match",
        "Proof",
        "Outward",
        "sample.git",
        "stable",
        "Keep labels",
    ] {
        rest = rest
            .split_once(part)
            .unwrap_or_else(|| panic!("missing {part}"))
            .1;
    }
    assert!(!brief.contains("follow-playbook"));
    assert!(
        worker["system_prompt"]
            .as_str()
            .unwrap()
            .contains("did not run")
    );
    let kit = &worker["kit"];
    assert!(!kit["version"].as_str().unwrap().is_empty());
    let names: Vec<_> = kit["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"follow-playbook") && names.contains(&"extra-library-skill"));
    assert!(!names.contains(&"arena") && !names.contains(&"recall"));
    assert_eq!(given["brief"], worker["brief"]);
    let prompt = worker["system_prompt"].as_str().unwrap();
    assert!(prompt.contains("Read this.") && prompt.contains("LINA's rules for a code run"));
    assert_eq!(worker["agents"][0]["name"], "code");
    assert!(worker["agents"][0].get("route").is_none());
    let tools: Vec<_> = worker["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["lina_recall", "lina_open", "lina_act"]);
    assert!(
        worker["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["load_mode"] == "essential")
    );
    let read = |node: &ScriptedRunner, name: &str, args: Value| {
        node.client
            .post(format!("{}/runs/{}/read", node.base, run.0))
            .bearer_auth(&node.token)
            .json(&json!({"claim":given["claim"],"name":name,"args":args}))
            .send()
    };
    let query = json!({"query":"orchardproof"});
    let hits = read(&holder, "lina_recall", query.clone())
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let references: Vec<_> = hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["ref"].as_str().unwrap())
        .collect();
    assert!(references.contains(&"msg:alpha:fruit"));
    assert!(!references.contains(&"msg:beta:fruit"));
    assert!(!references.contains(&"msg:alpha:source"));
    assert!(
        hits["external"]
            .as_str()
            .unwrap()
            .contains("msg:alpha:source")
    );
    let response = hits.to_string();
    for private in ["msg:beta:fruit", "msg:beta:source", "peaches", "plums"] {
        assert!(!response.contains(private));
    }
    let denied = read(&holder, "lina_open", json!({"ref":"msg:beta:fruit"}))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(denied.get("error").is_some() && !denied.to_string().contains("peaches"));
    let reference = format!("goal:{}", goal.0);
    assert!(
        hits["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["ref"] == reference)
    );
    let args = json!({"ref":reference});
    let opened = read(&holder, "lina_open", args.clone())
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(opened["text"].as_str().unwrap().contains("orchardproof"));
    assert_eq!(
        read(&peer, "lina_open", args.clone())
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::CONFLICT
    );
    assert!(
        read(&holder, "lina_open", json!({"ref":"file:unavailable"}))
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    assert!(
        read(
            &holder,
            "lina_recall",
            json!({"query":"fruit","agent":"other"})
        )
        .await
        .unwrap()
        .status()
        .is_client_error()
    );
    assert!(
        read(&holder, "plan", json!({}))
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    assert!(
        holder
            .end(
                given["run"].as_str().unwrap(),
                given["claim"].as_str().unwrap(),
                "result: blocked\nstands: stopped\nnext: check"
            )
            .await
            .is_success()
    );
    for (name, input) in [("lina_recall", query), ("lina_open", args)] {
        assert_eq!(
            read(&holder, name, input).await.unwrap().status(),
            reqwest::StatusCode::CONFLICT
        );
    }
}

#[tokio::test]
async fn rejoin_preserves_task_no_wake_and_work_plan_metadata_when_skills_change() {
    let c = SkillCtx::new("skills_rejoin_no_wake", None).await;
    c.skill("screen/SKILL.md", "---\nname: screen\n---\n");
    let (task, run) = c.queue(SkillCtx::other(), &["screen"]).await;
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.tasks
             SET needs = needs || '{\"no_wake\": true, \"work_kit\": \"research\", \"work_size\": \"S\"}'::jsonb
             WHERE task_id = $1",
            &[&task.0],
        )
        .await?;
        Ok(())
    })
    .await;

    let m = c.scripted(&c.join("only").await);
    c.skill(
        "screen/SKILL.md",
        "---\nname: screen\nneeds:\n  steady: true\n---\n",
    );

    assert_ne!(poll_os(&m, "linux", true).await, Value::Null);
    c.reaches(run, "running").await;

    let needs: Value = shared(&c.store, async |tx| {
        Ok(tx
            .query_one(
                "SELECT needs FROM goals.tasks WHERE task_id = $1",
                &[&task.0],
            )
            .await?
            .get(0))
    })
    .await;
    assert_eq!(needs["no_wake"], json!(true), "{needs}");
    assert_eq!(needs["work_kit"], json!("research"), "{needs}");
    assert_eq!(needs["work_size"], json!("S"), "{needs}");
    assert_eq!(needs["joined"]["steady"], json!(true), "{needs}");
}

#[tokio::test]
async fn an_operations_retry_after_an_upload_refusal_runs_the_same_pinned_check() {
    use lina_core::{artifacts, goals};

    let c = SkillCtx::new("ops_retry_pinned_check", None).await;
    for name in [
        "operations-change",
        "operations-health",
        "blast-radius",
        "principle-make-operations-idempotent",
        "principle-prove-it-works",
    ] {
        c.skill(
            &format!("{name}/SKILL.md"),
            &format!("---\nname: {name}\n---\nCheck.\n"),
        );
    }
    let marker = c.home.join("executed");
    fs::write(&marker, "").unwrap();
    let script = "operations-health/scripts/check.mjs";
    let fixture = |label: &str, pass: bool| {
        let code = u8::from(!pass);
        let outcome = if pass { "passed" } else { "failed" };
        format!(
            r#"import {{appendFileSync}} from 'node:fs';
            appendFileSync({}, '{label}');
            console.log(JSON.stringify({{result:'{outcome}'}}));
            process.exitCode = {code};"#,
            json!(marker)
        )
    };
    c.skill(script, &fixture("A", true));
    let node = c.scripted(&c.join("worker").await);

    // Attempt 1: passes the file condition with note.txt, but omits the operations-health artifacts.
    let opts = TaskOpts {
        tool: Some("lina-engine"),
        skills: &["operations-change"],
        done_when: r#"{"nonempty_files":["note.txt"]}"#,
        ..Default::default()
    };
    let (_, task, run1) = queue_one(&c.store, "operations-change", opts).await;
    let given1 = &poll_worker(&node).await["run"];
    assert_eq!(given1["run"], json!(run1.0));
    let claim1 = goals::Claim(serde_json::from_value(given1["claim"].clone()).unwrap());
    assert!(
        artifacts::keep(&c.store, &c.home, run1, claim1, "note.txt", b"ok".to_vec())
            .await
            .unwrap()
    );
    let end1 = goals::End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("result: done\nstands: Wrote note.\nnext: Read.\nartifacts: note.txt"),
        head: None,
    };
    assert!(
        shared(&c.store, async |tx| {
            goals::run_end(tx, run1, claim1, end1).await
        })
        .await
    );
    goals::verify::one_at(
        &c.store,
        &c.home,
        run1,
        None,
        std::time::SystemTime::now() + goals::REVIEW_WINDOW,
    )
    .await
    .unwrap();
    let run_verdict = async |run: RunId| -> (String, String, Option<String>) {
        shared(&c.store, async |tx| {
            let r = tx
                .query_one(
                    "SELECT state, cause, verified_by FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            Ok((r.get(0), r.get(1), r.get(2)))
        })
        .await
    };
    let (state1, cause1, verified_by1) = run_verdict(run1).await;
    assert_eq!(state1, "rejected", "{cause1}");
    assert_eq!(verified_by1.as_deref(), Some("core"), "{cause1}");
    for missing in ["change.md", "health-before.json", "health-after.json"] {
        assert!(cause1.contains(missing), "{missing} missing from {cause1}");
    }
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "",
        "missing required uploads must refuse before launching the checker"
    );

    // Attempt 2: retry on the same task with valid uploads runs the same pinned check.
    let run2 = shared(&c.store, async |tx| {
        Ok(goals::run_queue(
            tx,
            task,
            goals::NewRun {
                brief: "retry with required files",
                started_by: goals::StartedBy::Rule,
                tool: Some("lina-engine"),
            },
        )
        .await?
        .expect("retry queued"))
    })
    .await;
    let given2 = &poll_worker(&node).await["run"];
    assert_eq!(given2["run"], json!(run2.0));
    let claim2 = goals::Claim(serde_json::from_value(given2["claim"].clone()).unwrap());
    let (snap1, rev1): (Value, String) = shared(&c.store, async |tx| {
        let r = tx
            .query_one(
                "SELECT kit_checker, started_runtime->>'kit' FROM goals.runs WHERE run_id = $1",
                &[&run1.0],
            )
            .await?;
        Ok((r.get(0), r.get(1)))
    })
    .await;
    let (snap2, rev2): (Value, String) = shared(&c.store, async |tx| {
        let r = tx
            .query_one(
                "SELECT kit_checker, started_runtime->>'kit' FROM goals.runs WHERE run_id = $1",
                &[&run2.0],
            )
            .await?;
        Ok((r.get(0), r.get(1)))
    })
    .await;
    assert_eq!(rev2, rev1);
    assert_eq!(snap2, snap1);

    // Replace the on-disk script after start to verify the retry executes its pinned snapshot.
    c.skill(script, &fixture("B", false));
    let health = json!({"taken_at": "2026-12-15T10:00:00+09:00", "checks": [
        {"service": "web", "check": "http", "healthy": true}
    ]});
    let after = json!({"taken_at": "2026-12-15T10:05:00+09:00", "rolled_back": false, "checks": [
        {"service": "web", "check": "http", "healthy": true}
    ]});
    for (name, bytes) in [
        ("note.txt", b"ok".to_vec()),
        ("change.md", b"recorded".to_vec()),
        ("health-before.json", health.to_string().into_bytes()),
        ("health-after.json", after.to_string().into_bytes()),
    ] {
        assert!(
            artifacts::keep(&c.store, &c.home, run2, claim2, name, bytes)
                .await
                .unwrap()
        );
    }
    let end2 = goals::End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(
            "result: done\nstands: Done.\nnext: Read.\nartifacts: note.txt, change.md, health-before.json, health-after.json",
        ),
        head: None,
    };
    assert!(
        shared(&c.store, async |tx| {
            goals::run_end(tx, run2, claim2, end2).await
        })
        .await
    );
    goals::verify::one_at(
        &c.store,
        &c.home,
        run2,
        None,
        std::time::SystemTime::now() + goals::REVIEW_WINDOW,
    )
    .await
    .unwrap();
    let (state2, cause2, verified_by2) = run_verdict(run2).await;
    assert_eq!(state2, "proven", "{cause2}");
    assert_eq!(verified_by2.as_deref(), Some("core"), "{cause2}");
    assert!(
        cause2.contains("operations-health/scripts/check.mjs passed"),
        "{cause2}"
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), "A");
}

#[tokio::test]
async fn a_queued_run_of_a_kit_that_became_unavailable_never_reaches_a_node() {
    let c = SkillCtx::new("unavailable_kit", None).await;
    install_bundled_skills(&c.home);
    let (task, run) = c.queue(SkillCtx::other(), &["timetable-lookup"]).await;
    shared(&c.store, async |tx| {
        for (table, key, id) in [("tasks", "task_id", task.0), ("runs", "run_id", run.0)] {
            tx.execute(
                &format!("UPDATE goals.{table} SET tool = 'lina-engine' WHERE {key} = $1"),
                &[&id],
            )
            .await?;
        }
        Ok(())
    })
    .await;

    let node = c.scripted(&c.join("node").await);
    let poll = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token);
    let body = json!({"room": 1, "tools": ["lina-engine"], "claims": [], "facts": facts()});
    let reply = super::runner::poll_and_start(poll, body).await;
    assert!(reply.get("run").is_none_or(Value::is_null), "{reply}");
    let (cause, ..) = c.reaches(run, "unverified").await;
    assert!(
        cause.contains("the timetable kit is unavailable: permission_unconfirmed: "),
        "{cause}"
    );
}

#[tokio::test]
async fn a_transcribe_engine_run_applies_manifest_needs_and_waits_on_unsuitable_nodes() {
    let c = SkillCtx::new("transcribe_manifest_needs", None).await;
    install_bundled_skills(&c.home);

    let (task, run) = c.queue(SkillCtx::other(), &["transcribe"]).await;
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.tasks SET tool = 'lina-engine' WHERE task_id = $1",
            &[&task.0],
        )
        .await?;
        tx.execute(
            "UPDATE goals.runs SET tool = 'lina-engine' WHERE run_id = $1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;

    let poll_with = |m: &ScriptedRunner, steady: bool, gpus: Value, free_gpus: Value| {
        let mut f = facts();
        f["steady"] = json!(steady);
        f["gpus"] = gpus;
        let poll = m
            .client
            .post(format!("{}/poll", m.base))
            .bearer_auth(&m.token)
            .header("x-lina-write-policy", "1");
        let body = json!({
            "room": 1,
            "tools": ["lina-engine"],
            "claims": [],
            "facts": f,
            "free_gpus": free_gpus,
        });
        async move {
            let reply = super::runner::poll_and_start(poll, body).await;
            reply.get("run").cloned().unwrap_or(Value::Null)
        }
    };

    let cpu = c.scripted(&c.join("cpu").await);
    let small = c.scripted(&c.join("small").await);
    let unsteady = c.scripted(&c.join("unsteady").await);
    let good = c.scripted(&c.join("good").await);

    // Unsuitable nodes: CPU-only, 4000 MiB GPU, and unsteady 8192 MiB GPU must all leave it queued.
    assert_eq!(
        poll_with(&cpu, true, json!([]), json!([])).await,
        Value::Null
    );
    assert_eq!(
        poll_with(
            &small,
            true,
            json!([{"index": 0, "memory": 4000, "vendor": "nvidia"}]),
            json!([0]),
        )
        .await,
        Value::Null
    );
    assert_eq!(
        poll_with(
            &unsteady,
            false,
            json!([{"index": 0, "memory": 8192, "vendor": "nvidia"}]),
            json!([0]),
        )
        .await,
        Value::Null
    );
    let (state, needs): (String, Value) = shared(&c.store, async |tx| {
        let row = tx
            .query_one(
                "SELECT r.state, t.needs->'joined' FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE r.run_id = $1",
                &[&run.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await;
    assert_eq!(state, "queued");
    assert_eq!(needs["gpu_memory"], json!(8000), "{needs}");
    assert_eq!(needs["steady"], json!(true), "{needs}");

    let given = poll_with(
        &good,
        true,
        json!([{"index": 0, "memory": 8192, "vendor": "nvidia"}]),
        json!([0]),
    )
    .await;
    assert_ne!(
        given,
        Value::Null,
        "matching GPU node must claim transcribe"
    );
    assert_eq!(given["gpu"], json!(0));
    assert_eq!(given["outbound"]["hosts"], json!([]));
    assert!(
        given["brief"]
            .as_str()
            .unwrap()
            .starts_with("Kind of work: transcribe"),
        "{}",
        given["brief"]
    );
    let names: Vec<&str> = given["worker"]["kit"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["transcribe"]);
    assert!(
        given["worker"]["system_prompt"]
            .as_str()
            .unwrap()
            .contains("Turn every recording a task hands over into text")
    );
    let _ = good
        .end(
            given["run"].as_str().unwrap(),
            given["claim"].as_str().unwrap(),
            "result: blocked\nstands: done\nnext: none",
        )
        .await;

    // A queued run whose cached needs.skills already matches the current folder hash (e.g. from before
    // this upgrade, where toolbox/skills did not change) must still rejoin manifest machine needs.
    let folder_version = lina_core::goals::run_skills::Folder::read(&c.home.join("skills"))
        .unwrap()
        .version;
    let (pre_task, pre_run) = c.queue(SkillCtx::other(), &["transcribe"]).await;
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.tasks SET tool = 'lina-engine', needs = jsonb_build_object('own', '{}'::jsonb, 'joined', '{}'::jsonb, 'skills', $2::text) WHERE task_id = $1",
            &[&pre_task.0, &folder_version],
        )
        .await?;
        tx.execute(
            "UPDATE goals.runs SET tool = 'lina-engine' WHERE run_id = $1",
            &[&pre_run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    assert_eq!(
        poll_with(&cpu, true, json!([]), json!([])).await,
        Value::Null
    );
    let pre_given = poll_with(
        &good,
        true,
        json!([{"index": 0, "memory": 8192, "vendor": "nvidia"}]),
        json!([0]),
    )
    .await;
    assert_ne!(
        pre_given,
        Value::Null,
        "matching GPU node must claim upgraded transcribe run"
    );
    assert_eq!(pre_given["gpu"], json!(0));
}

#[tokio::test]
async fn an_image_run_uses_its_manifest_hosts_and_refuses_undeclared_secrets() {
    let c = SkillCtx::new("image_manifest_scope", None).await;
    install_bundled_skills(&c.home);

    let poll_engine = |m: &ScriptedRunner, write_policy: bool| {
        let mut poll = m
            .client
            .post(format!("{}/poll", m.base))
            .bearer_auth(&m.token);
        if write_policy {
            poll = poll.header("x-lina-write-policy", "1");
        }
        let body = json!({
            "room": 1,
            "tools": ["lina-engine"],
            "claims": [],
            "facts": facts(),
        });
        async move {
            let reply = super::runner::poll_and_start(poll, body).await;
            reply.get("run").cloned().unwrap_or(Value::Null)
        }
    };

    // Image selected via entry skill gets its declared host under write policy, and none without it.
    for write_policy in [true, false] {
        let (task, run) = c.queue(SkillCtx::other(), &["image-generate"]).await;
        shared(&c.store, async |tx| {
            tx.execute(
                "UPDATE goals.tasks SET tool = 'lina-engine' WHERE task_id = $1",
                &[&task.0],
            )
            .await?;
            tx.execute(
                "UPDATE goals.runs SET tool = 'lina-engine' WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
            Ok(())
        })
        .await;
        let m = c.scripted(
            &c.join(if write_policy { "img_wp" } else { "img_old" })
                .await,
        );
        let given = poll_engine(&m, write_policy).await;
        assert_ne!(given, Value::Null);
        assert_eq!(
            given["outbound"]["hosts"],
            if write_policy {
                json!(["rental.example"])
            } else {
                json!([])
            }
        );
        assert!(
            given["brief"]
                .as_str()
                .unwrap()
                .starts_with("Kind of work: image"),
            "{}",
            given["brief"]
        );
        let mut names: Vec<&str> = given["worker"]["kit"]["skills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["image-generate", "image-judge", "image-rent-gpu"]);
        let _ = m
            .end(
                given["run"].as_str().unwrap(),
                given["claim"].as_str().unwrap(),
                "result: blocked\nstands: done\nnext: none",
            )
            .await;
    }

    // A research task with stale work_kit="image" must still receive no image outbound host.
    let (res_task, res_run) = c.queue(SkillCtx::other(), &["research-report"]).await;
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.tasks SET tool = 'lina-engine', needs = needs || '{\"work_kit\":\"image\"}'::jsonb WHERE task_id = $1",
            &[&res_task.0],
        )
        .await?;
        tx.execute(
            "UPDATE goals.runs SET tool = 'lina-engine' WHERE run_id = $1",
            &[&res_run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let m = c.scripted(&c.join("res_box").await);
    let given = poll_engine(&m, true).await;
    assert_eq!(given["outbound"]["hosts"], json!([]));
    let _ = m
        .end(
            given["run"].as_str().unwrap(),
            given["claim"].as_str().unwrap(),
            "result: blocked\nstands: done\nnext: none",
        )
        .await;

    // An image run requesting an undeclared secret env name fails unstarted before any vault read.
    let secret = json!([{"item": "other", "field": "key", "env": "OTHER_KEY", "file": false}]);
    let (sec_task, sec_run) = c.queue(SkillCtx::other(), &["image-generate"]).await;
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.tasks SET tool = 'lina-engine', secrets = $2 WHERE task_id = $1",
            &[&sec_task.0, &secret],
        )
        .await?;
        tx.execute(
            "UPDATE goals.runs SET tool = 'lina-engine' WHERE run_id = $1",
            &[&sec_run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let m = c.scripted(&c.join("sec_box").await);
    // Without the person's words for the item the run waits; with them the kit still refuses the name.
    assert_eq!(poll_engine(&m, true).await, Value::Null);
    assert_eq!(run_state(&c.store, sec_run).await, "queued");
    shared(&c.store, async |tx| {
        let goal = tx
            .query_one(
                "SELECT goal_id FROM goals.tasks WHERE task_id = $1",
                &[&sec_task.0],
            )
            .await?
            .get(0);
        person_names(tx, GoalId(goal), &["other".to_owned()]).await
    })
    .await;
    assert_eq!(poll_engine(&m, true).await, Value::Null);
    let (cause, _, _, _) = c.reaches(sec_run, "unverified").await;
    assert!(cause.contains("OTHER_KEY"), "{cause}");
}

#[tokio::test]
async fn a_generic_task_stays_plain_and_research_entry_and_proof_share_one_revision() {
    use lina_core::{artifacts, goals};

    let c = SkillCtx::new("kit_revision_and_plain", None).await;
    install_bundled_skills(&c.home);

    let poll_engine = |m: &ScriptedRunner| {
        let poll = m
            .client
            .post(format!("{}/poll", m.base))
            .bearer_auth(&m.token)
            .header("x-lina-write-policy", "1");
        let body = json!({
            "room": 1,
            "tools": ["lina-engine"],
            "claims": [],
            "facts": facts(),
        });
        async move {
            let reply = super::runner::poll_and_start(poll, body).await;
            reply.get("run").cloned().unwrap_or(Value::Null)
        }
    };

    // Generic task acquires no specialized kit, no entry skill, and no outbound hosts.
    let (plain_task, _) = c.queue(SkillCtx::other(), &[]).await;
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.tasks SET tool = 'lina-engine' WHERE task_id = $1",
            &[&plain_task.0],
        )
        .await?;
        tx.execute(
            "UPDATE goals.runs SET tool = 'lina-engine' WHERE task_id = $1",
            &[&plain_task.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let m = c.scripted(&c.join("plain_box").await);
    let plain = poll_engine(&m).await;
    assert_eq!(plain["outbound"]["hosts"], json!([]));
    assert!(
        plain["brief"]
            .as_str()
            .unwrap()
            .starts_with("Kind of work: other"),
        "{}",
        plain["brief"]
    );
    let plain_names: Vec<&str> = plain["worker"]["kit"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    for entry in [
        "follow-playbook",
        "research-report",
        "operations-change",
        "image-generate",
        "image-rent-gpu",
        "image-judge",
        "transcribe",
    ] {
        assert!(!plain_names.contains(&entry), "plain leaked {entry}");
    }
    let _ = m
        .end(
            plain["run"].as_str().unwrap(),
            plain["claim"].as_str().unwrap(),
            "result: blocked\nstands: done\nnext: none",
        )
        .await;

    // Research entry and proof refer to the same kit revision; a mismatch refuses verification.
    let (res_task, res_run) = c
        .queue_needs(SkillCtx::other(), &["research-report"], Needs::default())
        .await;
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.tasks SET tool = 'lina-engine', done_when = $2 WHERE task_id = $1",
            &[
                &res_task.0,
                &r#"{"nonempty_files":["report.md","sources.json"]}"#,
            ],
        )
        .await?;
        tx.execute(
            "UPDATE goals.runs SET tool = 'lina-engine' WHERE run_id = $1",
            &[&res_run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let rm = c.scripted(&c.join("res_rev_box").await);
    let given = poll_engine(&rm).await;
    let claim = uuid::Uuid::parse_str(given["claim"].as_str().unwrap()).unwrap();
    let pkg_rev = given["worker"]["kit"]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let (runtime_rev, checker_rev, read_revs): (String, String, Vec<String>) =
        shared(&c.store, async |tx| {
            let r = tx
                .query_one(
                    "SELECT started_runtime->>'kit', kit_checker->>'version' FROM goals.runs WHERE run_id = $1",
                    &[&res_run.0],
                )
                .await?;
            tx.query_one("SELECT set_config('lina.agent_id', 'alpha', true)", &[])
                .await?;
            let reads: Vec<String> = tx
                .query(
                    "SELECT DISTINCT skill_version FROM memory.reads WHERE run_id = $1 AND via = 'skill'",
                    &[&res_run.0],
                )
                .await?
                .into_iter()
                .map(|row| row.get(0))
                .collect();
            Ok((r.get(0), r.get(1), reads))
        })
        .await;
    assert_eq!(runtime_rev, pkg_rev);
    assert_eq!(checker_rev, pkg_rev);
    assert_eq!(read_revs, vec![pkg_rev.clone()]);

    for (name, bytes) in [
        ("report.md", b"ok\n".to_vec()),
        ("sources.json", b"{\"sources\":[],\"claims\":[]}".to_vec()),
    ] {
        assert!(
            artifacts::keep(&c.store, &c.home, res_run, goals::Claim(claim), name, bytes)
                .await
                .unwrap()
        );
    }
    shared(&c.store, async |tx| {
        tx.execute(
            "UPDATE goals.runs SET kit_checker = jsonb_set(kit_checker, '{version}', '\"stale-rev\"'::jsonb) WHERE run_id = $1",
            &[&res_run.0],
        )
        .await?;
        goals::run_end(
            tx,
            res_run,
            goals::Claim(claim),
            goals::End {
                cause: "exit",
                exit_code: Some(0),
                result: Some("result: done\nstands: Done.\nnext: Read.\nartifacts: report.md, sources.json"),
                head: None,
            },
        )
        .await?;
        Ok(())
    })
    .await;
    goals::verify::one(&c.store, &c.home, res_run, None)
        .await
        .unwrap();
    let (state, cause): (String, String) = shared(&c.store, async |tx| {
        let r = tx
            .query_one(
                "SELECT state, cause FROM goals.runs WHERE run_id = $1",
                &[&res_run.0],
            )
            .await?;
        Ok((r.get(0), r.get(1)))
    })
    .await;
    assert_eq!(state, "unverified", "{cause}");
    assert!(cause.contains(&pkg_rev), "{cause}");
    assert!(cause.contains("is unavailable"), "{cause}");
}

#[tokio::test]
async fn queued_run_with_agent_only_and_colliding_official_skills_survives_rejoin_and_records_revisions()
 {
    use base64::Engine as _;
    use lina_core::goals::agent_skills;
    use lina_core::goals::run_skills::SkillFile;
    use lina_core::store::AgentId;

    let c = SkillCtx::new("skills_agent_rejoin", Some("builder")).await;
    c.skill(
        "shared-method/SKILL.md",
        "---\nname: shared-method\n---\n# Official shared\n",
    );
    let agent_only_files = vec![SkillFile {
        path: "SKILL.md".to_owned(),
        executable: false,
        content: b"---\nname: agent-method\nroles: [builder]\n---\n# Agent method v1\n".to_vec(),
    }];
    let colliding_files = vec![SkillFile {
        path: "SKILL.md".to_owned(),
        executable: false,
        content: b"---\nname: shared-method\n---\n# Agent impostor\n".to_vec(),
    }];
    let alpha = AgentId::new("alpha");
    let created = c
        .store
        .scoped(&alpha, async |tx| {
            let a = agent_skills::create_skill(tx, "agent-method", &agent_only_files, None, "v1")
                .await
                .unwrap();
            agent_skills::create_skill(tx, "shared-method", &colliding_files, None, "v1")
                .await
                .unwrap();
            Ok(a)
        })
        .await
        .unwrap();

    // Intentionally leave task.needs.skills stale so rejoin() runs against the effective folder.
    let (_task, run) = c
        .queue(SkillCtx::other(), &["agent-method", "shared-method"])
        .await;
    let token = c.join("only").await;
    let ans = ScriptedRunner::of(&c.core, &token)
        .poll_and_start(json!({"room":1,"tools":["claude"],"claims":[],"facts":facts()}))
        .await;
    assert_eq!(ans["run"]["run"], run.0.to_string(), "{ans}");
    let skill_text = |name: &str| {
        let skill = ans["run"]["skills"]["skills"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .unwrap_or_else(|| panic!("missing skill {name}: {ans}"));
        let b64 = skill["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "SKILL.md")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        String::from_utf8(bytes).unwrap()
    };
    let agent_md = skill_text("agent-method");
    let shared_md = skill_text("shared-method");
    assert!(agent_md.contains("Agent method v1"), "{agent_md}");
    assert!(shared_md.contains("Official shared"), "{shared_md}");
    assert!(!shared_md.contains("Agent impostor"), "{shared_md}");

    let recorded = c
        .store
        .scoped(&alpha, async |tx| {
            Ok(agent_skills::run_revisions(tx, run).await.unwrap())
        })
        .await
        .unwrap();
    let ag_rec = recorded
        .iter()
        .find(|r| r.skill_name == "agent-method")
        .expect("agent-method recorded");
    assert_eq!(ag_rec.source, agent_skills::SkillSource::Agent);
    assert_eq!(ag_rec.skill_id, Some(created.skill_id));
    assert_eq!(ag_rec.skill_version, Some(1));
    assert_eq!(ag_rec.content_hash, created.content_hash);
    let sh_rec = recorded
        .iter()
        .find(|r| r.skill_name == "shared-method")
        .expect("shared-method recorded");
    assert_eq!(sh_rec.source, agent_skills::SkillSource::Official);
    assert_eq!(sh_rec.shadowed_sources, ["agent"]);
}
