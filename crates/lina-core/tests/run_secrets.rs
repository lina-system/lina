//! A run is handed its task's secrets (lina#1672): the real runner sets each variable and file on the tool, names them
//! in the brief, masks them in log.txt, and leaves no value behind; a value found in what the run would send ends it
//! unverified, and nothing of it leaves the machine. The core runs in this process with the test's own stand-in vault;
//! no test touches a real vault or token.

#[expect(
    dead_code,
    reason = "this test uses the stand-in, its scratch folder and the runner only"
)]
mod lina_runner;
use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test starts its core in this process")]
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::secrets::{self, Field, Secret, Secrets as _, StandIn, Vault};
use lina_core::work::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind};
use lina_runner::{Runner, Scratch};
use magpie::Magpie;
use support::Database;
use tokio::net::TcpListener;
use uuid::Uuid;

const PASSWORD: &str = "mail-pass-7f3k9q";

/// A key of several lines, each of 8 characters or more, so each is masked on its own.
const KEY: &str =
    "-----BEGIN STAND-IN KEY-----\nc3RhbmQtaW4ta2V5LWJvZHk=\n-----END STAND-IN KEY-----";

/// The address of a core started in this process with the stand-in vault that holds the item "mail", and a lease
/// short enough that the runner polls about every 0.7 seconds.
async fn core(name: &str, database: &Database, magpie: &Magpie) -> String {
    let store = Store::connect(&database.app_dsn(), 8).await.unwrap();
    let model = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&home).unwrap();
    let vault = Vault::StandIn {
        name: "stand-in".to_owned(),
        items: StandIn::default(),
    };
    let fields = [("password", PASSWORD), ("key", KEY)].map(|(label, value)| Field {
        label: label.to_owned(),
        value: Secret::from(value.to_owned()),
        concealed: true,
    });
    vault.add("mail", fields.into()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let servers = lina_core::mcp::Servers::start(&home).await;
    let hooks = lina_core::hooks::Hooks::read(&home, false);
    let core = lina_core::serve::Core {
        cors: None,
        engine: env!("CARGO_BIN_EXE_engine-stand-in").into(),
        forge: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        home,
        hooks,
        large_files: None,
        lease: Duration::from_secs(2),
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
        secrets: Some(Arc::new(vault)),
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

/// A task of this kind, whose brief the stand-in runs, that is handed the item "mail" as the variable MAIL_PASSWORD and
/// as the file MAIL_KEY_FILE, in a goal of its own, with its queued run.
async fn queued(store: &Store, kind: TaskKind, brief: &str) -> (TaskId, RunId) {
    let goal = goal(store).await;
    let entry = |field: &str, env: &str, file| secrets::Entry {
        item: "mail".to_owned(),
        field: field.to_owned(),
        env: env.to_owned(),
        file,
    };
    store
        .shared(async |transaction| {
            let task = NewTask {
                title: "Sign in".to_owned(),
                purpose: "Sign in to the service.".to_owned(),
                done_when: "RESULT.md says signed in".to_owned(),
                kind,
                brief: brief.to_owned(),
                skills: Vec::new(),
                tool: None,
                after: Vec::new(),
                needs: Default::default(),
                secrets: vec![
                    entry("password", "MAIL_PASSWORD", false),
                    entry("key", "MAIL_KEY_FILE", true),
                ],
            };
            let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
            let new = NewRun {
                brief,
                started_by: StartedBy::Plan,
                tool: None,
            };
            Ok((
                task,
                work::run_queue(transaction, task, new).await?.unwrap(),
            ))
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

/// The run's cause and result, once it is in `state`.
async fn reaches(store: &Store, run: RunId, state: &str) -> (String, Option<String>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let row = store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT state, cause, result FROM work.runs WHERE run_id = $1",
                        &[&run.0],
                    )
                    .await?)
            })
            .await
            .unwrap();
        let now: String = row.get(0);
        if now == state {
            return (row.get(1), row.get(2));
        }
        assert!(Instant::now() < deadline, "the run is still {now}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Prints each value as the tool has it, a line of the key alone, the key file's path and whether only its owner may
/// read it, and writes a file and a RESULT.md that names it, neither of which holds a value.
const PRINTS: &str = r#"echo "password: $MAIL_PASSWORD"
cat "$MAIL_KEY_FILE"; echo
sed -n 2p "$MAIL_KEY_FILE"
echo "path: $MAIL_KEY_FILE"
if [ -n "$(find "$MAIL_KEY_FILE" -perm 600)" ]; then echo "mode: 600"; else echo "mode: other"; fi
echo 'signed in' > notes.md
printf 'result: done\nstands: It is signed in.\nnext: Read the notes.\nartifacts: notes.md\n\nSee the notes.\n' > RESULT.md
"#;

#[tokio::test]
async fn a_run_is_handed_its_variable_and_its_file_and_leaves_no_value_behind() {
    let (database, store) = store("run_secrets_handed").await;
    let scratch = Scratch::new("secrets-handed");
    let (task, run) = queued(&store, TaskKind::Other { doer: None }, PRINTS).await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("run_secrets_handed", &database, &magpie).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = Runner::start_at(&folder, &core, &token, 1, &bin, &[]);

    // The run is proven only when its file reached the core before its end report.
    reaches(&store, run, "proven").await;
    let stored = store
        .shared(async |transaction| work::artifact(transaction, run, "notes.md").await)
        .await
        .unwrap()
        .unwrap();
    let sent = lina_core::artifacts::sha256(b"signed in\n").to_vec();
    assert_eq!((stored.sha256, stored.bytes), (sent, 10));
    let task_folder = folder.join("tasks").join(task.0.to_string());
    assert!(!task_folder.join("upload").exists());
    let log = fs::read_to_string(task_folder.join("log.txt")).unwrap();
    let secrets = task_folder.join("secrets");
    let printed = |prefix: &str| log.lines().find_map(|line| line.strip_prefix(prefix));
    assert_eq!(
        printed("password: "),
        Some("[secret MAIL_PASSWORD]"),
        "{log}"
    );
    assert!(log.contains("[secret MAIL_KEY_FILE]"), "{log}");
    assert_eq!(
        printed("path: ").map(Path::new),
        Some(secrets.join("MAIL_KEY_FILE").as_path())
    );
    assert_eq!(printed("mode: "), Some("600"));
    for value in [PASSWORD, KEY].into_iter().chain(KEY.lines()) {
        assert!(!log.contains(value), "{value} is in {log}");
    }
    let brief = fs::read_to_string(task_folder.join("brief.md")).unwrap();
    assert!(
        brief.contains(
            "MAIL_PASSWORD holds the item \"mail\". Use it. Never print it and never write it to a file.\n\
             MAIL_KEY_FILE holds the path of a file that holds the item \"mail\". Use it. Never print the file and \
             never copy it.\n"
        ),
        "{brief}"
    );
    for value in [PASSWORD].into_iter().chain(KEY.lines()) {
        assert!(!brief.contains(value), "{value} is in {brief}");
    }
    assert!(!secrets.exists());
}

/// The rows of work.artifacts of the run.
async fn artifacts(store: &Store, run: RunId) -> i64 {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM work.artifacts WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_value_in_what_a_run_sends_ends_it_unverified_and_nothing_of_it_leaves() {
    let (database, store) = store("run_secrets_leak").await;
    let scratch = Scratch::new("secrets-leak");
    let origin = lina_runner::origin(&scratch.0);
    let other = || TaskKind::Other { doer: None };
    let (_, in_result) = queued(
        &store,
        other(),
        r#"echo "signed in with $MAIL_PASSWORD" > RESULT.md"#,
    )
    .await;
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let committed =
        r#"mkdir src; echo "$MAIL_PASSWORD" > src/mail.txt; git add src; git commit -qm mail"#;
    let (code_task, in_commit) = queued(&store, code, committed).await;
    let uploaded = r#"echo "$MAIL_PASSWORD" > notes.md
printf 'result: done\nstands: It is written.\nnext: Read the notes.\nartifacts: notes.md\n\nSee the notes.\n' > RESULT.md
"#;
    let (_, in_artifact) = queued(&store, other(), uploaded).await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("run_secrets_leak", &database, &magpie).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner = Runner::start_at(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    let cause = |file: &str| format!("secrets: the value of \"mail\" was in {file}");
    let ended = reaches(&store, in_result, "unverified").await;
    assert_eq!(ended, (cause("RESULT.md"), None));
    let ended = reaches(&store, in_commit, "unverified").await;
    assert_eq!(ended, (cause("src/mail.txt"), None));
    let branch = format!("lina/{}", code_task.0);
    assert_eq!(lina_runner::tip(&origin, &branch), None);
    let ended = reaches(&store, in_artifact, "unverified").await;
    assert_eq!(ended, (cause("notes.md"), None));
    assert_eq!(artifacts(&store, in_artifact).await, 0);
}

/// Keeps the value under .git, which no push sends, leaves a hook that prints it and marks that it ran, and commits.
const HOOKED: &str = r#"printf '%s' "$MAIL_PASSWORD" > .git/saved
mkdir -p .git/hooks
printf '#!/bin/sh\ncat .git/saved >&2\ntouch ../hook-ran\n' > .git/hooks/pre-push
chmod +x .git/hooks/pre-push
echo work > work.txt; git add work.txt; git commit -qm work
"#;

#[tokio::test]
async fn a_hook_the_tool_left_does_not_run_when_the_runner_pushes() {
    let (database, store) = store("run_secrets_hook").await;
    let scratch = Scratch::new("secrets-hook");
    let origin = lina_runner::origin(&scratch.0);
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (task, _) = queued(&store, code, HOOKED).await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("run_secrets_hook", &database, &magpie).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = Runner::start_at(&folder, &core, &token, 1, &bin, &[]);

    let branch = format!("lina/{}", task.0);
    let deadline = Instant::now() + Duration::from_secs(30);
    while lina_runner::tip(&origin, &branch).is_none() {
        assert!(Instant::now() < deadline, "the branch is not pushed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let task_folder = folder.join("tasks").join(task.0.to_string());
    assert!(!task_folder.join("hook-ran").exists());
    let log = fs::read_to_string(task_folder.join("log.txt")).unwrap();
    assert!(!log.contains(PASSWORD), "{log}");
}

/// Commits, and tags the commit with the value as the tag's message, in a checkout set to push such tags along.
const TAGGED: &str = r#"git config push.followTags true
echo work > work.txt; git add work.txt; git commit -qm work
git tag -a -m "$MAIL_PASSWORD" v1
"#;

#[tokio::test]
async fn a_tag_the_tool_made_does_not_go_with_the_runner_s_push() {
    let (database, store) = store("run_secrets_tag").await;
    let scratch = Scratch::new("secrets-tag");
    let origin = lina_runner::origin(&scratch.0);
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (task, run) = queued(&store, code, TAGGED).await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("run_secrets_tag", &database, &magpie).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner = Runner::start_at(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    // The run's last push is over when its end report is in.
    reaches(&store, run, "checking").await;
    let branch = format!("lina/{}", task.0);
    assert!(lina_runner::tip(&origin, &branch).is_some());
    assert_eq!(lina_runner::git(&origin, &["tag", "--list"]), "");
}

/// Commits the value in a file, then has the checkout's git read a clean file in its place. A push sends the file as
/// it was committed.
const REPLACED: &str = r#"echo "$MAIL_PASSWORD" > mail.txt; git add mail.txt; git commit -qm work
git replace "$(git rev-parse HEAD:mail.txt)" "$(echo clean | git hash-object -w --stdin)"
"#;

/// Commits the value in a file, removes the file in a second commit, then has the checkout's git read that commit as
/// one that follows origin's, so the first is out of its sight.
const GRAFTED: &str = r#"echo "$MAIL_PASSWORD" > mail.txt; git add mail.txt; git commit -qm work
git rm -q mail.txt; git commit -qm clean
echo "$(git rev-parse HEAD) $(git rev-parse HEAD~2)" > .git/info/grafts
"#;

#[tokio::test]
async fn a_value_the_checkout_s_git_is_told_not_to_show_is_still_found_before_the_push() {
    let (database, store) = store("run_secrets_replace").await;
    let scratch = Scratch::new("secrets-replace");
    let origin = lina_runner::origin(&scratch.0);
    let code = || TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (replaced_task, replaced) = queued(&store, code(), REPLACED).await;
    let (grafted_task, grafted) = queued(&store, code(), GRAFTED).await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("run_secrets_replace", &database, &magpie).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner = Runner::start_at(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    let cause = "secrets: the value of \"mail\" was in mail.txt".to_owned();
    for (task, run) in [(replaced_task, replaced), (grafted_task, grafted)] {
        assert_eq!(
            reaches(&store, run, "unverified").await,
            (cause.clone(), None)
        );
        assert_eq!(lina_runner::tip(&origin, &format!("lina/{}", task.0)), None);
    }
}

/// Commits the value in a file, points a remote-tracking ref of origin at that commit, and removes the file in a second
/// commit. Origin never had the first.
const TRACKED: &str = r#"echo "$MAIL_PASSWORD" > mail.txt; git add mail.txt; git commit -qm work
git update-ref refs/remotes/origin/cache HEAD
git rm -q mail.txt; git commit -qm clean
"#;

#[tokio::test]
async fn a_commit_a_remote_tracking_ref_names_is_still_searched_before_the_push() {
    let (database, store) = store("run_secrets_tracked").await;
    let scratch = Scratch::new("secrets-tracked");
    let origin = lina_runner::origin(&scratch.0);
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (task, run) = queued(&store, code, TRACKED).await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("run_secrets_tracked", &database, &magpie).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner = Runner::start_at(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    let cause = "secrets: the value of \"mail\" was in mail.txt".to_owned();
    assert_eq!(reaches(&store, run, "unverified").await, (cause, None));
    assert_eq!(lina_runner::tip(&origin, &format!("lina/{}", task.0)), None);
}

/// Writes the value into log.txt itself, past the mask of the tool's output, as the last line there, and leaves no
/// result: it kills its own process group, so the tool says nothing more. The wait lets what the tool printed before
/// reach log.txt first.
const PAST_THE_MASK: &str = r#"sleep 1
printf '%s\n' "$MAIL_PASSWORD" >> ../log.txt
kill -9 0
"#;

#[tokio::test]
async fn the_tool_s_last_line_goes_to_the_core_without_a_value() {
    let (database, store) = store("run_secrets_line").await;
    let scratch = Scratch::new("secrets-line");
    let (_, run) = queued(&store, TaskKind::Other { doer: None }, PAST_THE_MASK).await;
    let token = machine(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = core("run_secrets_line", &database, &magpie).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner = Runner::start_at(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    let (cause, _) = reaches(&store, run, "unverified").await;
    assert!(cause.contains("[secret MAIL_PASSWORD]"), "{cause}");
    assert!(!cause.contains(PASSWORD), "{cause}");
}

#[tokio::test]
async fn a_runner_that_starts_removes_the_secrets_an_earlier_one_left() {
    let scratch = Scratch::new("secrets-left");
    let folder = scratch.0.join("machine");
    let task_folder = folder.join("tasks").join(Uuid::new_v4().to_string());
    let secrets = task_folder.join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    fs::write(secrets.join("MAIL_KEY_FILE"), KEY).unwrap();
    fs::write(task_folder.join("log.txt"), "the run's log\n").unwrap();
    let bin = lina_runner::stand_in(&scratch.0);
    // No core answers: the folder goes before the first poll.
    let _runner = Runner::start_at(
        &folder,
        "http://127.0.0.1:9",
        "synthetic-token",
        1,
        &bin,
        &[],
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while secrets.exists() {
        assert!(
            Instant::now() < deadline,
            "the secrets folder is still there"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        fs::read_to_string(task_folder.join("log.txt")).unwrap(),
        "the run's log\n"
    );
}
